use crate::process::Processes;
use boa_engine::{Context, JsError, JsResult, JsValue};
use serde_json::{Value, json};
use std::{cell::RefCell, io, time::Duration};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Host {
    processes: RefCell<Processes>,
}

pub(super) fn call(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let op = args
        .first()
        .and_then(JsValue::as_string)
        .ok_or_else(|| boa_engine::js_error!(TypeError: "missing host operation"))?
        .to_std_string_escaped();
    if op == "unrefTimeout" {
        let callback = args
            .get(1)
            .and_then(JsValue::as_callable)
            .ok_or_else(|| boa_engine::js_error!(TypeError:"missing callback"))?;
        let millis = args
            .get(2)
            .ok_or_else(|| boa_engine::js_error!(TypeError:"missing delay"))?
            .to_index(ctx)?;
        let job = boa_engine::job::TimeoutJob::from_duration(
            move |ctx| callback.call(&JsValue::undefined(), &[], ctx),
            Duration::from_millis(millis),
        );
        ctx.enqueue_job(job.unref().into());
        return Ok(JsValue::undefined());
    }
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
    let value = match host.dispatch(&op, &data) {
        Ok(value) => value,
        Err(err) if op == "spawn" => {
            return Err(JsError::from_opaque(JsValue::from_json(
                &io_error(&err),
                ctx,
            )?));
        }
        Err(err) => return Err(JsError::from_rust(err)),
    };
    JsValue::from_json(&value, ctx)
}

pub(super) fn io_error(e: &io::Error) -> Value {
    let errno = e.raw_os_error().unwrap_or(0);
    #[cfg(target_os = "linux")]
    let code = match e.raw_os_error() {
        Some(id) => format!("{:?}", nix::errno::Errno::from_raw(id)),
        None if e.kind() == io::ErrorKind::IsADirectory => "EISDIR".into(),
        None => "EINVAL".into(),
    };
    #[cfg(not(target_os = "linux"))]
    let code = match e.kind() {
        io::ErrorKind::NotFound => "ENOENT",
        io::ErrorKind::AlreadyExists => "EEXIST",
        io::ErrorKind::PermissionDenied => "EACCES",
        _ => "EIO",
    };
    json!({"code":code,"errno":-errno,"message":e.to_string()})
}

impl Host {
    fn dispatch(&self, op: &str, data: &Value) -> io::Result<Value> {
        match op {
            op if op.starts_with("os.") => crate::os::query(&op[3..], data),
            "poll" => self.processes.borrow_mut().events().map(Value::Array),
            "which" => Ok(json!(crate::process::which(
                data.as_str().unwrap_or_default()
            ))),
            "parent" | "spawn" | "kill" | "write" | "end" | "destroy" => {
                self.processes.borrow_mut().command(op, data)
            }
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
