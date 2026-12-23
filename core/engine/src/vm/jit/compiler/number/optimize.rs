//! Block-local tag proofs and immutable input hoisting for optimizing tiers.
use super::{Checks, Inst, Kernel, N, NUMBER_NAME};

pub(in crate::vm::jit::compiler) fn joins(ops: &[Inst]) -> u128 {
    let mut mask = 0;
    for &op in ops {
        if let Inst::Jump(t)
        | Inst::Truth(_, _, t)
        | Inst::Unless(_, _, _, t)
        | Inst::UnlessUnits(_, _, _, t) = op
            && t != usize::MAX
        {
            mask |= 1 << t;
        }
    }
    mask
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
        match *op {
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
        slots: 3,
        width: 3,
        roots: 0,
        arrays: &[],
        ops: &ops,
        checks: &checks,
    };
    let mut optimized = ops;
    let reduced = reduce_checks(kernel, &mut optimized, joins(&ops));
    assert!(matches!(optimized[3], Inst::Move(1, 0)));
    assert_eq!(reduced[3].tag, Some(0));
    assert!(matches!(optimized[4], Inst::CopyPrimitive(2, 0)));
    assert_eq!(reduced[6].inputs[0], Some(1));
    assert!(matches!(optimized[7], Inst::Boolean(2, false)));
}
