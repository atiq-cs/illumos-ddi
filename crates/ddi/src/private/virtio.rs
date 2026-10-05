//! The virtio framework, `misc/virtio`, for drivers of virtio devices.
//!
//! illumos drives every virtio device through one framework module
//! (`uts/common/io/virtio`), which negotiates features, sets up the
//! virtqueues and their interrupts, builds descriptor chains and allocates
//! DMA memory. It has no manual page; this module wraps the bindings of the
//! private crate `illumos-kernel-private-virtio-sys`, checked against
//! illumos `cda5b9a49f` only, and exists only with the `ddi` feature
//! `unstable-gate-cda5b9a49f-virtio`.
//!
//! # The phases are types
//!
//! The framework has an initialisation protocol with `VERIFY`s behind it.
//! Each phase is a type that offers only what is allowed in it, and moving
//! to the next phase consumes the previous one:
//!
//! 1. [`VirtioSetup::init`] in `attach(9E)`, against the driver's
//!    [`OwnNode`] (the framework maps registers, allocates DMA handles and
//!    interrupts against the node it is given). The device's features and
//!    configuration can be read.
//! 2. [`VirtioSetup::negotiate`] gives a [`VirtioNegotiated`]: queues are
//!    allocated ([`VirtioNegotiated::alloc_queue`]) and the configuration may be
//!    written. Queues cannot be allocated in any other phase (the framework
//!    refuses them after `virtio_init_complete`).
//! 3. [`VirtioNegotiated::complete`] calls `virtio_init_complete`, exactly
//!    once, builds the driver's state with the interrupt priority (which
//!    `virtio_intr_pri` only has once interrupts were added, a `VERIFY`),
//!    enables the interrupts and gives the running [`Virtio`]. Chains are
//!    submitted and polled only here.
//!
//! The configuration change handler cannot be registered late (a `VERIFY`
//! in `virtio_register_cfgchange_handler`): it is registered by
//! [`VirtioNegotiated::complete`] if [`VirtioHandler::CONFIG_CHANGE`] says
//! so, before the interrupts are added.
//!
//! # Completions run in thread context
//!
//! The framework calls a queue's handler as a hardware interrupt handler.
//! Here that handler only records which queue fired and dispatches the
//! device's own task queue, which calls [`VirtioHandler::queue_work`] (and
//! [`VirtioHandler::config_changed`]) with the [`Sleepable`] token. A
//! driver therefore polls its queues, signals its waiters and frees its
//! buffers in thread context, as Linux drivers do from a work item, and
//! needs no lock at interrupt priority. When the dispatch fails for lack of
//! memory the queue stays marked, and [`VirtioDev::process`] (which a
//! driver may call from any thread, say before it waits) or the next
//! interrupt handles it.
//!
//! A queue must be polled until [`Queue::poll`] returns `None`. On gates
//! after `cda5b9a49f` this is also what keeps interrupts coming: since
//! `433e6bede6` (in illumos `7e802e88a3`) the framework negotiates
//! `VIRTIO_F_RING_EVENT_IDX` whenever the device offers it, one interrupt
//! then stands for every chain returned since the queue was last seen
//! empty, and the device interrupts again only after a poll has found the
//! queue empty. So on such a kernel a failed dispatch is followed by no
//! further interrupt for that queue until something polls it:
//! [`VirtioDev::process`] (or a direct poll) must run before a driver
//! waits for a completion, rather than the next interrupt.
//!
//! # Chains own their data
//!
//! [`Queue::submit`] takes the driver's request, a [`ChainData`] (a
//! [`KBox`], or a driver's own counted pointer), and a closure that
//! describes the request's buffers. The closure can only name
//! [`VirtioDma`] memory it reaches through the request itself (or memory
//! that lives for ever), so the memory stays allocated while the device
//! uses it: the queue owns the request until [`Queue::poll`] hands it back.
//! A chain is never submitted empty (the framework would key its tree of
//! chains in flight on an unset descriptor), never submitted twice and never
//! freed while in flight, because the chain is not a value the driver ever
//! holds.
//!
//! # Teardown
//!
//! Dropping the [`Virtio`] (in `detach(9E)`) disables the interrupts, waits
//! for the task queue, shuts the device down (which stops its use of every
//! DMA buffer), takes back and drops every request still in flight with
//! `virtio_queue_evacuate` (the framework `VERIFY`s that no chain is in
//! flight when it frees a queue, and panics if `virtio_queue_evacuate` runs
//! without a shutdown), drops the driver's state and only then calls
//! `virtio_fini`. A drop in interrupt context would have to wait, so it is
//! refused: everything is leaked with a warning.
//!
//! # What stays unchecked
//!
//! * The device-specific configuration is read with offsets the driver
//!   gives; the framework does not know the size of the region, and reading
//!   past the mapping faults. The size comes from [`VirtioConfig`], an
//!   `unsafe` trait whose implementation promises that every device the
//!   driver binds to has that much configuration; offsets beyond it are
//!   refused with [`VirtioError::Range`].
//! * [`Chain::raw`] appends a bus address that the caller vouches for.
//! * A [`VirtioDma`] is not tied to the attach it was allocated in; one
//!   kept past detach frees a DMA handle of a detached node when dropped
//!   (the leak-class limit of `OwnNode`, `docs/DESIGN.md` section 5.12).
//! * At `cda5b9a49f`, `virtio_queue_alloc` returns with the framework's
//!   mutex held when the device reports an invalid notification offset
//!   (fixed upstream by `f575c89ce7`); the next call into the framework on
//!   the same device then panics or hangs. Only a broken device does that.

use core::ffi::{CStr, c_void};
use core::marker::PhantomData;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::num::NonZeroU32;
use core::ops::Deref;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use illumos_kernel_private_virtio_sys::virtio as v;

use crate::context::Sleepable;
use crate::device::OwnNode;
use crate::dma::{DmaAttr, DmaCookie};
use crate::error::Errno;
use crate::intr::{Claimed, IntrKind, IntrPriority};
use crate::kmem::KBox;
use crate::sys;
use crate::taskq::TaskQueue;

/// The most queues one device may have here. virtio-gpu has two, vioif
/// without multi-queue three.
pub const MAX_QUEUES: usize = 16;

/// The pending bit of the configuration change handler.
const CONFIG_BIT: u32 = 1 << 31;

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtioError {
    /// The node is not the driver's own attached node (the guard of
    /// [`OwnNode`]).
    NotOwnNode,
    /// `virtio_init` refused the device (the reason is on the console).
    Init,
    /// The device refused the features.
    Features,
    /// The queue does not exist on the device, was allocated already, or
    /// the device's notification offset is invalid.
    Queue,
    /// More than [`MAX_QUEUES`] queues.
    TooManyQueues,
    /// The interrupts could not be allocated, added or enabled.
    Interrupts,
    /// The interrupts are high-level (at or above
    /// `ddi_intr_get_hilevel_pri(9F)`), where the handler may not dispatch
    /// a task queue. The value is the raw priority; it is no
    /// [`IntrPriority`], which is never high-level.
    HighLevel(u32),
    /// Memory was short (a `KM_NOSLEEP` allocation, or DMA resources).
    NoMemory,
    /// The chain has no room for another descriptor (the queue's
    /// `max_segs`), or the queue has no free descriptor.
    ChainFull,
    /// A chain without descriptors.
    EmptyChain,
    /// An offset or length outside a buffer or the configuration, or a
    /// misaligned configuration access.
    Range,
    /// The device is being torn down.
    ShutDown,
    /// The task queue could not be created.
    TaskQueue,
}

impl VirtioError {
    /// The errno a driver's ioctl reports for the error.
    pub fn errno(self) -> Errno {
        match self {
            VirtioError::NoMemory | VirtioError::ChainFull => Errno::ENOMEM,
            VirtioError::Range | VirtioError::EmptyChain => Errno::EINVAL,
            VirtioError::NotOwnNode | VirtioError::ShutDown => Errno::ENXIO,
            _ => Errno::EIO,
        }
    }
}

impl From<VirtioError> for Errno {
    fn from(e: VirtioError) -> Errno {
        e.errno()
    }
}

impl From<VirtioError> for crate::error::DdiError {
    fn from(_: VirtioError) -> crate::error::DdiError {
        crate::error::DdiError
    }
}

/// A set of feature bits (virtio 1.2 section 2.2 and the device type's
/// section).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Features(pub u64);

impl Features {
    /// Whether bit `bit` is set.
    pub const fn has(self, bit: u32) -> bool {
        bit < 64 && self.0 & (1 << bit) != 0
    }
    /// The feature bit `bit` alone.
    pub const fn bit(bit: u32) -> Features {
        Features(1 << bit)
    }
    /// Both sets.
    pub const fn union(self, other: Features) -> Features {
        Features(self.0 | other.0)
    }
}

/// The size of the device-specific configuration of the driver's device
/// type.
///
/// # Safety
/// Every device the driver binds to must have a device-specific
/// configuration region of at least [`VirtioConfig::SIZE`] bytes: the
/// structure the virtio specification defines for the device type (for
/// virtio-gpu, `struct virtio_gpu_config`, 16 bytes), and no more than the
/// part every device version has. The framework reads the mapped region at
/// the offsets it is given and faults beyond it.
pub unsafe trait VirtioConfig {
    /// The size in bytes.
    const SIZE: usize;
}

/// The driver's state, which the framework's handlers reach.
pub trait VirtioHandler: Send + Sync + Sized + 'static {
    /// The configuration layout of the device type.
    type Config: VirtioConfig;
    /// Whether to register a configuration change handler; if so,
    /// [`VirtioHandler::config_changed`] is called when the device
    /// signals a change.
    const CONFIG_CHANGE: bool = false;

    /// Called on the device's task queue, in thread context, after the
    /// device signalled queue `index` (the index given to
    /// [`VirtioNegotiated::alloc_queue`]). Several calls may run at the same time
    /// (the task queue and [`VirtioDev::process`]), each for a signal
    /// recorded once.
    fn queue_work(&self, dev: &VirtioDev<Self>, index: u16, ctx: &Sleepable);

    /// Called on the device's task queue after a configuration change.
    fn config_changed(&self, dev: &VirtioDev<Self>, ctx: &Sleepable) {
        let _ = (dev, ctx);
    }
}

/// The allocation flag for a context: `KM_SLEEP` with the token,
/// `KM_NOSLEEP` without. The framework panics for any other value.
fn kmflags(ctx: Option<&Sleepable>) -> sys::c_int {
    if ctx.is_some() { sys::KM_SLEEP } else { sys::KM_NOSLEEP }
}

fn truth(b: sys::boolean_t) -> bool {
    b != 0
}

fn boolean(b: bool) -> sys::boolean_t {
    sys::boolean_t::from(b)
}

/// Whether the caller runs in interrupt context.
fn in_interrupt() -> bool {
    // SAFETY: servicing_interrupt may be called from any context.
    unsafe { illumos_kernel_private_sys::disp::servicing_interrupt() != 0 }
}

// --- configuration ------------------------------------------------------------------

/// Checks a configuration access of `width` bytes at `off` against a region
/// of `size` bytes: inside it and naturally aligned.
fn config_access_ok(off: usize, width: usize, size: usize) -> bool {
    off.checked_add(width).is_some_and(|end| end <= size) && off.is_multiple_of(width)
}

/// The device-specific configuration, read-only.
pub struct Config<'a, C: VirtioConfig> {
    raw: NonNull<v::virtio_t>,
    _p: PhantomData<(&'a (), C)>,
}

impl<C: VirtioConfig> Config<'_, C> {
    fn check(&self, off: usize, width: usize) -> Result<sys::uintptr_t, VirtioError> {
        if config_access_ok(off, width, C::SIZE) { Ok(off) } else { Err(VirtioError::Range) }
    }
    /// The configuration generation (0 on the legacy interface); read it
    /// before and after reading several fields to detect a change.
    pub fn generation(&self) -> u8 {
        // SAFETY: a live framework object.
        unsafe { v::virtio_dev_getgen(self.raw.as_ptr()) }
    }
    /// Reads the byte at `off`.
    pub fn get8(&self, off: usize) -> Result<u8, VirtioError> {
        let o = self.check(off, 1)?;
        // SAFETY: inside the region VirtioConfig vouches for.
        Ok(unsafe { v::virtio_dev_get8(self.raw.as_ptr(), o) })
    }
    /// Reads the 16-bit value at `off`.
    pub fn get16(&self, off: usize) -> Result<u16, VirtioError> {
        let o = self.check(off, 2)?;
        // SAFETY: as above.
        Ok(unsafe { v::virtio_dev_get16(self.raw.as_ptr(), o) })
    }
    /// Reads the 32-bit value at `off`.
    pub fn get32(&self, off: usize) -> Result<u32, VirtioError> {
        let o = self.check(off, 4)?;
        // SAFETY: as above.
        Ok(unsafe { v::virtio_dev_get32(self.raw.as_ptr(), o) })
    }
    /// Reads the 64-bit value at `off`.
    pub fn get64(&self, off: usize) -> Result<u64, VirtioError> {
        let o = self.check(off, 8)?;
        // SAFETY: as above.
        Ok(unsafe { v::virtio_dev_get64(self.raw.as_ptr(), o) })
    }
}

/// The device-specific configuration, writable (after feature
/// negotiation, as the specification requires).
pub struct ConfigMut<'a, C: VirtioConfig> {
    ro: Config<'a, C>,
}

impl<'a, C: VirtioConfig> Deref for ConfigMut<'a, C> {
    type Target = Config<'a, C>;
    fn deref(&self) -> &Config<'a, C> {
        &self.ro
    }
}

impl<C: VirtioConfig> ConfigMut<'_, C> {
    /// Writes the byte at `off`.
    pub fn put8(&self, off: usize, value: u8) -> Result<(), VirtioError> {
        let o = self.ro.check(off, 1)?;
        // SAFETY: inside the region VirtioConfig vouches for.
        unsafe { v::virtio_dev_put8(self.ro.raw.as_ptr(), o, value) };
        Ok(())
    }
    /// Writes the 16-bit value at `off`.
    pub fn put16(&self, off: usize, value: u16) -> Result<(), VirtioError> {
        let o = self.ro.check(off, 2)?;
        // SAFETY: as above.
        unsafe { v::virtio_dev_put16(self.ro.raw.as_ptr(), o, value) };
        Ok(())
    }
    /// Writes the 32-bit value at `off`.
    pub fn put32(&self, off: usize, value: u32) -> Result<(), VirtioError> {
        let o = self.ro.check(off, 4)?;
        // SAFETY: as above.
        unsafe { v::virtio_dev_put32(self.ro.raw.as_ptr(), o, value) };
        Ok(())
    }
}

// --- DMA memory -------------------------------------------------------------------------

/// Checks that `len` bytes at `off` lie inside a buffer of `size` bytes.
fn range_ok(off: usize, len: usize, size: usize) -> bool {
    off.checked_add(len).is_some_and(|end| end <= size)
}

/// Zeroed DMA memory from `virtio_dma_alloc`, bound for the device, freed
/// with `virtio_dma_free` when dropped (which any context may do: it
/// unbinds and frees with `ddi_dma_unbind_handle(9F)`,
/// `ddi_dma_mem_free(9F)` and `ddi_dma_free_handle(9F)`).
///
/// The memory is shared with the device, so the type hands out no
/// references into it: [`VirtioDma::write`] and [`VirtioDma::read`] copy,
/// with bounds checks (the framework's `virtio_dma_va` `VERIFY`s its
/// offset).
pub struct VirtioDma {
    raw: NonNull<v::virtio_dma_t>,
    va: NonNull<u8>,
    size: usize,
}

// SAFETY: the framework object has no thread affinity; the memory is only
// accessed through raw copies.
unsafe impl Send for VirtioDma {}
// SAFETY: as above; `&VirtioDma` only copies and reads fixed fields.
unsafe impl Sync for VirtioDma {}

/// A phase of the device that can allocate DMA memory (every phase).
pub trait DmaSource: sealed::Sealed {
    /// The framework object.
    #[doc(hidden)]
    fn raw_virtio(&self) -> NonNull<v::virtio_t>;
}

mod sealed {
    pub trait Sealed {}
}

impl VirtioDma {
    /// Allocates `size` bytes (not 0) of zeroed DMA memory for the device of
    /// `src`, bound for both directions, consistent (or streaming with
    /// `streaming`), with the attributes `attr`. `KM_SLEEP` with the token,
    /// `KM_NOSLEEP` without.
    pub fn alloc(
        src: &impl DmaSource,
        size: usize,
        attr: &DmaAttr,
        streaming: bool,
        ctx: Option<&Sleepable>,
    ) -> Result<VirtioDma, VirtioError> {
        if size == 0 {
            return Err(VirtioError::Range);
        }
        let mode = if streaming { sys::DDI_DMA_STREAMING } else { sys::DDI_DMA_CONSISTENT };
        // SAFETY: a live framework object; the attributes are copied by
        // ddi_dma_alloc_handle; the flags are valid DMA and kmem flags.
        let raw = unsafe {
            v::virtio_dma_alloc(
                src.raw_virtio().as_ptr(),
                size,
                attr.as_raw(),
                (sys::DDI_DMA_RDWR | mode) as sys::c_int,
                kmflags(ctx),
            )
        };
        let raw = NonNull::new(raw).ok_or(VirtioError::NoMemory)?;
        // SAFETY: offset 0 is below the non-zero size.
        let va = unsafe { v::virtio_dma_va(raw.as_ptr(), 0) } as *mut u8;
        let Some(va) = NonNull::new(va) else {
            // SAFETY: allocated above, freed once.
            unsafe { v::virtio_dma_free(raw.as_ptr()) };
            return Err(VirtioError::NoMemory);
        };
        Ok(VirtioDma { raw, va, size })
    }

    /// The size in bytes.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The kernel address of the memory, for a driver's own protocol with
    /// the device. Accesses through it race with the device while the
    /// memory is in flight.
    pub fn as_ptr(&self) -> NonNull<u8> {
        self.va
    }

    /// The DMA cookies: bus addresses and lengths, in order.
    pub fn cookies(&self) -> impl ExactSizeIterator<Item = DmaCookie> + '_ {
        // SAFETY: a live, bound allocation.
        let n = unsafe { v::virtio_dma_ncookies(self.raw.as_ptr()) };
        (0..n).map(move |i| DmaCookie {
            // SAFETY: `i` is below the cookie count, which the framework
            // VERIFYs.
            address: unsafe { v::virtio_dma_cookie_pa(self.raw.as_ptr(), i) },
            // SAFETY: as above.
            size: unsafe { v::virtio_dma_cookie_size(self.raw.as_ptr(), i) },
        })
    }

    /// Copies `data` into the memory at `off`.
    pub fn write(&self, off: usize, data: &[u8]) -> Result<(), VirtioError> {
        if !range_ok(off, data.len(), self.size) {
            return Err(VirtioError::Range);
        }
        // SAFETY: inside the allocation (checked); the source is a Rust
        // slice that cannot overlap DMA memory this type never lends out.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.va.as_ptr().add(off), data.len()) };
        Ok(())
    }

    /// Fills `len` bytes at `off` with zeros.
    pub fn zero(&self, off: usize, len: usize) -> Result<(), VirtioError> {
        if !range_ok(off, len, self.size) {
            return Err(VirtioError::Range);
        }
        // SAFETY: inside the allocation (checked).
        unsafe { core::ptr::write_bytes(self.va.as_ptr().add(off), 0, len) };
        Ok(())
    }

    /// Copies the memory at `off` into `out`.
    pub fn read(&self, off: usize, out: &mut [u8]) -> Result<(), VirtioError> {
        if !range_ok(off, out.len(), self.size) {
            return Err(VirtioError::Range);
        }
        // SAFETY: as in `write`.
        unsafe { core::ptr::copy_nonoverlapping(self.va.as_ptr().add(off), out.as_mut_ptr(), out.len()) };
        Ok(())
    }

    /// Makes the driver's writes visible to the device
    /// (`DDI_DMA_SYNC_FORDEV`).
    pub fn sync_for_device(&self) {
        // SAFETY: a live, bound allocation; a whole-binding sync of a bound
        // handle cannot fail, which the framework VERIFYs.
        unsafe { v::virtio_dma_sync(self.raw.as_ptr(), sys::DDI_DMA_SYNC_FORDEV as sys::c_int) }
    }

    /// Makes the device's writes visible to the driver
    /// (`DDI_DMA_SYNC_FORKERNEL`), after a chain came back.
    pub fn sync_for_kernel(&self) {
        // SAFETY: as above.
        unsafe { v::virtio_dma_sync(self.raw.as_ptr(), sys::DDI_DMA_SYNC_FORKERNEL as sys::c_int) }
    }
}

impl Drop for VirtioDma {
    fn drop(&mut self) {
        // SAFETY: allocated by virtio_dma_alloc, freed once. The device no
        // longer uses it: every chain naming it was completed or evacuated
        // (it is owned by the chain's data while in flight).
        unsafe { v::virtio_dma_free(self.raw.as_ptr()) }
    }
}

// --- chains -----------------------------------------------------------------------

/// Who writes a descriptor's buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// The device reads it (a request).
    DeviceReads,
    /// The device writes it (a response).
    DeviceWrites,
}

impl Direction {
    fn raw(self) -> v::virtio_direction_t {
        match self {
            Direction::DeviceReads => v::VIRTIO_DIR_DEVICE_READS,
            Direction::DeviceWrites => v::VIRTIO_DIR_DEVICE_WRITES,
        }
    }
}

/// The pieces of `len` bytes at `off` of a buffer with the given DMA
/// cookies, as (bus address, length) pairs.
fn cookie_pieces(
    cookies: impl Iterator<Item = DmaCookie>,
    off: usize,
    len: usize,
) -> impl Iterator<Item = (u64, usize)> {
    let end = off.saturating_add(len);
    let mut base = 0usize;
    cookies.filter_map(move |c| {
        let (start, stop) = (base, base.saturating_add(c.size));
        base = stop;
        let (lo, hi) = (start.max(off), stop.min(end));
        (lo < hi).then(|| (c.address + (lo - start) as u64, hi - lo))
    })
}

/// A descriptor chain being built for [`Queue::submit`]. Buffers must stay
/// allocated until the device returns the chain; the lifetime `'a` is that
/// of the request, which the queue owns until then.
pub struct Chain<'a> {
    vic: NonNull<v::virtio_chain_t>,
    n: u32,
    _p: PhantomData<&'a ()>,
}

impl<'a> Chain<'a> {
    /// Appends `len` bytes (not 0) at `off` of `buf`, one descriptor per
    /// DMA cookie the range touches, and syncs the buffer for the device.
    pub fn dma(&mut self, buf: &'a VirtioDma, off: usize, len: usize, dir: Direction) -> Result<(), VirtioError> {
        if len == 0 || !range_ok(off, len, buf.size()) {
            return Err(VirtioError::Range);
        }
        buf.sync_for_device();
        for (pa, n) in cookie_pieces(buf.cookies(), off, len) {
            // SAFETY: the piece lies inside `buf`, which outlives the chain
            // in flight (lifetime `'a`, the request's).
            unsafe { self.raw(pa, n, dir)? };
        }
        Ok(())
    }

    /// Appends a descriptor for `len` bytes at bus address `pa`.
    ///
    /// # Safety
    /// The memory must be bound for DMA to this device and stay so, and
    /// allocated, until the chain comes back from the device (it is polled
    /// or evacuated), and a device-writable buffer must not be memory the
    /// kernel relies on.
    pub unsafe fn raw(&mut self, pa: u64, len: usize, dir: Direction) -> Result<(), VirtioError> {
        // SAFETY: a chain that is not in flight; the direction is valid.
        let r = unsafe { v::virtio_chain_append(self.vic.as_ptr(), pa, len, dir.raw()) };
        if r != sys::DDI_SUCCESS {
            return Err(VirtioError::ChainFull);
        }
        self.n += 1;
        Ok(())
    }

    /// The number of descriptors appended.
    pub fn len(&self) -> u32 {
        self.n
    }

    /// Whether no descriptor was appended.
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
}

/// A request that a queue owns while its chain is in flight: a pointer
/// type whose target stays allocated for as long as the value exists.
///
/// # Safety
/// `into_raw` and `from_raw` must round-trip the value, and memory reached
/// through `Deref` from the value must stay allocated, and not move, until
/// the value is dropped: [`Queue::submit`] lets the chain name DMA memory
/// reached that way.
pub unsafe trait ChainData: Deref + Send + Sized + 'static {
    /// Gives up the value as a pointer.
    fn into_raw(this: Self) -> NonNull<c_void>;
    /// Takes back a value given up with [`ChainData::into_raw`].
    ///
    /// # Safety
    /// `p` must come from `into_raw` of the same type, once.
    unsafe fn from_raw(p: NonNull<c_void>) -> Self;
}

// SAFETY: a KBox owns its value at a fixed address until dropped.
unsafe impl<T: Send + 'static> ChainData for KBox<T> {
    fn into_raw(this: Self) -> NonNull<c_void> {
        // SAFETY: into_raw never returns NULL.
        unsafe { NonNull::new_unchecked(KBox::into_raw(this).cast()) }
    }
    unsafe fn from_raw(p: NonNull<c_void>) -> Self {
        // SAFETY: the caller's contract.
        unsafe { KBox::from_raw(p.as_ptr().cast()) }
    }
}

/// A request the device has returned, with the number of bytes it reported
/// writing.
pub struct Completed<D> {
    /// The request given to [`Queue::submit`].
    pub data: D,
    /// `virtio_chain_received_length`, which some devices do not fill in
    /// reliably.
    pub written: usize,
}

// --- the device ------------------------------------------------------------------

/// One queue's record: the framework's queue, the argument its interrupt
/// handler gets, and how to drop a request left in flight.
struct Slot {
    viq: *mut v::virtio_queue_t,
    index: u16,
    bit: u32,
    /// The device, type-erased (`*const VirtioDev<S>`).
    owner: *const c_void,
    /// Drops every request still in flight after the shutdown.
    evacuate: Option<unsafe fn(*mut v::virtio_queue_t)>,
}

impl Slot {
    const EMPTY: Slot = Slot { viq: core::ptr::null_mut(), index: 0, bit: 0, owner: core::ptr::null(), evacuate: None };
}

/// A queue, found through its [`QueueId`] ([`VirtioDev::queue`]).
#[repr(transparent)]
pub struct Queue<D: ChainData> {
    slot: Slot,
    _d: PhantomData<fn(D) -> D>,
}

/// The name of a queue of one device with requests of type `D`, returned
/// by [`VirtioNegotiated::alloc_queue`]; `Copy`, for the driver's state.
pub struct QueueId<D> {
    owner: *const c_void,
    slot: usize,
    _d: PhantomData<fn(D) -> D>,
}

impl<D> Clone for QueueId<D> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<D> Copy for QueueId<D> {}
// SAFETY: an identifier; the pointer is only compared.
unsafe impl<D> Send for QueueId<D> {}
// SAFETY: as above.
unsafe impl<D> Sync for QueueId<D> {}

impl<D: ChainData> Queue<D> {
    fn viq(&self) -> *mut v::virtio_queue_t {
        self.slot.viq
    }

    fn dev_stopping(&self) -> bool {
        // SAFETY: the owner outlives every reference to its queues, which
        // borrow it; `stopping` is the first field of every VirtioDev
        // (repr(C)), whatever its handler type.
        unsafe { (*(self.slot.owner as *const DevHead)).stopping.load(Ordering::Acquire) }
    }

    /// The queue index.
    pub fn index(&self) -> u16 {
        self.slot.index
    }

    /// The number of descriptors of the queue.
    pub fn size(&self) -> u32 {
        // SAFETY: a live queue.
        unsafe { v::virtio_queue_size(self.viq()) }
    }

    /// The number of chains in flight.
    pub fn in_flight(&self) -> u32 {
        // SAFETY: a live queue.
        unsafe { v::virtio_queue_nactive(self.viq()) }
    }

    /// Submits the request `data` with the buffers `build` appends, and
    /// notifies the device unless `flush` is false ([`Queue::flush`] does
    /// later). The chain is allocated with `KM_SLEEP` given the token,
    /// `KM_NOSLEEP` otherwise. On failure the request is handed back.
    ///
    /// `build` can only append memory it reaches through the request (or
    /// memory that is never freed), which the queue keeps alive:
    ///
    /// ```compile_fail,E0597
    /// use ddi::private::virtio::{Direction, Queue, VirtioDma};
    /// fn submit(q: &Queue<ddi::KBox<u32>>, req: ddi::KBox<u32>, other: VirtioDma) {
    ///     let _ = q.submit(req, None, true, |_, c| c.dma(&other, 0, 4, Direction::DeviceReads));
    /// }
    /// ```
    ///
    /// A request that owns its buffer can name it:
    ///
    /// ```no_run
    /// use ddi::private::virtio::{Direction, Queue, VirtioDma};
    /// fn submit(q: &Queue<ddi::KBox<VirtioDma>>, req: ddi::KBox<VirtioDma>) {
    ///     let _ = q.submit(req, None, true, |buf, c| c.dma(buf, 0, 4, Direction::DeviceReads));
    /// }
    /// ```
    pub fn submit<F>(&self, data: D, ctx: Option<&Sleepable>, flush: bool, build: F) -> Result<(), (D, VirtioError)>
    where
        F: for<'a> FnOnce(&'a D::Target, &mut Chain<'a>) -> Result<(), VirtioError>,
    {
        if self.dev_stopping() {
            return Err((data, VirtioError::ShutDown));
        }
        // SAFETY: a live queue; the flag is KM_SLEEP only with the token.
        let vic = unsafe { v::virtio_chain_alloc(self.viq(), kmflags(ctx)) };
        let Some(vic) = NonNull::new(vic) else { return Err((data, VirtioError::NoMemory)) };
        let mut chain = Chain { vic, n: 0, _p: PhantomData };
        let r = build(&*data, &mut chain)
            .and_then(|()| if chain.is_empty() { Err(VirtioError::EmptyChain) } else { Ok(()) });
        if let Err(e) = r {
            // SAFETY: the chain never went in flight.
            unsafe { v::virtio_chain_free(vic.as_ptr()) };
            return Err((data, e));
        }
        let p = D::into_raw(data);
        // SAFETY: a chain with at least one descriptor that is not in
        // flight; the queue owns it and the request from here until poll or
        // evacuate hands them back.
        unsafe {
            v::virtio_chain_data_set(vic.as_ptr(), p.as_ptr());
            v::virtio_chain_submit(vic.as_ptr(), boolean(flush));
        }
        Ok(())
    }

    /// Makes chains submitted without `flush` visible to the device.
    pub fn flush(&self) {
        // SAFETY: a live queue.
        unsafe { v::virtio_queue_flush(self.viq()) }
    }

    /// The next request the device has completed.
    ///
    /// Call it until it returns `None`: with the ring event index (gates
    /// since `433e6bede6`) the device interrupts again only after a poll
    /// found the queue empty.
    pub fn poll(&self) -> Option<Completed<D>> {
        // SAFETY: a live queue; the framework locks it.
        let vic = NonNull::new(unsafe { v::virtio_queue_poll(self.viq()) })?;
        // SAFETY: a completed chain, now ours again.
        let (p, written) = unsafe {
            let p = v::virtio_chain_data(vic.as_ptr());
            let n = v::virtio_chain_received_length(vic.as_ptr());
            v::virtio_chain_free(vic.as_ptr());
            (p, n)
        };
        let p = NonNull::new(p)?;
        // SAFETY: every submitted chain carries a request of this queue's
        // type, set in submit.
        Some(Completed { data: unsafe { D::from_raw(p) }, written })
    }

    /// Asks the device not to interrupt for this queue (advisory), or to
    /// again.
    pub fn set_interrupts(&self, on: bool) {
        // SAFETY: a live queue.
        unsafe { v::virtio_queue_no_interrupt(self.viq(), boolean(!on)) }
    }
}

/// Whether queue index `index` is not among `used`.
fn queue_index_free(mut used: impl Iterator<Item = u16>, index: u16) -> bool {
    !used.any(|u| u == index)
}

/// Drops the requests of the chains in flight on `viq` after a shutdown.
///
/// # Safety
/// `viq` must be a queue of a device that was shut down, whose chains
/// carry requests of type `D`.
unsafe fn evacuate<D: ChainData>(viq: *mut v::virtio_queue_t) {
    // SAFETY: the caller's contract: virtio_shutdown ran.
    while let Some(vic) = NonNull::new(unsafe { v::virtio_queue_evacuate(viq) }) {
        // SAFETY: an evacuated chain is the driver's again.
        let p = unsafe { v::virtio_chain_data(vic.as_ptr()) };
        // SAFETY: as above.
        unsafe { v::virtio_chain_free(vic.as_ptr()) };
        if let Some(p) = NonNull::new(p) {
            // SAFETY: set in submit from a request of type D.
            drop(unsafe { D::from_raw(p) });
        }
    }
}

/// The queues (and the configuration handler) a device signalled that no
/// run has handled yet, and whether a task queue run is scheduled. The
/// interrupt handler marks, a run takes; the rule that no signal is lost
/// is that a run clears `scheduled` before it takes the bits, so a mark
/// that finds a run scheduled is seen by that run or schedules the next.
struct Pending {
    bits: AtomicU32,
    scheduled: AtomicBool,
}

impl Pending {
    const fn new() -> Pending {
        Pending { bits: AtomicU32::new(0), scheduled: AtomicBool::new(false) }
    }
    /// Records `bits`; true if the caller must schedule a run.
    fn mark(&self, bits: u32) -> bool {
        self.bits.fetch_or(bits, Ordering::AcqRel);
        !self.scheduled.swap(true, Ordering::AcqRel)
    }
    /// Marks without scheduling (before the device runs, or while it
    /// stops); a later mark or [`VirtioDev::process`] handles the bits.
    fn record(&self, bits: u32) {
        self.bits.fetch_or(bits, Ordering::AcqRel);
    }
    /// A scheduled run starts, or its dispatch failed.
    fn unschedule(&self) {
        self.scheduled.store(false, Ordering::Release);
    }
    /// Takes every recorded bit.
    fn take(&self) -> u32 {
        self.bits.swap(0, Ordering::AcqRel)
    }
    /// Whether bits are recorded.
    fn any(&self) -> bool {
        self.bits.load(Ordering::Acquire) != 0
    }
}

/// The prefix every [`VirtioDev`] shares, whatever its handler type, so
/// that a [`Queue`] can check it.
#[repr(C)]
struct DevHead {
    stopping: AtomicBool,
}

/// The device: the framework object, the queues and the driver's state,
/// at a fixed address for the interrupt handlers. A [`Virtio`] owns it and
/// dereferences to it; the handlers of [`VirtioHandler`] get it.
#[repr(C)]
pub struct VirtioDev<S: VirtioHandler> {
    head: DevHead,
    raw: NonNull<v::virtio_t>,
    /// Set when the state is written and the device runs.
    ready: AtomicBool,
    /// Queues (and the configuration handler) signalled but not handled.
    pending: Pending,
    slots: [Slot; MAX_QUEUES],
    nslots: usize,
    features: Features,
    modern: bool,
    priority: Option<IntrPriority>,
    taskq: ManuallyDrop<TaskQueue>,
    state: MaybeUninit<S>,
}

// SAFETY: the framework object and queues are used from any thread (the
// framework locks them); the state is Send + Sync by the trait bound.
unsafe impl<S: VirtioHandler> Send for VirtioDev<S> {}
// SAFETY: as above.
unsafe impl<S: VirtioHandler> Sync for VirtioDev<S> {}

impl<S: VirtioHandler> sealed::Sealed for VirtioDev<S> {}
impl<S: VirtioHandler> DmaSource for VirtioDev<S> {
    fn raw_virtio(&self) -> NonNull<v::virtio_t> {
        self.raw
    }
}

/// A pointer to a device for the task queue closure.
struct DevPtr<S: VirtioHandler>(*const VirtioDev<S>);
// SAFETY: the device is Sync; the task queue finishes before it is freed.
unsafe impl<S: VirtioHandler> Send for DevPtr<S> {}

impl<S: VirtioHandler> VirtioDev<S> {
    /// The driver's state.
    pub fn state(&self) -> &S {
        // SAFETY: a VirtioDev is only reachable through a Virtio (which
        // exists once the state is written and until it is dropped) and
        // through the handlers, which run only while `ready` is set; the
        // state's own constructor gets an [`InitView`] instead.
        unsafe { self.state.assume_init_ref() }
    }

    /// The queue named by `id`, or `None` if `id` belongs to another
    /// device.
    pub fn queue<D: ChainData>(&self, id: QueueId<D>) -> Option<&Queue<D>> {
        self.queue_in(id)
    }

    fn queue_in<D: ChainData>(&self, id: QueueId<D>) -> Option<&Queue<D>> {
        if id.owner != self as *const Self as *const c_void || id.slot >= self.nslots {
            return None;
        }
        let slot = self.slots.get(id.slot)?;
        // SAFETY: Queue<D> is a transparent Slot, and the slot was
        // allocated for requests of type D (the id was made for it).
        Some(unsafe { &*(slot as *const Slot as *const Queue<D>) })
    }

    /// The negotiated features.
    pub fn features(&self) -> Features {
        self.features
    }

    /// Whether the device is driven through the modern interface.
    pub fn is_modern(&self) -> bool {
        self.modern
    }

    /// The interrupt priority, for locks that the driver takes in a
    /// handler of its own; `None` without interrupts.
    pub fn priority(&self) -> Option<IntrPriority> {
        self.priority
    }

    /// The device-specific configuration.
    pub fn config(&self) -> ConfigMut<'_, S::Config> {
        ConfigMut { ro: Config { raw: self.raw, _p: PhantomData } }
    }

    /// Handles every queue and configuration change the device signalled
    /// that no one has handled yet, on the calling thread. The task queue
    /// does this after each interrupt; a driver calls it when it cannot
    /// wait for that, say while waiting for a completion.
    pub fn process(&self, ctx: &Sleepable) {
        if !self.ready.load(Ordering::Acquire) {
            return;
        }
        loop {
            let bits = self.pending.take();
            if bits == 0 {
                break;
            }
            for slot in self.slots.iter().take(self.nslots) {
                if bits & slot.bit != 0 {
                    self.state().queue_work(self, slot.index, ctx);
                }
            }
            if bits & CONFIG_BIT != 0 {
                self.state().config_changed(self, ctx);
            }
        }
    }

    /// Marks `bits` pending and dispatches the task queue unless a run is
    /// already scheduled. Any context.
    fn signal(&self, bits: u32) {
        if self.head.stopping.load(Ordering::Acquire) || !self.ready.load(Ordering::Acquire) {
            self.pending.record(bits);
            return;
        }
        if !self.pending.mark(bits) {
            return;
        }
        let me = DevPtr(self as *const Self);
        let task = move |ctx: &Sleepable| {
            let me = me;
            // SAFETY: the device waits for its task queue before it is
            // torn down (Drop for Virtio).
            let dev = unsafe { &*me.0 };
            dev.pending.unschedule();
            dev.process(ctx);
        };
        if self.taskq.try_dispatch(task).is_err() {
            // No memory now; the bits stay pending for the next interrupt
            // or VirtioDev::process.
            self.pending.unschedule();
        }
    }

    /// Resets the device without locking, for `quiesce(9E)`; the device
    /// then uses none of its memory.
    pub fn quiesce(&self) {
        // SAFETY: a live framework object; quiesce context.
        unsafe { v::virtio_quiesce(self.raw.as_ptr()) };
    }
}

/// The hardware interrupt handler of every queue: records the queue and
/// dispatches the task queue.
///
/// # Safety
/// `arg1` must be the slot of a queue of a live `VirtioDev<S>`, as
/// registered by [`VirtioNegotiated::alloc_queue`].
unsafe extern "C" fn queue_intr<S: VirtioHandler>(arg1: sys::caddr_t, _arg2: sys::caddr_t) -> sys::uint_t {
    // SAFETY: the registered slot, which lives in the device; the device is
    // freed only after virtio_fini removed this handler.
    let slot = unsafe { &*(arg1 as *const Slot) };
    // SAFETY: as above.
    let dev = unsafe { &*(slot.owner as *const VirtioDev<S>) };
    dev.signal(slot.bit);
    // The framework calls queue handlers only when the ISR status says
    // queues were used, or on the queue's own MSI-X vector.
    Claimed::Yes.raw()
}

/// The configuration change handler.
///
/// # Safety
/// `arg1` must point to a live `VirtioDev<S>`.
unsafe extern "C" fn config_intr<S: VirtioHandler>(arg1: sys::caddr_t, _arg2: sys::caddr_t) -> sys::uint_t {
    // SAFETY: registered by complete(); freed only after virtio_fini.
    let dev = unsafe { &*(arg1 as *const VirtioDev<S>) };
    dev.signal(CONFIG_BIT);
    Claimed::Yes.raw()
}

/// Tears the framework object down after a failed initialisation.
fn fail(raw: NonNull<v::virtio_t>) {
    // SAFETY: no chain was ever submitted: queues are reachable only
    // through a running Virtio (not through VirtioNegotiated or InitView),
    // so no queue has one in flight; `failed` tells the device.
    unsafe { v::virtio_fini(raw.as_ptr(), 1) }
}

/// Phase 1: the device is found and reset; features and configuration can
/// be read.
pub struct VirtioSetup<S: VirtioHandler> {
    dev: ManuallyDrop<KBox<VirtioDev<S>>>,
}

impl<S: VirtioHandler> sealed::Sealed for VirtioSetup<S> {}
impl<S: VirtioHandler> DmaSource for VirtioSetup<S> {
    fn raw_virtio(&self) -> NonNull<v::virtio_t> {
        self.dev().raw
    }
}

impl<S: VirtioHandler> VirtioSetup<S> {
    fn dev(&self) -> &VirtioDev<S> {
        &self.dev
    }

    /// Takes the device record out of a phase that ends here.
    fn into_dev(self) -> KBox<VirtioDev<S>> {
        let mut me = ManuallyDrop::new(self);
        // SAFETY: taken once; `me` is never dropped.
        unsafe { ManuallyDrop::take(&mut me.dev) }
    }

    /// Starts the initialisation of the virtio device `node` with
    /// `virtio_init`, and creates the device's task queue. The framework
    /// maps the device's registers and later allocates DMA handles and
    /// interrupts against the node, so it must be the driver's own: a node
    /// the guard of [`OwnNode`] refuses fails with
    /// [`VirtioError::NotOwnNode`] before the kernel is called.
    ///
    /// A [`DevInfo`](crate::DevInfo) is not enough:
    ///
    /// ```compile_fail,E0308
    /// use ddi::private::virtio::{VirtioDev, VirtioConfig, VirtioHandler, VirtioSetup};
    /// struct Cfg;
    /// unsafe impl VirtioConfig for Cfg { const SIZE: usize = 16; }
    /// struct S;
    /// impl VirtioHandler for S {
    ///     type Config = Cfg;
    ///     fn queue_work(&self, _: &VirtioDev<S>, _: u16, _: &ddi::Sleepable) {}
    /// }
    /// fn init(dev: ddi::DevInfo, ctx: &ddi::Sleepable) {
    ///     let _ = VirtioSetup::<S>::init(&dev, ctx);
    /// }
    /// ```
    ///
    /// The driver's own node is:
    ///
    /// ```no_run
    /// use ddi::private::virtio::{VirtioDev, VirtioConfig, VirtioHandler, VirtioSetup};
    /// struct Cfg;
    /// unsafe impl VirtioConfig for Cfg { const SIZE: usize = 16; }
    /// struct S;
    /// impl VirtioHandler for S {
    ///     type Config = Cfg;
    ///     fn queue_work(&self, _: &VirtioDev<S>, _: u16, _: &ddi::Sleepable) {}
    /// }
    /// fn init(node: &ddi::OwnNode, ctx: &ddi::Sleepable) {
    ///     let _ = VirtioSetup::<S>::init(node, ctx);
    /// }
    /// ```
    pub fn init(node: &OwnNode, ctx: &Sleepable) -> Result<VirtioSetup<S>, VirtioError> {
        if !node.is_plausibly_own() {
            return Err(VirtioError::NotOwnNode);
        }
        let taskq = TaskQueue::new(node.dev(), c"virtio", NonZeroU32::MIN, ctx).map_err(|_| VirtioError::TaskQueue)?;
        // SAFETY: the driver's own node, in attach(9E) (the token).
        let raw = NonNull::new(unsafe { v::virtio_init(node.as_raw()) }).ok_or(VirtioError::Init)?;
        // SAFETY: a live framework object.
        let modern = truth(unsafe { v::virtio_modern(raw.as_ptr()) });
        let dev = VirtioDev {
            head: DevHead { stopping: AtomicBool::new(false) },
            raw,
            ready: AtomicBool::new(false),
            pending: Pending::new(),
            slots: [const { Slot::EMPTY }; MAX_QUEUES],
            nslots: 0,
            features: Features(0),
            modern,
            priority: None,
            taskq: ManuallyDrop::new(taskq),
            state: MaybeUninit::uninit(),
        };
        let mut dev = KBox::new(dev, ctx);
        dev.features = all_features(raw);
        Ok(VirtioSetup { dev: ManuallyDrop::new(dev) })
    }

    /// The device's features.
    pub fn device_features(&self) -> Features {
        self.dev().features
    }

    /// Whether the device is driven through the modern interface.
    pub fn is_modern(&self) -> bool {
        self.dev().modern
    }

    /// The device-specific configuration, read-only before negotiation.
    pub fn config(&self) -> Config<'_, S::Config> {
        Config { raw: self.dev().raw, _p: PhantomData }
    }

    /// Negotiates `wanted` (and indirect descriptors if `allow_indirect`;
    /// the framework adds `VIRTIO_F_VERSION_1` on the modern interface).
    /// The device keeps the features both sides have.
    pub fn negotiate(self, wanted: Features, allow_indirect: bool) -> Result<VirtioNegotiated<S>, VirtioError> {
        let mut dev = self.into_dev();
        // SAFETY: a live framework object in its initialisation phase.
        let ok = truth(unsafe { v::virtio_init_features(dev.raw.as_ptr(), wanted.0, boolean(allow_indirect)) });
        if !ok {
            fail(dev.raw);
            forget_dev(dev);
            return Err(VirtioError::Features);
        }
        dev.features = all_features(dev.raw);
        Ok(VirtioNegotiated { dev: ManuallyDrop::new(dev) })
    }
}

/// Frees a device record whose framework object is gone and whose state
/// was never written.
fn forget_dev<S: VirtioHandler>(dev: KBox<VirtioDev<S>>) {
    // The state is uninitialised (MaybeUninit drops nothing); dropping the
    // task queue waits for nothing, since no interrupt could dispatch.
    let mut dev = dev;
    // SAFETY: dropped once, here.
    unsafe { ManuallyDrop::drop(&mut dev.taskq) };
    drop(dev);
}

impl<S: VirtioHandler> Drop for VirtioSetup<S> {
    fn drop(&mut self) {
        // SAFETY: taken once, in drop; the transitions do not drop self.
        let dev = unsafe { ManuallyDrop::take(&mut self.dev) };
        fail(dev.raw);
        forget_dev(dev);
    }
}

/// Reads all 64 feature bits (`virtio_features` truncates to 32).
fn all_features(raw: NonNull<v::virtio_t>) -> Features {
    let mut f = 0u64;
    for b in 0..64 {
        // SAFETY: a live framework object.
        if truth(unsafe { v::virtio_features_present(raw.as_ptr(), 1 << b) }) {
            f |= 1 << b;
        }
    }
    Features(f)
}

/// Phase 2: the features are negotiated; queues are allocated.
pub struct VirtioNegotiated<S: VirtioHandler> {
    dev: ManuallyDrop<KBox<VirtioDev<S>>>,
}

impl<S: VirtioHandler> sealed::Sealed for VirtioNegotiated<S> {}
impl<S: VirtioHandler> DmaSource for VirtioNegotiated<S> {
    fn raw_virtio(&self) -> NonNull<v::virtio_t> {
        self.dev().raw
    }
}

impl<S: VirtioHandler> VirtioNegotiated<S> {
    fn dev(&self) -> &VirtioDev<S> {
        &self.dev
    }

    /// Takes the device record out of a phase that ends here.
    fn into_dev(self) -> KBox<VirtioDev<S>> {
        let mut me = ManuallyDrop::new(self);
        // SAFETY: taken once; `me` is never dropped.
        unsafe { ManuallyDrop::take(&mut me.dev) }
    }

    /// The negotiated features.
    pub fn features(&self) -> Features {
        self.dev().features
    }

    /// The device-specific configuration.
    pub fn config(&self) -> ConfigMut<'_, S::Config> {
        ConfigMut { ro: Config { raw: self.dev().raw, _p: PhantomData } }
    }

    /// Allocates queue `index` for requests of type `D`, with at most
    /// `max_segs` descriptors per chain; `force_direct` refuses indirect
    /// descriptors for it. The framework keeps the name for the queue's
    /// life. The queue's interrupt leads to [`VirtioHandler::queue_work`]
    /// with `index`.
    pub fn alloc_queue<D: ChainData>(
        &mut self,
        index: u16,
        name: &'static CStr,
        max_segs: NonZeroU32,
        force_direct: bool,
        _ctx: &Sleepable,
    ) -> Result<QueueId<D>, VirtioError> {
        let dev = &mut **self.dev;
        let i = dev.nslots;
        if i >= MAX_QUEUES || i >= 31 {
            return Err(VirtioError::TooManyQueues);
        }
        // The framework notices a repeated index only after it has
        // programmed the device: its error path frees the new queue with
        // virtio_queue_free, which disables the index and zeroes its ring
        // addresses, those of the queue already allocated there, and
        // virtio_init_complete would then enable that queue at bus
        // address 0. So a repeated index is refused here, first.
        if !queue_index_free(dev.slots.iter().take(dev.nslots).map(|s| s.index), index) {
            return Err(VirtioError::Queue);
        }
        let owner = &*dev as *const VirtioDev<S> as *const c_void;
        let raw = dev.raw;
        let Some(slot) = dev.slots.get_mut(i) else { return Err(VirtioError::TooManyQueues) };
        slot.index = index;
        slot.bit = 1 << i;
        slot.owner = owner;
        slot.evacuate = Some(evacuate::<D>);
        let arg = slot as *mut Slot as *mut c_void;
        // SAFETY: the initialisation phase (before virtio_init_complete); the
        // name is 'static; the argument is the slot, which lives in the boxed
        // device until after virtio_fini; KM_SLEEP with the token.
        let viq = unsafe {
            v::virtio_queue_alloc(
                raw.as_ptr(),
                index,
                name.as_ptr(),
                Some(queue_intr::<S>),
                arg,
                boolean(force_direct),
                max_segs.get(),
            )
        };
        if viq.is_null() {
            *slot = Slot::EMPTY;
            return Err(VirtioError::Queue);
        }
        slot.viq = viq;
        dev.nslots = i + 1;
        Ok(QueueId { owner, slot: i, _d: PhantomData })
    }

    /// Ends the initialisation with `virtio_init_complete`, allowing the
    /// interrupt kinds `intr` (any if empty); builds the driver's state
    /// with `init`, given the interrupt priority; enables the interrupts.
    ///
    /// Queues cannot be allocated afterwards (the framework refuses them
    /// after `virtio_init_complete`): [`Virtio`] has no such method,
    ///
    /// ```compile_fail,E0599
    /// use ddi::private::virtio::Virtio;
    /// # use ddi::private::virtio::{VirtioDev, VirtioConfig, VirtioHandler};
    /// # struct Cfg;
    /// # unsafe impl VirtioConfig for Cfg { const SIZE: usize = 16; }
    /// # struct S;
    /// # impl VirtioHandler for S {
    /// #     type Config = Cfg;
    /// #     fn queue_work(&self, _: &VirtioDev<S>, _: u16, _: &ddi::Sleepable) {}
    /// # }
    /// fn late(v: &mut Virtio<S>, ctx: &ddi::Sleepable) {
    ///     let _ = v.alloc_queue::<ddi::KBox<u8>>(2, c"late", core::num::NonZeroU32::MIN, false, ctx);
    /// }
    /// ```
    ///
    /// only the phase before it has:
    ///
    /// ```no_run
    /// use ddi::private::virtio::VirtioNegotiated;
    /// # use ddi::private::virtio::{VirtioDev, VirtioConfig, VirtioHandler};
    /// # struct Cfg;
    /// # unsafe impl VirtioConfig for Cfg { const SIZE: usize = 16; }
    /// # struct S;
    /// # impl VirtioHandler for S {
    /// #     type Config = Cfg;
    /// #     fn queue_work(&self, _: &VirtioDev<S>, _: u16, _: &ddi::Sleepable) {}
    /// # }
    /// fn early(v: &mut VirtioNegotiated<S>, ctx: &ddi::Sleepable) {
    ///     let _ = v.alloc_queue::<ddi::KBox<u8>>(2, c"early", core::num::NonZeroU32::MIN, false, ctx);
    /// }
    /// ```
    pub fn complete<E, F>(self, intr: &[IntrKind], init: F, ctx: &Sleepable) -> Result<Virtio<S>, E>
    where
        E: From<VirtioError>,
        F: FnOnce(InitView<'_, S>, Option<IntrPriority>) -> Result<S, E>,
    {
        let mut dev = self.into_dev();
        let raw = dev.raw;
        if S::CONFIG_CHANGE {
            let arg = &*dev as *const VirtioDev<S> as *mut c_void;
            // SAFETY: before virtio_init_complete, once; the argument is the
            // boxed device, freed only after virtio_fini.
            unsafe { v::virtio_register_cfgchange_handler(raw.as_ptr(), config_intr::<S>, arg) };
        }
        let mask = intr.iter().fold(v::VIRTIO_ANY_INTR_TYPE, |m, k| m | k.raw());
        // SAFETY: called once, here, in the initialisation phase.
        if unsafe { v::virtio_init_complete(raw.as_ptr(), mask) } != sys::DDI_SUCCESS {
            fail(raw);
            forget_dev(dev);
            return Err(VirtioError::Interrupts.into());
        }
        // Interrupts were added if a queue or the configuration handler
        // needs one; only then may virtio_intr_pri be asked.
        if dev.nslots > 0 || S::CONFIG_CHANGE {
            // SAFETY: interrupts were added (the condition above).
            let cookie = unsafe { v::virtio_intr_pri(raw.as_ptr()) };
            let raw_pri = cookie as usize as u32;
            // SAFETY: may be called from any context.
            if raw_pri >= unsafe { sys::ddi_intr_get_hilevel_pri() } {
                fail(raw);
                forget_dev(dev);
                return Err(VirtioError::HighLevel(raw_pri).into());
            }
            let pri = IntrPriority(raw_pri);
            dev.priority = Some(pri);
        }
        let state = match init(InitView { dev: &dev }, dev.priority) {
            Ok(s) => s,
            Err(e) => {
                fail(raw);
                forget_dev(dev);
                return Err(e);
            }
        };
        dev.state.write(state);
        dev.ready.store(true, Ordering::Release);
        let virtio = Virtio { dev: ManuallyDrop::new(dev) };
        // SAFETY: after virtio_init_complete.
        if unsafe { v::virtio_interrupts_enable(raw.as_ptr()) } != sys::DDI_SUCCESS {
            // Drop tears everything down, the state included.
            drop(virtio);
            return Err(VirtioError::Interrupts.into());
        }
        // Signals that came before the state existed are handled now.
        if virtio.pending.any() {
            virtio.signal(0);
        }
        let _ = ctx;
        Ok(virtio)
    }
}

impl<S: VirtioHandler> Drop for VirtioNegotiated<S> {
    fn drop(&mut self) {
        // SAFETY: taken once, in drop; `complete` does not drop self.
        let dev = unsafe { ManuallyDrop::take(&mut self.dev) };
        fail(dev.raw);
        forget_dev(dev);
    }
}

/// The device while [`VirtioNegotiated::complete`] builds the driver's
/// state: configuration and DMA allocation, but neither the state nor the
/// queues. A request submitted here could still be in flight if the state
/// cannot be built, and `virtio_fini` `VERIFY`s that no chain is; so the
/// queues are reachable only once the device runs:
///
/// ```compile_fail,E0599
/// use ddi::private::virtio::{InitView, QueueId, VirtioConfig, VirtioDev, VirtioHandler};
/// # struct Cfg;
/// # unsafe impl VirtioConfig for Cfg { const SIZE: usize = 16; }
/// # struct S;
/// # impl VirtioHandler for S {
/// #     type Config = Cfg;
/// #     fn queue_work(&self, _: &VirtioDev<S>, _: u16, _: &ddi::Sleepable) {}
/// # }
/// fn early(view: InitView<'_, S>, id: QueueId<ddi::KBox<u8>>) {
///     let _ = view.queue(id);
/// }
/// ```
///
/// The running device has them:
///
/// ```no_run
/// use ddi::private::virtio::{QueueId, Virtio, VirtioConfig, VirtioDev, VirtioHandler};
/// # struct Cfg;
/// # unsafe impl VirtioConfig for Cfg { const SIZE: usize = 16; }
/// # struct S;
/// # impl VirtioHandler for S {
/// #     type Config = Cfg;
/// #     fn queue_work(&self, _: &VirtioDev<S>, _: u16, _: &ddi::Sleepable) {}
/// # }
/// fn running(v: &Virtio<S>, id: QueueId<ddi::KBox<u8>>) {
///     let _ = v.queue(id);
/// }
/// ```
pub struct InitView<'a, S: VirtioHandler> {
    dev: &'a VirtioDev<S>,
}

impl<S: VirtioHandler> sealed::Sealed for InitView<'_, S> {}
impl<S: VirtioHandler> DmaSource for InitView<'_, S> {
    fn raw_virtio(&self) -> NonNull<v::virtio_t> {
        self.dev.raw
    }
}

impl<'a, S: VirtioHandler> InitView<'a, S> {
    /// See [`VirtioDev::config`].
    pub fn config(&self) -> ConfigMut<'a, S::Config> {
        self.dev.config()
    }
    /// See [`VirtioDev::features`].
    pub fn features(&self) -> Features {
        self.dev.features
    }
}

/// Phase 3: the running device. Dereferences to [`VirtioDev`].
pub struct Virtio<S: VirtioHandler> {
    dev: ManuallyDrop<KBox<VirtioDev<S>>>,
}

impl<S: VirtioHandler> Deref for Virtio<S> {
    type Target = VirtioDev<S>;
    fn deref(&self) -> &VirtioDev<S> {
        &self.dev
    }
}

impl<S: VirtioHandler> Drop for Virtio<S> {
    /// See the module documentation, *Teardown*.
    fn drop(&mut self) {
        if in_interrupt() {
            crate::kwarn!("ddi::private::virtio: a device dropped in interrupt context is leaked");
            return;
        }
        // SAFETY: thread context (checked above).
        let ctx = unsafe { Sleepable::assume() };
        let raw = self.dev.raw;
        self.dev.head.stopping.store(true, Ordering::Release);
        // SAFETY: a live framework object; afterwards no handler runs
        // (ddi_intr_disable waits for running handlers).
        unsafe { v::virtio_interrupts_disable(raw.as_ptr()) };
        self.dev.taskq.wait(&ctx);
        // SAFETY: stops the device's use of every buffer, so the requests
        // in flight can be taken back and dropped.
        unsafe { v::virtio_shutdown(raw.as_ptr()) };
        for slot in self.dev.slots.iter().take(self.dev.nslots) {
            if let Some(f) = slot.evacuate {
                // SAFETY: the device was shut down; the slot's requests
                // have the type its evacuate function was made for.
                unsafe { f(slot.viq) };
            }
        }
        self.dev.ready.store(false, Ordering::Release);
        // SAFETY: written in complete(), dropped once, here; no handler or
        // task can reach it any more.
        unsafe { self.dev.state.assume_init_drop() };
        // SAFETY: taken once, here.
        let mut dev = unsafe { ManuallyDrop::take(&mut self.dev) };
        // SAFETY: dropped once; its tasks have finished (waited above).
        unsafe { ManuallyDrop::drop(&mut dev.taskq) };
        // SAFETY: no chain is in flight (all evacuated); removes the
        // interrupt handlers, frees the queues and the object.
        unsafe { v::virtio_fini(raw.as_ptr(), 0) };
        drop(dev);
    }
}

#[cfg(test)]
mod tests {
    extern crate alloc;
    use super::*;

    /// No signal is lost: eight threads mark bits as interrupt handlers
    /// would, dispatching a run whenever `mark` asks for one, while a
    /// worker executes the runs as the task queue does; once everything
    /// has run, no bit is left behind, and every bit a thread marked was
    /// taken after it was marked.
    #[test]
    fn pending_loses_no_signal() {
        extern crate std;
        use std::sync::atomic::AtomicU64;
        use std::sync::{Arc, mpsc};
        use std::thread;

        for _round in 0..20 {
            let p = Arc::new(Pending::new());
            let taken = Arc::new(AtomicU64::new(0));
            let (tx, rx) = mpsc::channel::<()>();
            let worker = {
                let (p, taken) = (p.clone(), taken.clone());
                thread::spawn(move || {
                    while rx.recv().is_ok() {
                        p.unschedule();
                        loop {
                            let b = p.take();
                            if b == 0 {
                                break;
                            }
                            taken.fetch_add(u64::from(b.count_ones()), Ordering::Relaxed);
                        }
                    }
                })
            };
            let markers: alloc::vec::Vec<_> = (0..8)
                .map(|t| {
                    let (p, tx) = (p.clone(), tx.clone());
                    thread::spawn(move || {
                        for i in 0..5000u32 {
                            if p.mark(1 << ((t + i) % 17)) {
                                tx.send(()).unwrap();
                            }
                        }
                    })
                })
                .collect();
            for m in markers {
                m.join().unwrap();
            }
            drop(tx);
            worker.join().unwrap();
            assert!(!p.any(), "a signal was left without a run");
            assert!(taken.load(Ordering::Relaxed) > 0);
        }
    }

    #[test]
    fn repeated_queue_index_refused() {
        assert!(queue_index_free([].into_iter(), 0));
        assert!(queue_index_free([0u16, 1].into_iter(), 2));
        assert!(!queue_index_free([0u16, 1].into_iter(), 1));
        assert!(!queue_index_free([7u16].into_iter(), 7));
    }

    #[test]
    fn config_access() {
        assert!(config_access_ok(0, 4, 16));
        assert!(config_access_ok(12, 4, 16));
        assert!(!config_access_ok(13, 4, 16));
        assert!(!config_access_ok(14, 4, 16));
        assert!(!config_access_ok(16, 1, 16));
        assert!(!config_access_ok(usize::MAX, 4, 16));
        assert!(config_access_ok(8, 8, 16));
        assert!(!config_access_ok(4, 8, 16));
    }

    #[test]
    fn pieces_split_at_cookies() {
        let cookies = [
            DmaCookie { address: 0x1000, size: 0x1000 },
            DmaCookie { address: 0x8000, size: 0x1000 },
            DmaCookie { address: 0x3000, size: 0x800 },
        ];
        let p: alloc::vec::Vec<_> = cookie_pieces(cookies.iter().copied(), 0xff0, 0x20).collect();
        assert_eq!(p, [(0x1ff0, 0x10), (0x8000, 0x10)]);
        let p: alloc::vec::Vec<_> = cookie_pieces(cookies.iter().copied(), 0, 0x2800).collect();
        assert_eq!(p, [(0x1000, 0x1000), (0x8000, 0x1000), (0x3000, 0x800)]);
        let p: alloc::vec::Vec<_> = cookie_pieces(cookies.iter().copied(), 0x2100, 0x10).collect();
        assert_eq!(p, [(0x3100, 0x10)]);
        assert!(range_ok(0, 0x2800, 0x2800) && !range_ok(1, 0x2800, 0x2800) && !range_ok(usize::MAX, 2, 4));
    }
}
