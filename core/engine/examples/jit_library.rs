//! Run the unmodified simple-statistics UMD library in a fresh realm.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
const EXPORTS: [&str; 6] = [
    "sumSimple",
    "sum",
    "rootMeanSquare",
    "max",
    "min",
    "product",
];

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use boa_engine::{Context, Source, builtins::function::OrdinaryFunction};
    use std::{
        io::{self, Write as _},
        time::Instant,
    };
    let dump = std::env::args().any(|arg| arg == "--dump");
    let ctx = &mut Context::default();
    ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    ctx.eval(Source::from_bytes(include_str!(
        "../tests/assets/simple-statistics/simple-statistics.min.js"
    )))?;
    if std::env::args().any(|arg| arg == "--peers") {
        return compare_peers(ctx);
    }
    let receiver = ctx.eval(Source::from_bytes("ss"))?;
    let data = ctx.eval(Source::from_bytes(
        "Array.from({length:16384},(_,i)=>((i*37)%101-50)/7)",
    ))?;
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "function,reference_ns,cold_ns,warm_ns,sd_iters,graviton_iters,inferno_iters,bailouts,checksum"
    )?;
    for name in EXPORTS {
        let f = ctx
            .eval(Source::from_bytes(&format!("ss.{name}")))?
            .as_object()
            .ok_or("missing export")?;
        let fun = f
            .downcast_ref::<OrdinaryFunction>()
            .ok_or("not an ordinary function")?;
        let block = fun.codeblock();
        if dump {
            writeln!(io::stderr(), "{name}\n{block}")?;
            continue;
        }
        let arg = if name == "product" {
            ctx.eval(Source::from_bytes(
                "Array.from({length:16384},(_,i)=>1+(i%7-3)/4096)",
            ))?
        } else {
            data.clone()
        };
        let run = |ctx: &mut Context| -> Result<(u64, u128), Box<dyn std::error::Error>> {
            let t = Instant::now();
            let value = f.call(&receiver, std::slice::from_ref(&arg), ctx)?;
            let ns = t.elapsed().as_nanos();
            Ok((
                value
                    .as_number()
                    .ok_or("expected numeric result")?
                    .to_bits(),
                ns,
            ))
        };
        let (expected, _) = run(ctx)?;
        let measure = |ctx: &mut Context| -> Result<u128, Box<dyn std::error::Error>> {
            let mut times = [0; 11];
            for time in &mut times {
                let (bits, ns) = run(ctx)?;
                assert_eq!(bits, expected, "ss.{name}");
                *time = ns;
            }
            times.sort_unstable();
            Ok(times[times.len() / 2])
        };
        let reference = measure(ctx)?;
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let (bits, cold) = run(ctx)?;
        assert_eq!(bits, expected, "ss.{name}");
        let warm = measure(ctx)?;
        let stats = block.jit_loop_stats().next().ok_or("missing loop")?;
        let [sd, g, i] = stats.iterations;
        writeln!(
            out,
            "{name},{reference},{cold},{warm},{sd},{g},{i},{},{expected:016x}",
            stats.bailouts
        )?;
        ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    }
    Ok(())
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn compare_peers(ctx: &mut boa_engine::Context) -> Result<(), Box<dyn std::error::Error>> {
    use boa_engine::{NativeFunction, Source, builtins::function::OrdinaryFunction, js_string};
    use std::{
        io::{self, Write as _},
        time::Instant,
    };

    let extra = std::env::args().any(|a| a == "--coverage");
    let cases = if extra {
        ctx.eval(Source::from_bytes(include_str!("jit_coverage.js")))?;
        ["covariance", "dot", "rows", "latin", "utf16", "callback"]
    } else {
        EXPORTS
    };
    if std::env::args().any(|a| a == "--reference") {
        ctx.eval(Source::from_bytes("globalThis.referenceOnly=true"))?;
    } else {
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    }
    let epoch = Instant::now();
    ctx.register_global_builtin_callable(
        js_string!("monotonicMillis"),
        0,
        NativeFunction::from_copy_closure(move |_, _, _| {
            Ok((epoch.elapsed().as_secs_f64() * 1000.).into())
        }),
    )?;
    let json = ctx.eval(Source::from_bytes(include_str!("jit_library.js")))?;
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "{}",
        json.as_string()
            .ok_or("missing benchmark results")?
            .to_std_string_escaped()
    )?;
    for name in cases {
        let path = if extra {
            format!("coverageCases.{name}.fn")
        } else {
            format!("ss.{name}")
        };
        let f = ctx
            .eval(Source::from_bytes(&path))?
            .as_object()
            .ok_or("missing export")?;
        let fun = f
            .downcast_ref::<OrdinaryFunction>()
            .ok_or("not an ordinary function")?;
        if std::env::args().any(|a| a == "--dump") {
            writeln!(io::stderr(), "{name}\n{}", fun.codeblock())?;
        }
        let stats = fun
            .codeblock()
            .jit_loop_stats()
            .next()
            .ok_or("missing loop")?;
        let [sd, g, i] = stats.iterations;
        writeln!(
            out,
            "{name},{sd},{g},{i},{},{},{}",
            stats.bailouts, stats.number_tier_trials, stats.number_tier_rollbacks
        )?;
    }
    Ok(())
}

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() -> Result<(), &'static str> {
    Err("JIT library benchmark requires Linux x86-64")
}
