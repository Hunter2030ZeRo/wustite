//! Number-only specializations. The VM handles coercions and `BigInt` on replay.
use super::{Kind, O, Writer};

impl Writer {
    // Truncating to i64 then taking the low word implements ToUint32 for
    // finite inputs in range. CVTTSD2SI returns i64::MIN for unordered or
    // out-of-range inputs. CMP with 1 overflows exactly for that sentinel.
    fn truncate_word(&mut self, out: u8, src: u8, fail: &mut Vec<usize>) {
        self.0.extend([
            0xf2,
            0x48 | ((out >> 3) << 2) | (src >> 3),
            0x0f,
            0x2c,
            0xc0 | ((out & 7) << 3) | (src & 7),
            0x48 | (out >> 3),
            0x83,
            0xf8 | (out & 7),
            1,
        ]);
        fail.push(self.jcc(0x80));
    }

    pub(super) fn transform(
        &mut self,
        kind: O,
        dst: u8,
        a: u8,
        b: u8,
        fail: &mut Vec<usize>,
    ) -> Option<()> {
        if matches!(kind, O::Pos | O::Neg) {
            if dst != a {
                self.xmm(0xf2, 0x10, dst, a);
            }
            if kind == O::Neg {
                self.literal(15, (-0.0f64).to_bits());
                self.xmm(0x66, 0x57, dst, 15); // xorpd sign bit, including ±0
            }
            return Some(());
        }
        self.truncate_word(0, a, fail);
        match kind {
            O::ToInt32 => {}
            O::BitNot => self.0.extend([0xf7, 0xd0]),
            O::BitOr | O::BitXor | O::BitAnd => {
                self.truncate_word(2, b, fail);
                self.rr(
                    match kind {
                        O::BitOr => 0x09,
                        O::BitXor => 0x31,
                        _ => 0x21,
                    },
                    0,
                    2,
                );
            }
            O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight => {
                self.truncate_word(8, b, fail);
                // CL supplies the low five bits. Preserve the batch count in R8D.
                self.rr(0x87, 1, 8);
                self.0.extend([
                    0xd3,
                    match kind {
                        O::ShiftLeft => 0xe0,
                        O::ShiftRight => 0xf8,
                        _ => 0xe8,
                    },
                ]);
                self.mov(1, 8);
            }
            _ => return None,
        }
        if kind == O::UnsignedShiftRight {
            // Even a zero shift must zero-extend before signed i64 conversion.
            self.rr(0x89, 0, 0);
            self.unsigned_to_number(dst);
        } else {
            self.xmm(0xf2, 0x2a, dst, 0);
        }
        Some(())
    }

    fn unsigned_to_number(&mut self, dst: u8) {
        self.0.extend([
            0xf2,
            0x48 | ((dst >> 3) << 2),
            0x0f,
            0x2a,
            0xc0 | ((dst & 7) << 3),
        ]);
    }

    /// Load from a bounded view using RAX as the index. The integer loads
    /// extend to a full word before conversion. A u32 needs a signed i64
    /// conversion to preserve its upper half.
    pub(super) fn load_element(&mut self, kind: Kind, dst: u8, data: u8) {
        let base = data & 7;
        match kind {
            Kind::I8 | Kind::U8 | Kind::I16 | Kind::U16 | Kind::U32 => {
                self.rex(0, data);
                if kind == Kind::U32 {
                    self.0.extend([0x8b, 0x04, 0x80 | base]); // mov eax,[base+rax*4]
                    self.unsigned_to_number(dst);
                } else {
                    let (opcode, scale) = match kind {
                        Kind::I8 => (0xbe, 0),
                        Kind::U8 => (0xb6, 0),
                        Kind::I16 => (0xbf, 0x40),
                        Kind::U16 => (0xb7, 0x40),
                        _ => unreachable!(),
                    };
                    self.0.extend([0x0f, opcode, 0x04, scale | base]); // movsx/movzx eax
                    self.xmm(0xf2, 0x2a, dst, 0);
                }
            }
            Kind::F64 | Kind::Records(_) | Kind::Column(_) | Kind::F32 | Kind::I32 => {
                let (prefix, opcode, scale) = match kind {
                    Kind::F32 => (0xf3, 0x5a, 0x80),
                    Kind::I32 => (0xf2, 0x2a, 0x80),
                    _ => (0xf2, 0x10, 0xc0),
                };
                self.0.push(prefix);
                self.rex(dst, data);
                self.0
                    .extend([0x0f, opcode, 0x04 | ((dst & 7) << 3), scale | base]);
            }
        }
    }

    // Exact i32 inputs only. Use 64-bit IDIV so MIN % -1 cannot trap.
    // The sign of a zero remainder comes from the dividend, including -0.
    pub(super) fn remainder(&mut self, dst: u8, lhs: u8, rhs: u8, fail: &mut Vec<usize>) {
        for (reg, src) in [(0, lhs), (8, rhs)] {
            self.truncate_word(reg, src, fail);
            self.xmm(0xf2, 0x2a, 15, reg);
            self.xmm(0x66, 0x2e, 15, src);
            fail.push(self.jcc(0x85)); // NaNs already rejected by truncate_word
        }
        self.0.extend([0x45, 0x85, 0xc0]); // test r8d,r8d
        fail.push(self.jcc(0x84));
        self.0.extend([0x48, 0x99, 0x49, 0xf7, 0xf8]); // cqo; idiv r8
        self.xmm(0x66, 0x50, 0, lhs);
        self.xmm(0xf2, 0x2a, dst, 2);
        self.0.extend([0x85, 0xd2]);
        let nonzero = self.jcc(0x85);
        self.0.extend([0xa8, 1]);
        let positive = self.jcc(0x84);
        self.literal(dst, (-0.0f64).to_bits());
        self.bind(nonzero, self.0.len());
        self.bind(positive, self.0.len());
    }
}
