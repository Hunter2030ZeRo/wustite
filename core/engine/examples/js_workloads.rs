//! Reproducible Number, array, object, string and call workloads.
//! Run from the workspace root with or without --features snakedance.
use boa_engine::{Context, JsValue, Source};
use std::time::Instant;

const N: usize = 16384;

fn main() {
    println!("case,cold_ns,median_ns,p95_ns,native_pct,compile_ns,bailouts,checksum");
    for (name, src, inputs) in [
        (
            "ema",
            "(function(n){let x=0.75;for(let i=0;i<n;i++)x=x*0.99+0.01*i;return x;})",
            vec!["16384"],
        ),
        (
            "transform",
            "(function(p,n){let s=0;for(let i=0;i<n;i++)s+=p.scale*i+p.bias;return s;})",
            vec!["({scale:1.25,bias:-0.75})", "16384"],
        ),
        (
            "dense",
            "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s;})",
            vec!["(()=>{let a=[];for(let i=0;i<16384;i++)a.push(i/128);return a;})()"],
        ),
        (
            "dot",
            "(function(a,b,n){let s=0;for(let i=0;i<n;i++)s+=a[i]*b[i];return s;})",
            vec![
                "Float32Array.from({length:16384},(_,i)=>i/128)",
                "Float64Array.from({length:16384},(_,i)=>1/(i+1))",
                "16384",
            ],
        ),
        (
            "pixels",
            "(function(a,n){let s=0;for(let i=0;i<n;i++){let v=a[i];if(v>127)s+=v*0.5;else s-=v;}return s;})",
            vec!["Uint8Array.from({length:16384},(_,i)=>i*53)", "16384"],
        ),
        (
            "utf16",
            "(function(text,n){let s=0;for(let i=0;i<n;i++)s+=text.length/(i+1);return s;})",
            vec!["'가나다🎶 Wustite'", "16384"],
        ),
        (
            "records",
            "(function(rows){let s=0;for(let i=0;i<rows.length;i++)s+=rows[i].price;return s;})",
            vec!["Array.from({length:16384},(_,i)=>({price:i/4}))"],
        ),
    ] {
        bench(name, src, &inputs, N, 31);
    }
    for (name, n) in [
        ("properties/access", 150000),
        ("prototypes/chain", 300000),
        ("strings/concat", 10000),
    ] {
        let src = std::fs::read_to_string(format!("benches/scripts/{name}.js")).unwrap();
        bench(name, &format!("{src}\nmain;"), &[], n, 11);
    }
}

fn bench(name: &str, src: &str, inputs: &[&str], n: usize, samples: usize) {
    let ctx = &mut Context::default();
    ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    let args: Vec<JsValue> = inputs
        .iter()
        .map(|s| ctx.eval(Source::from_bytes(*s)).unwrap())
        .collect();
    let f = ctx
        .eval(Source::from_bytes(src))
        .unwrap()
        .as_object()
        .unwrap();
    #[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
    let stats = || {
        let fun = f
            .downcast_ref::<boa_engine::builtins::function::OrdinaryFunction>()
            .unwrap();
        if std::env::var_os("WUSTITE_DUMP").is_some() {
            eprintln!("{name}\n{}", fun.codeblock());
        }
        fun.codeblock()
            .jit_loop_stats()
            .fold((0u64, 0u128, 0u64), |(work, ns, b), s| {
                (
                    work + s.iterations.iter().sum::<u64>(),
                    ns + s.compile_ns.iter().sum::<u128>(),
                    b + s.bailouts,
                )
            })
    };
    #[cfg(not(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux")))]
    let stats = || (0u64, 0u128, 0u64);
    let run = |ctx: &mut Context| {
        f.call(&JsValue::undefined(), &args, ctx)
            .unwrap()
            .as_number()
            .unwrap()
    };
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    let t = Instant::now();
    let cold = run(ctx);
    let first = t.elapsed().as_nanos();
    ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    let expected = run(ctx);
    assert_eq!(cold.to_bits(), expected.to_bits(), "{name}");
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    for _ in 0..3 {
        assert_eq!(run(ctx).to_bits(), expected.to_bits(), "{name}");
    }
    let before = stats();
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let t = Instant::now();
        let result = run(ctx);
        times.push(t.elapsed().as_nanos());
        assert_eq!(result.to_bits(), expected.to_bits(), "{name}");
    }
    times.sort_unstable();
    let (work, ns, b) = stats();
    let pct = (work - before.0) as f64 * 100.0 / (n * samples) as f64;
    assert!(pct <= 100.0);
    println!(
        "{name},{first},{},{},{pct:.4},{ns},{b},{:016x}",
        times[samples / 2],
        times[(95 * samples).div_ceil(100) - 1],
        expected.to_bits()
    );
}
