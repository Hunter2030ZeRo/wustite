use crate::{process::Processes, terminal::Terminal};
use boa_engine::{Context, JsError, JsResult, JsValue};
use serde_json::{Value, json};
use std::{cell::RefCell, io, time::Duration};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Host {
    terminal: RefCell<Option<Terminal>>,
    processes: RefCell<Processes>,
}

pub(super) fn call(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let op = args
        .first()
        .and_then(JsValue::as_string)
        .ok_or_else(|| boa_engine::js_error!(TypeError: "missing host operation"))?
        .to_std_string_escaped();
    if op == "jitStats" {
        #[cfg(all(feature = "jit", target_arch = "x86_64", target_os = "linux"))]
        return stats(args, ctx);
        #[cfg(not(all(feature = "jit", target_arch = "x86_64", target_os = "linux")))]
        return Ok(JsValue::null());
    }
    let data = args
        .get(1)
        .unwrap_or(&JsValue::undefined())
        .to_json(ctx)?
        .unwrap_or(Value::Null);
    let host = ctx
        .get_data::<Host>()
        .ok_or_else(|| boa_engine::js_error!(TypeError: "host is closed"))?;
    if op == "width" {
        let width = data.as_str().unwrap_or_default().width();
        return Ok(JsValue::from(width));
    }
    let value = host.dispatch(&op, &data).map_err(JsError::from_rust)?;
    JsValue::from_json(&value, ctx)
}

impl Host {
    fn dispatch(&self, op: &str, data: &Value) -> io::Result<Value> {
        let mut terminal = self.terminal.borrow_mut();
        match op {
            "open" => {
                if terminal.is_some() {
                    return Err(io::Error::other("terminal already in use"));
                }
                let (screen, size) = Terminal::open()?;
                *terminal = Some(screen);
                Ok(size)
            }
            "close" => {
                drop(terminal.take());
                Ok(Value::Null)
            }
            "draw" => {
                terminal
                    .as_mut()
                    .ok_or_else(|| io::Error::other("terminal is closed"))?
                    .draw(data)?;
                Ok(Value::Null)
            }
            "poll" => {
                let delay = Duration::from_millis(16);
                let key = if let Some(t) = terminal.as_mut() {
                    t.read(delay)?
                } else {
                    std::thread::sleep(delay);
                    Value::Null
                };
                Ok(json!([key, self.processes.borrow_mut().events()?]))
            }
            "which" => Ok(json!(crate::process::which(
                data.as_str().unwrap_or_default()
            ))),
            "spawn" | "kill" | "write" => self.processes.borrow_mut().command(op, data),
            _ => Err(io::Error::other(format!("unknown host operation {op}"))),
        }
    }
}

#[cfg(all(feature = "jit", target_arch = "x86_64", target_os = "linux"))]
fn stats(args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    use boa_engine::builtins::function::OrdinaryFunction;
    let obj = args
        .get(1)
        .and_then(JsValue::as_object)
        .ok_or_else(|| boa_engine::js_error!(TypeError: "expected a function"))?;
    let function = obj
        .downcast_ref::<OrdinaryFunction>()
        .ok_or_else(|| boa_engine::js_error!(TypeError: "expected a JS function"))?;
    let loops = function
        .codeblock()
        .jit_loop_stats()
        .map(|s| {
            json!({
                "iterations": s.iterations,
                "compileNs": s.compile_ns,
                "bailouts": s.bailouts,
                "regionDecodes": s.region_decodes,
            })
        })
        .collect();
    JsValue::from_json(&Value::Array(loops), ctx)
}
