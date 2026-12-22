//! Automatic JIT handoffs on fixed workloads. See docs/jit-measurements.md.
use boa_engine::{Context, JsValue, Source};
use std::{
    io::{self, Write as _},
    time::Instant,
};

const COMMON: [(&str, &str); 5] = [
    ("counter", "(function(n){let i=0;while(i<n)i++;return i;})"),
    (
        "branch",
        "(function(n){let s=0;for(let i=0;i<n;i++){if(s<10)s++;else s=0;}return s;})",
    ),
    (
        "ema",
        "(function(n){let s=0.75;for(let i=0;i<n;i++)s=s*0.99+i*0.01;return s;})",
    ),
    (
        "fields",
        "(function(n){let p={x:1.25,y:0.125};let s=0;for(let i=0;i<n;i++)s+=p.x*i+p.y;return s;})",
    ),
    (
        "callback",
        "(function(n){let f=x=>x*1.25-2;let s=0;for(let i=0;i<n;i++)s+=f(i);return s;})",
    ),
];
const EXPANDED: [(&str, &str); 5] = [
    (
        "bits",
        "(function(n){let s=0;for(let i=0;i<n;i++)s=(s+i)&65535;return s;})",
    ),
    (
        "shift",
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=(i<<5)>>>3;return s;})",
    ),
    (
        "u16",
        "(function(n){let a=new Uint16Array([1,2,3,65535]);let s=0;for(let i=0;i<n;i++)s+=a[i%4];return s;})",
    ),
    (
        "u32",
        "(function(n){let a=new Uint32Array([4294967295,2]);let s=0;for(let i=0;i<n;i++)s+=a[i%2];return s;})",
    ),
    (
        "predicate",
        "(function(n){let s=0;for(let i=0;i<n;i++){if(i===100)s+=5;else s++;}return s;})",
    ),
];

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "case,n,cold_ns,total_ns,warm_ns,t1_ns,t2_ns,t3_ns,t1_iters,t2_iters,t3_iters,decodes,reuse2,reuse3,bailouts,checksum,direct"
    )?;
    let tiny = std::env::args().any(|x| x == "--tiny");
    let short = std::env::args().any(|x| x == "--expanded");
    let expanded = short || std::env::args().any(|x| x == "--expanded-hot");
    let n = if tiny {
        512
    } else if short {
        16_384
    } else {
        1_000_000
    };
    let samples = if tiny { 640 } else { 21 };
    for (name, src) in if expanded { EXPANDED } else { COMMON } {
        let ctx = &mut Context::default();
        let f = ctx
            .eval(Source::from_bytes(src))
            .unwrap()
            .as_object()
            .unwrap();
        #[cfg(all(feature = "jit-graviton", target_arch = "x86_64", target_os = "linux"))]
        if std::env::args().any(|x| x == "--fixed") {
            let fun = f
                .downcast_ref::<boa_engine::builtins::function::OrdinaryFunction>()
                .unwrap();
            assert!(
                fun.codeblock()
                    .set_jit_promotion_policy(boa_engine::vm::PromotionPolicy::Fixed)
            );
        }
        let args = [JsValue::from(n)];
        let run = |ctx: &mut Context| {
            f.call(&JsValue::undefined(), &args, ctx)
                .unwrap()
                .as_number()
                .unwrap()
                .to_bits()
        };
        ctx.runtime_limits_mut().set_loop_iteration_limit(2_000_000);
        let reference = run(ctx);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let mut times = vec![0u128; samples];
        for elapsed in &mut times {
            let t = Instant::now();
            let actual = run(ctx);
            *elapsed = t.elapsed().as_nanos();
            assert_eq!(actual, reference, "{name}");
        }
        let total = times.iter().sum::<u128>();
        times[samples - 11..].sort_unstable();
        #[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
        {
            let fun = f
                .downcast_ref::<boa_engine::builtins::function::OrdinaryFunction>()
                .unwrap();
            let stats = fun.codeblock().jit_loop_stats().next().unwrap();
            let [ns1, ns2, ns3] = stats.compile_ns;
            let [work1, work2, work3] = stats.iterations;
            let [reuse2, reuse3] = stats.tier_reuses;
            writeln!(
                out,
                "{name},{n},{},{total},{},{ns1},{ns2},{ns3},{work1},{work2},{work3},{},{reuse2},{reuse3},{},{reference:016x},{}",
                times[0],
                times[samples - 6],
                stats.region_decodes,
                stats.bailouts,
                stats.direct_inferno
            )?;
        }
        #[cfg(not(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux")))]
        writeln!(
            out,
            "{name},{n},{},{total},{},0,0,0,0,0,0,0,0,0,0,0,{reference:016x},0",
            times[0],
            times[samples - 6]
        )?;
    }
    Ok(())
}
