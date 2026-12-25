//! A small polymorphic data slot cache for a native batch. A strong shape
//! keeps its identity alive through reentrant calls. It never escapes Run.
use crate::{
    Context, JsString, JsValue,
    object::shape::{
        Shape,
        slot::{Slot, SlotAttributes},
    },
    property::PropertyKey,
};

#[derive(Clone, Copy)]
pub(super) enum Key {
    Register(u32),
    Named(u32),
    Length(u32),
}

impl Key {
    fn name(self, ctx: &Context) -> Option<JsString> {
        match self {
            Self::Register(r) => ctx.vm.get_register(r as usize).as_string(),
            Self::Named(i) | Self::Length(i) => {
                Some(ctx.vm.frame().code_block.ic.get(i as usize)?.name.clone())
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Slots {
    entries: [Option<(Shape, JsString, Slot)>; 4],
    recent: usize,
    pub(super) hits: u64,
}

impl Slots {
    fn resolve(&mut self, shape: &Shape, name: JsString) -> Option<Slot> {
        // Unique shapes can mutate in place. Negative and inherited results
        // may become stale without a receiver transition, so never cache them.
        if shape.is_shared() {
            let id = shape.to_addr_usize();
            for offset in 0..self.entries.len() {
                let at = (self.recent + offset) % self.entries.len();
                if let Some((old, key, slot)) = &self.entries[at]
                    && key.ptr_eq(&name)
                    && old.to_addr_usize() == id
                {
                    self.recent = at;
                    self.hits += 1;
                    return Some(*slot);
                }
            }
        }
        // Distinct strings with equal contents still resolve through the shape.
        let key = PropertyKey::String(name);
        let slot = shape.lookup(&key)?;
        if slot.attributes.is_accessor_descriptor() {
            return None;
        }
        if shape.is_shared()
            && let PropertyKey::String(name) = key
        {
            self.recent = (self.recent + 1) % self.entries.len();
            self.entries[self.recent] = Some((shape.clone(), name, slot));
        }
        Some(slot)
    }

    pub(super) fn read(
        &mut self,
        ctx: &Context,
        base: u32,
        key: Key,
        preserves_key: bool,
    ) -> Option<JsValue> {
        let base = ctx.vm.get_register(base as usize);
        if matches!(key, Key::Length(_))
            && let Some(s) = base.as_string()
        {
            return Some(s.len().into());
        }
        let object = base.as_object()?;
        if matches!(key, Key::Length(_)) && object.is_array() {
            return object
                .try_borrow()
                .ok()?
                .properties()
                .storage
                .first()
                .cloned();
        }
        // GetPropertyByValuePush must write back a canonical string for an index.
        if !preserves_key
            && let Key::Register(r) = key
            && let Some(index) = ctx.vm.get_register(r as usize).as_i32()
        {
            return crate::vm::opcode::read_index(&object, u32::try_from(index).ok()?);
        }
        if !object.is_ordinary() {
            return None;
        }
        let obj = object.try_borrow().ok()?;
        let slot = self.resolve(obj.shape(), key.name(ctx)?)?;
        obj.properties().storage.get(slot.index as usize).cloned()
    }

    pub(super) fn write(&mut self, ctx: &Context, base: u32, key: Key, src: u32) -> Option<()> {
        let object = ctx.vm.get_register(base as usize).as_object()?;
        if !object.is_ordinary() {
            return None;
        }
        let mut obj = object.try_borrow_mut().ok()?;
        let slot = self.resolve(obj.shape(), key.name(ctx)?)?;
        if !slot.attributes.contains(SlotAttributes::WRITABLE) {
            return None;
        }
        *obj.properties_mut().storage.get_mut(slot.index as usize)? =
            ctx.vm.get_register(src as usize).clone();
        Some(())
    }
}
