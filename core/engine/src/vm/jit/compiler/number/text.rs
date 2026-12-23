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
}

impl Method {
    fn object(self, ctx: &Context) -> JsObject {
        let objects = ctx.vm.frame().realm.intrinsics().objects();
        match self {
            Self::CharAt => objects.string_char_at(),
            Self::Code => objects.string_char_code_at(),
            Self::Part => objects.string_substring(),
        }
        .into()
    }

    pub(super) fn restore(ctx: &Context, tag: u8) -> Option<JsObject> {
        Some(
            [Self::CharAt, Self::Code, Self::Part]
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
        }
    }

    pub(super) fn check(self, ctx: &Context) -> Option<()> {
        ctx.check_runtime_limits().ok()?;
        let depth = if self == Self::Part { 4 } else { 3 };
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
    pub(super) fn read(ctx: &Context, map: Input<'_>, call: LeafCall) -> Option<(Self, u32, Kind)> {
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
            || call.first_at != at + 3
            || [copy.register, call.callee].contains(&call.argument)
            || copy.register == call.callee
            || call.third.is_some()
        {
            return None;
        }
        let name = &ctx.vm.frame().code_block.ic.get(ic as usize)?.name;
        let method = [Self::CharAt, Self::Code, Self::Part]
            .into_iter()
            .find(|m| m.name() == *name)?;
        method.check(ctx)?;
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
