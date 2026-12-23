//! Block-local proofs for normal completion. A register number alone is
//! never evidence: use the reaching definition resolved by the map.
use super::{Fact, Operation as O, OperationSite, SlotType, ValueFact, ValueOrigin};

/// Inclusive signed word bounds. Every represented value is an exact
/// JavaScript Number, with positive zero as the only representation of zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Int32Range {
    /// Smallest possible value.
    pub min: i32,
    /// Largest possible value.
    pub max: i32,
}

impl Int32Range {
    const FULL: Self = Self {
        min: i32::MIN,
        max: i32::MAX,
    };

    const fn exact(x: i32) -> Self {
        Self { min: x, max: x }
    }

    /// A constant only when the bounds agree.
    #[must_use]
    pub fn singleton(self) -> Option<i32> {
        (self.min == self.max).then_some(self.min)
    }

    pub(super) fn literal(origin: ValueOrigin) -> Option<Self> {
        match origin {
            ValueOrigin::Integer(x) => Some(Self::exact(x)),
            ValueOrigin::NumberBits(bits) => {
                let x = f64::from_bits(bits) as i32;
                (f64::from(x).to_bits() == bits).then_some(Self::exact(x))
            }
            _ => None,
        }
    }

    fn product(self, rhs: Self) -> Option<Self> {
        let includes_zero = |x: Self| x.min <= 0 && x.max >= 0;
        if (includes_zero(self) && rhs.min < 0) || (includes_zero(rhs) && self.min < 0) {
            return None; // a negative factor can produce -0
        }
        let corners = [
            self.min.checked_mul(rhs.min)?,
            self.min.checked_mul(rhs.max)?,
            self.max.checked_mul(rhs.min)?,
            self.max.checked_mul(rhs.max)?,
        ];
        Some(Self {
            min: *corners.iter().min()?,
            max: *corners.iter().max()?,
        })
    }

    pub(super) fn result(site: &OperationSite, values: &[ValueFact]) -> Option<Self> {
        let left = site.lhs.value.map(|id| &values[id.0 as usize]);
        let right = site
            .rhs
            .and_then(|rhs| rhs.value)
            .map(|id| &values[id.0 as usize]);
        Self::infer(site.kind, left, right)
    }

    fn infer(op: O, left: Option<&ValueFact>, right: Option<&ValueFact>) -> Option<Self> {
        let number = |v: Option<&ValueFact>| {
            matches!(
                v.map(|v| v.ty),
                Some(Fact::Proven(SlotType::Int32 | SlotType::Number))
            )
        };
        let a = left.and_then(|v| v.int32);
        let b = right.and_then(|v| v.int32);
        // A Number operand rules out the BigInt overload on normal
        // completion. Two unconstrained operands can still be BigInts.
        let numeric = number(left) || number(right);
        Some(match op {
            O::ToInt32 => a.unwrap_or(Self::FULL),
            O::BitNot if number(left) => a.map_or(Self::FULL, |x| Self {
                min: !x.max,
                max: !x.min,
            }),
            O::BitAnd if numeric => {
                let bound = [a, b]
                    .into_iter()
                    .flatten()
                    .filter(|r| r.min >= 0)
                    .map(|r| r.max)
                    .min();
                bound.map_or(Self::FULL, |max| Self { min: 0, max })
            }
            O::BitOr | O::BitXor | O::ShiftLeft | O::ShiftRight if numeric => Self::FULL,
            O::UnsignedShiftRight => {
                let shift = b?.singleton()? as u32 & 31;
                let max = a.filter(|r| r.min >= 0).map_or(u32::MAX, |r| r.max as u32);
                Self {
                    min: 0,
                    max: i32::try_from(max >> shift).ok()?,
                }
            }
            O::Pos => a?,
            O::Neg if a?.min > 0 || a?.max < 0 => Self {
                min: a?.max.checked_neg()?,
                max: a?.min.checked_neg()?,
            },
            O::Add | O::Inc => {
                let rhs = if op == O::Inc { Self::exact(1) } else { b? };
                Self {
                    min: a?.min.checked_add(rhs.min)?,
                    max: a?.max.checked_add(rhs.max)?,
                }
            }
            O::Sub | O::Dec => {
                let rhs = if op == O::Dec { Self::exact(1) } else { b? };
                Self {
                    min: a?.min.checked_sub(rhs.max)?,
                    max: a?.max.checked_sub(rhs.min)?,
                }
            }
            O::Mul => a?.product(b?)?,
            O::Rem if a?.min >= 0 && b?.min > 0 => Self {
                min: 0,
                max: a?.max.min(b?.max - 1),
            },
            _ => return None,
        })
    }
}
