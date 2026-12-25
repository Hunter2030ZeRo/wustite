//! `SysV`: RDI points to the row table, ESI counts rows, EDX holds the
//! initial index or RDX points to the slot indices. XMM0 carries the sum.
use super::super::x64::{Page, Writer};
use super::{Body, Field, Op, Plan};

impl Plan {
    pub(in crate::vm::jit::compiler) fn emit<const LANES: u8>(&self) -> Option<Page> {
        let mut w = Writer::new(vec![0xf3, 0x0f, 0x1e, 0xfa]);
        if let Body::Typed { kind, .. } = self.body {
            return super::typed::emit(kind, LANES, w);
        }
        if LANES > 1
            && let Body::Reduce { fields, .. } = &self.body
        {
            for k in 0..fields.len() as u8 {
                w.0.extend([0x44, 0x8b, 0x42 + (k << 3), 4 * k]); // r8d..r11d = slot
            }
        }
        let head = w.0.len();
        for lane in 0..LANES {
            w.0.extend([0x48, 0x8b, 0x47, lane * 8]); // rax = row
            match &self.body {
                Body::Typed { .. } => return None,
                Body::Create { fields, .. } => {
                    for (i, &field) in fields.iter().enumerate() {
                        let offset = (i * 8) as u8;
                        match field {
                            Field::Index if LANES == 4 && lane != 0 => {
                                w.0.extend([0x8d, 0x4a, lane, 0x89, 0x48, offset]);
                            }
                            Field::Index => w.0.extend([0x89, 0x50, offset]),
                            Field::Constant(k) => {
                                w.0.extend([0xc7, 0x40, offset]);
                                w.0.extend(k.to_le_bytes());
                            }
                            Field::Add(k) => {
                                let delta =
                                    k.wrapping_add(if LANES == 4 { i32::from(lane) } else { 0 });
                                if LANES > 1 && i8::try_from(delta).is_ok() {
                                    w.0.extend([0x8d, 0x4a, delta as u8]);
                                } else {
                                    w.0.extend([0x8d, 0x8a]);
                                    w.0.extend(delta.to_le_bytes());
                                }
                                w.0.extend([0x89, 0x48, offset]);
                            }
                            Field::Mul(k) => {
                                if LANES > 1 && i8::try_from(k).is_ok() {
                                    w.0.extend([0x6b, 0xca, k as u8]);
                                } else {
                                    w.0.extend([0x69, 0xca]);
                                    w.0.extend(k.to_le_bytes());
                                }
                                if LANES == 4 && lane != 0 {
                                    w.0.extend([0x81, 0xc1]);
                                    w.0.extend(k.wrapping_mul(i32::from(lane)).to_le_bytes());
                                }
                                w.0.extend([0x89, 0x48, offset]);
                            }
                        }
                    }
                    if LANES != 4 {
                        w.0.extend([0xff, 0xc2]);
                    }
                }
                Body::Reduce { fields, .. } => {
                    for (k, &(op, _)) in fields.iter().enumerate() {
                        let dst = if k == 0 { 0x0c } else { 0x14 };
                        if LANES == 1 {
                            w.0.extend([0x8b, 0x4a, 4 * k as u8]); // ecx = slot
                            w.0.extend([0xf2, 0x0f, 0x2a, dst, 0xc8]);
                        } else {
                            w.0.extend([0xf2, 0x42, 0x0f, 0x2a, dst, 0xc0 + 8 * k as u8]);
                        }
                        if k != 0 {
                            let op = match op {
                                Op::Add => 0x58,
                                Op::Sub => 0x5c,
                                Op::Mul => 0x59,
                                _ => return None,
                            };
                            w.0.extend([0xf2, 0x0f, op, 0xca]);
                        }
                    }
                    w.0.extend([0xf2, 0x0f, 0x58, 0xc1]);
                }
            }
        }
        if LANES == 4 && matches!(self.body, Body::Create { .. }) {
            w.0.extend([0x83, 0xc2, LANES]);
        }
        w.0.extend([0x48, 0x83, 0xc7, 8 * LANES, 0x83, 0xee, LANES]);
        w.backedge(0x85, head);
        w.0.push(0xc3);
        w.finish().install()
    }
}
