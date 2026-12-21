use super::{
    compiler::Code,
    lowering::{Frame, LIMIT, MAX_OPS, Plan, SIDE_UNIT, SLOTS},
    recording::{Recording, has_branch},
};
use crate::Context;
use std::{
    cell::{Cell, OnceCell, RefCell},
    time::Instant,
};

const WARMUP: u32 = 32;
const WIDEN_AFTER: u8 = 4;
const SHORT_RUN: i32 = 128;
// Avoid delaying tiny loops or compiling twice just before tier promotion.
const COLOR_AFTER: u64 = 16_384;
const COLOR_TRAFFIC: u64 = 65_536;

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
    pressure: u8,
    tried_region: bool,
    tried_color: bool,
    tier_work: u64,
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
    /// Estimated static scratch accesses in the latest linear-scan loop body.
    pub linear_memory_ops: u16,
    /// Same estimate for the last installed SnakeDance version of that plan.
    pub snakedance_memory_ops: u16,
    /// Number of interference graphs built, at most one per tier 1 plan.
    pub color_attempts: u32,
    /// Replacements that reduced the estimated loop-body scratch accesses.
    pub color_upgrades: u32,
    /// Total coloring and re-emission time, also included in compile_ns[0].
    pub color_ns: u128,
    /// Failed type checks and discarded overflowing batches.
    pub bailouts: u64,
    /// Successful path-specialized compilations at tier 1.
    pub trace_compilations: u32,
    /// Successful whole-loop compilations at tier 1.
    pub region_compilations: u32,
    /// Completed iterations in path-specialized code across all tiers.
    pub trace_iterations: u64,
    /// Branch guards returning to the interpreter with a partial iteration.
    pub side_exits: u64,
    /// Most recent alternative bytecode offset, if any.
    pub last_exit_pc: Option<u32>,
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
    fn maybe_recolor(&mut self) {
        if self.tried_color || self.tier_work < COLOR_AFTER || self.pressure != 0 {
            return;
        }
        let cost = self.code.memory_ops();
        if cost == 0 || self.tier_work.saturating_mul(u64::from(cost)) < COLOR_TRAFFIC {
            return;
        }
        self.tried_color = true;
        self.stats.color_attempts += 1;
        let start = Instant::now();
        if let Some(code) = self.code.recolor(&self.plan) {
            self.stats.snakedance_memory_ops = code.memory_ops();
            self.stats.color_upgrades += 1;
            self.code = code;
        }
        let elapsed = start.elapsed().as_nanos();
        self.stats.color_ns += elapsed;
        self.stats.compile_ns[0] += elapsed;
    }

    #[cfg(feature = "jit-cranelift")]
    fn promote(&mut self) {
        let tier = self.code.tier();
        let threshold = match tier {
            1 => 262_144,
            2 if cfg!(feature = "jit-llvm") => 8_388_608,
            _ => return,
        };
        if self.frozen || self.tier_work < threshold {
            return;
        }
        let start = Instant::now();
        if let Some(next) = self.code.promote(&self.plan) {
            self.stats.compile_ns[tier] += start.elapsed().as_nanos();
            self.tier_work = 0;
            self.code = next;
        } else {
            self.frozen = true;
        }
    }
}

/// Called only from synchronous dispatch, after the interpreter executed Jump.
pub(in crate::vm) fn on_backedge(ctx: &mut Context, tail: u32, recorder: &mut Option<Recording>) {
    let recorded = recorder.take();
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
    if site.head != ctx.vm.frame().pc || site.summary.instructions as usize > MAX_OPS + 2 {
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
    if recorded.is_none() && hits < WARMUP {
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
        // Repeated short runs favor a single native CFG. Compile at most
        // once per site, and keep the old trace if either arm is unsupported.
        if active.pressure >= WIDEN_AFTER && !active.tried_region {
            active.tried_region = true;
            let start = Instant::now();
            if let Some(plan) = Plan::read(map, id, register_count, None)
                && read(&plan, &mut scratch).is_some()
                && let Some(code) = Code::compile(&plan)
            {
                active.plan = plan;
                active.stats.linear_memory_ops = code.memory_ops();
                active.stats.snakedance_memory_ops = code.memory_ops();
                active.tried_color = false;
                active.code = code;
                active.stats.region_compilations += 1;
                active.stats.compile_ns[0] += start.elapsed().as_nanos();
                active.tier_work = 0;
                active.pressure = 0;
                #[cfg(feature = "jit-cranelift")]
                {
                    active.frozen = false;
                }
            }
        }
        if read(&active.plan, &mut scratch).is_none() {
            active.stats.bailouts += 1;
            state.hits.set(0);
            return;
        }
        #[cfg(feature = "jit-cranelift")]
        active.promote();
        active.maybe_recolor();
        active
    } else {
        if recorded.is_none() && has_branch(map, id) {
            // Normal interpreter dispatch records exactly one iteration. A
            // cancelled recording must warm up again instead of spinning.
            state.hits.set(0);
            *recorder = Some(Recording::start(ctx.vm.frame(), tail));
            return;
        }
        let start = Instant::now();
        let Some(plan) = Plan::read(map, id, register_count, recorded.as_ref()) else {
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
        state.hits.set(WARMUP);
        let is_trace = !plan.exits.is_empty();
        let mut stats = LoopStats {
            linear_memory_ops: code.memory_ops(),
            snakedance_memory_ops: code.memory_ops(),
            trace_compilations: u32::from(is_trace),
            region_compilations: u32::from(!is_trace),
            ..Default::default()
        };
        stats.compile_ns[0] = start.elapsed().as_nanos();
        cache.insert(Box::new(Active {
            plan,
            code,
            stats,
            pressure: 0,
            tried_region: !is_trace,
            tried_color: false,
            tier_work: 0,
            #[cfg(feature = "jit-cranelift")]
            frozen: false,
        }))
    };
    let result = active.code.run(&mut scratch);
    let tag = result / SIDE_UNIT;
    let n = result % SIDE_UNIT;
    if result < 0
        || n > LIMIT
        || (tag > 0 && (n == LIMIT || tag as usize > active.plan.exits.len()))
    {
        // All native effects are confined to scratch. Replay at the original
        // header with full JS semantics and avoid repeated speculative work.
        active.stats.bailouts += 1;
        state.hits.set(u32::MAX);
        return;
    }
    active.stats.iterations[active.code.tier() - 1] += n as u64;
    active.tier_work += n as u64;
    if !active.plan.exits.is_empty() {
        active.stats.trace_iterations += n as u64;
    }
    let resume = if tag > 0 {
        let pc = active.plan.exits[tag as usize - 1];
        active.stats.side_exits += 1;
        active.stats.last_exit_pc = Some(pc);
        if n < SHORT_RUN {
            active.pressure = active.pressure.saturating_add(1);
        } else {
            active.pressure = active.pressure.saturating_sub(1);
        }
        if active.tried_region && active.pressure >= WIDEN_AFTER * 2 {
            state.hits.set(0);
            active.pressure = 0;
        }
        Some(pc)
    } else {
        active.pressure = active.pressure.saturating_sub(1);
        (n < LIMIT).then_some(exit)
    };
    let mut writes = [0usize; SLOTS];
    let nregs = active.plan.regs.len();
    writes[..nregs].copy_from_slice(&active.plan.regs);
    drop(cache);
    for (&r, value) in writes[..nregs].iter().zip(scratch) {
        ctx.vm.set_register(r, value.into());
    }
    let frame = ctx.vm.frame_mut();
    // A side exit has already passed IncrementLoopIteration for the
    // partial body. Resume after the comparison, never replay its prefix.
    frame.loop_iteration_count = frame
        .loop_iteration_count
        .wrapping_add(n as u64 + u64::from(tag > 0));
    if let Some(pc) = resume {
        frame.pc = pc;
    }
}
