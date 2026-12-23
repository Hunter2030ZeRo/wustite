//! Exercise the three emitters directly. Promotion policy cannot mask a
//! backend failure, or let an earlier tier do the work for a later one.
use super::{
    Code, graviton, inferno,
    number::{Checks, Frame, Inst, Kernel, O, View},
    snakedance,
};
use crate::vm::jit::lowering::{LIMIT, Op, Plan, SIDE_UNIT, SLOTS, Target};

fn distinct(images: [&[u8]; 3]) {
    for (i, bytes) in images.iter().enumerate() {
        for other in &images[..i] {
            assert_ne!(bytes, other);
        }
    }
}

#[test]
fn integer_diamond_and_odd_side_exit() {
    use Op::{Branch, Jump, Step};
    let plan = Plan::freeze(
        (0..9).collect(),
        Box::new([99]),
        Box::new([
            Branch {
                a: 0,
                b: 1,
                lt: false,
                target: Target::Done,
            },
            Branch {
                a: 0,
                b: 3,
                lt: true,
                target: Target::Local(4),
            },
            Step(2, 2, -1),
            Jump(5),
            Step(2, 2, 1),
            Step(4, 4, 128),
            Step(5, 5, -129),
            Step(6, 6, 1),
            Step(7, 7, -1),
            Branch {
                a: 0,
                b: 8,
                lt: false,
                target: Target::Side(0),
            },
            Step(0, 0, 1),
        ]),
    )
    .unwrap();
    let codes = [
        Code::compile(&plan).unwrap(),
        Code::upper(&plan, 1).unwrap(),
        Code::upper(&plan, 2).unwrap(),
    ];
    let text = codes.each_ref().map(|code| match code {
        Code::SnakeDance(page, _) | Code::Graviton(page) | Code::Inferno(page) => page.as_ref(),
    });
    distinct(text);
    for (n, stop) in [
        (0, 0),
        (7, 1),
        (7, 2),
        (7, 7),
        (LIMIT + 1, LIMIT - 1),
        (LIMIT + 1, LIMIT),
    ] {
        let count = n.min(stop).min(LIMIT);
        let side = stop < n && stop < LIMIT;
        let bodies = count + i32::from(side);
        let mut expected = [0; SLOTS];
        expected[..9].copy_from_slice(&[
            count,
            n,
            2 * bodies.min(3) - bodies,
            3,
            128 * bodies,
            -129 * bodies,
            bodies,
            -bodies,
            stop,
        ]);
        for code in &codes {
            let mut input = [0; SLOTS];
            input[1] = n;
            input[3] = 3;
            input[8] = stop;
            assert_eq!(
                code.run(&mut input),
                count + if side { SIDE_UNIT } else { 0 }
            );
            assert_eq!(input, expected);
            if bodies > 0 {
                input[0] = 0;
                input[4] = i32::MAX;
                assert_eq!(code.run(&mut input), -1);
            }
        }
    }
}

#[test]
fn number_copies_joins_and_replay() {
    use super::number::Kind;
    type Entry = unsafe extern "C" fn(*mut Frame) -> i32;
    use Inst::{CopyPrimitive, Index, Jump, Math, Move, Not, Set, Unless};
    let arrays = [(0, Kind::F64)];
    let ops = [
        Unless(1, 0, false, usize::MAX),
        Index(2, 0, 0),
        Move(3, 2),
        Move(4, 3),
        Not(8, 4),
        CopyPrimitive(9, 8),
        Set(2, (-0.0f64).to_bits()),
        Unless(6, 0, false, 10),
        Move(5, 3),
        Jump(11),
        Move(5, 2),
        Math(O::Sub, 5, 4, 5),
        Move(7, 5),
        Math(O::Mul, 7, 7, 7),
        Math(O::Inc, 0, 0, 0),
    ];
    let checks = ops.map(|op| Checks::new(op, 0, 0x3ff, &arrays));
    let k = Kernel {
        word: None,
        facts: &crate::vm::jit::compiler::number::optimize::LoopFacts::from_ops(
            &ops,
            10,
            0,
            arrays.len(),
        ),
        slots: 10,
        width: 10,
        roots: 0,
        arrays: &arrays,
        ops: &ops,
        checks: &checks,
    };
    let images = [
        snakedance::number::compile(k),
        graviton::number::compile(k),
        inferno::number::compile(k),
    ]
    .map(|img| img.unwrap().install().unwrap());
    distinct(images.each_ref().map(AsRef::as_ref));
    let data = [-0., 1.5, f64::NAN, -2.25, f64::INFINITY];
    for limit in 1..=7 {
        for end in 0..=6 {
            for threshold in [0., 2., 6.] {
                let outputs = images.each_ref().map(|page| {
                    let mut f = Frame {
                        limit,
                        ..Frame::default()
                    };
                    f.views[0] = View {
                        data: data.as_ptr().cast(),
                        len: data.len() as u64,
                    };
                    f.values[1] = f64::from(end);
                    f.values[6] = threshold;
                    // SAFETY: Each mapping implements the Number ABI. The only
                    // view borrows this immutable f64 array for the entire call.
                    let count = unsafe {
                        std::mem::transmute::<*const u8, Entry>(page.as_ptr())(&raw mut f)
                    };
                    let n = end.min(limit as i32);
                    assert_eq!(count, if n > 5 { !5 } else { n });
                    (count, f.values.map(f64::to_bits), f.tags)
                });
                assert_eq!(outputs[0], outputs[1]);
                assert_eq!(outputs[0], outputs[2]);
            }
        }
    }
}

// Vary register pressure and aliases without relying on the JS planner to
// happen to pick a particular assignment. The oracle uses checked i32s.
#[test]
fn integer_register_pressure_matches_checked_arithmetic() {
    let mut seed = 27_u32;
    for width in 3..=SLOTS {
        for _ in 0..8 {
            let mut slot = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                2 + (seed >> 8) as usize % (width - 2)
            };
            let mut ops = vec![Op::Branch {
                a: 0,
                b: 1,
                lt: false,
                target: Target::Done,
            }];
            for i in 0..width + 5 {
                let (d, a, b) = (slot(), slot(), slot());
                ops.push(match i % 6 {
                    0 => Op::Step(d, a, -129),
                    1 => Op::Mov(d, b),
                    2 => Op::Add(d, a, b),
                    3 => Op::Sub(d, b, d),
                    4 => Op::Set(d, a as i32),
                    _ => Op::Step(d, d, 127),
                });
            }
            ops.push(Op::Step(0, 0, 1));
            let plan =
                Plan::freeze((0..width).collect(), Box::default(), ops.into_boxed_slice()).unwrap();
            let codes = [
                Code::compile(&plan).unwrap(),
                Code::upper(&plan, 1).unwrap(),
                Code::upper(&plan, 2).unwrap(),
            ];
            for bias in [0, i32::MAX - 32, i32::MIN] {
                let mut initial = std::array::from_fn(|i| bias + i as i32);
                initial[..2].copy_from_slice(&[0, 3]);
                let mut expected = initial;
                let result = (|| {
                    for _ in 0..3 {
                        for &op in &plan.ops[1..] {
                            match op {
                                Op::Step(d, s, k) => expected[d] = expected[s].checked_add(k)?,
                                Op::Mov(d, s) => expected[d] = expected[s],
                                Op::Set(d, k) => expected[d] = k,
                                Op::Add(d, a, b) => {
                                    expected[d] = expected[a].checked_add(expected[b])?;
                                }
                                Op::Sub(d, a, b) => {
                                    expected[d] = expected[a].checked_sub(expected[b])?;
                                }
                                _ => unreachable!(),
                            }
                        }
                    }
                    Some(3)
                })()
                .unwrap_or(-1);
                for code in &codes {
                    let mut frame = initial;
                    assert_eq!(
                        code.run(&mut frame),
                        result,
                        "tier {} width {width}",
                        code.tier()
                    );
                    if result >= 0 {
                        assert_eq!(frame, expected, "tier {} width {width}", code.tier());
                    }
                }
            }
        }
    }
}
