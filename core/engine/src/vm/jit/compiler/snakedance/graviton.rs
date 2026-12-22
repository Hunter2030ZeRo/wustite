//! Tier 2. One forward pass over a bounded plan, then direct code generation.
use super::{Image, Op, Plan, SLOTS, allocate, generate};

pub(in crate::vm::jit::compiler) fn compile(plan: &Plan) -> Option<Image> {
    let plan = simplify(plan)?;
    let allocation = if plan.regs.len() <= super::R.len() {
        allocate::linear(&plan)
    } else {
        allocate::color(&plan)
    };
    generate(&plan, &allocation)
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::jit::{compiler::Code, lowering::Target};

    #[test]
    fn immediate_width_and_overflow_survive_optimization() {
        use Op::{Add, Branch, Mov, Set, Step, Sub};
        for k in [i32::MIN, -129, -128, 0, 127, 128, 1_000_000, i32::MAX] {
            let plan = Plan::freeze(
                (0..7).collect(),
                Box::default(),
                Box::new([
                    Branch {
                        a: 0,
                        b: 1,
                        lt: false,
                        target: Target::Done,
                    },
                    Set(2, k),
                    Mov(3, 2),
                    Add(4, 5, 3),
                    Add(6, 2, 5),
                    Sub(4, 5, 3),
                    Step(0, 0, 1),
                ]),
            )
            .unwrap();
            let baseline = Code::compile(&plan).unwrap();
            let graviton = baseline.promote(&plan).unwrap();
            #[cfg(feature = "jit-inferno")]
            let inferno = graviton.promote(&plan).unwrap();
            for x in [-1, 0, 1, i32::MIN, i32::MAX] {
                let mut initial = [0; SLOTS];
                initial[1] = 2;
                initial[5] = x;
                let mut expected = initial;
                let result = baseline.run(&mut expected);
                let check = |code: &Code| {
                    let mut actual = initial;
                    assert_eq!(code.run(&mut actual), result, "{k} {x}");
                    if result >= 0 {
                        assert_eq!(actual, expected);
                    }
                };
                check(&graviton);
                #[cfg(feature = "jit-inferno")]
                check(&inferno);
            }
        }
    }
}
