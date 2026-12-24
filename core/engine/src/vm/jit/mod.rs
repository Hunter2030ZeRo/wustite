//! Loop metadata is independent of the native compiler and its dependencies.
pub mod structure_map;
pub(crate) use structure_map::StructureMapBuilder;

#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
mod compiler;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
mod lowering;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
mod recording;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
mod runtime;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
pub(super) mod tracing;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
pub(crate) use compiler::array;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
pub(super) use recording::Recording;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
pub use runtime::LoopStats;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
pub(crate) use runtime::Profile;
#[cfg(all(feature = "jit-graviton", target_arch = "x86_64", target_os = "linux"))]
pub use runtime::PromotionPolicy;
#[cfg(all(feature = "inferno-aot", target_arch = "x86_64", target_os = "linux"))]
pub use runtime::aot::{AotError, InfernoAot};
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
pub(super) use runtime::on_backedge;
#[cfg(all(feature = "jit-profile", target_arch = "x86_64", target_os = "linux"))]
pub use runtime::persistence::ProfileError;
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
pub use tracing::TraceStats;

#[cfg(all(
    test,
    feature = "snakedance",
    not(feature = "fuzz"),
    target_arch = "x86_64",
    target_os = "linux"
))]
mod tests;
