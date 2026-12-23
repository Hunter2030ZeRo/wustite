//! Measure comparable batches on either side of an adaptive upgrade.
//! Never execute a batch twice or include code generation in a sample.
use super::{BatchResult, Executable, NumberCode, Page};

const SAMPLES: usize = 5;
const MIN_BATCH: u32 = 1024;

#[derive(Default)]
pub(super) struct Trial {
    length: u32,
    times: [u128; SAMPLES],
    count: usize,
    baseline: Option<u128>,
    previous: Option<Page>,
    invalid: bool,
}

#[derive(PartialEq, Eq, Debug)]
enum Decision {
    Continue,
    Keep,
    Revert,
}

impl Trial {
    fn record(&mut self, n: u32, ns: u128) -> Decision {
        if self.length == 0 {
            self.length = n;
        }
        if n < MIN_BATCH || n != self.length || ns == 0 {
            self.invalid = true;
            return Decision::Keep;
        }
        self.times[self.count] = ns;
        self.count += 1;
        if self.count < SAMPLES {
            return Decision::Continue;
        }
        self.times.sort_unstable();
        self.count = 0;
        let median = self.times[SAMPLES / 2];
        let Some(before) = self.baseline else {
            self.baseline = Some(median);
            return Decision::Continue;
        };
        // Allow modest clock noise before giving up the new image.
        if median * 100 > before * 108 {
            Decision::Revert
        } else {
            Decision::Keep
        }
    }
}

impl NumberCode {
    pub(super) fn collect_baseline(&mut self) -> bool {
        if self.tier() != 1 {
            return false;
        }
        if !self.promotion.compare_number_tiers() {
            self.trial = None;
            return false;
        }
        let trial = self.trial.get_or_insert_with(Box::default);
        !trial.invalid && trial.baseline.is_none()
    }

    pub(super) fn install_candidate(&mut self, next: Executable) {
        let old = std::mem::replace(&mut self.executable, next);
        if let (Some(trial), Executable::Graviton(page)) = (&mut self.trial, old)
            && !trial.invalid
            && trial.baseline.is_some()
        {
            trial.previous = Some(page);
            self.stats.number_tier_trials += 1;
        } else {
            self.trial = None;
        }
    }

    pub(super) fn finish_sample(&mut self, result: Option<&BatchResult>, ns: u128) {
        let Some((n, _, _, false)) = result else {
            self.trial = None;
            return;
        };
        let Some(trial) = &mut self.trial else { return };
        match trial.record(*n, ns) {
            Decision::Continue => {}
            // An unsuitable baseline should allow the usual promotion
            // immediately, without retrying the measurement indefinitely.
            Decision::Keep if trial.previous.is_none() => {}
            Decision::Keep => self.trial = None,
            Decision::Revert => {
                if let Some(page) = trial.previous.take() {
                    self.executable = Executable::Graviton(page);
                    self.promotion.freeze();
                    self.stats.number_tier_rollbacks += 1;
                }
                self.trial = None;
            }
        }
    }
}

#[cfg(test)]
#[test]
fn compare_medians_with_a_margin_and_matching_work() {
    for (time, expected) in [
        (108, Decision::Keep),
        (109, Decision::Revert),
        (65, Decision::Keep),
    ] {
        let mut trial = Trial::default();
        for t in [100, 100, 98, 1000, 101, 1, time, time, time] {
            assert_eq!(trial.record(4096, t), Decision::Continue);
        }
        assert_eq!(trial.record(4096, time), expected);
    }
    let mut trial = Trial::default();
    assert_eq!(trial.record(1024, 100), Decision::Continue);
    assert_eq!(trial.record(2048, 500), Decision::Keep);
    assert!(trial.invalid);
    assert_eq!(Trial::default().record(5, 1), Decision::Keep);
}

#[cfg(test)]
#[test]
fn a_slow_candidate_restores_the_original_mapping_once() {
    use super::{Checks, Inst, O, Plan, Promotion};
    let ops = vec![
        Inst::Unless(0, 1, false, usize::MAX),
        Inst::Math(O::Inc, 1, 1, 1),
    ];
    let plan = Plan {
        word: None,
        facts: super::optimize::LoopFacts::from_ops(&ops, 2, 0, 0),
        checks: ops.iter().map(|&op| Checks::new(op, 0, 0, &[])).collect(),
        regs: vec![0, 1],
        ops,
        fields: vec![],
        guard: None,
        math: None,
        text: None,
        concat: None,
        stack: None,
        sink: None,
        width: 2,
        arrays: vec![],
        bindings: vec![],
        roots: 0,
        tagged: 0,
    };
    let current = Executable::upper(&plan, 1).unwrap();
    let Executable::Graviton(ref page) = current else {
        panic!("wrong tier")
    };
    let address = page.as_ptr();
    let mut code = NumberCode {
        plan,
        executable: current,
        trial: None,
        promotion: Promotion::new(
            crate::vm::jit::PromotionPolicy::Adaptive,
            crate::vm::jit::structure_map::RegionSummary::default(),
            false,
        ),
        stats: super::LoopStats::default(),
    };
    let sample = (
        4096,
        std::array::from_fn(|_| (0, crate::JsValue::undefined())),
        0,
        false,
    );
    code.promotion.record(9_000_000, false);
    for _ in 0..SAMPLES {
        code.promote();
        assert_eq!(code.tier(), 1);
        code.finish_sample(Some(&sample), 100);
    }
    code.promote();
    assert_eq!(code.tier(), 2);
    for _ in 0..SAMPLES {
        code.finish_sample(Some(&sample), 120);
    }
    code.promotion.record(9_000_000, false);
    code.promote();
    let Executable::Graviton(ref page) = code.executable else {
        panic!("missing rollback")
    };
    assert_eq!(address, page.as_ptr());
    assert!(code.trial.is_none());
    assert_eq!(code.stats.number_tier_trials, 1);
    assert_eq!(code.stats.number_tier_rollbacks, 1);
}
