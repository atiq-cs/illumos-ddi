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
/// interface (`uts/common/sys/disp.h`): [`Context::Atomic`] on an interrupt
/// thread, otherwise [`Context::Sleep`].
///
/// `servicing_interrupt` only knows whether the thread is an interrupt
/// thread. Many threads that are not must not block either, so the
/// [`Sleepable`] of the second branch is a promise this function cannot
/// check, and the caller makes it.
///
/// # Safety
///
/// If the caller is not on an interrupt thread, it must be allowed to
/// block: the C code that calls into the framework guarantees that each of
/// its non-interrupt callers may sleep. In particular, the caller must not
/// run
///
/// - in `quiesce(9E)`, which runs single-threaded with interrupts disabled
///   ([`Driver::quiesce`](crate::Driver::quiesce) receives no token);
/// - in a `timeout(9F)` or other callout handler, which callout threads
///   run without being interrupt threads (the callback of
///   [`Timeout`](crate::time::Timeout) receives only an [`Atomic`]);
/// - in `chpoll(9E)`, which must not block
///   ([`CharDevice::chpoll`](crate::CharDevice::chpoll) receives no token);
/// - in an interrupt handler that `servicing_interrupt` does not report;
/// - at a raised priority level, or while holding a spin mutex (one
///   initialised with a high-level priority).
///
/// A framework whose C callers include any of these needs a separate entry
/// point for them, or a context argument from the caller.
///
/// Calling it is `unsafe`:
///
/// ```compile_fail,E0133
/// fn context() -> ddi::private::Context {
///     ddi::private::current_context()
/// }
/// ```
///
/// A function whose own contract passes the promise on compiles:
///
/// ```no_run
/// /// # Safety
/// /// Called from an interrupt handler or from a thread that may block.
/// unsafe fn context() -> ddi::private::Context {
///     // SAFETY: the caller's contract.
///     unsafe { ddi::private::current_context() }
/// }
/// ```
pub unsafe fn current_context() -> Context {
    // SAFETY: servicing_interrupt may be called from any context.
    if unsafe { illumos_kernel_private_sys::disp::servicing_interrupt() } != 0 {
        // SAFETY: the kernel reports interrupt context.
        Context::Atomic(unsafe { Atomic::assume() })
    } else {
        // SAFETY: not an interrupt thread, and the caller guarantees that a
        // thread of its own context that is not an interrupt thread may
        // block (the function's contract).
        Context::Sleep(unsafe { Sleepable::assume() })
    }
}

/// Whether the caller runs on an interrupt thread (`servicing_interrupt`,
/// a private interface of `uts/common/sys/disp.h`). Any context. Unlike
/// [`current_context`] it hands out no token: `false` does not mean that
/// the caller may block (a `timeout(9F)` handler, `quiesce(9E)` or a thread
/// holding a spin lock also answer `false`), only that it is not an
/// interrupt handler, for a decision such as whether a lock of thread
/// level may be taken.
pub fn servicing_interrupt() -> bool {
    // SAFETY: servicing_interrupt may be called from any context.
    unsafe { illumos_kernel_private_sys::disp::servicing_interrupt() != 0 }
}
