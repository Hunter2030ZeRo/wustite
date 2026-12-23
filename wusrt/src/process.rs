//! Child handles are private to the owning JS context. Pipes here carry UTF-8 lines.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    io::{self, BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
};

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
    next: u32,
    children: HashMap<u32, Running>,
}
struct Running {
    child: Child,
    writer: Option<Box<dyn Write>>,
    output: Receiver<io::Result<String>>,
}
impl Drop for Running {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

fn pipe(command: &mut Command) -> io::Result<(Box<dyn Read + Send>, Box<dyn Write>)> {
    #[cfg(unix)]
    {
        use command_fds::{CommandFdExt as _, FdMapping};
        use std::os::unix::net::UnixStream;
        let (parent, child) = UnixStream::pair()?;
        command
            .fd_mappings(vec![FdMapping {
                parent_fd: child.into(),
                child_fd: 3,
            }])
            .map_err(io::Error::other)?;
        Ok((Box::new(parent.try_clone()?), Box::new(parent)))
    }
    #[cfg(not(unix))]
    {
        let _unused = command;
        Err(io::Error::other("descriptor 3 IPC requires Unix"))
    }
}

impl Running {
    fn spawn(argv: &[String], ipc: bool) -> io::Result<Self> {
        let (file, arguments) = argv
            .split_first()
            .ok_or_else(|| io::Error::other("missing child command"))?;
        let mut command = Command::new(file);
        command
            .args(arguments)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        let mut child;
        let (reader, writer): (Box<dyn Read + Send>, _) = if ipc {
            let (reader, writer) = pipe(&mut command)?;
            child = command.stdout(Stdio::null()).spawn()?;
            (reader, Some(writer))
        } else {
            child = command.stdout(Stdio::piped()).spawn()?;
            (
                Box::new(child.stdout.take().expect("stdout was piped")),
                None,
            )
        };
        let (tx, output) = mpsc::sync_channel(128);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            loop {
                let mut text = String::new();
                match reader.read_line(&mut text) {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(Ok(text)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        drop(tx.send(Err(err)));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            child,
            writer,
            output,
        })
    }
}

impl Processes {
    pub(super) fn command(&mut self, op: &str, data: &Value) -> io::Result<Value> {
        if op == "spawn" {
            let argv: Vec<String> = serde_json::from_value(data[0].clone())?;
            let child = Running::spawn(&argv, data[1] == true)?;
            self.next = self
                .next
                .checked_add(1)
                .ok_or_else(|| io::Error::other("child ID overflow"))?;
            let pid = child.child.id();
            self.children.insert(self.next, child);
            return Ok(json!([self.next, pid]));
        }
        let id: u32 = serde_json::from_value(data[0].clone())?;
        let Some(child) = self.children.get_mut(&id) else {
            return Ok(json!(false));
        };
        if op == "kill" {
            return Ok(json!(child.child.kill().is_ok()));
        }
        let writer = child
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("no IPC pipe"))?;
        writer.write_all(data[1].as_str().unwrap_or_default().as_bytes())?;
        Ok(json!(true))
    }

    pub(super) fn events(&mut self) -> io::Result<Vec<Value>> {
        let mut out = vec![];
        let mut finished = vec![];
        for (&id, child) in &mut self.children {
            for _ in 0..128 {
                match child.output.try_recv() {
                    Ok(Ok(text)) => out.push(json!([id, "data", text])),
                    Ok(Err(err)) => out.push(json!([id, "error", err.to_string()])),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if let Some(status) = child.child.try_wait()? {
                            out.push(json!([id, "exit", status.code().unwrap_or(-1)]));
                            finished.push(id);
                        }
                        break;
                    }
                }
            }
        }
        for id in finished {
            self.children.remove(&id);
        }
        Ok(out)
    }
}
