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
            Self::Single { slot, .. } => slot,
            Self::General { slots, .. } => slots,
        }
    }
}

impl ObjectStorage {
    pub(super) fn new(mut named: Vec<JsValue>, elements: IndexedProperties) -> Self {
        if named.len() == 1 {
            return Self::Single {
                slot: [named.remove(0)],
                elements,
            };
        }
        if named.len() <= INLINE
            && matches!(&elements, IndexedProperties::DenseI32(v) if v.is_empty())
        {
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
            Self::Inline { .. } => None,
            Self::Single { elements, .. } | Self::General { elements, .. } => Some(elements),
        }
    }

    pub(super) fn elements_mut(&mut self) -> &mut IndexedProperties {
        if let Self::Inline { len, slots } = self {
            let elements = IndexedProperties::default();
            *self = if *len == 1 {
                Self::Single {
                    slot: [std::mem::take(&mut slots[0])],
                    elements,
                }
            } else {
                Self::General {
                    slots: slots[..usize::from(*len)]
                        .iter_mut()
                        .map(std::mem::take)
                        .collect(),
                    elements,
                }
            };
        }
        match self {
            Self::Single { elements, .. } | Self::General { elements, .. } => elements,
            Self::Inline { .. } => unreachable!(),
        }
    }

    // A shape transition can change slot count independently of indexed
    // data. Move both into the new layout without cloning GC handles.
    fn grow(&mut self) -> &mut ThinVec<JsValue> {
        if !matches!(self, Self::General { .. }) {
            let mut slots = ThinVec::with_capacity(self.len() + 1);
            slots.extend(self.iter_mut().map(std::mem::take));
            let elements = match self {
                Self::Single { elements, .. } => std::mem::take(elements),
                _ => IndexedProperties::default(),
            };
            *self = Self::General { slots, elements };
        }
        let Self::General { slots, .. } = self else {
            unreachable!()
        };
        slots
    }

    #[inline]
    pub(super) fn push(&mut self, value: JsValue) {
        if let Self::Inline { len, slots } = self
            && usize::from(*len) < INLINE
        {
            slots[usize::from(*len)] = value;
            *len += 1;
        } else {
            self.grow().push(value);
        }
    }

    pub(super) fn insert(&mut self, i: usize, value: JsValue) {
        if let Self::Inline { len, slots } = self
            && usize::from(*len) < INLINE
        {
            slots[i..=usize::from(*len)].rotate_right(1);
            slots[i] = value;
            *len += 1;
        } else {
            self.grow().insert(i, value);
        }
    }

    pub(super) fn remove(&mut self, i: usize) {
        if let Self::Inline { len, slots } = self {
            slots[i..usize::from(*len)].rotate_left(1);
            *len -= 1;
            // The GC visits every inline slot, including unused capacity.
            slots[usize::from(*len)] = JsValue::undefined();
        } else {
            self.grow().remove(i);
        }
    }
}
