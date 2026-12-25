//! Tier 3. Version integer expressions before selecting a counted loop or a general CFG.
mod integer;
use integer::{Bank, region};
pub(super) mod number;

pub(super) fn batch(plan: &super::batch::Plan) -> Option<super::x64::Page> {
    plan.emit::<4>()
}
use super::{
    super::lowering::{LIMIT, MAX_OPS, Op, Plan, SIDE_UNIT, SLOTS, Target},
    simplify::{destination, simplify},
    x64::{Image, Writer},
};
const R: [u8; 6] = [2, 6, 8, 9, 10, 11];
pub(super) fn compile(plan: &Plan) -> Option<Image> {
    let mut plan = simplify(plan)?;
    number_values(&mut plan);
    let plan = prune(&plan)?;
    Some(counted(&plan).unwrap_or_else(|| region(&plan)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Expression {
    Literal(i32),
    Step(usize, i32),
    Add(usize, usize),
    Sub(usize, usize),
}

/// Value IDs name definitions, not mutable slots. Reusing a checked expression
/// is safe only on paths where its first evaluation already succeeded.
fn number_values(plan: &mut Plan) {
    let mut values = std::array::from_fn::<_, SLOTS, _>(|i| i);
    let mut expressions = [None; SLOTS];
    for (i, op) in plan.ops.iter_mut().enumerate() {
        if plan.joins & (1 << i) != 0 {
            expressions.fill(None);
            values = std::array::from_fn(|i| i);
        }
        let Some(d) = destination(*op) else { continue };
        // Prefer in-place arithmetic. Picking an equal temporary here
        // would hide the induction update from counted-loop recognition.
        let source = |s: usize| {
            if values[d] == values[s] {
                d
            } else {
                values.iter().position(|v| *v == values[s]).unwrap_or(s)
            }
        };
        let expr = match *op {
            Op::Set(_, x) => Expression::Literal(x),
            Op::Mov(_, s) => {
                values[d] = values[s];
                expressions[d] = expressions[s];
                continue;
            }
            Op::Step(_, a, k) => {
                *op = Op::Step(d, source(a), k);
                Expression::Step(values[a], k)
            }
            Op::Add(_, a, b) => {
                *op = Op::Add(d, source(a), source(b));
                Expression::Add(values[a].min(values[b]), values[a].max(values[b]))
            }
            Op::Sub(_, a, b) => {
                *op = Op::Sub(d, source(a), source(b));
                Expression::Sub(values[a], values[b])
            }
            _ => unreachable!(),
        };
        values[d] = if let Some(s) = expressions.iter().position(|e| *e == Some(expr)) {
            *op = Op::Mov(d, s);
            values[s]
        } else {
            SLOTS + i
        };
        expressions[d] = Some(expr);
    }
}

/// At a poll or side exit every slot is visible to the VM. Never remove
/// potentially trapping arithmetic, even when its destination is overwritten.
fn prune(plan: &Plan) -> Option<Plan> {
    let mut live = [u32::MAX; MAX_OPS + 1];
    let mut keep = [true; MAX_OPS];
    for (i, &op) in plan.ops.iter().enumerate().rev() {
        let mut mask = live[i + 1];
        if let Some(d) = destination(op) {
            if matches!(op, Op::Mov(_, s) if d == s)
                || (mask & (1 << d) == 0 && matches!(op, Op::Set(..) | Op::Mov(..)))
            {
                keep[i] = false;
                live[i] = mask;
                continue;
            }
            mask &= !(1 << d);
        }
        match op {
            Op::Set(..) => {}
            Op::Mov(_, s) | Op::Step(_, s, _) => mask |= 1 << s,
            Op::Add(_, a, b) | Op::Sub(_, a, b) => mask |= (1 << a) | (1 << b),
            Op::Jump(t) => mask = live[t],
            Op::Branch { a, b, .. } => {
                mask |= (1 << a) | (1 << b) | op.label().map_or(u32::MAX, |t| live[t]);
            }
        }
        live[i] = mask;
    }
    let mut labels = [0; MAX_OPS + 1];
    let mut ops = Vec::with_capacity(plan.ops.len());
    for (i, &op) in plan.ops.iter().enumerate() {
        if keep[i] {
            ops.push(op);
        }
        labels[i + 1] = ops.len();
    }
    for op in &mut ops {
        if let Op::Jump(t)
        | Op::Branch {
            target: Target::Local(t),
            ..
        } = op
        {
            *t = labels[*t];
        }
    }
    Plan::freeze(
        plan.regs.clone(),
        plan.exits.clone(),
        ops.into_boxed_slice(),
    )
}

/// Specialize short, straight-line ascending loops with an invariant bound.
/// ECX is the exact batch size. R11D counts down, freeing the hot loop from
/// the header comparison, the poll and the induction overflow guard.
struct Counted<'a> {
    pre: bool,
    index: usize,
    bound: usize,
    step: Op,
    body: &'a [Op],
}

pub(in crate::vm::jit) fn specializes(plan: &Plan) -> bool {
    counted_shape(plan).is_some()
}

fn counted_shape(plan: &Plan) -> Option<Counted<'_>> {
    use Op::{Branch, Step};
    if plan.regs.len() >= R.len() || plan.ops.len() > 16 {
        return None;
    }
    let (pre, test, body, step) = match &*plan.ops {
        [step @ Step(..), test @ Branch { .. }, body @ ..] => (true, test, body, step),
        [test @ Branch { .. }, body @ .., step @ Step(..)] => (false, test, body, step),
        _ => return None,
    };
    let Branch {
        a: index,
        b: bound,
        lt: false,
        target: Target::Done,
    } = *test
    else {
        return None;
    };
    if !matches!(*step, Step(d, s, 1) if d == index && s == index)
        || index == bound
        || body
            .iter()
            .any(|&op| !matches!(destination(op), Some(d) if d != bound && d != index))
    {
        return None;
    }
    Some(Counted {
        pre,
        index,
        bound,
        step: *step,
        body,
    })
}

fn counted(plan: &Plan) -> Option<Image> {
    let Counted {
        pre,
        index,
        bound,
        step,
        body,
    } = counted_shape(plan)?;
    let a = Bank::new(plan);
    let i = a.gpr[index]?;
    let end = a.gpr[bound]?;
    let mut w = Writer::default();
    let mut traps = Vec::new();
    a.enter(&mut w);
    if pre {
        a.select(&mut w, step, &mut traps);
    }
    w.rr(0x39, i, end);
    let empty = w.jcc(0x8d); // signed i >= bound
    w.mov(1, end);
    w.rr(0x29, 1, i); // unsigned distance, even across zero
    w.0.push(0xb8);
    w.0.extend(LIMIT.to_le_bytes());
    w.0.extend([0x39, 0xc1, 0x0f, 0x47, 0xc8]); // cmp ecx,eax; cmova ecx,eax
    if body.is_empty() {
        w.rr(0x01, i, 1); // i += batch
    } else {
        w.mov(11, 1);
        // Four bodies per loop branch, with a scalar tail for 0..3.
        let mut iteration = |w: &mut Writer| {
            for &op in body {
                a.select(w, op, &mut traps);
            }
            w.rex(0, i);
            w.0.extend([0xff, 0xc0 | (i & 7)]); // inc i, proven i < bound
        };
        let group = w.0.len();
        w.0.extend([0x41, 0x83, 0xfb, 4]); // cmp r11d,4
        let tail = w.jcc(0x82);
        for _ in 0..4 {
            iteration(&mut w);
        }
        w.0.extend([0x41, 0x83, 0xeb, 4]);
        let again = w.jump();
        w.bind(again, group);
        w.bind(tail, w.0.len());
        w.0.extend([0x45, 0x85, 0xdb]); // test r11d,r11d
        let exact = w.jcc(0x84);
        let scalar = w.0.len();
        iteration(&mut w);
        w.0.extend([0x41, 0xff, 0xcb]); // dec r11d
        let more = w.jcc(0x85);
        w.bind(more, scalar);
        w.bind(exact, w.0.len());
    }
    if pre {
        // At LIMIT the next header update belongs to the next batch.
        w.0.extend([0x81, 0xf9]);
        w.0.extend(LIMIT.to_le_bytes());
        let short = w.jcc(0x85);
        w.rex(1, i);
        w.0.extend([0xff, 0xc8 | (i & 7)]);
        w.bind(short, w.0.len());
    }
    w.bind(empty, w.0.len());
    a.commit(&mut w, plan);
    Some(w.trapping_image(traps))
}

// Number identical expressions within a block. The guard at each consumer
// remains independent, even when two results share one physical register.
pub(super) fn mixed_values(w: &mut Writer, values: &[super::mixed::Expression]) -> Option<()> {
    use super::mixed::Source;
    use super::number::O;
    if values.iter().any(|v| v.scalar().is_some()) {
        w.xmm(0xf2, 0x2a, 4, 12);
    }
    if values
        .iter()
        .any(|v| v.scalar().is_some() && v.rhs == Source::Bound)
    {
        w.xmm(0xf2, 0x2a, 5, 13);
    }
    for (i, &v) in values.iter().enumerate() {
        let d = i as u8;
        if let Some(prev) = values[..i].iter().position(|&x| x == v) {
            w.scalar(0x11, prev as u8, i * 8);
            continue;
        }
        if matches!(
            (v.kind, v.rhs),
            (O::Sub | O::BitXor, Source::Index) | (O::BitAnd, Source::Literal(0))
        ) {
            w.xmm(0x66, 0x57, d, d);
        } else if let Some(op) = v.scalar() {
            let rhs = match v.rhs {
                Source::Index => 4,
                Source::Bound => 5,
                Source::Literal(n) => {
                    w.literal(6, f64::from(n).to_bits());
                    6
                }
            };
            w.scalar_binary(op, d, 4, rhs);
        } else {
            v.emit_word(w, d)?;
        }
        w.scalar(0x11, d, i * 8);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::jit::{compiler::Code, lowering::Frame};

    #[test]
    fn counted_image_relocates_and_matches_every_exit() {
        for pre in [true, false] {
            for empty in [true, false] {
                let mut ops = vec![Op::Branch {
                    a: 4,
                    b: 1,
                    lt: false,
                    target: Target::Done,
                }];
                if !empty {
                    ops.extend([Op::Mov(2, 4), Op::Step(3, 3, 1)]);
                }
                ops.insert(if pre { 0 } else { ops.len() }, Op::Step(4, 4, 1));
                let plan =
                    Plan::freeze((0..5).collect(), Box::default(), ops.into_boxed_slice()).unwrap();
                let baseline = Code::compile(&plan).unwrap();
                let image = counted(&plan).unwrap();
                assert_eq!(image.0, compile(&plan).unwrap().0);
                // Keep both mappings alive to force distinct load addresses.
                let copies = [(); 2].map(|()| Code::Inferno(image.install().unwrap()));
                for (start, end, acc) in [
                    (0, 0, 0),
                    (5, 2, 0),
                    (-1, 1, 0),
                    (0, 3, 0),
                    (0, 4, 0),
                    (0, 5, 0),
                    (0, 8, 0),
                    (0, LIMIT - 1, 0),
                    (0, LIMIT, 0),
                    (0, LIMIT + 1, 0),
                    (0, LIMIT + 2, 0),
                    (i32::MIN, i32::MAX, 0),
                    (i32::MAX, i32::MAX, 0),
                    (i32::MAX - 5, i32::MAX, 0),
                    (0, 10, i32::MAX - 5),
                ] {
                    let mut initial: Frame = [-7; SLOTS];
                    initial[..5].copy_from_slice(&[7, end, 42, acc, start]);
                    let mut expected = initial;
                    let count = baseline.run(&mut expected);
                    for code in &copies {
                        let mut actual = initial;
                        assert_eq!(code.run(&mut actual), count);
                        if count >= 0 {
                            assert_eq!(actual, expected);
                        }
                    }
                }
            }
        }
    }
}
