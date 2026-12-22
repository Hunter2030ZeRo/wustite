//! Number-only specializations. The VM handles coercions and `BigInt` on replay.
use super::{O, Writer};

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
            self.0.extend([
                0xf2,
                0x48 | ((dst >> 3) << 2),
                0x0f,
                0x2a,
                0xc0 | ((dst & 7) << 3),
            ]);
        } else {
            self.xmm(0xf2, 0x2a, dst, 0);
        }
        Some(())
    }
}
