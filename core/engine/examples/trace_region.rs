//! Exercise stable, alternating and register-intensive paths.
use boa_engine::{Context, JsValue, Source, builtins::function::OrdinaryFunction};
use std::io::{self, Write as _};
use std::time::Instant;

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    for (name, src, n, expected) in [
        (
            "biased",
            "(function(n){let x=0;for(let i=0;i<n;i++){if(i<19999)x++;else x--;}return x;})",
            20000,
            19998,
        ),
        (
            "alternating",
            "(function(n){let x=0;for(let i=0;i<n;i++){if(x<1)x++;else x--;}return x;})",
            20001,
            1,
        ),
        (
            "pressure",
            "(function(n){let a=0,b=0,c=0,d=0,e=0,x=0;
              for(let i=0;i<n;i++){
                a++;b++;c++;d++;e++;x++;x++;x++;x++;
                if(i<19999)x++;else x--;
              }return a+b+c+d+e+x;})",
            20000,
            199_998,
        ),
    ] {
        let ctx = &mut Context::default();
        let f = ctx
            .eval(Source::from_bytes(src))
            .unwrap()
            .as_object()
            .unwrap();
        let args = [JsValue::from(n)];
        let run = |ctx: &mut Context| {
            f.call(&JsValue::undefined(), &args, ctx)
                .unwrap()
                .as_i32()
                .unwrap()
        };
        // Finite iteration budgets force the interpreter, including after warmup.
        ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
        let reference = run(ctx);
        assert_eq!(reference, expected);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let mut times = Vec::new();
        for i in 0..600 {
            let t = Instant::now();
            let result = run(ctx);
            let ns = t.elapsed().as_nanos();
            assert_eq!(result, reference);
            if i >= 500 {
                times.push(ns);
            }
        }
        times.sort_unstable();
        let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
        writeln!(
            out,
            "{name}   median {} ns   p95 {} ns",
            times[49], times[94]
        )?;
        #[cfg(all(
            feature = "snakedance",
            target_arch = "x86_64",
            target_os = "linux",
            not(feature = "fuzz")
        ))]
        {
            let s = fun.codeblock().jit_loop_stats().next().unwrap();
            writeln!(out, "{s:?}")?;
            assert_eq!(s.trace_compilations, 1);
            assert_eq!(s.region_compilations, u32::from(name == "alternating"));
            assert_eq!(s.bailouts, 0);
            if name == "pressure" {
                assert!(s.linear_memory_ops > 0);
                if s.color_upgrades > 0 {
                    assert!(s.color_payback.unwrap() < s.color_window);
                    assert!(s.snakedance_memory_ops < s.linear_memory_ops);
                }
                compare_allocation(src, &mut out)?;
            } else {
                assert_eq!(s.color_attempts, 0);
            }
            #[cfg(feature = "jit-graviton")]
            assert!(s.iterations[1] > 0);
            #[cfg(feature = "jit-inferno")]
            assert!(s.iterations[2] > 0);
        }
        assert_eq!(fun.codeblock().structure_map().loop_regions().len(), 1);
    }
    Ok(())
}

#[cfg(all(
    feature = "snakedance",
    target_arch = "x86_64",
    target_os = "linux",
    not(feature = "fuzz")
))]
fn compare_allocation(src: &str, out: &mut impl io::Write) -> io::Result<()> {
    let ctx = &mut Context::default();
    let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut skipped = 0;
    let mut rejected = 0;
    for _ in 0..101 {
        // Fresh code block per pair so both timed calls use the same loop,
        // on the same input, with compilation confined to untimed calls.
        let f = ctx
            .eval(Source::from_bytes(src))
            .unwrap()
            .as_object()
            .unwrap();
        let stats = || {
            f.downcast_ref::<OrdinaryFunction>()
                .unwrap()
                .codeblock()
                .jit_loop_stats()
                .next()
                .unwrap()
        };
        let mut call = |n: i32| {
            let t = Instant::now();
            let result = f.call(&JsValue::undefined(), &[n.into()], ctx).unwrap();
            let elapsed = t.elapsed().as_nanos();
            assert_eq!(result.as_i32(), Some(10 * n));
            elapsed
        };
        call(4096);
        assert!(stats().iterations[0] > 0);
        let linear = call(12000);
        assert_eq!(stats().color_attempts, 0);
        call(12000);
        call(12000);
        let colored = stats();
        if colored.color_upgrades == 0 {
            if colored.color_attempts == 0 {
                skipped += 1;
            } else {
                rejected += 1;
            }
            continue;
        }
        let payback = colored.color_payback.unwrap();
        assert!(payback < colored.color_window);
        samples[0].push(linear);
        samples[1].push(colored.color_ns);
        samples[2].push(call(12000));
        samples[3].push(u128::from(payback));
        samples[4].push(u128::from(colored.color_window));
        assert_eq!(stats().iterations[1], 0);
    }
    let installed = samples[0].len();
    writeln!(
        out,
        "101 plans   skipped {skipped}   rejected {rejected}   installed {installed}"
    )?;
    if installed == 0 {
        return Ok(());
    }
    let [linear, compile, colored, payback, window] = samples.map(|mut v| {
        v.sort_unstable();
        v[installed / 2]
    });
    writeln!(
        out,
        "accepted medians   forecast payback {payback} iterations   window {window} iterations"
    )?;
    writeln!(
        out,
        "12000 iterations   linear {linear} ns   recolor {compile} ns   colored {colored} ns"
    )?;
    Ok(())
}
