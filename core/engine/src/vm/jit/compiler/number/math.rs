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
    Abs = 246,
    Sqrt,
    Floor,
    Ceil,
    Trunc,
    Fround,
}

impl Unary {
    const ALL: [Self; 6] = [
        Self::Abs,
        Self::Sqrt,
        Self::Floor,
        Self::Ceil,
        Self::Trunc,
        Self::Fround,
    ];
    fn name(self) -> crate::JsString {
        match self {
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
            || std::is_x86_feature_detected!("sse4.1")
    }
}

pub(super) fn restore(ctx: &Context, tag: u8) -> Option<JsObject> {
    let objects = ctx.vm.frame().realm.intrinsics().objects();
    match tag {
        MATH => Some(objects.math()),
        POW => Some(objects.math_pow().into()),
        _ => Some(
            match Unary::ALL.into_iter().find(|&op| op as u8 == tag)? {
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

pub(super) struct Guard {
    binding: u32,
    unary: u8,
    square: bool,
}

impl Guard {
    pub(super) fn check(&self, ctx: &Context) -> Option<()> {
        ctx.check_runtime_limits().ok()?;
        let depth = if self.square { 4 } else { 3 };
        if ctx.vm.stack.stack.len().checked_add(depth)? >= ctx.vm.runtime_limits.stack_size_limit()
        {
            return None;
        }
        let object = Target::Binding(self.binding, None).load(ctx)?;
        if !JsObject::equals(&object, &restore(ctx, MATH)?) {
            return None;
        }
        let math = object.try_borrow().ok()?;
        let check = |name: crate::JsString, tag| {
            let property = math.properties().get(&name.into())?;
            JsObject::equals(&property.value()?.as_object()?, &restore(ctx, tag)?).then_some(())
        };
        for op in Unary::ALL {
            if self.unary & (1 << (op as u8 - MATH)) != 0 {
                check(op.name(), op as u8)?;
            }
        }
        if self.square {
            check(js_string!("pow"), POW)?;
        }
        Some(())
    }
}

struct Site {
    start: usize,
    receiver: u32,
    method: u32,
    first: usize,
    arg: u32,
    end: usize,
    dst: u32,
    unary: Option<Unary>,
}

pub(super) struct Calls {
    sites: Vec<Site>,
    pub(super) guard: Guard,
}

impl Calls {
    pub(super) fn read(ctx: &Context, map: Input<'_>) -> Option<Self> {
        let code = map.instructions;
        let block = &ctx.vm.frame().code_block;
        let mut binding = None;
        let mut sites = Vec::new();
        let mut counted = false;
        let mut targets = Vec::new();
        for (i, f) in code.iter().enumerate() {
            let square = match f.action {
                Action::CallOne if counted => false,
                Action::CallTwo if counted => true,
                Action::Call
                | Action::CallZero
                | Action::CallOne
                | Action::CallTwo
                | Action::CallThree => {
                    return None;
                }
                Action::Count => {
                    counted = true;
                    continue;
                }
                Action::Jump(t) => {
                    targets.push(t);
                    continue;
                }
                Action::Compute(s) => {
                    match map.operation_site(s)?.kind {
                        O::JumpIf(t, _)
                        | O::JumpUnlessLess(t)
                        | O::JumpUnlessLessEqual(t)
                        | O::JumpUnlessGreater(t)
                        | O::JumpUnlessGreaterEqual(t) => targets.push(t),
                        _ => {}
                    }
                    continue;
                }
                _ => continue,
            };
            let end = i + 1;
            let Action::Pop(dst) = code.get(end)?.action else {
                return None;
            };
            // Only the immediate exponent 2. Its temporary must not clobber
            // the result computed at the first argument push.
            let first = if square {
                let Action::Define(id) = code[i.checked_sub(2)?].action else {
                    return None;
                };
                let exp = map.value(id)?;
                if exp.origin != V::Integer(2)
                    || exp.register == dst
                    || code[i - 1].action != Action::Push(exp.register)
                {
                    return None;
                }
                i.checked_sub(3)?
            } else {
                i.checked_sub(1)?
            };
            let Action::Push(arg) = code[first].action else {
                return None;
            };
            let mut cursor = first;
            while cursor > 0 {
                match code[cursor - 1].action {
                    Action::Define(v)
                        if matches!(
                            map.value(v)?.origin,
                            V::Move(_) | V::Integer(_) | V::NumberBits(_)
                        ) => {}
                    Action::Compute(s) if map.operation_site(s)?.output.is_some() => {}
                    _ => break,
                }
                cursor -= 1;
            }
            let start = cursor.checked_sub(4)?;
            let Action::Define(id) = code[start].action else {
                return None;
            };
            let global = map.value(id)?;
            let V::Global(index) = global.origin else {
                return None;
            };
            let locator = block.bindings.get(index as usize)?;
            if !locator.is_global()
                || *locator.name() != js_string!("Math")
                || binding.replace(index).is_some_and(|prev| prev != index)
            {
                return None;
            }
            let Action::Compute(id) = code[start + 1].action else {
                return None;
            };
            let op = map.operation_site(id)?;
            let O::Named(ic) = op.kind else { return None };
            let receiver = global.register;
            let method = map.value(op.output?)?.register;
            let name = &block.ic.get(ic as usize)?.name;
            let unary = if square {
                if *name != js_string!("pow") {
                    return None;
                }
                None
            } else {
                Some(
                    Unary::ALL
                        .into_iter()
                        .find(|op| op.name() == *name && op.supported())?,
                )
            };
            if receiver == method
                || op.lhs.register != receiver
                || code[start + 2].action != Action::Push(receiver)
                || code[start + 3].action != Action::Push(method)
                || targets
                    .iter()
                    .any(|&t| code[start].pc < t && t <= code[end].pc)
            {
                return None;
            }
            sites.push(Site {
                start,
                receiver,
                method,
                first,
                arg,
                end,
                dst,
                unary,
            });
        }
        let guard = Guard {
            binding: binding?,
            unary: sites
                .iter()
                .filter_map(|s| s.unary)
                .fold(0, |mask, op| mask | (1 << (op as u8 - MATH))),
            square: sites.iter().any(|s| s.unary.is_none()),
        };
        guard.check(ctx)?;
        Some(Self { sites, guard })
    }

    pub(super) fn lower(
        &self,
        len: usize,
        slot: &mut impl FnMut(u32) -> Option<u8>,
    ) -> Option<Vec<Option<Inst>>> {
        let mut ops = vec![None; len];
        for s in &self.sites {
            ops[s.start] = Some(Inst::Intrinsic(slot(s.receiver)?, MATH));
            ops[s.start + 1] = Some(Inst::Intrinsic(
                slot(s.method)?,
                s.unary.map_or(POW, |op| op as u8),
            ));
            ops[s.start + 2..s.start + 4].fill(Some(Inst::Nop));
            let dst = slot(s.dst)?;
            let arg = slot(s.arg)?;
            ops[s.first] = Some(if let Some(op) = s.unary {
                Inst::Unary(op, dst, arg)
            } else {
                ops[s.first + 2] = Some(Inst::Nop);
                Inst::Math(O::Mul, dst, arg, arg)
            });
            ops[s.end - 1..=s.end].fill(Some(Inst::Nop));
        }
        Some(ops)
    }
}
