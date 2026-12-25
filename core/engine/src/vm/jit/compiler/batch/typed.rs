//! Byte-stride loads. The view and its backing buffer are borrowed only for
//! this call. Never embed a raw pointer or assume a fixed buffer length.
use super::super::{
    number::{Kind, typed_length},
    x64::{Page, Writer},
};
use super::{Body, Plan};
use crate::{
    Context, JsObject,
    builtins::{array_buffer::BufferObject, typed_array::TypedArray},
};

type Entry = unsafe extern "C" fn(*const u8, i32, usize, f64) -> f64;
impl Plan {
    pub(super) fn typed(
        &self,
        ctx: &mut Context,
        page: &Page,
        base: &JsObject,
        start: i32,
        lanes: i32,
    ) -> Option<i32> {
        let Body::Typed { sum, kind } = &self.body else {
            return None;
        };
        let end = i32::try_from(typed_length(ctx, base)? as usize).ok()?;
        if start >= end {
            return Some(0);
        }
        let n = ((end - 1 - start) / self.stride + 1).min(super::super::super::lowering::LIMIT)
            / lanes
            * lanes;
        if n == 0 {
            return Some(0);
        }
        let array = base.downcast_ref::<TypedArray>()?;
        if super::super::number::typed_kind(array.kind())? != *kind {
            return None;
        }
        let BufferObject::Buffer(buffer) = array.viewed_array_buffer() else {
            return None;
        };
        let buf = buffer.try_borrow().ok()?;
        let bytes = buf.data().data()?;
        let width = array.kind().element_size() as usize;
        let offset = array.byte_offset() as usize;
        let view = bytes.get(offset..offset.checked_add((end as usize).checked_mul(width)?)?)?;
        let stride = self.stride as usize * width;
        let data = view.get(start as usize * width..)?;
        let initial = sum.read(ctx)?;

        // SAFETY: n is a positive multiple of the unroll factor. The last
        // index is below the guarded view length. No JS, GC or resizing
        // while this non-shared buffer is borrowed. Loads allow misalignment.
        let out = unsafe {
            std::mem::transmute::<*const u8, Entry>(page.as_ptr())(
                data.as_ptr(),
                n,
                stride,
                initial,
            )
        };
        sum.store(ctx, out)?;
        Some(n)
    }
}

pub(super) fn emit(kind: Kind, lanes: u8, mut w: Writer) -> Option<Page> {
    let head = w.0.len();
    for _ in 0..lanes {
        match kind {
            Kind::U8 => w.0.extend([0x0f, 0xb6, 0x07]),
            Kind::I8 => w.0.extend([0x0f, 0xbe, 0x07]),
            Kind::U16 => w.0.extend([0x0f, 0xb7, 0x07]),
            Kind::I16 => w.0.extend([0x0f, 0xbf, 0x07]),
            Kind::U32 | Kind::I32 => w.0.extend([0x8b, 0x07]),
            Kind::F32 => w.0.extend([0xf3, 0x0f, 0x5a, 0x0f]),
            Kind::F64 => w.0.extend([0xf2, 0x0f, 0x10, 0x0f]),
            _ => return None,
        }
        match kind {
            Kind::F32 | Kind::F64 => {}
            Kind::U32 => w.0.extend([0xf2, 0x48, 0x0f, 0x2a, 0xc8]),
            _ => w.0.extend([0xf2, 0x0f, 0x2a, 0xc8]),
        }
        w.0.extend([0xf2, 0x0f, 0x58, 0xc1, 0x48, 0x01, 0xd7]);
    }
    w.0.extend([0x83, 0xee, lanes]);
    w.backedge(0x85, head);
    w.0.push(0xc3);
    w.finish().install()
}
