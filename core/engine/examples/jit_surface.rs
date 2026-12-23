//! Compare guarded paths against the same functions with a finite VM budget.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
const INPUT: &str = r"
 const text='ab가😀x'.repeat(512), nums=Array.from({length:3072},(_,i)=>i%17);
 const rows=nums.map((x,i)=>i%2?{x,y:2}:{y:1,x});
 const scale=(k=>x=>x*k)(3);
 function codes(s){let n=0;for(let i=0;i<s.length;i++)n+=s.charCodeAt(i);return n}
 function chars(s){let n=0;for(let i=0;i<s.length;i++)if(s.charAt(i)==='가')n++;return n}
 function parts(s){let n=0;for(let i=0;i<s.length;i++)if(s.substring(i,i+1)==='x')n++;return n}
 function join(s){let n=0;for(let i=0;i<s.length;i++)n+=s[i].concat('a','b','c').length;return n}
 function keys(a,key){let n=0;for(let i=0;i<a.length;i++)n+=a[i][key];return n}
 function closed(a,f){let n=0;for(let i=0;i<a.length;i++)n+=f(a[i]);return n}
 function mapped(a){return a.map(x=>x*2+1)[2000]}
 function selected(a){return a.filter(x=>x>7).length}
 function reduced(a){return a.reduce((n,x)=>n+x,0)}
 function stack(a){let n=0,b=[];for(let i=0;i<a.length;i++){b.push(a[i]);n+=b.pop()}return n}
 function tiny(a){let n=0;for(let i=0;i<a.length;i++)n+=a[i];return n}
 ";

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use boa_engine::{Context, JsValue, Source, builtins::function::OrdinaryFunction};
    use std::io::Write as _;
    use std::time::Instant;
    let mut out = std::io::stdout().lock();
    let dump = std::env::args().any(|s| s == "--dump");
    let ctx = &mut Context::default();
    ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    ctx.eval(Source::from_bytes(INPUT))?;
    #[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
    if std::env::args().any(|v| v == "--cost") {
        let f = ctx.eval(Source::from_bytes("keys"))?.as_object().unwrap();
        let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
        let block = fun.codeblock();
        if std::env::args().any(|v| v == "--fixed") {
            assert!(block.set_jit_promotion_policy(boa_engine::vm::PromotionPolicy::Fixed));
        }
        let args = [
            ctx.eval(Source::from_bytes("rows.slice(0,128)"))?,
            boa_engine::js_string!("x").into(),
        ];
        let expected = f.call(&JsValue::undefined(), &args, ctx)?;
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let start = Instant::now();
        for _ in 0..140_000 {
            assert_eq!(f.call(&JsValue::undefined(), &args, ctx)?, expected);
        }
        let ns = start.elapsed().as_nanos();
        let st = block.jit_loop_stats().next().unwrap();
        let [a, b, c] = st.iterations;
        writeln!(out, "{ns},{a},{b},{c},{}", st.bailouts)?;
        return Ok(());
    }
    #[cfg(feature = "jit-timing")]
    let extra = ",compile_ns,emit_ns,image_bytes";
    #[cfg(not(feature = "jit-timing"))]
    let extra = "";
    if !dump {
        writeln!(
            out,
            "case,first_ns,warm_ns,sd_iters,graviton_iters,inferno_iters,bailouts,bits{extra}"
        )?;
    }
    for (name, args) in CASES {
        let f = ctx.eval(Source::from_bytes(name))?.as_object().unwrap();
        let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
        let block = fun.codeblock();
        if dump {
            writeln!(out, "{name}\n{block}")?;
            continue;
        }
        let values = ctx
            .eval(Source::from_bytes(&format!("[{args}]")))?
            .as_object()
            .unwrap();
        let len = values
            .get(boa_engine::js_string!("length"), ctx)?
            .as_i32()
            .unwrap();
        let args = (0..len)
            .map(|i| values.get(i, ctx))
            .collect::<Result<Vec<_>, _>>()?;
        let run = |ctx: &mut Context| -> Result<(u64, u128), Box<dyn std::error::Error>> {
            let t = Instant::now();
            let v = f.call(&JsValue::undefined(), &args, ctx)?;
            let ns = t.elapsed().as_nanos();
            Ok((v.as_number().unwrap().to_bits(), ns))
        };
        let reference = run(ctx)?.0;
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let (v, first) = run(ctx)?;
        assert_eq!(v, reference);
        let mut times = [0; 15];
        for t in &mut times {
            let (bits, ns) = run(ctx)?;
            assert_eq!(bits, reference, "{name}");
            *t = ns;
        }
        times.sort_unstable();
        let stats = block.jit_loop_stats().next().unwrap_or_default();
        let [sd, g, i] = stats.iterations;
        #[cfg(feature = "jit-timing")]
        let extra = timing(&stats);
        writeln!(
            out,
            "{name},{first},{},{sd},{g},{i},{},{reference:016x}{extra}",
            times[7], stats.bailouts
        )?;
        ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    }
    Ok(())
}
#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() {}

#[cfg(all(feature = "jit-timing", target_arch = "x86_64", target_os = "linux"))]
fn timing(stats: &boa_engine::vm::LoopStats) -> String {
    format!(
        ",{},{},{}",
        stats.compile_ns.iter().sum::<u128>(),
        stats.emit_ns.iter().sum::<u128>(),
        stats.image_bytes.iter().sum::<usize>()
    )
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
const CASES: [(&str, &str); 11] = [
    ("codes", "text"),
    ("chars", "text"),
    ("parts", "text"),
    ("join", "text"),
    ("keys", "rows,'x'"),
    ("closed", "nums,scale"),
    ("mapped", "nums"),
    ("selected", "nums"),
    ("reduced", "nums"),
    ("stack", "nums"),
    ("tiny", "nums.slice(0,256)"),
];
