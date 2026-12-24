//! Use the actual function popped by Call, never the spelling of a JS name.
//! Guards leave the original stack intact until the entire operation succeeds.
use super::json;
use crate::{Context, JsObject, vm::LoopStats};

pub(super) fn apply(ctx: &mut Context, arity: usize, stats: &mut LoopStats) -> Option<()> {
    ctx.check_runtime_limits().ok()?;
    let stack = &ctx.vm.stack.stack;
    let base = stack.len().checked_sub(arity + 2)?;
    let callee = stack[base + 1].as_object()?;
    let objects = ctx.vm.frame().realm.intrinsics().objects();
    let result = if arity == 1 && JsObject::equals(&callee, &objects.json_parse().into()) {
        let text = stack[base + 2].clone();
        let value = json::parse(&text, ctx)?;
        stats.mixed_json_parses += 1;
        value
    } else if arity == 1 && JsObject::equals(&callee, &objects.json_stringify().into()) {
        let arg = stack[base + 2].clone();
        let value = json::stringify(&arg, ctx)?;
        stats.mixed_json_strings += 1;
        value
    } else {
        return None;
    };
    ctx.vm.stack.stack.truncate(base);
    ctx.vm.stack.push(result);
    Some(())
}
