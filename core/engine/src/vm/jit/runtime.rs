use super::{
    compiler::Code,
    lowering::{Frame, LIMIT, Plan, SLOTS},
};
use crate::Context;
use std::{
    cell::{Cell, OnceCell, RefCell},
    time::Instant,
};

const WARMUP: u32 = 32;

#[derive(Default)]
struct State {
    hits: Cell<u32>,
    inner: RefCell<Option<Box<Active>>>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("hits", &self.hits)
            .finish_non_exhaustive()
    }
}

/// Allocate mutable state only after an eligible backedge executes.
#[derive(Default, Debug)]
pub(crate) struct Profile(OnceCell<Box<[State]>>);

impl Clone for Profile {
    fn clone(&self) -> Self {
        Self::default()
    }
}

struct Active {
    plan: Plan,
    code: Code,
    stats: LoopStats,
    #[cfg(feature = "jit-cranelift")]
    frozen: bool,
}

/// Cumulative native work for one loop. Array indices 0, 1, 2 correspond to
/// SnakeDance, Cranelift and LLVM. Times include executable memory setup.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoopStats {
    /// Native loop body executions successfully committed to the VM.
    pub iterations: [u64; 3],
    /// Time in nanoseconds to compile each tier, including plan lowering for tier 1.
    pub compile_ns: [u128; 3],
    /// Failed type checks and discarded overflowing batches.
    pub bailouts: u64,
}

impl crate::vm::CodeBlock {
    /// Returns per-loop counters in the same order as `loop_offsets`.
    pub fn jit_loop_stats(&self) -> impl Iterator<Item = LoopStats> + '_ {
        (0..self.structure_map.loop_regions().len()).map(|i| {
            self.jit_profile
                .0
                .get()
                .map_or_else(LoopStats::default, |states| {
                    states[i]
                        .inner
                        .borrow()
                        .as_ref()
                        .map_or_else(LoopStats::default, |a| a.stats)
                })
        })
    }
}

impl Active {
    #[cfg(feature = "jit-cranelift")]
    fn promote(&mut self) {
        let tier = self.code.tier();
        let threshold = match tier {
            1 => 262_144,
            2 if cfg!(feature = "jit-llvm") => 8_388_608,
            _ => return,
        };
        if self.frozen || self.stats.iterations[tier - 1] < threshold {
            return;
        }
        let start = Instant::now();
        if let Some(next) = self.code.promote(&self.plan) {
            self.stats.compile_ns[tier] = start.elapsed().as_nanos();
            self.code = next;
        } else {
            self.frozen = true;
        }
    }
}

/// Called only from synchronous dispatch, after the interpreter executed Jump.
pub(in crate::vm) fn on_backedge(ctx: &mut Context, tail: u32) {
    if cfg!(feature = "fuzz") || ctx.vm.runtime_limits.loop_iteration_limit() != u64::MAX {
        return;
    }
    #[cfg(feature = "trace")]
    if ctx.vm.trace || ctx.vm.frame().code_block.traceable() {
        return;
    }
    let block = &ctx.vm.frame().code_block;
    let map = block.structure_map();
    let Some(id) = map.loop_by_tail(tail) else {
        return;
    };
    let sites = map.loop_regions();
    let site = &sites[id.0 as usize];
    if site.head != ctx.vm.frame().pc
        || site.summary.barriers != 0
        || site.summary.instructions > 66
    {
        return;
    }
    let states = block
        .jit_profile
        .0
        .get_or_init(|| (0..sites.len()).map(|_| State::default()).collect());
    let state = &states[id.0 as usize];
    let exit = site.end;
    let register_count = block.register_count;
    let hits = state.hits.get();
    if hits == u32::MAX {
        return;
    }
    if hits < WARMUP {
        state.hits.set(hits + 1);
        return;
    }
    let mut cache = state.inner.borrow_mut();
    let mut scratch: Frame = [0; SLOTS];
    let read = |plan: &Plan, dst: &mut Frame| -> Option<()> {
        for (slot, &r) in dst.iter_mut().zip(plan.regs.iter()) {
            *slot = ctx.vm.get_register(r).as_i32()?;
        }
        Some(())
    };
    let active = if let Some(active) = cache.as_mut() {
        if read(&active.plan, &mut scratch).is_none() {
            active.stats.bailouts += 1;
            state.hits.set(0);
            return;
        }
        #[cfg(feature = "jit-cranelift")]
        active.promote();
        active
    } else {
        let start = Instant::now();
        let Some(plan) = Plan::read(map, id, register_count) else {
            state.hits.set(u32::MAX);
            return;
        };
        if read(&plan, &mut scratch).is_none() {
            state.hits.set(0);
            return;
        }
        let Some(code) = Code::compile(&plan) else {
            state.hits.set(u32::MAX);
            return;
        };
        let mut stats = LoopStats::default();
        stats.compile_ns[0] = start.elapsed().as_nanos();
        cache.insert(Box::new(Active {
            plan,
            code,
            stats,
            #[cfg(feature = "jit-cranelift")]
            frozen: false,
        }))
    };
    let n = active.code.run(&mut scratch);
    if !(0..=LIMIT).contains(&n) {
        // All native effects are confined to scratch. Replay at the original
        // header with full JS semantics and avoid repeated speculative work.
        active.stats.bailouts += 1;
        state.hits.set(u32::MAX);
        return;
    }
    active.stats.iterations[active.code.tier() - 1] += n as u64;
    let mut writes = [0usize; SLOTS];
    let nregs = active.plan.regs.len();
    writes[..nregs].copy_from_slice(&active.plan.regs);
    drop(cache);
    for (&r, value) in writes[..nregs].iter().zip(scratch) {
        ctx.vm.set_register(r, value.into());
    }
    let frame = ctx.vm.frame_mut();
    frame.loop_iteration_count = frame.loop_iteration_count.wrapping_add(n as u64);
    // On reaching the batch limit leave PC at head for one interpreted pass.
    if n < LIMIT {
        frame.pc = exit;
    }
}
