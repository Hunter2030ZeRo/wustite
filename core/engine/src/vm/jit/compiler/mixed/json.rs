//! Speculate only on plain data. Neither path calls user code. On a miss the
//! caller still owns the untouched argument list and the original Call PC.
use crate::{
    Context, JsObject, JsString, JsValue,
    builtins::{Array, json::Json},
    js_string,
    object::shape::slot::SlotAttributes,
    property::{CompletePropertyDescriptor, PropertyKey},
};
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use std::fmt;

// Building a serde_json::Value first can sort keys. Insert in source order,
// including overwrites and "__proto__", without invoking prototype setters.
struct Parse<'a>(&'a mut Context);

impl<'de> DeserializeSeed<'de> for Parse<'_> {
    type Value = JsValue;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<JsValue, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Parse<'_> {
    type Value = JsValue;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("plain JSON data")
    }
    fn visit_unit<E>(self) -> Result<JsValue, E> {
        Ok(JsValue::null())
    }
    fn visit_bool<E>(self, v: bool) -> Result<JsValue, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<JsValue, E> {
        Ok(js_string!(v).into())
    }
    // Defer decimals, negative zero and wide integers to the engine parser
    // to keep its exact rounding. Likewise for unmatched surrogate escapes.
    fn visit_i64<E: Error>(self, v: i64) -> Result<JsValue, E> {
        i32::try_from(v).map(JsValue::from).map_err(E::custom)
    }
    fn visit_u64<E: Error>(self, v: u64) -> Result<JsValue, E> {
        u32::try_from(v).map(JsValue::from).map_err(E::custom)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<JsValue, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(Parse(self.0))? {
            items.push(item);
        }
        Ok(Array::create_array_from_list(items, self.0).into())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<JsValue, A::Error> {
        let obj = JsObject::with_object_proto(self.0.intrinsics());
        while let Some(key) = map.next_key::<String>()? {
            let value = map.next_value_seed(Parse(self.0))?;
            obj.borrow_mut().insert(
                js_string!(key),
                CompletePropertyDescriptor::Data {
                    value,
                    writable: true,
                    enumerable: true,
                    configurable: true,
                },
            );
        }
        Ok(obj.into())
    }
}
pub(super) fn parse(text: &JsValue, ctx: &mut Context) -> Option<JsValue> {
    let input = text.as_string()?.to_std_string().ok()?;
    let mut d = serde_json::Deserializer::from_str(&input);
    let value = Parse(ctx).deserialize(&mut d).ok()?;
    d.end().ok()?;
    Some(value)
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
