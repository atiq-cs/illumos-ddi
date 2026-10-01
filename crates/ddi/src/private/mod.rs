//! Safe wrappers over the private tier, `illumos-kernel-private-sys`.
//!
//! Everything here depends on kernel interfaces without a manual page,
//! checked against illumos gate `cda5b9a49f` only, and exists only with the
//! `unstable-gate-cda5b9a49f` feature (`docs/DESIGN.md` section 4). The
//! wrappers follow the rules of the public layer: the context a function
//! needs is a type, and a runtime guard backs every rule a caller could
//! break with `unsafe` or with a forged token.

pub mod fd;
#[cfg(feature = "unstable-gate-cda5b9a49f-virtio")]
pub mod virtio;

use crate::context::{Atomic, Sleepable};

/// The context the caller runs in, for a framework module whose C callers
/// do not say (illumos-drm's `misc/drm` serves `dma_fence_signal` and
/// `drm_gem_object_put` to C drivers, which may call them from interrupt
/// handlers, as on Linux).
pub enum Context {
    /// User or kernel context: blocking is allowed.
    Sleep(Sleepable),
    /// Interrupt context (`servicing_interrupt`): no blocking.
    Atomic(Atomic),
}

/// Tells the caller's context with `servicing_interrupt`, a private
/// interface (`uts/common/sys/disp.h`). A thread that holds a spin lock or
/// has raised its priority level is not detected; the facade's contract
/// leaves such callers out, as the DDI does for blocking calls.
pub fn current_context() -> Context {
    // SAFETY: servicing_interrupt may be called from any context.
    if unsafe { illumos_kernel_private_sys::disp::servicing_interrupt() } != 0 {
        // SAFETY: the kernel reports interrupt context.
        Context::Atomic(unsafe { Atomic::assume() })
    } else {
        // SAFETY: not an interrupt thread: user or kernel context, as the
        // facade's callers promise outside interrupt handlers.
        Context::Sleep(unsafe { Sleepable::assume() })
    }
}
