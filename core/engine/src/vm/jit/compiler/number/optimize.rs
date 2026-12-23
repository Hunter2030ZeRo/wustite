//! Block-local tag proofs and immutable input hoisting for optimizing tiers.
use super::{Checks, Inst, Kernel, N, NUMBER_NAME, UNIT};

// Freeze facts on the lowered structure map, after inlining and alias binding.
// Both optimizing tiers consume these facts from the original, unrewritten IR.
#[derive(Default)]
pub(in crate::vm::jit::compiler) struct LoopFacts {
    pub(in crate::vm::jit::compiler) joins: u128,
    pub(in crate::vm::jit::compiler) counter: Option<u8>,
    pub(in crate::vm::jit::compiler) writes: u16,
    pub(in crate::vm::jit::compiler) indices: Indices,
}

// The builder is temporary. The only persistent state consists of slot
// metadata and masks indexed by operation, never receiver identities.
#[derive(Default)]
pub(super) struct Builder {
    facts: LoopFacts,
    keys: [Option<Key>; N],
    active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Counter,
    Wrapped,
    Zero,
}

#[derive(Default)]
pub(in crate::vm::jit::compiler) struct Indices {
    pub(in crate::vm::jit::compiler) direct: u128,
    pub(in crate::vm::jit::compiler) modulo: u128,
    pub(in crate::vm::jit::compiler) zero: u128,
}

impl Builder {
    pub(super) fn record(&mut self, i: usize, op: Inst, roots: u16, views: usize) {
        let facts = &mut self.facts;
        if i == 0
            && let Inst::Math(super::O::Inc, d, s, _) = op
            && d == s
        {
            facts.counter = Some(d);
            self.active = views != 0;
            self.keys[d as usize] = Some(Key::Counter);
            return;
        }
        let dst = op.destination();
        if let Some(d) = dst {
            facts.writes |= 1 << d;
        }
        if let Inst::Jump(t)
        | Inst::Truth(_, _, t)
        | Inst::Unless(_, _, _, t)
        | Inst::UnlessUnits(_, _, _, t) = op
        {
            if t != usize::MAX {
                facts.joins |= 1 << t;
                // A backedge could run a use twice for the same increment.
                if t <= i {
                    facts.indices = Indices::default();
                }
                self.active = false;
            } else if matches!(op, Inst::Truth(..) | Inst::Jump(_)) {
                self.active = false;
            }
            return;
        }
        if !self.active {
            return;
        }
        let keys = &mut self.keys;
        let result = &mut facts.indices;
        let bit = 1u128 << i;
        let key = match op {
            Inst::Move(_, s) | Inst::CopyPrimitive(_, s) if roots & (1 << s) == 0 => {
                keys[s as usize]
            }
            Inst::Set(_, 0) => Some(Key::Zero),
            Inst::Rem(_, s, n)
                if n > 0
                    && keys[s as usize] == Some(Key::Counter)
                    && result.direct == 0
                    && result.modulo == 0
                    && views <= 2 =>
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

        if let Some(d) = dst {
            keys[d as usize] = key;
        }
    }

    pub(super) fn finish(mut self, slots: usize) -> LoopFacts {
        if self
            .facts
            .counter
            .is_some_and(|s| s as usize >= slots || self.facts.writes & (1 << s) != 0)
        {
            self.facts.indices = Indices::default();
        }
        self.facts
    }
}

impl LoopFacts {
    pub(in crate::vm::jit::compiler) fn from_ops(
        ops: &[Inst],
        slots: usize,
        roots: u16,
        views: usize,
    ) -> Self {
        let mut builder = Builder::default();
        for (i, &op) in ops.iter().enumerate() {
            builder.record(i, op, roots, views);
        }
        builder.finish(slots)
    }
}

/// Only facts from the current straight-line path can remove a guard.
/// Keep the output tag even on folded comparisons and copies, since the
/// original destination may be observed after a poll or partial replay.
pub(in crate::vm::jit::compiler) fn reduce_checks(
    kernel: Kernel<'_>,
    ops: &mut [Inst],
    joins: u128,
) -> Box<[Checks]> {
    let mut checks: Box<[Checks]> = kernel.checks.into();
    let mut tags = [None; N];
    for (i, (op, check)) in ops.iter_mut().zip(&mut checks).enumerate() {
        if joins & (1 << i) != 0 {
            tags.fill(None);
        }
        for input in &mut check.inputs {
            if let Some(s) = *input {
                if tags[s as usize] == Some(0) {
                    *input = None;
                }
                tags[s as usize] = Some(0);
            }
        }
        // The comparison itself uses the same ordered SSE operation.
        // A proven pair needs neither unit guard. check.inputs stays empty.
        let units = |a: u8, b: u8| tags[a as usize] == Some(UNIT) && tags[b as usize] == Some(UNIT);
        match *op {
            Inst::CompareUnits(kind, d, a, b) if units(a, b) => *op = Inst::Compare(kind, d, a, b),
            Inst::UnlessUnits(a, b, eq, t) if units(a, b) => *op = Inst::Unless(a, b, eq, t),
            Inst::CopyPrimitive(d, s) if tags[s as usize] == Some(0) => {
                *op = Inst::Move(d, s);
                check.tag = Some(0);
            }
            Inst::CompareNames(value, d, a, b)
                if tags[a as usize] == Some(NUMBER_NAME)
                    && tags[b as usize] == Some(NUMBER_NAME) =>
            {
                *op = Inst::Boolean(d, value);
            }
            _ => {}
        }
        if let Some(d) = op.destination() {
            let known = &mut tags[d as usize];
            let next = check.tag;
            if next == Some(0) && *known == next {
                check.tag = None;
            }
            *known = next;
        }
    }
    checks
}

/// Use only spare XMM registers. A copy stays at the original definition:
/// untaken arms and zero-trip exits must still expose the incoming value.
pub(in crate::vm::jit::compiler) fn hoist(width: usize, ops: &mut [Inst]) -> Vec<Inst> {
    let mut prelude = Vec::new();
    for op in ops {
        let (Inst::Set(dst, _) | Inst::Field(dst, _)) = *op else {
            continue;
        };
        let same = |other: &Inst| match (*op, *other) {
            (Inst::Set(_, a), Inst::Set(_, b)) => a == b,
            (Inst::Field(_, a), Inst::Field(_, b)) => a == b,
            _ => false,
        };
        let reg = if let Some(n) = prelude.iter().position(same) {
            (width + n) as u8
        } else {
            let n = width + prelude.len();
            if n >= N {
                continue;
            }
            let r = n as u8;
            prelude.push(match *op {
                Inst::Set(_, bits) => Inst::Set(r, bits),
                Inst::Field(_, k) => Inst::Field(r, k),
                _ => unreachable!(),
            });
            r
        };
        *op = Inst::Move(dst, reg);
    }
    prelude
}

#[cfg(test)]
#[test]
fn copy_proofs_stop_at_branch_targets() {
    let ops = [
        Inst::Boolean(0, true),
        Inst::Truth(0, false, 4),
        Inst::Set(0, 0),
        Inst::CopyPrimitive(1, 0),
        Inst::CopyPrimitive(2, 0),
        Inst::NumberLiteral(0),
        Inst::TypeOfNumber(1),
        Inst::CompareNames(false, 2, 0, 1),
    ];
    let checks = ops.map(|op| Checks::new(op, 0, 7, &[]));
    let kernel = Kernel {
        word: None,
        facts: &LoopFacts::from_ops(&ops, 3, 0, 0),
        slots: 3,
        width: 3,
        roots: 0,
        arrays: &[],
        ops: &ops,
        checks: &checks,
    };
    let mut optimized = ops;
    let reduced = reduce_checks(kernel, &mut optimized, kernel.facts.joins);
    assert!(matches!(optimized[3], Inst::Move(1, 0)));
    assert_eq!(reduced[3].tag, Some(0));
    assert!(matches!(optimized[4], Inst::CopyPrimitive(2, 0)));
    assert_eq!(reduced[6].inputs[0], Some(1));
    assert!(matches!(optimized[7], Inst::Boolean(2, false)));
}

#[cfg(test)]
#[test]
fn index_masks_expire_on_writes_and_backward_edges() {
    use super::O;
    let mut ops = [
        Inst::Math(O::Inc, 0, 0, 0),
        Inst::Set(1, 0),
        Inst::Index(2, 0, 1),
        Inst::Index(2, 0, 0),
        Inst::Nop,
    ];
    let facts = LoopFacts::from_ops(&ops, 3, 0, 1);
    assert_eq!(facts.indices.zero, 1 << 2);
    assert_eq!(facts.indices.direct, 1 << 3);
    for last in [Inst::Jump(1), Inst::Move(0, 1)] {
        ops[4] = last;
        let facts = LoopFacts::from_ops(&ops, 3, 0, 1);
        assert_eq!(facts.indices.zero | facts.indices.direct, 0);
    }
}

#[cfg(test)]
#[test]
fn unit_checks_are_elided_only_before_a_join() {
    let ops = [
        Inst::Unit(0, 65),
        Inst::Unit(1, 66),
        Inst::UnlessUnits(0, 1, false, 4),
        Inst::CompareUnits(super::O::StrictEq, 2, 0, 1),
        Inst::CompareUnits(super::O::StrictEq, 2, 0, 1),
    ];
    let checks = ops.map(|op| Checks::new(op, 0, 7, &[]));
    let kernel = Kernel {
        word: None,
        facts: &LoopFacts::from_ops(&ops, 3, 0, 0),
        slots: 3,
        width: 3,
        roots: 0,
        arrays: &[],
        ops: &ops,
        checks: &checks,
    };
    let mut optimized = ops;
    let reduced = reduce_checks(kernel, &mut optimized, kernel.facts.joins);
    assert!(matches!(optimized[2], Inst::Unless(..)));
    assert!(matches!(optimized[3], Inst::Compare(..)));
    assert_eq!(reduced[3].inputs, [None, None]);
    assert!(matches!(optimized[4], Inst::CompareUnits(..)));
}
