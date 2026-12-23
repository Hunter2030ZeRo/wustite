//! Two-address selection with streaming move folding. ECX counts down.
//! RSI/R9/R10 cache views. R11D tracks a checked ascending index.
use super::super::{
    number::{
        Frame, Inst, Kernel, Kind, N, O,
        optimize::{Indices, hoist, reduce_checks},
    },
    x64::{Image, Writer},
};
use std::mem::offset_of;
mod words;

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

// The first index and signed overflow need the full f64 round trip.
// Place that path after the normal return, outside the common loop body.
struct ColdIndex {
    branch: usize,
    resume: usize,
    src: u8,
}

impl Indices {
    fn start(&self, w: &mut Writer) {
        if (self.direct | self.modulo) != 0 {
            // Negative sentinel takes the checked path at the first actual
            // access. A zero-trip loop never tries to convert its index.
            w.0.extend([0x41, 0xbb]);
            w.0.extend(i32::MIN.to_le_bytes());
        }
    }

    fn address(
        &self,
        w: &mut Writer,
        i: usize,
        src: u8,
        fail: &mut Vec<usize>,
        cold: &mut Option<ColdIndex>,
    ) {
        let bit = 1u128 << i;
        if self.direct & bit != 0 {
            if self.modulo == 0 && self.direct.trailing_zeros() as usize == i {
                w.0.extend([0x41, 0xff, 0xc3]); // inc r11d
                *cold = Some(ColdIndex {
                    branch: w.jcc(0x88),
                    resume: w.0.len(),
                    src,
                });
            }
            w.mov(0, 11);
        } else if self.modulo & bit != 0 {
            w.mov(0, 10);
        } else if self.zero & bit != 0 {
            w.rr(0x31, 0, 0);
        } else {
            w.exact_index(src, fail);
        }
    }

    // Keep the original index and its remainder separate. R11D overflow
    // must still trigger the ordinary i32 guard even when R10D is small.
    fn remainder(w: &mut Writer, dst: u8, src: u8, n: i32, fail: &mut Vec<usize>) {
        w.0.extend([0x41, 0xff, 0xc3]); // inc r11d
        let cold = w.jcc(0x88);
        w.0.extend([0x41, 0xff, 0xc2]); // inc r10d
        if (n as u32).is_power_of_two() {
            w.0.extend([0x41, 0x81, 0xe2]);
            w.0.extend((n - 1).to_le_bytes());
        } else {
            w.0.extend([0x41, 0x81, 0xfa]);
            w.0.extend(n.to_le_bytes());
            w.0.extend([0x75, 0x03, 0x45, 0x31, 0xd2]); // jne +3; xor r10d,r10d
        }
        w.xmm(0x66, 0x57, dst, dst);
        w.xmm(0xf2, 0x2a, dst, 10);
        let done = w.jump();
        w.bind(cold, w.0.len());
        w.xmm(0xf2, 0x2c, 11, src);
        w.positive_remainder(dst, src, n, fail);
        w.xmm(0xf2, 0x2c, 10, dst);
        w.bind(done, w.0.len());
    }
}

pub(in crate::vm::jit::compiler) fn compile(kernel: Kernel<'_>) -> Option<Image> {
    let indices = &kernel.facts.indices;
    let mut ops = kernel.ops.to_vec();
    let entries = kernel.facts.joins;
    let checks = reduce_checks(kernel, &mut ops, entries);
    let constants = hoist(kernel.width, &mut ops);
    let folded =
        fold_moves(&mut ops, entries, kernel.roots) | words::dead_copies(&ops, &checks, entries);
    // Sink preparation already resolves aliases to ReadBack. When a spare
    // XMM register exists, retain the private field until a successful exit.
    let property = (kernel.width + constants.len() < N
        && ops.iter().any(|op| matches!(op, Inst::StoreField(_))))
    .then_some((N - 1) as u8);
    let mut w = Writer::new(Vec::with_capacity(256 + ops.len() * 28));
    let mut fail = Vec::with_capacity(ops.len());
    let mut cold = None;
    let mut edges = Vec::with_capacity(4);
    let mut labels = Vec::with_capacity(ops.len() + 1);
    let limit = (offset_of!(Frame, limit) as u32).to_le_bytes();
    w.0.extend([0xf3, 0x0f, 0x1e, 0xfa]);
    if let Some(word) = kernel.word {
        w.rr(0x31, 1, 1);
        word.emit(&mut w);
        // Graviton counts down from the remaining batch budget.
        w.0.extend([0x8b, 0x87]);
        w.0.extend(limit);
        w.rr(0x29, 0, 1);
        w.mov(1, 0);
    } else {
        w.0.extend([0x8b, 0x8f]);
        w.0.extend(limit);
    }
    for r in 0..kernel.slots {
        w.scalar(0x10, r as u8, offset_of!(Frame, values) + 8 * r);
    }
    let bases = [6, 9, 10];
    for (v, &base) in bases.iter().take(kernel.arrays.len()).enumerate() {
        w.view_base(v as u8, base);
    }
    if let Some(r) = property {
        w.scalar(0x10, r, offset_of!(Frame, property));
    }
    w.literal(14, 1f64.to_bits());
    let mut words = words::Words::default();
    let mut joins = words::Joins::new(entries, ops.len());
    for constant in constants {
        words.record(constant);
        match constant {
            Inst::Set(d, bits) => w.literal(d, bits),
            Inst::Field(d, f) => w.scalar(0x10, d, offset_of!(Frame, fields) + 8 * f as usize),
            _ => unreachable!(),
        }
    }
    indices.start(&mut w);
    let head = w.0.len();
    for (i, &op) in ops.iter().enumerate() {
        labels.push(w.0.len());
        let check = checks[i];
        w.check_tags(op, check, &mut fail);
        joins.enter(i, &mut words);
        match op {
            Inst::Nop | Inst::Intrinsic(..) | Inst::NumberLiteral(..) | Inst::TypeOfNumber(..) => {}
            Inst::Exit => fail.push(w.jump()),
            Inst::Jump(t) => edges.push((w.jump(), t)),
            // Compare and Not leave their canonical Boolean in EAX.
            // MOV stores the tag without clobbering it or the flags.
            Inst::Truth(s, truth, t)
                if i > 0
                    && entries & (1 << i) == 0
                    && matches!(
                        ops[i - 1],
                        Inst::Compare(_, d, ..) | Inst::CompareUnits(_, d, ..) | Inst::Not(d, _) if d == s
                    ) =>
            {
                w.0.extend([0x85, 0xc0]);
                edges.push((w.jcc(if truth { 0x85 } else { 0x84 }), t));
            }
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
            Inst::Binary(op, d, a, b) => w.binary_math(op, d, a, b, &mut fail),
            Inst::Unary(op, d, s) => w.unary_number(op, d, s, &mut fail),
            Inst::Not(d, s) => w.logical_not(d, s, s, &mut fail),
            Inst::Compare(kind, d, a, b) | Inst::CompareUnits(kind, d, a, b) => {
                w.compare_numbers(kind, d, a, b)?;
            }
            Inst::Field(d, f) => w.scalar(0x10, d, offset_of!(Frame, fields) + 8 * f as usize),
            Inst::ReadBack(d) => match property {
                Some(r) => w.copy_number(d, r),
                None => w.scalar(0x10, d, offset_of!(Frame, property)),
            },
            Inst::StoreField(s) => match property {
                Some(r) => w.copy_number(r, s),
                None => w.scalar(0x11, s, offset_of!(Frame, property)),
            },
            Inst::Index(r, v, key) | Inst::StoreIndex(r, v, key) => {
                if !check.masked_index {
                    indices.address(&mut w, i, key, &mut fail, &mut cold);
                }
                // A validated key says nothing about another view's extent.
                w.check_length(v, &mut fail);
                let base = bases.get(v as usize).copied().unwrap_or_else(|| {
                    w.view_base(v, 2);
                    2
                });
                let kind = kernel.arrays[v as usize].1;
                if matches!(op, Inst::Index(..)) {
                    // Break the false dependency on the old high lane of a
                    // scalar conversion. EAX already holds the address key.
                    if !matches!(kind, Kind::F64 | Kind::Records(_) | Kind::Column(_)) {
                        w.xmm(0x66, 0x57, r, r);
                    }
                    w.read_view(kind, r, v, base)?;
                } else {
                    let Kind::Scratch(format) = kind else {
                        return None;
                    };
                    w.store_element(format, r, base, &mut fail)?;
                }
            }
            Inst::Word(..) => words.emit(&mut w, op, folded & (1 << i) == 0, &mut fail)?,
            Inst::Rem(d, key, n) if indices.modulo & (1 << i) != 0 => {
                Indices::remainder(&mut w, d, key, n, &mut fail);
            }
            Inst::Rem(d, key, n) => w.positive_remainder(d, key, n, &mut fail),
            Inst::Math(O::Rem, d, a, b) => w.remainder(d, a, b, &mut fail),
            Inst::Math(kind @ (O::Pos | O::Neg), d, a, b) => {
                w.transform(kind, d, a, b, &mut fail)?;
            }
            Inst::Math(kind, ..) if kind.is_numeric_transform() => {
                words.emit(&mut w, op, folded & (1 << i) == 0, &mut fail)?;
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
                w.scalar_binary(opcode, d, a, rhs);
            }
        }
        match op {
            Inst::Word(..) => {}
            Inst::Math(k, ..) if k.is_numeric_transform() && !matches!(k, O::Pos | O::Neg) => {}
            // A skipped move does not actually transfer the XMM bits.
            Inst::Move(d, s) if kernel.roots & (1 << s) != 0 || folded & (1 << i) != 0 => {
                words.forget(d);
            }
            _ => words.record(op),
        }
        joins.branch(i, op, &words)?;
        if let Some(tag) = check.tag {
            w.number_tag(op.destination()?, tag);
        }
    }
    labels.push(w.0.len());
    w.0.extend([0xff, 0xc9]);
    w.backedge(0x85, head);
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
    if let Some(r) = property {
        w.scalar(0x11, r, offset_of!(Frame, property));
    }
    // The initial induction update is recorded separately from other writes.
    let dirty = kernel.facts.writes | kernel.facts.counter.map_or(0, |r| 1 << r);
    for r in 0..kernel.slots {
        if dirty & (1 << r) != 0 {
            w.scalar(0x11, r as u8, offset_of!(Frame, values) + 8 * r);
        }
    }
    w.0.extend([0x8b, 0x87]);
    w.0.extend(limit);
    w.rr(0x29, 0, 1);
    w.0.push(0xc3);
    if let Some(cold) = cold {
        w.bind(cold.branch, w.0.len());
        w.exact_index(cold.src, &mut fail);
        w.mov(11, 0);
        let resume = w.jump();
        w.bind(resume, cold.resume);
    }
    if fail.is_empty() {
        return Some(w.finish());
    }
    for at in fail {
        w.bind(at, w.0.len());
    }
    // Bailout returns !(limit - remaining), even on a partial replay.
    w.0.extend([0x8b, 0x87]);
    w.0.extend(limit);
    w.rr(0x29, 0, 1);
    w.0.extend([0xf7, 0xd0, 0xc3]);
    Some(w.finish())
}

#[cfg(test)]
mod tests {
    use super::{Frame, Indices, Inst, Kernel, Kind, O, compile};
    use crate::vm::jit::compiler::{
        number::{BOOLEAN, Checks, View},
        snakedance,
    };

    const STEP: Inst = Inst::Math(O::Inc, 0, 0, 0);
    const END: Inst = Inst::Unless(1, 0, false, usize::MAX);

    fn compare(ops: &[Inst], arrays: &[(u8, Kind)], verify: impl FnOnce(&Indices)) {
        let checks: Vec<_> = ops
            .iter()
            .map(|&op| Checks::new(op, 0, 255, arrays))
            .collect();
        let kernel = Kernel {
            word: None,
            facts: &crate::vm::jit::compiler::number::optimize::LoopFacts::from_ops(
                ops,
                8,
                0,
                arrays.len(),
            ),
            slots: 8,
            width: 8,
            roots: 0,
            arrays,
            ops,
            checks: &checks,
        };
        verify(&kernel.facts.indices);
        let baseline = snakedance::number::compile(kernel)
            .unwrap()
            .install()
            .unwrap();
        let optimized = compile(kernel).unwrap().install().unwrap();
        let input = [0.0, 1.1, -0., -4., f64::NAN, 3., 1., 2.];
        let floats = [0.5_f32; 8];
        for start in [
            -2.,
            -1.,
            0.,
            2.,
            0.5,
            2_147_483_644.,
            f64::NAN,
            f64::INFINITY,
        ] {
            for limit in [1, 2, 6, 19] {
                for len in [0, 3, 8] {
                    for tag in [0, BOOLEAN] {
                        let mut before = Frame {
                            limit,
                            property: -0.,
                            ..Frame::default()
                        };
                        before.values[0] = start;
                        before.values[1] = if start == 0. { 8. } else { 3e9 };
                        before.tags[0] = tag;
                        before.views[0] = View {
                            data: input.as_ptr().cast(),
                            len: 8,
                        };
                        before.views[1] = View {
                            data: floats.as_ptr().cast(),
                            len,
                        };
                        let mut after = Frame { ..before };
                        // SAFETY: Both images implement the private Number ABI.
                        // The two live slices cover the declared F64 and F32 views.
                        let run = |page: &[u8], f: &mut Frame| unsafe {
                            std::mem::transmute::<*const u8, unsafe extern "C" fn(*mut Frame) -> i32>(
                                page.as_ptr(),
                            )(f)
                        };
                        let count = run(&baseline, &mut before);
                        assert_eq!(
                            count,
                            run(&optimized, &mut after),
                            "start={start} limit={limit} len={len}"
                        );
                        if count >= 0 {
                            assert_eq!(
                                before.values.map(f64::to_bits),
                                after.values.map(f64::to_bits)
                            );
                            assert_eq!(before.tags, after.tags);
                            assert_eq!(before.property.to_bits(), after.property.to_bits());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn transient_words_preserve_frame_bits_guards_and_shift_counts() {
        for kind in [O::ShiftLeft, O::UnsignedShiftRight, O::BitAnd, O::BitXor] {
            for (a, b) in [(2, 0), (0, 2), (2, 2)] {
                let ops = [
                    STEP,
                    END,
                    Inst::Word(O::UnsignedShiftRight, 2, 0, 0),
                    Inst::Set(4, 17f64.to_bits()),
                    Inst::Math(kind, 3, a, b),
                    Inst::Move(2, 4),
                    Inst::Word(O::BitXor, 3, 3, -123),
                    Inst::Math(O::ShiftLeft, 3, 3, 3),
                    Inst::Word(O::BitAnd, 3, 3, 7),
                    Inst::Index(5, 0, 3),
                    Inst::Math(O::Add, 6, 6, 5),
                ];
                compare(&ops, &[(7, Kind::F64)], |_| {});
            }
        }
    }

    #[test]
    fn branch_words_match_checked_execution_on_both_arms() {
        for dst in [3, 4] {
            let ops = [
                STEP,
                END,
                Inst::Word(O::BitAnd, 2, 0, 1),
                Inst::Truth(2, false, 6),
                Inst::Math(O::BitXor, 3, 0, 1),
                Inst::Jump(7),
                Inst::Math(O::UnsignedShiftRight, dst, 0, 1),
                Inst::Math(O::BitOr, 5, 3, 1),
                Inst::Math(O::Add, 6, 6, 5),
            ];
            compare(&ops, &[], |_| {});
        }
    }

    #[test]
    fn word_aliases_overwrites_and_joins_match_checked_execution() {
        let ops = [
            STEP,
            END,
            Inst::Set(2, (-4_294_967_313.75f64).to_bits()),
            Inst::Math(O::UnsignedShiftRight, 3, 2, 0),
            Inst::Move(4, 3),
            Inst::CopyPrimitive(5, 0),
            Inst::Word(O::BitAnd, 6, 4, 255),
            Inst::Math(O::BitXor, 6, 2, 6),
            Inst::Math(O::ShiftLeft, 5, 6, 5),
            Inst::Math(O::ShiftRight, 3, 5, 5),
            Inst::Unless(0, 3, false, 13),
            Inst::Math(O::BitOr, 6, 0, 3),
            Inst::Set(2, 73f64.to_bits()),
            Inst::Math(O::BitXor, 4, 2, 3),
            Inst::Math(O::Add, 7, 7, 4),
            Inst::Math(O::Inc, 3, 3, 3),
            Inst::Math(O::BitAnd, 6, 4, 3),
        ];
        compare(&ops, &[], |_| {});
        for bad in [f64::INFINITY, f64::NAN, i64::MIN as f64, 1e100] {
            let mut invalid = ops;
            invalid[2] = Inst::Set(2, bad.to_bits());
            compare(&invalid, &[], |_| {});
        }
    }

    #[test]
    fn cached_key_checks_each_extent_and_forgets_overwritten_aliases() {
        let ops = [
            STEP,
            END,
            Inst::CopyPrimitive(2, 0),
            Inst::Index(3, 0, 2),
            Inst::Index(4, 1, 0),
            Inst::Set(2, 0),
            Inst::Index(5, 0, 2),
            Inst::Set(2, 2.5f64.to_bits()),
            Inst::Index(6, 0, 2),
        ];
        let arrays = [(6, Kind::F64), (7, Kind::F32)];
        compare(&ops[..7], &arrays, |keys| {
            assert_eq!(keys.direct, (1 << 3) | (1 << 4));
            assert_eq!(keys.zero, 1 << 6);
        });
        compare(&ops, &arrays, |keys| {
            assert_eq!(keys.direct, (1 << 3) | (1 << 4));
            assert_eq!(keys.zero, 1 << 6);
        });
    }

    #[test]
    fn wrapped_key_preserves_first_access_and_i32_overflow() {
        for divisor in [1, 4, 5, 8] {
            let ops = [
                STEP,
                END,
                Inst::Move(2, 0),
                Inst::Rem(2, 2, divisor),
                Inst::Index(3, 0, 2),
                Inst::Move(4, 2),
                Inst::Index(5, 1, 4),
                Inst::Math(O::Add, 6, 6, 5),
            ];
            compare(&ops, &[(6, Kind::F64), (7, Kind::F32)], |keys| {
                assert_eq!(keys.modulo, (1 << 3) | (1 << 4) | (1 << 6));
            });
        }
    }

    #[test]
    fn conditional_keys_and_reassigned_counters_stay_checked() {
        let ops = [
            STEP,
            END,
            Inst::Unless(0, 3, false, 4),
            Inst::Index(4, 0, 0),
            Inst::Index(5, 0, 0),
        ];
        compare(&ops, &[(6, Kind::F64)], |keys| assert_eq!(keys.direct, 0));
        let ops = [STEP, END, Inst::Index(4, 0, 0), STEP];
        compare(&ops, &[(6, Kind::F64)], |keys| assert_eq!(keys.direct, 0));
    }

    #[test]
    fn branch_boolean_and_property_survive_joins_and_polls() {
        let ops = [
            STEP,
            END,
            Inst::Index(2, 0, 0),
            Inst::ReadBack(3),
            Inst::Math(O::Add, 3, 3, 2),
            Inst::StoreField(3),
            Inst::Not(4, 2),
            Inst::Truth(4, false, 9),
            Inst::Math(O::Inc, 5, 5, 5),
            Inst::Compare(O::StrictEq, 4, 3, 2),
            Inst::Truth(4, true, 12),
            Inst::Math(O::Dec, 6, 6, 6),
        ];
        compare(&ops, &[(6, Kind::F64)], |_| {});
        // The true edge skips Not and lands at Truth. EAX is not a proof there.
        let ops = [
            STEP,
            END,
            Inst::Index(2, 0, 0),
            Inst::Unless(0, 2, false, 5),
            Inst::Not(4, 2),
            Inst::Truth(4, false, 7),
            Inst::Math(O::Inc, 5, 5, 5),
        ];
        compare(&ops, &[(6, Kind::F64)], |_| {});
    }
}
