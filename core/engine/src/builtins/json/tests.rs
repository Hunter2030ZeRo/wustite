use boa_macros::js_str;
use indoc::indoc;

use crate::{JsNativeErrorKind, JsValue, TestAction, js_string, run_test_actions};

#[test]
fn json_sanity() {
    run_test_actions([
        TestAction::assert_eq(r#"JSON.parse('{"aaa":"bbb"}').aaa"#, js_str!("bbb")),
        TestAction::assert_eq(
            r#"JSON.stringify({aaa: 'bbb'})"#,
            js_string!(r#"{"aaa":"bbb"}"#),
        ),
    ]);
}

#[test]
fn json_stringify_remove_undefined_values_from_objects() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({ aaa: undefined, bbb: 'ccc' })"#,
        js_string!(r#"{"bbb":"ccc"}"#),
    )]);
}

#[test]
fn json_stringify_remove_function_values_from_objects() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({ aaa: () => {}, bbb: 'ccc' })"#,
        js_string!(r#"{"bbb":"ccc"}"#),
    )]);
}

#[test]
fn json_stringify_remove_symbols_from_objects() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({ aaa: Symbol(), bbb: 'ccc' })"#,
        js_string!(r#"{"bbb":"ccc"}"#),
    )]);
}

#[test]
fn json_stringify_replacer_array_strings() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({aaa: 'bbb', bbb: 'ccc', ccc: 'ddd'}, ['aaa', 'bbb'])"#,
        js_string!(r#"{"aaa":"bbb","bbb":"ccc"}"#),
    )]);
}

#[test]
fn json_stringify_replacer_array_numbers() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({ 0: 'aaa', 1: 'bbb', 2: 'ccc'}, [1, 2])"#,
        js_string!(r#"{"1":"bbb","2":"ccc"}"#),
    )]);
}

#[test]
fn json_stringify_replacer_function() {
    run_test_actions([TestAction::assert_eq(
        indoc! {r#"
            JSON.stringify({ aaa: 1, bbb: 2}, (key, value) => {
                if (key === 'aaa') {
                    return undefined;
                }

                return value;
            })
        "#},
        js_string!(r#"{"bbb":2}"#),
    )]);
}

#[test]
fn json_stringify_arrays() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify(['a', 'b'])",
        js_string!(r#"["a","b"]"#),
    )]);
}

#[test]
fn json_stringify_object_array() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify([{a: 'b'}, {b: 'c'}])",
        js_string!(r#"[{"a":"b"},{"b":"c"}]"#),
    )]);
}

#[test]
fn json_stringify_array_converts_undefined_to_null() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify([undefined])",
        js_str!("[null]"),
    )]);
}

#[test]
fn json_stringify_array_converts_function_to_null() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify([() => {}])",
        js_str!("[null]"),
    )]);
}

#[test]
fn json_stringify_array_converts_symbol_to_null() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify([Symbol()])",
        js_str!("[null]"),
    )]);
}
#[test]
fn json_stringify_function_replacer_propagate_error() {
    run_test_actions([TestAction::assert_opaque_error(
        "JSON.stringify({x: 1}, (key, value) => { throw 1 })",
        1,
    )]);
}

#[test]
fn json_stringify_function() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify(() => {})",
        JsValue::undefined(),
    )]);
}

#[test]
fn json_stringify_undefined() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify(undefined)",
        JsValue::undefined(),
    )]);
}

#[test]
fn json_stringify_symbol() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify(Symbol())",
        JsValue::undefined(),
    )]);
}

#[test]
fn json_stringify_no_args() {
    run_test_actions([TestAction::assert_eq(
        "JSON.stringify()",
        JsValue::undefined(),
    )]);
}

#[test]
fn json_stringify_fractional_numbers() {
    run_test_actions([TestAction::assert_eq("JSON.stringify(1.2)", js_str!("1.2"))]);
}

#[test]
fn json_stringify_pretty_print() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({a: "b", b: "c"}, undefined, 4)"#,
        js_string!(indoc! {r#"
            {
                "a": "b",
                "b": "c"
            }"#
        }),
    )]);
}

#[test]
fn json_stringify_pretty_print_four_spaces() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({a: "b", b: "c"}, undefined, 4.3)"#,
        js_string!(indoc! {r#"
            {
                "a": "b",
                "b": "c"
            }"#
        }),
    )]);
}

#[test]
fn json_stringify_pretty_print_twenty_spaces() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({a: "b", b: "c"}, undefined, 20)"#,
        js_string!(indoc! {r#"
            {
                      "a": "b",
                      "b": "c"
            }"#
        }),
    )]);
}

#[test]
fn json_stringify_pretty_print_with_number_object() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({a: "b", b: "c"}, undefined, new Number(10))"#,
        js_string!(indoc! {r#"
            {
                      "a": "b",
                      "b": "c"
            }"#
        }),
    )]);
}

#[test]
fn json_stringify_pretty_print_bad_space_argument() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({a: "b", b: "c"}, undefined, [])"#,
        js_string!(r#"{"a":"b","b":"c"}"#),
    )]);
}

#[test]
fn json_stringify_pretty_print_with_too_long_string() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({a: "b", b: "c"}, undefined, "abcdefghijklmn")"#,
        js_string!(indoc! {r#"
            {
            abcdefghij"a": "b",
            abcdefghij"b": "c"
            }"#
        }),
    )]);
}

#[test]
fn json_stringify_pretty_print_with_string_object() {
    run_test_actions([TestAction::assert_eq(
        r#"JSON.stringify({a: "b", b: "c"}, undefined, new String("abcd"))"#,
        js_string!(indoc! {r#"
            {
            abcd"a": "b",
            abcd"b": "c"
            }"#
        }),
    )]);
}

#[test]
fn json_parse_array_with_reviver() {
    run_test_actions([
        TestAction::run_harness(),
        TestAction::run(indoc! {r#"
                function reviver(k, v){
                    if (typeof v == 'number') {
                        return v * 2;
                    } else {
                        return v;
                    }
                }
            "#}),
        TestAction::assert("arrayEquals(JSON.parse('[1,2,3,4]', reviver), [2,4,6,8])"),
    ]);
}

#[test]
fn json_parse_object_with_reviver() {
    run_test_actions([
        TestAction::run(indoc! {r#"
                var jsonString = JSON.stringify({
                    firstname: "boa",
                    lastname: "snake"
                });

                function dataReviver(key, value) {
                    if (key == 'lastname') {
                        return 'interpreter';
                    } else {
                        return value;
                    }
                }

                var jsonObj = JSON.parse(jsonString, dataReviver);
            "#}),
        TestAction::assert_eq("jsonObj.firstname", js_str!("boa")),
        TestAction::assert_eq("jsonObj.lastname", js_str!("interpreter")),
    ]);
}

#[test]
fn json_parse_sets_prototypes() {
    run_test_actions([
        TestAction::run(indoc! {r#"
                const jsonString = "{\"ob\":{\"ject\":1},\"arr\": [0,1]}";
                const jsonObj = JSON.parse(jsonString);
            "#}),
        TestAction::assert("Object.getPrototypeOf(jsonObj.ob) === Object.prototype"),
        TestAction::assert("Object.getPrototypeOf(jsonObj.arr) === Array.prototype"),
    ]);
}

#[test]
fn json_fields_should_be_enumerable() {
    run_test_actions([
        TestAction::assert(indoc! {r#"
                var a = JSON.parse('{"x":0}');
                a.propertyIsEnumerable('x')
            "#}),
        TestAction::assert(indoc! {r#"
                var b = JSON.parse('[0, 1]');
                b.propertyIsEnumerable('0');
            "#}),
    ]);
}

#[test]
fn json_parse_with_no_args_throws_syntax_error() {
    run_test_actions([TestAction::assert_native_error(
        "JSON.parse();",
        JsNativeErrorKind::Syntax,
        "expected value at line 1 column 1",
    )]);
}

#[test]
fn json_parse_lone_surrogate_escapes() {
    run_test_actions([
        TestAction::assert_eq(r#"JSON.parse('"\\ud83d"').length"#, 1),
        TestAction::assert_eq(r#"JSON.parse('"\\ud83d"').charCodeAt(0)"#, 0xd83d),
        TestAction::assert_eq(r#"JSON.parse('"\\udc00x"').charCodeAt(0)"#, 0xdc00),
        TestAction::assert_eq(r#"JSON.parse('["a\\ud83d"]')[0].length"#, 2),
        TestAction::assert_eq(r#"JSON.parse('"\\ud83d\\ude00"') === "\u{1F600}""#, true),
    ]);
}

#[test]
fn json_parse_invalid_text_still_throws_syntax_error() {
    run_test_actions([TestAction::assert_native_error(
        r#"JSON.parse('"\\ud83"');"#,
        JsNativeErrorKind::Syntax,
        "invalid escape at line 1 column 7",
    )]);
}

#[test]
fn json_stringify_cyclic_object_throws_type_error() {
    run_test_actions([TestAction::assert_native_error(
        "var a = {}; a.a = a; JSON.stringify(a);",
        JsNativeErrorKind::Type,
        "cyclic object value",
    )]);
}

#[test]
fn json_stringify_cyclic_array_throws_type_error() {
    run_test_actions([TestAction::assert_native_error(
        "var a = []; a[0] = a; JSON.stringify(a);",
        JsNativeErrorKind::Type,
        "cyclic object value",
    )]);
}

#[test]
fn json_stringify_cyclic_nested_object_throws_type_error() {
    run_test_actions([TestAction::assert_native_error(
        "var a = {}; var b = { a }; a.b = b; JSON.stringify(a);",
        JsNativeErrorKind::Type,
        "cyclic object value",
    )]);
}

#[test]
fn direct_parse_grammar_and_number_rounding() {
    run_test_actions([
        TestAction::assert(
            r#"
            ['+1','01','-01','1.', '.5','1e','1e-', 'Infinity','NaN','[1,]',
             '[,0]','{"a":1,}', '{"a" 1}', '{a:1}', 'true false', '/*x*/1',
             '"\\x00"', '"\n"', '\u00a0null', '', '["', '1\0'].every(text => {
                try { JSON.parse(text); return false; }
                catch (e) { return e instanceof SyntaxError; }
            })
        "#,
        ),
        TestAction::assert(
            r#"
            ['-0','-0.00e+08','1.0000000000000002','1e309','-1e-999','5e-324',
             '9007199254740993','18446744073709551616','-2147483649'].every(
                text => Object.is(JSON.parse(' \t' + text + '\r\n'), Number(text)))
        "#,
        ),
        TestAction::assert(r#"JSON.parse('"\ud800"').charCodeAt(0) === 0xd800"#),
        TestAction::assert(
            r#"JSON.parse('["한글",1.5e+2,"x\\t\\n\\uD800"]')[2] === "x\t\n\ud800""#,
        ),
    ]);
}

#[test]
fn direct_parse_own_properties_and_source_order() {
    run_test_actions([TestAction::assert(
        r#"
        (() => {
            let hits = 0;
            Object.defineProperty(Object.prototype, "trapped", {
                set() { hits++; }, configurable: true
            });
            try {
                const obj = JSON.parse('{"b":0,"trapped":2,"__proto__":3,"2":4,"1":5,"b":6}');
                const d = Object.getOwnPropertyDescriptor(obj, "trapped");
                return hits === 0 && obj.b === 6 && obj.__proto__ === 3 &&
                    Object.getPrototypeOf(obj) === Object.prototype &&
                    Object.keys(obj).join(",") === "1,2,b,trapped,__proto__" &&
                    d.value === 2 && d.writable && d.configurable && d.enumerable;
            } finally { delete Object.prototype.trapped; }
        })()
    "#,
    )]);
}

#[test]
fn direct_parse_reviver_tracks_original_values_and_replaced_containers() {
    run_test_actions([TestAction::assert(
        r#"
        (() => {
            const seen = [];
            const obj = JSON.parse('{"a":0,"b":-0,"c":{"x":1},"a":1.20e+2,"d":["\\ud800",true]}',
                function(k, v, ctx) {
                    seen.push([k, ctx.source]);
                    if (k === "a") { this.b = 0; this.c = {x:1}; }
                    if (k === "0") return undefined;
                    return v;
                });
            return obj.a === 120 && !(0 in obj.d) &&
                seen.map(x => x[0]).join(",") === "a,b,x,c,0,1,d," &&
                seen[0][1] === "1.20e+2" && seen[1][1] === undefined &&
                seen[2][1] === undefined && seen[4][1] === '"\\ud800"' &&
                seen[5][1] === "true" && seen[7][1] === undefined;
        })()
    "#,
    )]);
}

#[test]
fn direct_parse_deep_containers_and_abrupt_completion() {
    run_test_actions([
        TestAction::assert(
            r#"
            (() => {
                let n = 0;
                const input = "[".repeat(512) + "1" + "]".repeat(512);
                JSON.parse(input, (k,v) => { n++; return v; });
                return n === 513;
            })()
        "#,
        ),
        TestAction::assert(
            r#"
            (() => {
                let n = 0;
                try { JSON.parse('[1,]', () => n++); } catch(e) {}
                try { JSON.parse('[1,2]', () => { n++; throw 77; }); }
                catch(e) { return n === 1 && e === 77; }
                return false;
            })()
        "#,
        ),
    ]);
}
