//! Integer instruction selection for both Inferno loop forms.
//! The hottest operands stay in GPRs. XMM registers are a second bank
//! for cold i32s, so up to 21 slots need no in-loop frame traffic.
use super::{Image, LIMIT, MAX_OPS, Op, Plan, R, SIDE_UNIT, SLOTS, Target, Writer};

pub(super) struct Bank {
    pub(super) gpr: [Option<u8>; SLOTS],
    xmm: [Option<u8>; SLOTS],
    slots: usize,
}

impl Bank {
    pub(super) fn new(plan: &Plan) -> Self {
        let slots = plan.regs.len();
        let mut bank = Self {
            gpr: [None; SLOTS],
            xmm: [None; SLOTS],
            slots,
        };
        // EAX is the output scratch. Reserve R11D for an XMM RHS only
        // under pressure. Counted loops with <= 5 slots use it as trip count.
        let n = if slots > R.len() { R.len() - 1 } else { slots };
        let mut order = std::array::from_fn::<_, SLOTS, _>(|s| s);
        let mut weight = [0u16; SLOTS];
        for &op in &plan.ops {
            match op {
                Op::Add(d, a, b) | Op::Sub(d, a, b) => {
                    weight[a] += 2;
                    weight[b] += 2;
                    weight[d] += if d == a || d == b { 4 } else { 1 };
                }
                Op::Step(d, a, _) | Op::Mov(d, a) => {
                    weight[a] += 1;
                    weight[d] += if d == a { 4 } else { 1 };
                }
                Op::Branch { a, b, .. } => {
                    weight[a] += 3;
                    weight[b] += 3;
                }
                Op::Set(d, _) => weight[d] += 1,
                Op::Jump(_) => {}
            }
        }
        order[..slots].sort_unstable_by_key(|&s| (std::cmp::Reverse(weight[s]), s));
        for (&s, r) in order[..n].iter().zip(R) {
            bank.gpr[s] = Some(r);
        }
        for (&s, r) in order[n..slots].iter().zip(0..16) {
            bank.xmm[s] = Some(r);
        }
        bank
    }

    pub(super) fn enter(&self, w: &mut Writer) {
        w.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0x31, 0xc9]);
        for s in 0..self.slots {
            if let Some(r) = self.gpr[s] {
                w.mem(0x8b, r, s);
            } else if let Some(x) = self.xmm[s] {
                w.mem(0x8b, 0, s);
                w.xmm(0x66, 0x6e, x, 0);
            }
        }
    }

    pub(super) fn commit(&self, w: &mut Writer, plan: &Plan) {
        for s in 0..self.slots {
            if plan.writes & (1 << s) == 0 {
                continue;
            }
            if let Some(r) = self.gpr[s] {
                w.mem(0x89, r, s);
            } else if let Some(x) = self.xmm[s] {
                w.xmm(0x66, 0x7e, x, 0);
                w.mem(0x89, 0, s);
            }
        }
        w.mov(0, 1);
        w.0.push(0xc3);
    }

    fn get(&self, w: &mut Writer, r: u8, s: usize) {
        if let Some(reg) = self.gpr[s] {
            w.mov(r, reg);
        } else if let Some(x) = self.xmm[s] {
            w.xmm(0x66, 0x7e, x, r);
        } else {
            w.mem(0x8b, r, s);
        }
    }

    fn rhs(&self, w: &mut Writer, op: u8, d: u8, s: usize) {
        if let Some(reg) = self.gpr[s] {
            w.rr(op, d, reg);
        } else if let Some(x) = self.xmm[s] {
            w.xmm(0x66, 0x7e, x, 11);
            w.rr(op, d, 11);
        } else {
            w.mem(op | 2, d, s);
        }
    }

    pub(super) fn select(&self, w: &mut Writer, op: Op, traps: &mut Vec<usize>) {
        let d = super::destination(op).expect("data operation");
        let home = self.gpr[d].unwrap_or(0);
        let out = match op {
            Op::Mov(_, s) => {
                if let (Some(to), Some(from)) = (self.xmm[d], self.xmm[s]) {
                    w.copy_number(to, from);
                    return;
                }
                self.get(w, home, s);
                home
            }
            Op::Set(_, k) => {
                w.rex(0, home);
                w.0.push(0xb8 + (home & 7));
                w.0.extend(k.to_le_bytes());
                home
            }
            Op::Step(_, s, k) => {
                self.get(w, home, s);
                w.rex(0, home);
                match k {
                    1 | -1 => {
                        w.0.extend([0xff, (if k == 1 { 0xc0 } else { 0xc8 }) | (home & 7)]);
                    }
                    -128..=127 => w.0.extend([0x83, 0xc0 | (home & 7), k as u8]),
                    _ => {
                        w.0.extend([0x81, 0xc0 | (home & 7)]);
                        w.0.extend(k.to_le_bytes());
                    }
                }
                traps.push(w.jcc(0x80));
                home
            }
            Op::Add(_, a, b) | Op::Sub(_, a, b) => {
                let add = matches!(op, Op::Add(..));
                let (lhs, rhs) = if add && d == b { (b, a) } else { (a, b) };
                let out = if d == rhs && d != lhs { 0 } else { home };
                self.get(w, out, lhs);
                self.rhs(w, if add { 0x01 } else { 0x29 }, out, rhs);
                traps.push(w.jcc(0x80));
                out
            }
            _ => unreachable!(),
        };
        if let Some(r) = self.gpr[d] {
            w.mov(r, out);
        } else if let Some(x) = self.xmm[d] {
            w.xmm(0x66, 0x6e, x, out);
        } else {
            w.mem(0x89, out, d);
        }
    }
}

pub(super) fn region(plan: &Plan) -> Image {
    const _: () = assert!(LIMIT % 2 == 0);
    let bank = Bank::new(plan);
    let mut w = Writer::default();
    let mut exits = Vec::new();
    let mut traps = Vec::new();
    bank.enter(&mut w);
    let head = w.0.len();
    // Peel two copies of short regions into one polling group. Keep
    // guards, side exits and ECX exact in *each* copy, including diamonds.
    let copies = if plan.ops.len() <= 16 { 2 } else { 1 };
    for _ in 0..copies {
        let mut labels = [0; MAX_OPS + 1];
        let mut local = Vec::new();
        for (i, &op) in plan.ops.iter().enumerate() {
            labels[i] = w.0.len();
            match op {
                Op::Jump(t) => local.push((w.jump(), t)),
                Op::Branch { a, b, lt, target } => {
                    let r = bank.gpr[a].unwrap_or(0);
                    bank.get(&mut w, r, a);
                    bank.rhs(&mut w, 0x39, r, b);
                    let at = w.jcc(if lt { 0x8c } else { 0x8d });
                    match target {
                        Target::Local(t) => local.push((at, t)),
                        Target::Done => exits.push((at, None)),
                        Target::Side(id) => exits.push((at, Some(id))),
                    }
                }
                _ => bank.select(&mut w, op, &mut traps),
            }
        }
        labels[plan.ops.len()] = w.0.len();
        for (at, t) in local {
            w.bind(at, labels[t]);
        }
        w.0.extend([0xff, 0xc1]);
    }
    w.0.extend([0x81, 0xf9]);
    w.0.extend(LIMIT.to_le_bytes());
    let again = w.jcc(0x85);
    w.bind(again, head);
    let done = w.0.len();
    bank.commit(&mut w, plan);
    for (at, side) in exits {
        if let Some(id) = side {
            w.bind(at, w.0.len());
            w.0.extend([0x81, 0xc9]);
            w.0.extend(((id as i32 + 1) * SIDE_UNIT).to_le_bytes());
            let j = w.jump();
            w.bind(j, done);
        } else {
            w.bind(at, done);
        }
    }
    w.trapping_image(traps)
}
