//! Straight-line ToInt32/ToUint32 reuse. Only the low 32 bits are known.
//! XMM values and VM tags remain authoritative at exits and guard failures.
use super::{Inst, N, O, Writer};
use crate::vm::jit::compiler::x64::isa;

#[derive(Default)]
pub(super) struct Words {
    // Bitsets of XMM slots with the same low word as each register.
    eax: u16,
    r8: u16,
    literals: [Option<u32>; N],
}

impl Words {
    pub(super) fn join(&mut self, width: usize) {
        self.eax = 0;
        self.r8 = 0;
        // Only the hoisted constants above the kernel width dominate joins.
        self.literals[..width].fill(None);
    }

    pub(super) fn forget(&mut self, d: u8) {
        self.eax &= !(1 << d);
        self.r8 &= !(1 << d);
        self.literals[d as usize] = None;
    }

    pub(super) fn record(&mut self, op: Inst) {
        // Only these instructions are known to leave both GPRs untouched.
        match op {
            Inst::Move(..)
            | Inst::CopyPrimitive(..)
            | Inst::Nop
            | Inst::Math(O::Add | O::Sub | O::Mul | O::Div | O::Inc | O::Dec, ..)
            | Inst::Unless(..)
            | Inst::UnlessUnits(..) => {}
            _ => {
                self.eax = 0;
                self.r8 = 0;
            }
        }
        let Some(d) = op.destination() else { return };
        let dst = 1 << d;
        match op {
            Inst::Move(_, s) | Inst::CopyPrimitive(_, s) => {
                for reg in [&mut self.eax, &mut self.r8] {
                    *reg = (*reg & !dst) | (((*reg >> s) & 1) << d);
                }
                self.literals[d as usize] = self.literals[s as usize];
            }
            _ => {
                self.forget(d);
                if let Inst::Set(_, bits) = op {
                    // Match the checked i64 truncation, including its sentinel.
                    let n = f64::from_bits(bits);
                    self.literals[d as usize] =
                        (n > i64::MIN as f64 && n < -(i64::MIN as f64)).then_some(n as i64 as u32);
                }
            }
        }
    }

    pub(super) fn emit(&mut self, w: &mut Writer, op: Inst, fail: &mut Vec<usize>) -> Option<()> {
        let (kind, d, mut a, mut b) = match op {
            Inst::Word(kind, d, a, _) => (kind, d, a, a),
            Inst::Math(kind, d, a, b) => (kind, d, a, b),
            _ => return None,
        };
        if matches!(kind, O::BitOr | O::BitAnd | O::BitXor) && self.eax & (1 << b) != 0 {
            std::mem::swap(&mut a, &mut b);
        }
        if self.eax & (1 << a) == 0 {
            if self.r8 & (1 << a) != 0 {
                w.mov(0, 8);
            } else if let Some(value) = self.literals[a as usize] {
                w.0.push(0xb8); // mov eax,imm32
                w.0.extend(value.to_le_bytes());
            } else {
                w.truncate_word(0, a, fail);
            }
        }
        if let Inst::Word(_, _, _, imm) = op {
            w.word_immediate_eax(kind, d, imm)?;
        } else {
            let rhs = if a == b || matches!(kind, O::ToInt32 | O::BitNot) {
                0
            } else {
                if self.r8 & (1 << b) == 0 {
                    w.truncate_word(8, b, fail);
                    self.r8 = 1 << b;
                }
                8
            };
            w.word_registers(kind, d, rhs)?;
            if matches!(kind, O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight)
                && isa::host() & isa::BMI2 == 0
            {
                self.r8 = 0;
            }
        }
        self.forget(d);
        self.eax = 1 << d;
        Some(())
    }
}

#[test]
fn checked_operands_survive_copies_but_not_joins_or_clobbers() {
    let mut words = Words::default();
    let mut w = Writer::default();
    let mut fail = Vec::new();
    words
        .emit(&mut w, Inst::Math(O::BitAnd, 2, 0, 1), &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 2);
    words.record(Inst::Move(3, 2));
    words.record(Inst::CopyPrimitive(4, 1));
    words.record(Inst::Math(O::Add, 1, 1, 2));
    words
        .emit(&mut w, Inst::Math(O::BitXor, 3, 3, 4), &mut fail)
        .unwrap();
    words
        .emit(&mut w, Inst::Word(O::BitOr, 5, 3, 7), &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 2);
    words
        .emit(&mut w, Inst::Math(O::BitOr, 6, 5, 1), &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 3);
    words.record(Inst::Set(8, (-17f64).to_bits()));
    words.record(Inst::Move(2, 8));
    words
        .emit(&mut w, Inst::Math(O::ShiftLeft, 3, 2, 0), &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 4);
    words.join(8);
    words
        .emit(&mut w, Inst::Math(O::BitAnd, 3, 2, 0), &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 6);
    words.record(Inst::Rem(5, 3, 17));
    words
        .emit(&mut w, Inst::Math(O::BitAnd, 3, 3, 0), &mut fail)
        .unwrap();
    assert_eq!(fail.len(), 8);
}
