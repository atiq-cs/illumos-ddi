//! Polling: the `chpoll(9E)` entry point and the `pollhead` it hands out.
//!
//! A character device that can make `poll(2)` wait keeps a [`PollHead`]
//! for every minor device (for a clone-open driver, every open file),
//! answers [`CharDevice::chpoll`](crate::CharDevice::chpoll) with the
//! events that are ready and a [`PollRegistration`] of that head, and calls
//! [`PollHead::wakeup`] (`pollwakeup(9F)`) whenever an event it reported as
//! not ready becomes ready.
//!
//! The kernel keeps pointers into the head after `chpoll(9E)` has returned,
//! until `pollhead_clean(9F)` removes them. A head that moves or is freed
//! while pollers are registered on it leaves the kernel with dangling
//! pointers, which `pollwakeup(9F)` and the next `poll(2)` dereference.
//! This module makes both impossible in safe code:
//!
//! * [`PollHead`] is `!Unpin`, so a registration can only be taken from a
//!   pinned head ([`PollHead::registration`] takes `Pin<&Self>`). Pinning
//!   guarantees that the memory of the head is not reused before its
//!   destructor has run.
//! * Dropping a [`PollHead`] calls `pollhead_clean(9F)`, so the destructor
//!   that pinning guarantees is the one that detaches the pollers.
//! * The glue, not the driver, decides whether the kernel receives the
//!   registration: `chpoll(9E)` must return the head when no event is
//!   ready and `anyyet` is zero, and always when `POLLET` is requested, so
//!   [`CharDevice::chpoll`](crate::CharDevice::chpoll) returns one in every
//!   case and cannot forget it.
//!
//! `pollhead_clean(9F)` may only be called from user or kernel context, so
//! a head must not be dropped in interrupt context. The types enforce it
//! where they can, and a runtime guard backs them where they cannot:
//!
//! * A bare [`PollHead`] is `!Send`: it is dropped on the thread that owns
//!   it and cannot be moved into a timeout, a soft interrupt handler or
//!   any other state that crosses threads.
//! * A head that must cross threads lives in a [`PollBox`] (its own pinned
//!   allocation) or a [`PollHeads`] array. Both are `Send`; their owners
//!   free them with [`PollBox::release`] or in thread context. Where the
//!   private tier is built in (feature `unstable-gate-cda5b9a49f`), an
//!   implicit drop in interrupt context is detected with
//!   `servicing_interrupt` and the heads are leaked with a warning instead
//!   of being cleaned there; [`leaked_heads`] counts them. Without the
//!   private tier the drop cannot be detected (`docs/DESIGN.md` section
//!   5.12).
//!
//! A head is usually a [`PollBox`] allocated when the file is opened and
//! released in `close(9E)`, or kept for the lifetime of the instance in a
//! [`PollHeads`] array and cleaned in `close(9E)`.
//!
//! A pinned bare head cannot be handed to a soft interrupt handler, which
//! could drop it in interrupt context:
//!
//! ```compile_fail,E0277
//! use core::pin::Pin;
//! use ddi::intr::{Claimed, SoftInterruptHandler};
//! use ddi::{Atomic, KBox, PollHead};
//! struct Dropper(ddi::Mutex<Option<Pin<KBox<PollHead>>>>);
//! impl SoftInterruptHandler for Dropper {
//!     fn handle(&self, _ctx: &Atomic) -> Claimed {
//!         drop(self.0.lock().take());
//!         Claimed::Yes
//!     }
//! }
//! ```
//!
//! A [`PollBox`] can, because its drop is guarded:
//!
//! ```no_run
//! use ddi::intr::{Claimed, SoftInterruptHandler};
//! use ddi::{Atomic, PollBox};
//! struct Dropper(ddi::Mutex<Option<PollBox>>);
//! impl SoftInterruptHandler for Dropper {
//!     fn handle(&self, _ctx: &Atomic) -> Claimed {
//!         drop(self.0.lock().take());
//!         Claimed::Yes
//!     }
//! }
//! ```

use core::cell::UnsafeCell;
use core::marker::{PhantomData, PhantomPinned};
use core::mem::ManuallyDrop;
use core::pin::Pin;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::kmem::KBox;
use crate::sys;

/// A set of `poll(2)` event bits (`POLLIN`, `POLLOUT` and so on), as
/// `chpoll(9E)` receives them in `events` and reports them in `reventsp`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollEvents(i16);

impl PollEvents {
    /// No events.
    pub const NONE: PollEvents = PollEvents(0);
    /// Data other than high-priority data may be read (`POLLIN`).
    pub const IN: PollEvents = PollEvents(sys::POLLIN);
    /// Normal data may be read (`POLLRDNORM`).
    pub const RDNORM: PollEvents = PollEvents(sys::POLLRDNORM);
    /// High-priority data may be read (`POLLPRI`).
    pub const PRI: PollEvents = PollEvents(sys::POLLPRI);
    /// Data may be written without blocking (`POLLOUT`).
    pub const OUT: PollEvents = PollEvents(sys::POLLOUT);
    /// Normal data may be written (`POLLWRNORM`).
    pub const WRNORM: PollEvents = PollEvents(sys::POLLWRNORM);
    /// An error occurred; reported only (`POLLERR`).
    pub const ERR: PollEvents = PollEvents(sys::POLLERR);
    /// The device has been disconnected; reported only (`POLLHUP`).
    pub const HUP: PollEvents = PollEvents(sys::POLLHUP);
    /// The descriptor is invalid; reported only (`POLLNVAL`).
    pub const NVAL: PollEvents = PollEvents(sys::POLLNVAL);
    /// The events `poll(2)` reports whether they were requested or not:
    /// `POLLERR`, `POLLHUP` and `POLLNVAL`.
    pub const ALWAYS: PollEvents = PollEvents(sys::POLLERR | sys::POLLHUP | sys::POLLNVAL);
    /// Edge-triggered polling through `/dev/poll` or `epoll(7)`; requested
    /// only (`POLLET`).
    pub const ET: PollEvents = PollEvents(sys::POLLET);

    /// Creates a set from the raw bits.
    pub const fn from_bits(bits: i16) -> PollEvents {
        PollEvents(bits)
    }
    /// Returns the raw bits.
    pub const fn bits(self) -> i16 {
        self.0
    }
    /// Combines two sets.
    pub const fn union(self, other: PollEvents) -> PollEvents {
        PollEvents(self.0 | other.0)
    }
    /// Returns the events present in both sets.
    pub const fn intersection(self, other: PollEvents) -> PollEvents {
        PollEvents(self.0 & other.0)
    }
    /// Reports whether any event in `other` is present.
    pub const fn intersects(self, other: PollEvents) -> bool {
        self.0 & other.0 != 0
    }
    /// Reports whether the set is empty.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// The head of the list of threads polling one minor device, a `struct
/// pollhead`. See the [module documentation](self).
///
/// It is `!Unpin`: pin it before handing it to the kernel, usually in a
/// [`PollBox`]. Dropping it calls `pollhead_clean(9F)`. It is `!Send`, so
/// it is dropped on the thread that owns it; see the [module
/// documentation](self) for heads that cross threads.
///
/// A registration cannot be taken from a head that is not pinned:
///
/// ```compile_fail,E0277
/// use core::pin::Pin;
/// use ddi::poll::{PollHead, PollRegistration};
/// fn register(head: &PollHead) -> PollRegistration<'_> {
///     Pin::new(head).registration()
/// }
/// ```
///
/// A pinned head gives one; the two differ only in the pin:
///
/// ```no_run
/// use core::pin::Pin;
/// use ddi::poll::{PollHead, PollRegistration};
/// fn register(head: Pin<&PollHead>) -> PollRegistration<'_> {
///     head.registration()
/// }
/// ```
pub struct PollHead {
    ph: UnsafeCell<sys::pollhead>,
    _pinned: PhantomPinned,
}

// PollHead is deliberately not Send: dropping it calls pollhead_clean(9F),
// which is for user and kernel context only, and a value that can be sent
// can end up dropped in an interrupt handler. PollBox and PollHeads carry
// heads across threads behind a guarded drop.

// SAFETY: the kernel serialises access to the pollhead with its own locks;
// pollwakeup(9F) may be called from any thread, and the Rust side never
// reads or writes the fields. Shared references only reach pollwakeup(9F)
// and pollhead_clean(9F) through clean(), which is for thread context.
unsafe impl Sync for PollHead {}

impl PollHead {
    /// Creates a head with no pollers: all fields zero, as `chpoll(9E)`
    /// requires.
    pub const fn new() -> PollHead {
        PollHead {
            ph: UnsafeCell::new(sys::pollhead {
                ph_list: core::ptr::null_mut(),
                ph_pad1: core::ptr::null_mut(),
                ph_pad2: 0,
            }),
            _pinned: PhantomPinned,
        }
    }

    /// Wakes the threads polling this head for any of `events`, with
    /// `pollwakeup(9F)` once per event bit. Callable from user, kernel and
    /// interrupt context. Never call it while holding a lock that the
    /// driver's `chpoll(9E)` takes: the poll framework holds its own locks
    /// while calling `chpoll(9E)` and takes them in `pollwakeup(9F)`, so
    /// the two orders would deadlock (`chpoll(9E)`).
    pub fn wakeup(self: Pin<&Self>, events: PollEvents) {
        let mut bits = events.bits() as u16;
        while bits != 0 {
            let bit = bits & bits.wrapping_neg();
            bits &= !bit;
            // SAFETY: the head is pinned, so its address is stable, and it
            // stays valid until its destructor has called pollhead_clean.
            unsafe { sys::pollwakeup(self.ph.get(), bit as i16) };
        }
    }

    /// Returns the registration that [`CharDevice::chpoll`](crate::CharDevice::chpoll)
    /// hands to the glue. It borrows the head for `'a`, which
    /// [`CharDevice::chpoll`](crate::CharDevice::chpoll) ties to the device
    /// instance, so the head is alive when the glue gives its address to
    /// the kernel; after that, pinning keeps it in place until its
    /// destructor has detached every poller.
    pub fn registration<'a>(self: Pin<&'a Self>) -> PollRegistration<'a> {
        // SAFETY: UnsafeCell::get never returns a null pointer.
        PollRegistration(unsafe { NonNull::new_unchecked(self.ph.get()) }, PhantomData)
    }

    /// Returns a registration for a head that the instance does not own,
    /// such as the head of an object that a file of the device holds, whose
    /// borrow is shorter than the instance's.
    ///
    /// # Safety
    /// The head must stay alive until `close(9E)` of the file being polled:
    /// the poll framework links the poller into it after `chpoll(9E)` has
    /// returned, while it holds that file open. Dropping the head earlier
    /// leaves the kernel with a dangling pointer.
    pub unsafe fn registration_unchecked<'a>(self: Pin<&Self>) -> PollRegistration<'a> {
        // SAFETY: UnsafeCell::get never returns a null pointer; the caller
        // guarantees the lifetime.
        PollRegistration(unsafe { NonNull::new_unchecked(self.ph.get()) }, PhantomData)
    }
}

impl PollHead {
    /// Detaches every poller with `pollhead_clean(9F)` without freeing the
    /// head, for a head that is reused: a driver whose heads outlive the
    /// files that poll them (see [`PollHeads`]) cleans a file's head in
    /// `close(9E)`. User or kernel context.
    pub fn clean(self: Pin<&Self>) {
        // SAFETY: the head is pinned and valid; pollhead_clean(9F) leaves it
        // with no pollers, ready for the next registration.
        unsafe { sys::pollhead_clean(self.ph.get()) };
    }
}

impl Default for PollHead {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PollHead {
    fn drop(&mut self) {
        // SAFETY: the head is valid; afterwards the kernel holds no pointer
        // into it. pollhead_clean(9F) may be called from user or kernel
        // context, which is where values are dropped.
        unsafe { sys::pollhead_clean(self.ph.get()) };
    }
}

static LEAKED: AtomicU64 = AtomicU64::new(0);

/// Returns how many heads were dropped in interrupt context and leaked
/// instead of being cleaned there. Always 0 without the private tier,
/// which provides the check.
pub fn leaked_heads() -> u64 {
    LEAKED.load(Ordering::Relaxed)
}

/// Reports whether the caller runs in interrupt context, where the private
/// tier can tell; `false` otherwise.
fn in_interrupt() -> bool {
    #[cfg(feature = "unstable-gate-cda5b9a49f")]
    {
        // SAFETY: servicing_interrupt may be called from any context.
        unsafe { illumos_kernel_private_sys::disp::servicing_interrupt() != 0 }
    }
    #[cfg(not(feature = "unstable-gate-cda5b9a49f"))]
    {
        false
    }
}

/// Counts and reports `n` heads leaked by a drop in interrupt context.
fn leak(n: usize, what: &str) {
    LEAKED.fetch_add(n as u64, Ordering::Relaxed);
    crate::kwarn!("ddi::poll: {} dropped in interrupt context; leaking it", what);
}

/// A [`PollHead`] in an allocation of its own that never moves: the head
/// of a per-file or per-object poll source, which may cross threads.
///
/// Free it with [`PollBox::release`] in `close(9E)` or another thread
/// context. An implicit drop in interrupt context, detected where the
/// private tier is built in, leaks the allocation with a warning instead
/// of calling `pollhead_clean(9F)` there (see the [module
/// documentation](self)).
pub struct PollBox(ManuallyDrop<Pin<KBox<PollHead>>>);

// SAFETY: the head is Sync, and the only thread-sensitive operation, the
// drop, is guarded in Drop (or proven by the token in release).
unsafe impl Send for PollBox {}
// SAFETY: shared references only reach the pinned head, which is Sync.
unsafe impl Sync for PollBox {}

impl PollBox {
    /// Allocates a head with no pollers (`KM_SLEEP`).
    pub fn new(ctx: &crate::Sleepable) -> PollBox {
        PollBox(ManuallyDrop::new(KBox::pin(PollHead::new(), ctx)))
    }

    /// Allocates a head with `KM_NOSLEEP`, for paths that must not block
    /// or must fail gracefully; `ENOMEM` when memory is short.
    pub fn try_new() -> Result<PollBox, crate::Errno> {
        let b = KBox::try_new(PollHead::new())?;
        // SAFETY: the head lives in its own allocation, which the box never
        // moves or reuses before dropping it in place.
        Ok(PollBox(ManuallyDrop::new(unsafe { Pin::new_unchecked(b) })))
    }

    /// The pinned head.
    pub fn head(&self) -> Pin<&PollHead> {
        self.0.as_ref()
    }

    /// Cleans and frees the head in user or kernel context, which the
    /// token proves.
    pub fn release(self, _ctx: &crate::Sleepable) {
        let mut this = ManuallyDrop::new(self);
        // SAFETY: the box is dropped once, here; Drop does not run.
        unsafe { ManuallyDrop::drop(&mut this.0) };
    }
}

impl Drop for PollBox {
    fn drop(&mut self) {
        if in_interrupt() {
            // The allocation stays valid for any registered poller.
            leak(1, "a PollBox was");
            return;
        }
        // SAFETY: dropped once, here; the head's Drop cleans it before the
        // box frees the memory.
        unsafe { ManuallyDrop::drop(&mut self.0) };
    }
}

/// A fixed number of pollheads in one `kmem_zalloc(9F)` allocation that
/// never moves, for a driver that keeps one head per minor number for the
/// lifetime of the instance. Because the heads outlive the files, a
/// wakeup that races with a file's close (an interrupt that queued an
/// event just before) finds a valid head, cleaned or reused, rather than
/// freed memory. Dropping the array cleans and frees every head.
pub struct PollHeads {
    ptr: NonNull<PollHead>,
    len: usize,
}

// SAFETY: the heads are Sync and the array only hands out shared, pinned
// references to them; dropping them, the thread-sensitive operation, is
// guarded in Drop.
unsafe impl Send for PollHeads {}
// SAFETY: as above.
unsafe impl Sync for PollHeads {}

// kmem_zalloc(9F) aligns to 8 bytes.
const _: () = assert!(core::mem::align_of::<PollHead>() <= 8);

impl PollHeads {
    /// Allocates `len` heads with `KM_SLEEP`; all-zero memory is a valid
    /// head with no pollers. `ENOMEM` if the size overflows.
    pub fn new(len: usize, _ctx: &crate::Sleepable) -> Result<PollHeads, crate::Errno> {
        let bytes = len.max(1).checked_mul(core::mem::size_of::<PollHead>()).ok_or(crate::Errno::ENOMEM)?;
        // SAFETY: KM_SLEEP allocations do not fail; the memory is zeroed,
        // which is the initial state of a struct pollhead.
        let raw = unsafe { sys::kmem_zalloc(bytes, sys::KM_SLEEP) } as *mut PollHead;
        match NonNull::new(raw) {
            Some(ptr) => Ok(PollHeads { ptr, len }),
            // SAFETY: kmem_zalloc(9F): "KM_SLEEP ... success guaranteed".
            None => unsafe { sys::panic(c"PollHeads::new: kmem_zalloc(KM_SLEEP) returned NULL".as_ptr()) },
        }
    }

    /// The number of heads.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether there are no heads.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Head `i`, pinned: the allocation never moves while the array lives.
    pub fn get(&self, i: usize) -> Option<Pin<&PollHead>> {
        if i >= self.len {
            return None;
        }
        // SAFETY: i is in bounds of the allocation, which holds initialised
        // heads (zeroed) and is neither moved nor freed before drop.
        Some(unsafe { Pin::new_unchecked(&*self.ptr.as_ptr().add(i)) })
    }
}

impl Drop for PollHeads {
    fn drop(&mut self) {
        if in_interrupt() {
            // The allocation stays valid for any registered poller.
            leak(self.len, "a PollHeads array was");
            return;
        }
        for i in 0..self.len {
            // SAFETY: in bounds; each head is dropped once, which cleans it.
            unsafe { core::ptr::drop_in_place(self.ptr.as_ptr().add(i)) };
        }
        // Cannot overflow: new checked the same product.
        let bytes = self.len.max(1).wrapping_mul(core::mem::size_of::<PollHead>());
        // SAFETY: the allocation from new, with its size.
        unsafe { sys::kmem_free(self.ptr.as_ptr().cast(), bytes) };
    }
}

/// The address of a pinned [`PollHead`] that lives at least for `'a`, for
/// the `chpoll(9E)` glue. It can only be created by
/// [`PollHead::registration`] and only read by the glue.
///
/// A head on the stack of `chpoll` cannot be registered, because it would
/// be gone (and its pollers cleaned) before the kernel stores its address:
///
/// ```compile_fail,E0515
/// use core::pin::pin;
/// use ddi::poll::{PollHead, PollRegistration};
/// fn register<'a>(_dev: &'a ()) -> PollRegistration<'a> {
///     let head = pin!(PollHead::new());
///     head.as_ref().registration()
/// }
/// ```
///
/// A head that the device owns can:
///
/// ```no_run
/// use core::pin::Pin;
/// use ddi::poll::{PollHead, PollRegistration};
/// fn register<'a>(head: Pin<&'a PollHead>) -> PollRegistration<'a> {
///     head.registration()
/// }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct PollRegistration<'a>(NonNull<sys::pollhead>, PhantomData<&'a PollHead>);

impl PollRegistration<'_> {
    pub(crate) fn as_raw(self) -> *mut sys::pollhead {
        self.0.as_ptr()
    }
}

/// Decides whether `chpoll(9E)` must return the pollhead: when no requested
/// event is ready and no other file in the same `poll(2)` call has reported
/// one (`anyyet` is zero), and always when edge-triggered polling (`POLLET`)
/// is requested (`chpoll(9E)`).
pub(crate) fn must_register(events: PollEvents, revents: PollEvents, anyyet: bool) -> bool {
    events.intersects(PollEvents::ET) || (revents.is_empty() && !anyyet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_rule() {
        let none = PollEvents::NONE;
        let r#in = PollEvents::IN;
        assert!(must_register(r#in, none, false));
        assert!(!must_register(r#in, none, true));
        assert!(!must_register(r#in, r#in, false));
        assert!(must_register(r#in.union(PollEvents::ET), r#in, true));
    }

    #[test]
    fn event_sets() {
        let e = PollEvents::IN.union(PollEvents::RDNORM);
        assert!(e.intersects(PollEvents::IN));
        assert!(!e.intersects(PollEvents::OUT));
        assert_eq!(e.intersection(PollEvents::RDNORM), PollEvents::RDNORM);
        assert_eq!(PollEvents::from_bits(e.bits()), e);
        assert!(PollEvents::NONE.is_empty());
    }
}
