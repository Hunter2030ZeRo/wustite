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

#[test]
fn simple_sum_and_number_guard() {
    let ctx = &mut library();
    let f = function(ctx, "ss.sumSimple");
    let data = eval(ctx, "Array(2048).fill(1.25)");
    assert_eq!(call(ctx, &f, data), 2560.);
    let native = stats(&f).number_iterations;
    assert!(native > 1900);
    for item in ["'3'", "null", "true", "{}", "1n", "undefined"] {
        let data = eval(ctx, &format!("Array(1024).fill(1).concat({item})"));
        assert!(call(ctx, &f, data).is_nan(), "{item}");
    }
    assert_eq!(stats(&f).number_iterations, native);
    let data = eval(
        ctx,
        "let reads=0, a=Array(1024).fill(1);Object.defineProperty(a,800,{get(){reads++;return '3'}});a",
    );
    assert!(call(ctx, &f, data).is_nan());
    assert_eq!(eval(ctx, "reads").as_number(), Some(1.));
}

#[test]
fn cold_return_replays_once() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "let exits=0;(function(a){let s=0;for(let i=0;i<a.length;i++){if(a[i]===0)return (++exits,s);s+=a[i]}return -1})",
    );
    let data = eval(ctx, "Array(2048).fill(1).concat(0)");
    assert_eq!(call(ctx, &f, data), 2048.);
    assert_eq!(eval(ctx, "exits").as_number(), Some(1.));
    assert!(stats(&f).recovered_iterations > 1900);
}
