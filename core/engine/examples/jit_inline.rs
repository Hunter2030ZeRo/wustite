//! Guarded calls on x86-64. Run each backend in its own process.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
const JS: &str = r"
const nums=Array.from({length:4096},(_,i)=>i%257-128);
const poly=x=>(((x*2+3)*4-5)*6+7)*8-9;
const bucket=(x,k)=>x%k;
const magnitude=(k=>x=>Math.abs(x-k))(3);
const clip=x=>Math.max(-30,Math.min(30,x));
function clamp(a){let s=0;for(let i=0;i<a.length;i++)s+=Math.max(-30,Math.min(30,a[i]));return s}
function upper(a){let s=0;for(let i=0;i<a.length;i++)s+=Math.max(a[i],i-2000);return s}
function lower(a){let s=0;for(let i=0;i<a.length;i++)s+=Math.min(a[i],42);return s}
function product(a){let s=0;for(let i=0;i<a.length;i++)s+=Math.imul(a[i],2654435761);return s}
function score(a,f){let s=0;for(let i=0;i<a.length;i++)s+=f(a[i]);return s}
function bins(a,f){let s=0;for(let i=0;i<a.length;i++)s+=f(a[i],17);return s}
function control(a){let s=0;for(let i=0;i<a.length;i++)s+=Math.abs(a[i]);return s}
";
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use boa_engine::{Context, JsValue, Source, builtins::function::OrdinaryFunction};
    use std::{io::Write as _, time::Instant};
    let mut out = std::io::stdout().lock();
    let dump = std::env::args().any(|s| s == "--dump");
    writeln!(
        out,
        "case,first_ns,warm_ns,compile_ns,sd,g,i,bailouts,inlined,bits"
    )?;
    for (name, func, callback) in [
        ("lower", "lower", ""),
        ("upper", "upper", ""),
        ("clamp", "clamp", ""),
        ("product", "product", ""),
        ("poly", "score", "poly"),
        ("bucket", "bins", "bucket"),
        ("magnitude", "score", "magnitude"),
        ("clip", "score", "clip"),
        ("control", "control", ""),
    ] {
        let ctx = &mut Context::default();
        ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
        ctx.eval(Source::from_bytes(JS))?;
        let f = ctx.eval(Source::from_bytes(func))?.as_object().unwrap();
        let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
        let block = fun.codeblock();
        let mut args = vec![ctx.eval(Source::from_bytes("nums"))?];
        if !callback.is_empty() {
            let v = ctx.eval(Source::from_bytes(callback))?;
            if dump {
                let obj = v.as_object().unwrap();
                let leaf = obj.downcast_ref::<OrdinaryFunction>().unwrap();
                writeln!(out, "{callback}\n{}", leaf.codeblock())?;
            }
            args.push(v);
        }
        if dump {
            writeln!(out, "{name}\n{block}")?;
            continue;
        }
        let call = |ctx: &mut Context| -> boa_engine::JsResult<u64> {
            Ok(f.call(&JsValue::undefined(), &args, ctx)?
                .as_number()
                .unwrap()
                .to_bits())
        };
        let reference = call(ctx)?;
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let t = Instant::now();
        let bits = call(ctx)?;
        let first = t.elapsed().as_nanos();
        assert_eq!(bits, reference, "{name}");
        let mut times = [0; 11];
        for ns in &mut times {
            let t = Instant::now();
            let result = call(ctx)?;
            *ns = t.elapsed().as_nanos();
            assert_eq!(result, reference, "{name}");
        }
        times.sort_unstable();
        let st = block.jit_loop_stats().next().unwrap();
        let [sd, g, i] = st.iterations;
        writeln!(
            out,
            "{name},{first},{},{},{sd},{g},{i},{},{},{bits:016x}",
            times[5],
            st.compile_ns.iter().sum::<u128>(),
            st.bailouts,
            st.inlined_calls
        )?;
    }
    Ok(())
}

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() {}
