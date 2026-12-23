//! Recognize straight-line Math calls without retaining realm objects.
//! Only operand-stack traffic is elided. Argument expressions are lowered
//! normally and all register writes (including the receiver) survive exits.
use super::{Action, Context, Input, Inst, O, V, inline::Target};
use crate::{JsObject, js_string};

const MATH: u8 = 245;
const POW: u8 = 252;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(in crate::vm::jit::compiler) enum Unary {
    Sign = 232,
    Clz32,
    Abs = 246,
    Sqrt,
    Floor,
    Ceil,
    Trunc,
    Fround,
}

impl Unary {
    const ALL: [Self; 8] = [
        Self::Sign,
        Self::Clz32,
        Self::Abs,
        Self::Sqrt,
        Self::Floor,
        Self::Ceil,
        Self::Trunc,
        Self::Fround,
    ];
    fn name(self) -> crate::JsString {
        match self {
            Self::Sign => js_string!("sign"),
            Self::Clz32 => js_string!("clz32"),
            Self::Abs => js_string!("abs"),
            Self::Sqrt => js_string!("sqrt"),
            Self::Floor => js_string!("floor"),
            Self::Ceil => js_string!("ceil"),
            Self::Trunc => js_string!("trunc"),
            Self::Fround => js_string!("fround"),
        }
    }

    fn supported(self) -> bool {
        !matches!(self, Self::Floor | Self::Ceil | Self::Trunc)
            || super::isa::host() & super::isa::SSE41 != 0
    }
}

pub(super) fn restore(ctx: &Context, tag: u8) -> Option<JsObject> {
    let objects = ctx.vm.frame().realm.intrinsics().objects();
    match tag {
        MATH => Some(objects.math()),
        POW => Some(objects.math_pow().into()),
        234 => Some(objects.math_min().into()),
        235 => Some(objects.math_max().into()),
        236 => Some(objects.math_imul().into()),
        _ => Some(
            match Unary::ALL.into_iter().find(|&op| op as u8 == tag)? {
                Unary::Sign => objects.math_sign(),
                Unary::Clz32 => objects.math_clz32(),
                Unary::Abs => objects.math_abs(),
                Unary::Sqrt => objects.math_sqrt(),
                Unary::Floor => objects.math_floor(),
                Unary::Ceil => objects.math_ceil(),
                Unary::Trunc => objects.math_trunc(),
                Unary::Fround => objects.math_fround(),
            }
            .into(),
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(in crate::vm::jit::compiler) enum Binary {
    Min = 234,
    Max,
    Imul,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Method {
    Unary(Unary),
    Binary(Binary),
    Square,
}

impl Method {
    fn name(self) -> crate::JsString {
        match self {
            Self::Unary(op) => op.name(),
            Self::Binary(Binary::Min) => js_string!("min"),
            Self::Binary(Binary::Max) => js_string!("max"),
            Self::Binary(Binary::Imul) => js_string!("imul"),
            Self::Square => js_string!("pow"),
        }
    }
    fn tag(self) -> u8 {
        match self {
            Self::Unary(op) => op as u8,
            Self::Binary(op) => op as u8,
            Self::Square => POW,
        }
    }
    fn find(name: &crate::JsString) -> Option<Self> {
        Unary::ALL
            .into_iter()
            .filter(|op| op.supported())
            .map(Self::Unary)
            .chain([
                Self::Square,
                Self::Binary(Binary::Min),
                Self::Binary(Binary::Max),
                Self::Binary(Binary::Imul),
            ])
            .find(|m| m.name() == *name)
    }
}

pub(super) struct Guard {
    binding: u32,
    methods: Vec<Method>,
    depth: usize,
}
impl Guard {
    pub(super) fn check(&self, ctx: &Context) -> Option<()> {
        ctx.check_runtime_limits().ok()?;
        if ctx.vm.stack.stack.len().checked_add(self.depth)?
            >= ctx.vm.runtime_limits.stack_size_limit()
        {
            return None;
        }
        self.check_object(ctx, &Target::Binding(self.binding, None).load(ctx)?)
    }
    pub(super) fn check_leaf(
        &self,
        ctx: &Context,
        fun: &crate::builtins::function::OrdinaryFunction,
        arity: usize,
    ) -> Option<()> {
        // The inlined function contributes one more active frame at the
        // Math call. Resolve Math in that closure, never in the caller.
        let code = fun.codeblock();
        let limits = &ctx.vm.runtime_limits;
        if ctx.vm.frames.len().saturating_add(ctx.vm.host_call_depth) >= limits.recursion_limit()
            || ctx
                .vm
                .stack
                .stack
                .len()
                .checked_add(2 + arity + code.register_count as usize + self.depth)?
                >= limits.stack_size_limit()
            || !matches!(
                code.bindings.get(self.binding as usize)?.scope(),
                boa_ast::scope::BindingLocatorScope::GlobalObject
            )
        {
            return None;
        }
        let realm = fun.realm();
        let env = fun
            .environments
            .current_declarative_ref(realm.environment())?;
        let global = realm.global_object();
        if env.with() || env.poisoned() || !global.is_ordinary() {
            return None;
        }
        let object = global
            .try_borrow()
            .ok()?
            .properties()
            .get(&js_string!("Math").into())?
            .value()?
            .as_object()?;
        self.check_object(ctx, &object)
    }

    fn check_object(&self, ctx: &Context, object: &JsObject) -> Option<()> {
        if !JsObject::equals(object, &restore(ctx, MATH)?) {
            return None;
        }
        let math = object.try_borrow().ok()?;
        for &op in &self.methods {
            let property = math.properties().get(&op.name().into())?;
            if !JsObject::equals(&property.value()?.as_object()?, &restore(ctx, op.tag())?) {
                return None;
            }
        }
        Some(())
    }
}

#[derive(Clone, Copy)]
enum Value {
    Reg(u32),
    Temp(usize),
}
#[derive(Clone, Copy)]
enum Item {
    Callee(Method),
    Arg(Value),
}
#[derive(Clone, Copy)]
enum Step {
    Object(u32, u8),
    Save(Value, u32),
    Apply(Method, Value, Value, Value),
    Skip,
}

pub(super) struct Calls {
    steps: Vec<Option<Step>>,
    pub(super) guard: Guard,
    pub(super) temps: usize,
}

// A small leaf has at most 24 registers. Model saved arguments as
// additional virtual registers in the same 32-bit liveness set.
#[derive(Clone, Copy)]
pub(super) enum LeafStep {
    Kill(u32),
    Save(u32, u32),
    Apply(Method, u32, u32, u32),
    Skip,
}

impl Calls {
    pub(super) fn leaf(
        block: &crate::vm::CodeBlock,
        map: Input<'_>,
        steps: &mut [Option<LeafStep>; 32],
    ) -> Option<Guard> {
        let calls = Self::parse(block, map, true)?;
        if calls.temps > 8 {
            return None;
        }
        let index = |v| match v {
            Value::Reg(r) => r,
            Value::Temp(n) => 24 + n as u32,
        };
        for (dst, step) in steps.iter_mut().zip(calls.steps) {
            *dst = step.map(|s| match s {
                Step::Object(r, _) => LeafStep::Kill(r),
                Step::Skip => LeafStep::Skip,
                Step::Save(d, r) => LeafStep::Save(index(d), r),
                Step::Apply(op, d, a, b) => LeafStep::Apply(op, index(d), index(a), index(b)),
            });
        }
        Some(calls.guard)
    }

    pub(super) fn read(
        block: &crate::vm::CodeBlock,
        map: Input<'_>,
        ctx: Option<&Context>,
    ) -> Option<Self> {
        let calls = Self::parse(block, map, false)?;
        // AOT has no live realm. run_batch validates the original objects
        // and methods on every entry, including the first.
        if let Some(ctx) = ctx {
            calls.guard.check(ctx)?;
        }
        Some(calls)
    }

    // Match receiver/method pushes and consume operands in stack order.
    // Nested calls can hand a result directly to the enclosing call.
    fn parse(block: &crate::vm::CodeBlock, map: Input<'_>, leaf: bool) -> Option<Self> {
        let code = map.instructions;
        let mut steps = vec![None; code.len()];
        let mut stack = Vec::new();
        let mut binding = None;
        let mut methods = Vec::new();
        let mut peak = 0;
        let mut depth = 0;
        let mut temps = 0;
        let mut counted = leaf;
        let mut targets = Vec::new();
        let mut inside = vec![false; code.len()];
        let temp = |stack: &[Item], temps: &mut usize| {
            let n = stack
                .iter()
                .filter(|item| matches!(item, Item::Arg(_)))
                .count();
            *temps = (*temps).max(n + 1);
            Value::Temp(n)
        };
        for (i, f) in code.iter().enumerate() {
            inside[i] = !stack.is_empty() || steps[i].is_some();
            if steps[i].is_some() {
                continue;
            }
            let mut step = Step::Skip;
            match f.action {
                Action::Count if !counted => {
                    counted = true;
                    continue;
                }
                Action::Define(id) if counted => {
                    let global = map.value(id)?;
                    let V::Global(index) = global.origin else {
                        continue;
                    };
                    let locator = block.bindings.get(index as usize)?;
                    // Leave unrelated names (including cold return arms)
                    // to normal plan validation and replay.
                    if *locator.name() != js_string!("Math") && stack.is_empty() {
                        continue;
                    }
                    if !locator.is_global()
                        || *locator.name() != js_string!("Math")
                        || binding.replace(index).is_some_and(|prev| prev != index)
                    {
                        return None;
                    }
                    let Action::Compute(site) = code.get(i + 1)?.action else {
                        return None;
                    };
                    let op = map.operation_site(site)?;
                    let O::Named(ic) = op.kind else { return None };
                    let recv = global.register;
                    let method = map.value(op.output?)?.register;
                    let kind = Method::find(&block.ic.get(ic as usize)?.name)?;
                    if recv == method
                        || op.lhs.register != recv
                        || code.get(i + 2)?.action != Action::Push(recv)
                        || code.get(i + 3)?.action != Action::Push(method)
                    {
                        return None;
                    }
                    step = Step::Object(recv, MATH);
                    steps[i + 1] = Some(Step::Object(method, kind.tag()));
                    steps[i + 2..=i + 3].fill(Some(Step::Skip));
                    stack.push(Item::Callee(kind));
                    depth += 2;
                    if !methods.contains(&kind) {
                        methods.push(kind);
                    }
                }
                Action::Push(r) if !stack.is_empty() => {
                    let value =
                        if matches!(code.get(i + 1)?.action, Action::CallOne | Action::CallTwo) {
                            Value::Reg(r)
                        } else {
                            let saved = temp(&stack, &mut temps);
                            step = Step::Save(saved, r);
                            saved
                        };
                    stack.push(Item::Arg(value));
                    depth += 1;
                }
                Action::CallOne | Action::CallTwo => {
                    let two = f.action == Action::CallTwo;
                    let Item::Arg(last) = stack.pop()? else {
                        return None;
                    };
                    let first = if two {
                        let Item::Arg(v) = stack.pop()? else {
                            return None;
                        };
                        v
                    } else {
                        last
                    };
                    let Item::Callee(kind) = stack.pop()? else {
                        return None;
                    };
                    if two == matches!(kind, Method::Unary(_)) {
                        return None;
                    }
                    if kind == Method::Square {
                        let Action::Define(id) = code[i.checked_sub(2)?].action else {
                            return None;
                        };
                        let v = map.value(id)?;
                        if v.origin != V::Integer(2)
                            || !matches!(last,Value::Reg(r) if r==v.register)
                        {
                            return None;
                        }
                    }
                    depth -= if two { 4 } else { 3 };
                    let dst = if let Action::Pop(r) = code.get(i + 1)?.action {
                        steps[i + 1] = Some(Step::Skip);
                        Value::Reg(r)
                    } else {
                        if stack.is_empty() {
                            return None;
                        }
                        let saved = temp(&stack, &mut temps);
                        stack.push(Item::Arg(saved));
                        depth += 1;
                        saved
                    };
                    step = Step::Apply(kind, dst, first, last);
                }
                Action::Jump(pc) => {
                    if !stack.is_empty() {
                        return None;
                    }
                    targets.push(pc);
                    continue;
                }
                Action::Compute(id) => {
                    match map.operation_site(id)?.kind {
                        O::JumpIf(t, _)
                        | O::JumpUnlessLess(t)
                        | O::JumpUnlessLessEqual(t)
                        | O::JumpUnlessGreater(t)
                        | O::JumpUnlessGreaterEqual(t) => {
                            if !stack.is_empty() {
                                return None;
                            }
                            targets.push(t);
                        }
                        _ => {}
                    }
                    continue;
                }
                Action::Call | Action::CallZero | Action::CallThree => return None,
                _ if !stack.is_empty() => return None,
                _ => continue,
            }
            peak = peak.max(depth);
            steps[i] = Some(step);
        }
        if !stack.is_empty()
            || targets.iter().any(|&t| {
                code.binary_search_by_key(&t, |f| f.pc)
                    .is_ok_and(|i| inside[i])
            })
        {
            return None;
        }
        Some(Self {
            steps,
            guard: Guard {
                binding: binding?,
                methods,
                depth: peak,
            },
            temps,
        })
    }

    pub(super) fn lower(
        &self,
        len: usize,
        slot: &mut impl FnMut(u32) -> Option<u8>,
    ) -> Option<Vec<Option<Inst>>> {
        let mut result = vec![None; len];
        for (i, step) in self.steps.iter().take(len).enumerate() {
            let Some(step) = *step else { continue };
            let mut resolve = |v| match v {
                Value::Reg(r) => slot(r),
                Value::Temp(n) => Some(super::N.checked_sub(n + 1)? as u8),
            };
            result[i] = Some(match step {
                Step::Skip => Inst::Nop,
                Step::Object(r, tag) => Inst::Intrinsic(slot(r)?, tag),
                Step::Save(dst, r) => {
                    let d = resolve(dst)?;
                    let a = slot(r)?;
                    Inst::Math(O::Pos, d, a, a)
                }
                Step::Apply(method, dst, a, b) => {
                    method.apply(resolve(dst)?, resolve(a)?, resolve(b)?)
                }
            });
        }
        Some(result)
    }
}
impl Method {
    pub(super) fn apply(self, d: u8, a: u8, b: u8) -> Inst {
        match self {
            Self::Unary(op) => Inst::Unary(op, d, a),
            Self::Binary(op) => Inst::Binary(op, d, a, b),
            Self::Square => Inst::Math(O::Mul, d, a, a),
        }
    }
}
