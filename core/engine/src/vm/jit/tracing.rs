//! Synchronous path recording, independent of loop admission. A call, store,
//! backedge or unsupported opcode ends a transaction before the effect. The
//! next frame or continuation can immediately start its own recording.
use super::compiler::{
    initial_tier,
    trace::{Outcome, Trace, calls::Call},
};
use crate::{
    Context,
    vm::{CodeBlock, Opcode},
};
use std::cell::{Cell, OnceCell, RefCell};

const MAX_SITES: usize = 24;
const MAX_PATHS: usize = 3;
const MAX_LENGTH: usize = 80;

/// Per-code-block native path counters, independent of whole-loop counters.
/// Array indices are `SnakeDance`, Graviton and Inferno respectively.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TraceStats {
    /// Attempts to record a new path.
    pub recordings: u64,
    /// Native images installed, including recompilation at a higher tier.
    pub compilations: [u64; 3],
    /// Successful native transactions per tier.
    pub executions: [u64; 3],
    /// Bytecodes covered by committed transactions.
    pub instructions: u64,
    /// Successful entries that forwarded values across a trace boundary.
    pub linked_executions: u64,
    /// Guarded ordinary calls completed without creating a callee frame.
    pub inlined_calls: u64,
    /// Additional numeric calls folded into a wrapper.
    pub nested_calls: u64,
    /// Guard misses that returned control to the Call handler.
    pub call_exits: u64,
    /// Named numeric reads committed using the bytecode inline cache.
    pub property_reads: u64,
    /// Receiver guards on committed field paths.
    pub receiver_checks: u64,
    /// New alternative paths installed for existing sites.
    pub side_traces: u64,
    /// Native entries selecting between two observed branch arms.
    pub paired_executions: u64,
    /// Entries that fell back to the VM after a branch mismatch.
    pub branch_exits: u64,
    /// Entries that fell back to the VM after a type mismatch.
    pub type_exits: u64,
}

#[derive(Default)]
pub(super) struct Profile {
    heat: Cell<u8>,
    // Last two rejected PCs, encoded plus one. Avoid borrowing the path
    // table for common singleton operations like the loop test.
    skipped: Cell<[u32; 2]>,
    cache: OnceCell<RefCell<Box<Cache>>>,
}

impl std::fmt::Debug for Profile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Paths")
            .field("heat", &self.heat)
            .finish_non_exhaustive()
    }
}

impl CodeBlock {
    /// A snapshot of the code block's synchronous path JIT counters.
    #[must_use]
    pub fn jit_trace_stats(&self) -> TraceStats {
        self.jit_profile
            .paths
            .cache
            .get()
            .map_or_else(TraceStats::default, |cache| cache.borrow().stats)
    }
}

#[derive(Default)]
struct Cache {
    stats: TraceStats,
    sites: Vec<Site>,
    calls: Vec<CallSite>,
}

struct CallSite {
    pc: u32,
    hits: u8,
    code: Option<Call>,
}

#[derive(Default)]
struct Site {
    pc: u32,
    heat: u8,
    paths: Vec<Trace>,
    failures: u8,
    preferred: usize,
}

#[derive(Default)]
pub(in crate::vm) struct Recorder {
    code: u64,
    base: u32,
    pcs: Vec<u32>,
    used: usize,
}

// Keep the per-instruction test in VM dispatch to one byte table lookup.
// Calls are separate entry points and always close an active numeric path.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    Stop,
    Inside,
    Start,
    Call,
}
const ROLES: [Role; 256] = {
    let mut table = [Role::Stop; 256];
    table[Opcode::Call as usize] = Role::Call;
    let starts = [
        Opcode::GetPropertyByName,
        Opcode::Add,
        Opcode::Sub,
        Opcode::Mul,
        Opcode::Div,
        Opcode::JumpIfNotLessThan,
        Opcode::JumpIfNotGreaterThan,
        Opcode::JumpIfNotLessThanOrEqual,
        Opcode::JumpIfNotGreaterThanOrEqual,
    ];
    let inside = [
        Opcode::Move,
        Opcode::StoreZero,
        Opcode::StoreOne,
        Opcode::StoreInt8,
        Opcode::StoreInt16,
        Opcode::StoreInt32,
        Opcode::StoreFloat,
        Opcode::StoreDouble,
    ];
    let mut i = 0;
    while i < starts.len() {
        table[starts[i] as usize] = Role::Start;
        i += 1;
    }
    i = 0;
    while i < inside.len() {
        table[inside[i] as usize] = Role::Inside;
        i += 1;
    }
    table
};

impl Recorder {
    #[inline]
    pub(in crate::vm) fn dispatch(&mut self, ctx: &mut Context, op: Opcode) -> bool {
        let role = ROLES[op as usize];
        if cfg!(feature = "fuzz")
            || (matches!(role, Role::Stop | Role::Inside) && self.pcs.is_empty())
        {
            return false;
        }
        let frame = ctx.vm.frame();
        if self.pcs.is_empty()
            && frame
                .code_block
                .jit_profile
                .paths
                .skipped
                .get()
                .contains(&(frame.pc + 1))
        {
            return false;
        }
        self.dispatch_candidate(ctx, role)
    }

    fn dispatch_candidate(&mut self, ctx: &mut Context, role: Role) -> bool {
        let start = role == Role::Start;
        if ctx.vm.runtime_limits.loop_iteration_limit() != u64::MAX {
            self.pcs.clear();
            return false;
        }
        #[cfg(feature = "inferno-aot")]
        if ctx.inferno_aot_only() {
            self.pcs.clear();
            return false;
        }
        #[cfg(feature = "trace")]
        if ctx.vm.trace || ctx.vm.frame().code_block.traceable() {
            self.pcs.clear();
            return false;
        }
        let frame = ctx.vm.frame();
        if let Some(&prev) = self.pcs.last() {
            if frame.code_block.debug_id != self.code || frame.rp != self.base || frame.pc <= prev {
                self.pcs.clear();
            } else if self.pcs.len() < MAX_LENGTH && matches!(role, Role::Inside | Role::Start) {
                self.pcs.push(frame.pc);
                if start {
                    self.used = self.pcs.len();
                }
                return false;
            } else {
                self.finish(ctx);
            }
        }
        if role == Role::Call {
            return Self::call(ctx);
        }
        if !start {
            return false;
        }
        let profile = &ctx.vm.frame().code_block.jit_profile.paths;
        if profile.heat.get() < 64 {
            profile.heat.set(profile.heat.get() + 1);
            return false;
        }
        self.probe(ctx)
    }

    #[cold]
    fn finish(&mut self, ctx: &Context) {
        let frame = ctx.vm.frame();
        let profile = &frame.code_block.jit_profile.paths;
        // Drop trailing setup for the next effect. In particular a Move
        // of the receiver must not introduce an object into numeric inputs.
        let end = self.pcs.get(self.used).copied().unwrap_or(frame.pc);
        self.pcs.truncate(self.used);
        if let Some(cache) = profile.cache.get() {
            let mut cache = cache.borrow_mut();
            let Cache { sites, stats, .. } = &mut **cache;
            if let Some(site) = sites.iter_mut().find(|s| s.pc == self.pcs[0]) {
                if site.paths.len() < MAX_PATHS
                    && self.pcs.len() > 1
                    && let Some(tier) = initial_tier()
                    && let Some(trace) = Trace::compile(ctx, &self.pcs, end, tier)
                {
                    stats.compilations[tier] += 1;
                    stats.side_traces += u64::from(!site.paths.is_empty());
                    if let [head] = site.paths.as_mut_slice()
                        && head.pair(&trace)
                    {
                        stats.compilations[head.tier] += 1;
                    } else {
                        site.paths.push(trace);
                    }
                } else {
                    site.failures = site.failures.saturating_add(1);
                    if site.failures >= 2 && site.paths.is_empty() {
                        profile.skipped.set([site.pc + 1, profile.skipped.get()[0]]);
                    }
                }
            }
        }
        self.pcs.clear();
    }

    fn call(ctx: &mut Context) -> bool {
        let pc = ctx.vm.frame().pc;
        let block = ctx.vm.frame().code_block.clone();
        let profile = &block.jit_profile.paths;
        let mut cache = profile.cache.get_or_init(Default::default).borrow_mut();
        let Cache { calls, stats, .. } = &mut **cache;
        let site = if let Some(i) = calls.iter().position(|s| s.pc == pc) {
            &mut calls[i]
        } else if calls.len() < 8 {
            calls.push(CallSite {
                pc,
                hits: 0,
                code: None,
            });
            calls.last_mut().expect("inserted call site")
        } else {
            return false;
        };
        if site.code.is_none() {
            site.hits = site.hits.saturating_add(1);
            if site.hits != 32 && site.hits != 128 {
                return false;
            }
            let Some(tier) = initial_tier() else {
                return false;
            };
            let Some(call) = Call::compile(ctx, tier) else {
                if site.hits == 128 {
                    profile.skipped.set([pc + 1, profile.skipped.get()[0]]);
                }
                return false;
            };
            stats.compilations[tier] += call.count() as u64;
            site.code = Some(call);
        }
        let call = site.code.as_mut().expect("compiled call");
        let nested_calls = call.nested_calls();
        let Some(trace) = call.run(ctx) else {
            stats.call_exits += 1;
            return false;
        };
        stats.inlined_calls += 1;
        stats.nested_calls += nested_calls;
        stats.hit(trace, &block);
        true
    }

    fn probe(&mut self, ctx: &mut Context) -> bool {
        let frame = ctx.vm.frames.last_mut().expect("frame must exist");
        let pc = frame.pc;
        let base = frame.rp;
        let block = &frame.code_block;
        let mut cache = block
            .jit_profile
            .paths
            .cache
            .get_or_init(Default::default)
            .borrow_mut();
        let Cache { sites, stats, .. } = &mut **cache;
        let site = if let Some(i) = sites.iter().position(|s| s.pc == pc) {
            &mut sites[i]
        } else if sites.len() < MAX_SITES {
            sites.push(Site {
                pc,
                ..Default::default()
            });
            sites.last_mut().expect("inserted site")
        } else {
            return false;
        };
        let mut branch = false;
        for offset in 0..site.paths.len() {
            let i = site.preferred + offset;
            let i = if i >= site.paths.len() {
                i - site.paths.len()
            } else {
                i
            };
            let trace = &mut site.paths[i];
            match trace.run(block, &mut ctx.vm.stack.stack[base as usize..]) {
                Outcome::Hit(end) => {
                    site.preferred = i;
                    frame.pc = end;
                    stats.hit(trace, block);
                    return true;
                }
                Outcome::Branch => branch = true,
                Outcome::Type => {}
            }
        }
        if branch {
            stats.branch_exits += 1;
        } else if !site.paths.is_empty() {
            stats.type_exits += 1;
            return false;
        }
        if site.failures >= 2 || site.paths.len() >= MAX_PATHS {
            return false;
        }
        site.heat += 1;
        if site.heat >= 8 {
            site.heat = 0;
            stats.recordings += 1;
            self.code = block.debug_id;
            self.base = base;
            self.pcs.push(pc);
            self.used = 1;
        }
        false
    }
}

impl TraceStats {
    fn hit(&mut self, trace: &mut Trace, block: &CodeBlock) {
        self.executions[trace.tier] += 1;
        self.paired_executions += u64::from(trace.paired());
        self.receiver_checks += u64::from(trace.receiver_checks);
        self.property_reads += u64::from(trace.fields());
        self.instructions += trace.len as u64;
        self.linked_executions += u64::from(trace.linked);
        if trace.promote(block) {
            self.compilations[trace.tier] += 1;
        }
    }
}
