//! Direct x86-64 SysV emitter. Fixed assignment keeps every slot in a register
//! across the backedge. Only the prologue and successful exit touch memory.
use super::super::lowering::{LIMIT, Op, Plan, SLOTS};
use memmap2::{Mmap, MmapMut};

// RDI = scratch base, ECX = iteration count, EAX = temporary/result.
// No stack use, callee-saved registers, runtime calls or absolute addresses.
const R: [u8; SLOTS] = [2, 6, 8, 9, 10, 11];

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn rex(&mut self, reg: u8, rm: u8) {
        let prefix = 0x40 | ((reg >> 3) << 2) | (rm >> 3);
        if prefix != 0x40 {
            self.0.push(prefix);
        }
    }

    fn rr(&mut self, opcode: u8, dst: u8, src: u8) {
        self.rex(src, dst);
        self.0.extend([opcode, 0xc0 | ((src & 7) << 3) | (dst & 7)]);
    }

    fn mov(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.rr(0x89, dst, src);
        }
    }

    fn transfer(&mut self, opcode: u8, n: usize) {
        for (i, &r) in R.iter().take(n).enumerate() {
            self.rex(r, 7);
            self.0
                .extend([opcode, 0x47 | ((r & 7) << 3), (i * 4) as u8]);
        }
    }

    fn jcc(&mut self, condition: u8) -> usize {
        self.0.extend([0x0f, condition, 0, 0, 0, 0]);
        self.0.len() - 4
    }

    fn bind(&mut self, at: usize, target: usize) {
        // At most 64 ops, each under 32 bytes, so rel32 always fits.
        let disp = target as i32 - (at as i32 + 4);
        self.0[at..at + 4].copy_from_slice(&disp.to_le_bytes());
    }
}

pub(super) fn compile(plan: &Plan) -> Option<Mmap> {
    let mut w = Writer(Vec::with_capacity(80 + 16 * plan.ops.len()));
    let mut traps = Vec::new();
    let mut done = None;
    w.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0x31, 0xc9]); // endbr64, xor ecx,ecx
    w.transfer(0x8b, plan.regs.len());
    let head = w.0.len();
    for &op in &plan.ops {
        match op {
            Op::Set(d, imm) => {
                w.rex(0, R[d]);
                w.0.push(0xb8 + (R[d] & 7));
                w.0.extend(imm.to_le_bytes());
            }
            Op::Mov(d, s) => w.mov(R[d], R[s]),
            Op::Step(d, s, step) => {
                w.mov(R[d], R[s]);
                w.rex(0, R[d]);
                w.0.extend([0x83, 0xc0 | (R[d] & 7), step as u8]); // add r32, imm8
                traps.push(w.jcc(0x80)); // jo
            }
            Op::Add(d, a, b) | Op::Sub(d, a, b) => {
                // Preserve rhs when dst aliases it.
                let out = if d == b && d != a { 0 } else { R[d] };
                w.mov(out, R[a]);
                w.rr(
                    if matches!(op, Op::Add(..)) {
                        0x01
                    } else {
                        0x29
                    },
                    out,
                    R[b],
                );
                traps.push(w.jcc(0x80));
                w.mov(R[d], out);
            }
            Op::ExitGe(a, b) => {
                w.rr(0x39, R[a], R[b]);
                done = Some(w.jcc(0x8d)); // signed jge
            }
        }
    }
    w.0.extend([0xff, 0xc1, 0x81, 0xf9]); // inc ecx, cmp ecx,LIMIT
    w.0.extend(LIMIT.to_le_bytes());
    let again = w.jcc(0x82); // jb
    w.bind(again, head);
    w.bind(done?, w.0.len());
    w.transfer(0x89, plan.regs.len());
    w.0.extend([0x89, 0xc8, 0xc3]); // mov eax,ecx; ret
    for trap in traps {
        w.bind(trap, w.0.len());
    }
    w.0.extend([0xb8, 0xff, 0xff, 0xff, 0xff, 0xc3]); // return -1
    let mut page = MmapMut::map_anon(w.0.len()).ok()?;
    page.copy_from_slice(&w.0);
    page.make_exec().ok()
}
