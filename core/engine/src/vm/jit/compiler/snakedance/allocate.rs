//! Loop-local allocation. One location per VM slot keeps all join edges
//! move-free. Only the second pass builds the interference graph.
use super::{Op, Plan, R, SLOTS};

type Mask = u32;
const _: () = assert!(SLOTS <= Mask::BITS as usize);

fn slots(mut mask: Mask) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(i)
    })
}

pub(super) struct Allocation {
    pub regs: [Option<u8>; SLOTS],
    pub entry: Mask,
    pub shared: Mask,
    pub memory_ops: u16,
}

#[derive(Clone, Copy, Default)]
struct Usage {
    reads: u16,
    writes: u16,
}

impl Usage {
    fn total(self) -> u16 {
        self.reads + self.writes
    }
}

struct Analysis {
    occupied: [Mask; super::MAX_OPS],
    live_in: Mask,
    usage: [Usage; SLOTS],
}

impl Analysis {
    fn new(plan: &Plan) -> Self {
        let mut usage = [Usage::default(); SLOTS];
        let mut occupied = [0; super::MAX_OPS];
        let mut live = [0; super::MAX_OPS + 1];
        let n = plan.ops.len();
        // All internal edges are forward. One reverse pass computes A in
        // F(X) = A | (B & X), the loop header transfer for a live-out X.
        // F(A) = A, so a second pass with A at the backedge is sufficient.
        for pass in 0..2 {
            live[n] = live[0];
            for (i, &op) in plan.ops.iter().enumerate().rev() {
                let mut out = live[i + 1];
                let mut uses = 0;
                let mut read = |s: usize| {
                    uses |= 1 << s;
                    if pass == 0 {
                        usage[s].reads += 1;
                    }
                };
                let dst = match op {
                    Op::Set(d, _) => Some(d),
                    Op::Mov(d, s) | Op::Step(d, s, _) => {
                        read(s);
                        Some(d)
                    }
                    Op::Add(d, a, b) | Op::Sub(d, a, b) => {
                        read(a);
                        read(b);
                        Some(d)
                    }
                    Op::Branch { a, b, .. } => {
                        read(a);
                        read(b);
                        if let Some(t) = op.label() {
                            out |= live[t];
                        }
                        None
                    }
                    Op::Jump(t) => {
                        out = live[t];
                        None
                    }
                };
                let def = dst.map_or(0, |d| {
                    if pass == 0 {
                        usage[d].writes += 1;
                    }
                    1 << d
                });
                live[i] = uses | (out & !def);
                // Even a dead write clobbers its destination. Include both
                // operands so a two-address instruction can consume the RHS.
                occupied[i] = live[i] | def;
            }
        }
        debug_assert_eq!(live[0], live[n]);
        Self {
            occupied,
            live_in: live[0],
            usage,
        }
    }

    fn finish(&self, regs: [Option<u8>; SLOTS], n: usize) -> Allocation {
        let mut owners = [0u32; 16];
        for (s, &r) in regs[..n].iter().enumerate() {
            if let Some(r) = r {
                owners[r as usize] |= 1 << s;
            }
        }
        let mut shared = 0;
        for mask in owners {
            if mask.count_ones() > 1 {
                shared |= mask;
            }
            debug_assert!(self.occupied.iter().all(|&m| (m & mask).count_ones() <= 1));
        }
        let mut memory_ops = 0;
        for (s, r) in regs[..n].iter().enumerate() {
            if r.is_none() {
                memory_ops += self.usage[s].total();
            } else if shared & (1 << s) != 0 {
                memory_ops += self.usage[s].writes;
            }
        }
        // Load private registers even if the loop overwrites them. An early
        // guard may exit before that write. Shared slots always write through.
        Allocation {
            regs,
            entry: !shared | self.live_in,
            shared,
            memory_ops,
        }
    }
}

pub(super) fn linear(plan: &Plan) -> Allocation {
    let n = plan.regs.len();
    let mut regs = [None; SLOTS];
    if n <= R.len() {
        // Degenerate scan with enough colors for every interval.
        for (s, r) in regs[..n].iter_mut().enumerate() {
            *r = Some(R[s]);
        }
        return Allocation {
            regs,
            entry: Mask::MAX,
            shared: 0,
            memory_ops: 0,
        };
    }
    let a = Analysis::new(plan);
    let mut last = [0; SLOTS];
    let mut seen = 0;
    for (i, &m) in a.occupied.iter().enumerate().rev() {
        for s in slots(m & !seen) {
            last[s] = i;
        }
        seen |= m;
    }
    let mut active: [Option<usize>; R.len()] = [None; R.len()];
    seen = 0;
    for (i, &m) in a.occupied.iter().enumerate() {
        for s in slots(m & !seen) {
            let color = if let Some(k) = active.iter().position(Option::is_none) {
                k
            } else if let Some(k) = active
                .iter()
                .position(|slot| slot.is_some_and(|old| last[old] < i))
            {
                k
            } else {
                let Some((k, old)) = active
                    .iter()
                    .enumerate()
                    .filter_map(|(color, slot)| slot.map(|old| (color, old)))
                    .max_by_key(|&(_, old)| last[old])
                else {
                    continue;
                };
                if last[old] <= last[s] {
                    continue;
                }
                // Allocation precedes emission, so eviction can spill the
                // entire old interval without inserting a transfer here.
                regs[old] = None;
                k
            };
            active[color] = Some(s);
            regs[s] = Some(R[color]);
        }
        seen |= m;
    }
    a.finish(regs, n)
}

pub(super) fn color(plan: &Plan) -> Allocation {
    let n = plan.regs.len();
    let a = Analysis::new(plan);
    let mut edges = [0; SLOTS];
    for &m in &a.occupied {
        for s in slots(m) {
            edges[s] |= m & !(1 << s);
        }
    }
    let mut order = std::array::from_fn::<_, SLOTS, _>(|i| i);
    order[..n]
        .sort_unstable_by_key(|&s| std::cmp::Reverse((a.usage[s].total(), edges[s].count_ones())));
    let mut regs = [None; SLOTS];
    let mut members = [0u32; R.len()];
    for &s in &order[..n] {
        // Greedy weighted coloring. Sharing a color also makes the first
        // owner write through. Charge that cost before accepting a move.
        let mut best = None;
        let mut cost = a.usage[s].total();
        for (k, &mask) in members.iter().enumerate() {
            if mask & edges[s] != 0 {
                continue;
            }
            let extra = match mask.count_ones() {
                0 => 0,
                1 => a.usage[s].writes + a.usage[mask.trailing_zeros() as usize].writes,
                _ => a.usage[s].writes,
            };
            if extra < cost {
                best = Some(k);
                cost = extra;
            }
        }
        if let Some(k) = best {
            members[k] |= 1 << s;
            regs[s] = Some(R[k]);
        }
    }
    a.finish(regs, n)
}

impl Allocation {
    fn accesses(&self, op: Op) -> i16 {
        let read = |s: usize| i16::from(self.regs[s].is_none());
        let write = |s: usize| i16::from(self.regs[s].is_none() || self.shared & (1 << s) != 0);
        match op {
            Op::Set(d, _) => write(d),
            Op::Mov(d, s) | Op::Step(d, s, _) => read(s) + write(d),
            Op::Add(d, a, b) | Op::Sub(d, a, b) => read(a) + read(b) + write(d),
            Op::Branch { a, b, .. } => read(a) + read(b),
            Op::Jump(_) => 0,
        }
    }
}

/// Worst saving on a complete path to the backedge. All internal edges
/// point forward, so one reverse pass includes shared tails exactly once.
pub(super) fn minimum_savings(plan: &Plan, old: &Allocation, new: &Allocation) -> u16 {
    let mut gain = [0i16; super::MAX_OPS + 1];
    for (i, &op) in plan.ops.iter().enumerate().rev() {
        let suffix = match op {
            Op::Jump(t) => gain[t],
            _ => op.label().map_or(gain[i + 1], |t| gain[i + 1].min(gain[t])),
        };
        gain[i] = suffix + old.accesses(op) - new.accesses(op);
    }
    gain[0].max(0) as u16
}

#[test]
fn mutually_exclusive_savings_are_never_added_together() {
    use super::Target;
    let plan = Plan::freeze(
        (0..8).collect(),
        Box::default(),
        Box::new([
            Op::Branch {
                a: 0,
                b: 1,
                lt: false,
                target: Target::Local(3),
            },
            Op::Step(6, 6, 1),
            Op::Jump(4),
            Op::Step(7, 7, 1),
            Op::Step(0, 0, 1),
        ]),
    )
    .unwrap();
    let mut old = Allocation {
        regs: [None; SLOTS],
        entry: 0,
        shared: 0,
        memory_ops: 4,
    };
    let mut new = Allocation {
        regs: [None; SLOTS],
        entry: 0,
        shared: 0,
        memory_ops: 0,
    };
    new.regs[6] = Some(R[0]);
    assert_eq!(minimum_savings(&plan, &old, &new), 0);
    new.regs[7] = Some(R[1]);
    assert_eq!(minimum_savings(&plan, &old, &new), 2);
    old.regs[7] = Some(R[1]);
    new.regs[7] = None;
    assert_eq!(minimum_savings(&plan, &old, &new), 0);
}
