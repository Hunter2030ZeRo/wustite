//! Local facts shared by the two optimizing integer compilers.
use super::super::lowering::{Op, Plan, SLOTS};
pub(super) fn destination(op: Op) -> Option<usize> {
    match op {
        Op::Set(d, _) | Op::Mov(d, _) | Op::Step(d, ..) | Op::Add(d, ..) | Op::Sub(d, ..) => {
            Some(d)
        }
        Op::Branch { .. } | Op::Jump(_) => None,
    }
}

/// Restrict propagation to a basic block. Slot numbers keep their original
/// meaning on every exit, including a guard half way through the body.
pub(super) fn simplify(plan: &Plan) -> Option<Plan> {
    use Op::{Add, Mov, Set, Step, Sub};
    let mut constants = [None::<i32>; SLOTS];
    let mut ops = plan.ops.clone();
    for (i, op) in ops.iter_mut().enumerate() {
        if plan.joins & (1 << i) != 0 {
            constants.fill(None);
        }
        *op = match *op {
            Mov(d, s) => constants[s].map_or(*op, |v| Set(d, v)),
            Step(d, a, k) => constants[a]
                .and_then(|x| x.checked_add(k))
                .map_or(*op, |v| Set(d, v)),
            Sub(d, a, b) if a == b => Set(d, 0),
            Add(d, a, b) | Sub(d, a, b) => {
                let add = matches!(*op, Add(..));
                match (constants[a], constants[b]) {
                    (Some(left), Some(right)) => {
                        // A failed fold must still trap, even for a dead result.
                        let folded = if add {
                            left.checked_add(right)
                        } else {
                            left.checked_sub(right)
                        };
                        folded.map_or(*op, |v| Set(d, v))
                    }
                    (_, Some(0)) => Mov(d, a),
                    (Some(0), _) if add => Mov(d, b),
                    (_, Some(y)) if add => Step(d, a, y),
                    (Some(x), _) if add => Step(d, b, x),
                    (_, Some(y)) => y.checked_neg().map_or(*op, |k| Step(d, a, k)),
                    _ => *op,
                }
            }
            other => other,
        };
        if let Some(d) = destination(*op) {
            constants[d] = if let Set(_, v) = *op { Some(v) } else { None };
        }
    }
    Plan::freeze(plan.regs.clone(), plan.exits.clone(), ops)
}
