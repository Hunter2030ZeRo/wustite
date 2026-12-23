//! Number-only specializations. The VM handles coercions and `BigInt` on replay.
use super::{Kind, O, TypedArrayKind, Writer};

impl Writer {
    // Truncating to i64 then taking the low word implements ToUint32 for
    // finite inputs in range. CVTTSD2SI returns i64::MIN for unordered or
    // out-of-range inputs. CMP with 1 overflows exactly for that sentinel.
    pub(in crate::vm::jit::compiler) fn truncate_word(
        &mut self,
        out: u8,
        src: u8,
        fail: &mut Vec<usize>,
    ) {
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

    pub(in crate::vm::jit::compiler) fn word_immediate(
        &mut self,
        kind: O,
        dst: u8,
        src: u8,
        imm: i32,
        fail: &mut Vec<usize>,
    ) -> Option<()> {
        self.truncate_word(0, src, fail);
        self.word_immediate_eax(kind, Some(dst), imm)
    }

    pub(in crate::vm::jit::compiler) fn word_immediate_eax(
        &mut self,
        kind: O,
        dst: Option<u8>,
        imm: i32,
    ) -> Option<()> {
        match kind {
            O::BitAnd | O::BitOr | O::BitXor => {
                self.0.push(match kind {
                    O::BitAnd => 0x25,
                    O::BitOr => 0x0d,
                    _ => 0x35,
                });
                self.0.extend(imm.to_le_bytes());
            }
            O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight => {
                let count = imm as u8 & 31;
                if count != 0 {
                    self.0.extend([
                        0xc1,
                        match kind {
                            O::ShiftLeft => 0xe0,
                            O::ShiftRight => 0xf8,
                            _ => 0xe8,
                        },
                        count,
                    ]);
                } else if dst.is_some() && kind == O::UnsignedShiftRight {
                    self.rr(0x89, 0, 0); // clear bits 32..63 for >>> 0
                }
            }
            _ => return None,
        }
        let Some(dst) = dst else { return Some(()) };
        // Break the legacy conversion's dependency on the old high lane.
        self.xmm(0x66, 0x57, dst, dst);
        if kind == O::UnsignedShiftRight {
            self.unsigned_to_number(dst, 0);
        } else {
            self.xmm(0xf2, 0x2a, dst, 0);
        }
        Some(())
    }

    pub(in crate::vm::jit::compiler) fn transform(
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
        let rhs = match kind {
            O::BitOr | O::BitXor | O::BitAnd => {
                self.truncate_word(2, b, fail);
                2
            }
            O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight if a != b => {
                self.truncate_word(8, b, fail);
                8
            }
            _ => 0,
        };
        self.word_registers(kind, Some(dst), rhs)
    }

    // EAX holds the checked left operand and receives the result. A shift
    // without BMI2 also clobbers R8D to preserve the live batch counter.
    pub(in crate::vm::jit::compiler) fn word_registers(
        &mut self,
        kind: O,
        dst: Option<u8>,
        rhs: u8,
    ) -> Option<()> {
        match kind {
            O::ToInt32 => {}
            O::BitNot => self.0.extend([0xf7, 0xd0]),
            O::BitOr | O::BitXor | O::BitAnd => {
                self.rr(
                    match kind {
                        O::BitOr => 0x09,
                        O::BitXor => 0x31,
                        _ => 0x21,
                    },
                    0,
                    rhs,
                );
            }
            O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight => {
                if !self.bmi_shift(kind, 0, 0, rhs) {
                    self.mov(8, rhs);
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
            }
            _ => return None,
        }
        let Some(dst) = dst else { return Some(()) };
        if kind == O::UnsignedShiftRight {
            // Even a zero shift must zero-extend before signed i64 conversion.
            self.rr(0x89, 0, 0);
            self.unsigned_to_number(dst, 0);
        } else {
            self.xmm(0xf2, 0x2a, dst, 0);
        }
        Some(())
    }

    // SHLX/SARX/SHRX mask the count to five bits without touching ECX.
    pub(in crate::vm::jit::compiler) fn bmi_shift(
        &mut self,
        kind: O,
        dst: u8,
        value: u8,
        count: u8,
    ) -> bool {
        let pp = match kind {
            O::ShiftLeft => 1,
            O::ShiftRight => 2,
            O::UnsignedShiftRight => 3,
            _ => return false,
        };
        if !self.select(super::isa::BMI2) {
            return false;
        }
        self.vex(2, pp, 0xf7, dst, count, value);
        true
    }

    // Convert a zero-extended u32 via signed i64.
    pub(in crate::vm::jit::compiler) fn unsigned_to_number(&mut self, dst: u8, src: u8) {
        self.0.extend([
            0xf2,
            0x48 | ((dst >> 3) << 2) | (src >> 3),
            0x0f,
            0x2a,
            0xc0 | ((dst & 7) << 3) | (src & 7),
        ]);
    }

    /// Load from a bounded view using RAX as the index. The integer loads
    /// extend to a full word before conversion. A u32 needs a signed i64
    /// conversion to preserve its upper half.
    pub(in crate::vm::jit::compiler) fn load_element(&mut self, kind: Kind, dst: u8, data: u8) {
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
                    self.unsigned_to_number(dst, 0);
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
            Kind::Scratch(_) => unreachable!("scratch format resolved before emission"),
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

    // The bounds-checked index stays in RAX. R8 holds integer conversions
    // so neither the index nor the cached view bases are clobbered.
    pub(in crate::vm::jit::compiler) fn store_element(
        &mut self,
        format: TypedArrayKind,
        src: u8,
        data: u8,
        fail: &mut Vec<usize>,
    ) -> Option<()> {
        use TypedArrayKind as T;
        let base = data & 7;
        match format {
            T::Float32 | T::Float64 => {
                let (prefix, reg, scale) = if format == T::Float32 {
                    self.xmm(0xf2, 0x5a, 15, src); // cvtsd2ss
                    (0xf3, 15, 0x80)
                } else {
                    (0xf2, src, 0xc0)
                };
                self.0.push(prefix);
                self.rex(reg, data);
                self.0
                    .extend([0x0f, 0x11, 0x04 | ((reg & 7) << 3), scale | base]);
            }
            T::Int8 | T::Uint8 | T::Uint8Clamped | T::Int16 | T::Uint16 | T::Int32 | T::Uint32 => {
                if format == T::Uint8Clamped {
                    // Clamp NaN and negative values to zero before rounding.
                    self.0.extend([0x45, 0x31, 0xc0]); // xor r8d,r8d
                    self.xmm(0x66, 0x57, 15, 15);
                    self.xmm(0x66, 0x2e, src, 15);
                    let zero = self.jcc(0x86); // unordered or <= 0
                    self.0.extend([0x41, 0xb8, 0xff, 0, 0, 0]);
                    self.xmm(0xf2, 0x2a, 15, 8);
                    self.xmm(0x66, 0x2e, src, 15);
                    let max = self.jcc(0x83);
                    self.xmm(0xf2, 0x2d, 8, src); // cvtsd2si, ties to even
                    self.bind(zero, self.0.len());
                    self.bind(max, self.0.len());
                } else {
                    self.truncate_word(8, src, fail);
                }
                let (opcode, scale) = match format.element_size() {
                    1 => (0x88, 0),
                    2 => {
                        self.0.push(0x66);
                        (0x89, 0x40)
                    }
                    4 => (0x89, 0x80),
                    _ => return None,
                };
                self.rex(8, data);
                self.0.extend([opcode, 0x04, scale | base]);
            }
            _ => return None,
        }
        Some(())
    }

    // Exact i32 inputs only. Use 64-bit IDIV so MIN % -1 cannot trap.
    // The sign of a zero remainder comes from the dividend, including -0.
    pub(in crate::vm::jit::compiler) fn remainder(
        &mut self,
        dst: u8,
        lhs: u8,
        rhs: u8,
        fail: &mut Vec<usize>,
    ) {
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
    // Moves can also carry tag 254 (one UTF-16 unit). Numeric truth
    // checks must reject that tag, since even the NUL string is truthy.
    // Use DL so a proven array index in EAX survives a primitive copy.
    pub(in crate::vm::jit::compiler) fn primitive_tag(
        &mut self,
        src: u8,
        dst: Option<u8>,
        fail: &mut Vec<usize>,
    ) {
        let offset =
            |r: u8| (std::mem::offset_of!(super::Frame, tags) as u32 + u32::from(r)).to_le_bytes();
        self.0.extend([0x8a, 0x97]);
        self.0.extend(offset(src));
        let bias = if dst.is_some() { 2 } else { 1 };
        self.0.extend([0x80, 0xc2, bias, 0x80, 0xfa, bias]); // add dl,bias; cmp dl,bias
        fail.push(self.jcc(0x87));
        if let Some(d) = dst {
            self.0.extend([0x80, 0xea, bias, 0x88, 0x97]); // sub dl,bias; mov [tag],dl
            self.0.extend(offset(d));
        }
    }

    pub(in crate::vm::jit::compiler) fn compare_numbers(
        &mut self,
        kind: O,
        dst: u8,
        lhs: u8,
        rhs: u8,
    ) -> Option<()> {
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

impl Writer {
    pub(in crate::vm::jit::compiler) fn binary_math(
        &mut self,
        op: super::Binary,
        dst: u8,
        a: u8,
        b: u8,
        fail: &mut Vec<usize>,
    ) {
        use super::Binary;
        if op == Binary::Imul {
            self.truncate_word(0, a, fail);
            self.truncate_word(2, b, fail);
            self.0.extend([0x0f, 0xaf, 0xc2]); // imul eax,edx, wrapping low 32 bits
            self.xmm(0xf2, 0x2a, dst, 0);
            return;
        }
        self.extremum(op == Binary::Min, dst, a, b);
    }

    // MINSD and MAXSD select the second operand on ties and unordered
    // inputs. Resolve signed zero with OR/AND and propagate NaN with ADD.
    pub(in crate::vm::jit::compiler) fn extremum(&mut self, min: bool, d: u8, a: u8, b: u8) {
        let (a, b) = if d == b { (b, a) } else { (a, b) };
        self.copy_number(d, a);
        self.xmm(0x66, 0x2e, d, b);
        let special = self.jcc(0x84);
        self.xmm(0xf2, if min { 0x5d } else { 0x5f }, d, b);
        let done = self.jump();
        self.bind(special, self.0.len());
        let unordered = self.jcc(0x8a);
        self.xmm(0x66, if min { 0x56 } else { 0x54 }, d, b);
        let equal = self.jump();
        self.bind(unordered, self.0.len());
        self.xmm(0xf2, 0x58, d, b);
        self.bind(done, self.0.len());
        self.bind(equal, self.0.len());
    }
}
