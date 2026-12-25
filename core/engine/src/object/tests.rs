use crate::{JsNativeErrorKind, TestAction, run_test_actions};
use indoc::indoc;

#[test]
fn ordinary_has_instance_nonobject_prototype() {
    run_test_actions([TestAction::assert_native_error(
        indoc! {r#"
            function C() {}
            C.prototype = 1
            String instanceof C
        "#},
        JsNativeErrorKind::Type,
        "function has non-object prototype in instanceof check",
    )]);
}

#[test]
fn object_properties_return_order() {
    run_test_actions([
        TestAction::run_harness(),
        TestAction::run(indoc! {r#"
                var o = {
                    p1: 'v1',
                    p2: 'v2',
                    p3: 'v3',
                };
                o.p4 = 'v4';
                o[2] = 'iv2';
                o[0] = 'iv0';
                o[1] = 'iv1';
                delete o.p1;
                delete o.p3;
                o.p1 = 'v1';
            "#}),
        TestAction::assert(r#"arrayEquals(Object.keys(o), [ "0", "1", "2", "p2", "p4", "p1" ])"#),
        TestAction::assert(
            r#"arrayEquals(Object.values(o), [ "iv0", "iv1", "iv2", "v2", "v4", "v1" ])"#,
        ),
    ]);
}

#[test]
#[cfg(all(target_pointer_width = "64", not(feature = "jsvalue-enum")))]
fn compact_object_layout() {
    use super::{Object, ObjectStorage, PropertyMap};
    use crate::builtins::OrdinaryObject;
    assert!(size_of::<ObjectStorage>() <= 32);
    assert!(size_of::<PropertyMap>() <= 48);
    assert!(size_of::<Object<OrdinaryObject>>() <= 64);
}

#[test]
fn inline_slots_survive_growth_indexing_and_collection() {
    use crate::{Context, Source};
    let ctx = &mut Context::default();
    let eval = |ctx: &mut Context, src: &str| ctx.eval(Source::from_bytes(src)).unwrap();
    let value = eval(ctx, "const record = {x:{n:1}, y:{n:2}, z:{n:3}}; record");
    let object = value.as_object().unwrap();
    #[cfg(not(feature = "jsvalue-enum"))]
    assert!(matches!(
        object.borrow().properties().storage,
        super::ObjectStorage::Inline { len: 3, .. }
    ));
    assert_eq!(
        object.borrow().properties().index_property_keys().count(),
        0
    );
    boa_gc::force_collect();
    assert_eq!(eval(ctx, "record.y.n").as_number(), Some(2.));
    eval(
        ctx,
        "record[0] = {n:4}; record[5000] = {n:5}; record.w = {n:6}",
    );
    boa_gc::force_collect();
    assert_eq!(
        eval(
            ctx,
            "record.x.n + record.y.n + record.z.n + record.w.n + record[0].n + record[5000].n"
        )
        .as_number(),
        Some(21.)
    );
    assert_eq!(object.borrow().properties().index_properties().count(), 2);
    assert_eq!(
        object.borrow().properties().index_property_values().count(),
        2
    );
}

#[test]
fn spilled_named_slots_move_to_mixed_storage_on_first_index() {
    use crate::{Context, Source};
    let ctx = &mut Context::default();
    let eval = |ctx: &mut Context, src: &str| ctx.eval(Source::from_bytes(src)).unwrap();
    let value = eval(
        ctx,
        "const wide = JSON.parse('{\"a\":1,\"b\":2,\"c\":3,\"d\":4,\"e\":{\"n\":5}}'); wide",
    );
    let object = value.as_object().unwrap();
    assert!(matches!(
        object.borrow().properties().storage,
        super::ObjectStorage::Named(_)
    ));
    eval(
        ctx,
        "Object.defineProperty(wide, 'b', {get(){ return this.a + 1 }}); delete wide.c; wide[0] = {n:6}",
    );
    assert!(matches!(
        object.borrow().properties().storage,
        super::ObjectStorage::General { .. }
    ));
    boa_gc::force_collect();
    assert_eq!(
        eval(ctx, "wide.b + wide.d + wide.e.n + wide[0].n").as_number(),
        Some(17.)
    );
}

#[test]
fn named_storage_preserves_descriptors_and_array_elements() {
    run_test_actions([TestAction::assert(
        r#"
        (() => {
            const o = {a: 1, b: 2};
            Object.defineProperty(o, 'a', {get() {return this.b + 1}});
            if (o.a !== 3 || o.b !== 2) return false;
            Object.defineProperty(o, 'a', {value: 4});
            o.c = 5;
            delete o.b;
            o.d = 6;
            o.e = 7;
            if (Object.values(o).join() !== '4,5,6,7') return false;
            const a = [2, 3];
            a.tag = 4;
            a.push(5.5, {x:6});
            delete a[1];
            a.length = 3;
            return a[0] === 2 && !(1 in a) && a.pop() === 5.5 &&
                a.tag === 4 && a.length === 2 && !(3 in a);
        })()
    "#,
    )]);
}

#[test]
fn record_literals_evaluate_in_order_and_share_only_the_shape() {
    use crate::{Context, Source};
    let ctx = &mut Context::default();
    let eval = |ctx: &mut Context, src: &str| ctx.eval(Source::from_bytes(src)).unwrap();
    let first = eval(
        ctx,
        r#"
        function make(n) { return {n, prev:n++, next:n, nested:{x:n}, last:n*2} }
        const first = make(5);
        first
    "#,
    )
    .as_object()
    .unwrap();
    boa_gc::force_collect();
    let second = eval(ctx, "const second = make(3); second")
        .as_object()
        .unwrap();
    assert_eq!(
        first.borrow().shape().to_addr_usize(),
        second.borrow().shape().to_addr_usize()
    );
    assert!(
        eval(
            ctx,
            r#"
        first.nested.x = 100;
        delete first.n;
        const d = Object.getOwnPropertyDescriptor(second, "n");
        second.n = 20;
        d.enumerable && d.configurable && d.writable && d.value === 3 &&
            second.n === 20 && first.prev === 5 && first.next === 6 &&
            second.nested.x === 4 && second.last === 8 &&
            Object.keys(second).join() === "n,prev,next,nested,last"
    "#
        )
        .to_boolean()
    );
}

#[test]
fn record_literal_bailouts_and_abrupt_completion() {
    run_test_actions([TestAction::assert(
        r#"
        (() => {
            const calls = [];
            function v(x) { calls.push(x); if(x === 2) throw 2; return x }
            try { const bad = {a:v(1), b:v(2), c:v(3)} } catch(e) { if(e !== 2) return false }
            const p = {inherited:7};
            const o = {a:1, __proto__:p, a:2, ...{b:3}, get c(){return this.a+1}, ['d']:4};
            const dup = {x:1, x:2};
            const indexed = {a:1, '0':3, b:2};
            return calls.join() === '1,2' && dup.x === 2 && o.inherited === 7 &&
                o.c === 3 && o.b === 3 && o.d === 4 && indexed[0] === 3 &&
                Object.keys(indexed).join() === '0,a,b';
        })()
    "#,
    )]);
}
