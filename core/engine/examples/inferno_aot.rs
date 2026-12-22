//! Compile and run a trusted scalar loop in separate processes.
//! See docs/inferno-aot.md for supported inputs and the native code trust boundary.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use boa_engine::{
        Context, JsValue, Source,
        builtins::function::OrdinaryFunction,
        vm::{InfernoAot, structure_map::RegionId},
    };
    use std::{
        env, fs,
        io::{self, Write as _},
        time::Instant,
    };

    const USAGE: &str = "inferno_aot compile FUNCTION.js IMAGE [LOOP_INDEX]\n\
        inferno_aot run-trusted FUNCTION.js IMAGE N\n\
        inferno_aot jit|interpret FUNCTION.js N";
    let args: Vec<_> = env::args().skip(1).collect();
    let [command, source, rest @ ..] = args.as_slice() else {
        return Err(USAGE.into());
    };
    let ctx = &mut Context::default();
    let src = fs::read_to_string(source)?;
    let function = ctx
        .eval(Source::from_bytes(&src))?
        .as_object()
        .ok_or("expected a function expression")?;
    let mut out = io::stdout().lock();
    let (argument, load_ns) = {
        let fun = function
            .downcast_ref::<OrdinaryFunction>()
            .ok_or("expected an ordinary function")?;
        let block = fun.codeblock();
        match (command.as_str(), rest) {
            ("compile", [path] | [path, _]) => {
                let index = rest.get(1).map_or(Ok(0), |s| s.parse::<u32>())?;
                let start = Instant::now();
                let image = block.compile_inferno_aot(RegionId(index))?;
                let compile_ns = start.elapsed().as_nanos();
                fs::File::create_new(path)?.write_all(image.as_bytes())?;
                writeln!(
                    out,
                    "loop={index} bytes={} compile_ns={compile_ns}",
                    image.as_bytes().len()
                )?;
                return Ok(());
            }
            ("run-trusted", [path, n]) => {
                let start = Instant::now();
                let bytes = fs::read(path)?;
                // SAFETY: run-trusted explicitly requires the operator to supply
                // unmodified native output from this same executable.
                let image = unsafe { InfernoAot::from_trusted_bytes(bytes) }?;
                image.install(block)?;
                (n, start.elapsed().as_nanos())
            }
            ("jit", [n]) => (n, 0),
            ("interpret", [n]) => {
                ctx.runtime_limits_mut()
                    .set_loop_iteration_limit(u64::MAX - 1);
                (n, 0)
            }
            _ => return Err(USAGE.into()),
        }
    };
    let args = [JsValue::from(argument.parse::<f64>()?)];
    let start = Instant::now();
    let value = function.call(&JsValue::undefined(), &args, ctx)?;
    let call_ns = start.elapsed().as_nanos();
    writeln!(
        out,
        "result={} load_ns={load_ns} call_ns={call_ns}",
        value.display()
    )?;
    let fun = function
        .downcast_ref::<OrdinaryFunction>()
        .ok_or("expected an ordinary function")?;
    for (index, counters) in fun.codeblock().jit_loop_stats().enumerate() {
        writeln!(
            out,
            "loop={index} aot={} iterations={:?} jit_ns={:?} bailouts={}",
            counters.aot_loaded, counters.iterations, counters.compile_ns, counters.bailouts
        )?;
    }
    Ok(())
}

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() -> Result<(), &'static str> {
    Err("Inferno AOT requires Linux x86-64")
}
