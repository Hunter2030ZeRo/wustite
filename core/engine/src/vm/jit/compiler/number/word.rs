//! Prove a loop-carried signed word once in the shared Number plan.
//! Three entry guards plus a closed chain of word operations prove the
//! invariant by induction. No type observed during warmup is a proof.
use super::{Binary, Frame, Inst, N, O, Writer};
use std::mem::offset_of;

#[derive(Clone, Copy, PartialEq)]
enum Value {
    Unknown,
    Index,
    Literal(i32),
    // Copies of older accumulator versions cannot read the current register.
    Acc(usize),
}

enum Step {
    Index(O),
    Immediate(O, i32),
    Imul(i32),
    Complement,
    Truncate,
}

pub(in crate::vm::jit::compiler) struct WordLoop {
    index: u8,
    bound: u8,
    acc: u8,
    steps: Box<[Step]>,
}

impl WordLoop {
    pub(super) fn read(ops: &[Inst], slots: usize) -> Option<Self> {
        let &[
            Inst::Math(O::Inc, index, src, _),
            Inst::Unless(bound, test, false, usize::MAX),
            ref body @ ..,
        ] = ops
        else {
            return None;
        };
        let acc = body.last()?.destination()?;
        if index != src
            || index != test
            || index == bound
            || [index, bound].contains(&acc)
            || [index, bound, acc].iter().any(|&r| r as usize >= slots)
        {
            return None;
        }
        let mut values = [Value::Unknown; N];
        values[index as usize] = Value::Index;
        values[acc as usize] = Value::Acc(0);
        let mut steps = Vec::new();
        for &op in body {
            if matches!(op, Inst::Nop) {
                continue;
            }
            let dst = op.destination()?;
            if dst == index || dst == bound {
                return None;
            }
            let get = |r: u8| values[r as usize];
            let current = Value::Acc(steps.len());
            let (a, b) = match op {
                Inst::Move(_, s) | Inst::CopyPrimitive(_, s) | Inst::Math(O::Pos, _, s, _) => {
                    let v = get(s);
                    if v == Value::Unknown {
                        return None;
                    }
                    values[dst as usize] = v;
                    continue;
                }
                Inst::Intrinsic(..) => {
                    // Math identity is guarded by the ordinary plan at entry.
                    // The checked final iteration reconstructs the object tags.
                    values[dst as usize] = Value::Unknown;
                    continue;
                }
                Inst::Set(_, bits) => {
                    let x = f64::from_bits(bits) as i32;
                    if f64::from(x).to_bits() != bits {
                        return None;
                    }
                    values[dst as usize] = Value::Literal(x);
                    continue;
                }
                Inst::Math(_, _, a, b) | Inst::Binary(Binary::Imul, _, a, b) => (get(a), get(b)),
                Inst::Word(_, _, a, k) => (get(a), Value::Literal(k)),
                _ => return None,
            };
            let rhs = if a == current {
                b
            } else if b == current && !matches!(op, Inst::Math(O::Sub, ..)) {
                a
            } else {
                return None;
            };
            // Only one accumulator version participates in a step. Between
            // truncations at most MAX_OPS additions of i32 inputs are exact
            // in binary64. Their low words agree with wrapping arithmetic.
            let step = match (op, rhs) {
                (
                    Inst::Math(kind @ (O::Add | O::Sub | O::BitAnd | O::BitOr | O::BitXor), ..),
                    Value::Index,
                ) => Step::Index(kind),
                (
                    Inst::Word(kind, ..) | Inst::Math(kind @ (O::Add | O::Sub), ..),
                    Value::Literal(k),
                ) => Step::Immediate(kind, k),
                (Inst::Binary(Binary::Imul, ..), Value::Literal(k)) => Step::Imul(k),
                (Inst::Math(O::BitNot, ..), _) => Step::Complement,
                (Inst::Math(O::ToInt32, ..), _) => Step::Truncate,
                _ => return None,
            };
            steps.push(step);
            values[dst as usize] = Value::Acc(steps.len());
        }
        // An ordinary + or - can leave the signed range. Only a final
        // truncating operation closes the recurrence for the next iteration.
        if values[acc as usize] != Value::Acc(steps.len())
            || matches!(
                steps.last()?,
                Step::Index(O::Add | O::Sub) | Step::Immediate(O::Add | O::Sub, _)
            )
            || matches!(steps.last()?, Step::Immediate(O::UnsignedShiftRight,k) if k.trailing_zeros() >= 5)
        {
            return None;
        }
        Some(Self {
            index,
            bound,
            acc,
            steps: steps.into_boxed_slice(),
        })
    }

    // ECX enters as zero and leaves with the number of completed iterations.
    // Guard failure leaves the whole frame intact for the ordinary selector.
    pub(in crate::vm::jit::compiler) fn emit(&self, w: &mut Writer) {
        let value = |r: u8| offset_of!(Frame, values) + 8 * r as usize;
        let mut skip = Vec::with_capacity(9);
        for (slot, reg) in [(self.index, 0), (self.bound, 2), (self.acc, 6)] {
            w.0.extend([0x80, 0x7f, offset_of!(Frame, tags) as u8 + slot, 0]);
            skip.push(w.jcc(0x85));
            w.scalar(0x10, 0, value(slot));
            w.xmm(0xf2, 0x2c, reg, 0); // cvttsd2si
            w.xmm(0xf2, 0x2a, 1, reg);
            // Compare IEEE bits, rejecting NaN, fractions, overflow and -0.
            w.0.extend([0x66, 0x49, 0x0f, 0x7e, 0xc0, 0x66, 0x49, 0x0f, 0x7e, 0xc9]); // movq r8,xmm0; movq r9,xmm1
            w.0.extend([0x4d, 0x39, 0xc8]);
            skip.push(w.jcc(0x85));
            if slot != self.acc {
                w.rr(0x85, reg, reg);
                skip.push(w.jcc(0x88));
            }
        }
        // Leave one full body for the original code to rebuild every
        // temporary and tag before either a poll or a loop exit.
        w.0.extend([0x29, 0xc2, 0xff, 0xca]); // bound - index - 1
        let limit = (offset_of!(Frame, limit) as u32).to_le_bytes();
        w.0.extend([0x3b, 0x97]);
        w.0.extend(limit);
        w.0.extend([0x0f, 0x4f, 0x97]);
        w.0.extend(limit);
        w.0.extend([0x83, 0xfa, 1]);
        skip.push(w.jcc(0x8e));
        w.0.extend([0xff, 0xca, 0x89, 0xd1, 0x01, 0xc2]); // count in ecx, last index in edx
        let head = w.0.len();
        w.0.extend([0xff, 0xc0]); // inc eax
        for step in &self.steps {
            match *step {
                Step::Index(kind) => w.rr(
                    match kind {
                        O::Add => 0x01,
                        O::Sub => 0x29,
                        O::BitAnd => 0x21,
                        O::BitOr => 0x09,
                        O::BitXor => 0x31,
                        _ => unreachable!(),
                    },
                    6,
                    0,
                ),
                Step::Immediate(
                    kind @ (O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight),
                    k,
                ) => {
                    w.0.extend([
                        0xc1,
                        match kind {
                            O::ShiftLeft => 0xe6,
                            O::ShiftRight => 0xfe,
                            _ => 0xee,
                        },
                        k as u8 & 31,
                    ]);
                }
                Step::Immediate(kind, k) => {
                    w.0.extend([
                        0x81,
                        match kind {
                            O::Add => 0xc6,
                            O::Sub => 0xee,
                            O::BitAnd => 0xe6,
                            O::BitOr => 0xce,
                            O::BitXor => 0xf6,
                            _ => unreachable!(),
                        },
                    ]);
                    w.0.extend(k.to_le_bytes());
                }
                Step::Imul(k) => {
                    w.0.extend([0x69, 0xf6]);
                    w.0.extend(k.to_le_bytes());
                }
                Step::Complement => w.0.extend([0xf7, 0xd6]),
                Step::Truncate => {}
            }
        }
        w.rr(0x39, 0, 2);
        w.backedge(0x82, head);
        for (slot, reg) in [(self.index, 0), (self.acc, 6)] {
            w.xmm(0xf2, 0x2a, 0, reg);
            w.scalar(0x11, 0, value(slot));
        }
        for at in skip {
            w.bind(at, w.0.len());
        }
    }
}

#[cfg(all(test, feature = "inferno-aot", not(feature = "fuzz")))]
mod tests {
    use super::*;
    use crate::{
        Context, Source,
        builtins::function::OrdinaryFunction,
        vm::jit::{
            compiler::{
                graviton, inferno,
                number::{Kernel, Plan},
                snakedance,
            },
            structure_map::RegionId,
        },
    };

    fn plan(expr: &str) -> Plan {
        let src = format!("(function(n){{let s=0;for(let i=0;i<n;i++)s={expr};return s}})");
        let f = Context::default()
            .eval(Source::from_bytes(&src))
            .unwrap()
            .as_object()
            .unwrap();
        let fun = f.downcast_ref::<OrdinaryFunction>().unwrap();
        let block = fun.codeblock();
        Plan::read(
            block,
            block.structure_map().input(RegionId(0)).unwrap(),
            None,
        )
        .unwrap()
    }

    #[test]
    fn word_prefix_restores_the_checked_frame_on_every_tier() {
        type Entry = unsafe extern "C" fn(*mut Frame) -> i32;
        for expr in [
            "(s+i)&65535",
            "Math.imul(s+i,31)",
            "(s-i)|0",
            "(s+i)^12345",
            "(s+i)>>>1",
            "~(s+i)",
            "(s+i)<<5",
            "(s+i)>>2",
            "s^i",
        ] {
            let plan = plan(expr);
            let k = Kernel::new(&plan);
            let word = k.word.unwrap_or_else(|| panic!("missing proof for {expr}"));
            let checked = Kernel { word: None, ..k };
            let reference = snakedance::number::compile(checked)
                .unwrap()
                .install()
                .unwrap();
            let pages = [
                snakedance::number::compile(k),
                graviton::number::compile(k),
                inferno::number::compile(k),
            ]
            .map(|x| x.unwrap().install().unwrap());
            for limit in [1, 2, 3, 23, 64] {
                for (index, bound) in [
                    (0., 37.),
                    (34., 37.),
                    (-1., 64.),
                    (1.5, 22.),
                    (0., 13.5),
                    (2_147_483_630., 2_147_483_647.),
                ] {
                    for initial in [
                        0.,
                        -0.,
                        -3.25,
                        2_147_483_647.,
                        -2_147_483_648.,
                        4_294_967_295.,
                        f64::NAN,
                    ] {
                        let run = |ptr: *const u8| {
                            let mut f = Frame {
                                limit,
                                ..Frame::default()
                            };
                            f.values[word.index as usize] = index;
                            f.values[word.bound as usize] = bound;
                            f.values[word.acc as usize] = initial;
                            // SAFETY: the pages implement the Number ABI. No
                            // views or object references occur in these loops.
                            let n =
                                unsafe { std::mem::transmute::<*const u8, Entry>(ptr)(&raw mut f) };
                            (n, f.values.map(f64::to_bits), f.tags)
                        };
                        let expected = run(reference.as_ptr());
                        for (tier, page) in pages.iter().enumerate() {
                            assert_eq!(
                                run(page.as_ptr()),
                                expected,
                                "{expr} tier={tier} {index} {bound} {initial} {limit}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn open_recurrences_and_fractional_inputs_are_not_words() {
        for expr in [
            "((s+i)&7)+1",
            "(s+i)>>>0",
            "(s+0.25)&31",
            "(s*i)&31",
            "(i-s)|0",
        ] {
            assert!(plan(expr).word.is_none(), "{expr}");
        }
    }
}
