//! Specialize a straight-line leaf from its structure map. Retain only
//! immutable metadata and property names, never a GC object or row pointer.
use super::math::{self, LeafStep};
use super::{Action, Context, FIELDS, Inst, JsValue, Kind, N, O, V, VIEWS, field};
use crate::{
    JsObject, JsString,
    builtins::function::OrdinaryFunction,
    property::PropertyKey,
    vm::jit::structure_map::{Input, InstructionFact, LeafCall},
};
use boa_ast::scope::BindingLocatorScope;
use {crate::vm::jit::structure_map::Maps, std::rc::Rc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::vm::jit::compiler) enum Key {
    Caller(O),
    Callee(u32),
    Dynamic(u32),
}
impl Key {
    pub(super) fn resolve(self, ctx: &Context, guard: Option<&Guard>) -> Option<PropertyKey> {
        let name = match self {
            Self::Caller(O::Named(i) | O::Length(i)) => {
                &ctx.vm.frame().code_block.ic.get(i as usize)?.name
            }
            Self::Dynamic(reg) => {
                return Some(ctx.vm.get_register(reg as usize).as_string()?.into());
            }
            Self::Callee(i) => guard?.names.get(i as usize)?,
            Self::Caller(_) => return None,
        };
        Some(name.clone().into())
    }
}

// Resolve adjacent columns together while each row is borrowed. Only
// shared shapes are immutable. Rows stay rooted by the array, no JS runs
// here, and neither pointers nor shape identities survive the batch.
pub(super) fn project<const C: usize>(
    rows: &[JsValue],
    keys: &[PropertyKey; C],
) -> Option<[Vec<f64>; C]> {
    // A shared shape fixes the prototype. No JS runs in this scan, so an
    // inherited number can be reused until the borrowed batch ends.
    #[derive(Clone, Copy)]
    enum Slot {
        Own(u32),
        Inherited(f64),
    }
    let mut slots = [(0usize, [Slot::Own(0); C]); crate::vm::inline_cache::PIC_CAPACITY];
    let mut used = 0;
    let mut replace = 0;
    let mut values = std::array::from_fn::<_, C, _>(|_| Vec::with_capacity(rows.len()));
    let named = keys.iter().all(|k| matches!(k, PropertyKey::String(_)));
    for row in rows {
        let o = row.as_object()?;
        if named && o.is_ordinary() {
            let obj = o.try_borrow().ok()?;
            let shape = obj.shape();
            let id = shape.to_addr_usize();
            let cached = slots[..used]
                .iter()
                .find_map(|&(shape, indices)| (id == shape).then_some(indices));
            let indices = cached.or_else(|| {
                let mut indices = [Slot::Own(0); C];
                for (index, key) in indices.iter_mut().zip(keys) {
                    *index = match shape.lookup(key) {
                        Some(slot) if !slot.attributes.is_accessor_descriptor() => {
                            Slot::Own(slot.index)
                        }
                        Some(_) => return None,
                        None => Slot::Inherited(field(row, key)?),
                    };
                }
                if shape.is_shared() {
                    slots[replace] = (id, indices);
                    used = (used + 1).min(slots.len());
                    replace = (replace + 1) % slots.len();
                }
                Some(indices)
            });
            if let Some(indices) = indices {
                let storage = &obj.properties().storage;
                for (column, index) in values.iter_mut().zip(indices) {
                    column.push(match index {
                        Slot::Own(i) => storage.get(i as usize)?.as_number()?,
                        Slot::Inherited(n) => n,
                    });
                }
                continue;
            }
        }
        for (column, key) in values.iter_mut().zip(keys) {
            column.push(field(row, key)?);
        }
    }
    Some(values)
}

pub(super) enum Target {
    Register(u32),
    Binding(u32, Option<u32>),
}
impl Target {
    pub(super) fn load(&self, ctx: &Context) -> Option<JsObject> {
        match *self {
            Target::Register(r) => ctx.vm.get_register(r as usize).as_object(),
            Target::Binding(i, live) => {
                let frame = ctx.vm.frame();
                let env = frame
                    .environments
                    .current_declarative_ref(frame.realm.environment())?;
                let binding = frame.code_block.bindings.get(i as usize)?;
                if env.with() || env.poisoned() {
                    return None;
                }
                let value = match binding.scope() {
                    BindingLocatorScope::GlobalObject => {
                        let obj = frame.realm.global_object();
                        if !obj.is_ordinary() {
                            return None;
                        }
                        let key = binding.name().clone().into();
                        obj.try_borrow()
                            .ok()?
                            .properties()
                            .get(&key)?
                            .value()?
                            .clone()
                    }
                    BindingLocatorScope::GlobalDeclarative => {
                        frame.realm.environment().get(binding.binding_index())?
                    }
                    BindingLocatorScope::Stack(_) => return None,
                };
                if let Some(r) = live
                    && !JsValue::same_value(&value, ctx.vm.get_register(r as usize))
                {
                    return None;
                }
                value.as_object()
            }
        }
    }
}

pub(super) struct Guard {
    target: Target,
    map: Rc<Maps>,
    names: Vec<JsString>,
    arity: usize,
    captures: Vec<u32>,
    math: Option<math::Guard>,
    pub(super) sites: u32,
}

impl Guard {
    pub(super) fn check(&self, ctx: &Context, fields: &mut [f64; FIELDS]) -> Option<()> {
        // The interpreter checks limits with this, function and argument pushed.
        ctx.check_runtime_limits().ok()?;
        if ctx.vm.stack.stack.len().checked_add(2 + self.arity)?
            >= ctx.vm.runtime_limits.stack_size_limit()
        {
            return None;
        }
        let object = self.target.load(ctx)?;
        let function = object.downcast_ref::<OrdinaryFunction>()?;
        let code = function.codeblock();
        #[cfg(feature = "trace")]
        if code.traceable() {
            return None;
        }
        if !Rc::ptr_eq(&self.map, &code.structure_map) {
            return None;
        }
        if let Some(math) = &self.math {
            math.check_leaf(ctx, &function, self.arity)?;
        }
        // A code block is shared by closures with different environments.
        // Fetch the actual bindings after checking identity on every entry.
        for (&index, field) in self.captures.iter().zip(fields.iter_mut().rev()) {
            *field = capture(&function, index)?;
        }
        Some(())
    }
}

pub(in crate::vm::jit::compiler) fn capture(fun: &OrdinaryFunction, index: u32) -> Option<f64> {
    capture_value(fun, index)?.as_number()
}

pub(in crate::vm::jit::compiler) fn capture_value(
    fun: &OrdinaryFunction,
    index: u32,
) -> Option<JsValue> {
    let binding = fun.codeblock().bindings.get(index as usize)?;
    let envs = &fun.environments;
    let global = fun.realm().environment();
    let current = envs.current_declarative_ref(global)?;
    if current.with() || current.poisoned() {
        return None;
    }
    let env = match binding.scope() {
        BindingLocatorScope::GlobalDeclarative => global,
        BindingLocatorScope::Stack(i) => envs.get(i as usize)?.as_declarative()?,
        BindingLocatorScope::GlobalObject => return None,
    };
    if env.with() || env.poisoned() {
        return None;
    }
    env.get(binding.binding_index())
}

pub(super) struct Expansion<'a> {
    pub input: Input<'a>,
    pub ctx: &'a Context,
    pub body: &'a [InstructionFact],
    pub regs: &'a [usize],
    pub ops: &'a mut Vec<Inst>,
    pub fields: &'a mut Vec<(u8, Key)>,
    pub arrays: &'a mut Vec<(u8, Kind)>,
    pub roots: &'a mut u16,
    pub writes: u16,
    pub width: &'a mut usize,
}

impl Expansion<'_> {
    fn slot(&self, r: u32) -> Option<u8> {
        self.regs
            .iter()
            .position(|x| *x == r as usize)
            .map(|x| x as u8)
    }

    fn target(&self, c: LeafCall) -> Option<Target> {
        let map = self.input;
        if let Action::Define(v) = self.body[c.callee_at - 1].action
            && map.value(v)?.register == c.callee
            && let V::Global(index) | V::Binding(index) = map.value(v)?.origin
        {
            // The loaded function is consumed by the push. Argument evaluation can
            // overwrite the register before use. Otherwise guard its live value.
            for f in &self.body[c.callee_at + 1..c.result_at - 2] {
                let dst = match f.action {
                    Action::Define(v) => {
                        let def = map.value(v)?;
                        if matches!(def.origin, V::Move(s) if s.register == c.callee) {
                            return None;
                        }
                        def.register
                    }
                    Action::Push(r) if r != c.callee => continue,
                    Action::Compute(s) => {
                        let op = map.operation_site(s)?;
                        if op.lhs.register == c.callee
                            || op.rhs.is_some_and(|v| v.register == c.callee)
                        {
                            return None;
                        }
                        map.value(op.output?)?.register
                    }
                    _ => return None,
                };
                if dst == c.callee {
                    return Some(Target::Binding(index, None));
                }
            }
            if self
                .slot(c.callee)
                .is_some_and(|r| self.writes & (1 << r) != 0)
            {
                return None;
            }
            return Some(Target::Binding(index, Some(c.callee)));
        }
        if self
            .slot(c.callee)
            .is_some_and(|r| self.writes & (1 << r) != 0)
        {
            return None;
        }
        Some(Target::Register(c.callee))
    }

    fn scratch(&mut self) -> Option<u8> {
        if *self.width >= N {
            return None;
        }
        *self.width += 1;
        Some((*self.width - 1) as u8)
    }

    pub(super) fn expand(&mut self, call: LeafCall) -> Option<Guard> {
        let target = self.target(call)?;
        let obj = target.load(self.ctx)?;
        let fun = obj.downcast_ref::<OrdinaryFunction>()?;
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
            decoded = crate::vm::jit::structure_map::local::Decoded::leaf(code)?;
            decoded.view()
        } else {
            code.structure_map().whole()
        };
        if map.instructions.len() > 32 {
            return None;
        }
        let mut steps = [None; 32];
        let mut math = None;
        let (expr, result) = if let Some(expr) = map.leaf_expression() {
            expr
        } else {
            let guard = math::Calls::leaf(code, map, &mut steps)?;
            let end = map
                .instructions
                .iter()
                .position(|f| matches!(f.action, Action::Result(_)))?;
            let Action::Result(result) = map.instructions[end].action else {
                return None;
            };
            if map.instructions.get(end + 1)?.action != Action::CheckReturn
                || map.instructions.get(end + 2)?.action != Action::Return
                || map.instructions[end.checked_sub(1)?].action != Action::Pop(result)
                || !matches!(steps[end.checked_sub(2)?],Some(LeafStep::Apply(_,r,_,_)) if r == result)
            {
                return None;
            }
            math = Some(guard);
            (&map.instructions[..end - 1], result)
        };
        // A later argument may reuse any earlier register. Capture each
        // non-final numeric argument exactly where its push occurred.
        let mut args = [None; 3];
        let arity = 1 + usize::from(call.second.is_some()) + usize::from(call.third.is_some());
        if let Some(guard) = &math {
            guard.check_leaf(self.ctx, &fun, arity)?;
        }
        for (i, reg) in [Some(call.argument), call.second, call.third]
            .into_iter()
            .flatten()
            .enumerate()
        {
            let src = self.slot(reg)?;
            args[i] = Some(if i + 1 == arity {
                src
            } else {
                if *self.roots & (1 << src) != 0 {
                    return None;
                }
                let push = if i == 0 {
                    call.first_at
                } else {
                    call.second_at?
                };
                let saved = self.scratch()?;
                self.ops[push] = Inst::Math(O::Pos, saved, src, src);
                saved
            });
        }
        let arg = args[0]?;
        let dst = self.slot(call.result)?;
        let mut out = Vec::new();
        let mut slots = [None; 32];
        let mut sites = 1;
        let mut projected = false;
        let mut numeric = false;
        let mut names = Vec::new();
        let mut captures = Vec::new();
        let source = call.result_at.checked_sub(3)?;
        // Keep caller slots and saved arguments reserved. A callee register
        // may alias another via Move, so expire a physical lane only after
        // the last live alias dies. The leaf has no jumps or backedges.
        let base = *self.width;
        let mut live = [0u32; 32];
        let mut mask = 1u32.checked_shl(result)?;
        for (at, fact) in expr.iter().enumerate().rev() {
            if let Some(step) = steps[at] {
                match step {
                    LeafStep::Kill(d) => mask &= !(1 << d),
                    LeafStep::Save(d, a) => mask = (mask & !(1 << d)) | (1 << a),
                    LeafStep::Apply(_, d, a, b) => mask = (mask & !(1 << d)) | (1 << a) | (1 << b),
                    LeafStep::Skip => {}
                }
                live[at] = mask;
                continue;
            }
            match fact.action {
                Action::Define(id) => {
                    let def = map.value(id)?;
                    mask &= !1u32.checked_shl(def.register)?;
                    if let V::Move(src) = def.origin {
                        mask |= 1u32.checked_shl(src.register)?;
                    }
                }
                Action::Compute(id) => {
                    let op = map.operation_site(id)?;
                    mask &= !1u32.checked_shl(map.value(op.output?)?.register)?;
                    mask |= 1u32.checked_shl(op.lhs.register)?;
                    if let Some(rhs) = op.rhs {
                        mask |= 1u32.checked_shl(rhs.register)?;
                    }
                }
                _ => return None,
            }
            live[at] = mask;
        }
        for (at, fact) in expr.iter().enumerate() {
            let mut scratch = || {
                let mut used = 0u16;
                let mut inputs = live[at];
                while inputs != 0 {
                    let i = inputs.trailing_zeros() as usize;
                    used |= 1u16 << slots.get(i).copied().flatten()?;
                    inputs &= inputs - 1;
                }
                let free = (base..N).find(|r| used & (1 << r) == 0)?;
                *self.width = (*self.width).max(free + 1);
                Some(free as u8)
            };

            if let Some(step) = steps[at] {
                match step {
                    LeafStep::Skip => {}
                    LeafStep::Kill(r) => slots[r as usize] = None,
                    // Saved values are aliases. Liveness keeps the original
                    // physical lane reserved across nested argument evaluation.
                    LeafStep::Save(d, a) => slots[d as usize] = Some(slots[a as usize]?),
                    LeafStep::Apply(op, d, a, b) => {
                        let output = if at + 1 == expr.len() {
                            dst
                        } else {
                            scratch()?
                        };
                        out.push(op.apply(output, slots[a as usize]?, slots[b as usize]?));
                        slots[d as usize] = Some(output);
                        sites += 1;
                    }
                }
                continue;
            }
            let (register, slot) = match fact.action {
                Action::Define(id) => {
                    let def = map.value(id)?;
                    let value = match def.origin {
                        V::Argument(i) => (*args.get(i as usize)?)?,
                        V::Move(src) => slots[src.register as usize]?,
                        V::Binding(index) => {
                            capture(&fun, index)?;
                            let field = FIELDS.checked_sub(captures.len() + 1)?;
                            captures.push(index);
                            let output = scratch()?;
                            out.push(Inst::Field(output, field as u8));
                            output
                        }
                        V::Integer(_) | V::NumberBits(_) => {
                            let bits = match def.origin {
                                V::Integer(n) => f64::from(n).to_bits(),
                                V::NumberBits(b) => b,
                                _ => unreachable!(),
                            };
                            let output_slot = scratch()?;
                            out.push(Inst::Set(output_slot, bits));
                            output_slot
                        }
                        _ => return None,
                    };
                    (def.register, value)
                }
                Action::Compute(id) => {
                    let op = map.operation_site(id)?;
                    let a = slots[op.lhs.register as usize]?;
                    // The call pop kills its old destination. Emit the final
                    // computation directly there when it cannot alias the argument.
                    let target = map.value(op.output?)?.register;
                    let output_slot = if target == result
                        && !args.contains(&Some(dst))
                        && expr.last()?.pc == fact.pc
                    {
                        dst
                    } else {
                        scratch()?
                    };
                    match op.kind {
                        O::Named(ic) if math.is_none() && a == arg && arity == 1 => {
                            let key = names.len() as u32;
                            names.push(code.ic.get(ic as usize)?.name.clone());
                            match self.ops[source] {
                                Inst::Index(row, view, index) if row == arg && row != index => {
                                    let root = self.arrays[view as usize].0;
                                    if projected {
                                        if self.arrays.len() >= VIEWS {
                                            return None;
                                        }
                                        out.push(Inst::Index(
                                            output_slot,
                                            self.arrays.len() as u8,
                                            index,
                                        ));
                                        self.arrays.push((root, Kind::Column(key)));
                                    } else {
                                        self.arrays[view as usize].1 =
                                            Kind::Records(Key::Callee(key));
                                        out.push(Inst::Project(output_slot, arg));
                                    }
                                }
                                _ => {
                                    let root = match self.ops[source] {
                                        Inst::Move(d, s) if d == arg => s,
                                        _ => arg,
                                    };
                                    *self.roots |= 1 << root;
                                    if self.fields.len() >= FIELDS {
                                        return None;
                                    }
                                    out.push(Inst::Field(output_slot, self.fields.len() as u8));
                                    self.fields.push((root, Key::Callee(key)));
                                }
                            }
                            projected = true;
                        }
                        O::LogicalNot if target == result && expr.last()?.pc == fact.pc => {
                            numeric |= a == arg;
                            out.push(Inst::Not(output_slot, a));
                        }
                        kind if kind.is_comparison()
                            && target == result
                            && expr.last()?.pc == fact.pc =>
                        {
                            let b = slots[op.rhs?.register as usize]?;
                            numeric |= a == arg || b == arg;
                            out.push(Inst::Compare(kind, output_slot, a, b));
                        }
                        kind if kind.is_numeric_transform()
                            || matches!(kind, O::Add | O::Sub | O::Mul | O::Div | O::Rem) =>
                        {
                            let b = if let Some(rhs) = op.rhs {
                                slots[rhs.register as usize]?
                            } else {
                                a
                            };
                            numeric |= a == arg || b == arg;
                            out.push(Inst::Math(op.kind, output_slot, a, b));
                        }
                        _ => return None,
                    }
                    (target, output_slot)
                }
                _ => return None,
            };
            slots[register as usize] = Some(slot);
        }
        let value = slots[result as usize]?;
        if projected && (numeric || value == arg) {
            return None;
        }
        if value != dst {
            out.push(Inst::Move(dst, value));
        }
        // Targets use operation indices, so expanding the result pop must
        // relocate every forward edge in the caller's suffix, including the tail.
        if out.is_empty() {
            out.push(Inst::Nop);
        }
        for op in &mut self.ops[call.result_at + 1..] {
            if let Inst::Jump(t)
            | Inst::Truth(_, _, t)
            | Inst::Unless(_, _, _, t)
            | Inst::UnlessUnits(_, _, _, t) = op
                && *t != usize::MAX
            {
                *t += out.len() - 1;
            }
        }
        self.ops.splice(call.result_at..=call.result_at, out);
        if self.fields.len() + captures.len() > FIELDS {
            return None;
        }
        Some(Guard {
            math,
            sites,
            captures,
            target,
            map: Rc::clone(&code.structure_map),
            names,
            arity,
        })
    }
}
