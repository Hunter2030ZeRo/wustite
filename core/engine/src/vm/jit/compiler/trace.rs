//! Lower an observed sequence of bytecode PCs to a side-effect-free native
//! transaction. No VM state is written until all type and branch guards pass.
use super::{
    linear::{self, LANES, Op},
    x64::{Image, Page, Writer},
};
use crate::{
    Context, JsValue,
    vm::{
        CodeBlock,
        jit::structure_map::{Action, Operation as O, ValueOrigin as V, local::Decoded},
    },
};

struct Guard {
    lhs: u8,
    rhs: u8,
    miss: u8,
}

#[derive(Default)]
struct Plan {
    inputs: Vec<(u32, u8)>,
    writes: Vec<(u32, u8)>,
    ops: Vec<Op>,
    guards: Vec<Guard>,
}

impl Plan {
    fn read(&mut self, reg: u32) -> u8 {
        if let Some(&(_, lane)) = self.writes.iter().find(|&&(r, _)| r == reg) {
            return lane;
        }
        if let Some(index) = self.inputs.iter().position(|&(r, _)| r == reg) {
            return self.inputs[index].1;
        }
        let lane = self.push(Op::Load(self.inputs.len()));
        self.inputs.push((reg, lane));
        lane
    }

    fn push(&mut self, op: Op) -> u8 {
        let lane = self.ops.len() as u8;
        self.ops.push(op);
        lane
    }

    fn write(&mut self, reg: u32, lane: u8) {
        if let Some(pair) = self.writes.iter_mut().find(|(r, _)| *r == reg) {
            pair.1 = lane;
        } else {
            self.writes.push((reg, lane));
        }
    }

    fn lower(block: &CodeBlock, pcs: &[u32], end: u32) -> Option<(Self, usize, u32)> {
        let local;
        let full = block.structure_map.full();
        let map = if let Some(full) = full {
            full.whole()
        } else {
            local = Decoded::path(block, pcs, end);
            local.view()
        };
        let mut plan = Self::default();
        let mut arithmetic = 0;
        for (i, &pc) in pcs.iter().enumerate() {
            // Leave room for two new inputs and one result. Long paths
            // continue at the first bytecode not included in this image.
            if plan.ops.len() > LANES - 3 {
                return (arithmetic > 0 && arithmetic + plan.guards.len() >= 2)
                    .then_some((plan, i, pc));
            }
            let next = pcs.get(i + 1).copied().unwrap_or(end);
            let fallthrough = block.bytecode.next_instruction(pc as usize).1 as u32;
            let fact = if let Some(full) = full {
                full.instruction_fact(pc)?
            } else {
                &map.instructions[i]
            };
            let (dst, lane) = match fact.action {
                Action::Define(id) => {
                    let def = map.value(id)?;
                    let lane = match def.origin {
                        V::Move(src) => plan.read(src.register),
                        V::Integer(x) => plan.push(Op::Literal(f64::from(x).to_bits())),
                        V::NumberBits(bits) => plan.push(Op::Literal(bits)),
                        _ => return None,
                    };
                    (def.register, lane)
                }
                Action::Compute(id) => {
                    let op = map.operation_site(id)?;
                    let lhs = plan.read(op.lhs.register);
                    let rhs = plan.read(op.rhs?.register);
                    let kind = match op.kind {
                        O::Add => 0x58,
                        O::Sub => 0x5c,
                        O::Mul => 0x59,
                        O::Div => 0x5e,
                        branch => {
                            // Use above/above-or-equal: unordered is false
                            // for all four JS numeric relational predicates.
                            let (target, lhs, rhs, inclusive) = match branch {
                                O::JumpUnlessLess(t) => (t, rhs, lhs, false),
                                O::JumpUnlessLessEqual(t) => (t, rhs, lhs, true),
                                O::JumpUnlessGreater(t) => (t, lhs, rhs, false),
                                O::JumpUnlessGreaterEqual(t) => (t, lhs, rhs, true),
                                _ => return None,
                            };
                            if next != fallthrough && next != target {
                                return None;
                            }
                            if target != fallthrough {
                                let miss = match (inclusive, next == target) {
                                    (false, false) => 0x86,
                                    (true, false) => 0x82,
                                    (false, true) => 0x87,
                                    (true, true) => 0x83,
                                };
                                plan.guards.push(Guard { lhs, rhs, miss });
                            }
                            continue;
                        }
                    };
                    arithmetic += 1;
                    (
                        map.value(op.output?)?.register,
                        plan.push(Op::Binary(kind, lhs, rhs)),
                    )
                }
                _ => return None,
            };
            if next != fallthrough {
                return None;
            }
            plan.write(dst, lane);
        }
        (arithmetic > 0 && arithmetic + plan.guards.len() >= 2 && plan.ops.len() <= LANES)
            .then_some((plan, pcs.len(), end))
    }

    fn emit(&self, tier: usize) -> Image {
        let mut w = Writer::new(vec![0xf3, 0x0f, 0x1e, 0xfa]);
        let names = linear::emit(&mut w, &self.ops, tier, 0);
        let mut exits = Vec::new();
        for g in &self.guards {
            w.xmm(0x66, 0x2e, names[g.lhs as usize], names[g.rhs as usize]);
            exits.push(w.jcc(g.miss));
        }
        for &(_, lane) in &self.writes {
            w.scalar(0x11, names[lane as usize], 8 * usize::from(lane));
        }
        w.0.extend([0xb8, 1, 0, 0, 0, 0xc3]);
        if !exits.is_empty() {
            for site in exits {
                w.bind(site, w.0.len());
            }
            w.0.extend([0x31, 0xc0, 0xc3]);
        }
        w.finish()
    }
}

pub(in crate::vm::jit) struct Trace {
    plan: Plan,
    page: Page,
    end: u32,
    pub(in crate::vm::jit) len: usize,
    pub(in crate::vm::jit) tier: usize,
    hits: u32,
}

pub(in crate::vm::jit) enum Outcome {
    Hit(u32),
    Branch,
    Type,
}

impl Trace {
    pub(in crate::vm::jit) fn compile(
        ctx: &Context,
        pcs: &[u32],
        end: u32,
        tier: usize,
    ) -> Option<Self> {
        let block = &ctx.vm.frame().code_block;
        let (plan, len, end) = Plan::lower(block, pcs, end)?;
        // Avoid installing numeric traces for string concatenations.
        for &(reg, _) in &plan.inputs {
            if !plan.writes.iter().any(|&(r, _)| r == reg) {
                ctx.vm.get_register(reg as usize).as_number()?;
            }
        }
        let page = plan.emit(tier).install()?;
        Some(Self {
            plan,
            page,
            end,
            len,
            tier,
            hits: 0,
        })
    }

    pub(in crate::vm::jit) fn run(&mut self, regs: &mut [JsValue]) -> Outcome {
        let mut values = [0.; LANES];
        for (slot, &(reg, _)) in values.iter_mut().zip(&self.plan.inputs) {
            let Some(x) = regs[reg as usize].as_number() else {
                return Outcome::Type;
            };
            *slot = x;
        }
        // SAFETY: the live RX page takes this private LANES-element f64
        // array via SysV RDI. Every input and output index is below
        // ops.len() <= LANES. No VM pointers escape into generated code.
        let ok = unsafe {
            std::mem::transmute::<*const u8, unsafe extern "C" fn(*mut f64) -> u32>(
                self.page.as_ptr(),
            )(values.as_mut_ptr())
        };
        if ok == 0 {
            return Outcome::Branch;
        }
        for &(reg, lane) in &self.plan.writes {
            regs[reg as usize] = values[lane as usize].into();
        }
        self.hits = self.hits.saturating_add(1);
        Outcome::Hit(self.end)
    }

    pub(in crate::vm::jit) fn promote(&mut self) -> bool {
        if cfg!(feature = "jit-number-bench") {
            return false;
        }
        let tier = match self.hits {
            256 if cfg!(feature = "jit-graviton") => 1,
            4096 if cfg!(feature = "jit-inferno") => 2,
            _ => return false,
        };
        // Pay for an RX mapping only when eliminating redundant definitions.
        let image = self.plan.emit(tier);
        if image.0.len() < self.page.len()
            && let Some(page) = image.install()
        {
            self.page = page;
            self.tier = tier;
            return true;
        }
        false
    }
}
