//! Raw bindings to the illumos virtio framework, `misc/virtio`, pinned to
//! one gate commit.
//!
//! This is a crate of the private tier of `docs/DESIGN.md` section 4. The
//! framework (`uts/common/io/virtio/virtio.h`) has no manual page and no
//! mapfile; the gate's own virtio drivers (`vioblk`, `vioif`, `vioscsi`,
//! `viorand`, `vio9p`) are its only documented users, and the gate may
//! change it in any commit. Its declarations were written and checked
//! against illumos `cda5b9a49f`, the kernel of the Hephaistos test guests
//! and of `oibldofgate`, and the crate is empty unless the feature naming
//! that commit, `unstable-gate-cda5b9a49f`, is enabled.
//!
//! The framework lives in its own kernel module, so it has its own crate
//! rather than a module of `illumos-kernel-private-sys`: the `-N misc/virtio`
//! dependency that `[package.metadata.kmod]` records belongs only to the
//! drivers that use virtio (the crate-boundary rule of section 4).
//!
//! Instead of a manual page, the first line of each item's documentation
//! cites the gate file and line that define it, in the form
//! `` `name`. Private, `uts/common/io/virtio/virtio.h:300`. `` (paths
//! relative to `usr/src`), and `xtask lint-man --gate <gate>` checks the
//! citations against a checkout. The file changed after `cda5b9a49f`
//! (`433e6bede6` added `VIRTIO_F_RING_EVENT_IDX` support, `f575c89ce7` and
//! `36d8c52c14` fixed `virtio_queue_alloc` and the BAR mapping), so the
//! check must run against a checkout of `cda5b9a49f` itself.
//! `xtask kernel-check` checks that every symbol resolves from the `virtio`
//! module of the running kernel.
//!
//! The pin also verifies at illumos `7e802e88a3` (OpenIndiana osnet 23295,
//! 29 September 2026): `xtask kernel-check` against that kernel found the
//! size of `virtio_direction_t` and all 48 symbols as declared, in the
//! `virtio` module. No declaration of this crate changed between the two
//! commits; `virtio.h` gained `virtio_queue_share_interrupt`,
//! `virtio_queue_pending`, `virtio_queue_intr_handle` and
//! `virtio_interrupts_type`, which are not bound, and moved the lines the
//! citations name. What a driver can notice is behaviour: the framework
//! now negotiates `VIRTIO_F_RING_EVENT_IDX`, so a queue must be polled
//! until `virtio_queue_poll` returns NULL before the device
//! interrupts for it again, and `virtio_queue_no_interrupt`
//! moves `used_event` instead of setting `NO_INTERRUPT`.
//!
//! The framework's own rules, from the block comment of `virtio.h` and from
//! `virtio_main.c`, several of them enforced with `VERIFY` or a panic:
//!
//! * `virtio_init` in `attach(9E)` against the driver's own node; it maps
//!   the device's registers and later allocates DMA handles and interrupts
//!   against that node.
//! * Feature negotiation (`virtio_init_features`), then queue allocation
//!   (`virtio_queue_alloc`) and the configuration change handler
//!   (`virtio_register_cfgchange_handler`, a `VERIFY` once interrupts were
//!   added), then `virtio_init_complete`, once (`VERIFY`), which adds the
//!   interrupt handlers and sets `DRIVER_OK`. `virtio_intr_pri` `VERIFY`s
//!   that interrupts were added, which only happens if a queue has a
//!   handler or a configuration handler was registered.
//! * Queue handlers run as hardware interrupt handlers, called with the
//!   registered argument and the `virtio_t`.
//! * A chain is submitted with at least one descriptor; while it is in
//!   flight the framework owns it. `virtio_queue_evacuate` panics unless
//!   `virtio_shutdown` ran first, and `virtio_fini` `VERIFY`s that no chain
//!   is in flight on any queue.
//! * `virtio_dma_va` and `virtio_dma_cookie_pa` `VERIFY` their bounds, and
//!   the kmem flags of the allocating functions must be `KM_SLEEP` or
//!   `KM_NOSLEEP` (anything else panics).
//!
//! The safe wrapper, `ddi::private::virtio` behind the `ddi` feature
//! `unstable-gate-cda5b9a49f-virtio`, makes each of these rules a type or a
//! runtime check.
#![no_std]
#![allow(non_camel_case_types, non_upper_case_globals, non_snake_case)]
#![deny(improper_ctypes, improper_ctypes_definitions)]
#![warn(missing_docs)]

#[cfg(feature = "unstable-gate-cda5b9a49f")]
pub mod virtio;

/// The gate commit the declarations were checked against.
#[cfg(feature = "unstable-gate-cda5b9a49f")]
pub const GATE_COMMIT: &str = "cda5b9a49f";
