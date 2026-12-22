use itertools::Itertools;
use std::{cell::Cell, fmt};

use boa_gc::GcRefCell;
use boa_macros::{Finalize, Trace};

use crate::{
    JsString,
    object::shape::{
        Shape, WeakShape,
        slot::{Slot, SlotAttributes},
    },
};

#[cfg(test)]
mod tests;

pub(crate) const PIC_CAPACITY: usize = 16;

/// A cached shape-to-slot mapping for a polymorphic inline cache.
#[derive(Clone, Debug, Trace, Finalize)]
pub(crate) struct CacheEntry {
    /// A weak reference is kept to the shape to avoid the shape preventing deallocation.
    pub(crate) shape: WeakShape,
    // Filter misses without upgrading all preceding weak references.
    #[unsafe_ignore_trace]
    address: usize,
    /// For slots found on the prototype, the shape the prototype had when the entry was cached.
    ///
    /// The receiver's shape does not change when the prototype's properties do, so this is
    /// what tells us that the cached slot index still points at the same property.
    pub(crate) prototype_shape: Option<WeakShape>,
    #[unsafe_ignore_trace]
    pub(crate) slot: Slot,
}

/// An inline cache entry for a property access.
#[derive(Clone, Debug, Trace, Finalize)]
pub(crate) struct InlineCache {
    /// The property that is accessed.
    pub(crate) name: JsString,

    /// Multiple cached shape-to-slot entries.
    pub(crate) entries: GcRefCell<Vec<CacheEntry>>,

    /// Next victim after the site reaches capacity.
    #[unsafe_ignore_trace]
    victim: Cell<usize>,
}

impl fmt::Display for InlineCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(name:{} entries:", self.name.display_escaped())?;

        let entries = self.entries.borrow();
        let entries = entries.iter().map(|e| e.shape.to_addr_usize()).format(", ");

        write!(f, "({entries:#x}))")
    }
}

impl InlineCache {
    pub(crate) fn new(name: JsString) -> Self {
        Self {
            name,
            entries: GcRefCell::new(Vec::new()),
            victim: Cell::new(0),
        }
    }

    pub(crate) fn set(&self, shape: &Shape, slot: Slot) {
        let prototype_shape = if slot.attributes.contains(SlotAttributes::PROTOTYPE) {
            shape
                .prototype()
                .map(|prototype| prototype.borrow().shape().into())
        } else {
            None
        };

        let mut entries = self.entries.borrow_mut();

        let entry = CacheEntry {
            address: shape.to_addr_usize(),
            shape: shape.into(),
            prototype_shape,
            slot,
        };
        if let Some(old) = entries.iter_mut().find(|e| e.address == entry.address) {
            *old = entry;
        } else if entries.len() < PIC_CAPACITY {
            entries.push(entry);
        } else {
            let victim = self.victim.get();
            entries[victim] = entry;
            self.victim.set((victim + 1) % PIC_CAPACITY);
        }
    }

    /// A recycled address must never turn a dead weak reference into a hit.
    pub(crate) fn get(&self, shape: &Shape) -> Option<(Shape, Slot)> {
        let address = shape.to_addr_usize();
        let mut entries = self.entries.borrow_mut();
        let i = entries.iter().position(|entry| entry.address == address)?;
        let entry = &entries[i];
        let hit = entry.shape.upgrade().filter(|live| {
            live.to_addr_usize() == address
                && entry.prototype_shape.as_ref().is_none_or(|cached| {
                    live.prototype().is_some_and(|p| {
                        p.borrow().shape().to_addr_usize() == cached.to_addr_usize()
                    })
                })
        });
        if let Some(live) = hit {
            Some((live, entry.slot))
        } else {
            entries.swap_remove(i);
            None
        }
    }
}
