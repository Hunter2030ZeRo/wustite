//! Accept only complete straight-line regions. Temporary registers must be
//! above the persistent loop inputs. No call, getter or branch can be skipped.
use super::{Body, Field, MAX_FIELDS, Op, Plan, Sum};
use crate::vm::{
    CodeBlock, Constant, Instruction,
    jit::structure_map::{Action as A, Input, InstructionFact as Fact, ValueOrigin as V},
};

#[derive(Clone, Copy)]
enum Value {
    Index,
    Base,
    Row,
    Column(usize),
    Partial(usize),
    Binding(u32),
}

fn copy(map: Input<'_>, f: &Fact) -> Option<(u32, u32)> {
    let A::Define(id) = f.action else { return None };
    let v = map.value(id)?;
    let V::Move(src) = v.origin else { return None };
    Some((src.register, v.register))
}

impl Plan {
    pub(in crate::vm::jit) fn read(code: &CodeBlock, map: Input<'_>) -> Option<Self> {
        if cfg!(feature = "jsvalue-enum") || size_of::<crate::JsValue>() != 8 {
            return None;
        }
        let [step, rest @ .., tail] = map.instructions else {
            return None;
        };
        if tail.action != A::Jump(map.head) || step.pc != map.head || tail.pc != map.tail {
            return None;
        }
        let A::Compute(id) = step.action else {
            return None;
        };
        let inc = map.operation_site(id)?;
        let index = inc.lhs.register;
        if inc.kind != Op::Inc || map.value(inc.output?)?.register != index {
            return None;
        }
        let count = rest.iter().position(|f| f.action == A::Count)?;
        let (test, prefix) = rest[..count].split_last()?;
        let A::Compute(id) = test.action else {
            return None;
        };
        let cmp = map.operation_site(id)?;
        let bound = cmp.rhs?.register;
        if cmp.kind != Op::JumpUnlessLess(map.end) || cmp.lhs.register != index || bound == index {
            return None;
        }
        let body = &rest[count + 1..];
        match prefix {
            [] => Self::build(code, map, index, bound, body),
            [mov, len] => {
                let (base, tmp) = copy(map, mov)?;
                let A::Compute(id) = len.action else {
                    return None;
                };
                let get = map.operation_site(id)?;
                if base >= index
                    || tmp <= index
                    || bound <= index
                    || !matches!(get.kind, Op::Length(_))
                    || get.lhs.register != tmp
                    || map.value(get.output?)?.register != bound
                {
                    return None;
                }
                Self::scan(code, map, index, base, body)
            }
            _ => None,
        }
    }

    fn build(
        code: &CodeBlock,
        map: Input<'_>,
        index: u32,
        bound: u32,
        body: &[Fact],
    ) -> Option<Self> {
        let [mov, get, this, func, values @ .., literal, arg, call, pop] = body else {
            return None;
        };
        let (base, tmp) = copy(map, mov)?;
        let A::Compute(id) = get.action else {
            return None;
        };
        let get = map.operation_site(id)?;
        let Op::Named(ic) = get.kind else { return None };
        let callee = map.value(get.output?)?.register;
        let high = index.max(bound);
        if base >= index
            || base == bound
            || tmp <= high
            || callee <= high
            || tmp == callee
            || get.lhs.register != tmp
            || code.ic.get(ic as usize)?.name != crate::js_string!("push")
            || this.action != A::Push(tmp)
            || func.action != A::Push(callee)
            || call.action != A::CallOne
            || pop.action != A::Discard
        {
            return None;
        }
        let (Instruction::StoreObjectLiteral { dst, layout }, _) =
            code.bytecode.next_instruction(literal.pc as usize)
        else {
            return None;
        };
        if u32::from(dst) <= high || arg.action != A::Push(dst.into()) {
            return None;
        }
        let layout = usize::from(layout);
        let Constant::ObjectLiteral(record) = code.constants.get(layout)? else {
            return None;
        };
        if !(1..=16).contains(&record.fields.len()) {
            return None;
        }
        let mut regs = vec![(index, Field::Index)];
        for f in values {
            let find = |r| {
                regs.iter()
                    .rev()
                    .find(|(reg, _)| *reg == r)
                    .map(|(_, v)| *v)
            };
            let (dst, v) = match f.action {
                A::Define(id) => {
                    let value = map.value(id)?;
                    (
                        value.register,
                        match value.origin {
                            V::Move(src) => find(src.register)?,
                            V::Integer(k) => Field::Constant(k),
                            _ => return None,
                        },
                    )
                }
                A::Compute(id) => {
                    let op = map.operation_site(id)?;
                    let (Field::Index, Field::Constant(k)) =
                        (find(op.lhs.register)?, find(op.rhs?.register)?)
                    else {
                        return None;
                    };
                    (
                        map.value(op.output?)?.register,
                        match op.kind {
                            Op::Add => Field::Add(k),
                            Op::Sub => Field::Add(k.checked_neg()?),
                            Op::Mul => Field::Mul(k),
                            _ => return None,
                        },
                    )
                }
                _ => return None,
            };
            if dst <= high {
                return None;
            }
            regs.push((dst, v));
        }
        let fields = record
            .fields
            .iter()
            .map(|(_, r)| regs.iter().rev().find(|(reg, _)| reg == r).map(|(_, v)| *v))
            .collect::<Option<_>>()?;
        Some(Self {
            index,
            base,
            body: Body::Create {
                bound,
                layout,
                fields,
            },
        })
    }

    fn scan(
        code: &CodeBlock,
        map: Input<'_>,
        index: u32,
        base: u32,
        body: &[Fact],
    ) -> Option<Self> {
        let (last, rest) = body.split_last()?;
        let (sum, add, steps) = if last.action == A::Opaque {
            let (Instruction::SetName { src, binding_index }, _) =
                code.bytecode.next_instruction(last.pc as usize)
            else {
                return None;
            };
            let (add, steps) = rest.split_last()?;
            (Some((u32::from(src), u32::from(binding_index))), add, steps)
        } else {
            (None, last, rest)
        };
        let A::Compute(id) = add.action else {
            return None;
        };
        let add = map.operation_site(id)?;
        let acc = add.lhs.register;
        if add.kind != Op::Add || map.value(add.output?)?.register != acc {
            return None;
        }
        let mut regs = vec![(base, Value::Base), (index, Value::Index)];
        let mut fields = Vec::new();
        let mut binding = false;
        for f in steps {
            let find = |r| {
                regs.iter()
                    .rev()
                    .find(|(reg, _)| *reg == r)
                    .map(|(_, v)| *v)
            };
            let (dst, v) = match f.action {
                A::Define(id) => {
                    let value = map.value(id)?;
                    (
                        value.register,
                        match value.origin {
                            V::Move(src) => find(src.register)?,
                            V::Binding(b) if !binding && sum == Some((value.register, b)) => {
                                binding = true;
                                Value::Binding(b)
                            }
                            _ => return None,
                        },
                    )
                }
                A::Compute(id) => {
                    let op = map.operation_site(id)?;
                    let lhs = find(op.lhs.register)?;
                    let rhs = || find(op.rhs?.register);
                    let v = match (op.kind, lhs) {
                        (Op::Element, Value::Base) if matches!(rhs()?, Value::Index) => Value::Row,
                        (Op::Named(ic), Value::Row) if fields.len() < MAX_FIELDS => {
                            fields.push((Op::Add, ic));
                            if fields.len() == 1 {
                                Value::Partial(1)
                            } else {
                                Value::Column(fields.len())
                            }
                        }
                        (Op::Add | Op::Sub | Op::Mul, Value::Partial(n)) if matches!(rhs()?,Value::Column(k) if k==n+1) =>
                        {
                            fields[n].0 = op.kind;
                            Value::Partial(n + 1)
                        }
                        _ => return None,
                    };
                    (map.value(op.output?)?.register, v)
                }
                _ => return None,
            };
            if dst <= index {
                return None;
            }
            regs.push((dst, v));
        }
        let find = |r| {
            regs.iter()
                .rev()
                .find(|(reg, _)| *reg == r)
                .map(|(_, v)| *v)
        };
        let sum = match sum {
            Some((r, b)) if r == acc && matches!(find(acc)?,Value::Binding(k) if k==b) => {
                Sum::Binding(b)
            }
            None if acc < index && acc != base => Sum::Register(acc),
            _ => return None,
        };
        if !matches!(find(add.rhs?.register)?,Value::Partial(n) if n==fields.len()) {
            return None;
        }
        Some(Self {
            index,
            base,
            body: Body::Reduce { sum, fields },
        })
    }
}
