//! Compile and run a trusted guarded loop in separate processes.
//! See docs/inferno-aot.md for supported inputs and the native code trust boundary.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use boa_engine::{
        Context, JsValue, Source,
        builtins::function::OrdinaryFunction,
        vm::{AotError, InfernoAot, structure_map::RegionId},
    };
    use std::{
        env, fs,
        io::{self, Write as _},
        time::Instant,
    };

    const USAGE: &str = "inferno_aot compile FUNCTION.js IMAGE [LOOP_INDEX]\n\
        inferno_aot run-trusted FUNCTION.js IMAGE N\n\
        inferno_aot profile|jit-profiled FUNCTION.js PROFILE N\n\
        inferno_aot compile-hot FUNCTION.js PROFILE IMAGE\n\
        inferno_aot jit|interpret FUNCTION.js N";
    let args: Vec<_> = env::args().skip(1).collect();
    let [command, source, rest @ ..] = args.as_slice() else {
        return Err(USAGE.into());
    };
    let ctx = &mut Context::default();
    if matches!(command.as_str(), "compile" | "compile-hot" | "run-trusted") {
        ctx.enable_inferno_aot_only();
    }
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
            ("compile-hot", [profile, path]) => {
                for id in block.import_jit_profile(&fs::read(profile)?)? {
                    match block.compile_inferno_aot(id) {
                        Ok(image) => {
                            fs::File::create_new(path)?.write_all(image.as_bytes())?;
                            writeln!(out, "loop={} bytes={}", id.0, image.as_bytes().len())?;
                            return Ok(());
                        }
                        Err(AotError::Unsupported) => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                return Err("no hot loop eligible for AOT".into());
            }
            ("jit-profiled", [profile, n]) => {
                let start = Instant::now();
                block.import_jit_profile(&fs::read(profile)?)?;
                (n, start.elapsed().as_nanos())
            }
            ("profile", [_, n]) | ("jit", [n]) => (n, 0),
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
    if command == "profile" {
        fs::File::create_new(&rest[0])?.write_all(&fun.codeblock().export_jit_profile())?;
    }
    print_stats(out, fun.codeblock())?;
    Ok(())
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn print_stats(
    mut out: impl std::io::Write,
    block: &boa_engine::vm::CodeBlock,
) -> std::io::Result<()> {
    let paths = block.jit_trace_stats();
    if paths.recordings != 0 || paths.inlined_calls != 0 {
        writeln!(
            out,
            "trace_executions={:?} trace_instructions={} linked={} trace_calls={} nested_calls={} call_exits={} trace_fields={} receiver_checks={} paired={} side_traces={} branch_exits={} type_exits={}",
            paths.executions,
            paths.instructions,
            paths.linked_executions,
            paths.inlined_calls,
            paths.nested_calls,
            paths.call_exits,
            paths.property_reads,
            paths.receiver_checks,
            paths.paired_executions,
            paths.side_traces,
            paths.branch_exits,
            paths.type_exits
        )?;
    }
    for (index, counters) in block.jit_loop_stats().enumerate() {
        writeln!(
            out,
            "loop={index} aot={} iterations={:?} jit_ns={:?} bailouts={} profiled={} admitted_at={}",
            counters.aot_loaded,
            counters.iterations,
            counters.compile_ns,
            counters.bailouts,
            counters.profiled_hot,
            counters.admitted_at
        )?;
        if counters.number_iterations != 0 {
            writeln!(
                out,
                "number_iterations={} inline_sites={}",
                counters.number_iterations, counters.inlined_calls
            )?;
        }
        if counters.mixed_compilations != 0 {
            writeln!(
                out,
                "mixed_iterations={} mixed_expressions={} side_exits={}",
                counters.mixed_iterations, counters.mixed_expressions, counters.side_exits
            )?;
            writeln!(
                out,
                "slot_hits={} json_parses={} json_strings={} string_calls={} regexp_calls={} inline_sites={} inline_hits={}",
                counters.mixed_slot_hits,
                counters.mixed_json_parses,
                counters.mixed_json_strings,
                counters.mixed_string_calls,
                counters.mixed_regexp_calls,
                counters.inlined_calls,
                counters.mixed_inline_hits
            )?;
        }
    }
    Ok(())
}

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() -> Result<(), &'static str> {
    Err("Inferno AOT requires Linux x86-64")
}
