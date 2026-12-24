//! Counted loops with observable effects. Native code owns the induction
//! variable, forward edges and poll. Helpers operate on the live VM, so a
//! side exit must resume at the exact current PC, never replay a store/call.
use super::x64::{Page, Writer};
use crate::{
    Context,
    vm::{
        CodeBlock, CompletionRecord, Opcode,
        jit::{
            lowering::LIMIT,
            structure_map::{Action, Input, Operation as O, ValueOrigin},
        },
        opcode::OPCODE_HANDLERS,
    },
};
use std::{
    any::Any,
    ops::ControlFlow,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
};

type Handler = fn(&mut Context, usize) -> ControlFlow<CompletionRecord>;

enum Effect {
    Copy(usize, usize),
    Integer(usize, i32),
    Vm(Handler),
}

struct Step {
    pc: u32,
    next: u32,
    effect: Effect,
}

struct Block {
    steps: Box<[Step]>,
    // Bytecode PC and native block index. The end label is the backedge.
    taken: Option<(u32, usize)>,
}

pub(in crate::vm::jit) struct Plan {
    head: u32,
    tail: u32,
    counter: usize,
    bound: usize,
    descending: bool,
    inclusive: bool,
    blocks: Vec<Block>,
}

impl Plan {
    pub(in crate::vm::jit) fn read(code: &CodeBlock, map: Input<'_>) -> Option<Self> {
        let facts = map.instructions;
        let (tail, body) = facts.split_last()?;
        let [step, test, count, ..] = body else {
            return None;
        };
        let (Action::Compute(inc), Action::Compute(cmp), Action::Count) =
            (step.action, test.action, count.action)
        else {
            return None;
        };
        let inc = map.operation_site(inc)?;
        let cmp = map.operation_site(cmp)?;
        let counter = inc.lhs.register;
        let bound = cmp.rhs?.register;
        if tail.action != Action::Jump(map.head)
            || step.pc != map.head
            || tail.pc != map.tail
            || map.value(inc.output?)?.register != counter
            || cmp.lhs.register != counter
            || counter == bound
            || counter.max(bound) >= code.register_count
        {
            return None;
        }
        let (descending, inclusive, exit) = match (inc.kind, cmp.kind) {
            (O::Inc, O::JumpUnlessLess(t)) => (false, false, t),
            (O::Inc, O::JumpUnlessLessEqual(t)) => (false, true, t),
            (O::Dec, O::JumpUnlessGreater(t)) => (true, false, t),
            (O::Dec, O::JumpUnlessGreaterEqual(t)) => (true, true, t),
            _ => return None,
        };
        if exit != map.end {
            return None;
        }

        // Split at both successors. Never speculate through a nested loop,
        // suspension, exception handler entry or unmodelled control transfer.
        let mut leaders = vec![2, body.len()];
        let mut branches = vec![None; body.len()];
        for (i, f) in body.iter().enumerate().skip(3) {
            let t = match f.action {
                Action::Compute(id) => match map.operation_site(id)?.kind {
                    O::JumpIf(t, _)
                    | O::JumpUnlessLess(t)
                    | O::JumpUnlessLessEqual(t)
                    | O::JumpUnlessGreater(t)
                    | O::JumpUnlessGreaterEqual(t) => t,
                    _ => continue,
                },
                Action::Jump(t) => t,
                Action::Opaque
                    if Opcode::decode(code.bytecode.bytes[f.pc as usize])
                        == Opcode::GetPropertyByValuePush =>
                {
                    continue;
                }
                Action::Opaque
                | Action::Count
                | Action::Return
                | Action::CheckReturn
                | Action::Call => return None,
                _ => continue,
            };
            if t <= f.pc || t > tail.pc {
                return None;
            }
            let target = facts.binary_search_by_key(&t, |x| x.pc).ok()?;
            leaders.extend([i + 1, target]);
            branches[i] = Some((t, target));
        }
        leaders.sort_unstable();
        leaders.dedup();
        let mut blocks = Vec::with_capacity(leaders.len() - 1);
        for pair in leaders.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let taken = match branches[end - 1] {
                Some((pc, t)) => Some((pc, leaders.binary_search(&t).ok()?)),
                None => None,
            };
            let mut steps = Vec::with_capacity(end - start);
            for i in start..end {
                let f = facts[i];
                let opcode = code.bytecode.bytes[f.pc as usize];
                let vm = Effect::Vm(OPCODE_HANDLERS[opcode as usize]);
                let effect = if let Action::Define(id) = f.action {
                    let value = map.value(id)?;
                    let dst = value.register as usize;
                    match value.origin {
                        ValueOrigin::Integer(x) => Effect::Integer(dst, x),
                        ValueOrigin::Move(src) => Effect::Copy(dst, src.register as usize),
                        _ => vm,
                    }
                } else {
                    vm
                };
                steps.push(Step {
                    pc: f.pc,
                    next: facts[i + 1].pc,
                    effect,
                });
            }
            blocks.push(Block {
                steps: steps.into_boxed_slice(),
                taken,
            });
        }
        Some(Self {
            head: map.head,
            tail: tail.pc,
            counter: counter as usize,
            bound: bound as usize,
            descending,
            inclusive,
            blocks,
        })
    }

    fn inputs(&self, ctx: &Context) -> Option<(i32, i32)> {
        Some((
            ctx.vm.get_register(self.counter).as_i32()?,
            ctx.vm.get_register(self.bound).as_i32()?,
        ))
    }
}

struct Run<'a> {
    ctx: &'a mut Context,
    plan: &'a Plan,
    bound: i32,
    stopped: bool,
    completion: ControlFlow<CompletionRecord>,
    panic: Option<Box<dyn Any + Send>>,
}

impl Run<'_> {
    fn block(&mut self, id: usize, index: i32) -> u32 {
        let block = &self.plan.blocks[id];
        let ctx = &mut *self.ctx;
        if id == 0 {
            ctx.vm.set_register(self.plan.counter, index.into());
            ctx.vm.frame_mut().pc = block.steps[0].pc;
        }
        let depth = ctx.vm.frames.len();
        let code = ctx.vm.frame().code_block.debug_id;
        let mut edge = 1;
        for step in &block.steps {
            match step.effect {
                Effect::Copy(d, s) => ctx.vm.set_register(d, ctx.vm.get_register(s).clone()),
                Effect::Integer(d, x) => ctx.vm.set_register(d, x.into()),
                Effect::Vm(handler) => {
                    // Handlers decode operands at the supplied offset and set
                    // the PC before any call, getter or exception can observe it.
                    self.completion = handler(ctx, step.pc as usize);
                    if self.completion.is_break()
                        || ctx.vm.frames.len() != depth
                        || ctx.vm.frame().code_block.debug_id != code
                    {
                        return 0;
                    }
                    let pc = ctx.vm.frame().pc;
                    if pc != step.next {
                        if block.taken.is_some_and(|(t, _)| t == pc)
                            && block.steps.last().is_some_and(|last| last.pc == step.pc)
                        {
                            edge = 2;
                            break;
                        }
                        return 0;
                    }
                    continue;
                }
            }
            ctx.vm.frame_mut().pc = step.next;
        }
        if self.plan.inputs(ctx) != Some((index, self.bound))
            || ctx.vm.runtime_limits.loop_iteration_limit() != u64::MAX
        {
            return 0;
        }
        #[cfg(feature = "inferno-aot")]
        if ctx.inferno_aot_only() {
            return 0;
        }
        if ctx.vm.frame().pc == self.plan.tail {
            ctx.vm.frame_mut().pc = self.plan.head;
        }
        edge
    }
}

// No Rust unwinding through dynamically emitted frames. Preserve both
// ordinary JS completions and host panics until the native frame is gone.
type Entry = unsafe extern "C" fn(&mut Run<'_>, i32, i32, i32, Helper) -> i32;
type Helper = extern "C" fn(&mut Run<'_>, usize, i32) -> u32;
extern "C" fn execute(run: &mut Run<'_>, id: usize, index: i32) -> u32 {
    let edge = catch_unwind(AssertUnwindSafe(|| run.block(id, index))).unwrap_or_else(|e| {
        run.panic = Some(e);
        0
    });
    run.stopped = edge == 0;
    edge
}

pub(in crate::vm::jit) struct Code {
    page: Page,
    pub(in crate::vm::jit) tier: usize,
}

impl Code {
    pub(in crate::vm::jit) fn initial_tier() -> Option<usize> {
        #[cfg(feature = "jit-number-bench")]
        return match super::number::Executable::pinned_backend() {
            "snakedance" => Some(0),
            "graviton" => Some(1),
            "inferno" => Some(2),
            _ => None,
        };
        #[cfg(not(feature = "jit-number-bench"))]
        Some(0)
    }

    pub(in crate::vm::jit) fn compile(plan: &Plan, tier: usize) -> Option<Self> {
        let mut w = Writer::default();
        // SysV: RBX=Run, R12D=index, R13D=bound, R14D=remaining, R15=helper.
        // Five preserved registers align RSP at each call. No embedded address.
        w.0.extend([
            0xf3, 0x0f, 0x1e, 0xfa, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
        ]);
        w.0.extend([0x48, 0x89, 0xfb, 0x4d, 0x89, 0xc7]); // rbx=rdi, r15=r8
        w.mov(12, 6);
        w.mov(13, 2);
        w.mov(14, 1);
        let head = w.0.len();
        let mut exits = Vec::new();
        w.0.extend([0x41, 0xff, if plan.descending { 0xcc } else { 0xc4 }]); // dec/inc r12d
        // Tier 1 checks the full loop test. Tier 2 moves overflow into the
        // entry budget. Tier 3 also folds the comparison into that budget.
        if tier == 0 {
            exits.push(w.jcc(0x80));
        }
        if tier < 2 {
            w.rr(0x39, 12, 13);
            exits.push(w.jcc(match (plan.descending, plan.inclusive) {
                (false, false) => 0x8d,
                (false, true) => 0x8f,
                (true, false) => 0x8e,
                (true, true) => 0x8c,
            }));
        }
        let mut labels = Vec::new();
        let mut edges = Vec::new();
        for (id, block) in plan.blocks.iter().enumerate() {
            labels.push(w.0.len());
            w.0.extend([0x48, 0x89, 0xdf, 0xbe]); // rdi=rbx, esi=id
            w.0.extend((id as u32).to_le_bytes());
            w.mov(2, 12);
            w.0.extend([0x41, 0xff, 0xd7, 0x85, 0xc0]); // call r15; test eax,eax
            exits.push(w.jcc(0x84));
            if let Some((_, target)) = block.taken {
                w.0.extend([0x83, 0xf8, 2]);
                edges.push((w.jcc(0x84), target));
            }
        }
        labels.push(w.0.len());
        for (edge, t) in edges {
            w.bind(edge, labels[t]);
        }
        w.0.extend([0x41, 0xff, 0xce]); // dec r14d
        w.backedge(0x85, head);
        for exit in exits {
            w.bind(exit, w.0.len());
        }
        w.mov(0, 14);
        w.0.extend([0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0xc3]);
        Some(Self {
            page: w.finish().install()?,
            tier,
        })
    }

    pub(in crate::vm::jit) fn run(
        &self,
        plan: &Plan,
        ctx: &mut Context,
    ) -> (u32, bool, ControlFlow<CompletionRecord>) {
        let Some((i, bound)) = plan.inputs(ctx) else {
            return (0, true, ControlFlow::Continue(()));
        };
        let mut budget = LIMIT;
        if self.tier > 0 {
            let room = if plan.descending {
                i.abs_diff(i32::MIN)
            } else {
                i.abs_diff(i32::MAX)
            };
            budget = budget.min(room.min(i32::MAX as u32) as i32);
            if self.tier == 2 {
                let distance = if plan.descending {
                    i.saturating_sub(bound)
                } else {
                    bound.saturating_sub(i)
                };
                budget = budget.min(distance.saturating_sub(i32::from(!plan.inclusive)));
            }
        }
        if budget <= 0 {
            return (0, false, ControlFlow::Continue(()));
        }
        let mut run = Run {
            ctx,
            plan,
            bound,
            stopped: false,
            completion: ControlFlow::Continue(()),
            panic: None,
        };
        // SAFETY: compile constructs the sole entry above. The page is held
        // across the call. Only execute accesses the borrowed Rust state.
        let remaining = unsafe {
            std::mem::transmute::<*const u8, Entry>(self.page.as_ptr())(
                &mut run, i, bound, budget, execute,
            )
        };
        if let Some(panic) = run.panic {
            resume_unwind(panic);
        }
        ((budget - remaining) as u32, run.stopped, run.completion)
    }
}
