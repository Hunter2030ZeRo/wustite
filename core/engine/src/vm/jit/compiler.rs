use super::lowering::{Frame, Plan};
#[cfg(feature = "jit-cranelift")]
mod clif;
#[cfg(feature = "jit-llvm")]
mod llvm;
mod snakedance;
pub(super) use snakedance::number::NumberCode;

/// `SysV`: a private array of i32 values, never an address into the GC heap.
/// Returns a count with an optional side-exit tag, or -1 to discard this batch.
type Entry = unsafe extern "C" fn(*mut i32) -> i32;

pub(super) enum Code {
    SnakeDance(memmap2::Mmap, u16),
    #[cfg(feature = "jit-cranelift")]
    Cranelift(Box<clif::Compiled>),
    #[cfg(feature = "jit-llvm")]
    Llvm(llvm::Compiled),
}

impl Code {
    pub(super) fn compile(plan: &Plan) -> Option<Self> {
        let (page, cost) = snakedance::compile(plan)?;
        Some(Self::SnakeDance(page, cost))
    }

    pub(super) fn memory_ops(&self) -> u16 {
        match self {
            Self::SnakeDance(_, cost) => *cost,
            #[cfg(feature = "jit-cranelift")]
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
            #[cfg(feature = "jit-cranelift")]
            Self::Cranelift(_) => 2,
            #[cfg(feature = "jit-llvm")]
            Self::Llvm(_) => 3,
        }
    }

    #[cfg(feature = "jit-cranelift")]
    pub(super) fn promote(&self, plan: &Plan) -> Option<Self> {
        match self {
            Self::SnakeDance(..) => clif::compile(plan).map(Box::new).map(Self::Cranelift),
            #[cfg(feature = "jit-llvm")]
            Self::Cranelift(_) => llvm::compile(plan).map(Self::Llvm),
            _ => None,
        }
    }

    pub(super) fn run(&self, frame: &mut Frame) -> i32 {
        let ptr = match self {
            Self::SnakeDance(map, _) => map.as_ptr(),
            #[cfg(feature = "jit-cranelift")]
            Self::Cranelift(c) => c.entry,
            #[cfg(feature = "jit-llvm")]
            Self::Llvm(c) => c.entry,
        };
        // SAFETY: all emitters implement Entry; self owns the executable memory
        // for the duration of this call. All indices are bounded by Plan::read.
        unsafe { std::mem::transmute::<*const u8, Entry>(ptr)(frame.as_mut_ptr()) }
    }
}
