//! Named slots are always a contiguous slice in shape order. A small
//! record without integer keys can use the space reserved for elements.
//! Arrays instead keep their length next to their dense or sparse elements.
use super::IndexedProperties;
use crate::JsValue;
use boa_gc::{Finalize, Trace};
use std::ops::{Deref, DerefMut};
use thin_vec::ThinVec;

// Keep the widest variant bounded even with the non-NaN-boxed value build.
const INLINE: usize = 24 / size_of::<JsValue>();

#[derive(Debug, Trace, Finalize)]
#[repr(u8)]
pub(crate) enum ObjectStorage {
    Inline {
        len: u8,
        slots: [JsValue; INLINE],
    },
    // Without elements the Vec header fits in the same space as inline
    // slots. Keep it off the heap even after the values spill.
    Named(Vec<JsValue>),
    Single {
        slot: [JsValue; 1],
        elements: IndexedProperties,
    },
    General {
        slots: ThinVec<JsValue>,
        elements: IndexedProperties,
    },
}

impl Default for ObjectStorage {
    fn default() -> Self {
        Self::Inline {
            len: 0,
            slots: std::array::from_fn(|_| JsValue::undefined()),
        }
    }
}

impl Deref for ObjectStorage {
    type Target = [JsValue];
    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Inline { len, slots } => &slots[..usize::from(*len)],
            Self::Named(slots) => slots,
            Self::Single { slot, .. } => slot,
            Self::General { slots, .. } => slots,
        }
    }
}

impl DerefMut for ObjectStorage {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Inline { len, slots } => &mut slots[..usize::from(*len)],
            Self::Named(slots) => slots,
            Self::Single { slot, .. } => slot,
            Self::General { slots, .. } => slots,
        }
    }
}

impl ObjectStorage {
    pub(super) fn from_named(values: impl ExactSizeIterator<Item = JsValue>) -> Self {
        if values.len() > INLINE {
            return Self::Named(values.collect());
        }
        let mut storage = Self::default();
        for value in values {
            storage.push(value);
        }
        storage
    }

    pub(super) fn new(mut named: Vec<JsValue>, elements: IndexedProperties) -> Self {
        if named.len() == 1 {
            return Self::Single {
                slot: [named.remove(0)],
                elements,
            };
        }
        if matches!(&elements, IndexedProperties::DenseI32(v) if v.is_empty()) {
            if named.len() > INLINE {
                return Self::Named(named);
            }
            let mut storage = Self::default();
            for value in named {
                storage.push(value);
            }
            return storage;
        }
        Self::General {
            slots: named.into_iter().collect(),
            elements,
        }
    }

    pub(super) fn elements(&self) -> Option<&IndexedProperties> {
        match self {
            Self::Inline { .. } | Self::Named(_) => None,
            Self::Single { elements, .. } | Self::General { elements, .. } => Some(elements),
        }
    }

    pub(super) fn elements_mut(&mut self) -> &mut IndexedProperties {
        if matches!(self, Self::Inline { .. } | Self::Named(_)) {
            let elements = IndexedProperties::default();
            *self = if self.len() == 1 {
                Self::Single {
                    slot: [std::mem::take(&mut self[0])],
                    elements,
                }
            } else {
                Self::General {
                    slots: self.iter_mut().map(std::mem::take).collect(),
                    elements,
                }
            };
        }
        match self {
            Self::Single { elements, .. } | Self::General { elements, .. } => elements,
            Self::Inline { .. } | Self::Named(_) => unreachable!(),
        }
    }

    #[inline]
    pub(super) fn push(&mut self, value: JsValue) {
        match self {
            Self::Inline { len, slots } if usize::from(*len) < INLINE => {
                slots[usize::from(*len)] = value;
                *len += 1;
            }
            Self::Inline { slots, .. } => {
                let mut named = Vec::with_capacity(INLINE + 1);
                named.extend(slots.iter_mut().map(std::mem::take));
                named.push(value);
                *self = Self::Named(named);
            }
            Self::Named(slots) => slots.push(value),
            Self::Single { slot, elements } => {
                let mut slots = ThinVec::with_capacity(2);
                slots.push(std::mem::take(&mut slot[0]));
                slots.push(value);
                *self = Self::General {
                    slots,
                    elements: std::mem::take(elements),
                };
            }
            Self::General { slots, .. } => slots.push(value),
        }
    }

    pub(super) fn insert(&mut self, i: usize, value: JsValue) {
        self.push(value);
        self[i..].rotate_right(1);
    }

    pub(super) fn remove(&mut self, i: usize) {
        match self {
            Self::Inline { len, slots } => {
                slots[i..usize::from(*len)].rotate_left(1);
                *len -= 1;
                // The GC visits every inline slot, including unused capacity.
                slots[usize::from(*len)] = JsValue::undefined();
            }
            Self::Named(slots) => {
                slots.remove(i);
            }
            Self::Single { elements, .. } => {
                debug_assert_eq!(i, 0);
                *self = Self::General {
                    slots: ThinVec::new(),
                    elements: std::mem::take(elements),
                };
            }
            Self::General { slots, .. } => {
                slots.remove(i);
            }
        }
    }
}
