//! Mixed plans are JIT-only. No live VM references survive a batch.
use super::{LoopStats, State, timing};
use crate::{
    Context,
    vm::{
        CodeBlock, CompletionRecord,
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
    plan: Plan,
    current: RefCell<Code>,
    pub(super) stats: Cell<LoopStats>,
    #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
    promotion: RefCell<super::Promotion>,
}

impl Active {
    pub(super) fn compile(block: &CodeBlock, input: Input<'_>) -> Option<Self> {
        let start = timing::start();
        let plan = Plan::read(block, input)?;
        #[cfg(feature = "jit-timing")]
        timing::lowered();
        let tier = Code::initial_tier()?;
        let code = Code::compile(&plan, tier)?;
        let mut stats = LoopStats {
            mixed_compilations: 1,
            mixed_expressions: plan.expression_count(),
            ..Default::default()
        };
        timing::finish(start, &mut stats, tier);
        Some(Self {
            plan,
            current: RefCell::new(code),
            stats: Cell::new(stats),
            #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
            promotion: RefCell::new(super::Promotion::new(
                block.jit_profile.policy.get(),
                input.summary,
                false,
            )),
        })
    }

    pub(super) fn run(&self, ctx: &mut Context, site: &State) -> ControlFlow<CompletionRecord> {
        // Recursive access through a getter or native callback stays in the VM.
        let Ok(code) = self.current.try_borrow_mut() else {
            return ControlFlow::Continue(());
        };
        let mut stats = self.stats.get();
        #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
        let mut code = code;
        #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
        if let Some(next) = self
            .promotion
            .borrow_mut()
            .advance(code.tier, &mut stats, |target| {
                Code::compile(&self.plan, target)
            })
        {
            *code = next;
        }
        let (n, stopped, completion) = code.run(&self.plan, ctx, &mut stats);
        stats.iterations[code.tier] += u64::from(n);
        stats.mixed_iterations += u64::from(n);
        if stopped {
            stats.side_exits += 1;
            site.hits.set(0);
            site.retry_after
                .set((site.retry_after.get() * 2).clamp(super::WARMUP, super::LIMIT as u32));
        } else {
            site.retry_after.set(0);
        }
        #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
        self.promotion.borrow_mut().record(n, stopped);
        self.stats.set(stats);
        completion
    }
}
