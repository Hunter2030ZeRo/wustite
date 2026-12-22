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
                self.copy_number(dst, a);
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
            Kind::Latin1
            | Kind::Utf16
            | Kind::I8
            | Kind::U8
            | Kind::I16
            | Kind::U16
            | Kind::U32 => {
                self.rex(0, data);
                if kind == Kind::U32 {
                    self.0.extend([0x8b, 0x04, 0x80 | base]); // mov eax,[base+rax*4]
                    self.unsigned_to_number(dst);
                } else {
                    let (opcode, scale) = match kind {
                        Kind::I8 => (0xbe, 0),
                        Kind::U8 | Kind::Latin1 => (0xb6, 0),
                        Kind::I16 => (0xbf, 0x40),
                        Kind::U16 | Kind::Utf16 => (0xb7, 0x40),
                        _ => unreachable!(),
                    };
                    self.0.extend([0x0f, opcode, 0x04, scale | base]); // movsx/movzx eax
                    self.xmm(0xf2, 0x2a, dst, 0);
                }
            }
            Kind::Scratch
            | Kind::F64
            | Kind::Records(_)
            | Kind::Column(_)
            | Kind::F32
            | Kind::I32 => {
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

impl Writer {
    // Only tags 0 and 255 (Number and Boolean) wrap into the range 0..=1.
    // Use DL so a proven array index in EAX survives a primitive copy.
    pub(super) fn primitive_tag(&mut self, src: u8, dst: Option<u8>, fail: &mut Vec<usize>) {
        let offset =
            |r: u8| (std::mem::offset_of!(super::Frame, tags) as u32 + u32::from(r)).to_le_bytes();
        self.0.extend([0x8a, 0x97]);
        self.0.extend(offset(src));
        self.0.extend([0xfe, 0xc2, 0x80, 0xfa, 1]); // inc dl; cmp dl,1
        fail.push(self.jcc(0x87));
        if let Some(d) = dst {
            self.0.extend([0xfe, 0xca, 0x88, 0x97]); // dec dl; mov [tag],dl
            self.0.extend(offset(d));
        }
    }

    pub(super) fn compare_numbers(&mut self, kind: O, dst: u8, lhs: u8, rhs: u8) -> Option<()> {
        let (left, right, condition) = match kind {
            O::GreaterThan => (lhs, rhs, 0x97),
            O::GreaterThanOrEq => (lhs, rhs, 0x93),
            O::LessThan => (rhs, lhs, 0x97),
            O::LessThanOrEq => (rhs, lhs, 0x93),
            O::Eq | O::StrictEq | O::NotEq | O::StrictNotEq => (lhs, rhs, 0x94),
            _ => return None,
        };
        self.0.extend([0x31, 0xc0]);
        self.xmm(0x66, 0x2e, left, right);
        self.0.extend([0x0f, condition, 0xc0]); // setcc al
        if condition == 0x94 {
            // Equality requires both ZF and ordered operands. +0 == -0.
            self.0.extend([0x0f, 0x9b, 0xc2, 0x20, 0xd0]); // setnp dl; and al,dl
            if matches!(kind, O::NotEq | O::StrictNotEq) {
                self.0.extend([0x34, 1]); // xor al,1
            }
        }
        self.xmm(0xf2, 0x2a, dst, 0);
        Some(())
    }
}
