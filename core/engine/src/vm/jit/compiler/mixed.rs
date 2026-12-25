//! Counted loops with observable effects. Native code owns the induction
//! variable, forward edges and poll. Helpers operate on the live VM, so a
//! side exit must resume at the exact current PC, never replay a store/call.
mod intrinsics;
mod json;
mod leaf;
mod slots;
mod text;
use slots::{Key, Slots};
mod values;
use super::x64::{Page, Writer};
use crate::vm::{Instruction, LoopStats};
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
pub(super) use values::{Expression, Source};

type Handler = fn(&mut Context, usize) -> ControlFlow<CompletionRecord>;

enum Effect {
    Copy(usize, usize),
    Add {
        dst: usize,
        lhs: usize,
        rhs: usize,
        fallback: Handler,
    },
    Branch {
        reg: usize,
        truthy: bool,
        target: u32,
    },
    Integer(usize, i32),
    Read {
        preserves_key: bool,
        dst: u32,
        base: u32,
        key: Key,
        fallback: Handler,
    },
    Write {
        base: u32,
        key: Key,
        src: u32,
        fallback: Handler,
    },
    Native {
        dst: u32,
        rhs: u32,
        lane: u8,
        fallback: Handler,
    },
    Call {
        arity: usize,
        fallback: Handler,
    },
    Vm(Handler),
}

impl Effect {
    fn lower(
        code: &CodeBlock,
        map: Input<'_>,
        i: usize,
        counter: u32,
        bound: u32,
        values: &mut Vec<Expression>,
    ) -> Option<Self> {
        let f = map.instructions[i];
        let opcode = code.bytecode.bytes[f.pc as usize];
        let fallback = OPCODE_HANDLERS[opcode as usize];
        Some(match f.action {
            Action::Define(id) => {
                let value = map.value(id)?;
                let dst = value.register as usize;
                match value.origin {
                    ValueOrigin::Integer(x) => Effect::Integer(dst, x),
                    ValueOrigin::Move(src) => Effect::Copy(dst, src.register as usize),
                    _ => Effect::Vm(fallback),
                }
            }
            Action::Compute(id)
                if matches!(
                    map.operation_site(id)?.kind,
                    O::Element | O::Named(_) | O::Length(_)
                ) =>
            {
                let op = map.operation_site(id)?;
                Effect::Read {
                    preserves_key: false,
                    dst: map.value(op.output?)?.register,
                    base: op.lhs.register,
                    key: match op.kind {
                        O::Named(i) => Key::Named(i),
                        O::Length(i) => Key::Length(i),
                        _ => Key::Register(op.rhs?.register),
                    },
                    fallback,
                }
            }
            Action::Compute(id) => {
                let op = map.operation_site(id)?;
                if let O::JumpIf(target, truthy) = op.kind {
                    Effect::Branch {
                        reg: op.lhs.register as usize,
                        truthy,
                        target,
                    }
                } else if values.len() < values::CAPACITY
                    && let Some(expr) = Expression::read(map, op, counter, bound)
                {
                    let lane = values.len() as u8;
                    values.push(expr);
                    Effect::Native {
                        dst: map.value(op.output?)?.register,
                        rhs: op.rhs?.register,
                        lane,
                        fallback,
                    }
                } else if op.kind == O::Add {
                    Effect::Add {
                        dst: map.value(op.output?)?.register as usize,
                        lhs: op.lhs.register as usize,
                        rhs: op.rhs?.register as usize,
                        fallback,
                    }
                } else {
                    Effect::Vm(fallback)
                }
            }
            Action::StoreNamed {
                object,
                name,
                value,
            } => Effect::Write {
                base: object,
                key: Key::Named(name),
                src: value,
                fallback,
            },
            Action::StoreElement { object, key, value } => Effect::Write {
                base: object,
                key: Key::Register(key),
                src: value,
                fallback,
            },
            Action::Opaque if Opcode::decode(opcode) == Opcode::GetPropertyByValuePush => {
                let (
                    Instruction::GetPropertyByValuePush {
                        object,
                        key,
                        receiver,
                        dst,
                    },
                    _,
                ) = code.bytecode.next_instruction(f.pc as usize)
                else {
                    return None;
                };
                if u32::from(object) == u32::from(receiver) {
                    Effect::Read {
                        preserves_key: true,
                        dst: dst.into(),
                        base: object.into(),
                        key: Key::Register(key.into()),
                        fallback,
                    }
                } else {
                    Effect::Vm(fallback)
                }
            }
            Action::CallZero => Effect::Call { arity: 0, fallback },
            Action::CallOne => Effect::Call { arity: 1, fallback },
            Action::CallTwo => Effect::Call { arity: 2, fallback },
            Action::CallThree => Effect::Call { arity: 3, fallback },
            Action::Opaque | Action::Call => match Opcode::decode(opcode) {
                Opcode::StoreObjectLiteral
                | Opcode::StoreEmptyObject
                | Opcode::StoreNewArray
                | Opcode::StoreRegexp
                | Opcode::DefineOwnPropertyByName
                | Opcode::DefineOwnPropertyByValue
                | Opcode::PushValueToArray
                | Opcode::PushElisionToArray
                | Opcode::ConcatToString
                | Opcode::ToPropertyKey
                | Opcode::Call
                | Opcode::New => Effect::Vm(fallback),
                _ => return None,
            },
            _ => Effect::Vm(fallback),
        })
    }
}

struct Step {
    leaf: Option<Box<leaf::Leaf>>,
    pc: u32,
    next: u32,
    effect: Effect,
}

struct Block {
    values: Vec<Expression>,
    steps: Box<[Step]>,
    // Bytecode PC and native block index. The end label is the backedge.
    taken: Option<(u32, usize)>,
}

pub(in crate::vm::jit) enum Plan {
    General(GeneralPlan),
    Batch(super::batch::Plan),
}

impl Plan {
    pub(in crate::vm::jit) fn read(ctx: &Context, map: Input<'_>) -> Option<Self> {
        let code = &ctx.vm.frame().code_block;
        if let Some(batch) = super::batch::Plan::read(ctx, map) {
            return Some(Self::Batch(batch));
        }
        GeneralPlan::read(code, map).map(Self::General)
    }
    pub(in crate::vm::jit) fn expression_count(&self) -> u32 {
        match self {
            Self::General(plan) => plan.blocks.iter().map(|b| b.values.len() as u32).sum(),
            Self::Batch(_) => 0,
        }
    }
}
pub(in crate::vm::jit) struct GeneralPlan {
    head: u32,
    tail: u32,
    counter: usize,
    bound: usize,
    descending: bool,
    inclusive: bool,
    blocks: Vec<Block>,
}

impl GeneralPlan {
    fn read(code: &CodeBlock, map: Input<'_>) -> Option<Self> {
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
                Action::Count | Action::Return | Action::CheckReturn => return None,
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
            let mut values = Vec::new();
            let mut steps = Vec::with_capacity(end - start);
            for i in start..end {
                let f = facts[i];
                let effect = Effect::lower(code, map, i, counter, bound, &mut values)?;
                steps.push(Step {
                    leaf: None,
                    pc: f.pc,
                    next: facts[i + 1].pc,
                    effect,
                });
            }
            blocks.push(Block {
                values,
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

#[repr(C)]
struct Run<'a> {
    // Native stores use offsets from RDI. Keep the scratch array first.
    values: [f64; values::CAPACITY],
    args: [f64; leaf::INPUTS],
    resume: usize,
    observed: Option<(usize, usize, Box<leaf::Leaf>)>,
    slots: Slots,
    stats: &'a mut LoopStats,
    ctx: &'a mut Context,
    plan: &'a GeneralPlan,
    bound: i32,
    stopped: bool,
    completion: ControlFlow<CompletionRecord>,
    panic: Option<Box<dyn Any + Send>>,
}

impl Run<'_> {
    fn block(&mut self, id: usize, index: i32) -> u32 {
        let block = &self.plan.blocks[id];
        let ctx = &mut *self.ctx;
        let start = std::mem::take(&mut self.resume);
        if start != 0 {
            ctx.vm.stack.push(self.args[0]);
            ctx.vm.frame_mut().pc = block.steps[start - 1].next;
            self.stats.mixed_inline_hits += 1;
        } else if id == 0 {
            ctx.vm.set_register(self.plan.counter, index.into());
            ctx.vm.frame_mut().pc = block.steps[0].pc;
        }
        let depth = ctx.vm.frames.len();
        let code = ctx.vm.frame().code_block.debug_id;
        let mut edge = 1;
        for (at, step) in block.steps.iter().enumerate().skip(start) {
            if let Effect::Call { arity, .. } = step.effect
                && let Some(leaf) = &step.leaf
                && let Some(base) = leaf.guard(ctx, arity, &mut self.args)
            {
                // All inputs are now plain numbers. Return to this block's
                // machine code and resume immediately after this exact call.
                ctx.vm.stack.stack.truncate(base);
                self.resume = at + 1;
                return 3 + at as u32;
            }
            match step.effect {
                Effect::Call { arity, .. }
                    if intrinsics::apply(ctx, arity, self.stats).is_some() => {}
                Effect::Native { dst, rhs, lane, .. }
                    if ctx.vm.get_register(self.plan.counter).as_i32() == Some(index)
                        && ctx.vm.get_register(rhs as usize).as_i32()
                            == Some(block.values[lane as usize].rhs.resolve(index, self.bound)) =>
                {
                    ctx.vm
                        .set_register(dst as usize, self.values[lane as usize].into());
                }
                Effect::Branch {
                    reg,
                    truthy,
                    target,
                } => {
                    if ctx.vm.get_register(reg).to_boolean() == truthy {
                        ctx.vm.frame_mut().pc = target;
                        edge = 2;
                        break;
                    }
                }
                Effect::Add { dst, lhs, rhs, .. }
                    if let (Some(a), Some(b)) = (
                        ctx.vm.get_register(lhs).as_number(),
                        ctx.vm.get_register(rhs).as_number(),
                    ) =>
                {
                    ctx.vm.set_register(dst, (a + b).into());
                }
                Effect::Copy(d, s) => ctx.vm.set_register(d, ctx.vm.get_register(s).clone()),
                Effect::Integer(d, x) => ctx.vm.set_register(d, x.into()),
                Effect::Read {
                    dst,
                    base,
                    key,
                    preserves_key,
                    ..
                } if let Some(value) = self.slots.read(ctx, base, key, preserves_key) => {
                    ctx.vm.set_register(dst as usize, value);
                }
                Effect::Write { base, key, src, .. }
                    if self.slots.write(ctx, base, key, src).is_some() => {}
                Effect::Read {
                    fallback: handler, ..
                }
                | Effect::Write {
                    fallback: handler, ..
                }
                | Effect::Native {
                    fallback: handler, ..
                }
                | Effect::Call {
                    fallback: handler, ..
                }
                | Effect::Add {
                    fallback: handler, ..
                }
                | Effect::Vm(handler) => {
                    if let Effect::Call { arity, .. } = step.effect
                        && step.leaf.is_none()
                        && self.stats.inlined_calls < leaf::SITES
                        && let Some(leaf) = leaf::Leaf::observe(ctx, arity)
                    {
                        self.observed = Some((id, at, leaf));
                    }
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
    pub(in crate::vm::jit) fn compile(plan: &Plan, tier: usize) -> Option<Self> {
        match plan {
            Plan::General(blocks) => Self::compile_blocks(blocks, tier),
            Plan::Batch(batch) => Some(Self {
                page: batch.compile(tier)?,
                tier,
            }),
        }
    }
    fn compile_blocks(plan: &GeneralPlan, tier: usize) -> Option<Self> {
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
            match tier {
                0 => super::snakedance::mixed_values(&mut w, &block.values)?,
                #[cfg(feature = "jit-graviton")]
                1 => super::graviton::mixed_values(&mut w, &block.values)?,
                #[cfg(feature = "jit-inferno")]
                2 => super::inferno::mixed_values(&mut w, &block.values)?,
                _ => return None,
            }
            let resume = w.0.len();
            w.mov(2, 12);
            w.0.extend([0x41, 0xff, 0xd7, 0x85, 0xc0]); // call r15; test eax,eax
            exits.push(w.jcc(0x84));
            for (at, step) in block.steps.iter().enumerate() {
                let Some(leaf) = &step.leaf else { continue };
                w.0.push(0x3d); // cmp eax, resume tag
                w.0.extend((3 + at as u32).to_le_bytes());
                let skip = w.jcc(0x85);
                w.0.extend([0x48, 0x89, 0xdf]); // rdi=rbx
                leaf.emit(&mut w, tier, std::mem::offset_of!(Run<'_>, args));
                w.0.push(0xbe); // esi=block
                w.0.extend((id as u32).to_le_bytes());
                let back = w.jump();
                w.bind(back, resume);
                w.bind(skip, w.0.len());
            }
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
        &mut self,
        plan: &mut Plan,
        ctx: &mut Context,
        stats: &mut LoopStats,
    ) -> (u32, bool, ControlFlow<CompletionRecord>) {
        let plan = match plan {
            Plan::General(plan) => plan,
            Plan::Batch(batch) => {
                let n = batch.run(&self.page, self.tier, ctx, stats);
                return (n.unwrap_or(0), n.is_none(), ControlFlow::Continue(()));
            }
        };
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
            values: [0.; values::CAPACITY],
            args: [0.; leaf::INPUTS],
            resume: 0,
            observed: None,
            slots: Slots::default(),
            stats,
            ctx,
            plan,
            bound,
            stopped: false,
            completion: ControlFlow::Continue(()),
            panic: None,
        };
        // SAFETY: compile constructs the sole entry above. The page is held
        // across the call. Stores target the leading values array or the
        // first lane of args. Only execute accesses the VM. Recompilation
        // cannot replace the executable until the native frame returns.
        let remaining = unsafe {
            std::mem::transmute::<*const u8, Entry>(self.page.as_ptr())(
                &mut run, i, bound, budget, execute,
            )
        };
        if let Some(panic) = run.panic {
            resume_unwind(panic);
        }
        run.stats.mixed_slot_hits += run.slots.hits;
        let result = ((budget - remaining) as u32, run.stopped, run.completion);
        if let Some((id, at, leaf)) = run.observed {
            let start = std::time::Instant::now();
            plan.blocks[id].steps[at].leaf = Some(leaf);
            if let Some(next) = Self::compile_blocks(plan, self.tier) {
                *self = next;
                stats.inlined_calls += 1;
                stats.mixed_compilations += 1;
            } else {
                plan.blocks[id].steps[at].leaf = None;
            }
            stats.compile_ns[self.tier] += start.elapsed().as_nanos();
        }
        result
    }
}
