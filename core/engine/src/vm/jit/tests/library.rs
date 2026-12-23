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

#[test]
fn compensated_sum_and_rms() {
    let ctx = &mut library();
    let sum = function(ctx, "ss.sum");
    let rms = function(ctx, "ss.rootMeanSquare");
    let data = eval(ctx, "Array.from({length:3072},(_,i)=>[1e16,1,-1e16][i%3])");
    assert_eq!(call(ctx, &sum, data), 1024.);
    let data = eval(ctx, "Array.from({length:2048},(_,i)=>i%2 ? -3 : 4)");
    assert_eq!(call(ctx, &rms, data), 12.5f64.sqrt());
    for (f, calls) in [(&sum, 2), (&rms, 1)] {
        let s = stats(f);
        assert!(s.number_iterations > 1900, "{s:?}");
        assert_eq!(s.inlined_calls, calls);
    }
}

#[test]
fn math_identity_checked_again_after_warmup() {
    let ctx = &mut library();
    let data = eval(ctx, "Array(1024).fill(-3)");
    let sum = function(ctx, "ss.sum");
    let rms = function(ctx, "ss.rootMeanSquare");
    assert_eq!(call(ctx, &sum, data.clone()), -3072.);
    assert_eq!(call(ctx, &rms, data.clone()), 3.);
    let before = [stats(&sum).number_iterations, stats(&rms).number_iterations];
    assert!(before.iter().all(|&n| n > 900));
    eval(
        ctx,
        "let gets=0, calls=0, original=Math, abs=Math.abs;
        Object.defineProperty(Math,'abs',{configurable:true,get(){gets++;return abs}});
        Math.pow=function(x,y){if(this!==original||x!==-3||y!==2)throw Error(); calls++;return 16}",
    );
    assert_eq!(call(ctx, &sum, data.clone()), -3072.);
    assert_eq!(call(ctx, &rms, data.clone()), 4.);
    assert_eq!(eval(ctx, "gets").as_number(), Some(2046.));
    assert_eq!(eval(ctx, "calls").as_number(), Some(1024.));
    assert_eq!(stats(&sum).number_iterations, before[0]);
    assert_eq!(stats(&rms).number_iterations, before[1]);
    eval(ctx, "Math={abs(){throw Error('new global')}}");
    assert!(sum.call(&JsValue::undefined(), &[data], ctx).is_err());
}

#[test]
fn library_matches_vm_across_numeric_inputs() {
    let ctx = &mut library();
    for name in [
        "sum",
        "sumSimple",
        "rootMeanSquare",
        "min",
        "max",
        "product",
    ] {
        let f = function(ctx, &format!("ss.{name}"));
        for input in [
            "Array.from({length:1024},(_,i)=>((37*i)%101-50)/7)",
            "Array(512).fill(-0)",
            "Array(512).fill(2).concat(Infinity,-Infinity)",
            "Array(512).fill(3).concat(NaN)",
            "Array(512).fill(0.25).concat('1')",
            "Array(512).fill(1).concat([,1])",
        ] {
            let data = eval(ctx, input);
            ctx.runtime_limits_mut().set_loop_iteration_limit(10000);
            let run = |ctx: &mut Context| {
                f.call(&JsValue::undefined(), std::slice::from_ref(&data), ctx)
                    .unwrap()
            };
            let expected = run(ctx);
            ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
            let result = run(ctx);
            // Extrema may return a string from mixed arrays. SameValue also
            // distinguishes signed zero and treats all NaNs as equal.
            assert!(
                JsValue::same_value(&result, &expected),
                "{name} {input}: {result:?} vs {expected:?}"
            );
        }
        assert!(stats(&f).number_iterations > 900, "{name}");
    }
}

#[test]
fn math_specialization_requires_original_methods_and_literal_two() {
    let ctx = &mut Context::default();
    let data = eval(ctx, "Array(1024).fill(-2.5)");
    for (expr, expected, inlined) in [
        ("Math.abs(a[i])", 2560., 1),
        ("Math.pow(a[i],2)", 6400., 1),
        ("Math.pow(a[i],3)", -16000., 0),
        ("Math.pow(a[i],i%2)", -768., 0),
    ] {
        let f = function(
            ctx,
            &format!("(function(a){{let s=0;for(let i=0;i<a.length;i++)s+={expr};return s}})"),
        );
        assert_eq!(call(ctx, &f, data.clone()), expected, "{expr}");
        assert_eq!(stats(&f).inlined_calls, inlined, "{expr}");
    }
    let f = function(
        ctx,
        "(function(a){const Math={abs(){return 7}};let s=0;for(let i=0;i<a.length;i++)s+=Math.abs(a[i]);return s})",
    );
    assert_eq!(call(ctx, &f, data), 7168.);
    assert_eq!(stats(&f).inlined_calls, 0);
}

#[cfg(feature = "jit-inferno")]
#[test]
fn reductions_cross_batch_boundaries() {
    let ctx = &mut library();
    for name in [
        "sum",
        "sumSimple",
        "min",
        "max",
        "rootMeanSquare",
        "product",
    ] {
        let f = function(ctx, &format!("ss.{name}"));
        for src in [
            "Float64Array.from({length:65539},(_,i)=>((i*71)%63-31)/9)",
            "Float64Array.from({length:65537},(_,i)=>[1e16,1,-1e16,-0,0,9][i%6])",
            "Float64Array.from({length:1025},(_,i)=>i===300?NaN:-0)",
        ] {
            let data = eval(ctx, src);
            ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
            let expected = call(ctx, &f, data.clone());
            ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
            let got = call(ctx, &f, data);
            assert!(
                got.to_bits() == expected.to_bits() || got.is_nan() && expected.is_nan(),
                "{name}: {src}"
            );
        }
        assert!(stats(&f).number_iterations > 130_000, "{name}");
    }
}

#[test]
fn covariance_and_unequal_views() {
    let ctx = &mut library();
    eval(
        ctx,
        "var xs = Array.from({length:2048}, (_,i)=>i%19), ys = xs.map(x=>3-x*2)",
    );
    let f = function(ctx, "ss.sampleCovariance");
    ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
    let expected = eval(ctx, "ss.sampleCovariance(xs,ys)");
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    assert_eq!(eval(ctx, "ss.sampleCovariance(xs,ys)"), expected);
    assert!(stats(&f).number_iterations > 1900);
    assert!(
        ctx.eval(Source::from_bytes("ss.sampleCovariance(xs,ys.slice(1))"))
            .is_err()
    );

    eval(
        ctx,
        "function dot(a,b){let s=0;for(let i=0;i<a.length;i++)s+=a[i]*b[i];return s}",
    );
    let dot = function(ctx, "dot");
    let expected = eval(ctx, "dot(xs,ys)");
    assert!(stats(&dot).number_iterations > 1900);
    assert_eq!(eval(ctx, "dot(xs,ys.concat(99))"), expected);
    assert!(
        eval(ctx, "dot(xs,ys.slice(1))")
            .as_number()
            .unwrap()
            .is_nan()
    );
    assert_eq!(eval(ctx, "dot(xs,ys)"), expected);
}

#[test]
fn pair_projection_rechecks_shapes_and_accessors() {
    let ctx = &mut Context::default();
    eval(
        ctx,
        "let rows=Array.from({length:2048},(_,i)=>i%2 ? {price:2,count:3} : {count:4,price:3});
        function total(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i].price*a[i].count;return s}",
    );
    let f = function(ctx, "total");
    assert_eq!(eval(ctx, "total(rows)").as_number(), Some(18432.));
    assert!(stats(&f).number_iterations > 1900);
    assert_eq!(
        eval(
            ctx,
            "rows[1]=Object.create({count:7}); rows[1].price=1; total(rows)"
        )
        .as_number(),
        Some(18433.)
    );
    assert_eq!(eval(ctx,"let hits=0; Object.defineProperty(rows[1301],'count',{get(){hits++;return 8}}); total(rows)").as_number(), Some(18443.));
    assert_eq!(eval(ctx, "hits").as_number(), Some(1.));
}

#[test]
fn unary_math_guards_and_number_semantics() {
    for name in ["sqrt", "floor", "ceil", "trunc", "fround"] {
        let ctx = &mut Context::default();
        let f = function(
            ctx,
            &format!(
                "(function(a){{let v=0;for(let i=0;i<a.length;i++)v=Math.{name}(a[i]);return v}})"
            ),
        );
        for x in [
            "4",
            "-0",
            "0",
            "-0.25",
            "-2.75",
            "3.5",
            "NaN",
            "Infinity",
            "-Infinity",
            "1e40",
            "1e-46",
            "16777217",
            "1.0000000596046448",
        ] {
            let data = eval(ctx, &format!("new Float64Array(512).fill({x})"));
            let expected = eval(ctx, &format!("Math.{name}({x})"));
            let result = f.call(&JsValue::undefined(), &[data], ctx).unwrap();
            assert!(
                JsValue::same_value(&result, &expected),
                "{name}({x}) {result:?}"
            );
        }
        let native = stats(&f).number_iterations;
        if matches!(name, "sqrt" | "fround")
            || (std::is_x86_feature_detected!("sse4.1")
                && std::env::var_os("WUSTITE_X64_BASELINE").is_none())
        {
            assert!(native > 400, "{name}");
        }
        eval(
            ctx,
            &format!(
                "let gets=0; Object.defineProperty(Math,'{name}',{{get(){{gets++;return x=>x+9}}}})"
            ),
        );
        let data = eval(ctx, "new Float64Array(512).fill(2)");
        assert_eq!(call(ctx, &f, data), 11.);
        assert_eq!(eval(ctx, "gets").as_number(), Some(512.));
        assert_eq!(stats(&f).number_iterations, native);
    }
}

#[test]
fn unary_math_preserves_coercion_and_arity() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=Math.sqrt(a[i]);return s})",
    );
    let data = eval(ctx, "Array(512).fill(9)");
    assert_eq!(call(ctx, &f, data), 1536.);
    assert!(stats(&f).number_iterations > 400);
    let data = eval(ctx, "let n=0;Array(512).fill({valueOf(){n++;return 4}})");
    assert_eq!(call(ctx, &f, data), 1024.);
    assert_eq!(eval(ctx, "n").as_number(), Some(512.));
    let f = function(
        ctx,
        "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=Math.sqrt(a[i],2);return s})",
    );
    let data = eval(ctx, "Array(512).fill(9)");
    assert_eq!(call(ctx, &f, data), 1536.);
    assert_eq!(stats(&f).inlined_calls, 0);
}

#[test]
fn row_lengths_keep_utf16_units_and_observe_accessors() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i].length;return s})",
    );
    for (input, expected) in [
        ("Array(512).fill('a😀한')", 2048.),
        ("Array(512).fill('')", 0.),
        ("Array(512).fill([0,1,2])", 1536.),
        ("Array(512).fill({length:2})", 1024.),
    ] {
        let data = eval(ctx, input);
        let before = stats(&f).number_iterations;
        assert_eq!(call(ctx, &f, data), expected);
        assert!(stats(&f).number_iterations > before, "{input}");
    }
    let data = eval(
        ctx,
        "let gets=0;Array(512).fill({get length(){gets++;return 4}})",
    );
    let before = stats(&f).number_iterations;
    assert_eq!(call(ctx, &f, data), 2048.);
    assert_eq!(eval(ctx, "gets").as_number(), Some(512.));
    assert_eq!(stats(&f).number_iterations, before);
    let data = eval(ctx, "Array(512).fill('abc').concat(null)");
    assert!(f.call(&JsValue::undefined(), &[data], ctx).is_err());
}
