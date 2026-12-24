//! Flatten a straight-line wrapper and calls to one ordinary numeric leaf.
//! Only the structure map and binding/argument indices survive compilation.
use super::super::number::inline::capture_value;
use super::{Action, Decoded, O, Op, Plan, Source, V};
use crate::{
    JsObject, JsValue,
    builtins::function::OrdinaryFunction,
    vm::jit::structure_map::{Input, Maps},
};
use std::rc::Rc;

pub(super) struct Nested {
    source: Source,
    map: Rc<Maps>,
    pub(super) extra_slots: usize,
    pub(super) calls: u8,
}

impl Nested {
    pub(super) fn matches(&self, fun: &OrdinaryFunction) -> bool {
        #[cfg(feature = "trace")]
        if fun.codeblock().traceable() {
            return false;
        }
        fun.is_ordinary() && Rc::ptr_eq(&self.map, &fun.codeblock().structure_map)
    }
    pub(super) fn target(&self, wrapper: &OrdinaryFunction, args: &[JsValue]) -> Option<JsObject> {
        resolve(self.source, wrapper, args)
    }
}

fn resolve(source: Source, wrapper: &OrdinaryFunction, args: &[JsValue]) -> Option<JsObject> {
    match source {
        Source::Argument(i) => args.get(i as usize)?.as_object(),
        Source::Capture(i) => capture_value(wrapper, i)?.into_object(),
        _ => None,
    }
}

#[derive(Default)]
struct Registers([Option<u8>; 24]);
impl Registers {
    fn read(&self, r: u32) -> Option<u8> {
        *self.0.get(r as usize)?
    }
    fn write(&mut self, r: u32, v: u8) -> Option<()> {
        *self.0.get_mut(r as usize)? = Some(v);
        Some(())
    }

    // Arguments of the inner function are the SSA values saved by Push,
    // even if the corresponding registers were reused before Call.
    fn step(
        &mut self,
        plan: &mut Plan,
        map: Input<'_>,
        action: Action,
        inner: Option<&[u8]>,
    ) -> Option<()> {
        if plan.ops.len() >= 96 {
            return None;
        }
        let (dst, lane) = match action {
            Action::Define(id) => {
                let def = map.value(id)?;
                let lane = match def.origin {
                    V::Argument(i) => {
                        if let Some(args) = inner {
                            *args.get(i as usize)?
                        } else {
                            plan.input(Source::Argument(i))
                        }
                    }
                    V::Binding(i) => plan.input(if inner.is_some() {
                        Source::InnerCapture(i)
                    } else {
                        Source::Capture(i)
                    }),
                    V::Move(src) => self.read(src.register)?,
                    V::Integer(x) => plan.push(Op::Literal(f64::from(x).to_bits())),
                    V::NumberBits(bits) => plan.push(Op::Literal(bits)),
                    _ => return None,
                };
                (def.register, lane)
            }
            Action::Compute(id) => {
                let op = map.operation_site(id)?;
                let kind = match op.kind {
                    O::Add => 0x58,
                    O::Sub => 0x5c,
                    O::Mul => 0x59,
                    O::Div => 0x5e,
                    _ => return None,
                };
                let a = self.read(op.lhs.register)?;
                let b = self.read(op.rhs?.register)?;
                (
                    map.value(op.output?)?.register,
                    plan.push(Op::Binary(kind, a, b)),
                )
            }
            _ => return None,
        };
        self.write(dst, lane)
    }
}

fn splice(plan: &mut Plan, code: &crate::vm::CodeBlock, args: &[u8]) -> Option<(u8, usize)> {
    let decoded = Decoded::leaf(code)?;
    let map = decoded.view();
    let (expr, src) = map.leaf_expression()?;
    let mut regs = Registers::default();
    for fact in expr {
        regs.step(plan, map, fact.action, Some(args))?;
    }
    Some((regs.read(src)?, expr.len() + 5))
}

pub(super) fn compile(
    wrapper: &OrdinaryFunction,
    args: &[JsValue],
    map: Input<'_>,
) -> Option<(Plan, u8, usize, Nested)> {
    let mut regs = Registers::default();
    let mut plan = Plan::default();
    let mut pushes = Vec::new();
    let mut nested: Option<Nested> = None;
    let mut inner_len = 0;
    let mut i = 0;
    let result = loop {
        let action = map.instructions.get(i)?.action;
        i += 1;
        let arity = match action {
            Action::Define(_) | Action::Compute(_) => {
                regs.step(&mut plan, map, action, None)?;
                continue;
            }
            Action::Push(r) => {
                if pushes.is_empty()
                    && let Some(tail) = map.instructions.get(i..i + 4)
                    && let Action::Pop(dst) = tail[0].action
                    && matches!(tail[1].action,Action::Result(v) if v==dst)
                    && matches!(tail[2].action, Action::CheckReturn)
                    && matches!(tail[3].action, Action::Return)
                {
                    break regs.read(r)?;
                }
                if pushes.is_empty() {
                    // The leaf has no this-dependent instructions.
                    if r != 0 {
                        return None;
                    }
                    pushes.push(u8::MAX);
                } else {
                    pushes.push(regs.read(r)?);
                }
                continue;
            }
            Action::CallZero => 0,
            Action::CallOne => 1,
            Action::CallTwo => 2,
            Action::CallThree => 3,
            _ => return None,
        };
        if pushes.len() != arity + 2 {
            return None;
        }
        let Op::Load(index) = plan.ops[pushes[1] as usize] else {
            return None;
        };
        let source = plan.inputs[index].0;
        let object = resolve(source, wrapper, args)?;
        let fun = object.downcast_ref::<OrdinaryFunction>()?;
        let code = fun.codeblock();
        if !fun.is_ordinary()
            || code.is_class_constructor()
            || !code.handlers.is_empty()
            || code.register_count > 24
        {
            return None;
        }
        let guard = nested.get_or_insert_with(|| Nested {
            source,
            map: code.structure_map.clone(),
            extra_slots: 0,
            calls: 0,
        });
        if guard.source != source || !guard.matches(&fun) || guard.calls >= 3 {
            return None;
        }
        guard.calls += 1;
        guard.extra_slots = guard
            .extra_slots
            .max(wrapper.codeblock().register_count as usize + pushes.len());
        let (lane, len) = splice(&mut plan, code, &pushes[2..])?;
        inner_len += len;
        let Action::Pop(dst) = map.instructions.get(i)?.action else {
            return None;
        };
        regs.write(dst, lane)?;
        i += 1;
        pushes.clear();
    };
    let guard = nested?;
    // A callable is not a number. Erase its unused load only after proving
    // that neither arithmetic nor the return value observes the function.
    let (source, lane) = plan
        .inputs
        .iter_mut()
        .find(|(src, _)| *src == guard.source)?;
    if result == *lane
        || plan
            .ops
            .iter()
            .any(|op| matches!(*op,Op::Binary(_,a,b) if a==*lane || b==*lane))
    {
        return None;
    }
    *source = Source::Unused;
    Some((plan, result, inner_len + i + 4, guard))
}
