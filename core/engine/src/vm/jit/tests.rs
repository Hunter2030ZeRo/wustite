use super::{
    LoopStats,
    compiler::Code,
    lowering::{Frame, LIMIT, Op, Plan, SLOTS},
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
    #[cfg(feature = "jit-graviton")]
    assert!(
        f.downcast_ref::<OrdinaryFunction>()
            .unwrap()
            .codeblock()
            .set_jit_promotion_policy(super::PromotionPolicy::Fixed)
    );
    assert_eq!(call(ctx, &f, 9_000_000), 9_000_000.);
    let totals = stats(&f).iterations;
    assert!(totals[0] > 0);
    #[cfg(feature = "jit-graviton")]
    assert_eq!(totals[0], 262_144);
    #[cfg(feature = "jit-graviton")]
    assert!(totals[1] > 0);
    #[cfg(feature = "jit-inferno")]
    assert_eq!(totals[1], 8_388_608);
    assert_eq!(stats(&f).direct_inferno, 0);
    #[cfg(feature = "jit-inferno")]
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
    assert!(stats(&f).number_iterations > 1900);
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
    use Op::{Add, Branch, Mov, Set, Step, Sub};
    let plan = Plan::freeze(
        (0..6).collect(),
        Box::default(),
        Box::new([
            Branch {
                a: 0,
                b: 1,
                lt: false,
                target: super::lowering::Target::Done,
            },
            Set(5, -7),
            Mov(4, 5),
            Sub(4, 3, 4),
            Add(2, 4, 2),
            Step(0, 0, 1),
        ]),
    )
    .unwrap();
    let check = |code: &Code| {
        let init = |values: [i32; 6]| {
            let mut frame: Frame = [0; SLOTS];
            frame[..6].copy_from_slice(&values);
            frame
        };
        let mut frame = init([-2, 2, 0, 3, 0, 0]);
        assert_eq!(code.run(&mut frame), 4);
        assert_eq!(frame[..6], [2, 2, 40, 3, 10, -7]);
        assert_eq!(code.run(&mut init([0, 1, i32::MAX, 3, 0, 0])), -1);
        assert_eq!(code.run(&mut init([0, 1, 0, i32::MAX, 0, 0])), -1);
        assert_eq!(code.run(&mut init([0, LIMIT + 2, 0, 3, 0, 0])), LIMIT);
    };
    let code = Code::compile(&plan).unwrap();
    check(&code);
    #[cfg(feature = "jit-graviton")]
    {
        let graviton = Code::upper(&plan, 1).unwrap();
        check(&graviton);
        #[cfg(feature = "jit-inferno")]
        check(&Code::upper(&plan, 2).unwrap());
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

#[test]
fn trace_commits_prefix_and_cold_property_write_once() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){
        let x=0; const o={calls:0};
        for(let i=0;i<n;i++){x++; if(i<999){x++;}else{o.calls++;}}
        return 10000*o.calls+x;
    })",
    );
    assert_eq!(call(ctx, &f, 1000), 11999.);
    let s = stats(&f);
    assert_eq!(s.trace_compilations, 1, "{s:?}");
    assert!(s.trace_iterations > 900);
    assert_eq!(s.side_exits, 1);
    assert!(s.last_exit_pc.is_some());
    assert_eq!(s.region_compilations, 0);
    ctx.runtime_limits_mut().set_loop_iteration_limit(2000);
    let reference = call(ctx, &f, 1050);
    assert_eq!(reference, 51. * 10000. + 1050. + 999.);
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    assert_eq!(call(ctx, &f, 1050), reference);
    assert_eq!(stats(&f).region_compilations, 0);
}

#[test]
fn trace_inverted_branch_and_guard_at_last_iteration() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let x=0; for(let i=0;i<n;i++){if(i>=999){x--;}else{x++;}} return x;})",
    );
    assert_eq!(call(ctx, &f, 1000), 998.);
    let s = stats(&f);
    assert_eq!(s.trace_compilations, 1, "{s:?}");
    assert_eq!(s.side_exits, 1);
    assert_eq!(s.region_compilations, 0);
    assert_eq!(call(ctx, &f, 30), 30.);
}

#[test]
fn alternating_paths_merge_and_promote() {
    use super::structure_map::local::{Policy, policy};
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let x=0;for(let i=0;i<n;i++){if(x<1)x++;else x--;}return x;})",
    );
    assert_eq!(call(ctx, &f, 9_000_001), 1.);
    let s = stats(&f);
    assert_eq!(s.trace_compilations, 1, "{s:?}");
    assert_eq!(s.region_compilations, 1, "{s:?}");
    assert_eq!(s.side_exits, 4);
    if policy() != Policy::Direct {
        assert_eq!(s.region_decodes, u32::from(policy() != Policy::Eager));
        assert_eq!(s.region_reuses, 2);
    }
    assert_eq!(
        s.tier_reuses,
        [
            u32::from(cfg!(feature = "jit-graviton")),
            u32::from(cfg!(feature = "jit-inferno"))
        ]
    );
    assert!(s.iterations.iter().sum::<u64>() > 8_999_500);
    #[cfg(feature = "jit-graviton")]
    assert!(s.iterations[1] > 0);
    #[cfg(feature = "jit-inferno")]
    assert!(s.iterations[2] > 0);
    for n in [1, 2, 3, 77, 88, 65535, 65536, 65537] {
        assert_eq!(call(ctx, &f, n), f64::from(n % 2));
    }
    assert_eq!(stats(&f).side_exits, 4);
}

#[test]
fn stable_trace_promotes_with_multiple_side_exits() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n,k){let x=0;for(let i=0;i<n;i++){
        if(i<k)x++;else x--;
        if(i>8999999)x++;else x--;
    }return x;})",
    );
    let run = |ctx: &mut Context, n: i32, k: i32| {
        f.call(&JsValue::undefined(), &[n.into(), k.into()], ctx)
            .unwrap()
            .as_i32()
            .unwrap()
    };
    assert_eq!(run(ctx, 9_000_001, 9_000_001), 2);
    let s = stats(&f);
    assert_eq!(s.trace_compilations, 1, "{s:?}");
    assert_eq!(s.side_exits, 1);
    assert_eq!(s.region_compilations, 0);
    assert!(s.trace_iterations > 8_999_500);
    #[cfg(feature = "jit-graviton")]
    assert!(s.iterations[1] > 0);
    #[cfg(feature = "jit-inferno")]
    assert!(s.iterations[2] > 0);
    assert_eq!(run(ctx, 200, 199), -2);
    assert_eq!(stats(&f).side_exits, 2);
    assert_ne!(stats(&f).last_exit_pc, s.last_exit_pc);
}

#[test]
fn differential_relations_and_guard_direction() {
    for op in ["<", "<=", ">", ">="] {
        let ctx = &mut Context::default();
        let f = function(
            ctx,
            &format!(
                "(function(n){{let x=0;for(let i=0;i<n;i++){{if(i{op}80)x++;else x--;}}return x;}})"
            ),
        );
        for n in [0, 2, 36, 72, 80, 81, 82, 1024, 65537] {
            ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
            let reference = call(ctx, &f, n);
            ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
            assert_eq!(call(ctx, &f, n), reference, "{op} {n}");
        }
        assert!(stats(&f).trace_iterations > 0, "{op}");
        assert_eq!(stats(&f).region_compilations, 1);
    }
}

#[test]
fn trace_overflow_is_transactional() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let x=2147483500;for(let i=0;i<n;i++){if(i<2000)x++;else x--;}return x;})",
    );
    assert_eq!(call(ctx, &f, 1000), 2_147_484_500.);
    let s = stats(&f);
    assert_eq!(s.trace_compilations, 1);
    assert_eq!(s.bailouts, 1);
    assert_eq!(s.side_exits, 0);
}

#[test]
fn cold_callback_throws_at_the_original_pc() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){
        let x=0;
        function cold(){throw 7;}
        try {
            for(let i=0;i<n;i++){x++;if(i<999)x++;else cold();}
        } catch(e){return x+e;}
        return x;
    })",
    );
    ctx.runtime_limits_mut().set_loop_iteration_limit(2000);
    let reference = call(ctx, &f, 1000);
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    assert_eq!(call(ctx, &f, 1000), reference);
    assert_eq!(reference, 2006.);
    assert_eq!(stats(&f).side_exits, 1);
    assert_eq!(stats(&f).region_compilations, 0);
}

#[test]
fn abort_recording_on_unsupported_hot_arm_and_recover() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n,k){let x=0;let o={y:0};for(let i=0;i<n;i++){if(i<k)o.y++;else x++;}return x-o.y;})",
    );
    let run = |ctx: &mut Context, k: i32| {
        f.call(&JsValue::undefined(), &[500.into(), k.into()], ctx)
            .unwrap()
            .as_i32()
            .unwrap()
    };
    assert_eq!(run(ctx, 500), -500);
    assert_eq!(stats(&f).trace_compilations, 0);
    assert_eq!(run(ctx, 0), 500);
    assert_eq!(stats(&f).trace_compilations, 1);
    assert!(stats(&f).trace_iterations > 400);
}

#[test]
fn repeated_region_joins_and_reverse_loop() {
    for src in [
        "(function(n){let x=0;while(n>0){if(x<=0)x++;else x--;n--;}return x;})",
        "(function(n){let x=0;for(let i=0;i<n;i++){if(x<1)x++;else x--;if(i>=70)x--;else x++;}return x;})",
        "(function(n){let x=0;for(let i=0;i<=n;i++){if(i<45)x++;}return x;})",
    ] {
        let ctx = &mut Context::default();
        let f = function(ctx, src);
        for n in [2049, 300, 42, 100, 65_535, 65_536, 65_537, 97] {
            ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
            let reference = call(ctx, &f, n);
            ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
            assert_eq!(call(ctx, &f, n), reference, "{src} {n}");
        }
        let s = stats(&f);
        assert_eq!(s.trace_compilations, 1, "{src} {s:?}");
        assert_eq!(s.region_compilations, 1, "{src} {s:?}");
    }
}

#[test]
fn pressure_respects_payback_and_tier_promotion() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let a=0,b=0,c=0,d=0,e=0,x=0;
        for(let i=0;i<n;i++){
            a++;b++;c++;d++;e++;x++;x++;x++;x++;
            if(i<19999)x++;else x--;
        }return a+b+c+d+e+x;})",
    );
    assert_eq!(call(ctx, &f, 1000), 10000.);
    let first = stats(&f);
    assert!(first.linear_memory_ops > 0, "{first:?}");
    assert_eq!(first.color_attempts, 0);
    assert_eq!(first.snakedance_memory_ops, first.linear_memory_ops);
    for _ in 0..17 {
        assert_eq!(call(ctx, &f, 20000), 199_998.);
    }
    let s = stats(&f);
    assert_eq!(s.color_attempts + s.color_precheck_skips, 1, "{s:?}");
    assert!(s.color_upgrades <= s.color_emissions && s.color_emissions <= s.color_attempts);
    if s.color_upgrades > 0 {
        assert!(s.color_payback.unwrap() < s.color_window);
        assert!(s.snakedance_memory_ops < first.linear_memory_ops);
    } else {
        assert_eq!(s.snakedance_memory_ops, first.linear_memory_ops);
    }
    assert_eq!(s.side_exits, 17);
    assert!(s.compile_ns[0] >= s.color_ns);
    #[cfg(feature = "jit-graviton")]
    assert!(s.iterations[1] > 0);
}

#[test]
fn no_recolor_without_spills() {
    let ctx = &mut Context::default();
    let f = function(ctx, COUNT);
    assert_eq!(call(ctx, &f, 200_000), 200_000.);
    let s = stats(&f);
    assert_eq!(s.linear_memory_ops, 0);
    assert_eq!(s.color_attempts, 0);
}

#[test]
fn wide_region_matches_interpreter_after_merging_and_promoting() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let a=0,b=0,c=0,d=0,e=0,x=0;
        for(let i=0;i<n;i++){
            if(x<1){a++;b++;x++;}else{c++;d++;x--;}
            e++;e++;e++;
        }return a+b*2+c*3+d*4+e*5+x;})",
    );
    for n in [25000, 65535, 65536, 65537, 70003, 12345, 97] {
        ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
        let reference = call(ctx, &f, n);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        assert_eq!(call(ctx, &f, n), reference);
    }
    let s = stats(&f);
    assert_eq!(s.region_compilations, 1, "{s:?}");
    assert_eq!(s.color_attempts + s.color_precheck_skips, 1, "{s:?}");
    assert_eq!(s.side_exits, 4);
    #[cfg(feature = "jit-graviton")]
    assert!(s.iterations[1] > 0);
}

#[test]
fn spill_overflow_replays_entire_batch() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let a=0,b=0,c=0,d=0,e=0,f=0,x=2147483500;
        for(let i=0;i<n;i++){a++;b++;c++;d++;e++;f++;x++;}
        return a+b+c+d+e+f+x;})",
    );
    assert_eq!(call(ctx, &f, 1000), 2_147_490_500.);
    let s = stats(&f);
    assert!(s.linear_memory_ops > 0, "{s:?}");
    assert_eq!(s.bailouts, 1);
}

fn differential_number(src: &str, args: &str) -> LoopStats {
    let ctx = &mut Context::default();
    let f = function(ctx, src);
    ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    let arg = ctx.eval(Source::from_bytes(args)).unwrap();
    let reference = call(ctx, &f, arg.clone());
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    for _ in 0..2 {
        let got = call(ctx, &f, arg.clone());
        assert!(
            got.to_bits() == reference.to_bits() || (got.is_nan() && reference.is_nan()),
            "{src} {args} got {got}, expected {reference}"
        );
    }
    stats(&f)
}

#[test]
fn number_math_preserves_ieee_rules() {
    for (src, arg) in [
        (
            "(function(n){let s=0.75;for(let i=0;i<n;i++)s=s*0.99+i/3.75;return s;})",
            "140000",
        ),
        (
            "(function(x){for(let i=0;i<999;i++)x=x*0.5;return x;})",
            "-0",
        ),
        ("(function(x){for(let i=0;i<999;i++)x=x/0;return x;})", "1"),
        ("(function(x){for(let i=0;i<999;i++)x=x/0;return x;})", "0"),
        (
            "(function(s){let n=0;for(let i=0;i<1000;i++)n+=s.length/(i+1);return n;})",
            "'a🎶한'",
        ),
    ] {
        let s = differential_number(src, arg);
        assert!(s.number_iterations > 1700, "{src} {s:?}");
    }
}

#[test]
fn number_arrays_and_unordered_branches() {
    let src = "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s;})";
    for a in [
        "Array.from({length:200},(_,i)=>i*1.25)",
        "(()=>{let a=[];for(let i=0;i<200;i++)a.push(i);return a;})()",
        "(()=>{let a=[];for(let i=0;i<200;i++)a.push(i/8);return a;})()",
    ] {
        let s = differential_number(src, a);
        assert!(s.number_iterations > 300, "{a} {s:?}");
    }
    for k in [
        "Float32Array",
        "Float64Array",
        "Int32Array",
        "Uint8Array",
        "Uint8ClampedArray",
    ] {
        let s = differential_number(
            "(function(a){let s=0;for(let i=0;i<200;i++)s+=a[i]*1.125;return s;})",
            &format!("{k}.from({{length:206}},(_,i)=>i-129.5).subarray(3,203)"),
        );
        assert!(s.number_iterations > 300, "{k} {s:?}");
    }
    for op in ["<", ">", "<=", ">="] {
        let s = differential_number(
            &format!(
                "(function(a){{let s=0;for(let i=0;i<200;i++){{if(a[i]{op}0.5)s++;else s--;}}return s;}})"
            ),
            "Float64Array.from({length:200},(_,i)=>i%3===0?NaN:i%3-0.5)",
        );
        assert!(s.number_iterations > 300, "{op} {s:?}");
    }
}

#[test]
fn number_prototypes_getters_and_input_changes() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(p){let x=0;for(let i=0;i<500;i++)x+=p.price*0.5;return x;})",
    );
    let obj = ctx
        .eval(Source::from_bytes(
            "let proto={price:3.5}; let p=Object.create(proto);p",
        ))
        .unwrap();
    assert_eq!(call(ctx, &f, obj.clone()), 875.);
    let good = stats(&f).number_iterations;
    assert!(good > 400);
    ctx.eval(Source::from_bytes("proto.price=-2;")).unwrap();
    assert_eq!(call(ctx, &f, obj.clone()), -500.);
    ctx.eval(Source::from_bytes(
        "let gets=0;Object.defineProperty(p,'price',{configurable:true,get(){gets++;return 6;}});",
    ))
    .unwrap();
    let before = stats(&f).number_iterations;
    assert_eq!(call(ctx, &f, obj.clone()), 1500.);
    assert_eq!(stats(&f).number_iterations, before);
    assert_eq!(
        ctx.eval(Source::from_bytes("gets")).unwrap().as_i32(),
        Some(500)
    );
    ctx.eval(Source::from_bytes("delete p.price; p.price=1;"))
        .unwrap();
    assert_eq!(call(ctx, &f, obj), 250.);
    let proxy = ctx
        .eval(Source::from_bytes("new Proxy(p,{get(){gets++;return 4}})"))
        .unwrap();
    assert_eq!(call(ctx, &f, proxy), 1000.);
    assert_eq!(
        ctx.eval(Source::from_bytes("gets")).unwrap().as_i32(),
        Some(1000)
    );
}

#[test]
fn number_records_preserve_last_object_and_effects() {
    let s = differential_number(
        "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i].price;return s;})",
        "Array.from({length:500},(_,i)=>({price:i*0.75}))",
    );
    assert!(s.number_iterations > 900, "{s:?}");
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i].price;return s;})",
    );
    let rows = ctx
        .eval(Source::from_bytes(
            "let reads=0;let rows=Array.from({length:256},()=>({price:1}));rows",
        ))
        .unwrap();
    assert_eq!(call(ctx, &f, rows.clone()), 256.);
    ctx.eval(Source::from_bytes(
        "rows[200]={get price(){reads++;return 4}};",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, rows), 259.);
    assert_eq!(
        ctx.eval(Source::from_bytes("reads")).unwrap().as_i32(),
        Some(1)
    );
}

#[test]
fn number_index_guards_rollback_and_sparse_arrays() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){let s=0;for(let i=0;i<256;i++)s+=a[i];return s;})",
    );
    let a = ctx
        .eval(Source::from_bytes(
            "let a=[]; for(let i=0;i<256;i++)a.push(i); a;",
        ))
        .unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 32640.);
    assert!(stats(&f).number_iterations > 200);
    ctx.eval(Source::from_bytes("a.length=200;")).unwrap();
    assert!(call(ctx, &f, a.clone()).is_nan());
    ctx.eval(Source::from_bytes(
        "for(let i=200;i<256;i++)a.push(i);delete a[150];Array.prototype[150]=150;",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, a), 32640.);
    assert!(stats(&f).bailouts > 0);
    for key in ["-1", "1.5", "NaN", "Infinity", "4294967296"] {
        let s = differential_number(
            &format!("(function(a){{let s=0;for(let i=0;i<200;i++)s+=a[{key}]*1.5;return s;}})"),
            "[1,2,3]",
        );
        assert_eq!(s.number_iterations, 0);
    }
}

#[test]
fn number_rechecks_global_declarative_receivers() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "let globalRow={x:2}; (function(n){let s=0;for(let i=0;i<n;i++)s+=globalRow.x;return s;})",
    );
    assert_eq!(call(ctx, &f, 1000), 2000.);
    assert!(stats(&f).number_iterations > 900);
    ctx.eval(Source::from_bytes("globalRow=Object.create({x:3.25});"))
        .unwrap();
    assert_eq!(call(ctx, &f, 1000), 3250.);
    assert!(stats(&f).number_iterations > 1800);
}

#[test]
fn number_coercions_stay_in_the_interpreter() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(p){let s=0;for(let i=0;i<300;i++)s+=p.x*2;return s;})",
    );
    let p = ctx
        .eval(Source::from_bytes(
            "let n=0;({x:{valueOf(){n++;return 4;}}})",
        ))
        .unwrap();
    assert_eq!(call(ctx, &f, p), 2400.);
    assert_eq!(
        ctx.eval(Source::from_bytes("n")).unwrap().as_i32(),
        Some(300)
    );
    assert_eq!(stats(&f).number_iterations, 0);
}

#[test]
fn inline_register_arithmetic_and_changed_target() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(f){let s=0;for(let i=0;i<70001;i++)s+=f(i);return s;})",
    );
    let fast = function(ctx, "(x=>x*1.25-2)");
    let expected = 70001.0 * (35000.0 * 1.25 - 2.0);
    assert_eq!(call(ctx, &f, fast.clone()), expected);
    let a = stats(&f);
    assert_eq!(a.inlined_calls, 1, "{a:?}");
    assert!(a.number_iterations > 69000);
    let slow = function(ctx, "let hits=0; (x=>{hits++;return 1;})");
    assert_eq!(call(ctx, &f, slow), 70001.);
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_i32(),
        Some(70001)
    );
    assert_eq!(stats(&f).number_iterations, a.number_iterations);
    assert_eq!(call(ctx, &f, fast), expected);
    assert!(stats(&f).number_iterations > a.number_iterations);
}

#[test]
fn inline_polymorphic_records_and_remainder() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "function value(o){return o.x*2+o.y;} (function(a){let s=0;for(let i=0;i<1000;i++)s+=value(a[i%5]);return s;})",
    );
    let a=ctx.eval(Source::from_bytes("let rows=[{x:2,y:3},{y:1,x:4},{z:2,x:3,y:5},{x:0,k:2,y:5},Object.create({x:1,y:2})];rows")).unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 7200.);
    let before = stats(&f);
    assert!(before.number_iterations > 900, "{before:?}");
    ctx.eval(Source::from_bytes("rows[0]={y:3,x:10};rows[1].z=9;"))
        .unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 10400.);
    assert!(stats(&f).number_iterations > before.number_iterations);
    ctx.eval(Source::from_bytes(
        "let gets=0; Object.defineProperty(rows[2],'x',{get(){gets++;return 3;}});",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 10400.);
    assert_eq!(
        ctx.eval(Source::from_bytes("gets")).unwrap().as_i32(),
        Some(200)
    );
    ctx.eval(Source::from_bytes(
        "let calls=0; value=function(o){calls++;return 2;};",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, a), 2000.);
    assert_eq!(
        ctx.eval(Source::from_bytes("calls")).unwrap().as_i32(),
        Some(1000)
    );
}

#[test]
fn inline_property_workload_enters_all_three_loops() {
    let ctx = &mut Context::default();
    let src = include_str!("../../../../../benches/scripts/properties/access.js");
    let f = function(ctx, &format!("{src}\nmain;"));
    let expected = 50000.0 * (6.0 + 27.5 + 959.5);
    assert_eq!(call(ctx, &f, 0), expected);
    let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
    let sites = fun.codeblock().jit_loop_stats().collect::<Vec<_>>();
    assert_eq!(sites.len(), 3);
    for s in sites {
        assert!(s.inlined_calls == 1 && s.number_iterations > 49000, "{s:?}");
    }
}

#[test]
fn remainder_falls_back_for_negative_zero_fraction_and_large_numbers() {
    let src = "(function(x){let r=0;for(let i=0;i<200;i++)r=x%4;return r;})";
    for key in ["-0", "-4", "-3", "3.25", "2147483648", "Infinity", "NaN"] {
        let s = differential_number(src, key);
        assert_eq!(s.number_iterations, 0, "{key} {s:?}");
    }
    for key in ["0", "2147483647", "17"] {
        let s = differential_number(src, key);
        assert!(s.number_iterations > 300, "{key} {s:?}");
    }
}

#[test]
fn inline_global_and_lexical_targets_require_plain_functions() {
    for def in ["function twice(x){return x*2;}", "let twice=x=>x*2;"] {
        let ctx = &mut Context::default();
        let f = function(
            ctx,
            &format!("{def} (function(n){{let s=0;for(let i=0;i<n;i++)s+=twice(i);return s;}})"),
        );
        assert_eq!(call(ctx, &f, 500), 249_500.);
        assert!(stats(&f).number_iterations > 400, "{def} {:?}", stats(&f));
        ctx.eval(Source::from_bytes(
            "let calls=0;twice=new Proxy(twice,{apply(t,r,a){calls++;return 2;}})",
        ))
        .unwrap();
        assert_eq!(call(ctx, &f, 500), 1000.);
        assert_eq!(
            ctx.eval(Source::from_bytes("calls")).unwrap().as_i32(),
            Some(500)
        );
    }
}

#[test]
fn inline_throw_and_recursion_limit() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(f){let s=0;for(let i=0;i<500;i++)s+=f(i);return s;})",
    );
    let fast = function(ctx, "(x=>x+2)");
    assert_eq!(call(ctx, &f, fast.clone()), 125_750.);
    let bad = function(
        ctx,
        "let invoked=0;(x=>{invoked++;if(x===57)throw Error('boom');return x;})",
    );
    assert!(f.call(&JsValue::undefined(), &[bad.into()], ctx).is_err());
    assert_eq!(
        ctx.eval(Source::from_bytes("invoked")).unwrap().as_i32(),
        Some(58)
    );
    ctx.runtime_limits_mut().set_recursion_limit(1);
    assert!(f.call(&JsValue::undefined(), &[fast.into()], ctx).is_err());
}

#[test]
fn bounded_admission_and_lazy_inspection() {
    use super::structure_map::local::{Policy, policy};
    let ctx = &mut Context::default();
    let f = function(ctx, SUM);
    let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
    let block = fun.codeblock();
    assert_eq!(block.loop_offsets().len(), 1);
    assert_eq!(
        block.structure_map.full().is_some(),
        policy() == Policy::Eager
    );
    assert_eq!(call(ctx, &f, 16), 120.);
    let cold = stats(&f);
    assert_eq!(cold.region_decodes, 0);
    if policy() == Policy::Adaptive {
        assert_eq!(cold.forecast.unwrap().0, 11);
    }
    assert_eq!(call(ctx, &f, 1000), 499_500.);
    assert!(stats(&f).iterations[0] > 0);
    assert_eq!(
        block.structure_map.full().is_some(),
        policy() == Policy::Eager
    );
    block.structure_map().verify().unwrap();
    assert_eq!(call(ctx, &f, 99), 4851.);
    assert_eq!(
        stats(&f).region_decodes,
        cold.region_decodes + u32::from(policy() != Policy::Eager)
    );
}

#[test]
fn reverse_literal_budget_and_variable_direction() {
    use super::structure_map::local::{Policy, policy};
    let ctx = &mut Context::default();
    for src in [
        "(function(n){let s=0;for(let i=n;i>=1;i--)s+=i;return s;})",
        "(function(n){let s=0;for(let i=1;n>=i;i++)s+=i;return s;})",
    ] {
        let f = function(ctx, src);
        assert_eq!(call(ctx, &f, 10000), 50_005_000.);
        let s = stats(&f);
        if policy() == Policy::Adaptive {
            assert_eq!(s.forecast.unwrap().0, 9995);
            assert_eq!(s.admitted_at, 5);
        } else {
            assert_eq!(s.admitted_at, 33);
        }
    }
}

#[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
#[test]
fn promoted_number_retains_inline_target_and_array_guards() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(f,a,n){let s=0;for(let i=0;i<n;i++)s+=f(a[i%2]);return s;})",
    );
    let a = ctx.eval(Source::from_bytes("[1.5, 2.5]")).unwrap();
    let g = function(ctx, "(x=>x*2)");
    let run = |ctx: &mut Context, cb: JsObject, a: JsValue, n: i32| {
        f.call(&JsValue::undefined(), &[cb.into(), a, n.into()], ctx)
            .unwrap()
            .as_number()
            .unwrap()
    };
    assert_eq!(run(ctx, g.clone(), a.clone(), 9_000_000), 36_000_000.);
    let s = stats(&f);
    assert_eq!(s.number_compilations, 1, "{s:?}");
    assert_eq!(s.inlined_calls, 1);
    assert_eq!(s.tier_reuses, [1, u32::from(cfg!(feature = "jit-inferno"))]);
    assert!(s.iterations[1] > 0);
    if cfg!(feature = "jit-inferno") {
        assert!(s.iterations[2] > 0);
    }
    assert!(s.region_decodes <= 1);
    let other = function(ctx, "(x=>x*4)");
    assert_eq!(run(ctx, other, a, 1024), 8192.);
    let sparse = ctx.eval(Source::from_bytes("[1.5,,]")).unwrap();
    assert!(run(ctx, g, sparse, 1024).is_nan());
    assert!(stats(&f).bailouts > s.bailouts);
}

#[test]
fn number_reused_index_checks_each_view() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a,b,n){let s=0;for(let i=0;i<n;i++)s+=a[i]*b[i];return s;})",
    );
    let mut args = [
        ctx.eval(Source::from_bytes("new Float64Array(16384).fill(2)"))
            .unwrap(),
        ctx.eval(Source::from_bytes("new Float32Array(16384).fill(6)"))
            .unwrap(),
        16_384.into(),
    ];
    let run = |ctx: &mut Context, args: &[JsValue]| {
        f.call(&JsValue::undefined(), args, ctx)
            .unwrap()
            .as_number()
            .unwrap()
    };
    for _ in 0..550 {
        assert_eq!(run(ctx, &args), 16_384. * 12.);
    }
    let before = stats(&f);
    assert!(before.number_iterations > 8_990_000, "{before:?}");
    #[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
    {
        assert!(before.iterations[2] > 0);
        assert_eq!(before.number_tier_trials, 1);
        assert!(before.number_tier_rollbacks <= 1);
    }
    args[1] = ctx
        .eval(Source::from_bytes("new Float32Array([1,2])"))
        .unwrap();
    args[2] = 1000.into();
    assert!(run(ctx, &args).is_nan());
    assert!(stats(&f).bailouts > before.bailouts);
}

#[test]
fn number_bitwise_and_unary_match_interpreter() {
    for expr in [
        "~x & i",
        "i & ~x",
        "x & i",
        "x | i",
        "x ^ i",
        "x << i",
        "x >> i",
        "x >>> i",
        "x | 0",
        "~x",
        "-x",
        "+x",
        "x & 255",
        "255 & x",
        "x | 128",
        "x ^ 12345",
        "x << 33",
        "x >> 31",
        "x >>> 32",
        "x >>> 5",
    ] {
        for input in ["-1.75", "4294967297.25", "-0", "2147483648"] {
            let source =
                format!("(function(x){{let r=0;for(let i=0;i<225;i++)r={expr};return r;}})");
            let s = differential_number(&source, input);
            assert!(s.number_iterations > 300, "{expr}, {input}: {s:?}");
        }
    }
    for input in [
        "NaN",
        "Infinity",
        "-Infinity",
        "1e90",
        "-9223372036854775808",
    ] {
        let stats = differential_number(
            "(function(x){let r=0;for(let i=0;i<100;i++)r=x>>>i;return r;})",
            input,
        );
        assert!(stats.bailouts > 0);
    }
}

#[test]
fn number_bitwise_promotions_reuse_frozen_map() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let r=0;for(let i=0;i<n;i++)r=(r+i)&65535;return r;})",
    );
    let n = 9_000_000;
    let expected = (i64::from(n) * i64::from(n - 1) / 2) & 65_535;
    assert_eq!(
        call(ctx, &f, n),
        f64::from(u16::try_from(expected).unwrap())
    );
    let s = stats(&f);
    assert!(s.number_iterations > 8_999_500, "{s:?}");
    assert_eq!(s.number_compilations, 1);
    assert!(s.region_decodes <= 1);
    #[cfg(not(feature = "jit-number-bench"))]
    assert_eq!(
        s.tier_reuses,
        [
            u32::from(cfg!(feature = "jit-graviton")),
            u32::from(cfg!(feature = "jit-inferno"))
        ]
    );
}

#[test]
fn signed_and_unsigned_views_preserve_offset_and_extension() {
    for kind in [
        "Int8Array",
        "Uint8Array",
        "Int16Array",
        "Uint16Array",
        "Uint32Array",
    ] {
        let source = "(function(a){let sum=0;for(let i=0;i<512;i++)sum+=a[i]+a[i]*2;return sum;})";
        let arg = format!("{kind}.from({{length:520}},(_,i)=>i%2?-1:i*257).subarray(5,517)");
        let stats = differential_number(source, &arg);
        assert!(stats.number_iterations > 900, "{kind}: {stats:?}");
        assert_eq!(stats.bailouts, 0);
    }
}

#[test]
fn dynamic_remainder_handles_sign_zero_and_division_traps() {
    for (lhs, rhs) in [
        ("-0", "7"),
        ("-9", "3"),
        ("-10", "3"),
        ("-2147483648", "-1"),
        ("23", "-5"),
        ("17", "1"),
        ("14", "6"),
    ] {
        let src = format!("(function(d){{let x=0;for(let i=0;i<200;i++)x={lhs}%d;return x;}})");
        let s = differential_number(&src, rhs);
        assert!(s.number_iterations > 300, "{lhs} % {rhs}: {s:?}");
    }
    for rhs in ["0", "-0", "0.125", "NaN", "Infinity", "4294967296"] {
        let s = differential_number(
            "(function(d){let x=0;for(let i=0;i<200;i++)x=i%d;return x;})",
            rhs,
        );
        assert!(s.bailouts > 0, "{rhs}: {s:?}");
    }
}

#[test]
fn predicates_keep_boolean_values_and_ordered_nan_semantics() {
    for op in ["==", "!=", "===", "!==", "<", "<=", ">", ">="] {
        let src = format!(
            "(function(x){{let result=false;for(let i=0;i<500;i++)result=x{op}0;return result;}})"
        );
        let ctx = &mut Context::default();
        let f = function(ctx, &src);
        for x in [f64::NAN, -0., 0., -1., 1., f64::INFINITY] {
            let run = |ctx: &mut Context| {
                f.call(&JsValue::undefined(), &[x.into()], ctx)
                    .unwrap()
                    .as_boolean()
                    .unwrap()
            };
            ctx.runtime_limits_mut().set_loop_iteration_limit(1000);
            let expected = run(ctx);
            ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
            assert_eq!(run(ctx), expected, "{op} {x}");
        }
        assert!(stats(&f).number_iterations > 2800, "{op} {:?}", stats(&f));
    }
}

#[test]
fn truth_guards_preserve_types_on_joins_and_bail_out_for_objects() {
    let src = "(function(x){let r=0;for(let i=0;i<200;i++){if(x)r++;else r--;}return r;})";
    for arg in ["true", "false", "-0", "NaN", "3.125", "-Infinity"] {
        let s = differential_number(src, arg);
        assert!(s.number_iterations > 300, "{arg} {s:?}");
    }
    for arg in ["({})", "'text'", "undefined", "null"] {
        assert_eq!(differential_number(src, arg).number_iterations, 0);
    }
    let stats = differential_number(
        "(function(x){let r=0;for(let i=0;i<200;i++){if(i===x)r+=5;else r++;}return r;})",
        "137",
    );
    assert!(stats.number_iterations > 300, "{stats:?}");
}

#[cfg(feature = "inferno-aot")]
mod aot;

#[cfg(feature = "jit-inferno")]
#[test]
fn adaptive_counted_loop_skips_graviton_and_keeps_the_plan() {
    let ctx = &mut Context::default();
    let f = function(ctx, COUNT);
    assert_eq!(call(ctx, &f, 350_000), 350_000.);
    let s = stats(&f);
    assert_eq!(s.iterations[0], 131_072);
    assert_eq!(s.iterations[1], 0);
    assert!(s.iterations[2] > 218_000);
    assert_eq!(s.direct_inferno, 1);
    assert_eq!(s.tier_reuses, [0, 1]);
    assert_eq!(s.compile_ns[1], 0);
    assert!(s.region_decodes <= 1);
    assert_eq!(s.region_compilations, 1);
    assert!(
        !f.downcast_ref::<OrdinaryFunction>()
            .unwrap()
            .codeblock()
            .set_jit_promotion_policy(super::PromotionPolicy::Fixed)
    );
    assert_eq!(call(ctx, &f, 37.5), 38.);
    // The first type check and the retry after warmup both fail.
    assert_eq!(stats(&f).bailouts, 2);
    assert_eq!(stats(&f).iterations, s.iterations);
}

#[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
#[test]
fn indexed_loop_uses_direct_or_fixed_promotion_and_keeps_bounds_guards() {
    use super::PromotionPolicy::{Adaptive, Fixed};
    for policy in [Adaptive, Fixed] {
        let ctx = &mut Context::default();
        let f = function(
            ctx,
            "(function(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i%2];return s;})",
        );
        assert!(
            f.downcast_ref::<OrdinaryFunction>()
                .unwrap()
                .codeblock()
                .set_jit_promotion_policy(policy)
        );
        let run = |ctx: &mut Context, src, n: i32| {
            let a = ctx.eval(Source::from_bytes(src)).unwrap();
            f.call(&JsValue::undefined(), &[a, n.into()], ctx)
                .unwrap()
                .as_number()
                .unwrap()
        };
        assert_eq!(run(ctx, "new Uint32Array([2,4])", 400_000), 1_200_000.);
        let s = stats(&f);
        assert_eq!(s.number_compilations, 1);
        assert!(s.region_decodes <= 1);
        if policy == Adaptive {
            assert_eq!(s.iterations[0], 131_072);
            assert_eq!(s.iterations[1], 0);
            assert!(s.iterations[2] > 268_000);
            assert_eq!(s.tier_reuses, [0, 1]);
            assert_eq!(s.direct_inferno, 1);
        } else {
            assert_eq!(s.iterations[0], 262_144);
            assert!(s.iterations[1] > 137_000);
            assert_eq!(s.iterations[2], 0);
            assert_eq!(s.tier_reuses, [1, 0]);
            assert_eq!(s.direct_inferno, 0);
        }
        assert!(run(ctx, "new Uint32Array([2])", 1000).is_nan());
        assert!(stats(&f).bailouts > 0);
    }
}

#[test]
fn string_views_compare_code_units_and_preserve_coercions() {
    for text in ["'abbb'.repeat(1000)", "'가😀가'.repeat(1000)"] {
        let s = differential_number(
            "(function(x){let n=0;for(let i=1;i<x.length;i++){if(x[i]===x[i-1])n++;}return n;})",
            text,
        );
        assert!(s.iterations.iter().sum::<u64>() > 0, "{s:?}");
    }
    let ctx = &mut Context::default();
    let ok = ctx
        .eval(Source::from_bytes(
            r#"
        String.prototype[9] = "z";
        let s="가" + "😀", count=0;
        s[9]==="z" && s[1]==="\ud83d" && s[2]==="\ude00" &&
        "a" < "가" && "a" + {valueOf(){count++;return 1}} === "a1" && count === 1
    "#,
        ))
        .unwrap();
    assert_eq!(ok.as_boolean(), Some(true));
}

#[test]
fn transactional_numeric_stores() {
    for (source, input, want) in [
        (
            "(function(a){for(let i=0;i<a.length;i++)a[i]=i*2;return a[499];})",
            "Array(500).fill(0)",
            998.,
        ),
        (
            "(function(a){for(let i=0;i<a.length;i++)a[i]=a[i]+0.5;return a[499];})",
            "Array(500).fill(4)",
            4.5,
        ),
        (
            "(function(o){for(let i=0;i<500;i++)o.x=i*2;return o.x;})",
            "({x:1})",
            998.,
        ),
        (
            "(function(o){for(let i=0;i<500;i++)o.x+=i;return o.x;})",
            "({x:1})",
            124_751.,
        ),
    ] {
        let ctx = &mut Context::default();
        let f = function(ctx, source);
        let arg = ctx.eval(Source::from_bytes(input)).unwrap();
        assert_eq!(call(ctx, &f, arg), want);
        assert!(
            stats(&f).number_iterations > 0,
            "{source} {:?} {}",
            stats(&f),
            f.downcast_ref::<OrdinaryFunction>().unwrap().codeblock()
        );
    }
}

#[test]
fn stores_replay_once_after_late_failure_and_respect_descriptors() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){for(let i=0;i<501;i++)a[i]=a[i]+1;return a[210];})",
    );
    let arg = ctx.eval(Source::from_bytes("Array(500).fill(0)")).unwrap();
    assert_eq!(call(ctx, &f, arg), 1.);
    assert!(stats(&f).bailouts > 0);
    let f = function(
        ctx,
        "(function(o){for(let i=0;i<500;i++)o.x=i;return o.count;})",
    );
    let arg = ctx
        .eval(Source::from_bytes("({count:0,set x(v){this.count++}})"))
        .unwrap();
    assert_eq!(call(ctx, &f, arg), 500.);
    assert_eq!(stats(&f).number_iterations, 0);
    let arg = ctx
        .eval(Source::from_bytes("Object.freeze({x:3,count:1})"))
        .unwrap();
    assert_eq!(call(ctx, &f, arg), 1.);
}

#[test]
fn inline_binary_callback_preserves_push_order_and_guards() {
    let src = "(function(f){let s=0;for(let i=0;i<500;i++)s+=f(i+1,i*2);return s;})";
    for callee in ["((x,y)=>x*3-y)", "(function(x,y){return x+y*2;})"] {
        let s = differential_number(src, callee);
        assert!(
            s.number_iterations > 800 && s.inlined_calls == 1,
            "{callee} {s:?}"
        );
    }
    let ctx = &mut Context::default();
    let f = function(ctx, src);
    let fast = function(ctx, "((a,b)=>a+b)");
    assert_eq!(call(ctx, &f, fast), 374_750.);
    let changed = function(ctx, "let calls=0;((a,b)=>{calls++;return b-a;})");
    assert_eq!(call(ctx, &f, changed), 124_250.);
    assert_eq!(
        ctx.eval(Source::from_bytes("calls")).unwrap().as_i32(),
        Some(500)
    );
    assert!(stats(&f).bailouts > 0);
    let global = function(
        ctx,
        "function combine(a,b){return a-b;} (function(n){let s=0;for(let i=0;i<n;i++)s+=combine(i+1,i*2);return s;})",
    );
    assert_eq!(call(ctx, &global, 500), -124_250.);
    assert_eq!(stats(&global).inlined_calls, 1);
}

#[test]
fn deopt_recovers_the_prefix_before_a_partially_executed_store_iteration() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(o){let r=0;for(let i=0;i<401;i++){o.x+=1;r=i%(400-i);}return o.x;})",
    );
    let o = ctx.eval(Source::from_bytes("({x:0})")).unwrap();
    assert_eq!(call(ctx, &f, o), 401.);
    let s = stats(&f);
    assert_eq!(
        s.recovered_iterations + u64::from(s.admitted_at),
        400,
        "{s:?}"
    );
    assert_eq!(s.bailouts, 1);
    let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
    assert_eq!(
        s.last_exit_pc,
        Some(fun.codeblock().loop_offsets().next().unwrap().0)
    );
}

#[test]
fn transform_separate_arrays_and_guard_aliases_on_reentry() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(dst,a,b){for(let i=1;i<a.length;i++)dst[i]=a[i-1]+b[i]*2;return dst[499];})",
    );
    let array = |ctx: &mut Context, n| {
        ctx.eval(Source::from_bytes(&format!("Array(500).fill({n})")))
            .unwrap()
    };
    let (out, a, b) = (array(ctx, 0), array(ctx, 1), array(ctx, 2));
    let run = |ctx: &mut Context, out: JsValue| {
        f.call(&JsValue::undefined(), &[out, a.clone(), b.clone()], ctx)
            .unwrap()
            .as_number()
            .unwrap()
    };
    assert_eq!(run(ctx, out), 5.);
    let before = stats(&f);
    assert!(before.number_iterations > 400, "{before:?}");
    assert_eq!(run(ctx, a.clone()), 1997.);
    assert!(stats(&f).bailouts > before.bailouts);
}

#[test]
fn update_object_accumulator_from_numeric_view() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(o,a){for(let i=0;i<a.length;i++)o.sum+=a[i]*o.scale;return o.sum;})",
    );
    let o = ctx
        .eval(Source::from_bytes("({sum:1,scale:0.25})"))
        .unwrap();
    let a = ctx.eval(Source::from_bytes("Array(500).fill(2)")).unwrap();
    let result = f.call(&JsValue::undefined(), &[o, a], ctx).unwrap();
    assert_eq!(result.as_number(), Some(251.));
    assert!(stats(&f).number_iterations > 400, "{:?}", stats(&f));
}

#[test]
fn typed_view_stores_round_before_readback_and_preserve_guards() {
    for kind in [
        "Int8",
        "Uint8",
        "Uint8Clamped",
        "Int16",
        "Uint16",
        "Int32",
        "Uint32",
        "Float32",
        "Float64",
    ] {
        let ctx = &mut Context::default();
        let f = function(
            ctx,
            "(function(a){let sum=0;for(let i=0;i<512;i++){a[i]=i*257.125-30000.1;sum+=a[i];}return sum;})",
        );
        let a = ctx
            .eval(Source::from_bytes(&format!(
                "let backing=new {kind}Array(516).fill(17);backing.subarray(2,514)"
            )))
            .unwrap();
        ctx.runtime_limits_mut().set_loop_iteration_limit(1000);
        let want = call(ctx, &f, a.clone());
        ctx.eval(Source::from_bytes(
            "let expected=backing.slice();backing.fill(17);",
        ))
        .unwrap();
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        assert_eq!(call(ctx, &f, a).to_bits(), want.to_bits(), "{kind}");
        assert!(stats(&f).number_iterations > 400, "{kind} {:?}", stats(&f));
        assert_eq!(
            ctx.eval(Source::from_bytes(
                "backing.every((v,i)=>Object.is(v,expected[i]))"
            ))
            .unwrap()
            .as_boolean(),
            Some(true),
            "{kind}"
        );
    }
}

#[test]
fn typed_clamping_and_parallel_input_buffers() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(dst,src){for(let i=0;i<512;i++)dst[i]=src[i];return dst[511];})",
    );
    let dst = ctx
        .eval(Source::from_bytes("let dst=new Uint8ClampedArray(512);dst"))
        .unwrap();
    let src=ctx.eval(Source::from_bytes("Float64Array.from({length:512},(_,i)=>[0.5,1.5,2.5,NaN,-Infinity,Infinity,254.5,255.5][i%8])")).unwrap();
    assert_eq!(
        f.call(&JsValue::undefined(), &[dst, src], ctx)
            .unwrap()
            .as_i32(),
        Some(255)
    );
    assert!(stats(&f).number_iterations > 400);
    assert_eq!(
        ctx.eval(Source::from_bytes(
            "dst.every((v,i)=>v===[0,2,2,0,0,255,254,255][i%8])"
        ))
        .unwrap()
        .as_boolean(),
        Some(true)
    );
    let f = function(
        ctx,
        "(function(dst,src){for(let i=0;i<512;i++)dst[i]=src[i]+1;return dst[511];})",
    );
    let args = |ctx: &mut Context| {
        [
            ctx.eval(Source::from_bytes("buf.subarray(1)")).unwrap(),
            ctx.eval(Source::from_bytes("buf.subarray(0,512)")).unwrap(),
        ]
    };
    ctx.eval(Source::from_bytes("let buf=new Float64Array(513);"))
        .unwrap();
    let value = f.call(&JsValue::undefined(), &args(ctx), ctx).unwrap();
    assert_eq!(value.as_i32(), Some(512));
    assert_eq!(stats(&f).number_iterations, 0);
    assert!(stats(&f).bailouts > 0);
}

#[test]
fn typed_store_checks_destination_layout_and_bails_out_on_nonfinite_integer_conversion() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){for(let i=0;i<512;i++)a[i]=i*2+1;return a[511];})",
    );
    let a = ctx
        .eval(Source::from_bytes("new Float64Array(512)"))
        .unwrap();
    assert_eq!(call(ctx, &f, a), 1023.);
    assert!(stats(&f).number_iterations > 400);
    let b = ctx.eval(Source::from_bytes("new Int8Array(512)")).unwrap();
    assert_eq!(call(ctx, &f, b), -1.);
    assert!(stats(&f).bailouts > 0);
    let s = differential_number(
        "(function(a){for(let i=0;i<512;i++)a[i]=1/(i-450);return a[450];})",
        "new Uint32Array(512)",
    );
    assert!(s.recovered_iterations > 300 && s.bailouts > 0, "{s:?}");
}

#[test]
fn typed_length_tracks_views_and_respects_replaced_accessors() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){let sum=0;for(let i=0;i<a.length;i++){a[i]=a[i]+1;sum+=a[i];}return sum;})",
    );
    let a = ctx
        .eval(Source::from_bytes(
            "let a=new Uint8Array(530).subarray(9,521);a",
        ))
        .unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 512.);
    let before = stats(&f);
    assert!(before.number_iterations > 450, "{before:?}");
    let b = ctx
        .eval(Source::from_bytes("new Uint8Array(300).fill(2)"))
        .unwrap();
    assert_eq!(call(ctx, &f, b), 900.);
    assert!(stats(&f).number_iterations > before.number_iterations);
    ctx.eval(Source::from_bytes("let reads=0;Object.defineProperty(Uint8Array.prototype,'length',{get(){reads++;return 200;}})")).unwrap();
    assert_eq!(call(ctx, &f, a), 400.);
    assert_eq!(
        ctx.eval(Source::from_bytes("reads")).unwrap().as_i32(),
        Some(201)
    );
    assert!(stats(&f).bailouts > 0);
}

#[test]
fn compare_single_unit_literals_and_recover_strings() {
    for (literal, input) in [
        ("'x'", "'abcx'.repeat(500)"),
        ("'가'", "'가😀a'.repeat(500)"),
        ("'\\ud83d'", "'가😀a'.repeat(500)"),
        ("'\\0'", "'a\\0'.repeat(500)"),
    ] {
        for compare in [
            format!("s[i]==={literal}"),
            format!("s[i]!=={literal}"),
            format!("{literal}<=s[i]"),
        ] {
            let src = format!(
                "(function(s){{let n=0;for(let i=0;i<s.length;i++){{if({compare})n++;}}return n;}})"
            );
            let result = differential_number(&src, input);
            assert!(result.number_iterations > 1500, "{src} {result:?}");
        }
    }
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(s){let last='';for(let i=0;i<s.length;i++){let ch=s[i];if(ch!=='a')last=ch;}return last;})",
    );
    let s = ctx.eval(Source::from_bytes("'ab가a'.repeat(500)")).unwrap();
    let actual = f.call(&JsValue::undefined(), &[s], ctx).unwrap();
    assert_eq!(actual.as_string(), Some(crate::js_string!("가")));
    assert!(stats(&f).number_iterations > 1500, "{:?}", stats(&f));
    let bad = differential_number(
        "(function(s){let n=0;for(let i=0;i<s.length;i++){if(s[i]==='ab')n++;}return n;})",
        "'abc'.repeat(300)",
    );
    assert_eq!(bad.number_iterations, 0);
}

#[test]
fn logical_not_preserves_js_truth_and_booleans() {
    for op in ["!", "!!"] {
        let src = format!("(function(x){{let b=false;for(let i=0;i<512;i++)b={op}x;return b;}})");
        let ctx = &mut Context::default();
        let f = function(ctx, &src);
        for input in ["0", "-0", "NaN", "Infinity", "-2.5", "true", "false"] {
            let x = ctx.eval(Source::from_bytes(input)).unwrap();
            let run = |ctx: &mut Context| {
                f.call(&JsValue::undefined(), std::slice::from_ref(&x), ctx)
                    .unwrap()
                    .as_boolean()
                    .unwrap()
            };
            ctx.runtime_limits_mut().set_loop_iteration_limit(1000);
            let want = run(ctx);
            ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
            let before = stats(&f);
            assert_eq!(run(ctx), want);
            assert!(
                stats(&f).number_iterations > before.number_iterations,
                "{src} {input} {:?}",
                stats(&f)
            );
        }
    }
}

#[test]
fn inline_predicates_before_forward_branches() {
    for (src, pred) in [
        (
            "(function(f){let s=0;for(let i=0;i<1000;i++){if(f(i))s+=i;else s-=1;}return s;})",
            "(x=>x*2+3<777)",
        ),
        (
            "(function(f){let s=0;for(let i=0;i<1000;i++){if(f(i,500))s+=i;}return s;})",
            "((a,b)=>a>=b)",
        ),
        (
            "(function(f){let s=0;for(let i=0;i<1000;i++){if(f(i))s++;}return s;})",
            "(x=>!(x&1))",
        ),
    ] {
        let stats = differential_number(src, pred);
        assert!(
            stats.inlined_calls == 1 && stats.number_iterations > 1800,
            "{pred} {stats:?}"
        );
    }
}

mod library;

#[test]
fn inline_ternary_callbacks_preserve_order_and_target() {
    let src = "(function(f){let s=0;for(let i=0;i<500;i++)s+=f(i+1,i*2,i-5);return s;})";
    for callee in ["((x,y,z)=>x*y-z)", "(function(x,y,z){return z-x+y;})"] {
        let stats = differential_number(src, callee);
        assert!(
            stats.number_iterations > 800 && stats.inlined_calls == 1,
            "{callee} {stats:?}"
        );
    }
    let ctx = &mut Context::default();
    let f = function(ctx, src);
    let fast = function(ctx, "((a,b,c)=>a-c)");
    assert_eq!(call(ctx, &f, fast), 3000.);
    let changed = function(ctx, "let calls=0;((a,b,c)=>{calls++;return c-a;})");
    assert_eq!(call(ctx, &f, changed), -3000.);
    assert_eq!(
        ctx.eval(Source::from_bytes("calls")).unwrap().as_i32(),
        Some(500)
    );
    assert!(stats(&f).bailouts > 0);
}

#[cfg(feature = "jit-timing")]
#[test]
fn phase_measurements_count_installed_images_once() {
    let ctx = &mut Context::default();
    for src in [
        COUNT,
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=0.25;return s;})",
    ] {
        let f = function(ctx, src);
        call(ctx, &f, 400_000);
        let s = stats(&f);
        assert_eq!(
            s.installs.iter().sum::<u32>(),
            1 + s.tier_reuses.iter().sum::<u32>()
        );
        for i in 0..3 {
            assert!(s.recycled[i] <= s.installs[i]);
            let lowering = if i == 0 { s.plan_ns } else { 0 };
            assert!(lowering + s.emit_ns[i] + s.install_ns[i] <= s.compile_ns[i]);
        }
        call(ctx, &f, 128);
        assert_eq!(s.installs, stats(&f).installs);
    }
}

#[test]
fn string_methods_guard_intrinsics_and_restore_out_of_range() {
    for body in [
        "n+=s.charCodeAt(i)",
        "n+=s.charCodeAt(i%5)",
        "if(s.charAt(i&3)==='x')n++",
        "if(s.charAt(i)==='x')n++",
        "if(s.substring(i,i+1)==='x')n++",
    ] {
        for arg in ["'ax'.repeat(2048)", "'가😀x'.repeat(1024)"] {
            let src =
                format!("(function(s){{let n=0;for(let i=0;i<s.length;i++){{{body}}}return n}})");
            let st = differential_number(&src, arg);
            assert!(st.number_iterations > 7500, "{body} {st:?}");
        }
    }
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(s){let n=0;for(let i=0;i<s.length;i++)n+=s.charCodeAt(i);return n})",
    );
    let arg = ctx.eval(Source::from_bytes("'a'.repeat(2048)")).unwrap();
    assert_eq!(call(ctx, &f, arg.clone()), 97. * 2048.);
    ctx.eval(Source::from_bytes("let hits=0;Object.defineProperty(String.prototype,'charCodeAt',{get(){hits++;return ()=>2}})")).unwrap();
    assert_eq!(call(ctx, &f, arg), 4096.);
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_i32(),
        Some(2048)
    );
}

#[test]
fn string_method_boundaries_and_concat_conversion_order() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(s){let n=0;for(let i=0;i<2048;i++)n+=s.charCodeAt(i);return n})",
    );
    let data = ctx.eval(Source::from_bytes("'x'.repeat(1024)")).unwrap();
    assert!(call(ctx, &f, data).is_nan());
    let v = ctx
        .eval(Source::from_bytes(
            r"
 let order='';
 let a={toString(){order+='a';return '가'}},b={toString(){order+='b';return '😀'}};
 'x'.concat(a,b)==='x가😀' && order==='ab' && 'x'.concat('가','😀','')==='x가😀'
 ",
        ))
        .unwrap();
    assert_eq!(v.as_boolean(), Some(true));
}

#[test]
fn dynamic_record_keys_refresh_prototype_and_preserve_accessors() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "function total(rows,k){let n=0;for(let i=0;i<rows.length;i++)n+=rows[i][k];return n} total",
    );
    let mut eval = |s: &str| {
        ctx.eval(Source::from_bytes(s))
            .unwrap()
            .as_number()
            .unwrap()
    };
    assert_eq!(
        eval(
            "let proto={x:2,y:4}, rows=Array.from({length:2048},(_,i)=>i%2?{x:1,y:2}:Object.create(proto));total(rows,'x')"
        ),
        3072.
    );
    assert!(stats(&f).number_iterations > 1900, "{:?}", stats(&f));
    assert_eq!(eval("proto.y=5;total(rows,'y')"), 7168.);
    assert_eq!(
        eval(
            "let calls=0;Object.defineProperty(proto,'y',{get(){calls++;return 3}});total(rows,'y')"
        ),
        5120.
    );
    assert_eq!(eval("calls"), 1024.);
    assert_eq!(
        eval("let keys=0;total(rows,{toString(){keys++;return 'x'}});keys"),
        2048.
    );
}

#[test]
fn closure_captures_are_read_from_the_live_target() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "function fold(a,f){let n=0;for(let i=0;i<a.length;i++)n+=f(a[i]);return n} fold",
    );
    let mut eval = |s: &str| {
        ctx.eval(Source::from_bytes(s))
            .unwrap()
            .as_number()
            .unwrap()
    };
    assert_eq!(
        eval(
            "let a=Array(2048).fill(2); function make(k){return [x=>x*k,v=>k=v]} let [mul,set]=make(3);fold(a,mul)"
        ),
        12288.
    );
    assert!(stats(&f).number_iterations > 1900, "{:?}", stats(&f));
    assert_eq!(eval("fold(a,make(5)[0])"), 20480.);
    assert_eq!(eval("set(7);fold(a,mul)"), 28672.);
    assert_eq!(
        eval("let calls=0;set({valueOf(){calls++;return 3}});fold(a,mul)"),
        12288.
    );
    assert_eq!(eval("calls"), 2048.);
}

#[test]
fn dense_stack_respects_holes_length_and_inherited_setters() {
    let ctx = &mut Context::default();
    let ok = ctx
        .eval(Source::from_bytes(
            r"
 const a=[];let hits=0;
 if(a.push(1,2.5,'v')!==3||a.pop()!=='v'||a.pop()!==2.5||a.pop()!==1||a.length!==0)throw 1;
 const b=[1,2];Object.defineProperty(b,'length',{writable:false});
 try{b.pop();throw 2}catch(e){if(!(e instanceof TypeError))throw e}
 const c=Array(3);Array.prototype[2]=5;
 if(c.pop()!==5)throw 3;
 Object.defineProperty(Array.prototype,0,{set(v){hits+=v},configurable:true});
 a.push(7);delete Array.prototype[0];delete Array.prototype[2];
 hits===7 && a.length===1 && !(0 in a)
 ",
        ))
        .unwrap();
    assert_eq!(ok.as_boolean(), Some(true));
}

#[test]
fn indexed_concat_length_guards_the_method() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(s){let n=0;for(let i=0;i<s.length;i++)n+=s[i].concat('a','b','c').length;return n})",
    );
    let arg = ctx
        .eval(Source::from_bytes("'가😀x'.repeat(1024)"))
        .unwrap();
    assert_eq!(call(ctx, &f, arg.clone()), 16384.);
    assert!(stats(&f).number_iterations > 3900, "{:?}", stats(&f));
    ctx.eval(Source::from_bytes(
        "let hits=0;String.prototype.concat=function(){hits++;return 'Q'}",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, arg), 4096.);
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_i32(),
        Some(4096)
    );
}

#[test]
fn balanced_push_pop_forwards_only_guarded_values() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){let n=0,b=[];for(let i=0;i<a.length;i++){b.push(a[i]);n+=b.pop()}return n+b.length})",
    );
    let a = ctx.eval(Source::from_bytes("Array(2048).fill(2)")).unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 4096.);
    assert!(stats(&f).number_iterations > 1900, "{:?}", stats(&f));
    ctx.eval(Source::from_bytes("let hits=0; const oldPop=Array.prototype.pop; Array.prototype.pop=function(){hits++;return oldPop.call(this)+1}")).unwrap();
    assert_eq!(call(ctx, &f, a), 6144.);
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_i32(),
        Some(2048)
    );
}

#[test]
fn inlined_numeric_leaves_reuse_dead_temporaries_and_keep_live_arguments() {
    for (leaf, args) in [
        ("x=>(((x*2+3)*4-5)*6+7)*8-9", "i"),
        ("(x,y)=>((x*2+y)*3-x)*4+y", "i,i+1"),
        ("(x,k)=>x%k", "i-1024,17"),
        ("(x,k)=>x%k", "-i,-17"),
    ] {
        let src = format!("(function(f){{let s=0;for(let i=0;i<2048;i++)s+=f({args});return s}})");
        let st = differential_number(&src, leaf);
        assert!(
            st.inlined_calls == 1 && st.number_iterations > 3900,
            "{leaf} {st:?}"
        );
    }
}

#[test]
fn unary_sign_and_clz32_guard_numbers_and_replacements() {
    for name in ["sign", "clz32"] {
        let src =
            format!("(function(x){{let s=0;for(let i=0;i<512;i++)s=Math.{name}(x);return s}})");
        for value in [
            "0",
            "-0",
            "-0.2",
            "5e-324",
            "1",
            "2",
            "-1.5",
            "2147483648",
            "4294967296",
            "4294967297",
            "NaN",
            "Infinity",
            "-Infinity",
            "1e90",
        ] {
            let stats = differential_number(&src, value);
            if name == "sign" || value.parse::<f64>().unwrap().abs() < 1e15 {
                assert!(stats.number_iterations > 900, "{name} {value}: {stats:?}");
            }
        }
        let ctx = &mut Context::default();
        let f = function(ctx, &src);
        call(ctx, &f, 42);
        ctx.eval(Source::from_bytes(&format!(
            "let hits=0;Math.{name}=()=>{{hits++;return 77}}"
        )))
        .unwrap();
        assert_eq!(call(ctx, &f, 42), 77.);
        assert_eq!(
            ctx.eval(Source::from_bytes("hits")).unwrap().as_i32(),
            Some(512)
        );
    }
}

#[test]
fn binary_math_and_nested_arguments_preserve_ieee_and_word_semantics() {
    for expr in [
        "Math.min(x,0)",
        "Math.max(-0,x)",
        "Math.min(0,x)",
        "Math.max(x,-0)",
        "Math.max(-7,Math.min(5,x))",
        "Math.min(Math.abs(x),Math.sqrt(i))",
    ] {
        let src = format!("(function(x){{let v=0;for(let i=0;i<1024;i++)v={expr};return v}})");
        for x in ["-0", "0", "NaN", "Infinity", "-Infinity", "-2.5"] {
            let st = differential_number(&src, x);
            assert!(
                st.number_iterations > 1900 && st.inlined_calls > 0,
                "{expr} {x} {st:?}"
            );
        }
    }
    for x in [
        "1.25",
        "-7.5",
        "4294967295",
        "2147483648",
        "NaN",
        "Infinity",
        "1e99",
    ] {
        let st = differential_number(
            "(function(x){let s=0;for(let i=0;i<1024;i++)s+=Math.imul(x,i+1);return s})",
            x,
        );
        if x.parse::<f64>().unwrap().abs() < 1e12 {
            assert!(st.number_iterations > 1900, "{x} {st:?}");
        }
    }
}

#[test]
fn nested_math_checks_both_methods_and_replays_effects_once() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(x){let s=0;for(let i=0;i<512;i++)s+=Math.max(1,Math.min(x,10));return s})",
    );
    assert_eq!(call(ctx, &f, 20), 5120.);
    assert_eq!(stats(&f).inlined_calls, 2);
    let obj = ctx
        .eval(Source::from_bytes(
            "let hits=0;({valueOf(){hits++;return 3}})",
        ))
        .unwrap();
    assert_eq!(call(ctx, &f, obj), 1536.);
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_i32(),
        Some(512)
    );
    ctx.eval(Source::from_bytes(
        "hits=0;Object.defineProperty(Math,'min',{get(){hits++;return ()=>4}})",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, 2), 2048.);
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_i32(),
        Some(512)
    );
}

#[test]
fn inline_math_wrappers_guard_the_actual_closure_and_intrinsics() {
    let src = "(function(f){let s=0;for(let i=0;i<1024;i++)s+=f(i);return s})";
    for (leaf, sites) in [
        ("(k=>x=>Math.abs(x-k))(3)", 2),
        ("x=>Math.max(-30,Math.min(30,x))", 3),
        ("x=>Math.imul(x+3,Math.abs(x-5))", 3),
    ] {
        let st = differential_number(src, leaf);
        assert!(
            st.inlined_calls == sites && st.number_iterations > 1900,
            "{leaf} {st:?}"
        );
    }
    let ctx = &mut Context::default();
    let f = function(ctx, src);
    let a = ctx
        .eval(Source::from_bytes("let make=k=>x=>Math.abs(x-k);make(0)"))
        .unwrap();
    assert_eq!(call(ctx, &f, a), 523_776.);
    assert_eq!(stats(&f).inlined_calls, 2);
    let b = ctx.eval(Source::from_bytes("make(1)")).unwrap();
    assert_eq!(call(ctx, &f, b.clone()), 522_754.);
    ctx.eval(Source::from_bytes(
        "let hits=0;Object.defineProperty(Math,'abs',{get(){hits++;return ()=>7}})",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, b), 7168.);
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_i32(),
        Some(1024)
    );
    differential_number(src, "(Math=>x=>Math.abs(x))({abs:x=>x+42})");
}

#[test]
fn word_masks_recheck_the_live_length_and_preserve_index_semantics() {
    for key in ["i&3", "3&i", "i&5", "(i-1)&3", "(i+0.25)&3", "i>>>32"] {
        let src = format!("(function(a){{let s=0;for(let i=0;i<512;i++)s+=a[{key}];return s}})");
        for array in ["new Float64Array([1,2,3,4])", "new Float64Array([1,2,3])"] {
            let stats = differential_number(&src, array);
            if key == "i&3" && array.ends_with("4])") {
                assert!(stats.number_iterations > 800);
            }
        }
    }
}

#[test]
fn mixed_counted_loops_match_vm_at_polls_and_forward_edges() {
    for (src, n) in [
        (
            "(function(n){const keys=['a','b','c','d'];let o={},s=0;for(let i=0;i<n;i++){const k=keys[i&3];o[k]=(o[k]||0)+i;s+=o[k]}return s})",
            65599,
        ),
        (
            "(function(n){let o={a:1,b:2},s=0;for(let i=n;i>=0;i--){let k=(i&1)?'a':'b';o[k]+=i;s+=o[k]}return s})",
            1030,
        ),
        (
            "(function(n){let s=0;for(let i=0;i<=n;i++){let v=JSON.parse('{\"x\":1}');v.x+=i;s+=JSON.stringify(v).length}return s})",
            231,
        ),
        (
            "(function(n){let s=0;for(let i=0;i<n;i++){let obj={a:i,b:i+1};let a=[obj.a,obj.b];s+=a[i&1]}return s})",
            319,
        ),
        (
            "(function(n){const r=/a([0-9]+)/;let s=0;for(let i=0;i<n;i++){let m=r.exec('a58');s+=Number(m[1])+m[0].length}return s})",
            312,
        ),
    ] {
        let ctx = &mut Context::default();
        let f = function(ctx, src);
        ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
        let expected = call(ctx, &f, n);
        assert_eq!(stats(&f).mixed_compilations, 0);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        assert_eq!(call(ctx, &f, n), expected, "{src}");
        let s = stats(&f);
        assert_eq!(s.mixed_compilations, 1, "{src} {s:?}");
        assert!(s.mixed_iterations > n as u64 - 100, "{src} {s:?}");
        assert_eq!(s.mixed_iterations, s.iterations.iter().sum::<u64>());
        assert_eq!(s.number_iterations, 0);
        assert_eq!(s.side_exits, 0);
    }
}

#[test]
fn mixed_effects_are_not_replayed_on_throw() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "let writes=0, reads=0, last=0;
        const log={set x(v){writes++;last=v},get x(){reads++;if(last===180)throw 731;return last}};
        (function(n){let s=0;for(let i=0;i<n;i++){log.x=i; s+=log.x}return s})",
    );
    let error = f
        .call(&JsValue::undefined(), &[500.into()], ctx)
        .unwrap_err();
    assert_eq!(error.as_opaque().and_then(JsValue::as_i32), Some(731));
    assert_eq!(
        ctx.eval(Source::from_bytes("writes*1000+reads"))
            .unwrap()
            .as_i32(),
        Some(181_181)
    );
    let s = stats(&f);
    assert!(s.mixed_iterations > 100 && s.side_exits > 0, "{s:?}");
}

#[test]
fn mixed_bound_change_and_ordinary_function_resume_at_live_pc() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "let invoked=0;function addOne(v){invoked++;return v+1}
        (function(n){let s=0;for(let i=0;i<n;i++){if(i===137)n=190;s+=addOne(i)}return s})",
    );
    assert_eq!(call(ctx, &f, 512), 18145.);
    assert_eq!(
        ctx.eval(Source::from_bytes("invoked")).unwrap().as_i32(),
        Some(190)
    );
    assert!(stats(&f).side_exits > 0, "{:?}", stats(&f));
}

#[cfg(feature = "inferno-aot")]
#[test]
fn mixed_cache_cannot_run_in_aot_only_mode() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=JSON.stringify(i).length;return s})",
    );
    let expected = call(ctx, &f, 512);
    let before = stats(&f);
    assert!(before.mixed_iterations > 400);
    ctx.enable_inferno_aot_only();
    assert_eq!(call(ctx, &f, 512), expected);
    assert_eq!(stats(&f).iterations, before.iterations);
}

#[test]
fn mixed_computed_slots_observe_key_conversions_and_descriptor_changes() {
    for setup in [
        "let o={a:1},k='a';",
        "let o=Object.create({a:1}),k='a';",
        "let o={a:1},k={toString(){calls++;return 'a'}};",
        "let o={a:1},k=Symbol();o[k]=1;",
        "let o=[1],k=0;",
        "let o={a:1},k='a';Object.defineProperty(o,k,{writable:false});",
        "let o=new Proxy({a:1},{get(t,k){calls++;return t[k]},set(t,k,v){calls++;t[k]=v;return true}}),k='a';",
    ] {
        let src = format!(
            "(function(n){{let calls=0,s=0;{setup}for(let i=0;i<n;i++){{o[k]+=i;s+=o[k]}}return s+calls}})"
        );
        let ctx = &mut Context::default();
        let f = function(ctx, &src);
        ctx.runtime_limits_mut().set_loop_iteration_limit(1000);
        let reference = call(ctx, &f, 301);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        assert_eq!(call(ctx, &f, 301), reference, "{src}");
        assert!(stats(&f).mixed_iterations > 200, "{src} {:?}", stats(&f));
    }
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let o={a:1},k='a',s=0;for(let i=0;i<n;i++){if(i===88) Object.defineProperty(o,k,{writable:false});o[k]+=1;s+=o[k]}return s})",
    );
    assert_eq!(
        call(ctx, &f, 200),
        f64::from((2..=89).sum::<i32>()) + 112. * 89.
    );
    assert!(stats(&f).mixed_iterations > 150, "{:?}", stats(&f));
}

#[test]
fn mixed_index_expressions_match_vm_and_guard_mutations() {
    for (body, sites, exits) in [
        ("let a=[i&7,i>>>0,i+n,i+n];s+=a[0]+a[1]+a[2]+a[3]", 4, false),
        (
            "let a=[i>>n,i<<i,i^i,i|32];s+=a[0]+a[1]+a[2]+a[3]",
            4,
            false,
        ),
        ("let a=[i*n,i/3,i-i,i&0];s+=a[0]+a[1]+a[2]+a[3]", 4, false),
        (
            "let a=[i*2147483647,i+5,i-12,i>>>n,i&3];s+=a[0]+a[1]+a[2]+a[3]+a[4]",
            4,
            false,
        ),
        ("i+=1;let a=[i&7,i*n];s+=a[0]+a[1]", 2, true),
        ("n-=1;let a=[i+n];s+=a[0]", 1, true),
    ] {
        let src = format!("(function(n){{let s=0;for(let i=-31;i<n;i++){{{body}}}return s}})");
        let ctx = &mut Context::default();
        let f = function(ctx, &src);
        ctx.runtime_limits_mut().set_loop_iteration_limit(4096);
        let expected = call(ctx, &f, 321);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        assert_eq!(call(ctx, &f, 321), expected, "{body}");
        let s = stats(&f);
        assert_eq!(s.mixed_expressions, sites, "{body} {s:?}");
        assert_eq!(s.side_exits > 0, exits, "{body} {s:?}");
    }
}

#[test]
fn mixed_slots_follow_shapes_keys_and_mutations() {
    let ctx = &mut Context::default();
    let src = "(function(n){
      const desc={get(){return 9},configurable:true};
      const rows=[{x:1,y:2},{y:3,x:4},{a:5,x:6,y:7}];
      let s=0;
      for(let i=0;i<n;i++){
        let o=rows[i%3], k=(i&1)?'x':'y';
        o[k]+=1; o.x+=o[k]; s+=o.x+o.y;
        if(i===121) Object.defineProperty(o,'x',desc);
      }return s})";
    let f = function(ctx, src);
    ctx.runtime_limits_mut().set_loop_iteration_limit(1000);
    let expected = call(ctx, &f, 450);
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    assert_eq!(call(ctx, &f, 450), expected);
    let s = stats(&f);
    assert!(s.mixed_slot_hits > 300, "{s:?}");
}

#[test]
fn mixed_json_matches_vm_with_nested_data_and_observable_fallbacks() {
    for (setup, body, fast) in [
        (
            r#"const text='{"z":0,"a":[true,false,null,{"p":"😃"}],"z":2,"__proto__":9}';"#,
            "let o=JSON.parse(text);o.z+=i;s+=JSON.stringify(o).length+o.__proto__;",
            true,
        ),
        (
            "let hits=0; const o={get x(){return ++hits},y:[1,2]};",
            "s+=JSON.stringify(o).length+hits;",
            false,
        ),
        (
            "let hits=0;const proto={toJSON(){return ++hits}},o=Object.create(proto);",
            "s+=JSON.stringify(o).length+hits;",
            false,
        ),
        (
            "const rev=(k,v)=>v,rep=(k,v)=>v;",
            "s+=JSON.stringify(JSON.parse('[1.125,-0]',rev),rep).length;",
            false,
        ),
        (
            "const fake=()=>({x:27});",
            "if(i===151) JSON.parse=fake;s+=JSON.parse('{\"x\":1}').x;",
            false,
        ),
    ] {
        let src = format!("(function(n){{{setup}let s=0;for(let i=0;i<n;i++){{{body}}}return s}})");
        let vm = &mut Context::default();
        vm.runtime_limits_mut().set_loop_iteration_limit(1000);
        let reference = function(vm, &src);
        let expected = call(vm, &reference, 200);
        let ctx = &mut Context::default();
        let f = function(ctx, &src);
        assert_eq!(call(ctx, &f, 200), expected, "{src}");
        let s = stats(&f);
        assert!(s.mixed_iterations > 100, "{src} {s:?}");
        if fast {
            assert!(
                s.mixed_json_parses > 100 && s.mixed_json_strings > 100,
                "{s:?}"
            );
        } else {
            assert_eq!(s.mixed_json_strings, 0);
            if setup.contains("fake") {
                assert!(
                    s.mixed_json_parses > 100 && s.mixed_json_parses < 151 && s.side_exits > 0,
                    "{s:?}"
                );
            }
        }
    }
}

#[test]
fn mixed_string_and_regexp_intrinsics_guard_live_methods() {
    for (setup, body, kind) in [
        (
            "const t='a😄bc';",
            "let v=[t.slice(-3),t.substring(3,1)];s+=v[0].length+v[1].charCodeAt(1)+t.charAt(i&7).length;",
            1,
        ),
        (
            "const t='a😄bc';",
            "let v=t.concat('x','z');s+=v.indexOf('b')+v.includes('😄')+v.startsWith('a')+v.endsWith('z');",
            1,
        ),
        (
            "const r=/^(.)/u;",
            "let v=r.exec('😄x');s+=v[1].length+r.test('😄x');",
            2,
        ),
        ("const r=/x/g;", "s+=r.test('xx')+r.lastIndex;", 0),
        (
            "let hits=0;const r=/x/;r.exec=()=>{hits++;return null};",
            "s+=r.test('xx')+hits;",
            0,
        ),
        (
            "const r=/x/;let hits=0;r.lastIndex={valueOf(){return ++hits}};",
            "s+=r.test('xx')+hits;",
            0,
        ),
        (
            "const t='abc', custom=()=>47;",
            "if(i===155)String.prototype.charCodeAt=custom;s+=t.charCodeAt(i&1);",
            1,
        ),
    ] {
        let src = format!("(function(n){{{setup}let s=0;for(let i=0;i<n;i++){{{body}}}return s}})");
        let vm = &mut Context::default();
        vm.runtime_limits_mut().set_loop_iteration_limit(1000);
        let reference = function(vm, &src);
        let expected = call(vm, &reference, 200);
        let ctx = &mut Context::default();
        let f = function(ctx, &src);
        assert_eq!(call(ctx, &f, 200), expected, "{src}");
        let s = stats(&f);
        assert!(s.mixed_iterations > 100, "{src} {s:?}");
        match kind {
            1 => assert!(s.mixed_string_calls > 100, "{src} {s:?}"),
            2 => assert!(s.mixed_regexp_calls > 300, "{src} {s:?}"),
            _ => assert_eq!(s.mixed_regexp_calls, 0, "{src}"),
        }
    }
}

#[test]
fn mixed_inlines_numeric_leaves_at_the_call_pc() {
    for (src, sites) in [
        (
            "(function(n){function mix(x,y,z){return (x*y+z)/(y+1)}const o={x:0};let s=0;for(let i=0;i<n;i++){o.x=mix(i,2,i+3);o.y=o.x;s+=o.y}return s})",
            1,
        ),
        (
            "(function(n){const f=x=>x*2+1,g=(x,y)=>x-y,o={};let s=0;for(let i=0;i<n;i++){o.x=f(i);o.y=g(o.x,i);s+=o.y}return s})",
            2,
        ),
        (
            "(function(n){function make(k){return x=>x*k+1}const fs=[make(2),make(7)],o={x:0};let s=0;for(let i=0;i<n;i++){o.x=fs[i&1](i);s+=o.x}return s})",
            1,
        ),
        (
            "(function(n){const k=8,f=()=>k+3;let s=0;for(let i=0;i<n;i++){let o={x:f()};s+=o.x+i}return s})",
            1,
        ),
    ] {
        let ctx = &mut Context::default();
        let f = function(ctx, src);
        ctx.runtime_limits_mut().set_loop_iteration_limit(2048);
        let expected = call(ctx, &f, 731);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        assert_eq!(call(ctx, &f, 731), expected, "{src}");
        let s = stats(&f);
        assert_eq!(s.inlined_calls, sites, "{src} {s:?}");
        assert!(s.mixed_inline_hits > 600 * u64::from(sites), "{src} {s:?}");
    }
}

#[test]
fn mixed_closure_captures_and_targets_are_live() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "function work(n,f){let o={x:0},s=0;for(let i=0;i<n;i++){o.x=f(i);o.y=o.x;s+=o.y}return s}work",
    );
    let mut eval = |s: &str| {
        ctx.eval(Source::from_bytes(s))
            .unwrap()
            .as_number()
            .unwrap()
    };
    assert_eq!(
        eval("function make(k){return [x=>x+k,v=>k=v]}let [add,set]=make(1);work(512,add)"),
        131328.
    );
    let hits = stats(&f).mixed_inline_hits;
    assert!(hits > 400, "{:?}", stats(&f));
    assert_eq!(eval("set(3);work(512,add)"), 132352.);
    assert_eq!(eval("work(512,make(4)[0])"), 132864.);
    assert!(stats(&f).mixed_inline_hits > hits + 900);
    assert_eq!(
        eval("let calls=0;set({valueOf(){calls++;return 3}});work(512,add)"),
        132352.
    );
    assert_eq!(eval("calls"), 512.);
    assert_eq!(eval("work(512,x=>x*2)"), 261632.);
}

#[test]
fn mixed_property_updates_preserve_conversions_and_short_circuiting() {
    let src = "(function(n){
        let calls=0;
        const key={toString(){calls++;return 'field'}};
        const value={valueOf(){calls++;return 11}};
        let o={field:0},s=0;
        for(let i=0;i<n;i++){
            let k=(i&1)?key:('fiel'+ 'd');
            o[k]=(i&2) ? 'str' : i;
            o[k]+=(i&4)?value:2;
            s+=(o[k] && (o[k].length || o[k])) || 1;
        }
        return s+calls;
    })";
    let ctx = &mut Context::default();
    let f = function(ctx, src);
    ctx.runtime_limits_mut().set_loop_iteration_limit(2048);
    let expected = call(ctx, &f, 512);
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    assert_eq!(call(ctx, &f, 512), expected);
    assert!(stats(&f).mixed_iterations > 400, "{:?}", stats(&f));
}

#[test]
fn number_leaf_store_and_readback_share_one_batch() {
    for src in [
        "(function(n){function mix(x,y,z){return (x*y+z)/(y+1)} const o={x:0}; let s=0; for(let i=0;i<n;i++){o.x=mix(i,2,i+3);s+=o.x} return s+o.x})",
        "(function(n){const k=3,f=x=>x*k+2;const o={x:0};let s=0;for(let i=0;i<n;i++){o.x=f(i);s+=o.x}return s+o.x})",
        "(function(n){const f=x=>x*2+1;let a=new Uint8Array(32),s=0;for(let i=0;i<n;i++){a[i&31]=f(i);s+=a[i&31]}return s+a[0]})",
    ] {
        let ctx = &mut Context::default();
        let f = function(ctx, src);
        ctx.runtime_limits_mut().set_loop_iteration_limit(100000);
        let reference = call(ctx, &f, 66000);
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        assert_eq!(call(ctx, &f, 66000), reference, "{src}");
        let s = stats(&f);
        assert!(
            s.inlined_calls > 0 && s.number_iterations > 65000 && s.mixed_iterations == 0,
            "{src} {s:?}"
        );
    }
}

#[test]
fn number_inlined_stores_recheck_closure_and_destination() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "function write(n,f,o){let s=0;for(let i=0;i<n;i++){o.x=f(i);s+=o.x}return s}write",
    );
    let mut eval = |s: &str| {
        ctx.eval(Source::from_bytes(s))
            .unwrap()
            .as_number()
            .unwrap()
    };
    assert_eq!(
        eval("function make(k){return x=>x+k}let obj={x:0};write(512,make(1),obj)"),
        131328.
    );
    assert!(stats(&f).number_iterations > 400, "{:?}", stats(&f));
    assert_eq!(eval("write(512,make(4),obj)"), 132864.);
    assert_eq!(
        eval(
            "let hits=0;Object.defineProperty(obj,'x',{set(v){hits++},get(){return 3}});write(512,make(2),obj)"
        ),
        1536.
    );
    assert_eq!(eval("hits"), 512.);
    assert_eq!(eval("write(512,x=>x<10,{x:1})"), 10.);
}

fn paths(f: &JsObject) -> super::TraceStats {
    f.downcast_ref::<OrdinaryFunction>()
        .unwrap()
        .codeblock()
        .jit_trace_stats()
}

#[test]
fn path_jit_follows_branches_outside_loops() {
    for (comparison, less, equal, greater) in [
        ("<", true, false, false),
        ("<=", true, true, false),
        (">", false, false, true),
        (">=", false, true, true),
    ] {
        let ctx = &mut Context::default();
        let f = function(
            ctx,
            &format!("(function(x){{ if(x {comparison} 5) return x*3+4; return x/2-7; }})"),
        );
        for i in 0..400 {
            let (x, yes) = match i % 4 {
                0 => (2., less),
                1 => (5., equal),
                2 => (9., greater),
                _ => (f64::NAN, false),
            };
            let actual = call(ctx, &f, x);
            let expected = if yes { x * 3. + 4. } else { x / 2. - 7. };
            assert!(actual == expected || (actual.is_nan() && expected.is_nan()));
        }
        let s = paths(&f);
        assert!(
            s.executions.iter().sum::<u64>() > 250
                && s.side_traces > 0
                && s.branch_exits > 0
                && s.paired_executions > 200,
            "{comparison} {s:?}"
        );
    }
}

#[test]
fn path_jit_paired_unordered_comparisons_select_the_false_arm() {
    let ctx = &mut Context::default();
    for comparison in ["<", "<=", ">", ">="] {
        // A result derived from x or y could be NaN on either arm.
        let f = function(
            ctx,
            &format!("(function(x,y,z){{if(x {comparison} y)return z*3+4;return z/2-7;}})"),
        );
        for i in 0..400 {
            let (x, y) = match i % 4 {
                0 => (1., 2.),
                1 => (2., 1.),
                2 => (f64::NAN, 2.),
                _ => (1., f64::NAN),
            };
            let result = f
                .call(&JsValue::undefined(), &[x.into(), y.into(), 6.into()], ctx)
                .unwrap();
            let taken = if comparison.starts_with('<') {
                x < y
            } else {
                x > y
            };
            assert_eq!(result.as_number(), Some(if taken { 22. } else { -4. }));
        }
        let s = paths(&f);
        assert!(s.paired_executions > 300, "{comparison} {s:?}");
    }
}

#[test]
fn path_jit_splits_at_effects_and_preserves_coercion() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(x){let y=x*3+4; globalThis.hits++; return y*2-7;})",
    );
    ctx.eval(Source::from_bytes("globalThis.hits=0")).unwrap();
    for i in 0..256 {
        assert_eq!(call(ctx, &f, i), f64::from(i) * 6. + 1.);
    }
    let before = paths(&f);
    assert!(before.executions.iter().sum::<u64>() > 350, "{before:?}");
    let object = ctx
        .eval(Source::from_bytes("({valueOf(){hits+=10; return 2;}})"))
        .unwrap();
    assert_eq!(call(ctx, &f, object), 13.);
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_number(),
        Some(267.)
    );
    assert!(paths(&f).type_exits > before.type_exits);
    let throwing = ctx
        .eval(Source::from_bytes("({valueOf(){hits++; throw 1;}})"))
        .unwrap();
    assert!(f.call(&JsValue::undefined(), &[throwing], ctx).is_err());
    assert_eq!(
        ctx.eval(Source::from_bytes("hits")).unwrap().as_number(),
        Some(268.)
    );
}

#[test]
fn path_jit_cached_code_respects_limits_and_aot() {
    let ctx = &mut Context::default();
    let f = function(ctx, "(function(x){return x*3/2;})");
    for i in 0..160 {
        assert_eq!(call(ctx, &f, i), f64::from(i) * 1.5);
    }
    assert_eq!(call(ctx, &f, -0.0).to_bits(), (-0.0f64).to_bits());
    let before = paths(&f);
    assert!(before.instructions > 0, "{before:?}");
    ctx.runtime_limits_mut().set_loop_iteration_limit(100);
    assert_eq!(call(ctx, &f, 4), 6.);
    assert_eq!(paths(&f), before);
    #[cfg(feature = "inferno-aot")]
    {
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        ctx.enable_inferno_aot_only();
        assert_eq!(call(ctx, &f, 8), 12.);
        assert_eq!(paths(&f), before);
    }
}

#[test]
fn path_jit_spans_long_expressions_inside_called_functions() {
    let ctx = &mut Context::default();
    let leaf = function(
        ctx,
        "(function(x){let t=x*x+x*x+x*x+x*x+x*x;t=t*5-11;t=t/2+1;t=t*3+7;return t*5-11;})",
    );
    // Force an eager structure map before the first path is recorded.
    let _ = leaf
        .downcast_ref::<OrdinaryFunction>()
        .unwrap()
        .codeblock()
        .structure_map();
    let caller = function(ctx, "(function(f,x){let v=f(x);return v*2+3;})");
    for i in 0..4400 {
        let x = f64::from(i % 97);
        let result = caller
            .call(&JsValue::undefined(), &[leaf.clone().into(), x.into()], ctx)
            .unwrap();
        let t = (5. * x * x * 5. - 11.) / 2. + 1.;
        assert_eq!(
            result.as_number(),
            Some(((t * 3. + 7.) * 5. - 11.) * 2. + 3.)
        );
    }
    let s = paths(&leaf);
    assert!(s.instructions > 4400 * 12, "{s:?}");
    #[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
    assert!(s.executions[2] > 0, "{s:?}");
    let outer = paths(&caller);
    assert!(outer.instructions > 4400, "{outer:?}");
}

#[test]
fn path_jit_links_hot_continuations_without_replaying_the_prefix() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(x){let t=x*3+7;t=t*5-11;t=t/2+1;t=t*3+7;t=t*5-11;t=t/2+1;t=t*3+7;t=t*5-11;t=t/2+1;return t;})",
    );
    for i in -256..256 {
        let mut t = f64::from(i);
        for _ in 0..3 {
            t = ((t * 3. + 7.) * 5. - 11.) / 2. + 1.;
        }
        assert_eq!(call(ctx, &f, i), t);
    }
    let s = paths(&f);
    assert!(s.linked_executions > 400, "{s:?}");
}

#[test]
fn path_jit_guards_branched_callees_and_commits_the_call_once() {
    let ctx = &mut Context::default();
    let f = function(ctx, "(function(x){if(x<5)return x*3+7;return x/2-11;})");
    let caller = function(ctx, "(function(f,x){return f(x)*2+1;})");
    let invoke = |ctx: &mut Context, f: &JsObject, x: JsValue| {
        caller
            .call(&JsValue::undefined(), &[f.clone().into(), x], ctx)
            .unwrap()
            .as_number()
            .unwrap()
    };
    for i in 0..300 {
        let x = f64::from(i % 11);
        assert_eq!(
            invoke(ctx, &f, x.into()),
            if x < 5. { x * 6. + 15. } else { x - 21. }
        );
    }
    let s = paths(&caller);
    assert!(s.inlined_calls > 240 && s.linked_executions > 240, "{s:?}");
    let replacement = function(ctx, "(function(x){globalThis.seen++; return x+10;})");
    let object = ctx
        .eval(Source::from_bytes(
            "globalThis.seen=0; ({valueOf(){seen++;return 3;}})",
        ))
        .unwrap();
    assert_eq!(invoke(ctx, &replacement, 5.into()), 31.);
    assert_eq!(invoke(ctx, &f, object), 33.);
    assert_eq!(
        ctx.eval(Source::from_bytes("seen")).unwrap().as_number(),
        Some(3.)
    );
    assert_eq!(paths(&caller).call_exits, s.call_exits + 2);
    #[cfg(feature = "inferno-aot")]
    {
        let before = paths(&caller);
        ctx.enable_inferno_aot_only();
        assert_eq!(invoke(ctx, &f, 6.into()), -15.);
        assert_eq!(paths(&caller), before);
    }
}

#[test]
fn path_jit_reloads_the_current_closure_at_the_call_site() {
    let ctx = &mut Context::default();
    let make = function(ctx, "(function(k){return x=>x*k+1;})");
    let make_fn =
        |ctx: &mut Context, k: i32| make.call(&JsValue::undefined(), &[k.into()], ctx).unwrap();
    let closures = [make_fn(ctx, 2), make_fn(ctx, 7)];
    let caller = function(ctx, "(function(f,x){return f(x)+9;})");
    for i in 0..300 {
        let r = caller
            .call(
                &JsValue::undefined(),
                &[closures[i % 2].clone(), 3.into()],
                ctx,
            )
            .unwrap();
        assert_eq!(r.as_number(), Some(if i % 2 == 0 { 16. } else { 31. }));
    }
    assert!(paths(&caller).inlined_calls > 240, "{:?}", paths(&caller));
}

#[test]
fn path_jit_reads_polymorphic_fields_without_replaying_getters() {
    let ctx = &mut Context::default();
    let f = function(ctx, "(function(o){return o.x*3+o.y*5;})");
    let a = ctx
        .eval(Source::from_bytes("globalThis.obj={x:2,y:3};obj"))
        .unwrap();
    let b = ctx.eval(Source::from_bytes("({y:4,x:7})")).unwrap();
    for i in 0..500 {
        let (o, expected) = if i % 2 == 0 { (&a, 21.) } else { (&b, 41.) };
        assert_eq!(call(ctx, &f, o.clone()), expected);
    }
    let before = paths(&f);
    assert!(before.property_reads > 800, "{before:?}");
    ctx.eval(Source::from_bytes("obj.x=12")).unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 51.);
    ctx.eval(Source::from_bytes(
        "globalThis.reads=0; Object.defineProperty(obj,'y',{get(){reads++;return 4;}})",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 56.);
    assert_eq!(
        ctx.eval(Source::from_bytes("reads")).unwrap().as_number(),
        Some(1.)
    );
    ctx.eval(Source::from_bytes(
        "Object.defineProperty(obj,'y',{get(){reads++;throw 8;}})",
    ))
    .unwrap();
    assert!(f.call(&JsValue::undefined(), &[a], ctx).is_err());
    assert_eq!(
        ctx.eval(Source::from_bytes("reads")).unwrap().as_number(),
        Some(2.)
    );
    assert!(paths(&f).type_exits > before.type_exits);
    assert_eq!(call(ctx, &f, b), 41.);
}

#[test]
fn path_jit_observes_inherited_slot_changes_and_proxy_traps() {
    let ctx = &mut Context::default();
    let f = function(ctx, "(function(o){return o.x*3+2;})");
    let a = ctx
        .eval(Source::from_bytes(
            "globalThis.parent={x:4};globalThis.child=Object.create(parent);child",
        ))
        .unwrap();
    for _ in 0..200 {
        assert_eq!(call(ctx, &f, a.clone()), 14.);
    }
    ctx.eval(Source::from_bytes("parent.x=5")).unwrap();
    assert_eq!(call(ctx, &f, a.clone()), 17.);
    ctx.eval(Source::from_bytes(
        "globalThis.reads=0;Object.defineProperty(parent,'x',{get(){reads++;return 11;}})",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, a), 35.);
    let proxy = ctx
        .eval(Source::from_bytes(
            "new Proxy({x:4},{get(o,k){reads++; return 7;}})",
        ))
        .unwrap();
    assert_eq!(call(ctx, &f, proxy), 23.);
    assert_eq!(
        ctx.eval(Source::from_bytes("reads")).unwrap().as_number(),
        Some(2.)
    );
}

#[test]
fn path_jit_groups_only_identical_receivers_and_reloads_live_fields() {
    let ctx = &mut Context::default();
    let f = function(ctx, "(function(a,b){return a.x*3+b.x*7;})");
    let a = ctx
        .eval(Source::from_bytes("globalThis.left={x:2};left"))
        .unwrap();
    let b = ctx.eval(Source::from_bytes("({x:9})")).unwrap();
    let invoke = |ctx: &mut Context, b: &JsValue| {
        f.call(&JsValue::undefined(), &[a.clone(), b.clone()], ctx)
            .unwrap()
            .as_number()
            .unwrap()
    };
    for _ in 0..200 {
        assert_eq!(invoke(ctx, &a), 20.);
    }
    let before = paths(&f);
    assert!(before.property_reads > 200, "{before:?}");
    assert_eq!(before.receiver_checks * 2, before.property_reads);
    assert_eq!(invoke(ctx, &b), 69.);
    assert_eq!(paths(&f).receiver_checks, before.receiver_checks + 2);
    ctx.eval(Source::from_bytes("left.x=4;")).unwrap();
    assert_eq!(invoke(ctx, &a), 40.);
    let getter = ctx
        .eval(Source::from_bytes(
            "globalThis.count=0;({get x(){count++;return 11;}})",
        ))
        .unwrap();
    assert_eq!(invoke(ctx, &getter), 89.);
    assert_eq!(invoke(ctx, &a), 40.);
    assert_eq!(
        ctx.eval(Source::from_bytes("count")).unwrap().as_number(),
        Some(1.)
    );
}

#[test]
fn path_jit_inlines_nested_numeric_callbacks_and_guards_replacement() {
    let ctx = &mut Context::default();
    let caller = function(ctx, "(function(w,f,x){return w(f,x)+3;})");
    let wrapper = function(ctx, "(function(f,x){return f(x+1)*2+f(x-1);})");
    let make = function(ctx, "(function(k){return x=>x*k+1;})");
    let a = make.call(&JsValue::undefined(), &[2.into()], ctx).unwrap();
    let b = make.call(&JsValue::undefined(), &[5.into()], ctx).unwrap();
    let invoke = |ctx: &mut Context, f: JsValue, x: JsValue| {
        caller.call(&JsValue::undefined(), &[wrapper.clone().into(), f, x], ctx)
    };
    for i in 0..200 {
        let (f, k) = if i % 2 == 0 { (&a, 2) } else { (&b, 5) };
        assert_eq!(
            invoke(ctx, f.clone(), i.into()).unwrap().as_number(),
            Some(f64::from((3 * i + 1) * k + 6))
        );
    }
    let s = paths(&caller);
    assert!(s.nested_calls > 300, "{s:?}");
    let other = ctx
        .eval(Source::from_bytes(
            "globalThis.count=0;(function(x){count++;return x;})",
        ))
        .unwrap();
    assert_eq!(invoke(ctx, other, 4.into()).unwrap().as_number(), Some(16.));
    assert_eq!(
        ctx.eval(Source::from_bytes("count")).unwrap().as_number(),
        Some(2.)
    );
    let throwing = ctx
        .eval(Source::from_bytes("({valueOf(){count++;throw 7;}})"))
        .unwrap();
    assert!(invoke(ctx, a.clone(), throwing).is_err());
    assert_eq!(
        ctx.eval(Source::from_bytes("count")).unwrap().as_number(),
        Some(3.)
    );
    assert_eq!(paths(&caller).nested_calls, s.nested_calls);
    ctx.runtime_limits_mut().set_recursion_limit(2);
    assert!(invoke(ctx, a, 1.into()).is_err());
}

#[test]
fn path_jit_nested_binding_is_rechecked_after_reassignment() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(){let inner=x=>x*3+7;globalThis.swap=()=>{inner=x=>x-2;};return function(x){return inner(x+1)*2-3;}})()",
    );
    let caller = function(ctx, "(function(w,x){return w(x);})");
    let invoke = |ctx: &mut Context| {
        caller
            .call(&JsValue::undefined(), &[f.clone().into(), 5.into()], ctx)
            .unwrap()
            .as_number()
    };
    for _ in 0..160 {
        assert_eq!(invoke(ctx), Some(47.));
    }
    let before = paths(&caller);
    assert!(before.nested_calls > 100, "{before:?}");
    ctx.eval(Source::from_bytes("swap()")).unwrap();
    assert_eq!(invoke(ctx), Some(5.));
    assert!(paths(&caller).call_exits > before.call_exits);
}

#[test]
fn path_jit_keeps_distinct_arm_inputs_separate() {
    let ctx = &mut Context::default();
    let f = function(ctx, "(function(x,y,z){if(x<0)return y*2+1;return z*3-1;})");
    for i in 0..300 {
        let x = if i % 2 == 0 { -1 } else { 1 };
        let actual = f
            .call(&JsValue::undefined(), &[x.into(), 4.into(), 9.into()], ctx)
            .unwrap();
        assert_eq!(actual.as_number(), Some(if x < 0 { 9. } else { 26. }));
    }
    let s = paths(&f);
    assert!(s.side_traces > 0 && s.paired_executions == 0, "{s:?}");
}

#[test]
fn path_jit_paired_arms_keep_signed_zero_and_exit_before_coercion() {
    let ctx = &mut Context::default();
    let f = function(ctx, "(function(x){if(x<=0)return x*2*2;return x*3*3;})");
    for i in 0..4500 {
        let x = if i % 2 == 0 { -0.0f64 } else { 1. };
        let y = call(ctx, &f, x);
        assert_eq!(
            y.to_bits(),
            (if i % 2 == 0 { -0.0f64 } else { 9. }).to_bits()
        );
    }
    let s = paths(&f);
    assert!(s.paired_executions > 4200, "{s:?}");
    let obj = ctx
        .eval(Source::from_bytes(
            "globalThis.reads=0;({valueOf(){reads++;return -2;}})",
        ))
        .unwrap();
    assert_eq!(call(ctx, &f, obj), -8.);
    assert_eq!(
        ctx.eval(Source::from_bytes("reads")).unwrap().as_number(),
        Some(2.)
    );
    assert!(paths(&f).type_exits > s.type_exits);
}

#[test]
fn path_jit_unavoidable_store_does_not_interrupt_hot_arms() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(n){let o={},i=0,s=0;do{let x=i&255;if((x&1)<1){s+=x*3+7}else{s+=x/2-11}o.x=i;i++;}while(i<n);return s+o.x;})",
    );
    let n = 10000;
    let sum: f64 = (0..n)
        .map(|i| {
            let x = f64::from(i & 255);
            if i % 2 == 0 {
                x * 3. + 7.
            } else {
                x / 2. - 11.
            }
        })
        .sum();
    assert_eq!(call(ctx, &f, n), sum + f64::from(n - 1));
    let s = paths(&f);
    assert!(s.paired_executions > 9900, "{s:?}");
}

#[cfg(not(feature = "jsvalue-enum"))]
fn run_record_script(source: &str) -> (JsValue, Vec<LoopStats>) {
    let ctx = &mut Context::default();
    let script = crate::Script::parse(Source::from_bytes(source), None, ctx).unwrap();
    let block = script.codeblock(ctx).unwrap();
    let value = script.evaluate(ctx).unwrap();
    (value, block.jit_loop_stats().collect())
}

#[cfg(not(feature = "jsvalue-enum"))]
#[test]
fn native_record_batch_build_and_reduce() {
    let (value, stats) = run_record_script(
        r"
        const rows=[];
        for(let j=0;j<5003;j++)rows.push({q:j,r:j-3,s:j*5,t:7,u:j+1000});
        let total=0;
        for(let k=0;k<rows.length;k++)total+=rows[k].s+rows[k].r-rows[k].q;
        if(rows.length!==5003||rows[2050].u!==3050||rows[4096].t!==7||rows[4096]===rows[4097])throw Error();
        total;
    ",
    );
    assert_eq!(value.as_number(), Some(5003. * (2501. * 5. - 3.)));
    assert!(
        stats[0].native_records.iter().sum::<u64>() > 4000,
        "{:?}",
        stats[0]
    );
    assert!(
        stats[1].native_record_reads.iter().sum::<u64>() > 4000,
        "{:?}",
        stats[1]
    );
}

#[cfg(not(feature = "jsvalue-enum"))]
#[test]
fn native_record_batch_guards_before_publication() {
    let (value, stats) = run_record_script(
        r"
        const rows=[];
        for(let i=0;i<4099;i++)rows.push({score:i});
        let calls=0;
        Object.defineProperty(rows[1200],'score',{get(){calls++;return 0.5}});
        rows[1500].score=1.25;
        let total=0;
        for(let i=0;i<rows.length;i++)total+=rows[i].score;
        if(calls!==1)throw Error();
        total;
    ",
    );
    assert_eq!(value.as_number(), Some(4099. * 2049. - 2700. + 1.75));
    assert!(stats[1].side_exits > 0);
    let (value, stats) = run_record_script(
        r"
        const a=[];let calls=0;
        Array.prototype.push=function(row){calls+=row.k};
        for(let j=0;j<1000;j++)a.push({k:j+1});
        calls+a.length;
    ",
    );
    assert_eq!(value.as_number(), Some(500500.));
    assert_eq!(stats[0].native_records, [0; 3]);
}

#[cfg(not(feature = "jsvalue-enum"))]
#[test]
fn native_typed_strides_cover_offsets_and_tail() {
    for (kind, fill) in [
        ("Int8", -12.),
        ("Uint8", 251.),
        ("Uint8Clamped", 250.),
        ("Int16", -16000.),
        ("Uint16", 61000.),
        ("Int32", -500000.),
        ("Uint32", 4294967295.),
        ("Float32", -1.25),
        ("Float64", 1.375),
    ] {
        let (result, stats) = run_record_script(&format!(
            r"
            const buffer=new ArrayBuffer(100000);
            const view=new {kind}Array(buffer,16,10001);
            view.fill({fill});
            view[9999]=3;
            let sum=1;
            for(let i=0;i<view.length;i+=3)sum+=view[i];
            sum;
        "
        ));
        assert_eq!(result.as_number(), Some(3333. * fill + 4.), "{kind}");
        assert!(
            stats[0].native_typed_reads.iter().sum::<u64>() > 3000,
            "{kind} {:?}",
            stats[0]
        );
    }
}

#[cfg(not(feature = "jsvalue-enum"))]
#[test]
fn native_typed_stride_observes_custom_length() {
    let (result, stats) = run_record_script(
        r"
        const view=new Uint8Array(4000);
        view.fill(1);
        let calls=0;
        Object.defineProperty(view,'length',{get(){calls++;return 3000}});
        let sum=0;
        for(let i=0;i<view.length;i+=5)sum+=view[i];
        sum+calls;
    ",
    );
    assert_eq!(result.as_number(), Some(1201.));
    assert_eq!(stats[0].native_typed_reads, [0; 3]);
}

#[cfg(not(feature = "jsvalue-enum"))]
#[test]
fn native_record_batch_handles_local_writeback_beyond_projection_limit() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        r"(function(){
        const rows=[];
        for(let i=0;i<70001;i++)rows.push({x:i,y:i*3,z:i-2});
        let total=0;
        for(let i=0;i<rows.length;i++)total+=rows[i].y+rows[i].x-rows[i].z;
        return total;
    })",
    );
    let value = f.call(&JsValue::undefined(), &[], ctx).unwrap();
    assert_eq!(value.as_number(), Some(70001. * (35000. * 3. + 2.)));
    let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
    let scan = fun.codeblock().jit_loop_stats().nth(1).unwrap();
    assert!(
        scan.native_record_reads.iter().sum::<u64>() > 65000,
        "{scan:?}"
    );
}
