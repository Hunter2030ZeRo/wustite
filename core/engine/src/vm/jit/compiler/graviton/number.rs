//! Two-address selection with streaming move folding. ECX counts down.
//! RSI/R9/R10 cache views. R11D tracks a checked ascending index.
use super::super::{
    number::{
        Frame, Inst, Kernel, Kind, N, O,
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

// One forward scan over the unconditional prefix. A bit describes a use,
// not a VM slot: later assignments cannot inherit the old index proof.
#[derive(Default)]
struct Indices {
    direct: u128,
    modulo: u128,
    zero: u128,
}

impl Indices {
    fn scan(k: Kernel<'_>) -> Self {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Key {
            Counter,
            Wrapped,
            Zero,
        }
        let mut result = Self::default();
        let [Inst::Math(O::Inc, index, src, _), rest @ ..] = k.ops else {
            return result;
        };
        if index != src
            || *index as usize >= k.slots
            || k.arrays.is_empty()
            || rest.iter().any(|op| op.destination() == Some(*index))
        {
            return result;
        }
        // Each completed iteration executes this increment exactly once.
        // A jump to the loop header inside the region invalidates that fact.
        if k.ops.iter().enumerate().any(|(i, op)| match op {
            Inst::Jump(t)
            | Inst::Truth(_, _, t)
            | Inst::Unless(_, _, _, t)
            | Inst::UnlessUnits(_, _, _, t) => *t <= i,
            _ => false,
        }) {
            return result;
        }
        let mut keys = [None; N];
        keys[*index as usize] = Some(Key::Counter);
        for (i, &op) in k.ops.iter().enumerate().skip(1) {
            let bit = 1u128 << i;
            let key = match op {
                Inst::Unless(_, _, _, usize::MAX) | Inst::UnlessUnits(_, _, _, usize::MAX) => {
                    continue;
                }
                Inst::Jump(_) | Inst::Truth(..) | Inst::Unless(..) | Inst::UnlessUnits(..) => break,
                Inst::Move(_, s) | Inst::CopyPrimitive(_, s) if k.roots & (1 << s) == 0 => {
                    keys[s as usize]
                }
                Inst::Set(_, 0) => Some(Key::Zero),
                Inst::Rem(_, s, n)
                    if n > 0
                        && keys[s as usize] == Some(Key::Counter)
                        && result.direct == 0
                        && result.modulo == 0
                        && k.arrays.len() <= 2 =>
                {
                    result.modulo |= bit;
                    Some(Key::Wrapped)
                }
                Inst::Index(_, _, s) | Inst::StoreIndex(_, _, s) => {
                    match keys[s as usize] {
                        Some(Key::Counter) => result.direct |= bit,
                        Some(Key::Wrapped) => result.modulo |= bit,
                        Some(Key::Zero) => result.zero |= bit,
                        _ => {}
                    }
                    None
                }
                _ => None,
            };
            if let Some(dst) = op.destination() {
                keys[dst as usize] = key;
            }
        }
        result
    }

    fn start(&self, w: &mut Writer) {
        if (self.direct | self.modulo) != 0 {
            // Negative sentinel takes the checked path at the first actual
            // access. A zero-trip loop never tries to convert its index.
            w.0.extend([0x41, 0xbb]);
            w.0.extend(i32::MIN.to_le_bytes());
        }
    }

    fn address(&self, w: &mut Writer, i: usize, src: u8, fail: &mut Vec<usize>) {
        let bit = 1u128 << i;
        if self.direct & bit != 0 {
            if self.modulo == 0 && self.direct.trailing_zeros() as usize == i {
                w.0.extend([0x41, 0xff, 0xc3]); // inc r11d
                let valid = w.jcc(0x89); // jns: first access and overflow recheck the JS value
                w.exact_index(src, fail);
                w.mov(11, 0);
                w.bind(valid, w.0.len());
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
    let indices = Indices::scan(kernel);
    let mut ops = kernel.ops.to_vec();
    let entries = joins(&ops);
    let checks = reduce_checks(kernel, &mut ops, entries);
    let constants = hoist(kernel.width, &mut ops);
    let folded = fold_moves(&mut ops, entries, kernel.roots);
    // Sink preparation already resolves aliases to ReadBack. When a spare
    // XMM register exists, retain the private field until a successful exit.
    let property = (kernel.width + constants.len() < N
        && ops.iter().any(|op| matches!(op, Inst::StoreField(_))))
    .then_some((N - 1) as u8);
    let mut w = Writer(Vec::with_capacity(256 + ops.len() * 28));
    let mut fail = Vec::with_capacity(ops.len());
    let mut edges = Vec::with_capacity(4);
    let mut labels = Vec::with_capacity(ops.len() + 1);
    let limit = (offset_of!(Frame, limit) as u32).to_le_bytes();
    w.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0x8b, 0x8f]);
    w.0.extend(limit);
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
    for constant in constants {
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
            Inst::Abs(d, s) => w.abs_number(d, s),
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
                indices.address(&mut w, i, key, &mut fail);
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
            Inst::Rem(d, key, n) if indices.modulo & (1 << i) != 0 => {
                Indices::remainder(&mut w, d, key, n, &mut fail);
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
    if let Some(r) = property {
        w.scalar(0x11, r, offset_of!(Frame, property));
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
            slots: 8,
            width: 8,
            roots: 0,
            arrays,
            ops,
            checks: &checks,
        };
        verify(&Indices::scan(kernel));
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
                        let run = |page: &memmap2::Mmap, f: &mut Frame| unsafe {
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
