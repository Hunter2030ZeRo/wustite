//! Optional phase timestamps for a single synchronous compilation. A compiler
//! never enters JS while emitting code. No pointers or plans live in TLS.
use super::{Instant, LoopStats};

#[cfg(feature = "jit-timing")]
#[derive(Clone, Copy, Default)]
struct Stamps {
    lowered: Option<Instant>,
    installing: Option<Instant>,
    installed: Option<Instant>,
    recycled: bool,
    bytes: usize,
}

#[cfg(feature = "jit-timing")]
thread_local! {
    static STAMPS: std::cell::Cell<Stamps> = std::cell::Cell::default();
}

#[cfg(feature = "jit-timing")]
pub(in crate::vm::jit) fn lowered() {
    STAMPS.set(Stamps {
        lowered: Some(Instant::now()),
        ..STAMPS.get()
    });
}

#[cfg(feature = "jit-timing")]
pub(in crate::vm::jit) fn installing(bytes: usize) {
    STAMPS.set(Stamps {
        installing: Some(Instant::now()),
        bytes,
        ..STAMPS.get()
    });
}

#[cfg(feature = "jit-timing")]
pub(in crate::vm::jit) fn installed(recycled: bool) {
    STAMPS.set(Stamps {
        installed: Some(Instant::now()),
        recycled,
        ..STAMPS.get()
    });
}

pub(super) fn start() -> Instant {
    #[cfg(feature = "jit-timing")]
    STAMPS.set(Stamps::default());
    Instant::now()
}

pub(super) fn finish(start: Instant, stats: &mut LoopStats, tier: usize) -> u128 {
    let end = Instant::now();
    let ns = end.duration_since(start).as_nanos();
    stats.compile_ns[tier] += ns;
    #[cfg(feature = "jit-timing")]
    {
        let phases = STAMPS.take();
        let emit = phases.lowered.unwrap_or(start);
        let install = phases.installing.unwrap_or(end);
        stats.plan_ns += emit.duration_since(start).as_nanos();
        stats.emit_ns[tier] += install.duration_since(emit).as_nanos();
        stats.install_ns[tier] += phases
            .installed
            .unwrap_or(end)
            .duration_since(install)
            .as_nanos();
        stats.image_bytes[tier] += phases.bytes;
        stats.installs[tier] += u32::from(phases.installed.is_some());
        stats.recycled[tier] += u32::from(phases.recycled);
    }
    ns
}
