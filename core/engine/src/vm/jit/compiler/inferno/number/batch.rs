//! Specialized ABI for the private dense callback plan only. The caller
//! owns a full f64 input, disjoint output and a limit in 128..=65536.
//! No bytecode loop can enter this selector or observe its scratch lanes.
use super::{Frame, Image, Inst, Kernel, Kind, O, Writer, isa};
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
    let mut w = Writer::new(Vec::with_capacity(160 + body.len() * 20));
    w.0.extend([0xf3, 0x0f, 0x1e, 0xfa]);
    w.view_base(0, 6);
    if reduce {
        w.scalar(0x10, 3, offset_of!(Frame, values) + 24);
    } else {
        w.view_base(1, 2);
    }
    let wide = !reduce && w.select(isa::AVX | isa::AVX2);
    let mut broadcasts = 0u16;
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
        if wide {
            broadcasts |= 1 << r;
        } else if !reduce {
            w.xmm(0x66, 0x14, r, r); // unpcklpd
        }
    }
    // Keep all YMM instructions together, after the legacy SSE setup.
    while broadcasts != 0 {
        let r = broadcasts.trailing_zeros() as u8;
        w.vex(2, 5, 0x19, r, 0, r); // vbroadcastsd ymm, xmm
        broadcasts &= broadcasts - 1;
    }
    w.0.extend([0x31, 0xc0, 0x8b, 0x8f]); // eax = element index, ecx = length
    w.0.extend((offset_of!(Frame, limit) as u32).to_le_bytes());
    if reduce {
        // Keep one accumulator in source order, including for NaN and -0.
        let head = w.0.len();
        emit_body(&mut w, body, 1)?;
        w.copy_number(3, src);
        w.0.extend([0xff, 0xc0, 0x39, 0xc8]);
        w.backedge(0x82, head);
        w.scalar(0x11, 3, offset_of!(Frame, values) + 24);
    } else {
        let lanes = if wide { 4u8 } else { 2 };
        w.0.extend([0x44, 0x8d, 0x41, 1u8.wrapping_sub(lanes)]); // len - lanes + 1
        let head = w.0.len();
        emit_body(&mut w, body, lanes)?;
        if wide {
            w.0.extend([
                0xc5,
                0xfd ^ ((src & 8) << 4),
                0x11,
                0x04 | ((src & 7) << 3),
                0xc2,
            ]);
        } else {
            store(&mut w, src, 0x66);
        }
        w.0.extend([0x83, 0xc0, lanes, 0x44, 0x39, 0xc0]);
        w.backedge(0x82, head);
        if wide {
            w.0.extend([0xc5, 0xf8, 0x77]); // vzeroupper before SSE tail or return
        }
        w.0.extend([0x39, 0xc8]);
        let done = w.jcc(0x84);
        let tail = w.0.len();
        emit_body(&mut w, body, 1)?;
        store(&mut w, src, 0xf2);
        if wide {
            w.0.extend([0xff, 0xc0, 0x39, 0xc8]);
            w.backedge(0x82, tail);
        }
        w.bind(done, w.0.len());
    }
    w.mov(0, 1);
    w.0.push(0xc3);
    Some(w.finish())
}

fn store(w: &mut Writer, src: u8, prefix: u8) {
    w.0.push(prefix);
    w.rex(src, 2);
    w.0.extend([0x0f, 0x11, 0x04 | ((src & 7) << 3), 0xc2]); // [rdx+rax*8]
}

fn emit_body(w: &mut Writer, body: &[Inst], lanes: u8) -> Option<()> {
    let prefix = if lanes == 1 { 0xf2 } else { 0x66 };
    // Unaligned load from [rsi+rax*8]. The scalar tail never overreads.
    if lanes == 4 {
        w.0.extend([0xc5, 0xfd, 0x10, 0x14, 0xc6]);
    } else {
        w.0.extend([prefix, 0x0f, 0x10, 0x14, 0xc6]);
    }
    let binary = |w: &mut Writer, op, d, a, b| {
        if lanes == 4 {
            w.vex(1, 5, op, d, a, b);
        } else {
            w.copy_number(d, a);
            w.xmm(if op == 0x54 { 0x66 } else { prefix }, op, d, b);
        }
    };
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
                binary(w, opcode, d, a, b);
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
                binary(w, 0xc2, d, a, b);
                w.0.push(predicate);
                binary(w, 0x54, d, d, 14); // all-ones mask -> 1.0, false -> +0
            }
            Inst::Set(..) | Inst::Field(..) => {}
            _ => return None,
        }
    }
    Some(())
}
