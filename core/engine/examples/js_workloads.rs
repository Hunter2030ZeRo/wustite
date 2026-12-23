//! Reproducible Number, array, object, string and call workloads.
//! See docs/snakedance.md for pinned Number backend comparisons.
use boa_engine::{Context, JsValue, Source};
use std::io::{self, Write as _};
use std::time::Instant;

const N: usize = 16384;

#[cfg(all(feature = "jit-map-bench", target_arch = "x86_64", target_os = "linux"))]
#[path = "map_ablation/measure.rs"]
mod measure;

fn main() {
    #[cfg(all(feature = "jit-map-bench", target_arch = "x86_64", target_os = "linux"))]
    if std::env::args().any(|s| s == "--map-ablation") {
        measure::run();
        return;
    }
    #[cfg(all(feature = "jit-timing", target_arch = "x86_64", target_os = "linux"))]
    let extra = ",plan_ns,sd_emit_ns,gv_emit_ns,inf_emit_ns,sd_install_ns,gv_install_ns,inf_install_ns,installs,recycled,color_ns";
    #[cfg(not(all(feature = "jit-timing", target_arch = "x86_64", target_os = "linux")))]
    let extra = "";
    writeln!(io::stdout(),
        "case,cold_ns,median_ns,p95_ns,native_pct,compile_ns,bailouts,sd_iters,graviton_iters,inferno_iters,checksum{extra}"
    ).expect("write to stdout");
    if std::env::args().any(|arg| arg == "--lengths") {
        for (name, input) in [
            (
                "strings/length",
                "Array.from({length:16384},(_,i)=>i%2?'abc':'한😀a')",
            ),
            (
                "arrays/length",
                "Array.from({length:16384},(_,i)=>Array(i%8))",
            ),
        ] {
            bench(
                name,
                "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i].length;return s})",
                &[input],
                N,
                31,
            );
        }
        return;
    }
    if std::env::args().any(|arg| arg == "--math") {
        for name in ["sqrt", "floor", "ceil", "trunc", "fround"] {
            let src = format!(
                "(function(a){{let s=0;for(let i=0;i<a.length;i++)s+=Math.{name}(a[i]);return s}})"
            );
            let input = if name == "sqrt" {
                "Float64Array.from({length:16384},(_,i)=>i+0.25)"
            } else {
                "Float64Array.from({length:16384},(_,i)=>(i-8000)/7)"
            };
            bench(name, &src, &[input], N, 31);
        }
        return;
    }
    if std::env::args().any(|arg| arg == "--branches") {
        branches();
        return;
    }
    if std::env::args().any(|arg| arg == "--coverage") {
        coverage();
        return;
    }
    if std::env::args().any(|arg| arg == "--extended") {
        extended();
    }
    workloads(bench);
}

fn branches() {
    let pixels = "Uint8Array.from({length:16384},(_,i)=>i*53)";
    for (name, src) in [
        (
            "three_way",
            "(function(a){let s=0;for(let i=0;i<a.length;i++){let x=a[i];if(x<64)s+=x;else if(x<192)s-=x;else s+=1;}return s;})",
        ),
        (
            "two_diamonds",
            "(function(a){let s=0;for(let i=0;i<a.length;i++){let x=a[i];if(x>32)s+=x;if(x>160)s-=2;}return s;})",
        ),
        (
            "four_way",
            "(function(a){let s=0;for(let i=0;i<a.length;i++){let x=a[i];if(x<64)s+=x;else if(x<128)s-=x;else if(x<192)s+=1;else s-=1;}return s;})",
        ),
    ] {
        bench(name, src, &[pixels], N, 31);
    }
}

fn coverage() {
    for (name, src, inputs) in [
        (
            "blend",
            "(function(dst,a,b){for(let i=0;i<a.length;i++)dst[i]=a[i]+b[i]*2;return dst[16383];})",
            vec![
                "Array(16384).fill(0)",
                "Array(16384).fill(1)",
                "Array(16384).fill(2)",
            ],
        ),
        (
            "reduce_field",
            "(function(o,a){o.sum=0;for(let i=0;i<a.length;i++)o.sum+=a[i]*o.scale;return o.sum;})",
            vec!["({sum:0,scale:0.25})", "Array(16384).fill(2)"],
        ),
        (
            "float32_write",
            "(function(dst){let sum=0;for(let i=0;i<dst.length;i++){dst[i]=i*1.1;sum+=dst[i];}return sum;})",
            vec!["new Float32Array(16384)"],
        ),
        (
            "clamp_pixels",
            "(function(dst,src){for(let i=0;i<src.length;i++)dst[i]=src[i]*1.5-20;return dst[16383];})",
            vec![
                "new Uint8ClampedArray(16384)",
                "Uint8Array.from({length:16384},(_,i)=>i)",
            ],
        ),
        (
            "literal_scan",
            "(function(s){let n=0;for(let i=0;i<s.length;i++){if(s[i]==='가')n++;}return n;})",
            vec!["'가😀a'.repeat(4096)"],
        ),
        (
            "logical_not",
            "(function(a){let n=0;for(let i=0;i<a.length;i++){if(!a[i])n++;}return n;})",
            vec!["Array.from({length:16384},(_,i)=>i%2)"],
        ),
        (
            "predicate",
            "(function(f){let s=0;for(let i=0;i<16384;i++){if(f(i))s+=i;else s-=1;}return s;})",
            vec!["(x=>x*2+3<8000)"],
        ),
    ] {
        bench(name, src, &inputs, N, 31);
    }
}

fn extended() {
    for (name, src, inputs) in [
        (
            "eight_shapes",
            "(function(rows){let s=0;for(let i=0;i<rows.length;i++)s+=rows[i].price;return s;})",
            vec!["Array.from({length:16384},(_,i)=>({['p'+(i%8)]:i, price:i/4}))"],
        ),
        (
            "string_units",
            "(function(x){let n=0;for(let i=0;i<x.length;i++){if(x[i]===x[0])n++;}return n;})",
            vec!["'가😀가'.repeat(4096)"],
        ),
        (
            "store_array",
            "(function(a){for(let i=0;i<a.length;i++)a[i]=i*1.25;return a[16383];})",
            vec!["Array(16384).fill(0)"],
        ),
        (
            "store_field",
            "(function(o){for(let i=0;i<16384;i++)o.x=i*1.25;return o.x;})",
            vec!["({x:0})"],
        ),
        (
            "binary_callback",
            "(function(f){let s=0;for(let i=0;i<16384;i++)s+=f(i+1,i*2);return s;})",
            vec!["((x,y)=>x*3-y)"],
        ),
    ] {
        bench(name, src, &inputs, N, 31);
    }
}

fn workloads(mut bench: impl FnMut(&str, &str, &[&str], usize, usize)) {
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
            "callback",
            "(function(f,n){let s=0;for(let i=0;i<n;i++)s+=f(i);return s;})",
            vec!["(x=>x*1.25-2)", "16384"],
        ),
        (
            "rows/callback",
            "(function(f,a){let s=0;for(let i=0;i<a.length;i++)s+=f(a[i]);return s;})",
            vec![
                "(o=>o.x+o.y)",
                "Array.from({length:16384},(_,i)=>i%2?{x:i,y:1.5}:{y:1,x:i/2})",
            ],
        ),
        (
            "remainder",
            "(function(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i%5];return s;})",
            vec!["[1,3,5,7,9]", "16384"],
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
        ("properties/access", 150_000),
        ("prototypes/chain", 300_000),
        ("strings/concat", 10000),
    ] {
        let src = std::fs::read_to_string(format!("benches/scripts/{name}.js")).unwrap();
        bench(name, &format!("{src}\nmain;"), &[], n, 11);
    }
}

fn warmups(name: &str) -> usize {
    // Allow adaptive promotion while keeping the interpreter-only control short.
    if name == "strings/concat" {
        3
    } else if std::env::args().any(|arg| arg == "--hot") {
        768
    } else if std::env::args().any(|arg| arg == "--mid") {
        // Sample while medium-length loops normally reside in Graviton.
        32
    } else {
        3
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
        if std::env::var_os("WUSTITE_MAP_STATS").is_some() {
            let map = fun.codeblock().structure_map();
            writeln!(
                io::stderr(),
                "{name},{},{},{}",
                map.storage_bytes(),
                map.instruction_facts().len(),
                map.operation_sites().len()
            )
            .expect("write to stderr");
        }
        if std::env::var_os("WUSTITE_DUMP").is_some() {
            writeln!(io::stderr(), "{name}\n{}", fun.codeblock()).expect("write to stderr");
        }
        fun.codeblock()
            .jit_loop_stats()
            .fold(([0u64; 3], 0u128, 0u64), |(mut work, ns, b), s| {
                for (total, n) in work.iter_mut().zip(s.iterations) {
                    *total += n;
                }
                (work, ns + s.compile_ns.iter().sum::<u128>(), b + s.bailouts)
            })
    };
    #[cfg(not(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux")))]
    let stats = || ([0u64; 3], 0u128, 0u64);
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
    for _ in 0..warmups(name) {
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
    let counts: [u64; 3] = std::array::from_fn(|i| work[i] - before.0[i]);
    let [sd, graviton, inferno] = counts;
    #[cfg(feature = "jit-number-bench")]
    validate_pinned(name, counts, ns, before.1);
    #[cfg(all(feature = "jit-timing", target_arch = "x86_64", target_os = "linux"))]
    let extra = phase_data(&f);
    #[cfg(not(all(feature = "jit-timing", target_arch = "x86_64", target_os = "linux")))]
    let extra = "";
    let pct = native_percentage(&counts, n, samples);
    writeln!(
        io::stdout(),
        "{name},{first},{},{},{pct:.4},{ns},{b},{sd},{graviton},{inferno},{:016x}{extra}",
        times[samples / 2],
        times[(95 * samples).div_ceil(100) - 1],
        expected.to_bits()
    )
    .expect("write to stdout");
}

fn native_percentage(counts: &[u64; 3], n: usize, samples: usize) -> f64 {
    let native = u32::try_from(counts.iter().sum::<u64>())
        .expect("native iteration count exceeds benchmark range");
    let total = n
        .checked_mul(samples)
        .and_then(|count| u32::try_from(count).ok())
        .expect("workload iteration count exceeds benchmark range");
    let pct = f64::from(native) * 100.0 / f64::from(total);
    assert!(pct <= 100.0);
    pct
}

#[cfg(feature = "jit-number-bench")]
fn validate_pinned(name: &str, counts: [u64; 3], ns: u128, before: u128) {
    #[cfg(target_arch = "x86_64")]
    let rounding = std::is_x86_feature_detected!("sse4.1");
    #[cfg(not(target_arch = "x86_64"))]
    let rounding = false;
    let backend = std::env::var("WUSTITE_NUMBER_BACKEND").unwrap_or_else(|_| "snakedance".into());
    let tier = ["snakedance", "graviton", "inferno"]
        .iter()
        .position(|s| *s == backend)
        .expect("invalid backend");
    let calls = matches!(
        name,
        "properties/access"
            | "callback"
            | "rows/callback"
            | "binary_callback"
            | "predicate"
            | "sqrt"
            | "floor"
            | "ceil"
            | "trunc"
            | "fround"
    );
    let supported = name != "strings/concat"
        && (!matches!(name, "floor" | "ceil" | "trunc") || rounding)
        && !(calls && std::env::var_os("WUSTITE_NO_INLINE").is_some());
    assert_eq!(counts[tier] > 0, supported, "{backend} {name} {counts:?}");
    assert_eq!(counts[tier], counts.iter().sum::<u64>(), "{backend} {name}");
    assert_eq!(ns, before, "compilation in timed samples: {name}");
}

#[cfg(all(feature = "jit-timing", target_arch = "x86_64", target_os = "linux"))]
fn phase_data(f: &boa_engine::JsObject) -> String {
    use std::fmt::Write as _;
    let mut totals = [0u128; 10];
    let fun = f
        .downcast_ref::<boa_engine::builtins::function::OrdinaryFunction>()
        .unwrap();
    for s in fun.codeblock().jit_loop_stats() {
        totals[0] += s.plan_ns;
        for i in 0..3 {
            totals[i + 1] += s.emit_ns[i];
            totals[i + 4] += s.install_ns[i];
            totals[7] += u128::from(s.installs[i]);
            totals[8] += u128::from(s.recycled[i]);
        }
        totals[9] += s.color_ns;
    }
    let mut line = String::new();
    for value in totals {
        write!(&mut line, ",{value}").unwrap();
    }
    line
}
