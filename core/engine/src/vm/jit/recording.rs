//! A recording belongs to one synchronous interpreter invocation. Never keep
//! a Context, GC reference or interpreter frame pointer across dispatch.
use super::{
    lowering::MAX_OPS,
    structure_map::{Action, Input, Operation, RegionId},
};
use crate::vm::CallFrame;

pub(in crate::vm) struct Recording {
    code: u64,
    region: RegionId,
    base: u32,
    head: u32,
    tail: u32,
    next: u32,
    pub(super) path: Vec<(u32, u32)>,
}

impl Recording {
    pub(super) fn start(frame: &CallFrame, tail: u32, region: RegionId) -> Self {
        Self {
            code: frame.code_block.debug_id,
            region,
            base: frame.rp,
            head: frame.pc,
            tail,
            next: frame.pc,
            path: Vec::with_capacity(12),
        }
    }

    // Called after normal dispatch. Only forward paths ending in the exact
    // original backedge can close a trace. Calls and other effects abort it.
    pub(in crate::vm) fn observe(&mut self, frame: &CallFrame, pc: u32) -> bool {
        if self.code != frame.code_block.debug_id
            || self.base != frame.rp
            || self.next != pc
            || self.path.len() >= MAX_OPS + 2
        {
            return false;
        }
        let next = frame.pc;
        if pc == self.tail {
            return next == self.head;
        }
        if next <= pc || next > self.tail {
            return false;
        }
        let action = if let Some(map) = frame.code_block.structure_map.full() {
            let Some(f) = map.instruction_fact(pc) else {
                return false;
            };
            f.action
        } else if let Some(region) = frame.code_block.jit_profile.region(self.region) {
            let facts = region.view().instructions;
            let Ok(i) = facts.binary_search_by_key(&pc, |f| f.pc) else {
                return false;
            };
            facts[i].action
        } else {
            super::structure_map::local::action(&frame.code_block, pc)
        };
        if matches!(
            action,
            Action::Call
                | Action::CallZero
                | Action::CallOne
                | Action::CallTwo
                | Action::CallThree
                | Action::Opaque
                | Action::Discard
                | Action::StoreNamed { .. }
                | Action::StoreElement { .. }
                | Action::Push(_)
                | Action::Pop(_)
                | Action::Result(_)
                | Action::Return
                | Action::CheckReturn
        ) {
            return false;
        }
        self.path.push((pc, next));
        self.next = next;
        true
    }
}

/// Keep the straight loop path free of recording. An internal comparison
/// may bypass even an unsupported cold arm.
pub(super) fn has_branch(map: Input<'_>) -> bool {
    let facts = map.instructions;
    let mut body = false;
    for f in facts {
        match f.action {
            Action::Count if body => return false,
            Action::Count => body = true,
            Action::Compute(s)
                if body
                    && map.operation_site(s).is_some_and(|s| {
                        matches!(
                            s.kind,
                            Operation::JumpUnlessLess(_)
                                | Operation::JumpUnlessLessEqual(_)
                                | Operation::JumpUnlessGreater(_)
                                | Operation::JumpUnlessGreaterEqual(_)
                        )
                    }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}
