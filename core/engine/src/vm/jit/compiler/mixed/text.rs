use crate::{Context, JsObject, JsString, JsValue, builtins::regexp::RegExp, js_string};

// Primitive inputs make the complete operation free of user conversions.
pub(super) fn string(
    ctx: &Context,
    callee: &JsObject,
    s: &JsString,
    args: &[JsValue],
) -> Option<JsValue> {
    let methods = ctx.vm.frame().realm.intrinsics().objects();
    let is = |f: crate::object::builtins::JsFunction| JsObject::equals(callee, &f.into());
    let arg = args.first()?;
    if is(methods.string_concat()) {
        let mut out = s.clone();
        for a in args {
            out = JsString::concat(out.as_str(), a.as_string()?.as_str());
        }
        return Some(out.into());
    }
    if let Some(index) = arg.as_i32() {
        if is(methods.string_char_code_at()) {
            return Some(
                usize::try_from(index)
                    .ok()
                    .and_then(|i| s.code_unit_at(i))
                    .map_or_else(JsValue::nan, JsValue::from),
            );
        }
        if is(methods.string_char_at()) {
            let i = usize::try_from(index).unwrap_or(s.len());
            return Some(s.slice(i, i + 1).into());
        }
        let slice = is(methods.string_slice());
        if !slice && !is(methods.string_substring()) {
            return None;
        }
        let offset = |n: i32| {
            if n < 0 && slice {
                s.len().saturating_sub(n.unsigned_abs() as usize)
            } else {
                (n.max(0) as usize).min(s.len())
            }
        };
        let from = offset(index);
        let to = match args.get(1) {
            Some(end) if !end.is_undefined() => offset(end.as_i32()?),
            _ => s.len(),
        };
        return Some(
            if !slice && from > to {
                s.slice(to, from)
            } else {
                s.slice(from, to)
            }
            .into(),
        );
    }
    let needle = arg.as_string()?;
    let end = is(methods.string_ends_with());
    let start = match args.get(1) {
        Some(at) if !at.is_undefined() => (at.as_i32()?.max(0) as usize).min(s.len()),
        _ if end => s.len(),
        _ => 0,
    };
    if end || is(methods.string_starts_with()) {
        let at = if end {
            start.checked_sub(needle.len())
        } else {
            Some(start)
        };
        return Some(
            at.is_some_and(|i| s.as_str().get(i..i + needle.len()) == Some(needle.as_str()))
                .into(),
        );
    }
    if is(methods.string_index_of()) {
        return Some(
            s.index_of(needle.as_str(), start)
                .map_or(-1, |i| i as i64)
                .into(),
        );
    }
    if is(methods.string_includes()) {
        return Some(s.index_of(needle.as_str(), start).is_some().into());
    }
    None
}

pub(super) fn regexp(
    ctx: &mut Context,
    callee: &JsObject,
    receiver: JsObject,
    input: &JsString,
) -> Option<JsValue> {
    let intrinsics = ctx.vm.frame().realm.intrinsics();
    let exec = intrinsics.objects().regexp_exec().into();
    let test = JsObject::equals(callee, &intrinsics.objects().regexp_test().into());
    if !test && !JsObject::equals(callee, &exec) {
        return None;
    }
    let regex = receiver.downcast::<RegExp>().ok()?;
    {
        let obj = regex.try_borrow().ok()?;
        let data = obj.data();
        let flags = data.original_flags();
        // A global or sticky match mutates lastIndex. Coercion of an object
        // in lastIndex can itself reenter JS, even on a stateless expression.
        if flags.contains(b'g') || flags.contains(b'y') {
            return None;
        }
        obj.properties()
            .get(&js_string!("lastIndex").into())?
            .value()?
            .as_number()?;
        if test {
            // RegExpExec must honor an overridden or inherited exec.
            let key = js_string!("exec").into();
            let proto = intrinsics.constructors().regexp().prototype();
            if obj.shape().lookup(&key).is_some()
                || !JsObject::equals(&proto, &obj.shape().prototype()?)
            {
                return None;
            }
            let actual = proto
                .try_borrow()
                .ok()?
                .properties()
                .get(&key)?
                .value()?
                .as_object()?;
            if !JsObject::equals(&actual, &exec) {
                return None;
            }
            return Some(data.find_match(input, 0).is_some().into());
        }
    }
    // The builtin supplies the captures, named groups and /d indices.
    Some(
        RegExp::abstract_builtin_exec(regex, input, ctx)
            .ok()?
            .map_or_else(JsValue::null, JsValue::from),
    )
}
