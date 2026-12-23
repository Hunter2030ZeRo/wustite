//! Linux x86-64 `SysV`. Shared byte encoding, local relocations and W^X installation.
use super::super::lowering::SLOTS;
mod pages;
pub(in crate::vm::jit) use pages::{Page, install_text};
const _: () = assert!((SLOTS - 1) * 4 <= i8::MAX as usize);
/// Complete position-independent `SysV` function. Entry is at byte zero.
/// Producing an image requires neither executable memory nor a live VM.
pub(in crate::vm::jit) struct Image(pub(in crate::vm::jit) Vec<u8>, pub(in crate::vm::jit) u8);

pub(in crate::vm::jit) mod isa {
    pub(crate) const SSE41: u8 = 1;
    pub(crate) const AVX: u8 = 2;
    pub(crate) const BMI2: u8 = 4;
    #[cfg(feature = "jit-inferno")]
    pub(crate) const BMI1: u8 = 8;
    #[cfg(feature = "jit-inferno")]
    pub(crate) const AVX2: u8 = 16;

    // Bits are part of the AOT file format. AVX detection includes OS support
    // for saving the extended register state.
    pub(crate) fn host() -> u8 {
        static HOST: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
        *HOST.get_or_init(|| {
            if std::env::var_os("WUSTITE_X64_BASELINE").is_some() {
                return 0;
            }
            let mut bits = 0;
            if std::is_x86_feature_detected!("sse4.1") {
                bits |= SSE41;
            }
            if std::is_x86_feature_detected!("avx") {
                bits |= AVX;
            }
            if std::is_x86_feature_detected!("bmi2") {
                bits |= BMI2;
            }
            #[cfg(feature = "jit-inferno")]
            {
                if std::is_x86_feature_detected!("bmi1") {
                    bits |= BMI1;
                }
                if bits & AVX != 0 && std::is_x86_feature_detected!("avx2") {
                    bits |= AVX2;
                }
            }
            bits
        })
    }
}

impl Image {
    pub(super) fn install(&self) -> Option<Page> {
        if self.1 & !isa::host() != 0 {
            return None;
        }
        install_text(&self.0)
    }
}

#[derive(Default)]
pub(super) struct Writer(pub(super) Vec<u8>, u8);

impl Writer {
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes, 0)
    }
    pub(super) fn finish(self) -> Image {
        Image(self.0, self.1)
    }

    #[cfg(feature = "jit-inferno")]
    pub(super) fn append(&mut self, prefix: &Self) {
        self.0.extend_from_slice(&prefix.0);
        self.1 |= prefix.1;
    }

    #[inline]
    pub(super) fn select(&mut self, feature: u8) -> bool {
        if isa::host() & feature != feature {
            return false;
        }
        self.1 |= feature;
        true
    }

    // Register-only NDS form. lp holds L:pp, W=0. VEX.R/B and vvvv
    // are complemented. X is unused and the two-byte form implies map 0F.
    pub(super) fn vex(&mut self, map: u8, lp: u8, opcode: u8, d: u8, a: u8, b: u8) {
        debug_assert!(d < 16 && a < 16 && b < 16);
        let reg_bit = (!d & 8) << 4;
        let vvvv = ((!a & 15) << 3) | lp;
        if map == 1 && b < 8 {
            self.0.extend([0xc5, reg_bit | vvvv]);
        } else {
            self.0
                .extend([0xc4, reg_bit | 0x40 | ((!b & 8) << 2) | map, vvvv]);
        }
        self.0.extend([opcode, 0xc0 | ((d & 7) << 3) | (b & 7)]);
    }

    pub(super) fn scalar_binary(&mut self, op: u8, d: u8, a: u8, b: u8) {
        if d != a && self.select(isa::AVX) {
            self.vex(1, 3, op, d, a, b);
        } else {
            let tmp = if d == b && a != d { 15 } else { d };
            self.copy_number(tmp, a);
            self.xmm(0xf2, op, tmp, b);
            self.copy_number(d, tmp);
        }
    }
}

impl Writer {
    #[inline]
    pub(super) fn rex(&mut self, reg: u8, rm: u8) {
        let prefix = 0x40 | ((reg >> 3) << 2) | (rm >> 3);
        if prefix != 0x40 {
            self.0.push(prefix);
        }
    }

    pub(super) fn rr(&mut self, opcode: u8, dst: u8, src: u8) {
        self.rex(src, dst);
        self.0.extend([opcode, 0xc0 | ((src & 7) << 3) | (dst & 7)]);
    }

    pub(super) fn mov(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.rr(0x89, dst, src);
        }
    }

    // [rdi + disp8] addresses a slot in the transaction-local scratch frame.
    pub(super) fn mem(&mut self, opcode: u8, r: u8, slot: usize) {
        self.rex(r, 7);
        self.0
            .extend([opcode, 0x47 | ((r & 7) << 3), (slot * 4) as u8]);
    }

    #[inline]
    pub(super) fn jcc(&mut self, condition: u8) -> usize {
        self.0.extend([0x0f, condition, 0, 0, 0, 0]);
        self.0.len() - 4
    }

    // The destination of a loop backedge is already known. No relocation
    // or extra layout pass is needed to select a short conditional jump.
    pub(super) fn backedge(&mut self, condition: u8, head: usize) {
        let distance = self.0.len() + 2 - head;
        if distance <= 128 {
            self.0
                .extend([condition - 0x10, (-(distance as i16)) as u8]);
        } else {
            let at = self.jcc(condition);
            self.bind(at, head);
        }
    }

    pub(super) fn jump(&mut self) -> usize {
        self.0.extend([0xe9, 0, 0, 0, 0]);
        self.0.len() - 4
    }

    #[inline]
    pub(super) fn bind(&mut self, at: usize, target: usize) {
        // All loop images are bounded well below the rel32 range.
        let disp = target as i32 - (at as i32 + 4);
        self.0[at..at + 4].copy_from_slice(&disp.to_le_bytes());
    }
}

impl Writer {
    pub(super) fn trapping_image(mut self, traps: Vec<usize>) -> Image {
        for trap in traps {
            self.bind(trap, self.0.len());
        }
        self.0.extend([0xb8, 0xff, 0xff, 0xff, 0xff, 0xc3]); // return -1
        self.finish()
    }
}

impl Writer {
    #[inline]
    pub(super) fn xmm(&mut self, prefix: u8, op: u8, dst: u8, src: u8) {
        self.0.push(prefix);
        self.rex(dst, src);
        self.0
            .extend([0x0f, op, 0xc0 | ((dst & 7) << 3) | (src & 7)]);
    }

    // Only the low f64 is live. MOVAPD also overwrites the unused upper lane,
    // avoiding MOVSD's dependency on the previous destination register.
    #[inline]
    pub(super) fn copy_number(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.xmm(0x66, 0x28, dst, src);
        }
    }

    #[inline]
    pub(super) fn scalar(&mut self, opcode: u8, reg: u8, offset: usize) {
        self.0.push(0xf2);
        self.rex(reg, 7);
        self.0.extend([0x0f, opcode]);
        let base = 7 | ((reg & 7) << 3);
        match offset {
            0 => self.0.push(base),
            1..=127 => self.0.extend([0x40 | base, offset as u8]),
            _ => {
                self.0.push(0x80 | base);
                self.0.extend((offset as u32).to_le_bytes());
            }
        }
    }

    #[inline]
    pub(super) fn literal(&mut self, dst: u8, bits: u64) {
        if bits == 0 {
            self.xmm(0x66, 0x57, dst, dst);
            return;
        }
        self.0.extend([0x48, 0xb8]); // movabs rax, bits
        self.0.extend(bits.to_le_bytes());
        self.0.extend([
            0x66,
            0x48 | ((dst >> 3) << 2),
            0x0f,
            0x6e,
            0xc0 | ((dst & 7) << 3),
        ]);
    }
}

#[cfg(test)]
#[test]
fn compact_frame_and_branch_encodings_cover_displacement_limits() {
    let mut w = Writer::default();
    w.scalar(0x10, 0, 0);
    w.scalar(0x11, 8, 127);
    w.scalar(0x10, 1, 128);
    assert_eq!(
        w.0,
        [
            0xf2, 0x0f, 0x10, 7, 0xf2, 0x44, 0x0f, 0x11, 0x47, 127, 0xf2, 0x0f, 0x10, 0x8f, 128, 0,
            0, 0
        ]
    );
    w.0.resize(126, 0x90);
    w.backedge(0x82, 0);
    assert_eq!(&w.0[126..], &[0x72, 0x80]);
    w.0.truncate(127);
    w.backedge(0x85, 0);
    assert_eq!(&w.0[127..], &[0x0f, 0x85, 0x7b, 0xff, 0xff, 0xff]);
}
