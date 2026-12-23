//! Two-address selection with streaming move folding. ECX counts down.
//! Cache the first view in RSI and fetch other bases on demand.
use super::super::{
    number::{
        Frame, Inst, Kernel, Kind, O,
        optimize::{hoist, joins, reduce_checks},
    },
    x64::{Image, Writer},
};
use std::mem::offset_of;

// Keep the copy's tag effects and both guards. On a guard failure the VM
// discards this iteration. No branch may enter at the consumer.
fn fold_moves(ops: &mut [Inst], entries: u128, roots: u16) -> u128 {
    let mut elided = 0;
    for i in 1..ops.len() {
        let Inst::Move(d, s) = ops[i - 1] else {
            continue;
        };
        if entries & (1 << i) != 0 || roots & (1 << s) != 0 {
            continue;
        }
        if let Inst::Math(kind, out, a, b) = ops[i]
            && out == d
            && a == d
            && matches!(kind, O::Add | O::Sub | O::Mul | O::Div | O::Inc | O::Dec)
        {
            ops[i] = Inst::Math(kind, d, s, if b == d { s } else { b });
            elided |= 1 << (i - 1);
        }
    }
    elided
}

pub(in crate::vm::jit::compiler) fn compile(kernel: Kernel<'_>) -> Option<Image> {
    let mut ops = kernel.ops.to_vec();
    let entries = joins(&ops);
    let checks = reduce_checks(kernel, &mut ops, entries);
    let constants = hoist(kernel.width, &mut ops);
    let folded = fold_moves(&mut ops, entries, kernel.roots);
    let mut w = Writer(Vec::with_capacity(160 + ops.len() * 24));
    let mut fail = Vec::new();
    let mut edges = Vec::new();
    let mut labels = Vec::with_capacity(ops.len() + 1);
    let limit = (offset_of!(Frame, limit) as u32).to_le_bytes();
    w.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0x8b, 0x8f]);
    w.0.extend(limit);
    for r in 0..kernel.slots {
        w.scalar(0x10, r as u8, offset_of!(Frame, values) + 8 * r);
    }
    if !kernel.arrays.is_empty() {
        w.view_base(0, 6);
    }
    w.literal(14, 1f64.to_bits());
    for constant in constants {
        match constant {
            Inst::Set(d, bits) => w.literal(d, bits),
            Inst::Field(d, f) => w.scalar(0x10, d, offset_of!(Frame, fields) + 8 * f as usize),
            _ => unreachable!(),
        }
    }
    let head = w.0.len();
    for (i, &op) in ops.iter().enumerate() {
        labels.push(w.0.len());
        let check = checks[i];
        w.check_tags(op, check, &mut fail);
        match op {
            Inst::Nop | Inst::Intrinsic(..) | Inst::NumberLiteral(..) | Inst::TypeOfNumber(..) => {}
            Inst::Exit => fail.push(w.jump()),
            Inst::Jump(t) => edges.push((w.jump(), t)),
            Inst::Truth(s, truth, t) => {
                w.primitive_tag(s, None, &mut fail);
                w.xmm(0x66, 0x57, 15, 15);
                w.xmm(0x66, 0x2e, s, 15);
                edges.push((w.jcc(if truth { 0x85 } else { 0x84 }), t));
            }
            Inst::Unless(a, b, eq, t) | Inst::UnlessUnits(a, b, eq, t) => {
                w.xmm(0x66, 0x2e, a, b);
                edges.push((w.jcc(if eq { 0x82 } else { 0x86 }), t));
            }
            Inst::CopyPrimitive(d, s) => {
                w.primitive_tag(s, Some(d), &mut fail);
                if d != s {
                    w.copy_number(d, s);
                }
            }
            Inst::Move(d, s) | Inst::Project(d, s) => {
                let root = matches!(op, Inst::Move(..)) && kernel.roots & (1 << s) != 0;
                if !root && folded & (1 << i) == 0 && d != s {
                    w.copy_number(d, s);
                }
            }
            Inst::CompareNames(v, d, ..) | Inst::Boolean(d, v) => {
                if v {
                    w.copy_number(d, 14);
                } else {
                    w.xmm(0x66, 0x57, d, d);
                }
            }
            Inst::Set(d, 0) | Inst::Unit(d, 0) => w.xmm(0x66, 0x57, d, d),
            Inst::Set(d, bits) => w.literal(d, bits),
            Inst::Unit(d, v) => w.literal(d, f64::from(v).to_bits()),
            Inst::Abs(d, s) => w.abs_number(d, s),
            Inst::Not(d, s) => w.logical_not(d, s, s, &mut fail),
            Inst::Compare(kind, d, a, b) | Inst::CompareUnits(kind, d, a, b) => {
                w.compare_numbers(kind, d, a, b)?;
            }
            Inst::Field(d, f) => w.scalar(0x10, d, offset_of!(Frame, fields) + 8 * f as usize),
            Inst::ReadBack(d) => w.scalar(0x10, d, offset_of!(Frame, property)),
            Inst::StoreField(s) => w.scalar(0x11, s, offset_of!(Frame, property)),
            Inst::Index(r, v, key) | Inst::StoreIndex(r, v, key) => {
                w.exact_index(key, &mut fail);
                w.check_length(v, &mut fail);
                let base = if v == 0 {
                    6
                } else {
                    w.view_base(v, 2);
                    2
                };
                let kind = kernel.arrays[v as usize].1;
                if matches!(op, Inst::Index(..)) {
                    w.read_view(kind, r, v, base)?;
                } else {
                    let Kind::Scratch(format) = kind else {
                        return None;
                    };
                    w.store_element(format, r, base, &mut fail)?;
                }
            }
            Inst::Rem(d, key, n) => w.positive_remainder(d, key, n, &mut fail),
            Inst::Math(O::Rem, d, a, b) => w.remainder(d, a, b, &mut fail),
            Inst::Math(kind, d, a, b) if kind.is_numeric_transform() => {
                w.transform(kind, d, a, b, &mut fail)?;
            }
            Inst::Math(kind, d, a, b) => {
                let (opcode, rhs) = match kind {
                    O::Inc => (0x58, 14),
                    O::Dec => (0x5c, 14),
                    O::Add => (0x58, b),
                    O::Sub => (0x5c, b),
                    O::Mul => (0x59, b),
                    O::Div => (0x5e, b),
                    _ => return None,
                };
                let rhs = if rhs == d && a != d {
                    w.copy_number(15, rhs);
                    15
                } else {
                    rhs
                };
                if a != d {
                    w.copy_number(d, a);
                }
                w.xmm(0xf2, opcode, d, rhs);
            }
        }
        if let Some(tag) = check.tag {
            w.number_tag(op.destination()?, tag);
        }
    }
    labels.push(w.0.len());
    w.0.extend([0xff, 0xc9]);
    let more = w.jcc(0x85);
    w.bind(more, head);
    for (at, t) in edges {
        w.bind(
            at,
            if t == usize::MAX {
                w.0.len()
            } else {
                *labels.get(t)?
            },
        );
    }
    for r in 0..kernel.slots {
        w.scalar(0x11, r as u8, offset_of!(Frame, values) + 8 * r);
    }
    w.0.extend([0x8b, 0x87]);
    w.0.extend(limit);
    w.rr(0x29, 0, 1);
    w.0.push(0xc3);
    for at in fail {
        w.bind(at, w.0.len());
    }
    // Bailout returns !(limit - remaining), even on a partial replay.
    w.0.extend([0x8b, 0x87]);
    w.0.extend(limit);
    w.rr(0x29, 0, 1);
    w.0.extend([0xf7, 0xd0, 0xc3]);
    Some(Image(w.0))
}
