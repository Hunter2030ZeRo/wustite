//! Automatic JIT handoffs on fixed workloads. See docs/jit-measurements.md.
use boa_engine::{Context, JsValue, Source};
use std::{
    io::{self, Write as _},
    time::Instant,
};

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "case,n,cold_ns,total_ns,warm_ns,t1_ns,t2_ns,t3_ns,t1_iters,t2_iters,t3_iters,decodes,reuse2,reuse3,bailouts,checksum"
    )?;
    let short = std::env::args().any(|x| x == "--expanded");
    let expanded = short || std::env::args().any(|x| x == "--expanded-hot");
    let shared = [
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
    let extra = [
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
    let n = if short { 16_384 } else { 1_000_000 };
    for (name, src) in if expanded { extra } else { shared } {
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
                .as_number()
                .unwrap()
                .to_bits()
        };
        ctx.runtime_limits_mut().set_loop_iteration_limit(2_000_000);
        let reference = run(ctx);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let mut times = [0u128; 21];
        for elapsed in &mut times {
            let t = Instant::now();
            let actual = run(ctx);
            *elapsed = t.elapsed().as_nanos();
            assert_eq!(actual, reference, "{name}");
        }
        let total = times.iter().sum::<u128>();
        times[10..].sort_unstable();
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
                "{name},{n},{},{total},{},{ns1},{ns2},{ns3},{work1},{work2},{work3},{},{reuse2},{reuse3},{},{reference:016x}",
                times[0], times[15], stats.region_decodes, stats.bailouts
            )?;
        }
        #[cfg(not(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux")))]
        writeln!(
            out,
            "{name},{n},{},{total},{},0,0,0,0,0,0,0,0,0,0,0,{reference:016x}",
            times[0], times[15]
        )?;
    }
    Ok(())
}
