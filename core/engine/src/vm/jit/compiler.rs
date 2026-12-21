use super::lowering::{Frame, Plan};
#[cfg(feature = "jit-cranelift")]
mod clif;
#[cfg(feature = "jit-llvm")]
mod llvm;
mod snakedance;

/// SysV: a private array of six i32 values, never an address into the GC heap.
/// Returns completed bodies, LIMIT for a poll, or -1 to discard this batch.
type Entry = unsafe extern "C" fn(*mut i32) -> i32;

pub(super) enum Code {
    SnakeDance(memmap2::Mmap),
    #[cfg(feature = "jit-cranelift")]
    Cranelift(Box<clif::Compiled>),
    #[cfg(feature = "jit-llvm")]
    Llvm(llvm::Compiled),
}

impl Code {
    pub(super) fn compile(plan: &Plan) -> Option<Self> {
        snakedance::compile(plan).map(Self::SnakeDance)
    }

    pub(super) fn tier(&self) -> usize {
        match self {
            Self::SnakeDance(_) => 1,
            #[cfg(feature = "jit-cranelift")]
            Self::Cranelift(_) => 2,
            #[cfg(feature = "jit-llvm")]
            Self::Llvm(_) => 3,
        }
    }

    #[cfg(feature = "jit-cranelift")]
    pub(super) fn promote(&self, plan: &Plan) -> Option<Self> {
        match self {
            Self::SnakeDance(_) => clif::compile(plan).map(Box::new).map(Self::Cranelift),
            #[cfg(feature = "jit-llvm")]
            Self::Cranelift(_) => llvm::compile(plan).map(Self::Llvm),
            _ => None,
        }
    }

    pub(super) fn run(&self, frame: &mut Frame) -> i32 {
        let ptr = match self {
            Self::SnakeDance(map) => map.as_ptr(),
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
