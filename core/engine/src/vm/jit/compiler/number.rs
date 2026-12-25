//! Transactional Number regions. Each batch borrows its indexed inputs only
//! during the native call. The executable never embeds GC addresses.
pub(super) use crate::vm::jit::structure_map::Operation as O;
pub(crate) mod array;
pub(super) mod inline;
mod math;
pub(super) use math::{Binary, Unary};
mod numeric;
mod stack;
mod stores;
mod text;
mod word;
use word::WordLoop;
#[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
mod trial;
#[cfg(feature = "jit-graviton")]
use super::graviton;
#[cfg(feature = "jit-inferno")]
use super::inferno;
use super::snakedance;
use super::x64::Page;
use super::{
    super::lowering::{LIMIT, MAX_OPS},
    x64::{Writer, isa},
};
#[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
use crate::vm::jit::runtime::Promotion;
use crate::{
    Context, JsValue,
    builtins::{
        array_buffer::BufferObject,
        typed_array::{TypedArray, TypedArrayKind},
    },
    object::IndexedProperties,
    vm::jit::{
        LoopStats,
        structure_map::{Action, Input, ValueOrigin as V},
    },
};
use inline::{Guard, Key};
use std::mem::{offset_of, size_of};
use stores::Sink;

pub(super) const N: usize = 14; // XMM14 and XMM15 are scratch.
pub(super) const VIEWS: usize = 4;
const FIELDS: usize = 8;
const NUMBER_NAME: u8 = u8::MAX - 2;
pub(super) const UNIT: u8 = u8::MAX - 1;
pub(super) const BOOLEAN: u8 = u8::MAX;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct View {
    pub(super) data: *const u8,
    pub(super) len: u64,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Frame {
    pub(super) values: [f64; N],
    // Zero denotes a Number. Small positive tags identify roots or rows.
    pub(super) tags: [u8; N],
    pub(super) fields: [f64; FIELDS],
    pub(super) views: [View; VIEWS],
    pub(super) last: [u32; VIEWS],
    pub(super) scratch: View,
    pub(super) property: f64,
    pub(super) limit: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    F64,
    F32,
    I32,
    U32,
    I16,
    U16,
    I8,
    U8,
    Scratch(TypedArrayKind),
    Latin1,
    Utf16,
    Records(Key),
    Column(u32),
}

#[derive(Clone, Copy)]
pub(super) enum Inst {
    Set(u8, u64),
    Boolean(u8, bool),
    Not(u8, u8),
    Unit(u8, u16),
    Intrinsic(u8, u8),
    Unary(Unary, u8, u8),
    Binary(Binary, u8, u8, u8),
    NumberLiteral(u8),
    TypeOfNumber(u8),
    CompareNames(bool, u8, u8, u8),
    Exit,
    CompareUnits(O, u8, u8, u8),
    Compare(O, u8, u8, u8),
    Truth(u8, bool, usize),
    CopyPrimitive(u8, u8),
    Move(u8, u8),
    Project(u8, u8),
    Field(u8, u8),
    ReadBack(u8),
    StoreField(u8),
    StoreIndex(u8, u8, u8),
    Index(u8, u8, u8),
    Rem(u8, u8, i32),
    // The other operand has a singleton range in the structure map.
    Word(O, u8, u8, i32),
    Math(O, u8, u8, u8),
    Unless(u8, u8, bool, usize),
    UnlessUnits(u8, u8, bool, usize),
    Jump(usize),
    Nop,
}

impl Inst {
    fn unit_output(self, views: &[(u8, Kind)]) -> Option<u8> {
        match self {
            Self::Unit(d, _) => Some(d),
            Self::Index(d, v, _) if matches!(views[v as usize].1, Kind::Latin1 | Kind::Utf16) => {
                Some(d)
            }
            _ => None,
        }
    }

    pub(super) fn destination(self) -> Option<u8> {
        match self {
            Self::Boolean(d, _)
            | Self::Intrinsic(d, _)
            | Self::Binary(_, d, ..)
            | Self::Unary(_, d, _)
            | Self::NumberLiteral(d)
            | Self::TypeOfNumber(d)
            | Self::CompareNames(_, d, ..)
            | Self::Not(d, _)
            | Self::Unit(d, _)
            | Self::CopyPrimitive(d, _)
            | Self::Compare(_, d, ..)
            | Self::CompareUnits(_, d, ..)
            | Self::Set(d, _)
            | Self::Move(d, _)
            | Self::ReadBack(d)
            | Self::Field(d, _)
            | Self::Index(d, ..)
            | Self::Math(_, d, ..)
            | Self::Word(_, d, ..)
            | Self::Rem(d, ..)
            | Self::Project(d, _) => Some(d),
            _ => None,
        }
    }
}

// Freeze the mixed-slot checks and output tag once, after inlining and
// register assignment. An object projection must keep its original VM tag.
#[derive(Clone, Copy)]
pub(super) struct Checks {
    // A directly preceding mask left a nonnegative index in EAX.
    pub(super) masked_index: bool,
    pub(super) inputs: [Option<u8>; 2],
    pub(super) tag: Option<u8>,
}

impl Checks {
    pub(super) fn new(op: Inst, roots: u16, tagged: u16, arrays: &[(u8, Kind)]) -> Self {
        let inputs = match op {
            Inst::Binary(_, _, a, b)
            | Inst::Compare(_, _, a, b)
            | Inst::Math(_, _, a, b)
            | Inst::Unless(a, b, _, _) => [Some(a), (a != b).then_some(b)],
            Inst::Move(_, s) if roots & (1 << s) == 0 => [Some(s), None],
            Inst::Unary(_, _, v) | Inst::TypeOfNumber(v) | Inst::StoreField(v) => [Some(v), None],
            Inst::StoreIndex(v, _, k) => [Some(v), Some(k)],
            Inst::Word(_, _, k, _) | Inst::Rem(_, k, _) | Inst::Index(_, _, k) => [Some(k), None],
            _ => [None, None],
        }
        .map(|r| r.filter(|s| tagged & (1 << s) != 0));
        let tag = match op {
            Inst::Intrinsic(_, tag) => Some(tag),
            Inst::NumberLiteral(_) | Inst::TypeOfNumber(_) => Some(NUMBER_NAME),
            Inst::CompareNames(..)
            | Inst::Compare(..)
            | Inst::CompareUnits(..)
            | Inst::Boolean(..)
            | Inst::Not(..) => Some(BOOLEAN),
            Inst::Unit(..) => Some(UNIT),
            Inst::Index(_, v, _) if matches!(arrays[v as usize].1, Kind::Latin1 | Kind::Utf16) => {
                Some(UNIT)
            }
            Inst::Move(_, s) if roots & (1 << s) != 0 => Some(s + 1),
            Inst::Index(_, v, _) if matches!(arrays[v as usize].1, Kind::Records(_)) => {
                Some(N as u8 + 1 + v)
            }
            Inst::Binary(_, d, ..)
            | Inst::Unary(_, d, _)
            | Inst::Move(d, _)
            | Inst::Index(d, ..)
            | Inst::Set(d, _)
            | Inst::ReadBack(d)
            | Inst::Field(d, _)
            | Inst::Project(d, _)
            | Inst::Math(_, d, ..)
            | Inst::Word(_, d, ..)
            | Inst::Rem(d, ..)
                if tagged & (1 << d) != 0 =>
            {
                Some(0)
            }
            _ => None,
        };
        Self {
            inputs,
            tag,
            masked_index: false,
        }
    }
}

pub(in crate::vm::jit) struct Plan {
    word: Option<WordLoop>,
    #[cfg(feature = "jit-graviton")]
    facts: optimize::LoopFacts,
    checks: Box<[Checks]>,
    regs: Vec<usize>,
    ops: Vec<Inst>,
    fields: Vec<(u8, Key)>,
    guard: Option<Guard>,
    math: Option<math::Guard>,
    text: Option<text::Method>,
    concat: Option<text::Concat>,
    stack: Option<u32>,
    sink: Option<Sink>,
    width: usize,
    arrays: Vec<(u8, Kind)>,
    bindings: Vec<(u8, u32)>,
    roots: u16,
    tagged: u16,
}

type BatchResult = (u32, [(usize, JsValue); N], usize, bool);

pub(in crate::vm::jit) struct NumberCode {
    plan: Plan,
    executable: Executable,
    #[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
    trial: Option<Box<trial::Trial>>,
    #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
    pub(in crate::vm::jit) promotion: Promotion,
    pub(in crate::vm::jit) stats: LoopStats,
}

impl Plan {
    // Cold plans use the same structure map as JIT. Methods and fields
    // are resolved from the target block and guarded on every live entry.
    pub(in crate::vm::jit) fn read(
        block: &crate::vm::CodeBlock,
        map: Input<'_>,
        ctx: Option<&Context>,
    ) -> Option<Self> {
        let site = &map;
        let facts = map.instructions;
        let (tail, body) = facts.split_last()?;
        if tail.action != Action::Jump(site.head) || body.len() > MAX_OPS + 1 {
            return None;
        }
        #[cfg(feature = "jit-number-bench")]
        if site.summary.calls > 0 && std::env::var_os("WUSTITE_NO_INLINE").is_some() {
            return None;
        }
        let mut regs = Vec::new();
        let mut slot = |r: u32| -> Option<u8> {
            if r >= block.register_count {
                return None;
            }
            let r = r as usize;
            if let Some(i) = regs.iter().position(|x| *x == r) {
                return Some(i as u8);
            }
            if regs.len() == N {
                return None;
            }
            regs.push(r);
            Some((regs.len() - 1) as u8)
        };
        let mut replacements = Vec::new();
        let mut math = None;
        let mut math_temps = 0;
        let mut call = None;
        let mut text = None;
        let mut concat = None;
        let mut stack = None;
        let mut roots = 0u16;
        let mut arrays = Vec::new();
        if site.summary.calls > 0 {
            if let Some(calls) = math::Calls::read(block, map, ctx) {
                replacements = calls.lower(body.len(), &mut slot)?;
                math_temps = calls.temps;
                math = Some(calls.guard);
            } else if site.summary.calls == 2 {
                replacements.resize(body.len(), None);
                let base = stack::lower(ctx?, map, &mut replacements, &mut slot)?;
                roots |= 1 << slot(base)?;
                stack = Some(base);
            } else {
                let leaf = map.leaf_call()?;
                if let Some((method, receiver, kind)) = text::Method::read(block, ctx, map, leaf) {
                    let root = slot(receiver)?;
                    roots |= 1 << root;
                    arrays.push((root, kind));
                    replacements.resize(body.len(), None);
                    method.lower(leaf, &mut replacements, &mut slot)?;
                    text = Some(method);
                } else if leaf.callee_at >= 5
                    && let Action::Compute(site) = facts[leaf.callee_at - 2].action
                    && let O::Named(ic) = map.operation_site(site)?.kind
                    && block.ic.get(ic as usize)?.name == crate::js_string!("concat")
                {
                    replacements.resize(body.len(), None);
                    let (join, receiver, kind) =
                        text::Concat::lower(ctx?, map, leaf, &mut replacements, &mut slot)?;
                    let root = slot(receiver)?;
                    roots |= 1 << root;
                    arrays.push((root, kind));
                    text = Some(text::Method::Concat);
                    concat = Some(join);
                } else {
                    call = Some(leaf);
                }
            }
        }
        let mut ops = Vec::with_capacity(body.len());
        let mut fields = Vec::new();

        let mut bindings = Vec::new();
        let mut sink = None;
        let mut writes = 0u16;
        let (mut tested, mut counted, mut special) = (false, false, false);
        let mut return_end = 0;
        for (pos, f) in body.iter().enumerate() {
            // Keep the bytecode-to-label mapping even for a cold return arm.
            // Every entry replays the unfinished iteration in the interpreter.
            if pos < return_end {
                ops.push(Inst::Exit);
                continue;
            }
            if let Some(Some(inst)) = replacements.get(pos) {
                if let Some(dst) = inst.destination() {
                    writes |= 1 << dst;
                }
                special = true;
                ops.push(*inst);
                continue;
            }
            let forward = |pc: u32| {
                if pc <= f.pc || pc > site.tail {
                    return None;
                }
                facts.binary_search_by_key(&pc, |x| x.pc).ok()
            };
            let inst = match f.action {
                Action::Push(_) | Action::CallOne | Action::CallTwo | Action::CallThree
                    if call.is_some() =>
                {
                    Inst::Nop
                }
                Action::Pop(r) if call.is_some_and(|c| c.result_at == pos) => {
                    let c = call?;
                    let d = slot(r)?;
                    slot(c.argument)?;
                    for arg in [c.second, c.third].into_iter().flatten() {
                        slot(arg)?;
                    }
                    writes |= 1 << d;
                    special = true;
                    Inst::Nop
                }
                Action::StoreNamed { object, value, .. }
                | Action::StoreElement { object, value, .. }
                    if counted
                        && sink.is_none()
                        && math.is_none()
                        && text.is_none()
                        && call.is_none_or(|c| pos > c.result_at) =>
                {
                    ctx?;
                    let mut root = slot(object)?;
                    // A temporary base may be a copy of the loop-invariant receiver.
                    // Only accept straight-line control leading to the store.
                    if ops.iter().any(|i| {
                        matches!(
                            i,
                            Inst::Jump(_)
                                | Inst::Truth(.., 0..=MAX_OPS)
                                | Inst::Unless(.., 0..=MAX_OPS)
                                | Inst::UnlessUnits(.., 0..=MAX_OPS)
                        )
                    }) {
                        return None;
                    }
                    if writes & (1 << root) != 0 {
                        let Inst::Move(_, src) = ops
                            .iter()
                            .rev()
                            .copied()
                            .find(|op| op.destination() == Some(root))?
                        else {
                            return None;
                        };
                        root = src;
                    }
                    roots |= 1 << root;
                    special = true;
                    let src = slot(value)?;
                    match f.action {
                        Action::StoreNamed { name, .. } => {
                            sink = Some(Sink::Field(root as usize, name));
                            Inst::StoreField(src)
                        }
                        Action::StoreElement { key, .. } if arrays.len() < VIEWS => {
                            sink = Some(Sink::Array(root as usize));
                            arrays.push((root, Kind::Scratch(TypedArrayKind::Float64)));
                            Inst::StoreIndex(src, (arrays.len() - 1) as u8, slot(key)?)
                        }
                        _ => return None,
                    }
                }
                Action::Count if tested && !counted => {
                    counted = true;
                    Inst::Nop
                }
                Action::Jump(pc) if counted => Inst::Jump(forward(pc)?),
                Action::Define(v) => {
                    let v = map.value(v)?;
                    if matches!(v.origin, V::Global(_))
                        || (matches!(v.origin, V::Binding(_))
                            && call
                                .is_some_and(|c| c.callee_at == pos + 1 && c.callee == v.register))
                    {
                        let c = call?;
                        if c.callee_at != pos + 1 || c.callee != v.register {
                            return None;
                        }
                        ops.push(Inst::Nop);
                        continue;
                    }
                    let d = slot(v.register)?;
                    if let V::Binding(index) = v.origin {
                        // GetName can be elided only when the register already
                        // contains the exact lexical value at every entry.
                        bindings.push((d, index));
                        roots |= 1 << d;
                        ops.push(Inst::Nop);
                        continue;
                    }
                    writes |= 1 << d;
                    match v.origin {
                        V::Move(src) => Inst::Move(d, slot(src.register)?),
                        V::Literal(index) => {
                            let crate::vm::Constant::String(text) =
                                block.constants.get(index as usize)?
                            else {
                                return None;
                            };
                            special = true;
                            if *text == crate::js_string!("number") {
                                Inst::NumberLiteral(d)
                            } else if text.len() == 1 {
                                Inst::Unit(d, text.code_unit_at(0)?)
                            } else {
                                return None;
                            }
                        }
                        V::Boolean(value) => {
                            special = true;
                            Inst::Boolean(d, value)
                        }
                        V::NumberBits(bits) => {
                            special = true;
                            Inst::Set(d, bits)
                        }
                        V::Integer(x) => Inst::Set(d, f64::from(x).to_bits()),
                        _ => return None,
                    }
                }
                Action::Compute(s) => {
                    let op = map.operation_site(s)?;
                    let lhs = slot(op.lhs.register)?;
                    let rhs = match op.rhs {
                        Some(reg) => Some(slot(reg.register)?),
                        None => None,
                    };
                    let unit_comparison = ops
                        .last()
                        .and_then(|i| i.unit_output(&arrays))
                        .is_some_and(|d| d == lhs || Some(d) == rhs);
                    if let Some(v) = op.output {
                        let dst = slot(map.value(v)?.register)?;
                        writes |= 1 << dst;
                        match op.kind {
                            O::Named(_) | O::Length(_) | O::Element => {
                                special = true;
                                // rows[i][key] or obj[key]. Only accept a direct
                                // copy from a loop-invariant primitive string.
                                if op.kind == O::Element
                                    && let Some(key) =
                                        op.rhs.and_then(|v| v.value).and_then(|v| map.value(v))
                                    && let V::Move(source) = key.origin
                                    && pos > 0
                                    && key.pc == facts[pos - 1].pc
                                    && ctx.is_some_and(|c| {
                                        c.vm.get_register(source.register as usize).is_string()
                                    })
                                {
                                    let key_slot = slot(source.register)?;
                                    roots |= 1 << key_slot;
                                    let dynamic = Key::Dynamic(source.register);
                                    if let [.., Inst::Index(row, view, _), Inst::Move(_, _)] =
                                        ops.as_slice()
                                        && *row == lhs
                                        && op
                                            .lhs
                                            .value
                                            .and_then(|v| map.value(v))
                                            .is_some_and(|v| v.pc == facts[pos - 2].pc)
                                        && !ops[..pos - 2]
                                            .iter()
                                            .any(|i| matches!(i,Inst::Index(_,v,_) if v==view))
                                        && matches!(arrays[*view as usize].1, Kind::F64)
                                    {
                                        arrays[*view as usize].1 = Kind::Records(dynamic);
                                        ops.push(Inst::Project(dst, lhs));
                                        continue;
                                    }
                                    let receiver = map.value(op.lhs.value?)?;
                                    let V::Move(base) = receiver.origin else {
                                        return None;
                                    };
                                    if pos < 2
                                        || receiver.pc != facts[pos - 2].pc
                                        || fields.len() >= FIELDS
                                    {
                                        return None;
                                    }
                                    let root = slot(base.register)?;
                                    roots |= 1 << root;
                                    fields.push((root, dynamic));
                                    ops.push(Inst::Field(dst, (fields.len() - 1) as u8));
                                    continue;
                                }
                                // Fuse only a direct element -> field use in one
                                // basic block. No branch may enter the second op.
                                if matches!(op.kind, O::Named(_) | O::Length(_))
                                    && let Some(Inst::Index(row, view, _)) = ops.last().copied()
                                    && row == lhs
                                    && op
                                        .lhs
                                        .value
                                        .and_then(|v| map.value(v))
                                        .is_some_and(|v| v.pc == facts[ops.len() - 1].pc)
                                {
                                    arrays[view as usize].1 = Kind::Records(Key::Caller(op.kind));
                                    ops.push(Inst::Project(dst, lhs));
                                    continue;
                                }
                                // A locally proven copy may alias an immutable
                                // receiver, even when Boa later reuses its slot.
                                let root = match op.lhs.value.and_then(|v| map.value(v)) {
                                    Some(v) if v.pc >= site.head => match v.origin {
                                        V::Move(src) => src.register,
                                        V::Binding(_) => op.lhs.register,
                                        _ => return None,
                                    },
                                    _ => op.lhs.register,
                                };
                                let reg = slot(root)?;
                                roots |= 1 << reg;
                                if op.kind == O::Element {
                                    let element_kind = match ctx {
                                        Some(ctx) => kind(ctx.vm.get_register(root as usize))?,
                                        None => Kind::F64,
                                    };
                                    // A later field projection changes the view kind.
                                    // Only share raw numeric reads that cannot be fused.
                                    let projection = matches!(facts[pos+1].action, Action::Compute(s)
                                        if map.operation_site(s).is_some_and(|op| matches!(op.kind,O::Named(_) | O::Length(_))));
                                    let existing = if projection || call.is_some() {
                                        None
                                    } else {
                                        arrays.iter().position(|v| *v == (reg, element_kind))
                                    };
                                    let view_index = if let Some(i) = existing {
                                        i
                                    } else {
                                        if arrays.len() >= VIEWS {
                                            return None;
                                        }
                                        arrays.push((reg, element_kind));
                                        arrays.len() - 1
                                    };
                                    Inst::Index(dst, view_index as u8, rhs?)
                                } else {
                                    if fields.len() >= FIELDS {
                                        return None;
                                    }
                                    fields.push((reg, Key::Caller(op.kind)));
                                    Inst::Field(dst, (fields.len() - 1) as u8)
                                }
                            }
                            O::TypeOf if dst == lhs => {
                                special = true;
                                Inst::TypeOfNumber(dst)
                            }
                            O::Eq | O::StrictEq | O::NotEq | O::StrictNotEq
                                if matches!(
                                    ops.last(),
                                    Some(Inst::TypeOfNumber(_) | Inst::NumberLiteral(_))
                                ) =>
                            {
                                // Both tags are checked at the comparison, even at a join.
                                Inst::CompareNames(
                                    matches!(op.kind, O::Eq | O::StrictEq),
                                    dst,
                                    lhs,
                                    rhs?,
                                )
                            }
                            O::LogicalNot => {
                                special = true;
                                Inst::Not(dst, lhs)
                            }
                            kind if kind.is_comparison() => {
                                special = true;
                                if unit_comparison {
                                    Inst::CompareUnits(kind, dst, lhs, rhs?)
                                } else {
                                    Inst::Compare(kind, dst, lhs, rhs?)
                                }
                            }
                            O::Rem => {
                                special = true;
                                match op.rhs?.value.and_then(|v| map.value(v)).map(|v| v.origin) {
                                    Some(V::Integer(divisor)) if divisor > 0 => {
                                        Inst::Rem(dst, lhs, divisor)
                                    }
                                    _ => Inst::Math(O::Rem, dst, lhs, rhs?),
                                }
                            }
                            kind if kind.is_numeric_transform() => {
                                special = true;
                                let constant = |v: crate::vm::jit::structure_map::ValueUse| {
                                    map.value(v.value?)?.int32?.singleton()
                                };
                                let immediate = match kind {
                                    O::BitAnd | O::BitOr | O::BitXor => constant(op.rhs?)
                                        .map(|x| (lhs, x))
                                        .or_else(|| Some((rhs?, constant(op.lhs)?))),
                                    O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight => {
                                        constant(op.rhs?).map(|x| (lhs, x))
                                    }
                                    _ => None,
                                };
                                if let Some((src, imm)) = immediate {
                                    Inst::Word(kind, dst, src, imm)
                                } else {
                                    Inst::Math(kind, dst, lhs, rhs.unwrap_or(lhs))
                                }
                            }
                            O::Inc | O::Dec => Inst::Math(op.kind, dst, lhs, lhs),
                            O::Add | O::Sub | O::Mul | O::Div => {
                                special |= matches!(op.kind, O::Mul | O::Div);
                                Inst::Math(op.kind, dst, lhs, rhs?)
                            }
                            _ => return None,
                        }
                    } else if let O::JumpIf(pc, truth) = op.kind {
                        special = true;
                        let target = if !tested && pc == site.end {
                            tested = true;
                            usize::MAX
                        } else if counted {
                            forward(pc)?
                        } else {
                            return None;
                        };
                        if target != usize::MAX
                            && call.is_none()
                            && matches!(&body[pos + 1..target], [.., ret, jump]
                                if ret.action == Action::Return && jump.action == Action::Jump(pc))
                        {
                            return_end = target;
                        }
                        Inst::Truth(lhs, truth, target)
                    } else {
                        let rhs = rhs?;
                        // UCOMISD signals unordered via CF and ZF. Compare
                        // greater-than or greater-or-equal, swapping as needed.
                        let (x, y, equal, pc) = match op.kind {
                            O::JumpUnlessLess(pc) => (rhs, lhs, false, pc),
                            O::JumpUnlessLessEqual(pc) => (rhs, lhs, true, pc),
                            O::JumpUnlessGreater(pc) => (lhs, rhs, false, pc),
                            O::JumpUnlessGreaterEqual(pc) => (lhs, rhs, true, pc),
                            _ => return None,
                        };
                        let t = if !tested && pc == site.end {
                            tested = true;
                            usize::MAX
                        } else if counted {
                            forward(pc)?
                        } else {
                            return None;
                        };
                        if unit_comparison {
                            Inst::UnlessUnits(x, y, equal, t)
                        } else {
                            Inst::Unless(x, y, equal, t)
                        }
                    }
                }
                _ => return None,
            };
            ops.push(inst);
        }
        if regs.len() + math_temps > N {
            return None;
        }
        let mut width = if math_temps == 0 { regs.len() } else { N };
        let guard = if let Some(c) = call {
            let mut expansion = inline::Expansion {
                input: map,
                ctx: ctx?,
                body,
                regs: &regs,
                ops: &mut ops,
                fields: &mut fields,
                arrays: &mut arrays,
                roots: &mut roots,
                writes,
                width: &mut width,
            };
            Some(expansion.expand(c)?)
        } else {
            None
        };
        if !counted || roots & writes != 0 || !special || ops.len() > MAX_OPS + 1 {
            return None;
        }
        if let Some(target) = sink {
            // A changing key could alias a transactional write on reentry.
            if fields.iter().any(|(_, k)| matches!(k, Key::Dynamic(_))) {
                return None;
            }
            target.bind(ctx?, &regs, &mut ops, &fields, &mut arrays)?;
        }
        // Never treat an object alias as an IEEE value. Numeric writes
        // clear the tag and every numeric use of a mixed slot checks it.
        let mut tagged = roots;
        // A temporary in the untaken arm may still contain undefined at
        // the next function entry. Its first numeric write clears the tag.
        let joins = ops.iter().any(|i| match i {
            Inst::Jump(_) => true,
            Inst::Unless(.., t) | Inst::UnlessUnits(.., t) | Inst::Truth(.., t) => *t != usize::MAX,
            _ => false,
        });
        if joins {
            tagged |= writes;
        }
        #[cfg(feature = "jit-graviton")]
        let mut facts = optimize::Builder::default();
        for (position, &op) in ops.iter().enumerate() {
            #[cfg(not(feature = "jit-graviton"))]
            let _ = position;
            #[cfg(feature = "jit-graviton")]
            facts.record(position, op, roots, arrays.len());
            if let Inst::CompareUnits(_, _, a, b) | Inst::UnlessUnits(a, b, ..) = op {
                tagged |= (1 << a) | (1 << b);
            }
            if let Inst::Index(d, v, _) = op
                && matches!(
                    arrays[v as usize].1,
                    Kind::Records(_) | Kind::Latin1 | Kind::Utf16
                )
            {
                tagged |= 1 << d;
            }
            if let Inst::Move(d, s) = op
                && roots & (1 << s) != 0
            {
                tagged |= 1 << d;
            }
        }
        // A comparison may flow through moves and branch joins. Keep the
        // type in the private frame so a Boolean can never become a JS Number.
        if ops.iter().any(|i| {
            matches!(
                i,
                Inst::Intrinsic(..)
                    | Inst::NumberLiteral(_)
                    | Inst::TypeOfNumber(_)
                    | Inst::Truth(..)
                    | Inst::Compare(..)
                    | Inst::CompareUnits(..)
                    | Inst::Boolean(..)
                    | Inst::Not(..)
                    | Inst::Unit(..)
            )
        }) {
            tagged |= writes;
            for op in &mut ops {
                match *op {
                    Inst::Truth(src, ..) | Inst::Not(_, src) => tagged |= 1 << src,
                    Inst::Move(dst, src) if roots & (1 << src) == 0 => {
                        tagged |= (1 << src) | (1 << dst);
                        *op = Inst::CopyPrimitive(dst, src);
                    }
                    _ => {}
                }
            }
        }
        let checks = ops
            .iter()
            .enumerate()
            .map(|(i, &op)| {
                let mut check = Checks::new(op, roots, tagged, &arrays);
                if !joins
                    && i != 0
                    && let Inst::Index(_, _, key) | Inst::StoreIndex(_, _, key) = op
                    && let Inst::Word(O::BitAnd, d, _, 0..) = ops[i - 1]
                {
                    check.masked_index = key == d;
                }
                check
            })
            .collect();
        let word = if roots == 0
            && guard.is_none()
            && arrays.is_empty()
            && sink.is_none()
            && ops.iter().any(|op| {
                matches!(
                    op,
                    Inst::Word(..)
                        | Inst::Binary(Binary::Imul, ..)
                        | Inst::Math(
                            O::BitAnd | O::BitOr | O::BitXor | O::ToInt32 | O::BitNot,
                            ..
                        )
                )
            }) {
            WordLoop::read(&ops, regs.len())
        } else {
            None
        };
        Some(Self {
            word,
            #[cfg(feature = "jit-graviton")]
            facts: facts.finish(regs.len()),
            checks,
            regs,
            ops,
            fields,
            guard,
            math,
            text,
            concat,
            stack,
            sink,
            width,
            arrays,
            bindings,
            roots,
            tagged,
        })
    }
}

fn field(base: &JsValue, key: &crate::property::PropertyKey) -> Option<f64> {
    let mut obj = base.as_object()?;
    for _ in 0..=16 {
        if !(obj.is_ordinary() || obj.is_array()) {
            return None;
        }
        let next = {
            let object = obj.try_borrow().ok()?;
            if let Some(prop) = object.properties().get(key) {
                return prop.value()?.as_number();
            }
            object.prototype()?
        };
        obj = next;
    }
    None
}

// Typed array length is a configurable accessor. Follow only ordinary
// prototypes, and never invoke a replacement getter while native state is live.
pub(super) fn typed_length(ctx: &Context, base: &crate::JsObject) -> Option<f64> {
    let array = base.downcast_ref::<TypedArray>()?;
    let BufferObject::Buffer(buffer) = array.viewed_array_buffer() else {
        return None;
    };
    let key = crate::property::PropertyKey::from(boa_string::StaticJsStrings::LENGTH);
    let mut holder = base.clone();
    for depth in 0..=16 {
        if depth > 0 && !holder.is_ordinary() {
            return None;
        }
        let obj = holder.try_borrow().ok()?;
        if let Some(property) = obj.properties().get(&key) {
            let getter = property.get()?;
            if !crate::JsObject::equals(getter, &ctx.intrinsics().objects().typed_array_length()) {
                return None;
            }
            let buf = buffer.try_borrow().ok()?;
            let len = buf.data().data()?.len();
            return (!array.is_out_of_bounds(len)).then(|| array.array_length(len) as f64);
        }
        let next = obj.prototype()?;
        drop(obj);
        holder = next;
    }
    None
}

fn kind(base: &JsValue) -> Option<Kind> {
    if let Some(s) = base.as_string() {
        return Some(match s.variant() {
            boa_string::JsStrVariant::Latin1(_) => Kind::Latin1,
            boa_string::JsStrVariant::Utf16(_) => Kind::Utf16,
        });
    }
    let obj = base.as_object()?;
    if obj.is_array() {
        return match obj.try_borrow().ok()?.properties().indexed_properties()? {
            IndexedProperties::DenseI32(_) => Some(Kind::I32),
            IndexedProperties::DenseF64(_) | IndexedProperties::DenseElement(_) => Some(Kind::F64),
            _ => None,
        };
    }
    typed_kind(obj.downcast_ref::<TypedArray>()?.kind())
}

pub(super) fn typed_kind(format: TypedArrayKind) -> Option<Kind> {
    match format {
        TypedArrayKind::Float64 => Some(Kind::F64),
        TypedArrayKind::Float32 => Some(Kind::F32),
        TypedArrayKind::Int32 => Some(Kind::I32),
        TypedArrayKind::Uint32 => Some(Kind::U32),
        TypedArrayKind::Int16 => Some(Kind::I16),
        TypedArrayKind::Uint16 => Some(Kind::U16),
        TypedArrayKind::Int8 => Some(Kind::I8),
        TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => Some(Kind::U8),
        _ => None,
    }
}

// Cold plans use f64 for unobserved numeric views. Stage narrow elements
// directly from the checked byte slice, including unaligned external buffers.
#[cfg(feature = "inferno-aot")]
fn widen_view(bytes: &[u8], live: Kind) -> Option<Vec<f64>> {
    macro_rules! convert {
        ($t:ty) => {
            bytes
                .as_chunks::<{ size_of::<$t>() }>()
                .0
                .iter()
                .map(|&word| f64::from(<$t>::from_ne_bytes(word)))
                .collect()
        };
    }
    Some(match live {
        Kind::I8 => convert!(i8),
        Kind::U8 => convert!(u8),
        Kind::I16 => convert!(i16),
        Kind::U16 => convert!(u16),
        Kind::I32 => convert!(i32),
        Kind::U32 => convert!(u32),
        Kind::F32 => convert!(f32),
        _ => return None,
    })
}

#[cfg(feature = "jit-graviton")]
pub(super) mod optimize;

pub(super) enum Executable {
    SnakeDance(Page),
    #[cfg(feature = "jit-graviton")]
    Graviton(Page),
    #[cfg(feature = "jit-inferno")]
    Inferno(Page),
}

impl Executable {
    /// # Safety
    /// Frame views must match the compiled kernel, be live for this call,
    /// and provide exclusive access to each declared scratch destination.
    unsafe fn invoke(&self, frame: &mut Frame) -> i32 {
        type Entry = unsafe extern "C" fn(*mut Frame) -> i32;
        let ptr = match self {
            Executable::SnakeDance(page) => page.as_ptr(),
            #[cfg(feature = "jit-graviton")]
            Executable::Graviton(c) => c.as_ptr(),
            #[cfg(feature = "jit-inferno")]
            Executable::Inferno(c) => c.as_ptr(),
        };
        // SAFETY: All three emitters implement the private Number ABI.
        unsafe { std::mem::transmute::<*const u8, Entry>(ptr)(frame) }
    }
}

#[cfg(feature = "jit-graviton")]
impl Executable {
    fn upper(plan: &Plan, tier: usize) -> Option<Self> {
        let kernel = Kernel::new(plan);
        match tier {
            1 => Some(Self::Graviton(
                graviton::number::compile(kernel)?.install()?,
            )),
            #[cfg(feature = "jit-inferno")]
            2 => Some(Self::Inferno(inferno::number::compile(kernel)?.install()?)),
            _ => None,
        }
    }

    #[cfg(feature = "jit-number-bench")]
    pub(super) fn pinned_backend() -> &'static str {
        use std::sync::OnceLock;
        static BACKEND: OnceLock<String> = OnceLock::new();
        BACKEND
            .get_or_init(|| {
                std::env::var("WUSTITE_NUMBER_BACKEND").unwrap_or_else(|_| "snakedance".into())
            })
            .as_str()
    }

    #[cfg(feature = "jit-number-bench")]
    fn pinned(plan: &Plan) -> Option<Self> {
        match Self::pinned_backend() {
            "snakedance" => Some(Self::SnakeDance(
                snakedance::number::compile(Kernel::new(plan))?.install()?,
            )),
            "graviton" => Self::upper(plan, 1),
            "inferno" => Self::upper(plan, 2),
            _ => None,
        }
    }
}

#[cfg(feature = "inferno-aot")]
impl Plan {
    pub(in crate::vm::jit) fn inferno_text(&self) -> Option<super::Image> {
        inferno::number::compile(Kernel::new(self))
    }
}

impl NumberCode {
    #[cfg(feature = "inferno-aot")]
    pub(in crate::vm::jit) fn from_aot(plan: Plan, page: Page, stats: &LoopStats) -> Self {
        Self {
            plan,
            executable: Executable::Inferno(page),
            #[cfg(not(feature = "jit-number-bench"))]
            trial: None,
            #[cfg(not(feature = "jit-number-bench"))]
            promotion: Promotion::default(),
            stats: *stats,
        }
    }

    #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
    pub(in crate::vm::jit) fn promote(&mut self) {
        #[cfg(feature = "jit-inferno")]
        if self.collect_baseline() {
            return;
        }
        if let Some(next) = self
            .promotion
            .advance(self.tier(), &mut self.stats, |target| {
                Executable::upper(&self.plan, target)
            })
        {
            #[cfg(feature = "jit-inferno")]
            self.install_candidate(next);
            #[cfg(not(feature = "jit-inferno"))]
            {
                self.executable = next;
            }
        } else if self.tier() == 1 {
            #[cfg(feature = "jit-inferno")]
            {
                self.trial = None;
            }
        }
    }

    #[cfg(feature = "jit-map-bench")]
    pub(in crate::vm::jit) fn bytes(&self) -> &[u8] {
        match &self.executable {
            Executable::SnakeDance(page) => page.as_ref(),
            #[cfg(feature = "jit-graviton")]
            _ => panic!("expected SnakeDance"),
        }
    }
    pub(in crate::vm::jit) fn tier(&self) -> usize {
        match &self.executable {
            Executable::SnakeDance(_) => 0,
            #[cfg(feature = "jit-graviton")]
            Executable::Graviton(_) => 1,
            #[cfg(feature = "jit-inferno")]
            Executable::Inferno(_) => 2,
        }
    }

    pub(in crate::vm::jit) fn compile(ctx: &Context, input: Input<'_>) -> Option<Self> {
        let plan = Plan::read(&ctx.vm.frame().code_block, input, Some(ctx))?;
        // run_views projects entire columns into temporary storage, capped
        // at LIMIT. Leave larger record scans to bounded direct slot loads
        // instead of installing a projection that will fail every attempt.
        for &(slot, kind) in &plan.arrays {
            if matches!(kind, Kind::Records(_))
                && let Some(base) = ctx.vm.get_register(plan.regs[slot as usize]).as_object()
                && base.is_array()
                && let Ok(array) = base.try_borrow()
                && let Some(IndexedProperties::DenseElement(rows)) =
                    array.properties().indexed_properties()
                && rows.len() > LIMIT as usize
                && super::batch::Plan::read(ctx, input).is_some()
            {
                return None;
            }
        }
        #[cfg(feature = "jit-timing")]
        crate::vm::jit::runtime::timing::lowered();
        #[cfg(feature = "jit-number-bench")]
        let executable = Executable::pinned(&plan)?;
        #[cfg(not(feature = "jit-number-bench"))]
        let executable =
            Executable::SnakeDance(snakedance::number::compile(Kernel::new(&plan))?.install()?);
        let stats = LoopStats {
            region_compilations: 1,
            number_compilations: 1,
            inlined_calls: if plan.math.is_some() || plan.text.is_some() || plan.stack.is_some() {
                input.summary.calls
            } else {
                plan.guard.as_ref().map_or(0, |guard| guard.sites)
            },
            ..Default::default()
        };
        Some(Self {
            #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
            promotion: Promotion::new(
                ctx.vm.frame().code_block.jit_profile.policy.get(),
                input.summary,
                !plan.arrays.is_empty() && plan.guard.is_none(),
            )
            .with_setup_cost(
                4 * plan
                    .arrays
                    .iter()
                    .filter(|(_, kind)| matches!(kind, Kind::Records(_) | Kind::Column(_)))
                    .count() as u32
                    + 2 * u32::from(
                        plan.guard.is_some() || plan.math.is_some() || plan.text.is_some(),
                    )
                    + plan.bindings.len() as u32,
                plan.ops
                    .iter()
                    .filter(|op| {
                        matches!(
                            op,
                            Inst::Math(O::Add | O::Mul | O::Sub | O::Div, ..)
                                | Inst::Binary(..)
                                | Inst::Unary(..)
                                | Inst::Compare(..)
                                | Inst::CompareUnits(..)
                        )
                    })
                    .count() as u32,
            ),
            plan,
            executable,
            #[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
            trial: None,
            stats,
        })
    }

    fn run_views(&self, ctx: &Context, frame: &mut Frame, view_index: usize) -> Option<i32> {
        let Some(&(slot, view_kind)) = self.plan.arrays.get(view_index) else {
            // SAFETY: All views have been checked for type, byte extent and
            // lifetime. Only scratch owned by Pending is writable. The enclosing
            // calls keep every other view borrowed until native return.
            // The emitter bounds checks every index and makes no calls.
            return Some(unsafe { self.executable.invoke(frame) });
        };
        if matches!(view_kind, Kind::Scratch(_)) {
            frame.views[view_index] = frame.scratch;
            return self.run_views(ctx, frame, view_index + 1);
        }
        let base = ctx.vm.get_register(self.plan.regs[slot as usize]);
        let column = |kind| match kind {
            Kind::Records(key) => Some(key),
            Kind::Column(ic) => Some(Key::Callee(ic)),
            _ => None,
        };
        if let Some(key) = column(view_kind) {
            let obj = base.as_object()?;
            let key = key.resolve(ctx, self.plan.guard.as_ref())?;
            if !obj.is_array() {
                return None;
            }
            let a = obj.try_borrow().ok()?;
            let IndexedProperties::DenseElement(rows) = a.properties().indexed_properties()? else {
                return None;
            };
            if rows.len() > LIMIT as usize {
                return None;
            }
            let mut run_columns = |columns: &[Vec<f64>]| {
                for (view, values) in frame.views[view_index..].iter_mut().zip(columns) {
                    *view = View {
                        data: values.as_ptr().cast(),
                        len: values.len() as u64,
                    };
                }
                self.run_views(ctx, frame, view_index + columns.len())
            };
            // String lengths are immutable UTF-16 code-unit counts. Dispatch
            // once per view so the object shape cache has no per-row type
            // branch. A different row kind fails before entering native code.
            if matches!(&key, crate::property::PropertyKey::String(name) if *name == boa_string::StaticJsStrings::LENGTH)
                && rows.first().is_some_and(JsValue::is_string)
            {
                let mut lengths = Vec::with_capacity(rows.len());
                for row in rows {
                    lengths.push(row.as_string()?.len() as f64);
                }
                return run_columns(&[lengths]);
            }
            if let Some(&(other, kind)) = self.plan.arrays.get(view_index + 1)
                && other == slot
                && let Some(second) = column(kind)
            {
                let second = second.resolve(ctx, self.plan.guard.as_ref())?;
                return run_columns(&inline::project(rows, &[key, second])?);
            }
            return run_columns(&inline::project(rows, &[key])?);
        }
        let mut run = |data: *const u8, len: usize| {
            frame.views[view_index] = View {
                data,
                len: len as u64,
            };
            self.run_views(ctx, frame, view_index + 1)
        };
        if matches!(view_kind, Kind::Latin1 | Kind::Utf16)
            || (view_index == 0 && self.plan.text.is_some())
        {
            let text = base.as_string()?;
            return match (view_kind, text.variant()) {
                (Kind::Latin1 | Kind::U8, boa_string::JsStrVariant::Latin1(bytes)) => {
                    run(bytes.as_ptr(), bytes.len())
                }
                (Kind::Utf16 | Kind::U16, boa_string::JsStrVariant::Utf16(units)) => {
                    run(units.as_ptr().cast(), units.len())
                }
                #[cfg(feature = "inferno-aot")]
                (Kind::Utf16 | Kind::U16, boa_string::JsStrVariant::Latin1(bytes))
                    if self.stats.aot_loaded && bytes.len() <= LIMIT as usize =>
                {
                    let units: Vec<u16> = bytes.iter().copied().map(u16::from).collect();
                    run(units.as_ptr().cast(), units.len())
                }
                _ => None,
            };
        }
        let obj = base.as_object()?;
        if obj.is_array() {
            let a = obj.try_borrow().ok()?;
            return match a.properties().indexed_properties()? {
                IndexedProperties::DenseI32(v) if view_kind == Kind::I32 => {
                    run(v.as_ptr().cast(), v.len())
                }
                #[cfg(feature = "inferno-aot")]
                IndexedProperties::DenseI32(v)
                    if self.stats.aot_loaded
                        && view_kind == Kind::F64
                        && v.len() <= LIMIT as usize =>
                {
                    let numbers: Vec<f64> = v.iter().copied().map(f64::from).collect();
                    run(numbers.as_ptr().cast(), numbers.len())
                }
                IndexedProperties::DenseF64(v) if view_kind == Kind::F64 => {
                    run(v.as_ptr().cast(), v.len())
                }
                IndexedProperties::DenseElement(v)
                    if view_kind == Kind::F64 && v.len() <= LIMIT as usize =>
                {
                    let numbers: Vec<f64> =
                        v.iter().map(JsValue::as_number).collect::<Option<_>>()?;
                    run(numbers.as_ptr().cast(), numbers.len())
                }
                _ => None,
            };
        }
        let ta = obj.downcast_ref::<TypedArray>()?;
        let BufferObject::Buffer(buf) = ta.viewed_array_buffer() else {
            return None;
        };
        let buf = buf.try_borrow().ok()?;
        let bytes = buf.data().data()?;
        if ta.is_out_of_bounds(bytes.len()) {
            return None;
        }
        let start = ta.byte_offset() as usize;
        let length = ta.byte_length(bytes.len()) as usize;
        let view = bytes.get(start..start.checked_add(length)?)?;
        let size = ta.kind().element_size() as usize;
        let live = typed_kind(ta.kind())?;
        if live == view_kind {
            return run(view.as_ptr(), view.len() / size);
        }
        #[cfg(feature = "inferno-aot")]
        if self.stats.aot_loaded && view_kind == Kind::F64 && view.len() / size <= LIMIT as usize {
            let numbers = widen_view(view, live)?;
            return run(numbers.as_ptr().cast(), numbers.len());
        }
        None
    }

    pub(in crate::vm::jit) fn run(&mut self, ctx: &Context) -> Option<BatchResult> {
        #[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
        if self.trial.is_some() {
            let start = std::time::Instant::now();
            let result = self.run_batch(ctx, LIMIT);
            self.finish_sample(result.as_ref(), start.elapsed().as_nanos());
            return result;
        }
        self.run_batch(ctx, LIMIT)
    }

    fn run_batch(&self, ctx: &Context, limit: i32) -> Option<BatchResult> {
        let p = &self.plan;
        if let Some(base) = p.stack {
            stack::check(ctx, base)?;
        }
        if let Some(method) = p.text {
            method.check(ctx)?;
        }
        if let Some(math) = &p.math {
            math.check(ctx)?;
        }
        if !p.bindings.is_empty() {
            let frame = ctx.vm.frame();
            let global = frame.realm.environment();
            let env = frame.environments.current_declarative_ref(global)?;
            if env.with() || env.poisoned() {
                return None;
            }
            for &(r, index) in &p.bindings {
                let binding = frame.code_block.bindings.get(index as usize)?;
                if !matches!(
                    binding.scope(),
                    boa_ast::scope::BindingLocatorScope::GlobalDeclarative
                ) || !JsValue::same_value(
                    ctx.vm.get_register(p.regs[r as usize]),
                    &global.get(binding.binding_index())?,
                ) {
                    return None;
                }
            }
        }
        let mut f = Frame {
            limit: limit as u32,
            ..Frame::default()
        };
        if let Some(guard) = &p.guard {
            guard.check(ctx, &mut f.fields)?;
        }
        for (i, &r) in p.regs.iter().enumerate() {
            let v = ctx.vm.get_register(r);
            if let Some(n) = v.as_number() {
                f.values[i] = n;
            } else if p.tagged & (1 << i) != 0 {
                if let Some(text) = v.as_string().filter(|s| s.len() == 1) {
                    f.tags[i] = UNIT;
                    f.values[i] = f64::from(text.code_unit_at(0)?);
                } else if let Some(b) = v.as_boolean() {
                    f.tags[i] = BOOLEAN;
                    f.values[i] = f64::from(u8::from(b));
                } else {
                    f.tags[i] = (i + 1) as u8;
                }
            } else {
                return None;
            }
        }
        for (i, &(r, op)) in p.fields.iter().enumerate() {
            let base = ctx.vm.get_register(p.regs[r as usize]);
            if let Key::Caller(O::Length(_)) = op
                && let Some(text) = base.as_string()
            {
                f.fields[i] = text.len() as f64;
            } else if let Key::Caller(O::Length(_)) = op
                && let Some(obj) = base.as_object()
                && obj.is::<TypedArray>()
            {
                f.fields[i] = typed_length(ctx, &obj)?;
            } else {
                f.fields[i] = field(base, &op.resolve(ctx, p.guard.as_ref())?)?;
            }
        }
        let pending = match p.sink {
            Some(sink) => Some(sink.prepare(ctx, p, &mut f)?),
            None => None,
        };
        let n = self.run_views(ctx, &mut f, 0)?;
        // A native guard failed in iteration !n. Scratch may already contain
        // effects from that iteration. Rebuild it from the untouched VM and
        // replay only complete iterations, at most once, with an exact limit.
        // Every view is reacquired. Failure during recovery discards everything.
        if limit == LIMIT && n < 0 && (1..LIMIT).contains(&!n) {
            drop(pending);
            return self.run_batch(ctx, !n);
        }
        if !(0..=limit).contains(&n) || (limit != LIMIT && n != limit) {
            return None;
        }
        let mut out = std::array::from_fn(|_| (0, JsValue::undefined()));
        for (i, &r) in p.regs.iter().enumerate() {
            let v = if f.tags[i] == 0 {
                JsValue::from(f.values[i])
            } else if f.tags[i] == NUMBER_NAME {
                JsValue::from(crate::js_string!("number"))
            } else if f.tags[i] == UNIT {
                if let Some(join) = &p.concat
                    && join.result as usize == r
                    && n > 0
                {
                    let mut units = [f.values[i] as u16; 4];
                    units[1..=join.suffix.len()].copy_from_slice(&join.suffix);
                    crate::js_string!(&units[..=join.suffix.len()]).into()
                } else {
                    crate::js_string!([f.values[i] as u16].as_slice()).into()
                }
            } else if f.tags[i] == BOOLEAN {
                JsValue::from(f.values[i] != 0.)
            } else if let Some(object) = math::restore(ctx, f.tags[i])
                .or_else(|| text::Method::restore(ctx, f.tags[i]))
                .or_else(|| stack::restore(ctx, f.tags[i]))
            {
                object.into()
            } else if f.tags[i] as usize > N {
                let view = f.tags[i] as usize - N - 1;
                let (root, _) = *p.arrays.get(view)?;
                let rows = ctx.vm.get_register(p.regs[root as usize]).as_object()?;

                rows.try_borrow()
                    .ok()?
                    .properties()
                    .get_dense_property(f.last[view])?
            } else {
                ctx.vm
                    .get_register(*p.regs.get(f.tags[i] as usize - 1)?)
                    .clone()
            };
            out[i] = (r, v);
        }
        if n > 0
            && let Some(pending) = pending
        {
            pending.commit(f.property)?;
        }
        Some((n as u32, out, p.regs.len(), limit != LIMIT))
    }
}

impl Writer {
    pub(super) fn number_tag(&mut self, slot: u8, tag: u8) {
        // Every tag lies in range of a signed byte displacement.
        const _: () = assert!(offset_of!(Frame, tags) + N <= 128);
        self.0
            .extend([0xc6, 0x47, offset_of!(Frame, tags) as u8 + slot, tag]);
    }
}

/// Compiler input contains no callee identity, GC handles or borrowed array
/// data. Preserve instruction indices so joins and the exit table never move.
#[derive(Clone, Copy)]
pub(super) struct Kernel<'a> {
    pub(super) word: Option<&'a WordLoop>,
    #[cfg(feature = "jit-graviton")]
    pub(super) facts: &'a optimize::LoopFacts,
    pub(super) slots: usize,
    pub(super) width: usize,
    pub(super) roots: u16,
    pub(super) arrays: &'a [(u8, Kind)],
    pub(super) ops: &'a [Inst],
    pub(super) checks: &'a [Checks],
}

impl<'a> Kernel<'a> {
    fn new(plan: &'a Plan) -> Self {
        Self {
            #[cfg(feature = "jit-graviton")]
            facts: &plan.facts,
            word: plan.word.as_ref(),
            slots: plan.regs.len(),
            width: plan.width,
            roots: plan.roots,
            arrays: &plan.arrays,
            ops: &plan.ops,
            checks: &plan.checks,
        }
    }
}

impl Writer {
    pub(super) fn check_tags(&mut self, op: Inst, checks: Checks, fail: &mut Vec<usize>) {
        // Numeric ordering matches lexical ordering only for two single units.
        let (inputs, expected) = match op {
            Inst::CompareUnits(_, _, a, b) | Inst::UnlessUnits(a, b, ..) => {
                ([Some(a), Some(b)], UNIT)
            }
            Inst::CompareNames(_, _, a, b) => ([Some(a), Some(b)], NUMBER_NAME),
            _ => (checks.inputs, 0),
        };
        for s in inputs.into_iter().flatten() {
            self.0
                .extend([0x80, 0x7f, offset_of!(Frame, tags) as u8 + s, expected]);
            fail.push(self.jcc(0x85));
        }
    }
    pub(super) fn positive_remainder(
        &mut self,
        dst: u8,
        key: u8,
        divisor: i32,
        fail: &mut Vec<usize>,
    ) {
        // Only exact positive i32 and +0. Reject the sign bit including -0.
        self.xmm(0x66, 0x50, 0, key); // movmskpd eax,key
        self.0.extend([0xa8, 1]);
        fail.push(self.jcc(0x85));
        self.xmm(0xf2, 0x2c, 0, key);
        self.xmm(0xf2, 0x2a, 15, 0);
        self.xmm(0x66, 0x2e, 15, key);
        fail.push(self.jcc(0x8a));
        fail.push(self.jcc(0x85));
        if (divisor as u32).is_power_of_two() {
            self.0.push(0x25);
            self.0.extend((divisor - 1).to_le_bytes());
            self.xmm(0xf2, 0x2a, dst, 0);
        } else {
            self.0.extend([0x31, 0xd2, 0x41, 0xb8]); // xor edx,edx; mov r8d, divisor
            self.0.extend(divisor.to_le_bytes());
            self.0.extend([0x41, 0xf7, 0xf0]); // div r8d
            self.xmm(0xf2, 0x2a, dst, 2);
        }
    }
    pub(super) fn exact_index(&mut self, key: u8, fail: &mut Vec<usize>) {
        // Round-trip to an exact signed index. Reject NaN, negative
        // values, fractional and oversized keys before dereferencing.
        self.xmm(0xf2, 0x2c, 0, key); // cvttsd2si eax, key
        self.xmm(0xf2, 0x2a, 15, 0); // cvtsi2sd xmm15, eax
        self.xmm(0x66, 0x2e, 15, key);
        fail.push(self.jcc(0x8a)); // jp
        fail.push(self.jcc(0x85)); // jne
        self.0.extend([0x85, 0xc0]); // test eax,eax
        fail.push(self.jcc(0x88)); // js
    }
    pub(super) fn check_length(&mut self, view: u8, fail: &mut Vec<usize>) {
        let base = offset_of!(Frame, views) + size_of::<View>() * view as usize;
        self.0.extend([0x48, 0x3b, 0x87]); // cmp rax, [rdi+len]
        self.0
            .extend(((base + offset_of!(View, len)) as u32).to_le_bytes());
        fail.push(self.jcc(0x83)); // jae
    }
    pub(super) fn view_base(&mut self, view: u8, r: u8) {
        let offset =
            offset_of!(Frame, views) + size_of::<View>() * view as usize + offset_of!(View, data);
        self.0
            .extend([0x48 | ((r >> 3) << 2), 0x8b, 0x87 | ((r & 7) << 3)]);
        self.0.extend((offset as u32).to_le_bytes());
    }
    pub(super) fn read_view(&mut self, kind: Kind, dst: u8, view: u8, data: u8) -> Option<()> {
        let kind = match kind {
            Kind::Scratch(format) => typed_kind(format)?,
            other => other,
        };
        self.load_element(kind, dst, data);
        if matches!(kind, Kind::Records(_)) {
            self.0.extend([0x89, 0x87]); // save the row for materialization
            self.0
                .extend(((offset_of!(Frame, last) + 4 * view as usize) as u32).to_le_bytes());
        }
        Some(())
    }
    pub(super) fn logical_not(&mut self, dst: u8, slot: u8, src: u8, fail: &mut Vec<usize>) {
        self.primitive_tag(slot, None, fail);
        self.0.extend([0x31, 0xc0]); // xor eax,eax
        self.xmm(0x66, 0x57, 15, 15);
        self.xmm(0x66, 0x2e, src, 15);
        self.0.extend([0x0f, 0x94, 0xc0]); // sete al for either zero or NaN
        self.xmm(0xf2, 0x2a, dst, 0);
    }
    pub(super) fn unary_number(&mut self, op: Unary, d: u8, src: u8, fail: &mut Vec<usize>) {
        match op {
            Unary::Clz32 => {
                // R8 is scratch in all three tiers. Use the checked ToUint32
                // path, then BSR (baseline x86-64). BSR sets ZF for zero
                // and leaves its destination undefined, so replace it there.
                self.truncate_word(8, src, fail);
                self.0.extend([0x45, 0x0f, 0xbd, 0xc0]); // bsr r8d,r8d
                self.0.extend([0x75, 6, 0x41, 0xb8, 63, 0, 0, 0]); // jnz +6; mov r8d,63
                self.0.extend([0x41, 0x83, 0xf0, 31]); // msb ^ 31, or 63 ^ 31 = 32
                self.xmm(0x66, 0x57, d, d);
                self.xmm(0xf2, 0x2a, d, 8);
            }
            Unary::Sign => {
                // Preserve NaN and both signed zeros. MOVABS and MOVQ keep
                // the comparison flags live while materializing positive one.
                self.copy_number(d, src);
                self.xmm(0x66, 0x57, 15, 15);
                self.xmm(0x66, 0x2e, d, 15);
                let unchanged = self.jcc(0x84);
                self.0.extend([0x49, 0xb8]); // movabs r8,1.0
                self.0.extend(1f64.to_bits().to_le_bytes());
                self.0.extend([
                    0x66,
                    0x49 | ((d >> 3) << 2),
                    0x0f,
                    0x6e,
                    0xc0 | ((d & 7) << 3),
                ]); // movq xmmD,r8
                let positive = self.jcc(0x87);
                self.xmm(0xf2, 0x5c, 15, d);
                self.copy_number(d, 15);
                self.bind(positive, self.0.len());
                self.bind(unchanged, self.0.len());
            }
            Unary::Sqrt if d != src && self.select(isa::AVX) => self.vex(1, 3, 0x51, d, src, src),
            Unary::Fround if d != src && self.select(isa::AVX) => {
                self.vex(1, 3, 0x5a, d, src, src);
                self.vex(1, 2, 0x5a, d, d, d);
            }
            Unary::Sqrt => {
                // Legacy scalar SSE preserves the high lane. A full-register
                // move breaks the dependency on the previous iteration's
                // destination. In-place operations already depend on src.
                self.copy_number(d, src);
                self.xmm(0xf2, 0x51, d, d);
            }
            Unary::Fround => {
                self.copy_number(d, src);
                self.xmm(0xf2, 0x5a, d, d);
                self.xmm(0xf3, 0x5a, d, d);
            }
            Unary::Floor | Unary::Ceil | Unary::Trunc => {
                assert!(self.select(isa::SSE41));
                // ROUNDSD, with explicit rounding direction and no precision
                // exception. The recognizer checks SSE4.1 before lowering.
                let mode = if op == Unary::Floor {
                    1
                } else if op == Unary::Ceil {
                    2
                } else {
                    3
                };
                self.0.push(0x66);
                self.rex(d, src);
                self.0.extend([
                    0x0f,
                    0x3a,
                    0x0b,
                    0xc0 | ((d & 7) << 3) | (src & 7),
                    8 | mode,
                ]);
            }
            Unary::Abs => {
                self.literal(15, (-0.0f64).to_bits());
                self.xmm(0x66, 0x55, 15, src); // andnpd: clear only the sign bit
                self.copy_number(d, 15);
            }
        }
    }
}
