use super::{Int32Range, OperationSiteId, ValueId};
use crate::vm::Instruction as I;

/// A proven result is safe to use on normal completion. A guardable candidate
/// requires explicit checks at the use site, including overflow where relevant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fact<T> {
    /// Follows from bytecode semantics alone.
    Proven(T),
    /// A possible specialization, never evidence of an observed value.
    Guardable(T),
    /// No usable evidence.
    Unknown,
}

/// Representation-independent JS value classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotType {
    /// Exactly representable as signed i32, excluding negative zero.
    Int32,
    /// ECMAScript Number, including `NaN` and infinities.
    Number,
    /// Boolean primitive.
    Boolean,
    /// Null primitive.
    Null,
    /// Undefined primitive.
    Undefined,
}

/// Register read and its reaching definition when known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueUse {
    /// VM register number.
    pub register: u32,
    /// Local definition, absent on unknown inputs and at joins.
    pub value: Option<ValueId>,
}
impl ValueUse {
    fn new(register: u32) -> Self {
        Self {
            register,
            value: None,
        }
    }
}

/// Static origin of a register write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueOrigin {
    /// Immediate i32.
    Integer(i32),
    /// IEEE 754 Number constant, preserving signed zero.
    NumberBits(u64),
    /// Boolean constant.
    Boolean(bool),
    /// Constant pool entry. Check its type and contents against the live block.
    Literal(u32),
    /// Other primitive constant.
    Primitive,
    /// Binding table index. Resolution can have observable effects.
    Binding(u32),
    /// Global-object lookup. Must validate the environment and descriptor.
    Global(u32),
    /// Positional argument index.
    Argument(u32),
    /// Copy of a register, possibly with a known reaching definition.
    Move(ValueUse),
    /// Result of a tracked operation.
    Operation(OperationSiteId),
}

/// One static definition. Reusing a register creates a fresh ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueFact {
    /// Defining instruction.
    pub pc: u32,
    /// Destination register.
    pub register: u32,
    /// Producer of the value.
    pub origin: ValueOrigin,
    /// Type evidence on normal completion.
    pub ty: Fact<SlotType>,
    /// Proven bounds for this definition only. Guardable values have no bounds.
    pub int32: Option<Int32Range>,
}

/// Tracked operation semantics, before specialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// JavaScript addition, possibly string concatenation.
    Add,
    /// JavaScript subtraction.
    Sub,
    /// Number or `BigInt` multiplication.
    Mul,
    /// Number or `BigInt` division.
    Div,
    /// Bitwise AND.
    BitAnd,
    /// Bitwise OR.
    BitOr,
    /// Bitwise XOR.
    BitXor,
    /// Signed left shift.
    ShiftLeft,
    /// Sign-extending right shift.
    ShiftRight,
    /// Zero-filling right shift.
    UnsignedShiftRight,
    /// In-place typeof, producing a string.
    TypeOf,
    /// Logical negation after JavaScript truth conversion.
    LogicalNot,
    /// Bitwise complement.
    BitNot,
    /// Convert to a signed 32-bit integer.
    ToInt32,
    /// Unary plus.
    Pos,
    /// Unary minus.
    Neg,
    /// Loose equality.
    Eq,
    /// Loose inequality.
    NotEq,
    /// Strict equality.
    StrictEq,
    /// Strict inequality.
    StrictNotEq,
    /// Greater than.
    GreaterThan,
    /// Greater than or equal.
    GreaterThanOrEq,
    /// Less than.
    LessThan,
    /// Less than or equal.
    LessThanOrEq,
    /// Jump when the condition has the requested truth value.
    JumpIf(u32, bool),
    /// JavaScript remainder. Integral specializations require guards.
    Rem,
    /// Read a named property using the bytecode inline cache index.
    Named(u32),
    /// Specialized length lookup.
    Length(u32),
    /// Indexed property lookup with identical base and receiver.
    Element,
    /// Numeric increment.
    Inc,
    /// Numeric decrement.
    Dec,
    /// Branch to the supplied PC unless lhs is less than rhs.
    JumpUnlessLess(u32),
    /// Branch unless lhs <= rhs.
    JumpUnlessLessEqual(u32),
    /// Branch unless lhs > rhs.
    JumpUnlessGreater(u32),
    /// Branch unless lhs >= rhs.
    JumpUnlessGreaterEqual(u32),
}

impl Operation {
    pub(in crate::vm::jit) fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Eq
                | Self::NotEq
                | Self::StrictEq
                | Self::StrictNotEq
                | Self::GreaterThan
                | Self::GreaterThanOrEq
                | Self::LessThan
                | Self::LessThanOrEq
        )
    }

    pub(in crate::vm::jit) fn is_numeric_transform(self) -> bool {
        matches!(
            self,
            Self::BitAnd
                | Self::BitOr
                | Self::BitXor
                | Self::ShiftLeft
                | Self::ShiftRight
                | Self::UnsignedShiftRight
                | Self::BitNot
                | Self::ToInt32
                | Self::Pos
                | Self::Neg
        )
    }
}

/// Operands and optional definition at one semantic operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperationSite {
    /// Byte offset of the opcode.
    pub pc: u32,
    /// Operation before lowering.
    pub kind: Operation,
    /// First input.
    pub lhs: ValueUse,
    /// Second input for binary operations.
    pub rhs: Option<ValueUse>,
    /// Destination definition for operations producing a register value.
    pub output: Option<ValueId>,
}

/// A compact reference to the facts associated with an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Constant, argument or copy.
    Define(ValueId),
    /// Arithmetic or conditional comparison, potentially invoking JS coercion.
    Compute(OperationSiteId),
    /// Write an own or inherited property. The runtime must validate the descriptor.
    StoreNamed {
        /// Base register.
        object: u32,
        /// Inline cache index.
        name: u32,
        /// Value register.
        value: u32,
    },
    /// Computed property assignment with identical receiver and base.
    StoreElement {
        /// Base register.
        object: u32,
        /// Key register.
        key: u32,
        /// Value register.
        value: u32,
    },
    /// Loop iteration check.
    Count,
    /// Unconditional jump.
    Jump(u32),
    /// Push a VM register onto the operand stack.
    Push(u32),
    /// Pop the top operand into this register.
    Pop(u32),
    /// Discard a stack value.
    Discard,
    /// Ordinary call without arguments.
    CallZero,
    /// Call with one explicit positional argument.
    CallOne,
    /// Call with two explicit positional arguments.
    CallTwo,
    /// Call with three explicit positional arguments.
    CallThree,
    /// Set the function return accumulator from this register.
    Result(u32),
    /// Check for a legal function return.
    CheckReturn,
    /// End the current function.
    Return,
    /// Other explicit call or construction.
    Call,
    /// Unmodeled effects, including property access and unsupported branches.
    Opaque,
}

/// Static instruction metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstructionFact {
    /// Opcode byte offset.
    pub pc: u32,
    /// Reference to decoded operands or an explicit conservative barrier.
    pub action: Action,
}

#[derive(Default)]
pub(super) struct Facts {
    pub(super) values: Vec<ValueFact>,
    pub(super) sites: Vec<OperationSite>,
}

impl Facts {
    fn define(
        &mut self,
        pc: u32,
        register: u32,
        origin: ValueOrigin,
        ty: Fact<SlotType>,
    ) -> ValueId {
        let id = ValueId(self.values.len() as u32);
        let int32 = Int32Range::literal(origin);
        self.values.push(ValueFact {
            pc,
            register,
            origin,
            ty: if int32.is_some() {
                Fact::Proven(SlotType::Int32)
            } else {
                ty
            },
            int32,
        });
        id
    }

    fn compute(
        &mut self,
        pc: u32,
        kind: Operation,
        lhs: u32,
        rhs: Option<u32>,
        dst: Option<u32>,
    ) -> Action {
        let id = OperationSiteId(self.sites.len() as u32);
        let output = dst.map(|r| {
            self.define(
                pc,
                r,
                ValueOrigin::Operation(id),
                match kind {
                    k if k.is_comparison() || k == Operation::LogicalNot => {
                        Fact::Proven(SlotType::Boolean)
                    }
                    Operation::TypeOf
                    | Operation::Named(_)
                    | Operation::Length(_)
                    | Operation::Element => Fact::Unknown,
                    Operation::Mul
                    | Operation::Div
                    | Operation::Rem
                    | Operation::UnsignedShiftRight
                    | Operation::Pos
                    | Operation::Neg => Fact::Guardable(SlotType::Number),
                    _ => Fact::Guardable(SlotType::Int32),
                },
            )
        });
        self.sites.push(OperationSite {
            pc,
            kind,
            lhs: ValueUse::new(lhs),
            rhs: rhs.map(ValueUse::new),
            output,
        });
        Action::Compute(id)
    }

    pub(super) fn record(&mut self, pc: u32, inst: &I) -> Action {
        use Operation as O;
        use SlotType as T;
        use ValueOrigin as V;
        let (dst, origin, ty) = match *inst {
            I::StoreLiteral { dst, index } => (dst, V::Literal(index.into()), Fact::Unknown),
            I::StoreZero { dst } => (dst, V::Integer(0), Fact::Proven(T::Int32)),
            I::StoreOne { dst } => (dst, V::Integer(1), Fact::Proven(T::Int32)),
            I::StoreInt8 { dst, value } => (dst, V::Integer(value.into()), Fact::Proven(T::Int32)),
            I::StoreInt16 { dst, value } => (dst, V::Integer(value.into()), Fact::Proven(T::Int32)),
            I::StoreInt32 { dst, value } => (dst, V::Integer(value), Fact::Proven(T::Int32)),
            I::StoreFalse { dst } => (dst, V::Boolean(false), Fact::Proven(T::Boolean)),
            I::StoreTrue { dst } => (dst, V::Boolean(true), Fact::Proven(T::Boolean)),
            I::StoreNull { dst } => (dst, V::Primitive, Fact::Proven(T::Null)),
            I::StoreUndefined { dst } => (dst, V::Primitive, Fact::Proven(T::Undefined)),
            I::StoreFloat { dst, value } => (
                dst,
                V::NumberBits(f64::from(value).to_bits()),
                Fact::Proven(T::Number),
            ),
            I::StoreDouble { dst, value } => {
                (dst, V::NumberBits(value.to_bits()), Fact::Proven(T::Number))
            }
            I::StoreNan { dst } => (
                dst,
                V::NumberBits(f64::NAN.to_bits()),
                Fact::Proven(T::Number),
            ),
            I::StorePositiveInfinity { dst } => (
                dst,
                V::NumberBits(f64::INFINITY.to_bits()),
                Fact::Proven(T::Number),
            ),
            I::StoreNegativeInfinity { dst } => (
                dst,
                V::NumberBits(f64::NEG_INFINITY.to_bits()),
                Fact::Proven(T::Number),
            ),
            I::GetNameGlobal {
                dst, binding_index, ..
            } => (dst, V::Global(binding_index.into()), Fact::Unknown),
            I::BitAnd { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::BitAnd,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::BitOr { dst, lhs, rhs } => {
                return self.compute(pc, O::BitOr, lhs.into(), Some(rhs.into()), Some(dst.into()));
            }
            I::BitXor { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::BitXor,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::ShiftLeft { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::ShiftLeft,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::ShiftRight { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::ShiftRight,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::UnsignedShiftRight { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::UnsignedShiftRight,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::TypeOf { value } => {
                return self.compute(pc, O::TypeOf, value.into(), None, Some(value.into()));
            }
            I::LogicalNot { value } => {
                return self.compute(pc, O::LogicalNot, value.into(), None, Some(value.into()));
            }
            I::BitNot { value } => {
                return self.compute(pc, O::BitNot, value.into(), None, Some(value.into()));
            }
            I::ToInt32 { dst, src } => {
                return self.compute(pc, O::ToInt32, src.into(), None, Some(dst.into()));
            }
            I::Pos { value } => {
                return self.compute(pc, O::Pos, value.into(), None, Some(value.into()));
            }
            I::Neg { value } => {
                return self.compute(pc, O::Neg, value.into(), None, Some(value.into()));
            }
            I::Eq { dst, lhs, rhs } => {
                return self.compute(pc, O::Eq, lhs.into(), Some(rhs.into()), Some(dst.into()));
            }
            I::NotEq { dst, lhs, rhs } => {
                return self.compute(pc, O::NotEq, lhs.into(), Some(rhs.into()), Some(dst.into()));
            }
            I::StrictEq { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::StrictEq,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::StrictNotEq { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::StrictNotEq,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::GreaterThan { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::GreaterThan,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::GreaterThanOrEq { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::GreaterThanOrEq,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::LessThan { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::LessThan,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::LessThanOrEq { dst, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::LessThanOrEq,
                    lhs.into(),
                    Some(rhs.into()),
                    Some(dst.into()),
                );
            }
            I::JumpIfFalse { address, value } | I::LogicalAnd { address, value } => {
                return self.compute(
                    pc,
                    O::JumpIf(address.as_u32(), false),
                    value.into(),
                    None,
                    None,
                );
            }
            I::JumpIfTrue { address, value } | I::LogicalOr { address, value } => {
                return self.compute(
                    pc,
                    O::JumpIf(address.as_u32(), true),
                    value.into(),
                    None,
                    None,
                );
            }
            I::Mod { dst, lhs, rhs } => {
                return self.compute(pc, O::Rem, lhs.into(), Some(rhs.into()), Some(dst.into()));
            }
            I::Pop => return Action::Discard,
            I::Call { argument_count } if u32::from(argument_count) == 0 => {
                return Action::CallZero;
            }
            I::PushFromRegister { src } => return Action::Push(src.into()),
            I::PopIntoRegister { dst } => return Action::Pop(dst.into()),
            I::SetAccumulator { src } => return Action::Result(src.into()),
            I::CheckReturn => return Action::CheckReturn,
            I::Return => return Action::Return,
            I::Call { argument_count } if u32::from(argument_count) == 1 => return Action::CallOne,
            I::Call { argument_count } if u32::from(argument_count) == 2 => return Action::CallTwo,
            I::Call { argument_count } if u32::from(argument_count) == 3 => {
                return Action::CallThree;
            }
            I::Mul { dst, lhs, rhs } => {
                return self.compute(pc, O::Mul, lhs.into(), Some(rhs.into()), Some(dst.into()));
            }
            I::Div { dst, lhs, rhs } => {
                return self.compute(pc, O::Div, lhs.into(), Some(rhs.into()), Some(dst.into()));
            }
            I::SetPropertyByName {
                value,
                object,
                ic_index,
            } => {
                return Action::StoreNamed {
                    object: object.into(),
                    name: ic_index.into(),
                    value: value.into(),
                };
            }
            I::SetPropertyByValue {
                value,
                key,
                receiver,
                object,
            } if u32::from(object) == u32::from(receiver) => {
                return Action::StoreElement {
                    object: object.into(),
                    key: key.into(),
                    value: value.into(),
                };
            }
            I::GetLengthProperty {
                dst,
                value,
                ic_index,
            } => {
                return self.compute(
                    pc,
                    O::Length(ic_index.into()),
                    value.into(),
                    None,
                    Some(dst.into()),
                );
            }
            I::GetPropertyByName {
                dst,
                value,
                ic_index,
            } => {
                return self.compute(
                    pc,
                    O::Named(ic_index.into()),
                    value.into(),
                    None,
                    Some(dst.into()),
                );
            }
            I::GetPropertyByValue {
                dst,
                key,
                object,
                receiver,
            } if u32::from(object) == u32::from(receiver) => {
                return self.compute(
                    pc,
                    O::Element,
                    object.into(),
                    Some(key.into()),
                    Some(dst.into()),
                );
            }
            I::GetName { dst, binding_index } => {
                (dst, V::Binding(binding_index.into()), Fact::Unknown)
            }
            I::GetArgument { index, dst } => (dst, V::Argument(index.into()), Fact::Unknown),
            I::Move { dst, src } => (dst, V::Move(ValueUse::new(src.into())), Fact::Unknown),
            I::Add { dst, lhs, rhs } => {
                return self.compute(pc, O::Add, lhs.into(), Some(rhs.into()), Some(dst.into()));
            }
            I::Sub { dst, lhs, rhs } => {
                return self.compute(pc, O::Sub, lhs.into(), Some(rhs.into()), Some(dst.into()));
            }
            I::Inc { dst, src } => {
                return self.compute(pc, O::Inc, src.into(), None, Some(dst.into()));
            }
            I::Dec { dst, src } => {
                return self.compute(pc, O::Dec, src.into(), None, Some(dst.into()));
            }
            I::JumpIfNotLessThan { address, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::JumpUnlessLess(address.as_u32()),
                    lhs.into(),
                    Some(rhs.into()),
                    None,
                );
            }
            I::JumpIfNotGreaterThanOrEqual { address, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::JumpUnlessGreaterEqual(address.as_u32()),
                    lhs.into(),
                    Some(rhs.into()),
                    None,
                );
            }
            I::JumpIfNotGreaterThan { address, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::JumpUnlessGreater(address.as_u32()),
                    lhs.into(),
                    Some(rhs.into()),
                    None,
                );
            }
            I::JumpIfNotLessThanOrEqual { address, lhs, rhs } => {
                return self.compute(
                    pc,
                    O::JumpUnlessLessEqual(address.as_u32()),
                    lhs.into(),
                    Some(rhs.into()),
                    None,
                );
            }
            I::Jump { address } => return Action::Jump(address.as_u32()),
            I::IncrementLoopIteration => return Action::Count,
            I::Call { .. }
            | I::CallSpread
            | I::New { .. }
            | I::NewSpread
            | I::SuperCall { .. }
            | I::SuperCallSpread
            | I::SuperCallDerived
            | I::CallEval { .. }
            | I::CallEvalSpread { .. }
            | I::ImportCall { .. } => return Action::Call,
            _ => return Action::Opaque,
        };
        Action::Define(self.define(pc, dst.into(), origin, ty))
    }

    // A PC floor kills the register environment in O(1) at block boundaries
    // and opaque effects. Never infer facts across a merge or backedge.
    pub(super) fn resolve(
        &mut self,
        code: &[InstructionFact],
        leaders: impl Iterator<Item = u32>,
        registers: u32,
    ) {
        let mut defs = vec![None::<ValueId>; registers as usize];
        let mut floor = 0;
        let mut leaders = leaders.peekable();
        for fact in code {
            if leaders.next_if_eq(&fact.pc).is_some() {
                floor = fact.pc;
            }
            let read =
                |r: u32| defs[r as usize].filter(|id| self.values[id.0 as usize].pc >= floor);
            let write = match fact.action {
                Action::Define(id) => {
                    if matches!(
                        self.values[id.0 as usize].origin,
                        ValueOrigin::Binding(_) | ValueOrigin::Global(_)
                    ) {
                        floor = fact.pc;
                    } else if let ValueOrigin::Move(mut src) = self.values[id.0 as usize].origin {
                        src.value = read(src.register);
                        let (ty, int32) = src.value.map_or((Fact::Unknown, None), |v| {
                            let def = &self.values[v.0 as usize];
                            (def.ty, def.int32)
                        });
                        let value = &mut self.values[id.0 as usize];
                        value.origin = ValueOrigin::Move(src);
                        value.ty = ty;
                        value.int32 = int32;
                    }
                    Some(id)
                }
                Action::Compute(id) => {
                    let site = &mut self.sites[id.0 as usize];
                    site.lhs.value = read(site.lhs.register);
                    if let Some(rhs) = &mut site.rhs {
                        rhs.value = read(rhs.register);
                    }
                    if let Some(out) = site.output
                        && let Some(range) = Int32Range::result(site, &self.values)
                    {
                        let value = &mut self.values[out.0 as usize];
                        value.ty = Fact::Proven(SlotType::Int32);
                        value.int32 = Some(range);
                    }
                    // Inc/Dec can also replace the source with ToNumeric(src).
                    if matches!(site.kind, Operation::Inc | Operation::Dec) {
                        defs[site.lhs.register as usize] = None;
                    }
                    if matches!(
                        site.kind,
                        Operation::Named(_) | Operation::Length(_) | Operation::Element
                    ) {
                        // Invalidate older evidence, retaining the lookup's result.
                        floor = fact.pc;
                    }
                    site.output
                }
                Action::Opaque
                | Action::StoreNamed { .. }
                | Action::StoreElement { .. }
                | Action::Call
                | Action::Discard
                | Action::CallZero
                | Action::CallOne
                | Action::CallTwo
                | Action::CallThree
                | Action::Return
                | Action::Result(_)
                | Action::CheckReturn
                | Action::Push(_)
                | Action::Pop(_) => {
                    floor = fact.pc + 1;
                    None
                }
                Action::Count | Action::Jump(_) => None,
            };
            if let Some(id) = write {
                defs[self.values[id.0 as usize].register as usize] = Some(id);
            }
        }
    }
}
