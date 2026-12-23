//! ToInt32/ToUint32 reuse across forward edges. Only the low 32 bits are known.
//! XMM values and VM tags remain authoritative at exits and guard failures.
use super::{Inst, N, O, Writer};
use crate::vm::jit::compiler::{number::Checks, x64::isa};

// Walk each straight-line block backwards. All slots are observable at a
// poll or exit. A guard failure instead replays from the original frame.
// "forward" marks inputs of the next word operation that can come directly
// from EAX. Only the most recent producer can satisfy such a read.
pub(super) fn dead_copies(ops: &[Inst], checks: &[Checks], entries: u128) -> u128 {
    let mut live = u16::MAX;
    let mut forward = 0u16;
    let mut omit = 0;
    for (i, &op) in ops.iter().enumerate().rev() {
        let dst = op.destination().map_or(0, |d| 1u16 << d);
        let word = matches!(op, Inst::Word(..))
            || matches!(op, Inst::Math(k, ..) if k.is_numeric_transform() && !matches!(k, O::Pos | O::Neg));
        if word {
            // The result overwrites EAX. Other inputs still need their XMM copy.
            live |= forward & !dst;
            if live & dst == 0 {
                omit |= 1 << i;
            }
            live &= !dst;
            match op {
                Inst::Word(_, _, a, _) => forward = 1 << a,
                Inst::Math(k, _, a, b) => {
                    forward = 1 << a;
                    if matches!(k, O::BitAnd | O::BitOr | O::BitXor) {
                        forward |= 1 << b;
                    } else if a != b && !matches!(k, O::BitNot | O::ToInt32) {
                        // Variable shifts need their count in a separate register.
                        live |= 1 << b;
                    }
                }
                _ => unreachable!(),
            }
        } else {
            match op {
                Inst::Nop => {}
                Inst::Move(_, s) | Inst::CopyPrimitive(_, s) => {
                    if (live | forward) & dst == 0 && matches!(op, Inst::Move(..)) {
                        omit |= 1 << i;
                    }
                    forward &= !dst;
                    live = (live & !dst) | (1 << s);
                }
                Inst::Index(_, _, key) => {
                    live = (live | forward) & !dst;
                    forward = 0;
                    if !checks[i].masked_index {
                        live |= 1 << key;
                    }
                }
                Inst::Math(_, _, a, b) => {
                    live = ((live | forward) & !dst) | (1 << a) | (1 << b);
                    forward = 0;
                }
                Inst::Set(..) | Inst::Field(..) => {
                    live = (live | forward) & !dst;
                    forward = 0;
                }
                // Control transfers and unmodelled consumers are barriers.
                _ => {
                    live = u16::MAX;
                    forward = 0;
                }
            }
        }
        if entries & (1 << i) != 0 {
            live = u16::MAX;
            forward = 0;
        }
    }
    omit
}

#[derive(Clone, Default)]
pub(super) struct Words {
    // Bitsets of XMM slots with the same low word as each register.
    eax: u16,
    r8: u16,
    literals: [Option<u32>; N],
}

// One state per internal branch target, not per instruction. The implicit
// batch backedge enters with no register assumptions.
pub(super) struct Joins {
    targets: u128,
    pending: Vec<Option<Words>>,
    reachable: bool,
}

impl Joins {
    pub(super) fn new(entries: u128, len: usize) -> Self {
        let targets = entries & ((1u128 << len) - 1);
        Self {
            targets,
            pending: vec![None; targets.count_ones() as usize],
            reachable: true,
        }
    }

    fn state(&mut self, i: usize) -> &mut Option<Words> {
        let earlier = self.targets & ((1u128 << i) - 1);
        &mut self.pending[earlier.count_ones() as usize]
    }

    pub(super) fn enter(&mut self, i: usize, words: &mut Words) {
        if self.targets & (1 << i) != 0
            && let Some(incoming) = self.state(i).take()
        {
            if self.reachable {
                words.intersect(&incoming);
            } else {
                *words = incoming;
            }
            self.reachable = true;
        }
    }

    pub(super) fn branch(&mut self, i: usize, op: Inst, words: &Words) -> Option<()> {
        if let Inst::Jump(t)
        | Inst::Truth(_, _, t)
        | Inst::Unless(_, _, _, t)
        | Inst::UnlessUnits(_, _, _, t) = op
        {
            // Only forward branches can be resolved in emission order.
            if t <= i {
                return None;
            }
            if self.reachable && t != usize::MAX && self.targets & (1 << t) != 0 {
                match self.state(t) {
                    Some(previous) => previous.intersect(words),
                    slot => *slot = Some(words.clone()),
                }
            }
        }
        if matches!(op, Inst::Jump(_) | Inst::Exit) {
            self.reachable = false;
        }
        Some(())
    }
}

impl Words {
    // The values on two paths may differ. It is the relation between each
    // register and slot that must hold on every incoming path.
    fn intersect(&mut self, other: &Self) {
        self.eax &= other.eax;
        self.r8 &= other.r8;
        for (value, incoming) in self.literals.iter_mut().zip(other.literals) {
            if *value != incoming {
                *value = None;
            }
        }
    }

    pub(super) fn forget(&mut self, d: u8) {
        self.eax &= !(1 << d);
        self.r8 &= !(1 << d);
        self.literals[d as usize] = None;
    }

    pub(super) fn record(&mut self, op: Inst) {
        // Only these instructions are known to leave both GPRs untouched.
        match op {
            Inst::Move(..)
            | Inst::CopyPrimitive(..)
            | Inst::Nop
            | Inst::Math(O::Add | O::Sub | O::Mul | O::Div | O::Inc | O::Dec, ..)
            | Inst::Jump(_)
            | Inst::Truth(..)
            | Inst::Unless(..)
            | Inst::UnlessUnits(..) => {}
            _ => {
                self.eax = 0;
                self.r8 = 0;
            }
        }
        let Some(d) = op.destination() else { return };
        let dst = 1 << d;
        match op {
            Inst::Move(_, s) | Inst::CopyPrimitive(_, s) => {
                for reg in [&mut self.eax, &mut self.r8] {
                    *reg = (*reg & !dst) | (((*reg >> s) & 1) << d);
                }
                self.literals[d as usize] = self.literals[s as usize];
            }
            _ => {
                self.forget(d);
                if let Inst::Set(_, bits) = op {
                    // Match the checked i64 truncation, including its sentinel.
                    let n = f64::from_bits(bits);
                    self.literals[d as usize] =
                        (n > i64::MIN as f64 && n < -(i64::MIN as f64)).then_some(n as i64 as u32);
                }
            }
        }
    }

    pub(super) fn emit(
        &mut self,
        w: &mut Writer,
        op: Inst,
        materialize: bool,
        fail: &mut Vec<usize>,
    ) -> Option<()> {
        let (kind, d, mut a, mut b) = match op {
            Inst::Word(kind, d, a, _) => (kind, d, a, a),
            Inst::Math(kind, d, a, b) => (kind, d, a, b),
            _ => return None,
        };
        if matches!(kind, O::BitOr | O::BitAnd | O::BitXor) && self.eax & (1 << b) != 0 {
            std::mem::swap(&mut a, &mut b);
        }
        if self.eax & (1 << a) == 0 {
            if self.r8 & (1 << a) != 0 {
                w.mov(0, 8);
            } else if let Some(value) = self.literals[a as usize] {
                w.0.push(0xb8); // mov eax,imm32
                w.0.extend(value.to_le_bytes());
            } else {
                w.truncate_word(0, a, fail);
            }
        }
        if let Inst::Word(_, _, _, imm) = op {
            w.word_immediate_eax(kind, materialize.then_some(d), imm)?;
        } else {
            let rhs = if a == b || matches!(kind, O::ToInt32 | O::BitNot) {
                0
            } else {
                if self.r8 & (1 << b) == 0 {
                    w.truncate_word(8, b, fail);
                    self.r8 = 1 << b;
                }
                8
            };
            w.word_registers(kind, materialize.then_some(d), rhs)?;
            if matches!(kind, O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight)
                && isa::host() & isa::BMI2 == 0
            {
                self.r8 = 0;
            }
        }
        self.forget(d);
        self.eax = 1 << d;
        Some(())
    }
}

#[test]
fn checked_operands_survive_copies_but_not_conflicts_or_clobbers() {
    let mut words = Words::default();
    let mut w = Writer::default();
    let mut fail = Vec::new();
    words
        .emit(&mut w, Inst::Math(O::BitAnd, 2, 0, 1), true, &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 2);
    words.record(Inst::Move(3, 2));
    words.record(Inst::CopyPrimitive(4, 1));
    words.record(Inst::Math(O::Add, 1, 1, 2));
    words
        .emit(&mut w, Inst::Math(O::BitXor, 3, 3, 4), true, &mut fail)
        .unwrap();
    words
        .emit(&mut w, Inst::Word(O::BitOr, 5, 3, 7), true, &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 2);
    words
        .emit(&mut w, Inst::Math(O::BitOr, 6, 5, 1), true, &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 3);
    words.record(Inst::Set(8, (-17f64).to_bits()));
    words.record(Inst::Move(2, 8));
    words
        .emit(&mut w, Inst::Math(O::ShiftLeft, 3, 2, 0), true, &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 4);
    words.intersect(&Words::default());
    words
        .emit(&mut w, Inst::Math(O::BitAnd, 3, 2, 0), true, &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 6);
    words.record(Inst::Rem(5, 3, 17));
    words
        .emit(&mut w, Inst::Math(O::BitAnd, 3, 3, 0), true, &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 8);
}

#[test]
fn merge_only_common_proofs_from_reachable_edges() {
    let mut joins = Joins::new((1 << 3) | (1 << 5), 6);
    let mut words = Words {
        eax: 1,
        r8: 2,
        ..Words::default()
    };
    words.literals[6] = Some(17);
    joins.branch(0, Inst::Truth(0, false, 3), &words).unwrap();
    words.eax = 12;
    joins.branch(1, Inst::Jump(5), &words).unwrap();
    // Dead fallthrough may neither contribute a predecessor nor pollute 3.
    joins.branch(2, Inst::Jump(5), &Words::default()).unwrap();
    joins.enter(3, &mut words);
    assert_eq!(words.eax, 1);
    words.eax = 4;
    words.literals[6] = Some(18);
    joins
        .branch(3, Inst::Unless(0, 1, true, 5), &words)
        .unwrap();
    words.r8 = 0;
    joins.enter(5, &mut words);
    assert_eq!((words.eax, words.r8, words.literals[6]), (4, 0, None));
    let mut fail = Vec::new();
    words
        .emit(
            &mut Writer::default(),
            Inst::Math(O::BitAnd, 3, 2, 1),
            true,
            &mut fail,
        )
        .unwrap();
    assert_eq!(fail.len(), 1); // Only the RHS requires another conversion.
    assert!(joins.branch(5, Inst::Jump(3), &words).is_none());
}

#[test]
fn only_overwritten_xmm_values_can_stay_in_eax() {
    let omitted = |ops: &[Inst], entries| {
        let checks: Vec<_> = ops.iter().map(|&op| Checks::new(op, 0, 255, &[])).collect();
        dead_copies(ops, &checks, entries)
    };
    let word = Inst::Word(O::UnsignedShiftRight, 2, 0, 0);
    let mask = Inst::Word(O::BitAnd, 3, 2, 255);
    let kill = Inst::Move(2, 1);
    assert_eq!(omitted(&[word, mask], 0), 0); // Poll sees both outputs.
    assert_eq!(omitted(&[word, mask, kill], 0), 1);
    assert_eq!(omitted(&[word, mask, kill], 2), 0); // Alternate predecessor.
    assert_eq!(
        omitted(&[word, Inst::Move(4, 6), mask, kill, Inst::Move(4, 7)], 0),
        3
    );
    assert_eq!(omitted(&[word, Inst::Math(O::BitXor, 2, 1, 2)], 0), 1);
    assert_eq!(omitted(&[word, Inst::Math(O::ShiftLeft, 2, 1, 2)], 0), 0);
    assert_eq!(omitted(&[word, Inst::Math(O::ShiftLeft, 2, 2, 2)], 0), 1);
    assert_eq!(omitted(&[word, mask, Inst::Math(O::Add, 2, 3, 2)], 0), 0);
    assert_eq!(omitted(&[word, Inst::Move(4, 2), mask, kill], 0), 0);
    assert_eq!(
        omitted(&[word, Inst::Word(O::BitOr, 4, 1, 1), mask, kill], 0),
        0
    );
    assert_eq!(
        omitted(&[word, Inst::Truth(0, true, usize::MAX), mask, kill], 0),
        0
    );
}
