//! One bounded probe per site. These projections only schedule compilation.
//! The lowering and native guards still validate the actual loop.
use super::WARMUP;
use crate::{Context, vm::Instruction as I};
use std::{cell::Cell, time::Instant};

#[derive(Default, Debug)]
pub(super) struct Probe {
    start: Cell<Option<(Instant, u64)>>,
    pub threshold: Cell<u32>,
    pub estimate: Cell<Option<(u32, u32, u32)>>,
}

// Recognize an in-place step followed by a comparison, optionally with a
// literal bound. At the backedge the step has NOT run yet. Even a literal
// bound is a forecast: the body might change the index or break early.
fn remaining(ctx: &Context, head: u32, end: u32) -> Option<u32> {
    let block = &ctx.vm.frame().code_block;
    let read = |r: u32| {
        (r < block.register_count)
            .then(|| ctx.vm.get_register(r as usize).as_i32())
            .flatten()
    };
    let (step, pc) = block.bytecode.next_instruction(head as usize);
    let (index, asc) = match step {
        I::Inc { dst, src } if u32::from(dst) == u32::from(src) => (u32::from(dst), true),
        I::Dec { dst, src } if u32::from(dst) == u32::from(src) => (u32::from(dst), false),
        _ => return None,
    };
    let (mut cmp, pc) = block.bytecode.next_instruction(pc);
    let literal = match cmp {
        I::StoreZero { dst } => Some((dst, 0)),
        I::StoreOne { dst } => Some((dst, 1)),
        I::StoreInt8 { dst, value } => Some((dst, i32::from(value))),
        I::StoreInt16 { dst, value } => Some((dst, i32::from(value))),
        I::StoreInt32 { dst, value } => Some((dst, value)),
        _ => None,
    };
    if literal.is_some() {
        cmp = block.bytecode.next_instruction(pc).0;
    }
    let (lhs, rhs, lt, inclusive) = match cmp {
        I::JumpIfNotLessThan { address, lhs, rhs } if address.as_u32() == end => {
            (lhs, rhs, true, false)
        }
        I::JumpIfNotLessThanOrEqual { address, lhs, rhs } if address.as_u32() == end => {
            (lhs, rhs, true, true)
        }
        I::JumpIfNotGreaterThan { address, lhs, rhs } if address.as_u32() == end => {
            (lhs, rhs, false, false)
        }
        I::JumpIfNotGreaterThanOrEqual { address, lhs, rhs } if address.as_u32() == end => {
            (lhs, rhs, false, true)
        }
        _ => return None,
    };
    let (counter, bound) = if lt == asc { (lhs, rhs) } else { (rhs, lhs) };
    if u32::from(counter) != index || u32::from(bound) == u32::from(counter) {
        return None;
    }
    let limit = match literal {
        Some((dst, value)) if u32::from(dst) == u32::from(bound) => value,
        Some(_) => return None,
        None => read(bound.into())?,
    };
    let at = read(index)?;
    let delta = if asc {
        i64::from(limit) - i64::from(at)
    } else {
        i64::from(at) - i64::from(limit)
    };
    Some((delta - i64::from(!inclusive)).max(0) as u32)
}

fn forecast(span: u32, ns: u32, remaining: u32) -> (u32, u32, u32) {
    // Byte span is available at emission without walking the body. Cap
    // scheduling noise, reserve 25% for native work and guards, and charge
    // a fixed mapping cost plus linear decode/emit cost (ns).
    let bytes = span.min(1024);
    let saving = ns.min(600 + bytes * 12) * 3 / 4;
    let cost = 12_000 + bytes * 65;
    (remaining, saving, cost)
}

impl Probe {
    pub(super) fn observe(&self, ctx: &Context, head: u32, end: u32, hits: u32) {
        let count = ctx.vm.frame().loop_iteration_count;
        if hits == 0 {
            self.start.set(Some((Instant::now(), count)));
            self.threshold.set(WARMUP);
        } else if hits == 4
            && let Some((start, base)) = self.start.take()
            && count.checked_sub(base) == Some(4)
        {
            let ns = (start.elapsed().as_nanos() / 4).min(u128::from(u32::MAX)) as u32;
            if let Some(left) = remaining(ctx, head, end) {
                let estimate = forecast(end - head, ns, left);
                self.estimate.set(Some(estimate));
                let (_, saving, cost) = estimate;
                if left.saturating_mul(saving) > cost {
                    self.threshold.set(hits);
                } else if left < WARMUP * 2 {
                    // Defer past the predicted final backedge. Cumulative
                    // hits still catch repeated short calls and bad bounds.
                    self.threshold.set(WARMUP.max(hits + left + 1));
                }
            }
        }
    }
}

#[test]
fn same_trip_count_different_cost() {
    let pays = |ns| {
        let (n, g, c) = forecast(160, ns, 27);
        n * g > c
    };
    assert!(!pays(180));
    assert!(pays(1600));
    assert_eq!(forecast(160, u32::MAX, 0).0, 0);
}
