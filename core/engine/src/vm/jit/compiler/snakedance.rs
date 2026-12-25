//! Direct x86-64 `SysV` emitter. Spills live in private scratch.
mod allocate;
pub(super) mod number;

pub(super) fn batch(plan: &super::batch::Plan) -> Option<Page> {
    plan.emit::<1>()
}
use super::x64::Page;
use super::{
    super::lowering::{LIMIT, MAX_OPS, Op, Plan, SIDE_UNIT, SLOTS, Target},
    x64::{Image, Writer},
};
use allocate::Allocation;
// RDI = scratch base, ECX = iteration count, EAX = temporary/result.
// No stack use, callee-saved registers, runtime calls or absolute addresses.
const R: [u8; 6] = [2, 6, 8, 9, 10, 11];

impl Writer {
    fn load(&mut self, a: &Allocation, dst: u8, s: usize) {
        match a.regs[s] {
            Some(r) => self.mov(dst, r),
            None => self.mem(0x8b, dst, s),
        }
    }

    fn save(&mut self, a: &Allocation, d: usize, src: u8) {
        if let Some(r) = a.regs[d] {
            self.mov(r, src);
            if a.shared & (1 << d) == 0 {
                return;
            }
        }
        self.mem(0x89, src, d);
    }

    fn binary(&mut self, a: &Allocation, opcode: u8, dst: u8, rhs: usize) {
        match a.regs[rhs] {
            Some(r) => self.rr(opcode, dst, r),
            // Set the direction bit for reg <- reg OP [mem].
            None => self.mem(opcode | 2, dst, rhs),
        }
    }

    fn arithmetic(&mut self, a: &Allocation, op: Op, traps: &mut Vec<usize>) {
        match op {
            Op::Set(d, imm) => {
                let out = a.regs[d].unwrap_or(0);
                if imm == 0 {
                    self.rr(0x31, out, out);
                } else {
                    self.rex(0, out);
                    self.0.push(0xb8 + (out & 7));
                    self.0.extend(imm.to_le_bytes());
                }
                self.save(a, d, out);
            }
            Op::Mov(d, s) => {
                let out = a.regs[d].unwrap_or(0);
                self.load(a, out, s);
                self.save(a, d, out);
            }
            Op::Step(d, s, step) => {
                let out = a.regs[d].unwrap_or(0);
                self.load(a, out, s);
                self.rex(0, out);
                if matches!(step, 1 | -1) {
                    // INC/DEC set OF just like ADD. Carry is dead here.
                    self.0
                        .extend([0xff, if step == 1 { 0xc0 } else { 0xc8 } | (out & 7)]);
                } else if let Ok(imm) = i8::try_from(step) {
                    self.0.extend([0x83, 0xc0 | (out & 7), imm as u8]);
                } else {
                    self.0.extend([0x81, 0xc0 | (out & 7)]);
                    self.0.extend(step.to_le_bytes());
                }
                traps.push(self.jcc(0x80));
                self.save(a, d, out);
            }
            Op::Add(d, lhs, rhs) | Op::Sub(d, lhs, rhs) => {
                // EAX preserves an aliased RHS and also handles memory-to-memory operations.
                let out = if d == rhs && d != lhs {
                    0
                } else {
                    a.regs[d].unwrap_or(0)
                };
                self.load(a, out, lhs);
                self.binary(
                    a,
                    if matches!(op, Op::Add(..)) {
                        0x01
                    } else {
                        0x29
                    },
                    out,
                    rhs,
                );
                traps.push(self.jcc(0x80));
                self.save(a, d, out);
            }
            Op::Jump(_) | Op::Branch { .. } => unreachable!(),
        }
    }
}
pub(super) fn compile(plan: &Plan) -> Option<(Page, u16)> {
    #[cfg(feature = "jit-timing")]
    crate::vm::jit::runtime::timing::lowered();
    emit(plan, &allocate::linear(plan))
}

pub(super) fn recolor(
    plan: &Plan,
    old: u16,
    approve: impl FnOnce(u16) -> bool,
) -> Option<(Page, u16)> {
    let candidate = allocate::color(plan);
    let saved = old.saturating_sub(candidate.memory_ops);
    // A region can visit only one arm on a given iteration. A trace visits
    // all its operations on every completed iteration.
    let saved = if saved > 0 && plan.joins != 0 {
        allocate::minimum_savings(plan, &allocate::linear(plan), &candidate)
    } else {
        saved
    };
    if !approve(saved) || saved == 0 {
        return None;
    }
    emit(plan, &candidate)
}

fn emit(plan: &Plan, a: &Allocation) -> Option<(Page, u16)> {
    Some((generate(plan, a)?.install()?, a.memory_ops))
}

fn generate(plan: &Plan, a: &Allocation) -> Option<Image> {
    let mut w = Writer::new(Vec::with_capacity(80 + 16 * plan.ops.len()));
    let mut traps = Vec::new();
    let mut done = None;
    let mut labels = [0; MAX_OPS + 1];
    let mut links = Vec::new();
    let mut guards = Vec::new();
    w.enter(plan, a);
    let head = w.0.len();
    for (i, &op) in plan.ops.iter().enumerate() {
        labels[i] = w.0.len();
        match op {
            Op::Set(..) | Op::Mov(..) | Op::Step(..) | Op::Add(..) | Op::Sub(..) => {
                w.arithmetic(a, op, &mut traps);
            }
            Op::Jump(target) => links.push((w.jump(), target)),
            Op::Branch {
                a: lhs,
                b,
                lt,
                target,
            } => {
                let x = a.regs[lhs].unwrap_or(0);
                w.load(a, x, lhs);
                w.binary(a, 0x39, x, b);
                let at = w.jcc(if lt { 0x8c } else { 0x8d });
                match target {
                    Target::Done => done = Some(at),
                    Target::Local(i) => links.push((at, i)),
                    Target::Side(i) => guards.push((at, i)),
                }
            }
        }
    }
    labels[plan.ops.len()] = w.0.len();
    for (at, i) in links {
        w.bind(at, labels[i]);
    }
    w.0.extend([0xff, 0xc1, 0x81, 0xf9]); // inc ecx, cmp ecx,LIMIT
    w.0.extend(LIMIT.to_le_bytes());
    w.backedge(0x82, head);
    let commit = w.0.len();
    w.bind(done?, commit);
    w.commit(plan, a);
    for (at, id) in guards {
        w.bind(at, w.0.len());
        w.0.extend([0x81, 0xc9]); // or ecx, exit tag
        w.0.extend(((id as i32 + 1) * SIDE_UNIT).to_le_bytes());
        let resume = w.jump();
        w.bind(resume, commit);
    }
    Some(w.trapping_image(traps))
}

impl Writer {
    fn enter(&mut self, plan: &Plan, a: &Allocation) {
        self.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0x31, 0xc9]); // endbr64, xor ecx,ecx
        for (s, &r) in a.regs[..plan.regs.len()].iter().enumerate() {
            if let Some(r) = r
                && a.entry & (1 << s) != 0
            {
                self.mem(0x8b, r, s);
            }
        }
    }

    fn commit(&mut self, plan: &Plan, a: &Allocation) {
        for (s, &r) in a.regs[..plan.regs.len()].iter().enumerate() {
            if let Some(r) = r
                && a.shared & (1 << s) == 0
                && plan.writes & (1 << s) != 0
            {
                self.mem(0x89, r, s);
            }
        }
        self.0.extend([0x89, 0xc8, 0xc3]); // mov eax,ecx; ret
    }
}

// Mixed loops use R12D/R13D for the index and bound. Select each
// expression independently to minimize first-tier setup.
pub(super) fn mixed_values(w: &mut Writer, values: &[super::mixed::Expression]) -> Option<()> {
    use super::mixed::Source;
    for (i, &value) in values.iter().enumerate() {
        if let Some(op) = value.scalar() {
            w.xmm(0xf2, 0x2a, 0, 12);
            let rhs = match value.rhs {
                Source::Index => 0,
                Source::Bound => {
                    w.xmm(0xf2, 0x2a, 1, 13);
                    1
                }
                Source::Literal(n) => {
                    w.literal(1, f64::from(n).to_bits());
                    1
                }
            };
            w.xmm(0xf2, op, 0, rhs);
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
    use crate::vm::jit::{compiler::Code, lowering::Frame};

    fn versions(plan: &Plan) -> Vec<Code> {
        // Force both emitters even when the runtime would reject a tie.
        let mut versions = Vec::new();
        for a in [allocate::linear(plan), allocate::color(plan)] {
            let (page, cost) = emit(plan, &a).unwrap();
            versions.push(Code::SnakeDance(page, cost));
        }
        #[cfg(feature = "jit-graviton")]
        versions.push(Code::upper(plan, 1).unwrap());
        #[cfg(feature = "jit-inferno")]
        versions.push(Code::upper(plan, 2).unwrap());
        versions
    }

    #[test]
    fn disjoint_temporaries_survive_early_exits() {
        use Op::{Add, Branch, Set, Step};
        let plan = Plan::freeze(
            (0..9).collect(),
            Box::new([77]),
            Box::new([
                Branch {
                    a: 0,
                    b: 1,
                    lt: false,
                    target: Target::Done,
                },
                Set(3, 5),
                Add(2, 2, 3),
                Set(4, 6),
                Add(2, 2, 4),
                Set(5, 7),
                Add(2, 2, 5),
                Set(6, 8),
                Add(2, 2, 6),
                Branch {
                    a: 0,
                    b: 8,
                    lt: false,
                    target: Target::Side(0),
                },
                Set(7, 9),
                Add(2, 2, 7),
                Step(0, 0, 1),
            ]),
        )
        .unwrap();
        assert_ne!(allocate::linear(&plan).shared, 0);
        for code in versions(&plan) {
            for (n, stop) in [(0, 0), (3, 0), (3, 2), (3, 4)] {
                let mut f = [-1; SLOTS];
                f[..3].copy_from_slice(&[0, n, 0]);
                f[8] = stop;
                let count = n.min(stop);
                let tag = if stop < n { SIDE_UNIT } else { 0 };
                assert_eq!(code.run(&mut f), tag + count);
                assert_eq!(f[0], count);
                assert_eq!(f[2], count * 35 + if tag != 0 { 26 } else { 0 });
                assert_eq!(f[3..7], if n == 0 { [-1; 4] } else { [5, 6, 7, 8] });
                assert_eq!(f[7], if count > 0 { 9 } else { -1 });
            }
        }
    }

    #[test]
    fn graph_reuses_a_hole_inside_a_linear_interval() {
        use Op::{Add, Branch, Set, Step};
        let mut ops = vec![Branch {
            a: 0,
            b: 1,
            lt: false,
            target: Target::Done,
        }];
        // Five frequently read loop-carried slots. Slot 5 dies before 6
        // becomes live and is redefined after its last use.
        for s in 0..5 {
            ops.extend([Add(2, 2, s); 6]);
        }
        ops.extend([Set(5, 3), Add(2, 2, 5), Set(6, 4)]);
        ops.extend([Add(2, 2, 6); 4]);
        ops.extend([Set(5, 7), Add(2, 2, 5), Step(0, 0, 1)]);
        let plan = Plan::freeze((0..7).collect(), Box::default(), ops.into_boxed_slice()).unwrap();
        let linear = allocate::linear(&plan);
        let colored = allocate::color(&plan);
        assert!(colored.regs[5].is_some());
        assert_eq!(colored.regs[5], colored.regs[6]);
        assert!(colored.memory_ops < linear.memory_ops);
        assert!(recolor(&plan, colored.memory_ops, |_| true).is_none());
        for code in versions(&plan) {
            let mut frame = [0; SLOTS];
            frame[1] = 1;
            assert_eq!(code.run(&mut frame), 1);
            assert_eq!(frame[..7], [1, 1, 6 * 64 + 3 + 16 + 7, 0, 0, 7, 4]);
        }
    }

    #[test]
    fn every_slot_width_and_aliased_arithmetic() {
        use Op::{Add, Branch, Mov, Step, Sub};
        for width in 7..=SLOTS {
            let mut ops = vec![Branch {
                a: 0,
                b: 1,
                lt: false,
                target: Target::Done,
            }];
            // Keep independent values live across the loop. Exercise the
            // largest displacement and both directions of memory operands.
            for s in 2..width {
                ops.push(Step(s, s, 1));
            }
            let d = width - 1;
            ops.extend([
                Sub(d, d - 1, d),
                Add(d, d - 2, d),
                Mov(d - 1, d),
                Step(0, 0, 1),
            ]);
            let plan =
                Plan::freeze((0..width).collect(), Box::default(), ops.into_boxed_slice()).unwrap();
            let input: Frame = std::array::from_fn(|s| if s == 1 { 17 } else { s as i32 });
            let mut expected = input;
            for _ in 0..17 {
                for value in &mut expected[2..width] {
                    *value += 1;
                }
                expected[d] = expected[d - 1] - expected[d] + expected[d - 2];
                expected[d - 1] = expected[d];
                expected[0] += 1;
            }
            for code in versions(&plan) {
                let mut frame = input;
                assert_eq!(code.run(&mut frame), 17);
                assert_eq!(frame, expected, "width {width}");
            }
        }
    }
}
