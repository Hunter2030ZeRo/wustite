//! Exercise the library's own bytecode, including fallback after warmup.
use super::{Context, JsValue, Source, call, function, stats};

fn library() -> Context {
    let mut ctx = Context::default();
    ctx.eval(Source::from_bytes(include_str!(
        "../../../../tests/assets/simple-statistics/simple-statistics.min.js"
    )))
    .unwrap();
    ctx
}

fn eval(ctx: &mut Context, js: &str) -> JsValue {
    ctx.eval(Source::from_bytes(js)).unwrap()
}

#[test]
fn extrema_short_circuit() {
    let ctx = &mut library();
    let data = eval(ctx, "Array.from({length:2048},(_,i)=>i%2 ? i : -i)");
    for (name, expected) in [("max", 2047.), ("min", -2046.)] {
        let f = function(ctx, &format!("ss.{name}"));
        assert_eq!(call(ctx, &f, data.clone()), expected);
        assert!(stats(&f).number_iterations > 1900, "{name}");
        let data = eval(ctx, "Array(512).fill(0).concat(NaN, -0)");
        assert_eq!(call(ctx, &f, data).to_bits(), 0);
        let data = eval(ctx, "Array(512).fill(NaN).concat(5)");
        assert!(call(ctx, &f, data).is_nan());
        assert!(
            f.call(&JsValue::undefined(), &[eval(ctx, "[]")], ctx)
                .is_err()
        );
    }
}

#[test]
fn logical_operators_preserve_values() {
    let ctx = &mut Context::default();
    for (op, expected) in [("||", 1536.), ("&&", 512.)] {
        let f = function(
            ctx,
            &format!("(function(a){{let s=0;for(let i=0;i<a.length;i++)s+=a[i] {op} 1;return s}})"),
        );
        let data = eval(ctx, "Array.from({length:1024},(_,i)=>i%2 ? 2 : 0)");
        assert_eq!(call(ctx, &f, data), expected);
        assert!(stats(&f).number_iterations > 900, "{op}");
    }
}
