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
