//! Forward a numeric push to the matching pop on a guarded empty array.
//! Neither operation is observable between the two call sites.
use super::{Action, Context, Input, Inst, O, V};
use crate::{JsObject, js_string};

const PUSH: u8 = 238;
const POP: u8 = 239;
pub(super) fn restore(ctx: &Context, tag: u8) -> Option<JsObject> {
    let objects = ctx.vm.frame().realm.intrinsics().objects();
    match tag {
        PUSH => Some(objects.array_push().into()),
        POP => Some(objects.array_pop().into()),
        _ => None,
    }
}

pub(super) fn check(ctx: &Context, reg: u32) -> Option<()> {
    ctx.check_runtime_limits().ok()?;
    if ctx.vm.stack.stack.len().checked_add(3)? >= ctx.vm.runtime_limits.stack_size_limit() {
        return None;
    }
    let a = ctx.vm.get_register(reg as usize).as_object()?;
    if !a.is_array() || !a.extensible() {
        return None;
    }
    let obj = a.try_borrow().ok()?;
    let intrinsics = ctx.vm.frame().realm.intrinsics();
    if obj.shape().to_addr_usize() != intrinsics.templates().array().shape().to_addr_usize()
        || obj.properties().storage.first()?.as_number() != Some(0.)
        || obj.properties().index_property_keys().next().is_some()
    {
        return None;
    }
    let proto = intrinsics.constructors().array().prototype();
    if !JsObject::equals(&obj.prototype()?, &proto) {
        return None;
    }
    let methods = proto.try_borrow().ok()?;
    for (name, tag) in [(js_string!("push"), PUSH), (js_string!("pop"), POP)] {
        let target = methods
            .properties()
            .get(&name.into())?
            .value()?
            .as_object()?;
        if !JsObject::equals(&target, &restore(ctx, tag)?) {
            return None;
        }
    }
    // Even a pristine array can inherit a setter for its next index.
    let mut next = Some(proto.clone());
    for _ in 0..16 {
        let Some(holder) = next else { return Some(()) };
        if !holder.is_array() && !holder.is_ordinary() {
            return None;
        }
        let p = holder.try_borrow().ok()?;
        if p.properties().get(&0u32.into()).is_some() {
            return None;
        }
        next = p.prototype();
    }
    None
}

pub(super) fn lower(
    ctx: &Context,
    input: Input<'_>,
    out: &mut [Option<Inst>],
    slot: &mut impl FnMut(u32) -> Option<u8>,
) -> Option<u32> {
    let facts = &input.instructions[..out.len()];
    let count = facts.iter().position(|f| f.action == Action::Count)?;
    let push = facts.iter().position(|f| f.action == Action::CallOne)?;
    let pop = facts.iter().position(|f| f.action == Action::CallZero)?;
    // No branch may enter or leave the pair. The only intervening
    // expression allowed is an independent register move.
    for f in &facts[count + 1..] {
        match f.action {
            Action::Compute(id) if input.operation_site(id)?.output.is_some() => {}
            Action::Define(_)
            | Action::Push(_)
            | Action::Pop(_)
            | Action::Discard
            | Action::CallOne
            | Action::CallZero => {}
            _ => return None,
        }
    }
    let method = |start: usize, name: crate::JsString| {
        let Action::Define(id) = facts.get(start)?.action else {
            return None;
        };
        let recv = input.value(id)?;
        let V::Move(base) = recv.origin else {
            return None;
        };
        let Action::Compute(id) = facts.get(start + 1)?.action else {
            return None;
        };
        let op = input.operation_site(id)?;
        let O::Named(ic) = op.kind else { return None };
        let dst = input.value(op.output?)?.register;
        if ctx.vm.frame().code_block.ic.get(ic as usize)?.name != name
            || op.lhs.register != recv.register
            || dst == recv.register
            || facts.get(start + 2)?.action != Action::Push(recv.register)
            || facts.get(start + 3)?.action != Action::Push(dst)
        {
            return None;
        }
        Some((base.register, recv.register, dst))
    };
    let start = count + 1;
    let (root, _, first) = method(start, js_string!("push"))?;
    let second = pop.checked_sub(4)?;
    let (base, recv, last) = method(second, js_string!("pop"))?;
    if root != base
        || push < start + 5
        || !(push + 2..=push + 3).contains(&second)
        || facts[push + 1].action != Action::Discard
    {
        return None;
    }
    let Action::Push(arg) = facts[push - 1].action else {
        return None;
    };
    let Action::Pop(result) = facts.get(pop + 1)?.action else {
        return None;
    };
    if result == recv || result == last {
        return None;
    }
    if second == push + 3 {
        let Action::Define(id) = facts[push + 2].action else {
            return None;
        };
        let mv = input.value(id)?;
        if mv.register == result || !matches!(mv.origin,V::Move(src) if src.register!=result) {
            return None;
        }
    }
    check(ctx, root)?;
    out[start + 1] = Some(Inst::Intrinsic(slot(first)?, PUSH));
    out[second + 1] = Some(Inst::Intrinsic(slot(last)?, POP));
    for i in [
        start + 2,
        start + 3,
        push,
        push + 1,
        second + 2,
        second + 3,
        pop,
        pop + 1,
    ] {
        out[i] = Some(Inst::Nop);
    }
    let source = slot(arg)?;
    out[push - 1] = Some(Inst::Math(O::Pos, slot(result)?, source, source));
    Some(root)
}
