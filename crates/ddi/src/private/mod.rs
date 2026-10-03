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

use core::ffi::{CStr, c_char};
use core::ptr::{self, NonNull};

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

/// Whether the kernel module recorded under `filename` is loaded, without
/// loading it (`ddi_modopen(9F)` would). For a module that must not run
/// next to another one: illumos-drm's `misc/drm_core` refuses to load
/// while the legacy `misc/drm` of gfx-drm is loaded.
///
/// `filename` is the module's name as the framework records it
/// (`mod_filename`): the class directory and the file name without the
/// architecture directory, such as `c"misc/drm"` for
/// `/kernel/misc/amd64/drm` or `c"drv/vioblk"`, or the bare name of a
/// primary module, such as `c"genunix"`. The framework renames a record to
/// the name of its latest hold, so a module that `modload(8)` loaded by
/// an explicit path, such as `modload /kernel/misc/amd64/drm`, may be
/// recorded under that path instead and is then not found.
///
/// The answer is `true` if a record of that name exists and the module is
/// in memory (`mod_loaded`) or initialised (`mod_installed`); a record
/// alone is not enough, since records stay after an unload. It is a
/// snapshot: nothing is held, so the module may be loaded or unloaded
/// right after the call. A caller that must exclude another module for
/// good needs the other module's cooperation as well (both refusing in
/// `_init(9E)` narrows the window to two loads racing each other).
///
/// The [`Sleepable`] token is the rule of `mod_find_by_filename`
/// (`uts/common/os/modctl.c`, a private interface): it takes `mod_lock`,
/// an adaptive mutex, which interrupt context must not block on, and
/// asserts that the caller does not already hold it. Outside the module
/// framework nobody does; `_init(9E)`, `attach(9E)` and the other entry
/// points with a token run without it (`modinstall` asserts
/// `MUTEX_NOT_HELD(&mod_lock)` before it calls `_init`). Without the token
/// the call does not compile:
///
/// ```compile_fail,E0061
/// fn drm_loaded() -> bool {
///     ddi::private::module_loaded(c"misc/drm")
/// }
/// ```
///
/// nor with the token of interrupt context:
///
/// ```compile_fail,E0308
/// fn drm_loaded(ctx: &ddi::Atomic) -> bool {
///     ddi::private::module_loaded(c"misc/drm", ctx)
/// }
/// ```
///
/// With the token of a thread that may block, it does:
///
/// ```no_run
/// fn drm_loaded(ctx: &ddi::Sleepable) -> bool {
///     ddi::private::module_loaded(c"misc/drm", ctx)
/// }
/// ```
pub fn module_loaded(filename: &CStr, _ctx: &Sleepable) -> bool {
    // SAFETY: thread context that may block (the token), without mod_lock
    // (only the module framework takes it, and it calls no driver code
    // while holding it). mod_find_by_filename only reads the string, so
    // the cast to the C signature's `char *` writes nothing.
    let mp = unsafe {
        illumos_kernel_private_sys::modctl::mod_find_by_filename(ptr::null_mut(), filename.as_ptr().cast_mut())
    };
    let Some(mp) = NonNull::new(mp) else { return false };
    let mp = mp.as_ptr();
    // SAFETY: modctl records are never freed, so the pointer stays valid
    // without a hold. The framework changes the flags under locks this
    // thread does not hold, so they are read once each with volatile loads
    // of single bytes, which cannot tear.
    let (loaded, installed) = unsafe {
        (ptr::read_volatile(&raw const (*mp).mod_loaded), ptr::read_volatile(&raw const (*mp).mod_installed))
    };
    in_memory(loaded, installed)
}

/// Whether a module record's `mod_loaded` and `mod_installed` flags say the
/// module is loaded: in memory, being initialised, initialised, or being
/// finalised.
fn in_memory(loaded: c_char, installed: c_char) -> bool {
    loaded != 0 || installed != 0
}

#[cfg(test)]
mod tests {
    use super::in_memory;
    use core::ffi::c_char;

    /// A record whose flags are both clear is an unloaded module; either
    /// flag, of any non-zero value, means loaded.
    #[test]
    fn in_memory_from_flags() {
        assert!(!in_memory(0, 0));
        assert!(in_memory(1, 0));
        assert!(in_memory(0, 1));
        assert!(in_memory(1, 1));
        assert!(in_memory(c_char::MAX, 0));
    }
}
