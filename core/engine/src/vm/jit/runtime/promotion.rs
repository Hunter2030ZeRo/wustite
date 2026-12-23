//! One promotion policy for integer and Number plans. All work counts are local
//! to the current tier and reset on plan replacement. No per-iteration timers.
use super::timing;
use super::{GRAVITON_AFTER, LIMIT, LoopStats, RegionSummary, SHORT_RUN};

const INFERNO_AFTER: u64 = 8_388_608;
const BATCH: u64 = LIMIT as u64;

/// Scheduling of already-compiled loops, independent of interpreter admission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PromotionPolicy {
    /// Use the frozen region and recent successful batches to choose a tier.
    #[default]
    Adaptive,
    /// Always visit the next tier after 262,144 or 8,388,608 iterations.
    Fixed,
}

impl crate::vm::CodeBlock {
    /// Select a policy before this block acquires a loop profile. Returns
    /// false without changing the policy if execution or AOT setup started.
    #[must_use]
    pub fn set_jit_promotion_policy(&self, policy: PromotionPolicy) -> bool {
        if self.jit_profile.sites.get().is_some() {
            return false;
        }
        self.jit_profile.policy.set(policy);
        true
    }
}

#[derive(Default)]
pub(in crate::vm::jit) struct Promotion {
    work: u64,
    // Exponentially weighted batch length, with half weight on the last run.
    batch: u32,
    full: u8,
    // Zero selects fixed scheduling, otherwise a map-derived score in 2..=8.
    weight: u8,
    shortcut: bool,
    frozen: bool,
    // Minimum recent batch length for an Inferno attempt. Zero leaves
    // integer loops, plain numeric views and fixed scheduling unchanged.
    min_inferno_batch: u32,
}

impl Promotion {
    pub(super) fn integer(
        policy: PromotionPolicy,
        region: RegionSummary,
        plan: &super::Plan,
    ) -> Self {
        #[cfg(feature = "jit-inferno")]
        let specialized =
            policy == PromotionPolicy::Adaptive && crate::vm::jit::compiler::specializes(plan);
        #[cfg(not(feature = "jit-inferno"))]
        let specialized = {
            let _ = plan;
            false
        };
        Self::new(policy, region, specialized)
    }

    pub(in crate::vm::jit) fn new(
        policy: PromotionPolicy,
        region: RegionSummary,
        specialized: bool,
    ) -> Self {
        if policy == PromotionPolicy::Fixed {
            return Self::default();
        }
        // Operations and control-flow joins are opportunities for local
        // simplification. Cap this proxy so large regions still need evidence.
        let weight = (u64::from(region.operations)
            + 2 * u64::from(region.blocks.saturating_sub(1))
            + 2 * u64::from(region.calls))
        .clamp(2, 8) as u8;
        Self {
            weight,
            shortcut: specialized && region.calls == 0 && cfg!(feature = "jit-inferno"),
            ..Self::default()
        }
    }

    // Projections, binding checks and call guards run outside generated
    // code. Estimate their weight relative to useful scalar operations.
    // Never freeze the site: a later long run can repay compilation.
    #[cfg(any(not(feature = "jit-number-bench"), test))]
    pub(in crate::vm::jit) fn with_setup_cost(mut self, setup: u32, arithmetic: u32) -> Self {
        if self.weight != 0 && setup != 0 {
            self.min_inferno_batch = (setup * 128 / arithmetic.max(1)).clamp(64, 1024);
        }
        self
    }

    pub(in crate::vm::jit) fn interrupt(&mut self) {
        // Fixed mode retains cumulative committed work across failures.
        if self.weight != 0 {
            self.work = 0;
            self.batch = 0;
            self.full = 0;
        }
    }

    pub(in crate::vm::jit) fn record(&mut self, n: u32, side_exit: bool) {
        if self.weight != 0 {
            if side_exit && n < SHORT_RUN as u32 {
                self.interrupt();
                return;
            }
            self.full = if n == LIMIT as u32 && !side_exit {
                self.full.saturating_add(1)
            } else {
                0
            };
            self.batch = if self.work == 0 {
                n
            } else {
                u32::midpoint(self.batch, n)
            };
        }
        self.work = self.work.saturating_add(u64::from(n));
    }

    fn threshold(&self, tier: usize) -> u64 {
        let fixed = if tier == 0 {
            GRAVITON_AFTER
        } else {
            INFERNO_AFTER
        };
        if self.weight == 0 {
            return fixed;
        }
        if self.batch < 1024 {
            // Repeated tiny calls accumulate work, but rarely amortize a new image.
            return 2 * fixed;
        }
        // Long uninterrupted runs react sooner. Ordinary tier 1 plans need
        // two to four batches. Heavier tier 2 plans need less work to move on.
        let weight = u64::from(self.weight);
        if tier == 0 {
            if self.full >= 2 {
                2 * BATCH
            } else {
                (4 * fixed / weight).min(fixed)
            }
        } else if self.shortcut {
            4 * BATCH
        } else {
            2 * fixed / weight
        }
    }

    #[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
    pub(in crate::vm::jit) fn compare_number_tiers(&self) -> bool {
        self.weight != 0 && self.batch >= 1024 && self.target(1) == Some(2)
    }

    #[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
    pub(in crate::vm::jit) fn freeze(&mut self) {
        self.frozen = true;
    }

    pub(super) fn color_horizon(&self) -> u64 {
        self.threshold(0).min(GRAVITON_AFTER)
    }

    // Zero-based indices throughout, matching LoopStats. Direct compilation
    // consumes the original plan and never installs a temporary Graviton image.
    fn target(&self, tier: usize) -> Option<usize> {
        if self.frozen || tier >= 2 || (tier == 1 && !cfg!(feature = "jit-inferno")) {
            return None;
        }
        if tier == 1 && self.batch < self.min_inferno_batch {
            return None;
        }
        if tier == 0 && self.shortcut && self.full >= 2 {
            return Some(2);
        }
        (self.work >= self.threshold(tier)).then_some(tier + 1)
    }

    pub(in crate::vm::jit) fn advance<T>(
        &mut self,
        tier: usize,
        counters: &mut LoopStats,
        mut compile: impl FnMut(usize) -> Option<T>,
    ) -> Option<T> {
        let mut target = self.target(tier)?;
        loop {
            let start = timing::start();
            let next = compile(target);
            timing::finish(start, counters, target);
            if let Some(code) = next {
                counters.tier_reuses[target - 1] += 1;
                counters.direct_inferno += u32::from(tier == 0 && target == 2);
                self.work = 0;
                self.full = 0;
                self.batch = 0;
                return Some(code);
            }
            // A failed shortcut gets one ordinary upgrade attempt. Never
            // discard the running executable or retry a failed tier forever.
            self.frozen = true;
            if target == tier + 1 {
                return None;
            }
            target = tier + 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "jit-inferno")]
    fn setup_cost_can_skip_codegen_and_recovers_on_longer_batches() {
        let mut p = Promotion::new(PromotionPolicy::Adaptive, RegionSummary::default(), true)
            .with_setup_cost(4, 1);
        let mut fixed = Promotion::new(PromotionPolicy::Fixed, RegionSummary::default(), true)
            .with_setup_cost(4, 1);
        for _ in 0..131_072 {
            p.record(128, false);
            fixed.record(128, false);
        }
        assert!(
            p.advance::<()>(1, &mut LoopStats::default(), |_| panic!(
                "unexpected compilation"
            ))
            .is_none()
        );
        assert_eq!(fixed.target(1), Some(2));
        p.record(8192, false);
        assert_eq!(p.target(1), Some(2));
    }

    #[test]
    fn map_weight_bursts_and_interruptions_change_admission() {
        let policy = PromotionPolicy::Adaptive;
        let simple = RegionSummary {
            operations: 2,
            ..Default::default()
        };
        let complex = RegionSummary {
            operations: 6,
            blocks: 2,
            ..Default::default()
        };
        let mut light = Promotion::new(policy, simple, false);
        let mut heavy = Promotion::new(policy, complex, false);
        let mut tiny = Promotion::new(policy, complex, false);
        for _ in 0..8 {
            light.record(16_384, false);
            heavy.record(16_384, false);
        }
        for _ in 0..256 {
            tiny.record(512, false);
        }
        assert_eq!(light.target(0), None);
        assert_eq!(heavy.target(0), Some(1));
        assert_eq!(tiny.target(0), None);
        heavy.record(1, true);
        assert_eq!(heavy.target(0), None);
        for _ in 0..2 {
            light.record(LIMIT as u32, false);
        }
        assert_eq!(light.target(0), Some(1));
        light.interrupt();
        assert_eq!(light.target(0), None);
    }

    #[test]
    fn repeated_tiny_batches_delay_but_do_not_starve_promotion() {
        let mut adaptive =
            Promotion::new(PromotionPolicy::Adaptive, RegionSummary::default(), true);
        let mut fixed = Promotion::new(PromotionPolicy::Fixed, RegionSummary::default(), true);
        for _ in 0..512 {
            adaptive.record(512, false);
            fixed.record(512, false);
        }
        fixed.interrupt();
        assert_eq!(fixed.target(0), Some(1));
        assert_eq!(adaptive.target(0), None);
        for _ in 0..512 {
            adaptive.record(512, false);
        }
        assert_eq!(adaptive.target(0), Some(1));
        assert_eq!(adaptive.target(2), None);
    }

    #[cfg(feature = "jit-inferno")]
    #[test]
    fn failed_shortcut_can_install_graviton_once() {
        let mut p = Promotion::new(PromotionPolicy::Adaptive, RegionSummary::default(), true);
        let mut counters = LoopStats::default();
        p.record(LIMIT as u32, false);
        p.interrupt();
        p.record(LIMIT as u32, false);
        assert_eq!(p.target(0), None);
        p.record(LIMIT as u32, false);
        let mut attempts = Vec::new();
        let next = p.advance(0, &mut counters, |target| {
            attempts.push(target);
            (target == 1).then_some(target)
        });
        assert_eq!(attempts, [2, 1]);
        assert_eq!(next, Some(1));
        assert_eq!(counters.tier_reuses, [1, 0]);
        assert_eq!(counters.direct_inferno, 0);
        p.record(LIMIT as u32, false);
        assert_eq!(p.target(1), None);
    }
}
