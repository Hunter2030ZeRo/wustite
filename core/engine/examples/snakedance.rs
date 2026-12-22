//! Compare the same parsed JS function across feature sets, checking every result.
use boa_engine::{Context, JsValue, Source};
use std::io::{self, Write as _};
use std::{hint::black_box, time::Instant};

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    let ctx = &mut Context::default();
    let src = "(function sum(n){let x=0;for(let i=0;i<n;i++){x+=i;}return x;})";
    let f = ctx
        .eval(Source::from_bytes(src))
        .unwrap()
        .as_object()
        .unwrap();
    let args = [JsValue::from(20_000)];
    let mut samples = Vec::new();
    for i in 0..600 {
        let t = Instant::now();
        let result = f
            .call(&JsValue::undefined(), black_box(&args), ctx)
            .unwrap();
        let ns = t.elapsed().as_nanos();
        assert_eq!(result.as_i32(), Some(199_990_000));
        if i == 0 {
            writeln!(out, "first call {ns} ns")?;
        }
        if i >= 500 {
            samples.push(ns);
        }
    }
    samples.sort_unstable();
    writeln!(
        out,
        "last 100 calls, median {} ns, p95 {} ns",
        samples[49], samples[94]
    )?;
    #[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
    {
        use boa_engine::builtins::function::OrdinaryFunction;
        let func = f.downcast_ref::<OrdinaryFunction>().unwrap();
        let stats = func.codeblock().jit_loop_stats().next().unwrap();
        writeln!(out, "{stats:?}")?;
        if !cfg!(feature = "fuzz") {
            assert!(stats.iterations[0] > 0);
            #[cfg(feature = "jit-graviton")]
            assert!(stats.iterations[1] > 0);
            #[cfg(feature = "jit-inferno")]
            assert!(stats.iterations[2] > 0);
        }
    }
    Ok(())
}
