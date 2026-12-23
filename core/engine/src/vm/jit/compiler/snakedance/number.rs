//! Direct one-pass emission with fixed XMM homes and no analysis.
use super::super::{
    super::lowering::MAX_OPS,
    number::{Frame, Inst, Kernel, Kind, O},
    x64::{Image, Writer},
};
use std::mem::offset_of;
pub(in crate::vm::jit::compiler) fn compile(kernel: Kernel<'_>) -> Option<Image> {
    debug_assert!(kernel.slots <= kernel.width && kernel.width <= super::super::number::N);
    let mut writer = Writer::new(Vec::with_capacity(256 + kernel.ops.len() * 24));
    let mut labels = [0; MAX_OPS + 2];
    let mut links = Vec::new();
    // Reserve the common index guard fixups up front. Track modified
    // lanes while emitting, without building an analysis or a second IR.
    let mut fail = Vec::with_capacity(kernel.arrays.len() * 4 + kernel.ops.len() / 2);
    let mut dirty = 0u16;
    let mut done = None;
    writer.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0x31, 0xc9]); // endbr64, xor ecx,ecx

    if let Some(word) = kernel.word {
        word.emit(&mut writer);
    }
    for r in 0..kernel.slots {
        writer.scalar(0x10, r as u8, offset_of!(Frame, values) + 8 * r);
    }
    // RSI is scratch in this call-free ABI. One fixed assignment removes
    // the repeated base load for a single view without a use-count pass.
    if !kernel.arrays.is_empty() {
        writer.view_base(0, 6);
    }
    writer.literal(14, 1f64.to_bits());
    let head = writer.0.len();
    for (i, &op) in kernel.ops.iter().enumerate() {
        labels[i] = writer.0.len();
        let checks = kernel.checks[i];

        writer.check_tags(op, checks, &mut fail);
        let dst = match op {
            Inst::Nop => continue,
            Inst::Exit => {
                fail.push(writer.jump());
                continue;
            }
            Inst::Intrinsic(d, _) | Inst::NumberLiteral(d) | Inst::TypeOfNumber(d) => d,
            Inst::Binary(op, d, a, b) => {
                writer.binary_math(op, d, a, b, &mut fail);
                d
            }
            Inst::Unary(op, d, src) => {
                writer.unary_number(op, d, src, &mut fail);
                d
            }
            Inst::Jump(t) => {
                links.push((writer.jump(), t));
                continue;
            }
            Inst::Truth(src, truth, t) => {
                writer.primitive_tag(src, None, &mut fail);
                writer.xmm(0x66, 0x57, 15, 15); // zero
                writer.xmm(0x66, 0x2e, src, 15);
                // ZF is set for both zero and unordered (NaN).
                let at = writer.jcc(if truth { 0x85 } else { 0x84 });
                if t == usize::MAX {
                    done = Some(at);
                } else {
                    links.push((at, t));
                }
                continue;
            }
            Inst::Unit(dst, unit) => {
                writer.literal(dst, f64::from(unit).to_bits());
                dst
            }
            Inst::Not(dst, src) => {
                writer.logical_not(dst, src, src, &mut fail);
                dst
            }
            Inst::CompareNames(value, dst, ..) | Inst::Boolean(dst, value) => {
                writer.literal(dst, f64::from(u8::from(value)).to_bits());
                dst
            }
            Inst::CopyPrimitive(dst, src) => {
                writer.primitive_tag(src, Some(dst), &mut fail);
                writer.copy_number(dst, src);
                dirty |= 1 << dst;
                continue;
            }
            Inst::CompareUnits(kind, dst, a, b) | Inst::Compare(kind, dst, a, b) => {
                writer.compare_numbers(kind, dst, a, b)?;
                dst
            }
            Inst::Unless(a, b, equal, t) | Inst::UnlessUnits(a, b, equal, t) => {
                writer.xmm(0x66, 0x2e, a, b); // unordered is neither above nor above/equal
                let at = writer.jcc(if equal { 0x82 } else { 0x86 });
                if t == usize::MAX {
                    done = Some(at);
                } else {
                    links.push((at, t));
                }
                continue;
            }
            Inst::Set(dst, bits) => {
                writer.literal(dst, bits);
                dst
            }
            Inst::Field(dst, k) => {
                writer.scalar(0x10, dst, offset_of!(Frame, fields) + 8 * k as usize);
                dst
            }
            Inst::ReadBack(dst) => {
                writer.scalar(0x10, dst, offset_of!(Frame, property));
                dst
            }
            Inst::StoreField(src) => {
                writer.scalar(0x11, src, offset_of!(Frame, property));
                continue;
            }
            Inst::Project(dst, s) => {
                // The preceding load placed the projected field in this XMM
                // slot. The VM tag still denotes the original row object.
                writer.copy_number(dst, s);
                dst
            }
            Inst::Move(dst, s) => {
                if kernel.roots & (1 << s) != 0 {
                    writer.number_tag(dst, checks.tag?);
                    continue;
                }
                writer.copy_number(dst, s);
                dst
            }
            Inst::Math(O::Rem, dst, a, b) => {
                writer.remainder(dst, a, b, &mut fail);
                dst
            }
            Inst::Math(kind, dst, a, b) if kind.is_numeric_transform() => {
                writer.transform(kind, dst, a, b, &mut fail)?;
                dst
            }
            Inst::Math(kind, dst, a, b) => {
                let b = if matches!(kind, O::Inc | O::Dec) {
                    14
                } else {
                    b
                };
                let opcode = match kind {
                    O::Add | O::Inc => 0x58,
                    O::Sub | O::Dec => 0x5c,
                    O::Mul => 0x59,
                    O::Div => 0x5e,
                    _ => return None,
                };
                writer.scalar_binary(opcode, dst, a, b);
                dst
            }
            Inst::Word(kind, dst, src, imm) => {
                writer.word_immediate(kind, dst, src, imm, &mut fail)?;
                dst
            }
            Inst::Rem(dst, key, divisor) => {
                writer.positive_remainder(dst, key, divisor, &mut fail);
                dst
            }
            Inst::Index(dst, view, key) | Inst::StoreIndex(dst, view, key) => {
                if !checks.masked_index {
                    writer.exact_index(key, &mut fail);
                }
                writer.check_length(view, &mut fail);
                let base = if view == 0 {
                    6
                } else {
                    writer.view_base(view, 2);
                    2
                };
                let kind = kernel.arrays[view as usize].1;
                if matches!(op, Inst::StoreIndex(..)) {
                    let Kind::Scratch(format) = kind else {
                        return None;
                    };
                    writer.store_element(format, dst, base, &mut fail)?;
                    continue;
                }
                writer.read_view(kind, dst, view, base)?;
                dst
            }
        };
        dirty |= 1 << dst;
        if let Some(tag) = checks.tag {
            writer.number_tag(dst, tag);
        }
    }
    labels[kernel.ops.len()] = writer.0.len();
    for (at, t) in links {
        writer.bind(at, labels[t]);
    }
    writer.0.extend([0xff, 0xc1, 0x3b, 0x8f]); // inc ecx; cmp ecx,[rdi+limit]
    writer
        .0
        .extend((offset_of!(Frame, limit) as u32).to_le_bytes());
    writer.backedge(0x82, head);
    writer.bind(done?, writer.0.len());
    dirty &= (1 << kernel.slots) - 1;
    while dirty != 0 {
        let r = dirty.trailing_zeros() as usize;
        writer.scalar(0x11, r as u8, offset_of!(Frame, values) + 8 * r);
        dirty &= dirty - 1;
    }
    writer.0.extend([0x89, 0xc8, 0xc3]);
    if fail.is_empty() {
        return Some(writer.finish());
    }
    for at in fail {
        writer.bind(at, writer.0.len());
    }
    writer.0.extend([0x89, 0xc8, 0xf7, 0xd0, 0xc3]); // mov eax,ecx; not eax; ret
    Some(writer.finish())
}
