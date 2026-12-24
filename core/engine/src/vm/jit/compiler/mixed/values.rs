//! Side-effect-free expressions of the current induction variable. Calculate
//! into private scratch; only the original site can publish a value, after
//! rechecking both live operands. A previous JS operation can invalidate them.
use super::{Input, O, Writer};
use crate::vm::jit::structure_map::OperationSite;

pub(in crate::vm::jit::compiler) const CAPACITY: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::vm::jit::compiler) enum Source {
    Index,
    Bound,
    Literal(i32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::vm::jit::compiler) struct Expression {
    pub(in crate::vm::jit::compiler) kind: O,
    pub(in crate::vm::jit::compiler) rhs: Source,
}

impl Source {
    pub(super) fn resolve(self, index: i32, bound: i32) -> i32 {
        match self {
            Self::Index => index,
            Self::Bound => bound,
            Self::Literal(n) => n,
        }
    }
}

impl Expression {
    pub(super) fn read(map: Input<'_>, op: &OperationSite, index: u32, bound: u32) -> Option<Self> {
        if op.lhs.register != index
            || !matches!(
                op.kind,
                O::Add
                    | O::Sub
                    | O::Mul
                    | O::Div
                    | O::BitAnd
                    | O::BitOr
                    | O::BitXor
                    | O::ShiftLeft
                    | O::ShiftRight
                    | O::UnsignedShiftRight
            )
        {
            return None;
        }
        let arg = op.rhs?;
        let rhs = if arg.register == index {
            Source::Index
        } else if arg.register == bound {
            Source::Bound
        } else {
            Source::Literal(map.value(arg.value?)?.int32?.singleton()?)
        };
        Some(Self { kind: op.kind, rhs })
    }

    pub(in crate::vm::jit::compiler) fn scalar(self) -> Option<u8> {
        match self.kind {
            O::Add => Some(0x58),
            O::Sub => Some(0x5c),
            O::Mul => Some(0x59),
            O::Div => Some(0x5e),
            _ => None,
        }
    }

    pub(in crate::vm::jit::compiler) fn emit_word(self, w: &mut Writer, d: u8) -> Option<()> {
        w.mov(0, 12);
        match self.rhs {
            Source::Literal(imm) => w.word_immediate_eax(self.kind, Some(d), imm),
            Source::Index => w.word_registers(self.kind, Some(d), 0),
            Source::Bound => w.word_registers(self.kind, Some(d), 13),
        }
    }
}
