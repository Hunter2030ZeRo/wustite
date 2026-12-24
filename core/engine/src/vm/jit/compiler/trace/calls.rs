//! A hot ordinary `Call` followed by `PopIntoRegister`. Compile a pure return
//! path together with its caller's arithmetic. A miss leaves the entire
//! calling convention on the stack for the ordinary Call handler.
use super::{Action, CodeBlock, Context, Decoded, LANES, O, Outcome, Plan, Source, Trace};
use crate::{
    builtins::function::OrdinaryFunction,
    vm::{
        Instruction, Opcode,
        jit::structure_map::{Input, Maps},
    },
};
use std::rc::Rc;

pub(in crate::vm::jit) struct Call {
    target: Rc<Maps>,
    arity: usize,
    arms: Vec<Trace>,
    preferred: usize,
}

// Only the standard return sequence is safe to erase. Reject loops,
// nested calls, exception handlers and reads of uninitialized registers.
fn return_path(map: Input<'_>, taken: bool) -> Option<(Vec<u32>, u32, u32)> {
    let mut pcs = Vec::new();
    let mut i = 0;
    let mut branch = false;
    loop {
        let fact = map.instructions.get(i)?;
        match fact.action {
            Action::Push(src) => {
                let tail = map.instructions.get(i + 1..i + 5)?;
                let Action::Pop(r) = tail[0].action else {
                    return None;
                };
                if !matches!(tail[1].action,Action::Result(v) if v==r)
                    || !matches!(tail[2].action, Action::CheckReturn)
                    || !matches!(tail[3].action, Action::Return)
                    || pcs.is_empty()
                    || (taken && !branch)
                {
                    return None;
                }
                return Some((pcs, fact.pc, src));
            }
            Action::Define(_) => {}
            Action::Compute(id) => {
                if let O::JumpUnlessLess(t)
                | O::JumpUnlessLessEqual(t)
                | O::JumpUnlessGreater(t)
                | O::JumpUnlessGreaterEqual(t) = map.operation_site(id)?.kind
                {
                    if branch || t <= fact.pc {
                        return None;
                    }
                    branch = true;
                    if taken {
                        pcs.push(fact.pc);
                        i = map.instructions.binary_search_by_key(&t, |f| f.pc).ok()?;
                        continue;
                    }
                }
            }
            _ => return None,
        }
        pcs.push(fact.pc);
        i += 1;
    }
}

fn continuation(caller: &CodeBlock, mut pc: usize) -> (Vec<u32>, u32) {
    let mut pcs = Vec::new();
    let mut used = 0;
    while pcs.len() < 12
        && let Some(&byte) = caller.bytecode.bytes.get(pc)
    {
        match Opcode::decode(byte) {
            Opcode::Add | Opcode::Mul | Opcode::Div | Opcode::Sub => used = pcs.len() + 1,
            Opcode::Move
            | Opcode::StoreInt8
            | Opcode::StoreInt16
            | Opcode::StoreInt32
            | Opcode::StoreZero
            | Opcode::StoreOne
            | Opcode::StoreFloat
            | Opcode::StoreDouble => {}
            _ => break,
        }
        pcs.push(pc as u32);
        pc = caller.bytecode.next_instruction(pc).1;
    }
    let end = pcs.get(used).copied().unwrap_or(pc as u32);
    pcs.truncate(used);
    (pcs, end)
}

impl Call {
    pub(in crate::vm::jit) fn compile(ctx: &Context, tier: usize) -> Option<Self> {
        #[cfg(feature = "jit-number-bench")]
        if std::env::var_os("WUSTITE_NO_INLINE").is_some() {
            return None;
        }
        let frame = ctx.vm.frame();
        let caller = &frame.code_block;
        let (Instruction::Call { argument_count }, pop) =
            caller.bytecode.next_instruction(frame.pc as usize)
        else {
            return None;
        };
        let arity = u32::from(argument_count) as usize;
        if arity > 8 {
            return None;
        }
        let (Instruction::PopIntoRegister { dst }, next) = caller.bytecode.next_instruction(pop)
        else {
            return None;
        };
        let target = ctx
            .vm
            .stack
            .calling_convention_get_function(arity)
            .as_object()?;
        let fun = target.downcast_ref::<OrdinaryFunction>()?;
        let code = fun.codeblock();
        if !fun.is_ordinary()
            || code.is_class_constructor()
            || !code.handlers.is_empty()
            || code.register_count > 24
        {
            return None;
        }
        let decoded = Decoded::leaf(code)?;
        let (post, end) = continuation(caller, next);
        let mut arms = Vec::new();
        for taken in [false, true] {
            let Some((pcs, ret, src)) = return_path(decoded.view(), taken) else {
                continue;
            };
            let Some((mut plan, _, _)) = Plan::default().lower(code, &pcs, ret, true) else {
                continue;
            };
            if plan.inputs.iter().any(|&(s, _)| match s {
                Source::Argument(i) => i as usize >= arity,
                Source::Capture(_) => false,
                _ => true,
            }) {
                continue;
            }
            let Some(&(_, result)) = plan.writes.iter().find(|&&(r, _)| r == src) else {
                continue;
            };
            plan.writes.clear();
            plan.write(dst.into(), result);
            let (plan, len, end) = if post.is_empty() {
                (plan, 0, next as u32)
            } else {
                plan.lower(caller, &post, end, false)?
            };
            let page = plan.emit(tier)?.install()?;
            arms.push(Trace {
                plan,
                page,
                end,
                // Call, the five return opcodes, PopIntoRegister and the caller suffix.
                len: pcs.len() + 7 + len,
                tier,
                hits: 0,
                continuation: None,
                linked: len != 0,
                receiver_checks: 0,
            });
        }
        if arms.is_empty() {
            return None;
        }
        Some(Self {
            target: code.structure_map.clone(),
            arity,
            arms,
            preferred: 0,
        })
    }

    pub(in crate::vm::jit) fn count(&self) -> usize {
        self.arms.len()
    }

    pub(in crate::vm::jit) fn run(&mut self, ctx: &mut Context) -> Option<&mut Trace> {
        ctx.check_runtime_limits().ok()?;
        let frame = ctx.vm.frame();
        let rp = frame.rp as usize;
        let stack = &mut ctx.vm.stack.stack;
        let base = stack.len().checked_sub(self.arity + 2)?;
        let target = stack[base + 1].as_object()?;
        let fun = target.downcast_ref::<OrdinaryFunction>()?;
        if !fun.is_ordinary() || !Rc::ptr_eq(&self.target, &fun.codeblock().structure_map) {
            return None;
        }
        #[cfg(feature = "trace")]
        if fun.codeblock().traceable() {
            return None;
        }
        for offset in 0..self.arms.len() {
            let i = self.preferred ^ offset;
            let arm = &mut self.arms[i];
            let mut values = [0.; LANES];
            for (v, &(source, _)) in values.iter_mut().zip(&arm.plan.inputs) {
                *v = match source {
                    Source::Argument(i) => stack[base + 2 + i as usize].as_number()?,
                    Source::Capture(i) => super::super::number::inline::capture(&fun, i)?,
                    Source::Register(r) => stack[rp + r as usize].as_number()?,
                    _ => return None,
                };
            }
            if let Outcome::Hit(pc) = arm.execute(&mut stack[rp..base], &mut values) {
                stack.truncate(base);
                ctx.vm.take_return_value();
                ctx.vm.frame_mut().pc = pc;
                self.preferred = i;
                return self.arms.get_mut(i);
            }
        }
        None
    }
}
