//! Transactional Number regions. Each batch borrows its indexed inputs only
//! during the native call. The executable never embeds GC addresses.
mod inline;
mod math;
mod numeric;
mod stores;
#[cfg(all(feature = "jit-inferno", not(feature = "jit-number-bench")))]
mod trial;
use super::{Image, LIMIT, MAX_OPS, Mmap, Writer};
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
        structure_map::{Action, Input, Operation as O, ValueOrigin as V},
    },
};
use inline::{Guard, Key};
use std::mem::{offset_of, size_of};
use stores::Sink;

const N: usize = 14; // XMM14 and XMM15 are scratch.
const VIEWS: usize = 4;
const FIELDS: usize = 8;
const NUMBER_NAME: u8 = u8::MAX - 2;
const UNIT: u8 = u8::MAX - 1;
const BOOLEAN: u8 = u8::MAX;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct View {
    data: *const u8,
    len: u64,
}

#[repr(C)]
#[derive(Default)]
struct Frame {
    values: [f64; N],
    // Zero denotes a Number. Small positive tags identify roots or rows.
    tags: [u8; N],
    fields: [f64; FIELDS],
    views: [View; VIEWS],
    last: [u32; VIEWS],
    scratch: View,
    property: f64,
    limit: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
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
enum Inst {
    Set(u8, u64),
    Boolean(u8, bool),
    Not(u8, u8),
    Unit(u8, u16),
    Intrinsic(u8, u8),
    Abs(u8, u8),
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

    fn destination(self) -> Option<u8> {
        match self {
            Self::Boolean(d, _)
            | Self::Intrinsic(d, _)
            | Self::Abs(d, _)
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
            | Self::Rem(d, ..)
            | Self::Project(d, _) => Some(d),
            _ => None,
        }
    }
}

// Freeze the mixed-slot checks and output tag once, after inlining and
// register assignment. An object projection must keep its original VM tag.
#[derive(Clone, Copy)]
struct Checks {
    inputs: [Option<u8>; 2],
    tag: Option<u8>,
}

impl Checks {
    fn new(op: Inst, roots: u16, tagged: u16, arrays: &[(u8, Kind)]) -> Self {
        let inputs = match op {
            Inst::Compare(_, _, a, b) | Inst::Math(_, _, a, b) | Inst::Unless(a, b, _, _) => {
                [Some(a), (a != b).then_some(b)]
            }
            Inst::Move(_, s) if roots & (1 << s) == 0 => [Some(s), None],
            Inst::Abs(_, v) | Inst::TypeOfNumber(v) | Inst::StoreField(v) => [Some(v), None],
            Inst::StoreIndex(v, _, k) => [Some(v), Some(k)],
            Inst::Rem(_, k, _) | Inst::Index(_, _, k) => [Some(k), None],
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
            Inst::Abs(d, _)
            | Inst::Move(d, _)
            | Inst::Index(d, ..)
            | Inst::Set(d, _)
            | Inst::ReadBack(d)
            | Inst::Field(d, _)
            | Inst::Project(d, _)
            | Inst::Math(_, d, ..)
            | Inst::Rem(d, ..)
                if tagged & (1 << d) != 0 =>
            {
                Some(0)
            }
            _ => None,
        };
        Self { inputs, tag }
    }
}

pub(in crate::vm::jit) struct Plan {
    checks: Box<[Checks]>,
    regs: Vec<usize>,
    ops: Vec<Inst>,
    fields: Vec<(u8, Key)>,
    guard: Option<Guard>,
    math: Option<math::Guard>,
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
    // Without a live frame only scalar operations can be specialized.
    pub(in crate::vm::jit) fn read(
        register_count: u32,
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
            if r >= register_count {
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
        let mut call = None;
        if site.summary.calls > 0 {
            let ctx = ctx?;
            if let Some(calls) = math::Calls::read(ctx, map) {
                replacements = calls.lower(body.len(), &mut slot)?;
                math = Some(calls.guard);
            } else {
                call = Some(map.leaf_call()?);
            }
        }
        let mut ops = Vec::with_capacity(body.len());
        let mut fields = Vec::new();
        let mut arrays: Vec<(u8, Kind)> = Vec::new();
        let mut bindings = Vec::new();
        let mut sink = None;
        let (mut roots, mut writes) = (0u16, 0u16);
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
                    if counted && sink.is_none() && call.is_none() && math.is_none() =>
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
                        ctx?; // AOT has no binding guard.
                        bindings.push((d, index));
                        roots |= 1 << d;
                        ops.push(Inst::Nop);
                        continue;
                    }
                    writes |= 1 << d;
                    match v.origin {
                        V::Move(src) => Inst::Move(d, slot(src.register)?),
                        V::Literal(index) => {
                            // Constants outside the bytecode are not covered by the scalar AOT identity.
                            let crate::vm::Constant::String(text) =
                                ctx?.vm.frame().code_block.constants.get(index as usize)?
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
                                // Fuse only a direct element -> field use in one
                                // basic block. No branch may enter the second op.
                                if matches!(op.kind, O::Named(_))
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
                                let base = ctx?.vm.get_register(root as usize);
                                if op.kind == O::Element {
                                    let element_kind = kind(base)?;
                                    // A later field projection changes the view kind.
                                    // Only share raw numeric reads that cannot be fused.
                                    let projection = matches!(facts[pos+1].action, Action::Compute(s)
                                        if map.operation_site(s).is_some_and(|op| matches!(op.kind,O::Named(_))));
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
                                Inst::Math(kind, dst, lhs, rhs.unwrap_or(lhs))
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
        let mut width = regs.len();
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
            target.bind(ctx?, &regs, &mut ops, &fields, &mut arrays)?;
        }
        // Never treat an object alias as an IEEE value. Numeric writes
        // clear the tag and every numeric use of a mixed slot checks it.
        let mut tagged = roots;
        // A temporary in the untaken arm may still contain undefined at
        // the next function entry. Its first numeric write clears the tag.
        if ops.iter().any(|i| {
            matches!(
                i,
                Inst::Jump(_)
                    | Inst::Unless(_, _, _, 0..=MAX_OPS)
                    | Inst::UnlessUnits(.., 0..=MAX_OPS)
            )
        }) {
            tagged |= writes;
        }
        for &op in &ops {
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
            .map(|&op| Checks::new(op, roots, tagged, &arrays))
            .collect();
        Some(Self {
            checks,
            regs,
            ops,
            fields,
            guard,
            math,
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
fn typed_length(ctx: &Context, base: &crate::JsObject) -> Option<f64> {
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
        return match &obj.try_borrow().ok()?.properties().indexed_properties {
            IndexedProperties::DenseI32(_) => Some(Kind::I32),
            IndexedProperties::DenseF64(_) | IndexedProperties::DenseElement(_) => Some(Kind::F64),
            _ => None,
        };
    }
    typed_kind(obj.downcast_ref::<TypedArray>()?.kind())
}

fn typed_kind(format: TypedArrayKind) -> Option<Kind> {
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

#[cfg(feature = "jit-graviton")]
mod optimize;

enum Executable {
    SnakeDance(Mmap),
    #[cfg(feature = "jit-graviton")]
    Graviton(Mmap),
    #[cfg(feature = "jit-inferno")]
    Inferno(Mmap),
}

#[cfg(feature = "inferno-aot")]
impl Plan {
    pub(in crate::vm::jit) fn inferno_text(&self) -> Option<Vec<u8>> {
        Some(optimize::inferno(Kernel::baseline(self))?.0)
    }
}

impl NumberCode {
    #[cfg(feature = "inferno-aot")]
    pub(in crate::vm::jit) fn from_aot(plan: Plan, page: Mmap, stats: &LoopStats) -> Self {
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
        let plan = Plan::read(ctx.vm.frame().code_block.register_count, input, Some(ctx))?;
        #[cfg(feature = "jit-number-bench")]
        let executable = Executable::pinned(&plan)?;
        #[cfg(not(feature = "jit-number-bench"))]
        let executable = Executable::SnakeDance(generate(&Kernel::baseline(&plan))?.install()?);
        let stats = LoopStats {
            region_compilations: 1,
            number_compilations: 1,
            inlined_calls: if plan.math.is_some() {
                input.summary.calls
            } else {
                u32::from(plan.guard.is_some())
            },
            ..Default::default()
        };
        Some(Self {
            #[cfg(all(feature = "jit-graviton", not(feature = "jit-number-bench")))]
            promotion: Promotion::new(
                ctx.vm.frame().code_block.jit_profile.policy.get(),
                input.summary,
                !plan.arrays.is_empty() && plan.guard.is_none(),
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
            type Entry = unsafe extern "C" fn(*mut Frame) -> i32;
            let ptr = match &self.executable {
                Executable::SnakeDance(page) => page.as_ptr(),
                #[cfg(feature = "jit-graviton")]
                Executable::Graviton(c) => c.as_ptr(),
                #[cfg(feature = "jit-inferno")]
                Executable::Inferno(c) => c.as_ptr(),
            };
            // SAFETY: All views have been checked for type, byte extent and
            // lifetime. Only scratch owned by Pending is writable. The enclosing
            // calls keep every other view borrowed until native return.
            // The emitter bounds checks every index and makes no calls.
            return Some(unsafe { std::mem::transmute::<*const u8, Entry>(ptr)(frame) });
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
            let IndexedProperties::DenseElement(rows) = &a.properties().indexed_properties else {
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
        if matches!(view_kind, Kind::Latin1 | Kind::Utf16) {
            let text = base.as_string()?;
            return match (view_kind, text.variant()) {
                (Kind::Latin1, boa_string::JsStrVariant::Latin1(bytes)) => {
                    run(bytes.as_ptr(), bytes.len())
                }
                (Kind::Utf16, boa_string::JsStrVariant::Utf16(units)) => {
                    run(units.as_ptr().cast(), units.len())
                }
                _ => None,
            };
        }
        let obj = base.as_object()?;
        if kind(base)? != view_kind {
            return None;
        }
        if obj.is_array() {
            let a = obj.try_borrow().ok()?;
            return match &a.properties().indexed_properties {
                IndexedProperties::DenseI32(v) => run(v.as_ptr().cast(), v.len()),
                IndexedProperties::DenseF64(v) => run(v.as_ptr().cast(), v.len()),
                IndexedProperties::DenseElement(v) if v.len() <= LIMIT as usize => {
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
        run(view.as_ptr(), view.len() / size)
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
        if let Some(math) = &p.math {
            math.check(ctx)?;
        }
        if let Some(guard) = &p.guard {
            guard.check(ctx)?;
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
                crate::js_string!([f.values[i] as u16].as_slice()).into()
            } else if f.tags[i] == BOOLEAN {
                JsValue::from(f.values[i] != 0.)
            } else if let Some(object) = math::restore(ctx, f.tags[i]) {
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
    fn xmm(&mut self, prefix: u8, op: u8, dst: u8, src: u8) {
        self.0.push(prefix);
        self.rex(dst, src);
        self.0
            .extend([0x0f, op, 0xc0 | ((dst & 7) << 3) | (src & 7)]);
    }

    // Only the low f64 is live. MOVAPD also overwrites the unused upper lane,
    // avoiding MOVSD's dependency on the previous destination register.
    fn copy_number(&mut self, dst: u8, src: u8) {
        self.xmm(0x66, 0x28, dst, src);
    }

    fn scalar(&mut self, opcode: u8, reg: u8, offset: usize) {
        self.0.push(0xf2);
        self.rex(reg, 7);
        self.0.extend([0x0f, opcode, 0x87 | ((reg & 7) << 3)]);
        self.0.extend((offset as u32).to_le_bytes());
    }

    fn literal(&mut self, dst: u8, bits: u64) {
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

    fn number_tag(&mut self, slot: u8, tag: u8) {
        self.0.extend([0xc6, 0x87]);
        self.0
            .extend(((std::mem::offset_of!(Frame, tags) + slot as usize) as u32).to_le_bytes());
        self.0.push(tag);
    }
}

/// Compiler input contains no callee identity, GC handles or borrowed array
/// data. Preserve instruction indices so joins and the exit table never move.
#[derive(Clone, Copy)]
struct Kernel<'a> {
    slots: usize,
    width: usize,
    roots: u16,
    arrays: &'a [(u8, Kind)],
    ops: &'a [Inst],
    checks: &'a [Checks],
    prelude: &'a [Inst],
    cache_views: bool,
    reuse_index: u128,
}

impl<'a> Kernel<'a> {
    fn baseline(plan: &'a Plan) -> Self {
        Self {
            slots: plan.regs.len(),
            width: plan.width,
            roots: plan.roots,
            arrays: &plan.arrays,
            ops: &plan.ops,
            checks: &plan.checks,
            prelude: &[],
            cache_views: false,
            reuse_index: 0,
        }
    }
}

// SysV volatile GPRs. R8D is reserved for division and EDX for remainder.
const VIEW_BASE: [u8; VIEWS] = [9, 10, 11, 6];

fn generate(kernel: &Kernel<'_>) -> Option<Image> {
    generate_with_prefix(kernel, &[])
}

fn generate_with_prefix(kernel: &Kernel<'_>, prefix: &[u8]) -> Option<Image> {
    debug_assert!(kernel.slots <= kernel.width && kernel.width <= N);
    let mut writer = Writer(Vec::with_capacity(256 + kernel.ops.len() * 24));
    let mut labels = [0; MAX_OPS + 2];
    let mut links = Vec::new();
    let mut fail = Vec::new();
    let mut done = None;
    writer.0.extend([0xf3, 0x0f, 0x1e, 0xfa, 0x31, 0xc9]); // endbr64, xor ecx,ecx
    writer.0.extend_from_slice(prefix);
    for r in 0..kernel.slots {
        writer.scalar(0x10, r as u8, offset_of!(Frame, values) + 8 * r);
    }
    writer.literal(14, 1f64.to_bits());
    for &op in kernel.prelude {
        match op {
            Inst::Set(dst, bits) => writer.literal(dst, bits),
            Inst::Field(dst, k) => {
                writer.scalar(0x10, dst, offset_of!(Frame, fields) + 8 * k as usize);
            }
            _ => return None,
        }
    }
    if kernel.cache_views {
        for (view, &r) in VIEW_BASE.iter().enumerate().take(kernel.arrays.len()) {
            let offset =
                offset_of!(Frame, views) + size_of::<View>() * view + offset_of!(View, data);
            writer
                .0
                .extend([0x48 | ((r >> 3) << 2), 0x8b, 0x87 | ((r & 7) << 3)]);
            writer.0.extend((offset as u32).to_le_bytes());
        }
    }
    let head = writer.0.len();
    for (i, &op) in kernel.ops.iter().enumerate() {
        labels[i] = writer.0.len();
        let checks = kernel.checks[i];
        // Numeric ordering matches lexical ordering only for two single units.
        let (inputs, expected) = match op {
            Inst::CompareUnits(_, _, a, b) | Inst::UnlessUnits(a, b, ..) => {
                ([Some(a), Some(b)], UNIT)
            }
            Inst::CompareNames(_, _, a, b) => ([Some(a), Some(b)], NUMBER_NAME),
            _ => (checks.inputs, 0),
        };
        for s in inputs.into_iter().flatten() {
            writer.0.extend([0x80, 0xbf]);
            writer
                .0
                .extend(((offset_of!(Frame, tags) + s as usize) as u32).to_le_bytes());
            writer.0.push(expected);
            fail.push(writer.jcc(0x85));
        }
        let dst = match op {
            Inst::Nop => continue,
            Inst::Exit => {
                fail.push(writer.jump());
                continue;
            }
            Inst::Intrinsic(d, _) | Inst::NumberLiteral(d) | Inst::TypeOfNumber(d) => d,
            Inst::Abs(d, src) => {
                writer.literal(15, (-0.0f64).to_bits());
                writer.xmm(0x66, 0x55, 15, src); // andnpd: clear only the sign bit
                writer.copy_number(d, 15);
                d
            }
            Inst::Jump(t) => {
                links.push((writer.jump(), t));
                continue;
            }
            Inst::Truth(src, truth, t) => {
                writer.primitive_tag(src, None, &mut fail);
                writer.xmm(0x66, 0x57, 15, 15); // zero
                writer.xmm(0x66, 0x2e, src, 15);
                // ZF is set for both zero and unordered (NaN).
                let at = writer.jcc(if truth { 0x85 } else { 0x84 });
                if t == usize::MAX {
                    done = Some(at);
                } else {
                    links.push((at, t));
                }
                continue;
            }
            Inst::Unit(dst, unit) => {
                writer.literal(dst, f64::from(unit).to_bits());
                dst
            }
            Inst::Not(dst, src) => {
                writer.primitive_tag(src, None, &mut fail);
                writer.0.extend([0x31, 0xc0]); // xor eax,eax
                writer.xmm(0x66, 0x57, 15, 15);
                writer.xmm(0x66, 0x2e, src, 15);
                writer.0.extend([0x0f, 0x94, 0xc0]); // sete al for either zero or NaN
                writer.xmm(0xf2, 0x2a, dst, 0);
                dst
            }
            Inst::CompareNames(value, dst, ..) | Inst::Boolean(dst, value) => {
                writer.literal(dst, f64::from(u8::from(value)).to_bits());
                dst
            }
            Inst::CopyPrimitive(dst, src) => {
                writer.primitive_tag(src, Some(dst), &mut fail);
                writer.copy_number(dst, src);
                continue;
            }
            Inst::CompareUnits(kind, dst, a, b) | Inst::Compare(kind, dst, a, b) => {
                writer.compare_numbers(kind, dst, a, b)?;
                dst
            }
            Inst::Unless(a, b, equal, t) | Inst::UnlessUnits(a, b, equal, t) => {
                writer.xmm(0x66, 0x2e, a, b); // unordered is neither above nor above/equal
                let at = writer.jcc(if equal { 0x82 } else { 0x86 });
                if t == usize::MAX {
                    done = Some(at);
                } else {
                    links.push((at, t));
                }
                continue;
            }
            Inst::Set(dst, bits) => {
                writer.literal(dst, bits);
                dst
            }
            Inst::Field(dst, k) => {
                writer.scalar(0x10, dst, offset_of!(Frame, fields) + 8 * k as usize);
                dst
            }
            Inst::ReadBack(dst) => {
                writer.scalar(0x10, dst, offset_of!(Frame, property));
                dst
            }
            Inst::StoreField(src) => {
                writer.scalar(0x11, src, offset_of!(Frame, property));
                continue;
            }
            Inst::Project(dst, s) => {
                // The preceding load placed the projected field in this XMM
                // slot. The VM tag still denotes the original row object.
                writer.copy_number(dst, s);
                dst
            }
            Inst::Move(dst, s) => {
                if kernel.roots & (1 << s) != 0 {
                    writer.number_tag(dst, checks.tag?);
                    continue;
                }
                writer.copy_number(dst, s);
                dst
            }
            Inst::Math(O::Rem, dst, a, b) => {
                writer.remainder(dst, a, b, &mut fail);
                dst
            }
            Inst::Math(kind, dst, a, b) if kind.is_numeric_transform() => {
                writer.transform(kind, dst, a, b, &mut fail)?;
                dst
            }
            Inst::Math(kind, dst, a, b) => {
                let b = if matches!(kind, O::Inc | O::Dec) {
                    14
                } else {
                    b
                };
                let out = if dst == b && a != dst { 15 } else { dst };
                if a != out {
                    writer.copy_number(out, a);
                }
                let opcode = match kind {
                    O::Add | O::Inc => 0x58,
                    O::Sub | O::Dec => 0x5c,
                    O::Mul => 0x59,
                    O::Div => 0x5e,
                    _ => return None,
                };
                writer.xmm(0xf2, opcode, out, b);
                if out != dst {
                    writer.copy_number(dst, out);
                }
                dst
            }
            Inst::Rem(dst, key, divisor) => {
                // Only exact positive i32 and +0. Reject the sign bit including -0.
                writer.xmm(0x66, 0x50, 0, key); // movmskpd eax,key
                writer.0.extend([0xa8, 1]);
                fail.push(writer.jcc(0x85));
                writer.xmm(0xf2, 0x2c, 0, key);
                writer.xmm(0xf2, 0x2a, 15, 0);
                writer.xmm(0x66, 0x2e, 15, key);
                fail.push(writer.jcc(0x8a));
                fail.push(writer.jcc(0x85));
                if (divisor as u32).is_power_of_two() {
                    writer.0.push(0x25);
                    writer.0.extend((divisor - 1).to_le_bytes());
                    writer.xmm(0xf2, 0x2a, dst, 0);
                } else {
                    writer.0.extend([0x31, 0xd2, 0x41, 0xb8]); // xor edx,edx; mov r8d, divisor
                    writer.0.extend(divisor.to_le_bytes());
                    writer.0.extend([0x41, 0xf7, 0xf0]); // div r8d
                    writer.xmm(0xf2, 0x2a, dst, 2);
                }
                dst
            }
            Inst::Index(dst, view, key) | Inst::StoreIndex(dst, view, key) => {
                if kernel.reuse_index & (1 << i) == 0 {
                    // Round-trip to an exact signed index. Reject NaN, negative
                    // values, fractional and oversized keys before dereferencing.
                    writer.xmm(0xf2, 0x2c, 0, key); // cvttsd2si eax, key
                    writer.xmm(0xf2, 0x2a, 15, 0); // cvtsi2sd xmm15, eax
                    writer.xmm(0x66, 0x2e, 15, key);
                    fail.push(writer.jcc(0x8a)); // jp
                    fail.push(writer.jcc(0x85)); // jne
                    writer.0.extend([0x85, 0xc0]); // test eax,eax
                    fail.push(writer.jcc(0x88)); // js
                }
                let base = offset_of!(Frame, views) + size_of::<View>() * view as usize;
                writer.0.extend([0x48, 0x3b, 0x87]); // cmp rax, [rdi+len]
                writer
                    .0
                    .extend(((base + offset_of!(View, len)) as u32).to_le_bytes());
                fail.push(writer.jcc(0x83)); // jae
                let data = if kernel.cache_views {
                    VIEW_BASE[view as usize]
                } else {
                    writer.0.extend([0x48, 0x8b, 0x97]); // mov rdx, [rdi+data]
                    writer
                        .0
                        .extend(((base + offset_of!(View, data)) as u32).to_le_bytes());
                    2
                };
                let kind = kernel.arrays[view as usize].1;
                if matches!(op, Inst::StoreIndex(..)) {
                    let Kind::Scratch(format) = kind else {
                        return None;
                    };
                    writer.store_element(format, dst, data, &mut fail)?;
                    continue;
                }
                let kind = match kind {
                    Kind::Scratch(format) => typed_kind(format)?,
                    other => other,
                };
                writer.load_element(kind, dst, data);
                if matches!(kind, Kind::Records(_)) {
                    writer.0.extend([0x89, 0x87]); // mov [rdi+last], eax
                    writer.0.extend(
                        ((offset_of!(Frame, last) + 4 * view as usize) as u32).to_le_bytes(),
                    );
                    writer.number_tag(dst, checks.tag?);
                    continue;
                }
                dst
            }
        };
        if let Some(tag) = checks.tag {
            writer.number_tag(dst, tag);
        }
    }
    labels[kernel.ops.len()] = writer.0.len();
    for (at, t) in links {
        writer.bind(at, labels[t]);
    }
    writer.0.extend([0xff, 0xc1, 0x3b, 0x8f]); // inc ecx; cmp ecx,[rdi+limit]
    writer
        .0
        .extend((offset_of!(Frame, limit) as u32).to_le_bytes());
    let again = writer.jcc(0x82);
    writer.bind(again, head);
    writer.bind(done?, writer.0.len());
    for r in 0..kernel.slots {
        writer.scalar(0x11, r as u8, offset_of!(Frame, values) + 8 * r);
    }
    writer.0.extend([0x89, 0xc8, 0xc3]);
    for at in fail {
        writer.bind(at, writer.0.len());
    }
    writer.0.extend([0x89, 0xc8, 0xf7, 0xd0, 0xc3]); // mov eax,ecx; not eax; ret
    Some(Image(writer.0))
}
