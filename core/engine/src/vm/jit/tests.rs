use super::{
    LoopStats,
    compiler::Code,
    lowering::{LIMIT, Op, Plan},
};
use crate::{Context, JsObject, JsValue, Source, builtins::function::OrdinaryFunction};

fn function(ctx: &mut Context, source: &str) -> JsObject {
    ctx.eval(Source::from_bytes(source))
        .unwrap()
        .as_object()
        .unwrap()
}

fn stats(f: &JsObject) -> LoopStats {
    f.downcast_ref::<OrdinaryFunction>()
        .unwrap()
        .codeblock()
        .jit_loop_stats()
        .next()
        .unwrap()
}

fn call(ctx: &mut Context, f: &JsObject, n: impl Into<JsValue>) -> f64 {
    f.call(&JsValue::undefined(), &[n.into()], ctx)
        .unwrap()
        .as_number()
        .unwrap()
}

const SUM: &str = "(function(n){let x=0;for(let i=0;i<n;i++){x+=i;}return x;})";
const COUNT: &str = "(function(n){let x=0;while(x<n)x++;return x;})";

#[test]
fn for_loop_and_zero_trip_exit() {
    let ctx = &mut Context::default();
    let f = function(ctx, SUM);
    for n in [0, 1, 20, 33, 34, 128, 1000, 65536, 1, 2] {
        assert_eq!(call(ctx, &f, n), f64::from(n) * f64::from(n - 1) / 2.);
    }
    assert!(stats(&f).iterations[0] > 0);
}

#[test]
fn promote_and_resume_after_batch() {
    let ctx = &mut Context::default();
    let f = function(ctx, COUNT);
    assert_eq!(call(ctx, &f, 9_000_000), 9_000_000.);
    let totals = stats(&f).iterations;
    assert!(totals[0] > 0);
    #[cfg(feature = "jit-cranelift")]
    assert!(totals[1] > 0);
    #[cfg(feature = "jit-llvm")]
    assert!(totals[2] > 0);
    assert!(totals.iter().sum::<u64>() < 9_000_000);
    assert!(totals.iter().sum::<u64>() > 8_999_500);
}

#[test]
fn overflow_replays_original_state() {
    let ctx = &mut Context::default();
    let f = function(ctx, SUM);
    assert_eq!(call(ctx, &f, 100_000), 4_999_950_000.);
    assert_eq!(stats(&f).bailouts, 1);
}

#[test]
fn type_change_and_runtime_limit() {
    let ctx = &mut Context::default();
    let f = function(ctx, COUNT);
    assert_eq!(call(ctx, &f, 256), 256.);
    let before = stats(&f).iterations;
    assert_eq!(call(ctx, &f, 257.5), 258.);
    assert_eq!(stats(&f).iterations, before);
    assert!(stats(&f).bailouts > 0);
    ctx.runtime_limits_mut().set_loop_iteration_limit(100);
    assert!(f.call(&JsValue::undefined(), &[101.into()], ctx).is_err());
    assert_eq!(stats(&f).iterations, before);
}

#[test]
fn side_effects_never_replayed() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let o={a:0};for(let i=0;i<n;i++)o.a++;return o.a;})",
    );
    assert_eq!(call(ctx, &f, 2000), 2000.);
    assert_eq!(stats(&f).compile_ns, [0; 3]);
}

#[test]
fn nested_loops_in_emission_order() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let x=0;for(let i=0;i<4;i++)for(let j=0;j<n;j++)x++;return x;})",
    );
    assert_eq!(call(ctx, &f, 2000), 8000.);
    let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
    let offsets = fun.codeblock().loop_offsets().collect::<Vec<_>>();
    assert_eq!(offsets.len(), 2);
    assert!(offsets[1].0 < offsets[0].0 && offsets[0].1 < offsets[1].1);
    assert!(stats(&f).iterations[0] > 0);
}

#[test]
fn six_slots_aliases_and_signed_overflow() {
    use Op::{Add, ExitGe, Mov, Set, Step, Sub};
    let plan = Plan {
        regs: (0..6).collect(),
        ops: Box::new([
            ExitGe(0, 1),
            Set(5, -7),
            Mov(4, 5),
            Sub(4, 3, 4),
            Add(2, 4, 2),
            Step(0, 0, 1),
        ]),
    };
    let check = |code: &Code| {
        let mut frame = [-2, 2, 0, 3, 0, 0];
        assert_eq!(code.run(&mut frame), 4);
        assert_eq!(frame, [2, 2, 40, 3, 10, -7]);
        assert_eq!(code.run(&mut [0, 1, i32::MAX, 3, 0, 0]), -1);
        assert_eq!(code.run(&mut [0, 1, 0, i32::MAX, 0, 0]), -1);
        assert_eq!(code.run(&mut [0, LIMIT + 2, 0, 3, 0, 0]), LIMIT);
    };
    let code = Code::compile(&plan).unwrap();
    check(&code);
    #[cfg(feature = "jit-cranelift")]
    {
        let clif = code.promote(&plan).unwrap();
        check(&clif);
        #[cfg(feature = "jit-llvm")]
        check(&clif.promote(&plan).unwrap());
    }
}

#[test]
fn compare_with_interpreter_across_input_changes() {
    let ctx = &mut Context::default();
    let f = function(ctx, SUM);
    for n in [300., 0., -3., 350., 38.75, 65_535., 64., 65537., 40.] {
        ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
        let reference = call(ctx, &f, n);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        assert_eq!(call(ctx, &f, n).to_bits(), reference.to_bits());
    }
    assert!(stats(&f).iterations[0] > 0);
}

#[test]
fn negative_zero_does_not_become_positive_zero() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(x){let i=0;while(i<100){x=x-0;i++;}return x;})",
    );
    assert_eq!(call(ctx, &f, 12), 12.);
    assert!(stats(&f).iterations[0] > 0);
    let before = stats(&f).iterations;
    assert_eq!(call(ctx, &f, -0.0).to_bits(), (-0.0_f64).to_bits());
    assert_eq!(stats(&f).iterations, before);
}
