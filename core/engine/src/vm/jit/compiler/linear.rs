//! Immutable scalar definitions shared by inlined leaves and observed paths.
use super::x64::Writer;
pub(super) const LANES: usize = 14;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Op {
    Load(usize),
    Literal(u64),
    Binary(u8, u8, u8),
}

pub(super) fn emit(w: &mut Writer, ops: &[Op], tier: usize, offset: usize) -> [u8; LANES] {
    let mut names = [0u8; LANES];
    let mut emitted = [None; LANES];
    for (index, op) in ops.iter().copied().enumerate() {
        let inst = match op {
            Op::Binary(kind, a, b) => Op::Binary(kind, names[a as usize], names[b as usize]),
            _ => op,
        };
        // Graviton shares inputs and constants. Inferno also shares arithmetic.
        if tier > 0
            && (tier == 2 || !matches!(inst, Op::Binary(..)))
            && let Some(prev) = emitted[..index].iter().position(|v| *v == Some(inst))
        {
            names[index] = prev as u8;
            continue;
        }
        let dst = index as u8;
        names[index] = dst;
        emitted[index] = Some(inst);
        match inst {
            Op::Load(i) => w.scalar(0x10, dst, offset + 8 * i),
            Op::Literal(bits) => w.literal(dst, bits),
            Op::Binary(op, a, b) => w.scalar_binary(op, dst, a, b),
        }
    }
    names
}
