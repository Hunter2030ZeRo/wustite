//! Only replace calls on immutable primitive strings. Every batch checks
//! the active realm's original method and the live receiver representation.
use super::{Action, Context, Input, Inst, Kind, O, V};
use crate::{JsObject, js_string, vm::jit::structure_map::LeafCall};

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
pub(super) enum Method {
    CharAt = 240,
    Code,
    Part,
    Concat,
}

impl Method {
    fn object(self, ctx: &Context) -> JsObject {
        let objects = ctx.vm.frame().realm.intrinsics().objects();
        match self {
            Self::CharAt => objects.string_char_at(),
            Self::Code => objects.string_char_code_at(),
            Self::Part => objects.string_substring(),
            Self::Concat => objects.string_concat(),
        }
        .into()
    }

    pub(super) fn restore(ctx: &Context, tag: u8) -> Option<JsObject> {
        Some(
            [Self::CharAt, Self::Code, Self::Part, Self::Concat]
                .into_iter()
                .find(|m| *m as u8 == tag)?
                .object(ctx),
        )
    }

    fn name(self) -> crate::JsString {
        match self {
            Self::CharAt => js_string!("charAt"),
            Self::Code => js_string!("charCodeAt"),
            Self::Part => js_string!("substring"),
            Self::Concat => js_string!("concat"),
        }
    }

    pub(super) fn check(self, ctx: &Context) -> Option<()> {
        ctx.check_runtime_limits().ok()?;
        let depth = match self {
            Self::Part => 4,
            Self::Concat => 5,
            _ => 3,
        };
        if ctx.vm.stack.stack.len().checked_add(depth)? >= ctx.vm.runtime_limits.stack_size_limit()
        {
            return None;
        }
        let proto = ctx
            .vm
            .frame()
            .realm
            .intrinsics()
            .constructors()
            .string()
            .prototype();
        let own = proto
            .try_borrow()
            .ok()?
            .properties()
            .get(&self.name().into())?;
        JsObject::equals(&own.value()?.as_object()?, &self.object(ctx)).then_some(())
    }

    // Recognize s.charAt(i), s.charCodeAt(i) and s.substring(i, i+1).
    // The receiver copy and end expression still produce their VM values.
    pub(super) fn read(
        block: &crate::vm::CodeBlock,
        ctx: Option<&Context>,
        map: Input<'_>,
        call: LeafCall,
    ) -> Option<(Self, u32, Kind)> {
        let code = map.instructions;
        let at = call.callee_at.checked_sub(2)?;
        let Action::Define(id) = code.get(at.checked_sub(1)?)?.action else {
            return None;
        };
        let copy = map.value(id)?;
        let V::Move(src) = copy.origin else {
            return None;
        };
        let Action::Compute(site) = code[at].action else {
            return None;
        };
        let op = map.operation_site(site)?;
        let O::Named(ic) = op.kind else { return None };
        if op.lhs.register != copy.register
            || map.value(op.output?)?.register != call.callee
            || code[at + 1].action != Action::Push(copy.register)
            // The leaf proof permits straight-line argument expressions.
            // They execute normally between the saved callee and the push.
            || call.first_at < at + 3
            // After both pushes the compiler may reuse their temporary
            // registers for a computed index. Require a fresh definition.
            || ([copy.register, call.callee].contains(&call.argument)
                && !code[at+3..call.first_at].iter().any(|f| {
                    let value=match f.action {
                        Action::Define(id)=>Some(id),
                        Action::Compute(id)=>map.operation_site(id).and_then(|op|op.output),
                        _=>None,
                    };
                    value.and_then(|id|map.value(id)).is_some_and(|v|v.register==call.argument)
                }))
            || copy.register == call.callee
            || call.third.is_some()
        {
            return None;
        }
        let name = &block.ic.get(ic as usize)?.name;
        let method = [Self::CharAt, Self::Code, Self::Part]
            .into_iter()
            .find(|m| m.name() == *name)?;
        if let Some(ctx) = ctx {
            method.check(ctx)?;
        }
        if method == Self::Part {
            let second = call.second?;
            if call.second_at? != call.first_at + 3 || second == call.argument {
                return None;
            }
            let Action::Define(unit) = code[call.first_at + 1].action else {
                return None;
            };
            let one = map.value(unit)?;
            let Action::Compute(id) = code[call.first_at + 2].action else {
                return None;
            };
            let add = map.operation_site(id)?;
            if one.origin != V::Integer(1)
                || one.register == call.argument
                || add.kind != O::Add
                || add.lhs.register != call.argument
                || add.rhs?.register != one.register
                || map.value(add.output?)?.register != second
            {
                return None;
            }
        } else if call.second.is_some() {
            return None;
        }
        let Some(ctx) = ctx else {
            // The cold plan accepts both string representations. Widen
            // Latin-1 at entry, preserving UTF-16 indexing semantics.
            let kind = if method == Self::Code {
                Kind::U16
            } else {
                Kind::Utf16
            };
            return Some((method, src.register, kind));
        };
        let s = ctx.vm.get_register(src.register as usize).as_string()?;
        let kind = match (s.variant(), method == Self::Code) {
            (boa_string::JsStrVariant::Latin1(_), true) => Kind::U8,
            (boa_string::JsStrVariant::Utf16(_), true) => Kind::U16,
            (boa_string::JsStrVariant::Latin1(_), false) => Kind::Latin1,
            (boa_string::JsStrVariant::Utf16(_), false) => Kind::Utf16,
        };
        Some((method, src.register, kind))
    }

    pub(super) fn lower(
        self,
        call: LeafCall,
        ops: &mut [Option<Inst>],
        slot: &mut impl FnMut(u32) -> Option<u8>,
    ) -> Option<()> {
        ops[call.callee_at - 2] = Some(Inst::Intrinsic(slot(call.callee)?, self as u8));
        for i in [
            call.callee_at - 1,
            call.callee_at,
            call.first_at,
            call.result_at - 1,
        ] {
            ops[i] = Some(Inst::Nop);
        }
        if let Some(at) = call.second_at {
            ops[at] = Some(Inst::Nop);
        }
        ops[call.result_at] = Some(Inst::Index(slot(call.result)?, 0, slot(call.argument)?));
        Some(())
    }
}

/// An indexed unit concatenated with one to three literal units has a
/// known length. Keep only the first unit live and rebuild the VM string
/// once per poll. Reject any other use of the result in the loop.
pub(super) struct Concat {
    pub(super) result: u32,
    pub(super) suffix: Vec<u16>,
}
impl Concat {
    pub(super) fn lower(
        ctx: &Context,
        map: Input<'_>,
        call: LeafCall,
        ops: &mut [Option<Inst>],
        slot: &mut impl FnMut(u32) -> Option<u8>,
    ) -> Option<(Self, u32, Kind)> {
        let code = map.instructions;
        let compute = |i: usize| {
            let Action::Compute(id) = code.get(i)?.action else {
                return None;
            };
            map.operation_site(id)
        };
        let def = |i: usize| {
            let Action::Define(id) = code.get(i)?.action else {
                return None;
            };
            map.value(id)
        };
        let start = call.callee_at.checked_sub(5)?;
        let base = def(start)?;
        let V::Move(root) = base.origin else {
            return None;
        };
        let key = def(start + 1)?;
        let element = compute(start + 2)?;
        let recv = map.value(element.output?)?.register;
        let method = compute(start + 3)?;
        let O::Named(ic) = method.kind else {
            return None;
        };
        let block = &ctx.vm.frame().code_block;
        if block.ic.get(ic as usize)?.name != Method::Concat.name()
            || element.kind != O::Element
            || element.lhs.register != base.register
            || element.rhs?.register != key.register
            || !matches!(key.origin, V::Move(_))
            || base.register == key.register
            || method.lhs.register != recv
            || map.value(method.output?)?.register != call.callee
            || code[start + 4].action != Action::Push(recv)
            || recv == call.callee
            || [recv, call.callee].contains(&call.result)
        {
            return None;
        }
        let kind = super::kind(ctx.vm.get_register(root.register as usize))?;
        if !matches!(kind, Kind::Latin1 | Kind::Utf16) {
            return None;
        }
        Method::Concat.check(ctx)?;
        let mut suffix = Vec::new();
        let mut cursor = start + 6;
        for reg in [Some(call.argument), call.second, call.third]
            .into_iter()
            .flatten()
        {
            let arg = def(cursor)?;
            let V::Literal(i) = arg.origin else {
                return None;
            };
            let crate::vm::Constant::String(s) = block.constants.get(i as usize)? else {
                return None;
            };
            if reg != recv
                || arg.register != reg
                || code.get(cursor + 1)?.action != Action::Push(reg)
                || s.len() != 1
            {
                return None;
            }
            suffix.push(s.code_unit_at(0)?);
            cursor += 2;
        }
        if cursor + 1 != call.result_at {
            return None;
        }
        let len = compute(cursor + 2)?;
        let dst = map.value(len.output?)?.register;
        if len.lhs.register != call.result
            || !matches!(len.kind, O::Length(_))
            || dst == call.result
        {
            return None;
        }
        for (i, fact) in code.iter().enumerate() {
            if (start + 2..=cursor + 2).contains(&i) {
                continue;
            }
            match fact.action {
                Action::Compute(id) => {
                    let op = map.operation_site(id)?;
                    if op.lhs.register == call.result
                        || op.rhs.is_some_and(|r| r.register == call.result)
                        || op
                            .output
                            .and_then(|v| map.value(v))
                            .is_some_and(|v| v.register == call.result)
                    {
                        return None;
                    }
                }
                Action::Define(id) => {
                    let v = map.value(id)?;
                    if v.register == call.result
                        || matches!(v.origin,V::Move(r) if r.register==call.result)
                    {
                        return None;
                    }
                }
                Action::Count | Action::Jump(_) => {}
                _ => return None,
            }
        }
        ops[start + 2] = Some(Inst::Index(slot(call.result)?, 0, slot(key.register)?));
        ops[start + 3] = Some(Inst::Intrinsic(slot(call.callee)?, Method::Concat as u8));
        for i in start + 4..=cursor + 1 {
            if !matches!(code[i].action, Action::Define(_)) {
                ops[i] = Some(Inst::Nop);
            }
        }
        ops[cursor + 2] = Some(Inst::Set(slot(dst)?, ((suffix.len() + 1) as f64).to_bits()));
        Some((
            Self {
                result: call.result,
                suffix,
            },
            root.register,
            kind,
        ))
    }
}
