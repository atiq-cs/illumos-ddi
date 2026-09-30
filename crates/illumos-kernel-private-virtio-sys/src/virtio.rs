//! The virtio framework, `uts/common/io/virtio/virtio.h` and
//! `virtio_main.c`, `virtio_dma.c` of illumos `cda5b9a49f`.
//!
//! Every function is exported by the `misc/virtio` module. The comments
//! below restate what the gate source does, including the `VERIFY`s and
//! panics a caller can trigger; the crate documentation lists the rules.

use ddi_sys::{
    boolean_t, c_char, c_int, c_void, ddi_dma_attr_t, ddi_intr_handler_t, dev_info_t, size_t, uint_t, uintptr_t,
};

ddi_sys::opaque! {
    /// The framework's per-device state, `struct virtio`.
    virtio;
    /// A virtqueue, `struct virtio_queue`.
    virtio_queue;
    /// A descriptor chain, `struct virtio_chain`.
    virtio_chain;
    /// A DMA allocation or binding, `struct virtio_dma`.
    virtio_dma;
}

/// `virtio_t`. Private, `uts/common/io/virtio/virtio.h:285`.
///
/// The framework object of one device, created by [`virtio_init`] and
/// freed by [`virtio_fini`].
pub type virtio_t = virtio;
/// `virtio_queue_t`. Private, `uts/common/io/virtio/virtio.h:286`.
///
/// A virtqueue, created by [`virtio_queue_alloc`] and freed by
/// [`virtio_fini`].
pub type virtio_queue_t = virtio_queue;
/// `virtio_chain_t`. Private, `uts/common/io/virtio/virtio.h:287`.
///
/// A descriptor chain of one queue.
pub type virtio_chain_t = virtio_chain;
/// `virtio_dma_t`. Private, `uts/common/io/virtio/virtio.h:288`.
///
/// DMA memory or a DMA binding tracked by the framework.
pub type virtio_dma_t = virtio_dma;

/// `virtio_direction_t`. Private, `uts/common/io/virtio/virtio.h:290`.
///
/// The transfer direction of a descriptor, an `enum virtio_direction`
/// (4 bytes). `virtio_chain_append` panics for any other value.
pub type virtio_direction_t = uint_t;
/// `VIRTIO_DIR_DEVICE_WRITES`. Private, `uts/common/io/virtio/virtio.h:295`.
///
/// The device writes the buffer (`VIRTQ_DESC_F_WRITE`).
pub const VIRTIO_DIR_DEVICE_WRITES: virtio_direction_t = 1;
/// `VIRTIO_DIR_DEVICE_READS`. Private, `uts/common/io/virtio/virtio.h:296`.
///
/// The device reads the buffer.
pub const VIRTIO_DIR_DEVICE_READS: virtio_direction_t = 2;

/// `VIRTIO_ANY_INTR_TYPE`. Private, `uts/common/io/virtio/virtio.h:370`.
///
/// For [`virtio_init_complete`]: any interrupt type the device and the
/// system support (the framework tries MSI-X, then fixed interrupts).
pub const VIRTIO_ANY_INTR_TYPE: c_int = 0;

/// `VIRTIO_F_RING_INDIRECT_DESC`. Private, `uts/common/io/virtio/virtio_spec.h:239`.
///
/// Indirect descriptors; [`virtio_init_features`] adds it when asked to
/// allow them.
pub const VIRTIO_F_RING_INDIRECT_DESC: u64 = 1 << 28;
/// `VIRTIO_F_VERSION_1`. Private, `uts/common/io/virtio/virtio_spec.h:240`.
///
/// A modern (virtio 1.0 or later) device; [`virtio_init_features`] adds it
/// on the modern interface.
pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;

unsafe extern "C" {
    /// `virtio_fini`. Private, `uts/common/io/virtio/virtio.h:299`.
    ///
    /// Tears the device down: removes and frees the interrupts, frees every
    /// queue (`VERIFY`ing that none has a chain in flight), resets the device
    /// or, with `failed`, sets the `FAILED` status, unmaps the registers and
    /// frees `vio`. Thread context.
    pub fn virtio_fini(vio: *mut virtio_t, failed: boolean_t);
    /// `virtio_init`. Private, `uts/common/io/virtio/virtio.h:300`.
    ///
    /// Starts the initialisation of the virtio device `dip`: reads its PCI
    /// identity with `pci_config_setup(9F)`, chooses the legacy or the
    /// modern interface, maps the registers with `ddi_regs_map_setup(9F)`,
    /// resets the device, sets `ACKNOWLEDGE` and `DRIVER` and reads the
    /// device's features. Returns NULL (after a warning) if the device
    /// cannot be used. `KM_SLEEP`; from `attach(9E)` with the driver's own
    /// node.
    pub fn virtio_init(dip: dev_info_t) -> *mut virtio_t;
    /// `virtio_init_features`. Private, `uts/common/io/virtio/virtio.h:301`.
    ///
    /// Negotiates the features: the device's features and
    /// `driver_features` (plus indirect descriptors with `allow_indirect`
    /// and `VIRTIO_F_VERSION_1` on the modern interface). Returns false if
    /// the device refuses (`FEATURES_OK` not accepted) or if a legacy
    /// device is offered features above bit 31.
    pub fn virtio_init_features(vio: *mut virtio_t, driver_features: u64, allow_indirect: boolean_t) -> boolean_t;
    /// `virtio_init_complete`. Private, `uts/common/io/virtio/virtio.h:302`.
    ///
    /// Ends the initialisation: `VERIFY`s that it was not called before,
    /// allocates the interrupts and adds the handlers of the queues and of
    /// the configuration change handler (only if there is one of either;
    /// `allowed_interrupt_types` is a `DDI_INTR_TYPE_*` mask or
    /// [`VIRTIO_ANY_INTR_TYPE`]), re-creates the framework's mutexes at the
    /// interrupt priority, enables the queues and sets `DRIVER_OK`.
    /// Returns `DDI_SUCCESS` or `DDI_FAILURE`. The interrupts stay disabled
    /// until [`virtio_interrupts_enable`].
    pub fn virtio_init_complete(vio: *mut virtio_t, allowed_interrupt_types: c_int) -> c_int;
    /// `virtio_quiesce`. Private, `uts/common/io/virtio/virtio.h:303`.
    ///
    /// Resets the device without locking, for `quiesce(9E)` only. Returns
    /// `DDI_SUCCESS`.
    pub fn virtio_quiesce(vio: *mut virtio_t) -> c_int;
    /// `virtio_shutdown`. Private, `uts/common/io/virtio/virtio.h:304`.
    ///
    /// Marks every queue shut down (polling returns nothing any more) and
    /// resets the device, which stops its use of all DMA memory. Afterwards
    /// [`virtio_queue_evacuate`] returns the chains that were in flight.
    /// Idempotent.
    pub fn virtio_shutdown(vio: *mut virtio_t);
    /// `virtio_register_cfgchange_handler`. Private, `uts/common/io/virtio/virtio.h:306`.
    ///
    /// Registers the handler of configuration change interrupts, called in
    /// interrupt context with `funcarg` and `vio`. `VERIFY`s that the
    /// interrupts were not added yet ([`virtio_init_complete`]) and that no
    /// handler was registered before.
    pub fn virtio_register_cfgchange_handler(vio: *mut virtio_t, func: ddi_intr_handler_t, funcarg: *mut c_void);
    /// `virtio_intr_pri`. Private, `uts/common/io/virtio/virtio.h:309`.
    ///
    /// The interrupt priority as a `DDI_INTR_PRI` cookie for
    /// `mutex_init(9F)`. `VERIFY`s that interrupts were added, which
    /// [`virtio_init_complete`] only does if a queue has a handler or a
    /// configuration change handler is registered.
    pub fn virtio_intr_pri(vio: *mut virtio_t) -> *mut c_void;
    /// `virtio_device_reset`. Private, `uts/common/io/virtio/virtio.h:311`.
    ///
    /// Resets the device (status 0) with the framework's mutex held.
    pub fn virtio_device_reset(vio: *mut virtio_t);
    /// `virtio_dev_getgen`. Private, `uts/common/io/virtio/virtio.h:313`.
    ///
    /// The configuration generation (modern interface; 0 on legacy).
    pub fn virtio_dev_getgen(vio: *mut virtio_t) -> u8;
    /// `virtio_dev_get8`. Private, `uts/common/io/virtio/virtio.h:314`.
    ///
    /// Reads a byte of the device-specific configuration at `offset`. The
    /// offset is not checked against the size of the mapped region.
    pub fn virtio_dev_get8(vio: *mut virtio_t, offset: uintptr_t) -> u8;
    /// `virtio_dev_get16`. Private, `uts/common/io/virtio/virtio.h:315`.
    ///
    /// Reads a 16-bit value of the device-specific configuration.
    pub fn virtio_dev_get16(vio: *mut virtio_t, offset: uintptr_t) -> u16;
    /// `virtio_dev_get32`. Private, `uts/common/io/virtio/virtio.h:316`.
    ///
    /// Reads a 32-bit value of the device-specific configuration.
    pub fn virtio_dev_get32(vio: *mut virtio_t, offset: uintptr_t) -> u32;
    /// `virtio_dev_get64`. Private, `uts/common/io/virtio/virtio.h:317`.
    ///
    /// Reads a 64-bit value of the device-specific configuration.
    pub fn virtio_dev_get64(vio: *mut virtio_t, offset: uintptr_t) -> u64;
    /// `virtio_dev_put8`. Private, `uts/common/io/virtio/virtio.h:319`.
    ///
    /// Writes a byte of the device-specific configuration; not allowed
    /// before the features are negotiated.
    pub fn virtio_dev_put8(vio: *mut virtio_t, offset: uintptr_t, value: u8);
    /// `virtio_dev_put16`. Private, `uts/common/io/virtio/virtio.h:320`.
    ///
    /// Writes a 16-bit value of the device-specific configuration.
    pub fn virtio_dev_put16(vio: *mut virtio_t, offset: uintptr_t, value: u16);
    /// `virtio_dev_put32`. Private, `uts/common/io/virtio/virtio.h:321`.
    ///
    /// Writes a 32-bit value of the device-specific configuration.
    pub fn virtio_dev_put32(vio: *mut virtio_t, offset: uintptr_t, value: u32);
    /// `virtio_features_present`. Private, `uts/common/io/virtio/virtio.h:323`.
    ///
    /// Whether every feature in `feature_mask` is present: the device's
    /// features before negotiation, the negotiated ones after.
    pub fn virtio_features_present(vio: *mut virtio_t, feature_mask: u64) -> boolean_t;
    /// `virtio_features`. Private, `uts/common/io/virtio/virtio.h:324`.
    ///
    /// The low 32 bits of the features (the function truncates the 64-bit
    /// value); use [`virtio_features_present`] for bits 32 and up.
    pub fn virtio_features(vio: *mut virtio_t) -> u32;
    /// `virtio_modern`. Private, `uts/common/io/virtio/virtio.h:325`.
    ///
    /// Whether the device is driven through the modern interface.
    pub fn virtio_modern(vio: *mut virtio_t) -> boolean_t;
    /// `virtio_queue_alloc`. Private, `uts/common/io/virtio/virtio.h:327`.
    ///
    /// Allocates queue `qidx` before [`virtio_init_complete`] (NULL after
    /// it, for a queue the device does not have, a repeated index, or
    /// `max_segs` 0). The framework keeps the `name` pointer for the
    /// queue's life. `func`, if not NULL, is called in interrupt context
    /// with `funcarg` and `vio` when the device signals the queue.
    /// `KM_SLEEP`. At `cda5b9a49f` a device that reports an invalid
    /// notification offset makes it return NULL with the framework's mutex
    /// still held (fixed later by `f575c89ce7`).
    pub fn virtio_queue_alloc(
        vio: *mut virtio_t,
        qidx: u16,
        name: *const c_char,
        func: Option<ddi_intr_handler_t>,
        funcarg: *mut c_void,
        force_direct: boolean_t,
        max_segs: uint_t,
    ) -> *mut virtio_queue_t;
    /// `virtio_queue_poll`. Private, `uts/common/io/virtio/virtio.h:330`.
    ///
    /// Returns the next chain the device has completed, or NULL. Panics if
    /// the device returns a descriptor that no chain in flight starts with.
    /// After this pin, where the framework negotiates
    /// `VIRTIO_F_RING_EVENT_IDX` (`433e6bede6`, in `7e802e88a3`), a call
    /// that finds the queue empty also re-arms the queue's interrupt, so a
    /// driver must poll until NULL.
    pub fn virtio_queue_poll(viq: *mut virtio_queue_t) -> *mut virtio_chain_t;
    /// `virtio_queue_evacuate`. Private, `uts/common/io/virtio/virtio.h:331`.
    ///
    /// Returns a chain that was in flight when the device was shut down, or
    /// NULL when there are no more. Panics unless [`virtio_shutdown`] ran.
    pub fn virtio_queue_evacuate(viq: *mut virtio_queue_t) -> *mut virtio_chain_t;
    /// `virtio_queue_flush`. Private, `uts/common/io/virtio/virtio.h:332`.
    ///
    /// Makes submitted chains visible to the device and notifies it.
    pub fn virtio_queue_flush(viq: *mut virtio_queue_t);
    /// `virtio_queue_no_interrupt`. Private, `uts/common/io/virtio/virtio.h:333`.
    ///
    /// Sets or clears the advisory `NO_INTERRUPT` flag of the queue. After
    /// this pin, with `VIRTIO_F_RING_EVENT_IDX` negotiated (`433e6bede6`,
    /// in `7e802e88a3`), it moves the ring's `used_event` index instead;
    /// either way, turning interrupts back on raises none for chains the
    /// device returned in between.
    pub fn virtio_queue_no_interrupt(viq: *mut virtio_queue_t, stop_interrupts: boolean_t);
    /// `virtio_queue_nactive`. Private, `uts/common/io/virtio/virtio.h:334`.
    ///
    /// The number of chains in flight.
    pub fn virtio_queue_nactive(viq: *mut virtio_queue_t) -> uint_t;
    /// `virtio_queue_size`. Private, `uts/common/io/virtio/virtio.h:335`.
    ///
    /// The number of descriptors of the queue.
    pub fn virtio_queue_size(viq: *mut virtio_queue_t) -> uint_t;
    /// `virtio_chain_alloc`. Private, `uts/common/io/virtio/virtio.h:337`.
    ///
    /// Allocates an empty chain for `viq`, with an indirect descriptor list
    /// if the queue uses them. `kmflags` must be `KM_SLEEP` or
    /// `KM_NOSLEEP` (another value panics); NULL if memory is short.
    pub fn virtio_chain_alloc(viq: *mut virtio_queue_t, kmflags: c_int) -> *mut virtio_chain_t;
    /// `virtio_chain_clear`. Private, `uts/common/io/virtio/virtio.h:338`.
    ///
    /// Removes every descriptor of a chain that is not in flight.
    pub fn virtio_chain_clear(vic: *mut virtio_chain_t);
    /// `virtio_chain_free`. Private, `uts/common/io/virtio/virtio.h:339`.
    ///
    /// Frees a chain that is not in flight.
    pub fn virtio_chain_free(vic: *mut virtio_chain_t);
    /// `virtio_chain_append`. Private, `uts/common/io/virtio/virtio.h:340`.
    ///
    /// Appends a descriptor for `len` bytes at the bus address `pa` in
    /// direction `dir`. `DDI_FAILURE` if the chain is full (the queue's
    /// `max_segs`) or no descriptor is free; panics for an unknown
    /// direction.
    pub fn virtio_chain_append(vic: *mut virtio_chain_t, pa: u64, len: size_t, dir: virtio_direction_t) -> c_int;
    /// `virtio_chain_data`. Private, `uts/common/io/virtio/virtio.h:342`.
    ///
    /// The driver's pointer stored with [`virtio_chain_data_set`].
    pub fn virtio_chain_data(vic: *mut virtio_chain_t) -> *mut c_void;
    /// `virtio_chain_data_set`. Private, `uts/common/io/virtio/virtio.h:343`.
    ///
    /// Stores a driver pointer with the chain.
    pub fn virtio_chain_data_set(vic: *mut virtio_chain_t, data: *mut c_void);
    /// `virtio_chain_submit`. Private, `uts/common/io/virtio/virtio.h:345`.
    ///
    /// Puts the chain into the available ring and, with `flush`, notifies
    /// the device. The chain must have at least one descriptor and must not
    /// be in flight already: its head descriptor keys the framework's AVL
    /// tree of chains in flight, and a duplicate panics in `avl_add`.
    pub fn virtio_chain_submit(vic: *mut virtio_chain_t, flush: boolean_t);
    /// `virtio_chain_received_length`. Private, `uts/common/io/virtio/virtio.h:346`.
    ///
    /// The number of bytes the device reported writing into a completed
    /// chain (not always reliable, as the header warns).
    pub fn virtio_chain_received_length(vic: *mut virtio_chain_t) -> size_t;
    /// `virtio_interrupts_enable`. Private, `uts/common/io/virtio/virtio.h:348`.
    ///
    /// Enables the interrupts added by [`virtio_init_complete`] and routes
    /// the MSI-X vectors. Idempotent; `DDI_SUCCESS` or a failure code.
    pub fn virtio_interrupts_enable(vio: *mut virtio_t) -> c_int;
    /// `virtio_interrupts_disable`. Private, `uts/common/io/virtio/virtio.h:349`.
    ///
    /// Disables the interrupts; after it returns no handler runs.
    pub fn virtio_interrupts_disable(vio: *mut virtio_t);
    /// `virtio_dma_alloc`. Private, `uts/common/io/virtio/virtio.h:351`.
    ///
    /// Allocates `sz` bytes of zeroed DMA memory with `ddi_dma_mem_alloc(9F)`
    /// against the device's node and binds it with `dmaflags` (direction and
    /// `DDI_DMA_CONSISTENT` or `DDI_DMA_STREAMING`). `kmflags` must be
    /// `KM_SLEEP` or `KM_NOSLEEP`. NULL on failure.
    pub fn virtio_dma_alloc(
        vio: *mut virtio_t,
        sz: size_t,
        attr: *const ddi_dma_attr_t,
        dmaflags: c_int,
        kmflags: c_int,
    ) -> *mut virtio_dma_t;
    /// `virtio_dma_alloc_nomem`. Private, `uts/common/io/virtio/virtio.h:353`.
    ///
    /// Allocates a DMA handle without memory, for [`virtio_dma_bind`].
    pub fn virtio_dma_alloc_nomem(vio: *mut virtio_t, attr: *const ddi_dma_attr_t, kmflags: c_int)
    -> *mut virtio_dma_t;
    /// `virtio_dma_free`. Private, `uts/common/io/virtio/virtio.h:354`.
    ///
    /// Unbinds and frees a DMA allocation.
    pub fn virtio_dma_free(vidma: *mut virtio_dma_t);
    /// `virtio_dma_bind`. Private, `uts/common/io/virtio/virtio.h:355`.
    ///
    /// Binds kernel memory to a handle from [`virtio_dma_alloc_nomem`];
    /// `VERIFY`s that it is not bound already and that the binding is not
    /// partial.
    pub fn virtio_dma_bind(
        vidma: *mut virtio_dma_t,
        va: *mut c_void,
        sz: size_t,
        dmaflags: c_int,
        kmflags: c_int,
    ) -> c_int;
    /// `virtio_dma_unbind`. Private, `uts/common/io/virtio/virtio.h:356`.
    ///
    /// Undoes [`virtio_dma_bind`].
    pub fn virtio_dma_unbind(vidma: *mut virtio_dma_t);
    /// `virtio_dma_sync`. Private, `uts/common/io/virtio/virtio.h:357`.
    ///
    /// `ddi_dma_sync(9F)` of the whole binding; `VERIFY`s that it succeeds.
    pub fn virtio_dma_sync(vidma: *mut virtio_dma_t, flag: c_int);
    /// `virtio_dma_va`. Private, `uts/common/io/virtio/virtio.h:359`.
    ///
    /// The kernel address `offset` bytes into the memory; `VERIFY`s that the
    /// offset is below the size.
    pub fn virtio_dma_va(vidma: *mut virtio_dma_t, offset: size_t) -> *mut c_void;
    /// `virtio_dma_size`. Private, `uts/common/io/virtio/virtio.h:360`.
    ///
    /// The size of the binding.
    pub fn virtio_dma_size(vidma: *mut virtio_dma_t) -> size_t;
    /// `virtio_dma_ncookies`. Private, `uts/common/io/virtio/virtio.h:361`.
    ///
    /// The number of DMA cookies of the binding.
    pub fn virtio_dma_ncookies(vidma: *mut virtio_dma_t) -> uint_t;
    /// `virtio_dma_cookie_pa`. Private, `uts/common/io/virtio/virtio.h:362`.
    ///
    /// The bus address of cookie `cookie`; `VERIFY`s the index.
    pub fn virtio_dma_cookie_pa(vidma: *mut virtio_dma_t, cookie: uint_t) -> u64;
    /// `virtio_dma_cookie_size`. Private, `uts/common/io/virtio/virtio.h:363`.
    ///
    /// The length of cookie `cookie`; `VERIFY`s the index.
    pub fn virtio_dma_cookie_size(vidma: *mut virtio_dma_t, cookie: uint_t) -> size_t;
}

const _: () = assert!(core::mem::size_of::<virtio_direction_t>() == 4);
