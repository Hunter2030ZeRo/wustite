//! Inline an observed numeric leaf directly in its caller's native block.
//! The compiled plan retains the structure map but no closures or GC values.
use super::{Action, O, ValueOrigin as V, Writer};
use crate::{
    Context,
    builtins::function::OrdinaryFunction,
    vm::jit::structure_map::{Maps, local::Decoded},
};
use std::rc::Rc;

pub(super) const INPUTS: usize = 8;
pub(super) const SITES: u32 = 4;

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Argument(usize),
    Capture(u32),
}

use super::super::linear::{self, Op};

pub(super) struct Leaf {
    map: Rc<Maps>,
    inputs: Vec<Input>,
    ops: Vec<Op>,
    result: u8,
}

impl Leaf {
    pub(super) fn observe(ctx: &Context, arity: usize) -> Option<Box<Self>> {
        #[cfg(feature = "jit-number-bench")]
        if std::env::var_os("WUSTITE_NO_INLINE").is_some() {
            return None;
        }
        let target = ctx
            .vm
            .stack
            .calling_convention_get_function(arity)
            .as_object()?;
        let fun = target.downcast_ref::<OrdinaryFunction>()?;
        let code = fun.codeblock();
        if !fun.is_ordinary()
            || code.is_class_constructor()
            || !code.handlers.is_empty()
            || code.register_count > 24
        {
            return None;
        }
        let decoded;
        let map = if code.structure_map.full().is_none() {
            decoded = Decoded::leaf(code)?;
            decoded.view()
        } else {
            code.structure_map().whole()
        };
        let (expr, ret) = map.leaf_expression()?;
        if expr.len() > 32 {
            return None;
        }
        // Assign an immutable XMM value to each definition. Moves alias the
        // old definition, so a reused bytecode register cannot change it.
        let mut regs = [None; 24];
        let mut ops = Vec::new();
        let mut inputs = Vec::new();
        for fact in expr {
            let (dst, inst) = match fact.action {
                Action::Define(id) => {
                    let def = map.value(id)?;
                    let inst = match def.origin {
                        V::Move(src) => {
                            let value = (*regs.get(src.register as usize)?)?;
                            *regs.get_mut(def.register as usize)? = Some(value);
                            continue;
                        }
                        V::Integer(x) => Op::Literal(f64::from(x).to_bits()),
                        V::NumberBits(bits) => Op::Literal(bits),
                        V::Argument(_) | V::Binding(_) => {
                            let input = match def.origin {
                                V::Argument(i) if (i as usize) < arity => {
                                    Input::Argument(i as usize)
                                }
                                V::Binding(i) => Input::Capture(i),
                                _ => return None,
                            };
                            let index =
                                inputs.iter().position(|v| *v == input).unwrap_or_else(|| {
                                    inputs.push(input);
                                    inputs.len() - 1
                                });
                            if index >= INPUTS {
                                return None;
                            }
                            Op::Load(index)
                        }
                        _ => return None,
                    };
                    (def.register, inst)
                }
                Action::Compute(id) => {
                    let op = map.operation_site(id)?;
                    let opcode = match op.kind {
                        O::Add => 0x58,
                        O::Sub => 0x5c,
                        O::Mul => 0x59,
                        O::Div => 0x5e,
                        _ => return None,
                    };
                    let lhs = (*regs.get(op.lhs.register as usize)?)?;
                    let rhs = (*regs.get(op.rhs?.register as usize)?)?;
                    (
                        map.value(op.output?)?.register,
                        Op::Binary(opcode, lhs, rhs),
                    )
                }
                _ => return None,
            };
            if ops.len() >= linear::LANES {
                return None;
            }
            *regs.get_mut(dst as usize)? = Some(ops.len() as u8);
            ops.push(inst);
        }
        let leaf = Self {
            map: code.structure_map.clone(),
            inputs,
            ops,
            result: (*regs.get(ret as usize)?)?,
        };
        leaf.guard(ctx, arity, &mut [0.; INPUTS])?;
        Some(Box::new(leaf))
    }

    pub(super) fn guard(
        &self,
        ctx: &Context,
        arity: usize,
        values: &mut [f64; INPUTS],
    ) -> Option<usize> {
        ctx.check_runtime_limits().ok()?;
        let stack = &ctx.vm.stack.stack;
        let base = stack.len().checked_sub(arity + 2)?;
        let target = stack[base + 1].as_object()?;
        let fun = target.downcast_ref::<OrdinaryFunction>()?;
        let code = fun.codeblock();
        if !Rc::ptr_eq(&self.map, &code.structure_map) || !fun.is_ordinary() {
            return None;
        }
        #[cfg(feature = "trace")]
        if code.traceable() {
            return None;
        }
        for (v, input) in values.iter_mut().zip(&self.inputs) {
            *v = match *input {
                Input::Argument(i) => stack.get(base + 2 + i)?.as_number()?,
                Input::Capture(i) => super::super::number::inline::capture(&fun, i)?,
            };
        }
        Some(base)
    }

    pub(super) fn emit(&self, w: &mut Writer, tier: usize, offset: usize) {
        let names = linear::emit(w, &self.ops, tier, offset);
        w.scalar(0x11, names[self.result as usize], offset);
    }
}
