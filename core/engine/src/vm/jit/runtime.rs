mod admission;
mod mixed;
use crate::vm::CompletionRecord;
use std::ops::ControlFlow;
#[cfg(feature = "inferno-aot")]
pub(super) mod aot;
mod payback;
#[cfg(feature = "jit-profile")]
pub(super) mod persistence;
#[cfg(feature = "jit-graviton")]
mod promotion;
pub(super) mod timing;
use super::structure_map::local::{Decoded, Policy, policy};
use super::structure_map::{RegionId, RegionSummary};
use super::{
    compiler::{Code, NumberCode},
    lowering::{Frame, LIMIT, MAX_OPS, Plan, SIDE_UNIT, SLOTS},
    recording::{Recording, can_record_branch},
};
use crate::Context;
use payback::{Calibration, Forecast};
#[cfg(feature = "jit-graviton")]
pub(super) use promotion::Promotion;
#[cfg(feature = "jit-graviton")]
pub use promotion::PromotionPolicy;
use std::{
    cell::{Cell, OnceCell, RefCell},
    time::Instant,
};

const WARMUP: u32 = 32;
const WIDEN_AFTER: u8 = 4;
const SHORT_RUN: i32 = 128;
// Avoid delaying tiny loops or compiling twice just before tier promotion.
const GRAVITON_AFTER: u64 = 262_144;
const COLOR_AFTER: u64 = 16_384;
const COLOR_TRAFFIC: u64 = 65_536;

#[derive(Default)]
struct State {
    #[cfg(feature = "inferno-aot")]
    aot: Cell<bool>,
    #[cfg(feature = "jit-profile")]
    profiled_hot: Cell<bool>,
    hits: Cell<u32>,
    inner: RefCell<Option<Box<Active>>>,
    number: RefCell<Option<Box<NumberCode>>>,
    checked_number: Cell<bool>,
    mixed: OnceCell<Box<mixed::Active>>,
    retry_after: Cell<u32>,
    probe: admission::Probe,
    region: OnceCell<Box<Decoded>>,
    reads: Cell<u32>,
    admitted_at: Cell<u32>,
    decodes: Cell<u32>,
    cached_summary: Cell<Option<RegionSummary>>,
    #[cfg(feature = "jit-map-bench")]
    prepare_ns: Cell<u128>,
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
pub(crate) struct Profile {
    #[cfg(feature = "inferno-aot")]
    has_aot: Cell<bool>,
    pub(super) paths: super::tracing::Profile,
    sites: OnceCell<Box<[State]>>,
    #[cfg(feature = "jit-graviton")]
    pub(super) policy: Cell<PromotionPolicy>,
}

impl Profile {
    fn states(&self, len: usize) -> &[State] {
        self.sites
            .get_or_init(|| (0..len).map(|_| State::default()).collect())
    }

    pub(super) fn region(&self, id: RegionId) -> Option<&Decoded> {
        self.sites
            .get()?
            .get(id.0 as usize)?
            .region
            .get()
            .map(Box::as_ref)
    }
}

impl Clone for Profile {
    fn clone(&self) -> Self {
        Self {
            paths: super::tracing::Profile::default(),
            sites: OnceCell::new(),
            #[cfg(feature = "inferno-aot")]
            has_aot: Cell::new(false),
            #[cfg(feature = "jit-graviton")]
            policy: self.policy.clone(),
        }
    }
}

#[cfg(feature = "jit-map-bench")]
impl Profile {
    pub(crate) fn retained_bytes(&self) -> usize {
        self.sites.get().map_or(0, |sites| {
            sites
                .iter()
                .filter_map(|s| s.region.get())
                .map(|r| r.bytes())
                .sum()
        })
    }
}

struct Active {
    plan: Plan,
    code: Code,
    stats: LoopStats,
    pressure: u8,
    tried_region: bool,
    calibration: Option<Calibration>,
    linear_ns: u128,
    tier_work: u64,
    #[cfg(feature = "jit-graviton")]
    promotion: Promotion,
}

/// Cumulative native work for one loop. Array indices 0, 1, 2 correspond to
/// `SnakeDance`, Graviton and Inferno. Times include executable memory setup.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoopStats {
    /// A stable, hot profile from a previous execution was imported.
    #[cfg(feature = "jit-profile")]
    pub profiled_hot: bool,
    /// An ahead-of-time Inferno image is installed at this site.
    #[cfg(feature = "inferno-aot")]
    pub aot_loaded: bool,
    /// Estimated (iterations remaining, ns saved per iteration, compilation cost in ns).
    pub forecast: Option<(u32, u32, u32)>,
    /// First backedge selected for admission, counting from one.
    pub admitted_at: u32,
    /// Bounded bytecode decodes and consumers of cached region facts.
    pub region_decodes: u32,
    /// Repeated reads of the same detailed loop input.
    pub region_reuses: u32,
    /// Successful promotions consuming the current plan's frozen structural facts.
    pub tier_reuses: [u32; 2],
    /// Successful jumps from `SnakeDance` to Inferno, included in `tier_reuses[1]`.
    pub direct_inferno: u32,
    /// Time to acquire the loop input before lowering (ablation only).
    #[cfg(feature = "jit-map-bench")]
    pub prepare_ns: u128,
    /// Native loop body executions successfully committed to the VM.
    pub iterations: [u64; 3],
    /// Time in nanoseconds to compile each tier, including plan lowering for tier 1.
    pub compile_ns: [u128; 3],
    /// Initial lowering, including input slot validation, before code generation.
    #[cfg(feature = "jit-timing")]
    pub plan_ns: u128,
    /// One-shot backend and register allocation time by tier, excluding recoloring.
    #[cfg(feature = "jit-timing")]
    pub emit_ns: [u128; 3],
    /// Native image bytes including literal pools, excluding page padding.
    #[cfg(feature = "jit-timing")]
    pub image_bytes: [usize; 3],
    /// Time spent mapping, copying and protecting text, excluding recoloring.
    #[cfg(feature = "jit-timing")]
    pub install_ns: [u128; 3],
    /// Successful installations by tier, excluding recoloring.
    #[cfg(feature = "jit-timing")]
    pub installs: [u32; 3],
    /// Successful installations into retired mappings, excluding recoloring.
    #[cfg(feature = "jit-timing")]
    pub recycled: [u32; 3],
    /// Estimated static scratch accesses in the latest linear-scan loop body.
    pub linear_memory_ops: u16,
    /// Same estimate for the last installed `SnakeDance` version of that plan.
    pub snakedance_memory_ops: u16,
    /// Number regions compiled for this site.
    pub number_compilations: u32,
    /// Completed iterations in Number regions, also included in per-tier iterations.
    pub number_iterations: u64,
    /// Completed native counted loops with helper-backed JS basic blocks.
    /// Included in iterations. These are not transactional Number iterations.
    pub mixed_iterations: u64,
    /// Records initialized with native stores per tier.
    pub native_records: [u64; 3],
    /// Dense records consumed by native slot loads per tier.
    pub native_record_reads: [u64; 3],
    /// Elements loaded by guarded typed reductions per tier.
    pub native_typed_reads: [u64; 3],
    /// Installed helper-backed loop plans.
    pub mixed_compilations: u32,
    /// Static expression sites emitted into mixed loop code.
    pub mixed_expressions: u32,
    /// Own property accesses reusing a guarded shared shape and key.
    pub mixed_slot_hits: u64,
    /// Completed plain JSON deserializations.
    pub mixed_json_parses: u64,
    /// Completed plain JSON serializations.
    pub mixed_json_strings: u64,
    /// Calls to guarded primitive string methods.
    pub mixed_string_calls: u64,
    /// Calls to guarded `RegExp` test and exec.
    pub mixed_regexp_calls: u64,
    /// Calls completed by mixed-loop inline arithmetic.
    pub mixed_inline_hits: u64,
    /// Adaptive Number promotions retaining Graviton for a timed comparison.
    pub number_tier_trials: u32,
    /// Slower Inferno images replaced by the saved Graviton image.
    pub number_tier_rollbacks: u32,
    /// Straight-line calls folded into a Number or mixed plan at this site.
    pub inlined_calls: u32,
    /// Number of interference graphs built, at most one per tier 1 plan.
    pub color_attempts: u32,
    /// Replacements that reduced the estimated loop-body scratch accesses.
    pub color_upgrades: u32,
    /// Total coloring and re-emission time, also included in `compile_ns[0]`.
    pub color_ns: u128,
    /// Latest plan's forecast horizon, capped at the Graviton boundary.
    pub color_window: u64,
    /// Estimated iterations to repay the latest candidate. None if no gain.
    pub color_payback: Option<u64>,
    /// Forecast cost including graph construction and re-emission, in ns.
    pub color_estimate_ns: u128,
    /// Cases where even removing every scratch access could not pay back.
    pub color_precheck_skips: u32,
    /// Times a candidate reached native emission, including discarded code.
    pub color_emissions: u32,
    /// Failed type checks and discarded overflowing batches.
    pub bailouts: u64,
    /// Completed Number iterations recovered before a failing iteration.
    /// Included in both `number_iterations` and the corresponding tier count.
    pub recovered_iterations: u64,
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
        let len = self.structure_map.len();
        (0..len).map(|i| {
            let Some(states) = self.jit_profile.sites.get() else {
                return LoopStats::default();
            };
            let state = &states[i];
            let counters = if let Some(mixed) = state.mixed.get() {
                mixed.stats.get()
            } else if let Some(code) = state.number.borrow().as_ref() {
                code.stats
            } else {
                state
                    .inner
                    .borrow()
                    .as_ref()
                    .map_or_else(LoopStats::default, |a| a.stats)
            };
            LoopStats {
                #[cfg(feature = "jit-profile")]
                profiled_hot: state.profiled_hot.get(),
                forecast: state.probe.estimate.get(),
                region_decodes: state.decodes.get(),
                region_reuses: state.reads.get(),
                admitted_at: state.admitted_at.get(),
                #[cfg(feature = "jit-map-bench")]
                prepare_ns: state.prepare_ns.get(),
                ..counters
            }
        })
    }
    /// Fingerprint emitted `SnakeDance` bytes after timing. No executable
    /// address is included. A disabled site has no bytes.
    #[cfg(feature = "jit-map-bench")]
    pub fn jit_code_fingerprint(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        if let Some(states) = self.jit_profile.sites.get() {
            for state in states {
                if let Some(n) = state.number.borrow().as_ref() {
                    n.bytes().hash(&mut h);
                }
                if let Some(a) = state.inner.borrow().as_ref() {
                    match &a.code {
                        Code::SnakeDance(bytes, _) => bytes.as_ref().hash(&mut h),
                        #[cfg(feature = "jit-graviton")]
                        _ => panic!("expected SnakeDance"),
                    }
                }
            }
        }
        h.finish()
    }
}

impl Active {
    fn maybe_recolor(&mut self, summary: &RegionSummary) {
        if self.tier_work < COLOR_AFTER || self.pressure != 0 {
            return;
        }
        let Some(profile) = self.calibration.as_ref() else {
            return;
        };
        let old = self.code.memory_ops();
        if !profile.ready() || self.tier_work.saturating_mul(u64::from(old)) < COLOR_TRAFFIC {
            return;
        }
        #[cfg(feature = "jit-graviton")]
        let boundary = self.promotion.color_horizon();
        #[cfg(not(feature = "jit-graviton"))]
        let boundary = GRAVITON_AFTER;
        let Some(forecast) = profile.forecast(summary, self.tier_work, old, boundary) else {
            return;
        };
        let stats = &mut self.stats;
        stats.color_window = forecast.window;
        stats.color_estimate_ns = self.linear_ns;
        // Before paying for graph construction, try the optimistic case.
        if !forecast.fits(forecast.payback(old, self.linear_ns)) {
            // The profile-based cap can still grow up to the promotion cap.
            if forecast.window >= boundary.saturating_sub(self.tier_work) {
                stats.color_precheck_skips += 1;
                self.calibration = None;
            }
            return;
        }
        let start = Instant::now();
        self.try_color(forecast, || start.elapsed().as_nanos());
    }

    fn try_color(&mut self, forecast: Forecast, mut elapsed_ns: impl FnMut() -> u128) {
        self.calibration = None;
        let stats = &mut self.stats;
        stats.color_attempts += 1;
        let mut gain = 0;
        let candidate = self.code.recolor(&self.plan, |saved| {
            gain = saved;
            // Prior linear compilation proxies code generation and mapping.
            // Charge the graph work already spent before allocating a page.
            stats.color_estimate_ns = self.linear_ns.saturating_add(elapsed_ns());
            stats.color_payback = forecast.payback(saved, stats.color_estimate_ns);
            if !forecast.fits(stats.color_payback) {
                return false;
            }
            stats.color_emissions += 1;
            true
        });
        if let Some(code) = candidate {
            // A slow mapping can overrun the estimate. Check again before
            // replacing the executable. Never reset promotion progress.
            let charged = elapsed_ns().max(stats.color_estimate_ns);
            stats.color_payback = forecast.payback(gain, charged);
            if forecast.fits(stats.color_payback) {
                stats.snakedance_memory_ops = code.memory_ops();
                stats.color_upgrades += 1;
                self.code = code;
            }
        }
        let elapsed = elapsed_ns();
        stats.color_ns += elapsed;
        stats.compile_ns[0] += elapsed;
    }

    #[cfg(feature = "jit-graviton")]
    fn promote(&mut self) {
        if let Some(next) =
            self.promotion
                .advance(self.code.tier() - 1, &mut self.stats, |target| {
                    Code::upper(&self.plan, target)
                })
        {
            self.calibration = None;
            self.tier_work = 0;
            self.code = next;
        }
    }
}

/// Called only from synchronous dispatch, after the interpreter executed Jump.
pub(in crate::vm) fn on_backedge(
    ctx: &mut Context,
    tail: u32,
    recorder: &mut Option<Recording>,
) -> ControlFlow<CompletionRecord> {
    let trace = recorder.take();
    if cfg!(feature = "fuzz") || ctx.vm.runtime_limits.loop_iteration_limit() != u64::MAX {
        return ControlFlow::Continue(());
    }
    #[cfg(feature = "trace")]
    if ctx.vm.trace || ctx.vm.frame().code_block.traceable() {
        return ControlFlow::Continue(());
    }
    let block = &ctx.vm.frame().code_block;
    let maps = &block.structure_map;
    let Some(id) = maps.find(tail) else {
        return ControlFlow::Continue(());
    };
    let (head, _, exit) = maps.bounds(id.0 as usize);
    let len = maps.len();
    if head != ctx.vm.frame().pc {
        return ControlFlow::Continue(());
    }
    // Decide before allocating states, sampling admission, reading a hot
    // profile or using an already warm JIT cache.
    #[cfg(feature = "inferno-aot")]
    if ctx.inferno_aot_only()
        && !block
            .jit_profile
            .sites
            .get()
            .is_some_and(|sites| sites[id.0 as usize].aot.get())
    {
        return ControlFlow::Continue(());
    }
    let states = block.jit_profile.states(len);
    let state = &states[id.0 as usize];
    let hits = state.hits.get();
    if hits == u32::MAX {
        return ControlFlow::Continue(());
    }
    #[cfg(feature = "jit-profile")]
    let seeded = state.profiled_hot.get() && state.admitted_at.get() == 0;
    #[cfg(not(feature = "jit-profile"))]
    let seeded = false;
    if !seeded
        && trace.is_none()
        && hits
            < WARMUP
                .max(state.retry_after.get())
                .max(state.probe.threshold.get())
    {
        let threshold = if policy() == Policy::Adaptive && state.admitted_at.get() == 0 {
            if hits == 0 || hits == 4 {
                state.probe.observe(ctx, head, exit, hits);
            }
            state.probe.threshold.get()
        } else {
            WARMUP
        };
        if hits < threshold.max(state.retry_after.get()) {
            state.hits.set(hits + 1);
            return ControlFlow::Continue(());
        }
    }
    if state.admitted_at.get() == 0 {
        state.admitted_at.set(hits + 1);
        state.probe.threshold.set(WARMUP);
        state.hits.set(WARMUP);
    }
    if state.mixed.get().is_some() {
        // A helper can grow the VM stack, invoke this function recursively or
        // unwind the calling frame. Root the block before borrowing its cache.
        let owner = block.clone();
        let state = &owner.jit_profile.sites.get().expect("active profile")[id.0 as usize];
        return state.mixed.get().expect("installed plan").run(ctx, state);
    }
    run_ready(ctx, tail, id, exit, recorder, trace.as_ref());
    ControlFlow::Continue(())
}

// Unsupported loops still reach on_backedge on every iteration. Keep the
// native frames and the compiler out of the common disabled-site path.
#[inline(never)]
fn run_ready(
    ctx: &mut Context,
    tail: u32,
    id: RegionId,
    exit: u32,
    recorder: &mut Option<Recording>,
    trace: Option<&Recording>,
) {
    let block = &ctx.vm.frame().code_block;

    let state = &block
        .jit_profile
        .sites
        .get()
        .expect("profile created on backedge")[id.0 as usize];
    let decoded;
    let need = state.number.borrow().is_none()
        && state
            .inner
            .borrow()
            .as_ref()
            .is_none_or(|a| a.pressure >= WIDEN_AFTER && !a.tried_region);
    let (input, summary) = if need {
        #[cfg(feature = "jit-map-bench")]
        let t = Instant::now();
        let input = if let Some(map) = block.structure_map.full() {
            let Some(input) = map
                .input(id)
                .filter(|i| i.summary.instructions as usize <= MAX_OPS + 2)
            else {
                state.hits.set(u32::MAX);
                return;
            };
            if state.cached_summary.get().is_some() {
                state.reads.set(state.reads.get() + 1);
            }
            input
        } else if let Some(region) = state.region.get() {
            state.reads.set(state.reads.get() + 1);
            region.view()
        } else {
            let Some(local) = Decoded::region(block, id, MAX_OPS + 2) else {
                state.hits.set(u32::MAX);
                return;
            };
            state.decodes.set(state.decodes.get() + 1);
            // Only a path with an interior branch can need another pass.
            // Straight regions retain the compact lowered plan alone.
            if policy() != Policy::Direct && can_record_branch(local.view()) {
                state.region.get_or_init(|| Box::new(local)).view()
            } else {
                decoded = local;
                decoded.view()
            }
        };
        #[cfg(feature = "jit-map-bench")]
        state
            .prepare_ns
            .set(state.prepare_ns.get() + t.elapsed().as_nanos());
        state.cached_summary.set(Some(input.summary));
        (Some(input), input.summary)
    } else {
        (None, state.cached_summary.get().expect("compiled loop"))
    };
    let source = || input.expect("lowering requires loop input");
    let register_count = block.register_count;
    if summary.barriers != 0 && trace.is_none() {
        let mut cache = state.number.borrow_mut();
        if !state.checked_number.replace(true) {
            let start = timing::start();
            if let Some(mut code) = NumberCode::compile(ctx, source()) {
                let tier = code.tier();
                timing::finish(start, &mut code.stats, tier);
                *cache = Some(Box::new(code));
            }
        }
        if let Some(code) = cache.as_mut() {
            #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
            if code.tier() < 2 {
                code.promote();
            }
            // A trial can switch executables after this batch completes.
            let ran_tier = code.tier();
            let Some((n, values, len, recovered)) = code.run(ctx) else {
                #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
                code.promotion.interrupt();
                code.stats.bailouts += 1;
                // A failed speculative array scan can be linear in its length.
                // Back off repeated failures instead of rescanning every 32 iterations.
                state
                    .retry_after
                    .set((state.retry_after.get() * 2).clamp(WARMUP, LIMIT as u32));
                state.hits.set(0);
                return;
            };
            if recovered {
                code.stats.bailouts += 1;
                code.stats.recovered_iterations += u64::from(n);
                code.stats.last_exit_pc = Some(ctx.vm.frame().pc);
                // Leave the PC at the header for the first incomplete iteration.
                state.hits.set(0);
                state.retry_after.set(WARMUP);
                #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
                code.promotion.interrupt();
            } else {
                state.retry_after.set(0);
            }
            #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
            if !recovered && ran_tier < 2 {
                code.promotion.record(n, false);
            }
            code.stats.number_iterations += u64::from(n);
            code.stats.iterations[ran_tier] += u64::from(n);
            drop(cache);
            for (r, v) in values.into_iter().take(len) {
                ctx.vm.set_register(r, v);
            }
            let frame = ctx.vm.frame_mut();
            frame.loop_iteration_count = frame.loop_iteration_count.wrapping_add(u64::from(n));
            if !recovered && n < LIMIT as u32 {
                frame.pc = exit;
            }
            return;
        }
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
            let start = timing::start();
            if let Some(plan) = Plan::read(source(), register_count, None)
                && read(&plan, &mut scratch).is_some()
                && let Some(code) = Code::compile(&plan)
            {
                active.plan = plan;
                active.stats.linear_memory_ops = code.memory_ops();
                active.stats.snakedance_memory_ops = code.memory_ops();
                active.calibration = (code.memory_ops() > 0).then(Calibration::default);
                active.stats.color_window = 0;
                active.stats.color_payback = None;
                active.stats.color_estimate_ns = 0;
                active.code = code;
                active.stats.region_compilations += 1;
                active.linear_ns = timing::finish(start, &mut active.stats, 0);
                active.tier_work = 0;
                active.pressure = 0;
                #[cfg(feature = "jit-graviton")]
                {
                    active.promotion =
                        Promotion::integer(block.jit_profile.policy.get(), summary, &active.plan);
                }
            }
        }
        if read(&active.plan, &mut scratch).is_none() {
            #[cfg(feature = "jit-graviton")]
            active.promotion.interrupt();
            active.stats.bailouts += 1;
            state.hits.set(0);
            return;
        }
        if active.code.tier() < 3 {
            #[cfg(feature = "jit-graviton")]
            active.promote();
            active.maybe_recolor(&summary);
        }
        active
    } else {
        if trace.is_none() && can_record_branch(source()) {
            // Normal interpreter dispatch records exactly one iteration. A
            // cancelled recording must warm up again instead of spinning.
            state.hits.set(0);
            *recorder = Some(Recording::start(ctx.vm.frame(), tail, id));
            return;
        }
        let start = timing::start();
        let Some(plan) = Plan::read(source(), register_count, trace) else {
            if trace.is_none()
                && summary.barriers != 0
                && let Some(active) = mixed::Active::compile(ctx, source())
            {
                state.mixed.get_or_init(|| Box::new(active));
                return;
            }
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
        let mut counters = LoopStats {
            linear_memory_ops: code.memory_ops(),
            snakedance_memory_ops: code.memory_ops(),
            trace_compilations: u32::from(is_trace),
            region_compilations: u32::from(!is_trace),
            ..Default::default()
        };
        timing::finish(start, &mut counters, 0);
        cache.insert(Box::new(Active {
            #[cfg(feature = "jit-graviton")]
            promotion: Promotion::integer(block.jit_profile.policy.get(), summary, &plan),
            plan,
            code,
            stats: counters,
            pressure: 0,
            tried_region: !is_trace,
            calibration: (counters.linear_memory_ops > 0).then(Calibration::default),
            linear_ns: counters.compile_ns[0],
            tier_work: 0,
        }))
    };
    let probe = active
        .calibration
        .as_mut()
        .and_then(|p| p.probe().then(Instant::now));
    let result = active.code.run(&mut scratch);
    let elapsed = probe.map(|t| t.elapsed().as_nanos());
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
    if let (Some(profile), Some(ns)) = (active.calibration.as_mut(), elapsed) {
        profile.record(n as u64, ns);
    }
    #[cfg(feature = "jit-graviton")]
    if active.code.tier() < 3 {
        active.promotion.record(n as u32, tag > 0);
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
