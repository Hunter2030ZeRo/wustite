//! Iterative `InternalizeJSONProperty`. Snapshot keys at entry, but always
//! read each value immediately before visiting it, after earlier callbacks.
use super::{Record, Source};
use crate::{
    Context, JsExpect, JsNativeError, JsObject, JsResult, JsString, JsValue, js_string,
    object::internal_methods::InternalMethodPropertyContext, property::PropertyNameKind,
};

enum Keys {
    Indices(std::ops::Range<u64>),
    Names(std::vec::IntoIter<JsValue>),
    None,
}

struct Visit<'a> {
    holder: JsObject,
    name: JsString,
    value: JsValue,
    source: Option<&'a Source>,
    keys: Keys,
}

impl<'a> Visit<'a> {
    fn begin(
        holder: JsObject,
        name: JsString,
        record: Option<&'a Record>,
        ctx: &mut Context,
    ) -> JsResult<Self> {
        let value = holder.get(name.clone(), ctx)?;
        // Replacing a container also invalidates all its child records.
        let source = record
            .filter(|r| JsValue::same_value(&value, &r.value))
            .map(|r| &r.source);
        let keys = if let Some(obj) = value.as_object() {
            if obj.is_array_abstract()? {
                Keys::Indices(0..obj.length_of_array_like(ctx)?)
            } else {
                Keys::Names(
                    obj.enumerable_own_property_names(PropertyNameKind::Key, ctx)?
                        .into_iter(),
                )
            }
        } else {
            Keys::None
        };
        Ok(Self {
            holder,
            name,
            value,
            source,
            keys,
        })
    }

    fn next(&mut self) -> Option<(JsString, Option<usize>)> {
        match &mut self.keys {
            Keys::Indices(keys) => {
                let i = keys.next()?;
                let id = match self.source {
                    Some(Source::Array(children)) => children.get(i as usize).copied(),
                    _ => None,
                };
                Some((JsString::from(i), id))
            }
            Keys::Names(keys) => {
                let name = keys.next()?.as_string()?;
                let id = match self.source {
                    Some(Source::Object(children)) => children.get(&name).copied(),
                    _ => None,
                };
                Some((name, id))
            }
            Keys::None => None,
        }
    }
}

pub(super) fn walk(
    value: JsValue,
    reviver: &JsObject,
    records: &[Record],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let root = JsObject::with_object_proto(ctx.intrinsics());
    root.create_data_property_or_throw(js_string!(), value, ctx)?;
    let mut current = Visit::begin(root, js_string!(), records.last(), ctx)?;
    let mut parents = Vec::new();
    loop {
        if let Some((key, id)) = current.next() {
            // A reviver can introduce cycles into the remaining siblings.
            if parents.len() >= ctx.runtime_limits().stack_size_limit() {
                return Err(JsNativeError::range()
                    .with_message("JSON reviver stack limit")
                    .into());
            }
            let obj = current
                .value
                .as_object()
                .js_expect("only objects have children")?;
            parents.push(current);
            current = Visit::begin(obj, key, id.map(|i| &records[i]), ctx)?;
            continue;
        }
        let info = JsObject::with_object_proto(ctx.intrinsics());
        if let Some(Source::Primitive(text)) = current.source {
            info.create_data_property_or_throw(js_string!("source"), text.clone(), ctx)?;
        }
        let result = reviver.call(
            &current.holder.clone().into(),
            &[current.name.clone().into(), current.value, info.into()],
            ctx,
        )?;
        let Some(parent) = parents.pop() else {
            return Ok(result);
        };
        if result.is_undefined() {
            current.holder.__delete__(
                &current.name.into(),
                &mut InternalMethodPropertyContext::new(ctx),
            )?;
        } else {
            current
                .holder
                .create_data_property(current.name, result, ctx)?;
        }
        current = parent;
    }
}
