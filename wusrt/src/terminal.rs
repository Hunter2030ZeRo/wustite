//! Process-owned stdio. Never leave stdin in raw mode on a JS error.
use boa_engine::{
    Context, JsBigInt, JsError, JsResult, JsValue, NativeFunction, Source, js_error, js_string,
    object::builtins::{JsArrayBuffer, JsUint8Array},
};
use serde_json::json;
use std::{
    io::{self, IsTerminal, Write},
    time::Instant,
};

struct Terminal {
    start: Instant,
    #[cfg(target_os = "linux")]
    original: std::cell::RefCell<Option<nix::sys::termios::Termios>>,
}
#[cfg(target_os = "linux")]
impl Terminal {
    fn raw(&self, enable: bool) -> io::Result<()> {
        use nix::sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr};
        let mut original = self.original.borrow_mut();
        let stdin = io::stdin();
        if enable && original.is_none() {
            let initial = tcgetattr(&stdin)?;
            let mut next = initial.clone();
            cfmakeraw(&mut next);
            tcsetattr(&stdin, SetArg::TCSANOW, &next)?;
            *original = Some(initial);
        } else if !enable && let Some(saved) = original.as_ref() {
            tcsetattr(&stdin, SetArg::TCSANOW, saved)?;
            *original = None;
        }
        Ok(())
    }
}
#[cfg(target_os = "linux")]
impl Drop for Terminal {
    fn drop(&mut self) {
        drop(self.raw(false));
    }
}

#[cfg(target_os = "linux")]
fn read() -> io::Result<Option<Vec<u8>>> {
    use nix::poll::{PollFd, PollFlags, poll};
    use std::os::fd::AsFd as _;
    let input = io::stdin();
    let mut fds = [PollFd::new(input.as_fd(), PollFlags::POLLIN)];
    if poll(&mut fds, 0u8)? == 0 {
        return Ok(None);
    }
    let mut bytes = vec![0; 16384];
    let count = nix::unistd::read(input, &mut bytes)?;
    bytes.truncate(count);
    Ok(Some(bytes))
}

#[cfg(target_os = "linux")]
fn size(fd: i32) -> Option<[u16; 2]> {
    use nix::libc;
    let mut win = libc::winsize::default();
    // SAFETY: fd is a standard descriptor and TIOCGWINSZ initializes winsize.
    (unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &raw mut win) } == 0)
        .then_some([win.ws_col, win.ws_row])
}

fn write(mut stream: impl Write, data: &[u8]) -> io::Result<()> {
    stream.write_all(data)?;
    stream.flush()
}

fn call(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let [op, rest @ ..] = args else {
        return Err(js_error!(TypeError:"expected operation"));
    };
    let term = ctx.get_data::<Terminal>().expect("installed terminal");
    let op = op
        .as_string()
        .ok_or_else(|| js_error!(TypeError:"invalid operation"))?
        .to_std_string_escaped();
    match op.as_str() {
        "clock" => Ok(JsBigInt::from(
            u64::try_from(term.start.elapsed().as_nanos()).unwrap_or(u64::MAX),
        )
        .into()),
        "info" => {
            let tty = [
                io::stdin().is_terminal(),
                io::stdout().is_terminal(),
                io::stderr().is_terminal(),
            ];
            #[cfg(target_os = "linux")]
            let sizes = [size(0), size(1), size(2)];
            #[cfg(not(target_os = "linux"))]
            let sizes = [None::<[u16; 2]>; 3];
            JsValue::from_json(&json!({"tty":tty,"sizes":sizes}), ctx)
        }
        "rss" => {
            let rss = std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|s| {
                    s.lines().find_map(|line| {
                        line.strip_prefix("VmRSS:")?
                            .split_whitespace()
                            .next()?
                            .parse::<u64>()
                            .ok()
                    })
                })
                .unwrap_or_default();
            Ok(rss.saturating_mul(1024).into())
        }
        #[cfg(target_os = "linux")]
        "raw" => {
            term.raw(rest.first().is_some_and(JsValue::to_boolean))
                .map_err(JsError::from_rust)?;
            Ok(JsValue::undefined())
        }
        #[cfg(target_os = "linux")]
        "read" => match read().map_err(JsError::from_rust)? {
            None => Ok(JsValue::undefined()),
            Some(bytes) if bytes.is_empty() => Ok(JsValue::null()),
            Some(bytes) => Ok(JsUint8Array::from_iter(bytes, ctx)?.into()),
        },
        "stdout" | "stderr" => {
            let buf = JsArrayBuffer::from_object(
                rest.first()
                    .and_then(JsValue::as_object)
                    .ok_or_else(|| js_error!(TypeError:"expected bytes"))?,
            )?;
            let bytes = buf
                .data()
                .ok_or_else(|| js_error!(TypeError:"detached buffer"))?;
            if op == "stdout" {
                write(io::stdout().lock(), &bytes)
            } else {
                write(io::stderr().lock(), &bytes)
            }
            .map_err(JsError::from_rust)?;
            Ok(JsValue::undefined())
        }
        _ => Err(js_error!(TypeError:"unsupported terminal operation")),
    }
}

pub(super) fn install(ctx: &mut Context) -> JsResult<()> {
    ctx.insert_data(Terminal {
        start: Instant::now(),
        #[cfg(target_os = "linux")]
        original: std::cell::RefCell::default(),
    });
    ctx.register_global_builtin_callable(
        js_string!("__wusrtTerminal"),
        1,
        NativeFunction::from_fn_ptr(call),
    )?;
    ctx.eval(Source::from_bytes(include_str!("terminal.js")))?;
    Ok(())
}
