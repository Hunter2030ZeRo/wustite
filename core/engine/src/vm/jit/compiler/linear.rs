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
    emit_tail(w, ops, tier, offset, 0)
}

// A paired branch enters either arm with the comparison operands in XMM0
// and XMM1. The prefix still participates in tier-specific value numbering.
pub(super) fn emit_tail(
    w: &mut Writer,
    ops: &[Op],
    tier: usize,
    offset: usize,
    loaded: usize,
) -> [u8; LANES] {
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
        if index < loaded {
            continue;
        }
        match inst {
            Op::Load(i) => w.scalar(0x10, dst, offset + 8 * i),
            Op::Literal(bits) => w.literal(dst, bits),
            Op::Binary(op, a, b) => w.scalar_binary(op, dst, a, b),
        }
    }
    names
}

/// Link a longer SSA sequence without assigning a permanent XMM register
/// to every definition. Only guard operands and published results have to
/// survive to the end. Keep the short emitter cheap for ordinary leaves.
pub(super) fn linked(
    w: &mut Writer,
    ops: &[Op],
    tier: usize,
    live: impl Iterator<Item = u8>,
) -> Option<Vec<u8>> {
    let mut defs = Vec::with_capacity(ops.len());
    let mut aliases = Vec::with_capacity(ops.len());
    for &op in ops {
        let inst = match op {
            Op::Binary(kind, a, b) => Op::Binary(kind, aliases[a as usize], aliases[b as usize]),
            _ => op,
        };
        let reuse = tier > 0 && (tier == 2 || !matches!(inst, Op::Binary(..)));
        if reuse && let Some(prev) = defs.iter().position(|v| *v == inst) {
            aliases.push(prev as u8);
        } else {
            aliases.push(defs.len() as u8);
            defs.push(inst);
        }
    }
    let mut last: Vec<_> = (0..defs.len()).collect();
    for (i, op) in defs.iter().enumerate() {
        if let &Op::Binary(_, a, b) = op {
            last[a as usize] = i;
            last[b as usize] = i;
        }
    }
    for value in live {
        last[aliases[value as usize] as usize] = defs.len();
    }
    let mut regs = Vec::with_capacity(defs.len());
    let mut until = [0; LANES];
    for (i, op) in defs.into_iter().enumerate() {
        // scalar_binary preserves a dying RHS when it aliases the
        // destination. XMM15 is its reserved scratch register.
        let dst = until.iter().position(|&end| end <= i)?;
        until[dst] = last[i];
        let dst = dst as u8;
        match op {
            Op::Load(slot) => w.scalar(0x10, dst, slot * 8),
            Op::Literal(bits) => w.literal(dst, bits),
            Op::Binary(op, a, b) => w.scalar_binary(op, dst, regs[a as usize], regs[b as usize]),
        }
        regs.push(dst);
    }
    for lane in &mut aliases {
        *lane = regs[*lane as usize];
    }
    Some(aliases)
}
