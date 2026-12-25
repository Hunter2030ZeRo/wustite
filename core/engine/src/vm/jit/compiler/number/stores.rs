//! A batch owns one numeric destination. All aliases must be known before
//! code generation. No object handles escape the current invocation.
use super::{
    BufferObject, Context, Frame, IndexedProperties, Inst, Key, Kind, LIMIT, O, Plan, TypedArray,
    TypedArrayKind, View, typed_kind,
};
use crate::{
    JsObject, JsValue, builtins::array_buffer::ArrayBuffer, object::shape::slot::SlotAttributes,
    property::PropertyKey,
};
use thin_vec::ThinVec;

#[derive(Clone, Copy)]
pub(super) enum Sink {
    Field(usize, u32),
    Array(usize),
}

pub(super) enum Pending {
    Field(JsObject, usize),
    Array(JsObject, ThinVec<f64>),
    Typed(JsObject<ArrayBuffer>, usize, Vec<u8>),
}

impl Sink {
    pub(super) fn bind(
        self,
        ctx: &Context,
        regs: &[usize],
        ops: &mut [Inst],
        fields: &[(u8, Key)],
        views: &mut [(u8, Kind)],
    ) -> Option<()> {
        // Projected records may contain the destination or inherit its
        // property. Numeric views never traverse a prototype during a batch.
        if views
            .iter()
            .any(|(_, k)| matches!(k, Kind::Records(_) | Kind::Column(_)))
        {
            return None;
        }
        match self {
            Self::Field(root, name) => {
                let key = Key::Caller(O::Named(name)).resolve(ctx, None)?;
                for (i, &(base, other)) in fields.iter().enumerate() {
                    if other.resolve(ctx, None)? != key {
                        continue;
                    }
                    // The same name on another object may be inherited.
                    if usize::from(base) != root {
                        return None;
                    }
                    for op in &mut *ops {
                        if let Inst::Field(dst, index) = *op
                            && usize::from(index) == i
                        {
                            *op = Inst::ReadBack(dst);
                        }
                    }
                }
            }
            Self::Array(root) => {
                if fields
                    .iter()
                    .any(|(_, key)| !matches!(key, Key::Caller(O::Length(_))))
                {
                    return None;
                }
                let object = ctx.vm.get_register(regs[root]).as_object()?;
                let format = if object.is_array() {
                    TypedArrayKind::Float64
                } else {
                    let format = object.downcast_ref::<TypedArray>()?.kind();
                    typed_kind(format)?;
                    format
                };
                for (base, kind) in views {
                    if usize::from(*base) == root {
                        *kind = Kind::Scratch(format);
                    }
                }
            }
        }
        Some(())
    }

    pub(super) fn prepare(self, ctx: &Context, plan: &Plan, frame: &mut Frame) -> Option<Pending> {
        let root = match self {
            Self::Array(r) | Self::Field(r, _) => r,
        };
        let object = ctx.vm.get_register(plan.regs[root]).as_object()?;
        match self {
            Self::Field(_, name) if object.is_ordinary() => {
                let key = Key::Caller(O::Named(name)).resolve(ctx, None)?;
                if !matches!(key, PropertyKey::String(_)) {
                    return None;
                }
                let obj = object.try_borrow().ok()?;
                let slot = obj.shape().lookup(&key)?;
                if slot.attributes.is_accessor_descriptor()
                    || !slot.attributes.contains(SlotAttributes::WRITABLE)
                {
                    return None;
                }
                let index = slot.index as usize;
                frame.property = obj.properties().storage.get(index)?.as_number()?;
                drop(obj);
                Some(Pending::Field(object, index))
            }
            Self::Array(_) => {
                // Every load from the destination uses the same element layout
                // as the store. Recheck it for each invocation before exposing
                // a pointer to the native code.
                let format = plan.arrays.iter().find_map(|&(_, kind)| match kind {
                    Kind::Scratch(format) => Some(format),
                    _ => None,
                })?;
                let dest = object.downcast_ref::<TypedArray>();
                for &(base, _) in &plan.arrays {
                    if usize::from(base) == root {
                        continue;
                    }
                    let Some(input) = ctx
                        .vm
                        .get_register(plan.regs[usize::from(base)])
                        .as_object()
                    else {
                        continue;
                    };
                    if JsObject::equals(&object, &input) {
                        return None;
                    }
                    if let Some(dest) = &dest
                        && let Some(src) = input.downcast_ref::<TypedArray>()
                        && BufferObject::equals(
                            dest.viewed_array_buffer(),
                            src.viewed_array_buffer(),
                        )
                    {
                        return None;
                    }
                }
                if let Some(dest) = dest {
                    if dest.kind() != format {
                        return None;
                    }
                    return prepare_typed(&dest, frame);
                }
                drop(dest);
                if format != TypedArrayKind::Float64 || !object.is_array() {
                    return None;
                }
                let obj = object.try_borrow().ok()?;
                if !obj.extensible {
                    return None;
                }
                let mut data: ThinVec<f64> = match obj.properties().indexed_properties()? {
                    IndexedProperties::DenseI32(v) if v.len() <= LIMIT as usize => {
                        v.iter().copied().map(f64::from).collect()
                    }
                    IndexedProperties::DenseF64(v) if v.len() <= LIMIT as usize => v.clone(),
                    IndexedProperties::DenseElement(v) if v.len() <= LIMIT as usize => {
                        v.iter().map(JsValue::as_number).collect::<Option<_>>()?
                    }
                    _ => return None,
                };
                drop(obj);
                frame.scratch = View {
                    data: data.as_mut_ptr().cast(),
                    len: data.len() as u64,
                };
                Some(Pending::Array(object, data))
            }
            Self::Field(..) => None,
        }
    }
}

fn prepare_typed(array: &TypedArray, frame: &mut Frame) -> Option<Pending> {
    let BufferObject::Buffer(buffer) = array.viewed_array_buffer() else {
        return None;
    };
    let obj = buffer.try_borrow().ok()?;
    let bytes = obj.data().data()?;
    if array.is_out_of_bounds(bytes.len()) {
        return None;
    }
    let start = array.byte_offset() as usize;
    let len = array.byte_length(bytes.len()) as usize;
    let count = len / array.kind().element_size() as usize;
    if count > LIMIT as usize {
        return None;
    }
    let mut data = bytes.get(start..start.checked_add(len)?)?.to_vec();
    frame.scratch = View {
        data: data.as_mut_ptr(),
        len: count as u64,
    };
    Some(Pending::Typed(buffer.clone(), start, data))
}

impl Pending {
    // No JS or host callback may run between preparation and this point.
    // All fallible register recovery precedes the single heap update.
    pub(super) fn commit(self, value: f64) -> Option<()> {
        match self {
            Self::Field(object, index) => {
                let mut obj = object.try_borrow_mut().ok()?;
                *obj.properties_mut().storage.get_mut(index)? = JsValue::from(value);
            }
            Self::Typed(buffer, start, data) => {
                let mut obj = buffer.try_borrow_mut().ok()?;
                let bytes = obj.data_mut().bytes_mut()?;
                bytes
                    .get_mut(start..start.checked_add(data.len())?)?
                    .copy_from_slice(&data);
            }
            Self::Array(object, data) => {
                let mut obj = object.try_borrow_mut().ok()?;
                *obj.properties_mut().indexed_properties_mut() = IndexedProperties::DenseF64(data);
            }
        }
        Some(())
    }
}
