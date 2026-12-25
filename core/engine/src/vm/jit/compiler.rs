mod batch;
mod linear;
pub(super) mod mixed;
pub(super) mod trace;
use super::lowering::{Frame, Plan};
#[cfg(feature = "jit-graviton")]
mod graviton;
#[cfg(feature = "jit-inferno")]
mod inferno;
pub(crate) use number::array;
mod number;
#[cfg(feature = "jit-graviton")]
mod simplify;
mod snakedance;
mod x64;

#[cfg(feature = "inferno-aot")]
pub(super) use self::{
    number::Plan as NumberPlan,
    x64::{Image, install_text, isa},
};
#[cfg(feature = "jit-inferno")]
pub(super) use inferno::specializes;

#[cfg(feature = "inferno-aot")]
pub(super) fn integer_text(plan: &Plan) -> Option<Image> {
    inferno::compile(plan)
}
pub(super) use number::NumberCode;

/// `SysV`: a private array of i32 values, never an address into the GC heap.
/// Returns a count with an optional side-exit tag, or -1 to discard this batch.
type Entry = unsafe extern "C" fn(*mut i32) -> i32;

pub(super) enum Code {
    SnakeDance(x64::Page, u16),
    #[cfg(feature = "jit-graviton")]
    Graviton(x64::Page),
    #[cfg(feature = "jit-inferno")]
    Inferno(x64::Page),
}

impl Code {
    pub(super) fn compile(plan: &Plan) -> Option<Self> {
        let (page, cost) = snakedance::compile(plan)?;
        Some(Self::SnakeDance(page, cost))
    }

    pub(super) fn memory_ops(&self) -> u16 {
        match self {
            Self::SnakeDance(_, cost) => *cost,
            #[cfg(feature = "jit-graviton")]
            _ => 0,
        }
    }

    pub(super) fn recolor(&self, plan: &Plan, approve: impl FnOnce(u16) -> bool) -> Option<Self> {
        let (page, cost) = snakedance::recolor(plan, self.memory_ops(), approve)?;
        Some(Self::SnakeDance(page, cost))
    }

    pub(super) fn tier(&self) -> usize {
        match self {
            Self::SnakeDance(..) => 1,
            #[cfg(feature = "jit-graviton")]
            Self::Graviton(_) => 2,
            #[cfg(feature = "jit-inferno")]
            Self::Inferno(_) => 3,
        }
    }

    #[cfg(feature = "jit-graviton")]
    pub(super) fn upper(plan: &Plan, tier: usize) -> Option<Self> {
        match tier {
            1 => Some(Self::Graviton(graviton::compile(plan)?.install()?)),
            #[cfg(feature = "jit-inferno")]
            2 => Some(Self::Inferno(inferno::compile(plan)?.install()?)),
            _ => None,
        }
    }

    pub(super) fn run(&self, frame: &mut Frame) -> i32 {
        let ptr = match self {
            Self::SnakeDance(map, _) => map.as_ptr(),
            #[cfg(feature = "jit-graviton")]
            Self::Graviton(c) => c.as_ptr(),
            #[cfg(feature = "jit-inferno")]
            Self::Inferno(c) => c.as_ptr(),
        };
        // SAFETY: all emitters implement Entry; self owns the executable memory
        // for the duration of this call. All indices are bounded by Plan::read.
        unsafe { std::mem::transmute::<*const u8, Entry>(ptr)(frame.as_mut_ptr()) }
    }
}

#[cfg(all(test, feature = "jit-inferno"))]
mod differential;

pub(super) fn initial_tier() -> Option<usize> {
    #[cfg(feature = "jit-number-bench")]
    return match number::Executable::pinned_backend() {
        "snakedance" => Some(0),
        "graviton" => Some(1),
        "inferno" => Some(2),
        _ => None,
    };
    #[cfg(not(feature = "jit-number-bench"))]
    Some(0)
}
