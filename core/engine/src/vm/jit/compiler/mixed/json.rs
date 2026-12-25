//! Speculate only on plain data. Neither path calls user code. On a miss the
//! caller still owns the untouched argument list and the original Call PC.
use crate::{
    Context, JsObject, JsString, JsValue,
    builtins::json::{Json, parse_text},
    js_string,
    object::shape::slot::SlotAttributes,
    property::PropertyKey,
};

pub(super) fn parse(text: &JsValue, ctx: &mut Context) -> Option<JsValue> {
    parse_text(&text.as_string()?, None, ctx).ok()
}

pub(super) fn stringify(value: &JsValue, ctx: &mut Context) -> Option<JsValue> {
    let mut out = Vec::new();
    append(value, ctx, &mut out, &mut Vec::new())?;
    Some(js_string!(&out[..]).into())
}

// Reject every potentially observable toJSON lookup before reading data.
// No accessor, proxy, coercion or exotic object is evaluated speculatively.
fn plain(object: &JsObject) -> Option<()> {
    let key = js_string!("toJSON").into();
    let mut current = object.clone();
    for _ in 0..8 {
        if !current.is_ordinary() && !current.is_array() {
            return None;
        }
        let obj = current.try_borrow().ok()?;
        if obj.shape().lookup(&key).is_some() {
            return None;
        }
        let Some(proto) = obj.shape().prototype() else {
            return Some(());
        };
        drop(obj);
        current = proto;
    }
    None
}

fn quote(s: &JsString, out: &mut Vec<u16>) {
    out.extend(Json::quote_json_string(s).iter());
}

fn append(
    value: &JsValue,
    ctx: &mut Context,
    out: &mut Vec<u16>,
    path: &mut Vec<JsObject>,
) -> Option<()> {
    if path.len() >= 32 || out.len() > 1 << 20 {
        return None;
    }
    if let Some(s) = value.as_string() {
        quote(&s, out);
    } else if value.is_null() || value.as_number().is_some_and(|n| !n.is_finite()) {
        out.extend("null".encode_utf16());
    } else if value.is_boolean() || value.is_number() {
        out.extend(value.to_string(ctx).ok()?.iter());
    } else {
        let object = value.as_object()?;
        plain(&object)?;
        if path.iter().any(|o| JsObject::equals(o, &object)) {
            return None;
        }
        path.push(object.clone());
        let obj = object.try_borrow().ok()?;
        let props = obj.properties();
        if object.is_array() {
            let len = props.get(&js_string!("length").into())?.value()?.as_i32()?;
            if usize::try_from(len).ok()? != props.index_property_keys().len() {
                return None;
            }
            out.push(u16::from(b'['));
            for i in 0..len {
                if i > 0 {
                    out.push(u16::from(b','));
                }
                append(&props.get_dense_property(i as u32)?, ctx, out, path)?;
            }
            out.push(u16::from(b']'));
        } else {
            if props.index_property_keys().len() != 0 {
                return None;
            }
            out.push(u16::from(b'{'));
            let mut first = true;
            for key in obj.shape().keys() {
                let PropertyKey::String(ref s) = key else {
                    continue;
                };
                let slot = obj.shape().lookup(&key)?;
                if !slot.attributes.contains(SlotAttributes::ENUMERABLE) {
                    continue;
                }
                if slot.attributes.is_accessor_descriptor() {
                    return None;
                }
                if !first {
                    out.push(u16::from(b','));
                }
                first = false;
                quote(s, out);
                out.push(u16::from(b':'));
                append(props.storage.get(slot.index as usize)?, ctx, out, path)?;
            }
            out.push(u16::from(b'}'));
        }
        path.pop();
    }
    Some(())
}
