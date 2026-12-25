//! Mixed plans are JIT-only. No live VM references survive a batch.
use super::{LoopStats, State, timing};
use crate::{
    Context,
    vm::{
        CompletionRecord,
        jit::{
            compiler::mixed::{Code, Plan},
            structure_map::Input,
        },
    },
};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
};

pub(super) struct Active {
    current: RefCell<(Plan, Code)>,
    pub(super) stats: Cell<LoopStats>,
    #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
    promotion: RefCell<super::Promotion>,
}

impl Active {
    pub(super) fn compile(ctx: &Context, input: Input<'_>) -> Option<Self> {
        let start = timing::start();
        let plan = Plan::read(ctx, input)?;
        #[cfg(feature = "jit-timing")]
        timing::lowered();
        let tier = crate::vm::jit::compiler::initial_tier()?;
        let code = Code::compile(&plan, tier)?;
        let mut stats = LoopStats {
            mixed_compilations: 1,
            mixed_expressions: plan.expression_count(),
            ..Default::default()
        };
        timing::finish(start, &mut stats, tier);
        Some(Self {
            current: RefCell::new((plan, code)),
            stats: Cell::new(stats),
            #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
            promotion: RefCell::new(super::Promotion::new(
                ctx.vm.frame().code_block.jit_profile.policy.get(),
                input.summary,
                false,
            )),
        })
    }

    pub(super) fn run(&self, ctx: &mut Context, site: &State) -> ControlFlow<CompletionRecord> {
        // Recursive access through a getter or native callback stays in the VM.
        let Ok(mut current) = self.current.try_borrow_mut() else {
            return ControlFlow::Continue(());
        };
        let mut stats = self.stats.get();
        let (plan, code) = &mut *current;
        #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
        if let Some(next) = self
            .promotion
            .borrow_mut()
            .advance(code.tier, &mut stats, |target| Code::compile(plan, target))
        {
            *code = next;
        }
        let previous = stats.inlined_calls;
        let (n, stopped, completion) = code.run(plan, ctx, &mut stats);
        stats.iterations[code.tier] += u64::from(n);
        stats.mixed_iterations += u64::from(n);
        if stopped {
            stats.side_exits += 1;
            // An observed callee takes one interpreter call while we install
            // its inline body. Retry immediately with the specialized code.
            if stats.inlined_calls == previous {
                site.hits.set(0);
                site.retry_after
                    .set((site.retry_after.get() * 2).clamp(super::WARMUP, super::LIMIT as u32));
            } else {
                site.retry_after.set(0);
            }
        } else {
            site.retry_after.set(0);
        }
        #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
        self.promotion.borrow_mut().record(n, stopped);
        self.stats.set(stats);
        completion
    }
}
