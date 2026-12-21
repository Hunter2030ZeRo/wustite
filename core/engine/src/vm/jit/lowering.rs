//! Lower immutable facts directly, without decoding bytecode at OSR entry.
use super::structure_map::{Action, Operation, RegionId, StructureMap, ValueOrigin};

pub(super) const SLOTS: usize = 6;
pub(super) const LIMIT: i32 = 65_536;
pub(super) type Frame = [i32; SLOTS];

#[derive(Clone, Copy, Debug)]
pub(super) enum Op {
    Set(usize, i32),
    Mov(usize, usize),
    Step(usize, usize, i32),
    Add(usize, usize, usize),
    Sub(usize, usize, usize),
    ExitGe(usize, usize),
}

pub(super) struct Plan {
    pub regs: Box<[usize]>,
    pub ops: Box<[Op]>,
}

impl Plan {
    pub(super) fn read(map: &StructureMap, id: RegionId, register_count: u32) -> Option<Self> {
        let site = map.loop_regions().get(id.0 as usize)?;
        let (last, body) = map.region_instructions(id)?.split_last()?;
        if last.action != Action::Jump(site.head) || site.summary.barriers != 0 {
            return None;
        }
        let mut regs = Vec::with_capacity(SLOTS);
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
        let mut ops = Vec::with_capacity(body.len().min(64));
        let (mut test, mut counted) = (false, false);
        for f in body {
            if ops.len() >= 64 {
                return None;
            }
            ops.push(match f.action {
                Action::Define(v) => {
                    let value = map.value(v)?;
                    let dst = slot(value.register)?;
                    match value.origin {
                        ValueOrigin::Integer(x) => Op::Set(dst, x),
                        ValueOrigin::Move(src) => Op::Mov(dst, slot(src.register)?),
                        _ => return None,
                    }
                }
                Action::Compute(s) => {
                    let op = map.operation_site(s)?;
                    let lhs = slot(op.lhs.register)?;
                    let rhs = op.rhs.map(|r| r.register);
                    let dst = || Some(map.value(op.output?)?.register);
                    match op.kind {
                        Operation::Inc => Op::Step(slot(dst()?)?, lhs, 1),
                        Operation::Dec => Op::Step(slot(dst()?)?, lhs, -1),
                        Operation::Add => Op::Add(slot(dst()?)?, lhs, slot(rhs?)?),
                        Operation::Sub => Op::Sub(slot(dst()?)?, lhs, slot(rhs?)?),
                        Operation::JumpUnlessLess(target) if !test && target == site.end => {
                            test = true;
                            Op::ExitGe(lhs, slot(rhs?)?)
                        }
                        _ => return None,
                    }
                }
                Action::Count if test && !counted => {
                    counted = true;
                    continue;
                }
                _ => return None,
            });
        }
        if !counted {
            return None;
        }
        Some(Self {
            regs: regs.into_boxed_slice(),
            ops: ops.into_boxed_slice(),
        })
    }
}
