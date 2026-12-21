//! Lower either a recorded path or a complete loop CFG from the same static map.
use super::Recording;
use super::structure_map::{Action, Input, Operation, ValueOrigin};

pub(super) const SLOTS: usize = 32;
pub(super) const LIMIT: i32 = 65_536;
pub(super) const MAX_OPS: usize = 64;
pub(super) type Frame = [i32; SLOTS];

/// Low 17 bits carry completed backedges, including the poll limit. A nonzero
/// tag identifies a side exit after the current body's iteration check.
pub(super) const SIDE_UNIT: i32 = 1 << 17;

#[derive(Clone, Copy, Debug)]
pub(super) enum Target {
    Done,
    Local(usize),
    Side(usize),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Op {
    Set(usize, i32),
    Mov(usize, usize),
    Step(usize, usize, i32),
    Add(usize, usize, usize),
    Sub(usize, usize, usize),
    /// Signed comparison. Jump on less-than if lt is true, otherwise on >=.
    Branch {
        a: usize,
        b: usize,
        lt: bool,
        target: Target,
    },
    Jump(usize),
}

impl Op {
    pub(super) fn label(self) -> Option<usize> {
        match self {
            Self::Branch {
                target: Target::Local(i),
                ..
            }
            | Self::Jump(i) => Some(i),
            _ => None,
        }
    }
}

pub(super) struct Plan {
    /// Validated local join targets and write set, indexed in the lowered
    /// region (after trace selection). Shared by all three code generators.
    pub joins: u128,
    pub writes: u32,
    pub regs: Box<[usize]>,
    pub ops: Box<[Op]>,
    /// Alternate interpreter PCs. Every slot is materialized on every exit.
    pub exits: Box<[u32]>,
}

impl Plan {
    pub(super) fn read(
        map: Input<'_>,
        register_count: u32,
        trace: Option<&Recording>,
    ) -> Option<Self> {
        let site = &map;
        let facts = map.instructions;
        let (last, body) = facts.split_last()?;
        if last.action != Action::Jump(site.head) || body.len() > MAX_OPS + 1 {
            return None;
        }
        let mut regs = Vec::with_capacity(6);
        let mut slot = |reg: u32| {
            if reg >= register_count {
                return None;
            }
            let r = reg as usize;
            if let Some(i) = regs.iter().position(|&x| x == r) {
                return Some(i);
            }
            if regs.len() == SLOTS {
                return None;
            }
            regs.push(r);
            Some(regs.len() - 1)
        };
        let mut ops = Vec::with_capacity(body.len());
        let mut exits = Vec::new();
        let (mut test, mut counted) = (false, false);
        let mut index = 0;
        let mut visited = 0;
        while index < body.len() {
            let f = &facts[index];
            let fallthrough = facts[index + 1].pc;
            let observed = if let Some(rec) = trace {
                let &(pc, next) = rec.path.get(visited)?;
                if pc != f.pc {
                    return None;
                }
                Some(next)
            } else {
                None
            };
            visited += 1;
            let mut successor = fallthrough;
            // Region code emits one op per instruction except Count, which
            // precedes every internal branch. Only forward edges are legal.
            let destination = |pc: u32| {
                if pc <= f.pc || pc > site.tail {
                    return None;
                }
                facts.binary_search_by_key(&pc, |f| f.pc).ok()
            };
            match f.action {
                Action::Define(v) => {
                    let value = map.value(v)?;
                    let dst = slot(value.register)?;
                    ops.push(match value.origin {
                        ValueOrigin::Integer(x) => Op::Set(dst, x),
                        ValueOrigin::Move(src) => Op::Mov(dst, slot(src.register)?),
                        _ => return None,
                    });
                }
                Action::Compute(s) => {
                    let op = map.operation_site(s)?;
                    let lhs = slot(op.lhs.register)?;
                    let rhs = op.rhs.map(|r| r.register);
                    let dst = || Some(map.value(op.output?)?.register);
                    ops.push(match op.kind {
                        Operation::Inc => Op::Step(slot(dst()?)?, lhs, 1),
                        Operation::Dec => Op::Step(slot(dst()?)?, lhs, -1),
                        Operation::Add => Op::Add(slot(dst()?)?, lhs, slot(rhs?)?),
                        Operation::Sub => Op::Sub(slot(dst()?)?, lhs, slot(rhs?)?),
                        kind => {
                            let rhs = slot(rhs?)?;
                            let (a, b, mut lt, pc) = match kind {
                                Operation::JumpUnlessLess(pc) => (lhs, rhs, false, pc),
                                Operation::JumpUnlessGreater(pc) => (rhs, lhs, false, pc),
                                Operation::JumpUnlessLessEqual(pc) => (rhs, lhs, true, pc),
                                Operation::JumpUnlessGreaterEqual(pc) => (lhs, rhs, true, pc),
                                _ => return None,
                            };
                            let target = if !test && pc == site.end {
                                test = true;
                                Target::Done
                            } else if counted {
                                let branch_index = destination(pc)?;
                                if let Some(next) = observed {
                                    // The recorded arm falls through in native code.
                                    // Invert the comparison if Boa took the jump.
                                    let alternate = if next == pc {
                                        lt = !lt;
                                        fallthrough
                                    } else if next == fallthrough {
                                        pc
                                    } else {
                                        return None;
                                    };
                                    successor = next;
                                    exits.push(alternate);
                                    Target::Side(exits.len() - 1)
                                } else {
                                    Target::Local(branch_index - 1)
                                }
                            } else {
                                return None;
                            };
                            Op::Branch { a, b, lt, target }
                        }
                    });
                }
                Action::Count if test && !counted => counted = true,
                Action::Jump(pc) if counted => {
                    let branch_index = destination(pc)?;
                    if trace.is_some() {
                        successor = pc;
                    } else {
                        ops.push(Op::Jump(branch_index - 1));
                    }
                }
                _ => return None,
            }
            if observed.is_some_and(|next| next != successor) {
                return None;
            }
            index = if successor == fallthrough {
                index + 1
            } else {
                destination(successor)?
            };
        }
        if !counted || trace.is_some_and(|r| r.path.len() != visited || exits.is_empty()) {
            return None;
        }
        Self::freeze(
            regs.into_boxed_slice(),
            exits.into_boxed_slice(),
            ops.into_boxed_slice(),
        )
    }

    pub(super) fn freeze(regs: Box<[usize]>, exits: Box<[u32]>, ops: Box<[Op]>) -> Option<Self> {
        if ops.len() > MAX_OPS || regs.len() > SLOTS {
            return None;
        }
        // A region may have joins but cannot start an unreachable basic block.
        let mut joins = 0u128;
        let mut writes = 0u32;
        for (i, op) in ops.iter().enumerate() {
            if i > 0 && matches!(ops[i - 1], Op::Jump(_)) && joins & (1 << i) == 0 {
                return None;
            }
            if let Some(t) = op.label() {
                if t <= i || t > ops.len() {
                    return None;
                }
                joins |= 1 << t;
            }
            match *op {
                Op::Set(d, _)
                | Op::Mov(d, _)
                | Op::Step(d, ..)
                | Op::Add(d, ..)
                | Op::Sub(d, ..) => writes |= 1 << d,
                _ => {}
            }
        }
        Some(Self {
            joins,
            writes,
            regs,
            ops,
            exits,
        })
    }
}
