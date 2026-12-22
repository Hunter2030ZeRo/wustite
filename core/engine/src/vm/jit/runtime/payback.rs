//! Bounded, plan-local estimates. All decisions use integer arithmetic.
#[cfg(test)]
use super::GRAVITON_AFTER;
use crate::vm::jit::structure_map::RegionSummary;

// Short runs are dominated by the clock and the entry/exit sequence.
const MIN_BATCH: u64 = 128;
const MIN_SAMPLES: u8 = 2;
const MAX_PROBES: u8 = 8;
// The pressure example saved ~3.6% with 9 fewer accesses. Discount the
// modeled instruction share to account for overlapped memory operations.
const DISCOUNT: u128 = 8;

#[derive(Default)]
pub(super) struct Calibration {
    probes: u8,
    samples: u8,
    fastest_ps: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Forecast {
    pub(super) window: u64,
    // Estimated picoseconds saved per iteration for one removed access.
    per_access_ps: u64,
}

impl Calibration {
    pub(super) fn probe(&mut self) -> bool {
        if self.samples >= MIN_SAMPLES || self.probes >= MAX_PROBES {
            return false;
        }
        self.probes += 1;
        true
    }

    pub(super) fn record(&mut self, n: u64, elapsed_ns: u128) {
        if n < MIN_BATCH || elapsed_ns == 0 {
            return;
        }
        let ps = elapsed_ns.saturating_mul(1000) / u128::from(n);
        let ps = u64::try_from(ps).unwrap_or(u64::MAX);
        self.fastest_ps = if self.samples == 0 {
            ps
        } else {
            self.fastest_ps.min(ps)
        };
        self.samples += 1;
    }

    pub(super) fn ready(&self) -> bool {
        self.samples >= MIN_SAMPLES
    }

    pub(super) fn forecast(
        &self,
        summary: &RegionSummary,
        work: u64,
        accesses: u16,
        boundary: u64,
    ) -> Option<Forecast> {
        if !self.ready() || summary.instructions == 0 || accesses == 0 {
            return None;
        }
        // Never extrapolate more than eight times the work already seen.
        // Even a SnakeDance-only build uses the nominal tier boundary.
        let window = boundary.saturating_sub(work).min(work.saturating_mul(8));
        let units = u128::from(summary.instructions) + u128::from(accesses);
        let per_access_ps = (u128::from(self.fastest_ps) / (DISCOUNT * units)) as u64;
        Some(Forecast {
            window,
            per_access_ps,
        })
    }
}

impl Forecast {
    // Strict payback before the last available iteration. Zero timing or
    // no path-wise gain is insufficient evidence to replace live code.
    pub(super) fn payback(self, saved: u16, cost_ns: u128) -> Option<u64> {
        let gain_ps = u128::from(saved) * u128::from(self.per_access_ps);
        if gain_ps == 0 || cost_ns == 0 {
            return None;
        }
        let iterations = cost_ns.checked_mul(1000)?.div_ceil(gain_ps);
        u64::try_from(iterations).ok()
    }

    pub(super) fn fits(self, payback: Option<u64>) -> bool {
        payback.is_some_and(|n| n < self.window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_batches_and_incomplete_profiles_do_not_trigger_coloring() {
        let mut p = Calibration::default();
        for _ in 0..MAX_PROBES {
            assert!(p.probe());
            p.record(127, 1000);
        }
        assert!(!p.probe());
        assert!(!p.ready());
        let mut p = Calibration::default();
        assert!(p.probe());
        p.record(1000, 0);
        assert!(p.probe());
        p.record(1000, 5000);
        assert!(!p.ready());
        assert!(p.probe());
        p.record(1000, 3200);
        assert!(p.ready());
        assert!(!p.probe());
        assert_eq!(p.fastest_ps, 3200);
    }

    #[test]
    fn map_size_rate_and_remaining_tier_work_bound_payback() {
        let mut p = Calibration::default();
        p.record(1000, 3200);
        p.record(1000, 4000);
        let mut map = RegionSummary {
            instructions: 26,
            ..Default::default()
        };
        let f = p.forecast(&map, 40_000, 14, GRAVITON_AFTER).unwrap();
        assert_eq!(f.window, GRAVITON_AFTER - 40_000);
        assert_eq!(f.payback(9, 9000), Some(100_000));
        assert!(f.fits(f.payback(9, 9000)));
        assert!(!f.fits(f.payback(1, 9000)));
        assert!(!f.fits(f.payback(0, 9000)));
        assert!(!f.fits(f.payback(9, u128::MAX)));
        assert!(!f.fits(f.payback(9, 0)));
        let late = p
            .forecast(&map, GRAVITON_AFTER - 100_000, 14, GRAVITON_AFTER)
            .unwrap();
        assert!(!late.fits(late.payback(9, 9000)));
        let end = p
            .forecast(&map, GRAVITON_AFTER + 1, 14, GRAVITON_AFTER)
            .unwrap();
        assert_eq!(end.window, 0);
        let early = p.forecast(&map, 16_384, 14, GRAVITON_AFTER).unwrap();
        assert_eq!(early.window, 8 * 16_384);
        map.instructions = 64;
        let bigger = p.forecast(&map, 40_000, 14, GRAVITON_AFTER).unwrap();
        assert!(!bigger.fits(bigger.payback(9, 11000)));
    }
}

#[cfg(test)]
mod decisions {
    use super::super::{Active, Code, LoopStats, Plan};
    use super::*;
    use crate::vm::jit::lowering::{Op, Target};

    fn fixture(work: u64) -> (Active, RegionSummary) {
        let mut ops = vec![Op::Branch {
            a: 0,
            b: 1,
            lt: false,
            target: Target::Done,
        }];
        for i in 2..6 {
            ops.push(Op::Step(i, i, 1));
        }
        ops.extend([Op::Step(6, 6, 1); 5]);
        ops.push(Op::Step(0, 0, 1));
        let plan = Plan::freeze((0..7).collect(), Box::default(), ops.into_boxed_slice()).unwrap();
        let code = Code::compile(&plan).unwrap();
        assert_eq!(code.memory_ops(), 10);
        let mut calibration = Calibration::default();
        calibration.record(1000, 3200);
        calibration.record(1000, 3200);
        let stats = LoopStats {
            linear_memory_ops: 10,
            snakedance_memory_ops: 10,
            ..Default::default()
        };
        let active = Active {
            code,
            plan,
            stats,
            pressure: 0,
            tried_region: true,
            calibration: Some(calibration),
            linear_ns: 9000,
            tier_work: work,
            #[cfg(feature = "jit-graviton")]
            promotion: super::super::Promotion::default(),
        };
        (
            active,
            RegionSummary {
                instructions: 30,
                ..Default::default()
            },
        )
    }

    #[test]
    fn late_or_unstable_plan_never_builds_a_graph() {
        let (mut a, map) = fixture(GRAVITON_AFTER - 500);
        a.pressure = 1;
        a.maybe_recolor(&map);
        assert_eq!(a.stats.color_window, 0);
        a.pressure = 0;
        a.maybe_recolor(&map);
        assert_eq!(a.stats.color_precheck_skips, 1);
        assert_eq!(a.stats.color_attempts, 0);
        assert_eq!(a.stats.color_ns, 0);
        assert_eq!(a.code.memory_ops(), 10);
    }

    #[test]
    fn payback_gates_emission_and_installation_independently() {
        for (graph_ns, total_ns, emissions, installs) in [
            (12_000, 12_000, 0, 0),
            (500, 21_000, 1, 0),
            (500, 10_000, 1, 1),
        ] {
            let (mut a, map) = fixture(40_000);
            let f = a
                .calibration
                .as_ref()
                .unwrap()
                .forecast(&map, a.tier_work, 10, GRAVITON_AFTER)
                .unwrap();
            let mut times = [graph_ns, total_ns, total_ns].into_iter();
            a.try_color(f, || times.next().unwrap());
            a.maybe_recolor(&map);
            assert_eq!(a.stats.color_attempts, 1);
            assert_eq!(a.stats.color_emissions, emissions);
            assert_eq!(a.stats.color_upgrades, installs);
            assert_eq!(a.stats.color_ns, total_ns);
            assert_eq!(a.tier_work, 40_000);
            assert_eq!(a.code.memory_ops(), if installs == 1 { 1 } else { 10 });
            assert_eq!(f.fits(a.stats.color_payback), installs == 1);
        }
    }
}
