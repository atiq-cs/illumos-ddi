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
use core::ptr;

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

/// Whether the kernel module named `modname` is loaded, without loading
/// it (`ddi_modopen(9F)` would). For a module that must not run next to
/// another one: illumos-drm's `misc/drm_core` refuses to load while the
/// legacy `misc/drm` of gfx-drm is loaded.
///
/// `modname` is the module's name, the file name without any directory,
/// such as `c"drm"` for `/kernel/misc/amd64/drm` or `c"genunix"`. That
/// name is the module framework's identity of a module (one record per
/// name, `mod_modname`), whichever path loaded it: the class directory of
/// a dependency (`misc/drm`) and an explicit `modload /kernel/misc/amd64/drm`
/// both find the same record. A name with a `/` matches nothing.
///
/// The answer is `true` if a record of that name exists and the module is
/// initialised (`mod_installed`: its `_init(9E)` succeeded and its
/// `_fini(9E)` has not), or in memory (`mod_loaded`) and held busy
/// (`mod_busy`), as it is while its `_init(9E)` or `_fini(9E)` runs. A
/// record alone is not enough, since records stay after an unload, and
/// neither is a module that is in memory but neither initialised nor busy:
/// a dependency whose `_init(9E)` failed stays in memory that way
/// (`mod_install_requisites` does not unload it, and `modunload` cannot,
/// since `moduninstall` answers `EALREADY` for it), invisible to
/// `modinfo(8)`, until it is loaded again. `mod_busy` changes under
/// `mod_lock`, and `mod_installed` is set before the module is released,
/// so the walk sees an initialising module either busy or initialised.
///
/// The answer is a snapshot: nothing is held, so the module may be loaded
/// or unloaded right after the call. Two modules that each refuse in
/// `_init(9E)` while the other is loaded exclude each other for good: each
/// is in memory and busy before its own `_init(9E)` runs the check, and
/// both checks hold `mod_lock`, so the check that takes it second sees the
/// other module loading or initialised: of two loading at the same time at
/// least one refuses.
///
/// The lookup is the walk of `mod_name_to_modid` (`uts/common/os/modctl.c`,
/// a private interface): it holds `mod_lock` only while it walks the list
/// of module records and compares names, calls nothing in between, and
/// takes no hold on the record it finds. A hold (`mod_hold_by_name` and the
/// like) would wait for a module that is busy, as a module is during its
/// `_init(9E)`; two modules that each guarded against the other that way
/// could deadlock while loading at the same time. This walk only waits for
/// `mod_lock`, which the framework never holds while it waits for a busy
/// module.
///
/// The [`Sleepable`] token is the rule of `mod_lock`: it is an adaptive
/// mutex, which interrupt context must not block on, and a thread that
/// holds it already would panic (`recursive mutex_enter`). Outside the
/// module framework nobody holds it; `_init(9E)`, `attach(9E)` and the
/// other entry points with a token run without it (`modinstall` asserts
/// `MUTEX_NOT_HELD(&mod_lock)` before it calls `_init`). Without the token
/// the call does not compile:
///
/// ```compile_fail,E0061
/// fn drm_loaded() -> bool {
///     ddi::private::module_loaded(c"drm")
/// }
/// ```
///
/// nor with the token of interrupt context:
///
/// ```compile_fail,E0308
/// fn drm_loaded(ctx: &ddi::Atomic) -> bool {
///     ddi::private::module_loaded(c"drm", ctx)
/// }
/// ```
///
/// With the token of a thread that may block, it does:
///
/// ```no_run
/// fn drm_loaded(ctx: &ddi::Sleepable) -> bool {
///     ddi::private::module_loaded(c"drm", ctx)
/// }
/// ```
pub fn module_loaded(modname: &CStr, _ctx: &Sleepable) -> bool {
    use illumos_kernel_private_sys::modctl::{mod_lock, modctl, modules};

    let lock = &raw mut mod_lock;
    let head: *mut modctl = &raw mut modules;
    // SAFETY: thread context that may block (the token), without mod_lock
    // (only the module framework takes it, and it calls no driver code
    // while holding it). Released below; nothing in between calls out.
    unsafe { crate::sys::mutex_enter(lock) };
    let mut found = false;
    let mut mp = head;
    loop {
        // SAFETY: mp is `modules` or a record reached from it through
        // mod_next under mod_lock, which protects the links, the names and
        // mod_busy; records are never freed. The other flags change while
        // the module is busy, some without mod_lock, so they are read once
        // each with volatile loads of single bytes, which cannot tear.
        unsafe {
            if name_matches((*mp).mod_modname, modname) {
                let loaded = ptr::read_volatile(&raw const (*mp).mod_loaded);
                let installed = ptr::read_volatile(&raw const (*mp).mod_installed);
                let busy = ptr::read_volatile(&raw const (*mp).mod_busy);
                found = in_memory(loaded, installed, busy);
                break;
            }
            mp = (*mp).mod_next;
        }
        if mp == head || mp.is_null() {
            break;
        }
    }
    // SAFETY: entered above on this thread.
    unsafe { crate::sys::mutex_exit(lock) };
    found
}

/// Whether the NUL-terminated string at `name` equals `want`, the C
/// `strcmp(name, want) == 0`; a NULL `name` matches nothing.
///
/// # Safety
///
/// `name` is NULL or points to a NUL-terminated string that stays
/// unchanged during the call.
unsafe fn name_matches(name: *const c_char, want: &CStr) -> bool {
    if name.is_null() {
        return false;
    }
    let mut p = name;
    // The terminating NUL of `want` is compared too, so a longer `name`
    // differs at that byte and a shorter one at its own NUL.
    for &b in want.to_bytes_with_nul() {
        // SAFETY: p is at or before the first NUL of `name`: it advances
        // only past bytes equal to a non-NUL byte of `want`.
        let c = unsafe { *p };
        if c as u8 != b {
            return false;
        }
        if b == 0 {
            return true;
        }
        // SAFETY: c is not NUL, so the string continues after it.
        p = unsafe { p.add(1) };
    }
    // `to_bytes_with_nul` ends with a NUL, which returned above.
    true
}

/// Whether a module record's `mod_loaded`, `mod_installed` and `mod_busy`
/// flags say the module is loaded: initialised, or in memory and busy
/// (being initialised or finalised). In memory but neither initialised nor
/// busy is a dependency whose `_init(9E)` failed, which does not count.
fn in_memory(loaded: c_char, installed: c_char, busy: c_char) -> bool {
    installed != 0 || (loaded != 0 && busy != 0)
}

#[cfg(test)]
mod tests {
    use super::{in_memory, name_matches};
    use core::ffi::c_char;
    use core::ptr;

    /// Initialised, of any non-zero value, means loaded; so does in memory
    /// and busy. In memory alone (a dependency whose `_init` failed), busy
    /// alone (a record being looked up) and nothing do not.
    #[test]
    fn in_memory_from_flags() {
        for busy in [0, 1] {
            assert!(!in_memory(0, 0, busy));
            assert!(in_memory(0, 1, busy));
            assert!(in_memory(1, 1, busy));
            assert!(in_memory(c_char::MAX, c_char::MAX, busy));
        }
        assert!(!in_memory(1, 0, 0));
        assert!(!in_memory(c_char::MAX, 0, 0));
        assert!(in_memory(1, 0, 1));
        assert!(in_memory(c_char::MAX, 0, c_char::MAX));
    }

    /// The name comparison is `strcmp(...) == 0`, and NULL matches nothing.
    #[test]
    fn name_matches_like_strcmp() {
        let m = |name: &core::ffi::CStr, want: &core::ffi::CStr| {
            // SAFETY: a NUL-terminated literal.
            unsafe { name_matches(name.as_ptr(), want) }
        };
        assert!(m(c"drm", c"drm"));
        assert!(m(c"", c""));
        assert!(!m(c"drm", c"drm_core"));
        assert!(!m(c"drm_core", c"drm"));
        assert!(!m(c"drm", c"drn"));
        assert!(!m(c"drm", c""));
        assert!(!m(c"", c"drm"));
        assert!(!m(c"drm", c"misc/drm"));
        // SAFETY: NULL is allowed.
        assert!(!unsafe { name_matches(ptr::null(), c"drm") });
        assert!(!unsafe { name_matches(ptr::null(), c"") });
    }
}
