use super::{COUNT, SUM, call, function, stats};
use crate::{
    Context, JsObject, JsValue,
    builtins::function::OrdinaryFunction,
    vm::{AotError, InfernoAot, structure_map::RegionId},
};
use cow_utils::CowUtils as _;

fn compile(f: &JsObject, index: u32) -> Result<InfernoAot, AotError> {
    f.downcast_ref::<OrdinaryFunction>()
        .unwrap()
        .codeblock()
        .compile_inferno_aot(RegionId(index))
}

fn install(f: &JsObject, image: &InfernoAot) -> Result<(), AotError> {
    image.install(f.downcast_ref::<OrdinaryFunction>().unwrap().codeblock())
}

#[test]
fn cold_images_run_without_jit_or_redecoding() {
    for src in [
        COUNT,
        SUM,
        "(function(n){let s=0;for(let i=0;i<n;i++)s=Math.imul(s+i,31);return s})",
        "(function(n){let s=0;for(let i=0;i<n;i++)s=(s-i)|0;return s})",
        "(function(n){let s=0,a=new Float64Array([1,2,3,4]);for(let i=0;i<n;i++)s+=a[i&3];return s})",
        "(function(n){let s=0,a=[1,2,3,4];for(let i=0;i<n;i++)s+=a[i&2];return s})",
        "(function(n){let s=0;let mask=123456;for(let i=0;i<n;i++)s+=~i & mask;return s})",
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=(-17>>>i)+(i<<i)+(-123>>i);return s})",
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.sign(i-47);return s})",
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.clz32(i);return s})",
        "(function(n){let a=[1,2];let x=0;for(let i=0;i<n;i++)x+=a[i%2];return x;})",
        "(function(n){let a=[{x:1},{x:2}],s=0;for(let i=0;i<n;i++)s+=a[i%2].x;return s})",
        "(function(n){let x=0;for(let i=0;i<n;i++)x+=Math.sqrt(i);return x;})",
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.max(1,Math.min(i,10));return s})",
        "(function(n){let o={scale:2},s=0;for(let i=0;i<n;i++)s+=o.scale;return s;})",
        "(function(n){let x=0;for(let i=0;i<n;i++){if(x<10)x++;else x=0;}return x;})",
        "(function(n){let x=0.75;for(let i=0;i<n;i++)x=x*0.99+i*0.01;return x;})",
        "(function(n){let x=0;for(let i=0;i<n;i++)x=(x+i)&65535;return x;})",
        "(function(n){let x=0;for(let i=0;i<n;i++){if(i===37)x+=5;else x++;}return x;})",
    ] {
        let bytes = {
            let f = function(&mut Context::default(), src);
            let image = compile(&f, 0).unwrap_or_else(|err| panic!("{src}: {err}"));
            assert_eq!(stats(&f).iterations, [0; 3]);
            assert!(!stats(&f).aot_loaded);
            assert_eq!(image.as_bytes(), compile(&f, 0).unwrap().as_bytes());
            image.as_bytes().to_vec()
        };
        // SAFETY: unmodified bytes from this build, after dropping the producer.
        let image = unsafe { InfernoAot::from_trusted_bytes(bytes) }.unwrap();
        let ctx = &mut Context::default();
        let f = function(ctx, src);
        install(&f, &image).unwrap();
        assert_eq!(install(&f, &image), Err(AotError::Busy));
        drop(image);
        for n in [0, 1, 7, 512, 65_536] {
            ctx.runtime_limits_mut().set_loop_iteration_limit(100_000);
            let expected = call(ctx, &f, n);
            let before = stats(&f);
            ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
            assert_eq!(call(ctx, &f, n).to_bits(), expected.to_bits(), "{src}");
            let s = stats(&f);
            assert!(s.aot_loaded);
            assert_eq!(
                s.iterations,
                [0, 0, before.iterations[2] + (n as u64).saturating_sub(1)],
                "{src}: {s:?}"
            );
            assert_eq!(s.compile_ns, [0; 3]);
            assert_eq!(s.region_decodes, 0);
            assert_eq!(s.tier_reuses, [0, 0]);
            assert_eq!(s.bailouts, 0);
        }
    }
}

#[test]
fn guard_failures_and_limits_preserve_interpreter_semantics() {
    let ctx = &mut Context::default();
    let f = function(ctx, COUNT);
    install(&f, &compile(&f, 0).unwrap()).unwrap();
    ctx.runtime_limits_mut().set_loop_iteration_limit(10);
    assert!(f.call(&JsValue::undefined(), &[20.into()], ctx).is_err());
    assert_eq!(stats(&f).iterations, [0; 3]);
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    assert_eq!(call(ctx, &f, 150_000), 150_000.);
    // The interpreter executes one iteration at entry and after each full batch.
    assert_eq!(stats(&f).iterations, [0, 0, 149_997]);
    assert_eq!(call(ctx, &f, 12.25), 13.);
    assert_eq!(stats(&f).bailouts, 1);
    let f = function(ctx, SUM);
    install(&f, &compile(&f, 0).unwrap()).unwrap();
    assert_eq!(call(ctx, &f, 100_000), 4_999_950_000.);
    assert_eq!(stats(&f).bailouts, 1);
    assert_eq!(stats(&f).compile_ns, [0; 3]);
}

#[test]
fn mismatches_leave_normal_jit_available() {
    let ctx = &mut Context::default();
    let f = function(ctx, COUNT);
    assert_eq!(compile(&f, 1).unwrap_err(), AotError::Unsupported);
    let other = function(ctx, SUM);
    let image = compile(&f, 0).unwrap();
    assert_eq!(install(&other, &image), Err(AotError::Mismatch));
    assert_eq!(call(ctx, &other, 250), 31_125.);
    assert!(stats(&other).iterations[0] > 0);
    assert!(!stats(&other).aot_loaded);
    assert_eq!(
        install(&other, &compile(&other, 0).unwrap()),
        Err(AotError::Busy)
    );
    for src in [
        "(function(n){let a=[1,2];for(let i=0;i<n;i++)a[i%2]=i;return a[0];})",
        "(function(n){let f=x=>x+1;let s=0;for(let i=0;i<n;i++)s+=f(i);return s;})",
    ] {
        let f = function(ctx, src);
        assert_eq!(compile(&f, 0).unwrap_err(), AotError::Unsupported);
        assert!(!stats(&f).aot_loaded);
    }
}

#[test]
fn selected_site_disables_sibling_tiering_and_checks_scalar_literals() {
    let ctx = &mut Context::default();
    let src =
        "(function(n){let i=0;while(i<n)i++;let x=0.25;for(let j=0;j<n;j++)x=x*0.5+j;return x+i;})";
    let f = function(ctx, src);
    let other = function(ctx, &src.cow_replace("0.5", "0.4"));
    let image = compile(&f, 1).unwrap();
    assert_eq!(install(&other, &image), Err(AotError::Mismatch));
    install(&f, &image).unwrap();
    ctx.runtime_limits_mut().set_loop_iteration_limit(10000);
    let expected = call(ctx, &f, 2000);
    ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
    assert_eq!(call(ctx, &f, 2000).to_bits(), expected.to_bits());
    let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
    let mut counters = fun.codeblock().jit_loop_stats();
    let first = counters.next().unwrap();
    let second = counters.next().unwrap();
    assert!(!first.aot_loaded);
    assert_eq!(first.iterations, [0; 3]);
    assert_eq!(first.admitted_at, 0);
    assert_eq!(first.compile_ns, [0; 3]);
    assert!(second.aot_loaded);
    assert_eq!(second.iterations, [0, 0, 1999]);
}

#[test]
fn scalar_number_guard_can_retry_after_an_invalid_input() {
    let ctx = &mut Context::default();
    let src = "(function(d){let x=0;for(let i=0;i<512;i++)x=i%d;return x;})";
    let f = function(ctx, src);
    install(&f, &compile(&f, 0).unwrap()).unwrap();
    assert!(call(ctx, &f, 0).is_nan());
    let before = stats(&f);
    assert!(before.bailouts > 0);
    assert_eq!(before.iterations, [0; 3]);
    for _ in 0..3 {
        assert_eq!(call(ctx, &f, -3), 1.);
    }
    assert!(stats(&f).iterations[2] > 0);
    assert_eq!(stats(&f).compile_ns, [0; 3]);
}

#[test]
fn profile_roundtrip_seeds_fresh_jit_and_aot_only_after_validation() {
    use crate::vm::ProfileError;
    let ctx = &mut Context::default();
    let f = function(ctx, COUNT);
    assert_eq!(call(ctx, &f, 9000), 9000.);
    let bytes = f
        .downcast_ref::<OrdinaryFunction>()
        .unwrap()
        .codeblock()
        .export_jit_profile();
    let other = function(ctx, SUM);
    assert_eq!(
        other
            .downcast_ref::<OrdinaryFunction>()
            .unwrap()
            .codeblock()
            .import_jit_profile(&bytes),
        Err(ProfileError::Mismatch)
    );
    for aot in [false, true] {
        let mut fresh = Context::default();
        let target = function(&mut fresh, COUNT);
        {
            let fun = target.downcast_ref::<OrdinaryFunction>().unwrap();
            let block = fun.codeblock();
            for n in 0..bytes.len() {
                assert!(block.import_jit_profile(&bytes[..n]).is_err());
            }
            let mut damaged = bytes.clone();
            damaged[10] ^= 1;
            assert_eq!(
                block.import_jit_profile(&damaged),
                Err(ProfileError::Invalid)
            );
            let hot = block.import_jit_profile(&bytes).unwrap();
            assert_eq!(hot, [RegionId(0)]);
            assert_eq!(block.import_jit_profile(&bytes), Err(ProfileError::Busy));
            assert_eq!(stats(&target).iterations, [0; 3]);
            if aot {
                block
                    .compile_inferno_aot(hot[0])
                    .unwrap()
                    .install(block)
                    .unwrap();
            }
        }
        assert_eq!(call(&mut fresh, &target, 40), 40.);
        let s = stats(&target);
        assert_eq!(s.admitted_at, 1);
        assert!(s.profiled_hot);
        assert_eq!(s.aot_loaded, aot);
        assert_eq!(s.iterations.iter().sum::<u64>(), 39);
    }
}

#[test]
fn aot_scope_suppresses_nested_warm_jit_and_context_mode_covers_cold_code() {
    let ctx = &mut Context::default();
    let callee = function(
        ctx,
        "function count(n){let i=0;while(i<n)i++;return i} count",
    );
    let outer = function(
        ctx,
        "(function(n){let i=0;while(i<n)i++;return i+count(n)})",
    );
    assert_eq!(call(ctx, &callee, 500), 500.);
    let warm = stats(&callee).iterations;
    assert!(warm[0] > 0);
    install(&outer, &compile(&outer, 0).unwrap()).unwrap();
    assert_eq!(call(ctx, &outer, 1000), 2000.);
    assert_eq!(stats(&outer).iterations, [0, 0, 999]);
    assert_eq!(stats(&callee).iterations, warm);
    assert_eq!(call(ctx, &callee, 500), 500.);
    let after = stats(&callee).iterations;
    assert!(after[0] > warm[0]);
    ctx.enable_inferno_aot_only();
    assert_eq!(call(ctx, &callee, 500), 500.);
    assert_eq!(stats(&callee).iterations, after);
    let cold = function(ctx, COUNT);
    assert_eq!(call(ctx, &cold, 500), 500.);
    assert_eq!(stats(&cold).admitted_at, 0);
    install(&cold, &compile(&cold, 0).unwrap()).unwrap();
    assert_eq!(call(ctx, &cold, 500), 500.);
    assert_eq!(stats(&cold).iterations, [0, 0, 499]);
}

#[test]
fn cold_views_check_live_storage_and_offsets() {
    let ctx = &mut Context::default();
    let f = function(
        ctx,
        "(function(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s})",
    );
    install(&f, &compile(&f, 0).unwrap()).unwrap();
    for kind in [
        "Array",
        "Int8Array",
        "Uint8Array",
        "Uint8ClampedArray",
        "Int16Array",
        "Uint16Array",
        "Int32Array",
        "Uint32Array",
        "Float32Array",
        "Float64Array",
    ] {
        let source = format!("{kind}.from([99, 7, -3, 0.25, 2147483650, 4, 5])");
        let source = if kind == "Array" {
            source
        } else {
            format!("{source}.subarray(1)")
        };
        let input = ctx.eval(crate::Source::from_bytes(&source)).unwrap();
        ctx.runtime_limits_mut().set_loop_iteration_limit(100);
        let expected = call(ctx, &f, input.clone());
        ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
        let before = stats(&f).iterations[2];
        assert_eq!(call(ctx, &f, input).to_bits(), expected.to_bits(), "{kind}");
        assert_eq!(
            stats(&f).iterations[2] - before,
            if kind == "Array" { 6 } else { 5 },
            "{kind}"
        );
    }
    let holey = ctx.eval(crate::Source::from_bytes("[1,2,,4]")).unwrap();
    assert!(call(ctx, &f, holey).is_nan());
    assert_eq!(stats(&f).compile_ns, [0; 3]);
}

#[test]
fn aot_checks_names_literals_and_replaced_intrinsics() {
    let ctx = &mut Context::default();
    for (src, from, to) in [
        (
            "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.abs(i);return s})",
            "abs",
            "sqrt",
        ),
        (
            "(function(o){let s=0;for(let i=0;i<512;i++)s+=o.foo;return s})",
            "foo",
            "bar",
        ),
        (
            "(function(s){let n=0;for(let i=0;i<s.length;i++)if(s.charAt(i)==='a')n++;return n})",
            "'a'",
            "'b'",
        ),
    ] {
        let f = function(ctx, src);
        let other = function(ctx, &src.cow_replace(from, to));
        let image = compile(&f, 0).unwrap();
        assert_eq!(install(&other, &image), Err(AotError::Mismatch));
        assert!(!stats(&other).aot_loaded);
    }
    let f = function(
        ctx,
        "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.abs(i);return s})",
    );
    install(&f, &compile(&f, 0).unwrap()).unwrap();
    assert_eq!(call(ctx, &f, 512), 130_816.);
    ctx.eval(crate::Source::from_bytes(
        "let hits=0;Object.defineProperty(Math,'abs',{get(){hits++;return ()=>3}})",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, 512), 1536.);
    assert_eq!(
        ctx.eval(crate::Source::from_bytes("hits"))
            .unwrap()
            .as_i32(),
        Some(512)
    );
    assert_eq!(stats(&f).iterations, [0, 0, 511]);
    assert_eq!(stats(&f).compile_ns, [0; 3]);
}

#[test]
fn aot_text_methods_preserve_code_units_and_guard_prototype() {
    let ctx = &mut Context::default();
    for body in [
        "n+=s.charCodeAt(i)",
        "n+=s.charCodeAt(i%3)",
        "if(s.charAt(i)==='a')n++",
        "if(s.substring(i,i+1)==='a')n++",
    ] {
        let src = format!("(function(s){{let n=0;for(let i=0;i<s.length;i++){{{body}}}return n}})");
        let f = function(ctx, &src);
        install(&f, &compile(&f, 0).unwrap()).unwrap();
        for s in ["ababa", "한a😀a"] {
            let arg = crate::js_string!(s);
            ctx.runtime_limits_mut().set_loop_iteration_limit(100);
            let expected = call(ctx, &f, arg.clone());
            ctx.runtime_limits_mut().set_loop_iteration_limit(u64::MAX);
            let before = stats(&f).iterations[2];
            assert_eq!(call(ctx, &f, arg), expected);
            assert_eq!(stats(&f).iterations[2] - before, 4, "{src} {s}");
        }
    }
    let f = function(
        ctx,
        "(function(s){let n=0;for(let i=0;i<s.length;i++)n+=s.charCodeAt(i);return n})",
    );
    install(&f, &compile(&f, 0).unwrap()).unwrap();
    ctx.eval(crate::Source::from_bytes(
        "String.prototype.charCodeAt=()=>5",
    ))
    .unwrap();
    assert_eq!(call(ctx, &f, crate::js_string!("abcd")), 20.);
    assert_eq!(stats(&f).iterations, [0; 3]);
    assert_eq!(stats(&f).compile_ns, [0; 3]);
}
