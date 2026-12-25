//! Tier 2. A fixed slot cache and a countdown loop with direct memory operands.
pub(super) mod number;

pub(super) fn batch(plan: &super::batch::Plan) -> Option<super::x64::Page> {
    plan.emit::<2>()
}
use super::{
    super::lowering::{LIMIT, MAX_OPS, Op, Plan, SIDE_UNIT, SLOTS, Target},
    simplify::simplify,
    x64::{Image, Writer},
};
// Keep the most frequently accessed slots resident across the whole CFG.
// Other slots live in the transactional frame. No edge copies or spill graph.
struct Cache([Option<u8>; SLOTS]);

impl Cache {
    fn new(plan: &Plan) -> Self {
        const POOL: [u8; 6] = [2, 6, 8, 9, 10, 11];
        let mut homes = [None; SLOTS];
        if plan.regs.len() <= POOL.len() {
            for (slot, reg) in homes.iter_mut().take(plan.regs.len()).zip(POOL) {
                *slot = Some(reg);
            }
            return Self(homes);
        }
        let mut heat = [0u16; SLOTS];
        for &op in &plan.ops {
            match op {
                Op::Step(d, s, _) | Op::Mov(d, s) => {
                    heat[s] += 1;
                    heat[d] += 1;
                }
                Op::Branch { a, b, .. } => {
                    heat[a] += 1;
                    heat[b] += 1;
                }
                Op::Add(d, a, b) | Op::Sub(d, a, b) => {
                    heat[d] += 1;
                    heat[a] += 1;
                    heat[b] += 1;
                }
                Op::Set(d, _) => heat[d] += 1,
                Op::Jump(_) => {}
            }
        }
        for r in POOL {
            let Some((slot, h)) = heat.iter_mut().enumerate().max_by_key(|(_, h)| **h) else {
                break;
            };
            if *h == 0 {
                break;
            }
            homes[slot] = Some(r);
            *h = 0;
        }
        Self(homes)
    }

    fn read(&self, w: &mut Writer, d: u8, s: usize) {
        if let Some(r) = self.0[s] {
            w.mov(d, r);
        } else {
            w.mem(0x8b, d, s);
        }
    }

    fn pair(&self, w: &mut Writer, opcode: u8, r: u8, s: usize) {
        if let Some(b) = self.0[s] {
            w.rr(opcode, r, b);
        } else {
            w.mem(opcode | 2, r, s);
        }
    }

    fn assign(&self, w: &mut Writer, op: Op, traps: &mut Vec<usize>, safe_step: bool) {
        let d = super::simplify::destination(op).expect("assignment");
        let out = self.0[d].unwrap_or(0);
        match op {
            Op::Set(_, k) => {
                if self.0[d].is_none() {
                    w.mem(0xc7, 0, d);
                    w.0.extend(k.to_le_bytes());
                    return;
                }
                if k == 0 {
                    w.rr(0x31, out, out);
                } else {
                    w.rex(0, out);
                    w.0.push(0xb8 + (out & 7));
                    w.0.extend(k.to_le_bytes());
                }
            }
            Op::Mov(_, s) => self.read(w, out, s),
            Op::Step(_, s, k) => {
                let in_memory = d == s && self.0[d].is_none();
                let opcode = if i8::try_from(k).is_ok() { 0x83 } else { 0x81 };
                if in_memory {
                    w.mem(opcode, 0, d);
                } else {
                    self.read(w, out, s);
                    w.rex(0, out);
                    w.0.extend([opcode, 0xc0 | (out & 7)]);
                }
                if opcode == 0x83 {
                    w.0.push(k as u8);
                } else {
                    w.0.extend(k.to_le_bytes());
                }
                if !safe_step {
                    traps.push(w.jcc(0x80));
                }
                if in_memory {
                    return;
                }
            }
            Op::Add(_, mut a, mut b) | Op::Sub(_, mut a, mut b) => {
                let add = matches!(op, Op::Add(..));
                if add && d == b {
                    std::mem::swap(&mut a, &mut b);
                }
                let opcode = if add { 0x01 } else { 0x29 };
                if d == a && self.0[d].is_none() {
                    let rhs = self.0[b].unwrap_or(0);
                    self.read(w, rhs, b);
                    w.mem(opcode, rhs, d);
                    traps.push(w.jcc(0x80));
                    return;
                }
                let tmp = if d == b && d != a { 0 } else { out };
                self.read(w, tmp, a);
                self.pair(w, opcode, tmp, b);
                traps.push(w.jcc(0x80));
                w.mov(out, tmp);
            }
            _ => unreachable!(),
        }
        if self.0[d].is_none() {
            w.mem(0x89, out, d);
        }
    }
}

pub(super) fn compile(plan: &Plan) -> Option<Image> {
    let plan = simplify(plan)?;
    let cache = Cache::new(&plan);
    let mut w = Writer::new(Vec::with_capacity(96 + plan.ops.len() * 14));
    let mut traps = Vec::new();
    let mut edges = Vec::new();
    let mut labels = [0; MAX_OPS + 1];
    w.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0xb9]); // endbr64, mov ecx,LIMIT
    w.0.extend(LIMIT.to_le_bytes());
    for (s, &r) in cache.0.iter().enumerate() {
        if let Some(r) = r {
            w.mem(0x8b, r, s);
        }
    }
    // On fallthrough from a >= b, a cannot be MAX and b cannot be MIN.
    // Keep these facts only within a basic block and invalidate on writes.
    let (mut can_inc, mut can_dec) = (0u32, 0u32);
    let head = w.0.len();
    for (i, &op) in plan.ops.iter().enumerate() {
        labels[i] = w.0.len();
        if plan.joins & (1 << i) != 0 {
            can_inc = 0;
            can_dec = 0;
        }
        match op {
            Op::Jump(t) => edges.push((w.jump(), Target::Local(t))),
            Op::Branch { a, b, lt, target } => {
                let lhs = cache.0[a].unwrap_or(0);
                cache.read(&mut w, lhs, a);
                cache.pair(&mut w, 0x39, lhs, b);
                edges.push((w.jcc(if lt { 0x8c } else { 0x8d }), target));
                if !lt {
                    can_inc |= 1 << a;
                    can_dec |= 1 << b;
                }
            }
            _ => {
                let safe = match op {
                    Op::Step(_, s, 1) => can_inc & (1 << s) != 0,
                    Op::Step(_, s, -1) => can_dec & (1 << s) != 0,
                    _ => false,
                };
                cache.assign(&mut w, op, &mut traps, safe);
                let dst = super::simplify::destination(op)?;
                can_inc &= !(1 << dst);
                can_dec &= !(1 << dst);
            }
        }
    }
    labels[plan.ops.len()] = w.0.len();
    w.0.extend([0xff, 0xc9]); // dec ecx
    let back = w.jcc(0x85);
    w.bind(back, head);
    let done = w.0.len();
    // Convert remaining budget to completed iterations at the exit only.
    w.0.push(0xb8);
    w.0.extend(LIMIT.to_le_bytes());
    w.rr(0x29, 0, 1);
    let commit = w.0.len();
    for (s, &r) in cache.0.iter().enumerate() {
        if let Some(r) = r
            && plan.writes & (1 << s) != 0
        {
            w.mem(0x89, r, s);
        }
    }
    w.0.push(0xc3);
    for (at, target) in edges {
        match target {
            Target::Local(t) => w.bind(at, labels[t]),
            Target::Done => w.bind(at, done),
            Target::Side(id) => {
                w.bind(at, w.0.len());
                w.0.push(0xb8);
                w.0.extend((LIMIT + (id as i32 + 1) * SIDE_UNIT).to_le_bytes());
                w.rr(0x29, 0, 1);
                let j = w.jump();
                w.bind(j, commit);
            }
        }
    }
    Some(w.trapping_image(traps))
}

// Keep both converted loop inputs live across all scalar expressions in
// this block. A helper clobbers the XMM bank before the next block.
pub(super) fn mixed_values(w: &mut Writer, values: &[super::mixed::Expression]) -> Option<()> {
    use super::mixed::Source;
    let (mut index, mut bound) = (false, false);
    for (i, &value) in values.iter().enumerate() {
        if let Some(op) = value.scalar() {
            if !index {
                w.xmm(0xf2, 0x2a, 4, 12);
                index = true;
            }
            let rhs = match value.rhs {
                Source::Index => 4,
                Source::Bound => {
                    if !bound {
                        w.xmm(0xf2, 0x2a, 5, 13);
                        bound = true;
                    }
                    5
                }
                Source::Literal(n) => {
                    w.literal(6, f64::from(n).to_bits());
                    6
                }
            };
            w.scalar_binary(op, 0, 4, rhs);
        } else {
            value.emit_word(w, 0)?;
        }
        w.scalar(0x11, 0, i * 8);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::jit::{compiler::Code, lowering::Target};

    #[test]
    fn signed_step_proofs_stop_at_joins_and_writes() {
        use Op::{Branch, Set, Step};
        let branch = |target| Branch {
            a: 0,
            b: 1,
            lt: false,
            target,
        };
        for (ops, initial) in [
            (
                vec![branch(Target::Local(2)), Step(2, 0, 1), Step(0, 0, 1)],
                [i32::MAX, 0],
            ),
            (
                vec![branch(Target::Done), Set(0, i32::MAX), Step(0, 0, 1)],
                [0, 1],
            ),
            (
                vec![branch(Target::Done), Step(1, 1, -1), Step(1, 1, -1)],
                [i32::MIN, i32::MIN + 1],
            ),
            (
                vec![branch(Target::Done), Step(0, 0, 1), Step(0, 0, 1)],
                [i32::MAX - 1, i32::MAX],
            ),
        ] {
            let plan = Plan::freeze((0..3).collect(), Box::default(), ops.into()).unwrap();
            let mut input = [0; SLOTS];
            input[..2].copy_from_slice(&initial);
            assert_eq!(Code::upper(&plan, 1).unwrap().run(&mut input), -1);
        }
    }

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
            let graviton = Code::upper(&plan, 1).unwrap();
            #[cfg(feature = "jit-inferno")]
            let inferno = Code::upper(&plan, 2).unwrap();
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
