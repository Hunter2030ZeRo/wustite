//! Specialized ABI for the private dense callback plan only. The caller
//! owns a full f64 input, disjoint output and a limit in 128..=65536.
//! No bytecode loop can enter this selector or observe its scratch lanes.
use super::{Frame, Image, Inst, Kernel, Kind, O, Writer};
use crate::builtins::typed_array::TypedArrayKind;
use std::mem::offset_of;

pub(in crate::vm::jit::compiler) fn compile(k: Kernel<'_>) -> Option<Image> {
    let [
        Inst::Math(O::Inc, 0, 0, 0),
        Inst::Field(1, 0),
        Inst::Unless(1, 0, false, usize::MAX),
        Inst::Index(2, 0, 0),
        body @ ..,
        result,
    ] = k.ops
    else {
        return None;
    };
    let (reduce, src) = match (*result, k.arrays) {
        (Inst::Move(3, s), [(_, Kind::F64)]) => (true, s),
        (
            Inst::StoreIndex(s, 1, 0),
            [(_, Kind::F64), (_, Kind::Scratch(TypedArrayKind::Float64))],
        ) => (false, s),
        _ => return None,
    };
    // Array lowering assigns each intermediate a fresh register. Leave
    // index-dependent expressions to the checked, general selector.
    if src < 2
        || body.iter().any(|op| match *op {
            Inst::Math(_, d, a, b) | Inst::Compare(_, d, a, b) => {
                a < 2 || b < 2 || d <= a || d <= b
            }
            Inst::Set(d, _) | Inst::Field(d, _) => d < 4,
            _ => true,
        })
    {
        return None;
    }
    let mut w = Writer(Vec::with_capacity(160 + body.len() * 20));
    w.0.extend([0xf3, 0x0f, 0x1e, 0xfa]);
    w.view_base(0, 6);
    if reduce {
        w.scalar(0x10, 3, offset_of!(Frame, values) + 24);
    } else {
        w.view_base(1, 2);
    }
    for op in body {
        let r = match *op {
            Inst::Set(d, bits) => {
                w.literal(d, bits);
                d
            }
            Inst::Field(d, f) => {
                w.scalar(0x10, d, offset_of!(Frame, fields) + 8 * f as usize);
                d
            }
            Inst::Compare(..) => {
                w.literal(14, 1f64.to_bits());
                14
            }
            _ => continue,
        };
        if !reduce {
            w.xmm(0x66, 0x14, r, r);
        } // unpcklpd: broadcast the low lane
    }
    w.0.extend([0x31, 0xc0, 0x8b, 0x8f]); // eax = element index, ecx = length
    w.0.extend((offset_of!(Frame, limit) as u32).to_le_bytes());
    if reduce {
        // Keep one accumulator in source order, including for NaN and -0.
        let head = w.0.len();
        emit_body(&mut w, body, false)?;
        w.copy_number(3, src);
        w.0.extend([0xff, 0xc0, 0x39, 0xc8]);
        w.backedge(0x82, head);
        w.scalar(0x11, 3, offset_of!(Frame, values) + 24);
    } else {
        w.0.extend([0x44, 0x8d, 0x41, 0xff]); // r8d = len - 1
        let head = w.0.len();
        emit_body(&mut w, body, true)?;
        store(&mut w, src, 0x66);
        w.0.extend([0x83, 0xc0, 2, 0x44, 0x39, 0xc0]); // add eax,2; cmp eax,r8d
        w.backedge(0x82, head);
        w.0.extend([0x39, 0xc8]); // odd tail: only one element remains
        let done = w.jcc(0x84);
        emit_body(&mut w, body, false)?;
        store(&mut w, src, 0xf2);
        w.bind(done, w.0.len());
    }
    w.mov(0, 1);
    w.0.push(0xc3);
    Some(Image(w.0))
}

fn store(w: &mut Writer, src: u8, prefix: u8) {
    w.0.push(prefix);
    w.rex(src, 2);
    w.0.extend([0x0f, 0x11, 0x04 | ((src & 7) << 3), 0xc2]); // [rdx+rax*8]
}

fn emit_body(w: &mut Writer, body: &[Inst], packed: bool) -> Option<()> {
    let prefix = if packed { 0x66 } else { 0xf2 };
    // MOVUPD for pairs, MOVSD for the tail. No alignment requirement.
    w.0.extend([prefix, 0x0f, 0x10, 0x14, 0xc6]); // xmm2 = [rsi+rax*8]
    for op in body {
        match *op {
            Inst::Math(kind, d, a, b) => {
                let opcode = match kind {
                    O::Add => 0x58,
                    O::Sub => 0x5c,
                    O::Mul => 0x59,
                    O::Div => 0x5e,
                    _ => return None,
                };
                w.copy_number(d, a);
                w.xmm(prefix, opcode, d, b);
            }
            Inst::Compare(kind, d, a, b) => {
                let (a, b, predicate) = match kind {
                    O::LessThan => (a, b, 1),
                    O::LessThanOrEq => (a, b, 2),
                    O::GreaterThan => (b, a, 1),
                    O::GreaterThanOrEq => (b, a, 2),
                    O::Eq | O::StrictEq => (a, b, 0),
                    O::NotEq | O::StrictNotEq => (a, b, 4),
                    _ => return None,
                };
                w.copy_number(d, a);
                w.xmm(prefix, 0xc2, d, b);
                w.0.push(predicate);
                w.xmm(0x66, 0x54, d, 14); // all-ones mask -> 1.0, false -> +0
            }
            Inst::Set(..) | Inst::Field(..) => {}
            _ => return None,
        }
    }
    Some(())
}
