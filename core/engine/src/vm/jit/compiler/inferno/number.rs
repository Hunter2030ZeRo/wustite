//! Lower a checked Number region to register operations before emitting text.
pub(in crate::vm::jit::compiler) mod batch;
mod reduction;
use super::super::{
    number::{
        Binary, Frame, Inst, Kernel, Kind, N, O, Unary, VIEWS, View,
        optimize::{hoist, reduce_checks},
    },
    x64::{Image, Writer, isa},
};
use std::mem::offset_of;
// SysV volatile GPRs. R8D is reserved for division and EDX for remainder.
const VIEW_BASE: [u8; VIEWS] = [9, 10, 11, 6];

pub(in crate::vm::jit::compiler) fn compile(kernel: Kernel<'_>) -> Option<Image> {
    let prefix = if let Some(word) = kernel.word {
        let mut w = Writer::default();
        word.emit(&mut w);
        w
    } else {
        reduction::prefix(kernel).unwrap_or_default()
    };
    let joins = kernel.facts.joins;
    let mut ops = kernel.ops.to_vec();
    let checks = reduce_checks(kernel, &mut ops, joins);
    let prelude = hoist(kernel.width, &mut ops);
    let mut reuse_index = 0;
    let mut eax = None;
    let mut available = [None; N];
    for (i, op) in ops.iter_mut().enumerate() {
        if joins & (1 << i) != 0 {
            available.fill(None);
            eax = None;
        }
        if matches!(op, Inst::StoreIndex(..)) {
            eax = None;
        }
        let Some(d) = op.destination() else { continue };
        // Strict IEEE: same opcode and operand order, no reassociation.
        if let Inst::Math(kind, _, a, b) = *op
            && let Some(s) = available.iter().position(|e| *e == Some((kind, a, b)))
        {
            *op = Inst::Move(d, s as u8);
        }
        for e in &mut available {
            if matches!(e, Some((_, a, b)) if *a == d || *b == d) {
                *e = None;
            }
        }
        available[d as usize] = match *op {
            Inst::Math(kind, _, a, b) if d != a && d != b => Some((kind, a, b)),
            _ => None,
        };
        // EAX can carry a proven exact nonnegative key to the next view.
        // Each view still has its own length check. Narrow and unsigned integer loads clobber EAX.
        eax = match *op {
            Inst::Index(_, view, key) => {
                if eax == Some(key) {
                    reuse_index |= 1 << i;
                }
                (key != d
                    && matches!(
                        kernel.arrays[view as usize].1,
                        Kind::F64 | Kind::F32 | Kind::I32 | Kind::Records(_) | Kind::Column(_)
                    ))
                .then_some(key)
            }
            Inst::Word(O::BitAnd, _, _, mask) if mask >= 0 => Some(d),
            Inst::Rem(_, _, k) => (k as u32).is_power_of_two().then_some(d),
            Inst::Word(..)
            | Inst::Compare(..)
            | Inst::Binary(..)
            | Inst::Unary(..)
            | Inst::CompareNames(..)
            | Inst::CompareUnits(..)
            | Inst::Boolean(..)
            | Inst::Not(..)
            | Inst::Unit(..)
            | Inst::Set(..)
            | Inst::Math(O::Rem, ..) => None,
            Inst::Math(kind, ..) if kind.is_numeric_transform() => None,
            _ => eax.filter(|s| *s != d),
        };
    }

    let k = Kernel {
        ops: &ops,
        checks: &checks,
        ..kernel
    };
    let program = select(k, joins, reuse_index)?;
    emit(k, &prefix, &prelude, &program)
}

// A label refers to the original operation even after copy elimination.
// Tags always use VM slots. Every floating operand below names a physical XMM.
enum Machine {
    Label(usize),
    AndNot {
        tmp: u8,
        input: u8,
        mask: u8,
        dst: u8,
    },
    Copy(u8, u8),
    Primitive(u8, u8),
    Tag(u8, u8),
    Literal(u8, u64),
    Load(u8, usize),
    Store(u8),
    Binary(u8, u8, u8, u8),
    Transform(O, u8, u8, u8),
    Intrinsic(Binary, u8, u8, u8),
    Unary(Unary, u8, u8),
    Not(u8, u8, u8),
    Compare(O, u8, u8, u8),
    Remainder(u8, u8, u8),
    Word(O, u8, u8, i32),
    Modulo(u8, u8, i32),
    Index(u8),
    ZeroIndex,
    Read(u8, u8),
    Write(u8, u8),
    Test(u8, u8, bool, usize),
    Truth(u8, u8, bool, usize),
    Jump(usize),
    Fail,
}

// Each alias points directly to a register containing the last definition.
// Evacuate borrowers before overwriting a register. At a merge only the
// fallthrough needs copies, the taken edge already has canonical homes.
struct Homes([u8; N]);
impl Homes {
    fn flush(&mut self, out: &mut Vec<Machine>, clobber: Option<u8>) {
        for (i, source) in self.0.iter_mut().enumerate() {
            let d = i as u8;
            if d != *source && clobber.is_none_or(|r| r == *source) {
                out.push(Machine::Copy(d, *source));
                *source = d;
            }
        }
    }
}

fn select(k: Kernel<'_>, entries: u128, reuse_index: u128) -> Option<Vec<Machine>> {
    use Machine as M;
    let mut out = Vec::with_capacity(k.ops.len() * 3);
    let mut homes = Homes(std::array::from_fn(|s| s as u8));
    for (i, &op) in k.ops.iter().enumerate() {
        if entries & (1 << i) != 0
            || matches!(
                op,
                Inst::Truth(..) | Inst::Unless(..) | Inst::UnlessUnits(..) | Inst::Jump(_)
            )
        {
            homes.flush(&mut out, None);
        }
        out.push(M::Label(i));
        if let Some(d) = op.destination() {
            homes.flush(&mut out, Some(d));
        }
        let reg = |s: u8| homes.0[s as usize];
        let mut alias = None;
        match op {
            Inst::Nop | Inst::Intrinsic(..) | Inst::TypeOfNumber(..) | Inst::NumberLiteral(..) => {}
            Inst::Move(_, s) if k.roots & (1 << s) != 0 => {}
            Inst::Move(_, s) | Inst::Project(_, s) => alias = Some(reg(s)),
            Inst::CopyPrimitive(d, s) => {
                out.push(M::Primitive(d, s));
                alias = Some(reg(s));
            }
            Inst::Set(d, bits) => out.push(M::Literal(d, bits)),
            Inst::Boolean(d, b) | Inst::CompareNames(b, d, ..) => {
                out.push(M::Literal(d, f64::from(u8::from(b)).to_bits()));
            }
            Inst::Unit(d, u) => out.push(M::Literal(d, f64::from(u).to_bits())),
            Inst::Field(d, f) => out.push(M::Load(d, offset_of!(Frame, fields) + 8 * f as usize)),
            Inst::ReadBack(d) => out.push(M::Load(d, offset_of!(Frame, property))),
            Inst::StoreField(s) => out.push(M::Store(reg(s))),
            Inst::Binary(op, d, a, b) => out.push(M::Intrinsic(op, d, reg(a), reg(b))),
            Inst::Unary(op, d, s) => out.push(M::Unary(op, d, reg(s))),
            Inst::Not(d, s) => out.push(M::Not(d, s, reg(s))),
            Inst::Math(O::Rem, d, a, b) => out.push(M::Remainder(d, reg(a), reg(b))),
            Inst::Math(kind, d, a, b) if kind.is_numeric_transform() => {
                let (a, b) = (reg(a), reg(b));
                // After copy allocation, fuse only adjacent instructions on
                // the same edge. Keep both labels and run both guards first.
                if kind == O::BitAnd
                    && entries & (1 << i) == 0
                    && a != b
                    && let [.., M::Transform(O::BitNot, tmp, input, _), M::Label(_)] =
                        out.as_slice()
                    && (*tmp == a || *tmp == b)
                    && isa::host() & isa::BMI1 != 0
                {
                    let fused = M::AndNot {
                        tmp: *tmp,
                        input: *input,
                        mask: if *tmp == a { b } else { a },
                        dst: d,
                    };
                    out.remove(out.len() - 2);
                    out.push(fused);
                } else {
                    out.push(M::Transform(kind, d, a, b));
                }
            }
            Inst::Math(kind, d, a, b) => {
                let opcode = match kind {
                    O::Inc | O::Add => 0x58,
                    O::Dec | O::Sub => 0x5c,
                    O::Mul => 0x59,
                    O::Div => 0x5e,
                    _ => return None,
                };
                let a = reg(a);
                let b = if matches!(kind, O::Inc | O::Dec) {
                    14
                } else {
                    reg(b)
                };
                out.push(M::Binary(opcode, d, a, b));
            }
            Inst::Compare(kind, d, a, b) | Inst::CompareUnits(kind, d, a, b) => {
                out.push(M::Compare(kind, d, reg(a), reg(b)));
            }
            Inst::Word(kind, d, src, imm) => out.push(M::Word(kind, d, reg(src), imm)),
            Inst::Rem(d, key, n) => out.push(M::Modulo(d, reg(key), n)),
            Inst::Index(d, v, key) => {
                if reuse_index & (1 << i) == 0 {
                    out.push(if k.facts.indices.zero & (1 << i) != 0 {
                        M::ZeroIndex
                    } else {
                        M::Index(reg(key))
                    });
                }
                out.push(M::Read(d, v));
            }
            Inst::StoreIndex(s, v, key) => {
                out.push(if k.facts.indices.zero & (1 << i) != 0 {
                    M::ZeroIndex
                } else {
                    M::Index(reg(key))
                });
                out.push(M::Write(reg(s), v));
            }
            Inst::Unless(a, b, eq, t) | Inst::UnlessUnits(a, b, eq, t) => {
                out.push(M::Test(reg(a), reg(b), eq, t));
            }
            Inst::Truth(s, truth, t) => out.push(M::Truth(s, reg(s), truth, t)),
            Inst::Jump(t) => out.push(M::Jump(t)),
            Inst::Exit => out.push(M::Fail),
        }
        if let Some(d) = op.destination() {
            // Tag-only definitions leave the previous payload untouched.
            if !matches!(
                op,
                Inst::Intrinsic(..) | Inst::TypeOfNumber(..) | Inst::NumberLiteral(..)
            ) && !matches!(op, Inst::Move(_, s) if k.roots & (1 << s) != 0)
            {
                homes.0[d as usize] = alias.unwrap_or(d);
            }
            if let Some(tag) = k.checks[i].tag {
                out.push(M::Tag(d, tag));
            }
        }
    }
    homes.flush(&mut out, None);
    Some(out)
}

// RIP-relative literals keep RAX available for exact indices and make
// the same bytes usable in a relocated AOT image. Preserve all IEEE bits.
#[derive(Default)]
struct Pool(Vec<(u64, Vec<usize>)>);
impl Pool {
    fn load(&mut self, w: &mut Writer, d: u8, bits: u64) {
        if bits == 0 {
            w.xmm(0x66, 0x57, d, d);
            return;
        }
        w.0.push(0xf2);
        w.rex(d, 0);
        w.0.extend([0x0f, 0x10, 0x05 | ((d & 7) << 3)]);
        let at = w.0.len();
        w.0.extend([0; 4]);
        if let Some((_, refs)) = self.0.iter_mut().find(|(v, _)| *v == bits) {
            refs.push(at);
        } else {
            self.0.push((bits, vec![at]));
        }
    }
    fn finish(self, w: &mut Writer) {
        for (bits, refs) in self.0 {
            for at in refs {
                w.bind(at, w.0.len());
            }
            w.0.extend(bits.to_le_bytes());
        }
    }
}

fn emit(
    kernel: Kernel<'_>,
    prefix: &Writer,
    prelude: &[Inst],
    program: &[Machine],
) -> Option<Image> {
    use Machine as M;
    let mut w = Writer::new(Vec::with_capacity(prefix.0.len() + 128 + program.len() * 9));
    let mut pool = Pool::default();
    let mut fail = Vec::new();
    let mut links = Vec::new();
    let mut labels = vec![0; kernel.ops.len() + 1];
    w.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0x31, 0xc9]);
    w.append(prefix);
    for (view, &r) in VIEW_BASE.iter().take(kernel.arrays.len()).enumerate() {
        w.view_base(view as u8, r);
    }
    for r in 0..kernel.slots {
        w.scalar(0x10, r as u8, offset_of!(Frame, values) + 8 * r);
    }
    for &inst in prelude {
        match inst {
            Inst::Set(d, bits) => pool.load(&mut w, d, bits),
            Inst::Field(d, f) => w.scalar(0x10, d, offset_of!(Frame, fields) + 8 * f as usize),
            _ => return None,
        }
    }
    if program.iter().any(|m| matches!(m, M::Binary(_, _, _, 14))) {
        pool.load(&mut w, 14, 1f64.to_bits());
    }
    let head = w.0.len();
    for ins in program {
        match *ins {
            M::Label(i) => {
                labels[i] = w.0.len();
                w.check_tags(kernel.ops[i], kernel.checks[i], &mut fail);
            }
            M::AndNot {
                tmp,
                input,
                mask,
                dst,
            } => {
                assert!(w.select(isa::BMI1));
                w.truncate_word(0, input, &mut fail);
                w.truncate_word(2, mask, &mut fail);
                // Preserve the complemented VM temporary at batch exits,
                // without a second checked conversion from f64 to integer.
                if tmp != dst {
                    w.mov(8, 0);
                    w.0.extend([0x41, 0xf7, 0xd0]);
                    w.xmm(0xf2, 0x2a, tmp, 8);
                }
                w.vex(2, 0, 0xf2, 0, 0, 2); // andn eax,eax,edx
                w.xmm(0xf2, 0x2a, dst, 0);
            }
            M::Primitive(d, s) => w.primitive_tag(s, Some(d), &mut fail),
            M::Tag(d, t) => w.number_tag(d, t),
            M::Copy(d, s) => w.copy_number(d, s),
            M::Literal(d, bits) => pool.load(&mut w, d, bits),
            M::Load(d, offset) => w.scalar(0x10, d, offset),
            M::Store(s) => w.scalar(0x11, s, offset_of!(Frame, property)),
            M::Binary(op, d, a, b) => w.scalar_binary(op, d, a, b),
            M::Transform(op, d, a, b) => w.transform(op, d, a, b, &mut fail)?,
            M::Intrinsic(op, d, a, b) => w.binary_math(op, d, a, b, &mut fail),
            M::Unary(op, d, s) => w.unary_number(op, d, s, &mut fail),
            M::Not(d, slot, s) => w.logical_not(d, slot, s, &mut fail),
            M::Compare(op, d, a, b) => w.compare_numbers(op, d, a, b)?,
            M::Remainder(d, a, b) => w.remainder(d, a, b, &mut fail),
            M::Word(kind, d, src, imm) => w.word_immediate(kind, d, src, imm, &mut fail)?,
            M::Modulo(d, key, n) => w.positive_remainder(d, key, n, &mut fail),
            M::ZeroIndex => w.rr(0x31, 0, 0),
            M::Index(key) => w.exact_index(key, &mut fail),
            M::Read(d, v) => {
                w.check_length(v, &mut fail);
                w.read_view(kernel.arrays[v as usize].1, d, v, VIEW_BASE[v as usize])?;
            }
            M::Write(s, v) => {
                let Kind::Scratch(format) = kernel.arrays[v as usize].1 else {
                    return None;
                };
                w.check_length(v, &mut fail);
                w.store_element(format, s, VIEW_BASE[v as usize], &mut fail)?;
            }
            M::Test(a, b, eq, t) => {
                w.xmm(0x66, 0x2e, a, b);
                links.push((w.jcc(if eq { 0x82 } else { 0x86 }), t));
            }
            M::Truth(slot, s, truth, t) => {
                w.primitive_tag(slot, None, &mut fail);
                w.xmm(0x66, 0x57, 15, 15);
                w.xmm(0x66, 0x2e, s, 15);
                links.push((w.jcc(if truth { 0x85 } else { 0x84 }), t));
            }
            M::Jump(t) => links.push((w.jump(), t)),
            M::Fail => fail.push(w.jump()),
        }
    }
    labels[kernel.ops.len()] = w.0.len();
    w.0.extend([0xff, 0xc1, 0x3b, 0x8f]);
    w.0.extend((offset_of!(Frame, limit) as u32).to_le_bytes());
    w.backedge(0x82, head);
    for (at, t) in links {
        w.bind(
            at,
            if t == usize::MAX {
                w.0.len()
            } else {
                *labels.get(t)?
            },
        );
    }
    let dirty = kernel
        .ops
        .iter()
        .filter_map(|op| op.destination())
        .fold(0u16, |mask, d| mask | (1 << d));
    for r in 0..kernel.slots {
        if dirty & (1 << r) != 0 {
            w.scalar(0x11, r as u8, offset_of!(Frame, values) + 8 * r);
        }
    }
    w.mov(0, 1);
    w.0.push(0xc3);
    for at in fail {
        w.bind(at, w.0.len());
    }
    w.mov(0, 1);
    w.0.extend([0xf7, 0xd0, 0xc3]);
    pool.finish(&mut w);
    Some(w.finish())
}

#[cfg(test)]
#[test]
fn four_views_use_distinct_bases_and_reconvert_after_byte_load() {
    use crate::vm::jit::{compiler::number::Checks, lowering::LIMIT};
    type Entry = unsafe extern "C" fn(*mut Frame) -> i32;
    let arrays = [
        (0, Kind::F64),
        (0, Kind::F32),
        (0, Kind::U8),
        (0, Kind::I32),
    ];
    let ops = [
        Inst::Unless(1, 0, false, usize::MAX),
        Inst::Index(2, 0, 0),
        Inst::Index(3, 1, 0),
        Inst::Index(4, 2, 0),
        Inst::Index(5, 3, 0),
        Inst::Math(O::Inc, 0, 0, 0),
    ];
    let checks = ops.map(|op| Checks::new(op, 0, 0, &arrays));
    let kernel = Kernel {
        word: None,
        facts: &crate::vm::jit::compiler::number::optimize::LoopFacts::from_ops(
            &ops,
            6,
            0,
            arrays.len(),
        ),
        slots: 6,
        width: 6,
        roots: 0,
        arrays: &arrays,
        ops: &ops,
        checks: &checks,
    };
    let page = compile(kernel).unwrap().install().unwrap();
    let doubles = [1.25f64, -0.0];
    let floats = [2.5f32, 3.5];
    let bytes = [7u8, 8];
    let integers = [10i32, -11];
    let mut frame = Frame {
        limit: LIMIT as u32,
        ..Frame::default()
    };
    frame.values[1] = 2.;
    frame.views = [
        doubles.as_ptr().cast(),
        floats.as_ptr().cast(),
        bytes.as_ptr(),
        integers.as_ptr().cast(),
    ]
    .map(|data| View { data, len: 2 });
    // SAFETY: page implements the Number ABI. Each view points to two live
    // elements of the declared kind for the duration of this call.
    let count = unsafe { std::mem::transmute::<*const u8, Entry>(page.as_ptr())(&raw mut frame) };
    assert_eq!(count, 2);
    assert_eq!(frame.values[2].to_bits(), (-0.0f64).to_bits());
    assert_eq!(frame.values[3..6], [3.5, 8., -11.]);
}
