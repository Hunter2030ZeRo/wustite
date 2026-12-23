//! Per-context children. IO workers never block the JS event loop and each
//! descriptor keeps its own ordering, including write completion and EOF.
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    io::{self, Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender, SyncSender},
};
#[cfg(unix)]
use std::{net::Shutdown, os::unix::net::UnixStream};

pub(super) fn which(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    env::split_paths(&paths).map(|p| p.join(name)).find(|path| {
        let Ok(meta) = path.metadata() else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return false;
            }
        }
        meta.is_file()
    })
}

#[derive(Default)]
pub(super) struct Processes {
    // Handle zero is reserved for the channel inherited from our parent.
    parent: Option<Pipes>,
    next: u32,
    children: HashMap<u32, Running>,
}
struct Running {
    child: Child,
    status: Option<Value>,
    pipes: Pipes,
}
struct Pipes {
    writers: HashMap<usize, Sender<Vec<u8>>>,
    #[cfg(unix)]
    sockets: HashMap<usize, UnixStream>,
    output: Receiver<Event>,
}
struct Event(usize, &'static str, Value);
impl Drop for Pipes {
    fn drop(&mut self) {
        #[cfg(unix)]
        for socket in self.sockets.values() {
            drop(socket.shutdown(Shutdown::Both));
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        if self.status.is_none() {
            drop(self.child.kill());
            drop(self.child.wait());
        }
    }
}

fn reader(
    fd: usize,
    mut stream: impl Read + Send + 'static,
    tx: SyncSender<Event>,
) -> io::Result<()> {
    std::thread::Builder::new().spawn(move || {
        let mut bytes = [0; 16384];
        loop {
            let data = match stream.read(&mut bytes) {
                Ok(0) => break,
                Ok(n) => BASE64_STANDARD.encode(&bytes[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    drop(tx.send(Event(fd, "error", json!(e.to_string()))));
                    break;
                }
            };
            if tx.send(Event(fd, "data", Value::String(data))).is_err() {
                return;
            }
        }
        drop(tx.send(Event(fd, "end", Value::Null)));
    })?;
    Ok(())
}

fn writer(
    fd: usize,
    mut stream: impl Write + Send + 'static,
    tx: SyncSender<Event>,
    finish: impl FnOnce() + Send + 'static,
) -> io::Result<Sender<Vec<u8>>> {
    let (send, recv) = mpsc::channel::<Vec<u8>>();
    std::thread::Builder::new().spawn(move || {
        for bytes in recv {
            let error = stream.write_all(&bytes).err().map(|e| e.to_string());
            if tx.send(Event(fd, "wrote", json!(error))).is_err() || error.is_some() {
                break;
            }
        }
        finish();
    })?;
    Ok(send)
}

fn standard(mode: &str) -> io::Result<Stdio> {
    match mode {
        "pipe" => Ok(Stdio::piped()),
        "ignore" => Ok(Stdio::null()),
        "inherit" => Ok(Stdio::inherit()),
        #[cfg(unix)]
        "0" | "1" | "2" => {
            use std::os::fd::AsFd as _;
            let fd = match mode {
                "0" => io::stdin().as_fd().try_clone_to_owned()?,
                "1" => io::stdout().as_fd().try_clone_to_owned()?,
                _ => io::stderr().as_fd().try_clone_to_owned()?,
            };
            Ok(Stdio::from(fd))
        }
        _ => Err(io::Error::other("invalid standard descriptor")),
    }
}

#[cfg(unix)]
fn channels(command: &mut Command, modes: &[String]) -> io::Result<HashMap<usize, UnixStream>> {
    use command_fds::{CommandFdExt as _, FdMapping};
    let mut sockets = HashMap::new();
    let mut mappings = Vec::new();
    let mut has_ipc = false;
    for (fd, mode) in modes.iter().enumerate().skip(3) {
        match mode.as_str() {
            "ignore" => continue,
            "ipc" if !has_ipc => {
                has_ipc = true;
                command
                    .env("NODE_CHANNEL_FD", fd.to_string())
                    .env("NODE_CHANNEL_SERIALIZATION_MODE", "json");
            }
            "pipe" => {}
            _ => return Err(io::Error::other("invalid extra descriptor")),
        }
        let (parent, child) = UnixStream::pair()?;
        mappings.push(FdMapping {
            parent_fd: child.into(),
            child_fd: i32::try_from(fd).map_err(io::Error::other)?,
        });
        sockets.insert(fd, parent);
    }
    if !mappings.is_empty() {
        command.fd_mappings(mappings).map_err(io::Error::other)?;
    }
    Ok(sockets)
}

impl Running {
    fn spawn(data: &Value) -> io::Result<Self> {
        let argv: Vec<String> = serde_json::from_value(data[0].clone())?;
        let modes: Vec<String> = serde_json::from_value(data[1].clone())?;
        let (file, arguments) = argv
            .split_first()
            .ok_or_else(|| io::Error::other("missing child command"))?;
        let [stdin, stdout, stderr, ..] = modes.as_slice() else {
            return Err(io::Error::other("missing stdio descriptors"));
        };
        let mut command = Command::new(file);
        command
            .args(arguments)
            .stdin(standard(stdin)?)
            .stdout(standard(stdout)?)
            .stderr(standard(stderr)?);
        if let Some(cwd) = data[2].as_str() {
            command.current_dir(cwd);
        }
        if !data[3].is_null() {
            let vars: HashMap<String, String> = serde_json::from_value(data[3].clone())?;
            command.env_clear().envs(vars);
        }
        command
            .env_remove("NODE_CHANNEL_FD")
            .env_remove("NODE_CHANNEL_SERIALIZATION_MODE");
        #[cfg(unix)]
        let sockets = channels(&mut command, &modes)?;
        #[cfg(not(unix))]
        if modes.iter().skip(3).any(|mode| mode != "ignore") {
            return Err(io::Error::other("extra descriptors require Unix"));
        }
        let mut child = command.spawn()?;
        let (pipes, tx) = match Pipes::new(
            #[cfg(unix)]
            sockets,
        ) {
            Ok(pair) => pair,
            Err(err) => {
                drop(child.kill());
                drop(child.wait());
                return Err(err);
            }
        };
        let mut running = Self {
            child,
            status: None,
            pipes,
        };
        if let Some(input) = running.child.stdin.take() {
            running
                .pipes
                .writers
                .insert(0, writer(0, input, tx.clone(), || {})?);
        }
        if let Some(out) = running.child.stdout.take() {
            reader(1, out, tx.clone())?;
        }
        if let Some(err) = running.child.stderr.take() {
            reader(2, err, tx.clone())?;
        }
        Ok(running)
    }

    fn kill(&mut self, signal: &Value) -> io::Result<bool> {
        if self.status.is_some() {
            return Ok(false);
        }
        #[cfg(target_os = "linux")]
        {
            use nix::{
                sys::signal::{Signal, kill},
                unistd::Pid,
            };
            let signal = if let Some(name) = signal.as_str() {
                Some(name.parse::<Signal>().map_err(io::Error::other)?)
            } else if signal == 0 {
                None
            } else if signal.is_null() {
                Some(Signal::SIGKILL)
            } else {
                Some(
                    Signal::try_from(serde_json::from_value::<i32>(signal.clone())?)
                        .map_err(io::Error::other)?,
                )
            };
            Ok(kill(Pid::from_raw(self.child.id().cast_signed()), signal).is_ok())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = signal;
            Ok(self.child.kill().is_ok())
        }
    }
}
impl Pipes {
    fn new(
        #[cfg(unix)] sockets: HashMap<usize, UnixStream>,
    ) -> io::Result<(Self, SyncSender<Event>)> {
        let (tx, output) = mpsc::sync_channel(64);
        let mut pipes = Self {
            writers: HashMap::new(),
            output,
            #[cfg(unix)]
            sockets,
        };
        #[cfg(unix)]
        for (&fd, socket) in &pipes.sockets {
            reader(fd, socket.try_clone()?, tx.clone())?;
            let end = socket.try_clone()?;
            pipes.writers.insert(
                fd,
                writer(fd, socket.try_clone()?, tx.clone(), move || {
                    drop(end.shutdown(Shutdown::Write));
                })?,
            );
        }

        Ok((pipes, tx))
    }

    fn drain(&self, id: u32, out: &mut Vec<Value>) -> bool {
        let mut drained = false;
        for _ in 0..64 {
            match self.output.try_recv() {
                Ok(Event(fd, name, data)) => out.push(json!([id, name, data, fd])),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    drained = true;
                    break;
                }
            }
        }

        drained
    }

    fn command(&mut self, op: &str, data: &Value) -> io::Result<Value> {
        let fd: usize = serde_json::from_value(data[1].clone())?;
        if op == "end" || op == "destroy" {
            self.writers.remove(&fd);
            #[cfg(unix)]
            if op == "destroy"
                && let Some(socket) = self.sockets.remove(&fd)
            {
                drop(socket.shutdown(Shutdown::Both));
            }
            return Ok(json!(true));
        }
        let bytes = BASE64_STANDARD
            .decode(
                data[2]
                    .as_str()
                    .ok_or_else(|| io::Error::other("expected byte payload"))?,
            )
            .map_err(io::Error::other)?;
        Ok(json!(
            self.writers
                .get(&fd)
                .is_some_and(|writer| writer.send(bytes).is_ok())
        ))
    }
}

impl Processes {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android"))]
    fn inherit_parent(&mut self) -> io::Result<Value> {
        let Ok(value) = env::var("NODE_CHANNEL_FD") else {
            return Ok(Value::Null);
        };
        let fd = value.parse::<i32>().map_err(io::Error::other)?;
        if fd < 3 || env::var("NODE_CHANNEL_SERIALIZATION_MODE").is_ok_and(|mode| mode != "json") {
            return Err(io::Error::other(
                "expected a JSON IPC socket on an extra descriptor",
            ));
        }
        let owned = command_fds::inherited::take_fd_ownership(fd).map_err(io::Error::other)?;
        let stream = UnixStream::from(owned);
        stream.peer_addr()?;
        stream.set_nonblocking(false)?;
        let (pipes, _) = Pipes::new(HashMap::from([(
            usize::try_from(fd).map_err(io::Error::other)?,
            stream,
        )]))?;
        self.parent = Some(pipes);
        Ok(json!(fd))
    }

    pub(super) fn command(&mut self, op: &str, data: &Value) -> io::Result<Value> {
        if op == "parent" {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android"))]
            return self.inherit_parent();
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android")))]
            return Ok(Value::Null);
        }
        if op == "spawn" {
            let child = Running::spawn(data)?;
            self.next = self
                .next
                .checked_add(1)
                .ok_or_else(|| io::Error::other("child ID overflow"))?;
            let pid = child.child.id();
            self.children.insert(self.next, child);
            return Ok(json!([self.next, pid]));
        }
        let id: u32 = serde_json::from_value(data[0].clone())?;
        if id == 0
            && op != "kill"
            && let Some(parent) = self.parent.as_mut()
        {
            return parent.command(op, data);
        }
        let Some(child) = self.children.get_mut(&id) else {
            return Ok(json!(false));
        };
        if op == "kill" {
            return child.kill(&data[1]).map(Value::Bool);
        }
        child.pipes.command(op, data)
    }

    pub(super) fn events(&mut self) -> io::Result<Vec<Value>> {
        let mut out = Vec::new();
        if let Some(parent) = &self.parent
            && parent.drain(0, &mut out)
        {
            self.parent = None;
            out.push(json!([0, "close"]));
        }
        let mut finished = Vec::new();
        for (&id, child) in &mut self.children {
            let drained = child.pipes.drain(id, &mut out);
            if child.status.is_none()
                && let Some(status) = child.child.try_wait()?
            {
                child.pipes.writers.clear();
                #[cfg(unix)]
                let signal = {
                    use std::os::unix::process::ExitStatusExt as _;
                    status.signal()
                };
                #[cfg(not(unix))]
                let signal: Option<i32> = None;
                let result = json!([status.code(), signal]);
                out.push(json!([id, "exit", result]));
                child.status = Some(result);
            }
            if drained && let Some(status) = &child.status {
                out.push(json!([id, "close", status]));
                finished.push(id);
            }
        }
        for id in finished {
            self.children.remove(&id);
        }
        Ok(out)
    }
}
