//! Compare metadata and admission strategies using the same binary and JS inputs.
use boa_engine::{Context, JsValue, Source, builtins::function::OrdinaryFunction, script::Script};
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::time::Instant;

pub(super) fn run() {
    writeln!(io::stdout(),
        "case,sample,parse_ns,frontend_ns,setup_ns,first_ns,total_ns,prepare_ns,compile_ns,warm_ns,bytes,iterations,exits,bailouts,inlined,code,warm_code,warm_iterations,checksum,admitted_at,decodes,reuses,early,remaining,saving_ns,estimate_ns"
    ).expect("write to stdout");
    super::workloads(measure);
    measure(
        "short",
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=i;return s;})",
        &["16"],
        16,
        31,
    );
    measure(
        "sum32",
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=i;return s;})",
        &["32"],
        32,
        31,
    );
    measure(
        "call32",
        "(function(f,n){let s=0;for(let i=0;i<n;i++)s+=f(i);return s;})",
        &["(x=>x*1.25-2)", "32"],
        32,
        31,
    );
    measure(
        "chain32",
        "(function(p){let s=0;for(let i=0;i<32;i++)s+=p.a+p.b+p.c+p.d;return s;})",
        &["(()=>{let p={a:1.25,b:2,c:3,d:4};for(let i=0;i<12;i++)p=Object.create(p);return p;})()"],
        32,
        31,
    );
    measure(
        "fields32",
        "(function(p){let s=0;for(let i=0;i<32;i++)s+=p.scale*i+p.bias;return s;})",
        &["({scale:1.25,bias:-0.75})"],
        32,
        31,
    );
    measure(
        "first_hot",
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=i;return s;})",
        &["64"],
        64,
        31,
    );
    measure(
        "trace",
        "(function(n){let s=0;for(let i=0;i<n;i++){if(i<20000)s+=i;else s--;}return s;})",
        &["16384"],
        16384,
        31,
    );
    measure(
        "widen",
        "(function(n){let x=0,s=0;for(let i=0;i<n;i++){if(x<1){s+=i;x++;}else{x--;s--;}}return s;})",
        &["8192"],
        8192,
        31,
    );
    let mut src = String::from("(function(n){");
    for i in 0..64 {
        write!(
            src,
            "function cold{i}(p){{let s=0;for(let j=0;j<p;j++)s+=j*{i};return s;}}"
        )
        .expect("writing JavaScript to a string cannot fail");
    }
    src.push_str("let s=0;for(let i=0;i<n;i++)s+=i;return s;})");
    measure("cold64", &src, &["64"], 64, 31);
    let mut src = String::from("(function(n){let s=0;");
    for i in 0..12 {
        write!(src, "for(let j=0;j<n;j++)s+=j*{i};")
            .expect("writing JavaScript to a string cannot fail");
    }
    src.push_str("return s;})");
    measure("loops12", &src, &["128"], 1536, 31);
}

fn measure(name: &str, src: &str, inputs: &[&str], n: usize, samples: usize) {
    let mut reference = None;
    for sample in 0..=7 {
        let ctx = &mut Context::default();
        ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
        let args: Vec<_> = inputs
            .iter()
            .map(|s| ctx.eval(Source::from_bytes(*s)).unwrap())
            .collect();
        let start = Instant::now();
        let script = Script::parse(Source::from_bytes(src), None, ctx).unwrap();
        let parsed = start.elapsed().as_nanos();
        let root = script.codeblock(ctx).unwrap();
        let compiled = start.elapsed().as_nanos();
        let f = script.evaluate(ctx).unwrap().as_object().unwrap();
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let ready = start.elapsed().as_nanos();
        let call = |ctx: &mut Context| {
            f.call(&JsValue::undefined(), &args, ctx)
                .unwrap()
                .as_number()
                .unwrap()
                .to_bits()
        };
        let result = call(ctx);
        let total = start.elapsed().as_nanos();
        if sample == 0 {
            ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
            reference = Some(call(ctx));
            assert_eq!(Some(result), reference, "{name}");
            continue;
        }
        assert_eq!(Some(result), reference, "{name}");
        let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
        let code = fun.codeblock();
        let bytes = root.jit_script_metadata_bytes();
        let mut prepare = 0;
        let mut jit = 0;
        let mut exits = 0;
        let mut bailouts = 0;
        let mut inlined = 0;
        let mut iterations = 0;
        let (mut decodes, mut reuses, mut early) = (0, 0, 0);
        let first = code.jit_loop_stats().next().unwrap_or_default();
        let admitted = first.admitted_at;
        let (remaining, saving, estimate) = first.forecast.unwrap_or_default();
        for s in code.jit_loop_stats() {
            decodes += s.region_decodes;
            reuses += s.region_reuses;
            early += u32::from((1..33).contains(&s.admitted_at));
            prepare += s.prepare_ns;
            jit += s.compile_ns[0];
            exits += s.side_exits;
            bailouts += s.bailouts;
            inlined += s.inlined_calls;
            iterations += s.iterations[0];
        }
        assert!(iterations <= n as u64);
        let hash = code.jit_code_fingerprint();
        let mut warm_hash = 0;
        let mut warm_iterations = 0;
        let warm = if sample == 1 {
            for _ in 0..3 {
                assert_eq!(call(ctx), result);
            }
            warm_hash = code.jit_code_fingerprint();
            let work = || code.jit_loop_stats().map(|s| s.iterations[0]).sum::<u64>();
            let before = work();
            let mut times = Vec::with_capacity(samples);
            for _ in 0..samples {
                let t = Instant::now();
                let v = call(ctx);
                times.push(t.elapsed().as_nanos());
                assert_eq!(v, result);
            }
            times.sort_unstable();
            warm_iterations = work() - before;
            assert_eq!(code.jit_code_fingerprint(), warm_hash, "recompile {name}");
            times[samples / 2].to_string()
        } else {
            String::new()
        };
        writeln!(io::stdout(),
            "{name},{sample},{parsed},{},{},{},{total},{prepare},{jit},{warm},{bytes},{iterations},{exits},{bailouts},{inlined},{hash:016x},{warm_hash:016x},{warm_iterations},{result:016x},{admitted},{decodes},{reuses},{early},{remaining},{saving},{estimate}",
            compiled - parsed,
            ready - compiled,
            total - ready
        ).expect("write to stdout");
    }
}
