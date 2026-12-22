//! A batch owns one numeric destination. All aliases must be known before
//! code generation. No object handles escape the current invocation.
use super::{Context, Frame, IndexedProperties, Inst, Key, Kind, LIMIT, O, Plan, View};
use crate::{JsObject, JsValue, object::shape::slot::SlotAttributes, property::PropertyKey};
use thin_vec::ThinVec;

#[derive(Clone, Copy)]
pub(super) enum Sink {
    Field(usize, u32),
    Array(usize),
}

pub(super) enum Pending {
    Field(JsObject, usize),
    Array(JsObject, ThinVec<f64>),
}

impl Sink {
    pub(super) fn bind(
        self,
        ctx: &Context,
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
                for (base, kind) in views {
                    if usize::from(*base) == root {
                        if !matches!(kind, Kind::I32 | Kind::F64 | Kind::Scratch) {
                            return None;
                        }
                        *kind = Kind::Scratch;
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
            Self::Array(_) if object.is_array() => {
                // Two distinct VM registers can alias on a later call. Loads
                // through the destination register already use the private copy.
                for &(base, _) in &plan.arrays {
                    if usize::from(base) != root
                        && let Some(input) = ctx
                            .vm
                            .get_register(plan.regs[usize::from(base)])
                            .as_object()
                        && JsObject::equals(&object, &input)
                    {
                        return None;
                    }
                }
                let obj = object.try_borrow().ok()?;
                if !obj.extensible {
                    return None;
                }
                let mut data: ThinVec<f64> = match &obj.properties().indexed_properties {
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
            _ => None,
        }
    }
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
            Self::Array(object, data) => {
                let mut obj = object.try_borrow_mut().ok()?;
                obj.properties_mut().indexed_properties = IndexedProperties::DenseF64(data);
            }
        }
        Some(())
    }
}
