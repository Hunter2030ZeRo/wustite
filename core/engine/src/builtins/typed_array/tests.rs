use crate::{JsNativeErrorKind, TestAction, run_test_actions};

#[test]
fn uint8array_constructor_length() {
    run_test_actions([
        TestAction::run("let a = new Uint8Array(4);"),
        TestAction::assert_eq("a.length", 4),
        TestAction::assert_eq("a.byteLength", 4),
    ]);
}

#[test]
fn uint8array_constructor_from_array() {
    run_test_actions([
        TestAction::run("let a = new Uint8Array([1, 2, 3]);"),
        TestAction::assert_eq("a.length", 3),
        TestAction::assert_eq("a[1]", 2),
    ]);
}

#[test]
fn uint8array_constructor_from_array_buffer() {
    run_test_actions([
        TestAction::run("let buffer = new ArrayBuffer(4); let a = new Uint8Array(buffer);"),
        TestAction::assert_eq("a.length", 4),
    ]);
}

#[test]
fn uint8array_read_write_semantics() {
    run_test_actions([
        TestAction::run("let a = new Uint8Array(2); a[0] = 42;"),
        TestAction::assert_eq("a[0]", 42),
    ]);
}

#[test]
fn uint8array_out_of_bounds_behavior() {
    run_test_actions([
        TestAction::run("let a = new Uint8Array(2);"),
        TestAction::assert("a[10] === undefined"),
        TestAction::run("a[10] = 5;"),
        TestAction::assert_eq("a.length", 2),
    ]);
}

#[test]
fn uint8array_numeric_coercion() {
    run_test_actions([
        TestAction::run("let a = new Uint8Array(1); a[0] = 256;"),
        TestAction::assert_eq("a[0]", 0),
        TestAction::run("a[0] = -1;"),
        TestAction::assert_eq("a[0]", 255),
    ]);
}

#[test]
fn float32array_storage() {
    run_test_actions([
        TestAction::run("let f = new Float32Array(1); f[0] = 1.5;"),
        TestAction::assert_eq("f[0]", 1.5),
    ]);
}

#[test]
fn float32array_nan_behavior() {
    run_test_actions([
        TestAction::run("let f = new Float32Array(1); f[0] = 'hello';"),
        TestAction::assert("Number.isNaN(f[0])"),
    ]);
}

#[test]
fn float32_precision_behavior() {
    run_test_actions([
        TestAction::run("let f = new Float32Array(1); f[0] = 1.337;"),
        TestAction::assert("Math.fround(1.337) === f[0]"),
    ]);
}

#[test]
fn typedarray_prototype_set() {
    run_test_actions([
        TestAction::run("let a = new Uint8Array(4); a.set([1, 2], 1);"),
        TestAction::assert_eq("a[1]", 1),
        TestAction::assert_eq("a[2]", 2),
    ]);
}

#[test]
fn typedarray_prototype_fill() {
    run_test_actions([
        TestAction::run("let a = new Uint8Array(3); a.fill(7);"),
        TestAction::assert_eq("a[2]", 7),
    ]);
}

#[test]
fn typedarray_prototype_subarray_shared_memory() {
    run_test_actions([
        TestAction::run(
            "
        let a = new Uint8Array([1, 2, 3, 4]);
        let b = a.subarray(1, 3);
        b[0] = 99;
        ",
        ),
        TestAction::assert_eq("a[1]", 99),
        TestAction::assert_eq("b[0]", 99),
    ]);
}

#[test]
fn typedarray_conversion_number() {
    run_test_actions([
        TestAction::run("let a = new Int8Array([1, -1, 127]);"),
        TestAction::run("let b = new Float64Array(a);"),
        TestAction::assert_eq("b.length", 3),
        TestAction::assert_eq("b[0]", 1),
        TestAction::assert_eq("b[1]", -1),
        TestAction::assert_eq("b[2]", 127),
    ]);
}

#[test]
fn typedarray_conversion_bigint() {
    run_test_actions([
        TestAction::run("let a = new BigInt64Array([1n, -1n]);"),
        TestAction::run("let b = new BigUint64Array(a);"),
        TestAction::assert_eq("b.length", 2),
        TestAction::assert("b[0] === 1n"),
        TestAction::assert("b[1] === 0xffffffffffffffffn"),
    ]);
}

#[test]
fn typedarray_conversion_clamped() {
    run_test_actions([
        TestAction::run("let a = new Float64Array([255.5, 256.1, -0.5]);"),
        TestAction::run("let b = new Uint8ClampedArray(a);"),
        TestAction::assert_eq("b[0]", 255),
        TestAction::assert_eq("b[1]", 255),
        TestAction::assert_eq("b[2]", 0),
    ]);
}

#[test]
fn typedarray_conversion_mismatch_throws() {
    run_test_actions([
        TestAction::run("let a = new Int8Array([1]);"),
        TestAction::assert_native_error(
            "new BigInt64Array(a)",
            JsNativeErrorKind::Type,
            "Cannot initialize typed array from different content type",
        ),
        TestAction::run("let b = new BigInt64Array([1n]);"),
        TestAction::assert_native_error(
            "new Int8Array(b)",
            JsNativeErrorKind::Type,
            "Cannot initialize typed array from different content type",
        ),
    ]);
}

#[test]
fn typedarray_exotic_prevent_extensions() {
    // ref: https://github.com/tc39/test262/blob/main/test/staging/built-ins/Object/preventExtensions/preventExtensions-variable-length-typed-arrays.js
    run_test_actions([
        TestAction::run("const gsab = new SharedArrayBuffer(4, { maxByteLength: 8 });"),
        TestAction::run("const fixedLength = new Uint8Array(gsab, 0, 4);"),
        TestAction::run("const fixedLengthWithOffset = new Uint8Array(gsab, 2, 2);"),
        TestAction::run("Object.preventExtensions(fixedLength);"),
        TestAction::run("Object.preventExtensions(fixedLengthWithOffset);"),
        TestAction::assert("!Object.isExtensible(fixedLength)"),
        TestAction::assert("!Object.isExtensible(fixedLengthWithOffset)"),
        TestAction::run("const rab = new ArrayBuffer(4);"),
        TestAction::run("const fixedLength1 = new Uint8Array(rab, 0, 4);"),
        TestAction::run("const fixedLengthWithOffset1 = new Uint8Array(rab, 2, 2);"),
        TestAction::run("Object.preventExtensions(fixedLength1);"),
        TestAction::run("Object.preventExtensions(fixedLengthWithOffset1);"),
        TestAction::assert("!Object.isExtensible(fixedLength1)"),
        TestAction::assert("!Object.isExtensible(fixedLengthWithOffset1)"),
    ]);
}

#[test]
fn uint8array_from_base64_rejects_concatenated_padded_input() {
    run_test_actions([TestAction::assert_native_error(
        "Uint8Array.fromBase64('AQ==AQ==')",
        JsNativeErrorKind::Syntax,
        "Invalid base64 string",
    )]);
}

#[test]
fn uint8array_from_base64_allows_trailing_whitespace_after_padding() {
    run_test_actions([TestAction::assert_eq(
        "Uint8Array.fromBase64('AQ== ')[0]",
        1,
    )]);
}

#[test]
fn uint8array_from_base64_rejects_trailing_non_whitespace_after_padding() {
    run_test_actions([TestAction::assert_native_error(
        "Uint8Array.fromBase64('AQ== AQ==')",
        JsNativeErrorKind::Syntax,
        "Invalid base64 string",
    )]);
}

#[test]
fn fill_preserves_view_boundaries_and_element_bits() {
    run_test_actions([TestAction::assert(
        r#"
        (() => {
            for (const Buffer of [ArrayBuffer, SharedArrayBuffer]) {
                for (const Kind of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array,
                    Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array,
                    BigInt64Array, BigUint64Array]) {
                    const big = Kind === BigInt64Array || Kind === BigUint64Array;
                    const b = new Buffer(9 * Kind.BYTES_PER_ELEMENT);
                    const all = new Kind(b);
                    const a = new Kind(b, Kind.BYTES_PER_ELEMENT, 7);
                    for (const v of big ? [-1n, 18446744073709551619n] :
                            [-0, -1234.5, 256.5, 2.5, 3.5, NaN, Infinity]) {
                        const ref = new Kind(1);
                        ref[0] = v;
                        if (a.fill(v, 1, -2) !== a) return false;
                        for (let i = 0; i < all.length; i++) {
                            const expected = i >= 2 && i < 6 ? ref[0] : big ? 0n : 0;
                            if (!Object.is(all[i], expected)) return false;
                        }
                    }
                }
            }
            return true;
        })()
        "#,
    )]);
}

#[test]
fn fill_revalidates_after_coercion_even_when_empty() {
    run_test_actions([TestAction::assert(
        r#"
        (() => {
            const b = new ArrayBuffer(8, {maxByteLength: 16});
            const a = new Uint16Array(b);
            let order = "";
            a.fill({valueOf(){order += 'v'; return 258}},
                   {valueOf(){order += 's'; return 1}},
                   {valueOf(){order += 'e'; b.resize(6); return 4}});
            if (order !== "vse" || a.join() !== "0,258,258") return false;
            a.fill({valueOf(){b.resize(10); return 3}});
            if (a.join() !== "3,3,3,0,0") return false;
            const fixed = new Uint16Array(b, 2, 4);
            try {
                fixed.fill(1, 4, {valueOf(){b.resize(2); return 0}});
                return false;
            } catch (e) { if (!(e instanceof TypeError)) return false; }
            return true;
        })()
        "#,
    )]);
}

#[cfg(feature = "experimental")]
#[test]
fn detached_during_fill_coercion() {
    run_test_actions([TestAction::assert(
        r#"
        (() => {
            const b = new ArrayBuffer(8);
            const a = new Uint16Array(b);
            try {
                a.fill({valueOf(){b.transfer(); return 2}}, 1, 0);
                return false;
            } catch (e) {
                return b.detached && e instanceof TypeError && a[0] === undefined;
            }
        })()
    "#,
    )]);
}

#[test]
fn narrow_elements_reduce_large_numbers_before_casting() {
    run_test_actions([TestAction::assert(
        r#"
        [Int8Array, Uint8Array, Int16Array, Uint16Array].every(C => {
            const a = new C(4);
            a.fill(1e34);
            a[1] = 2 ** 63 + 2048;
            a[2] = -(2 ** 63 + 2048);
            a[3] = -257.9;
            const signed = C === Int8Array || C === Int16Array;
            return a[0] === 0 && a[1] === (C.BYTES_PER_ELEMENT === 1 ? 0 : 2048)
                && a[2] === (C.BYTES_PER_ELEMENT === 1 ? 0 : signed ? -2048 : 63488)
                && a[3] === (C.BYTES_PER_ELEMENT === 1 ? signed ? -1 : 255 : signed ? -257 : 65279);
        })
        "#,
    )]);
}
