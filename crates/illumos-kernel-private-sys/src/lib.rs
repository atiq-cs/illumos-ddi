//! Raw bindings to private illumos kernel interfaces, pinned to one gate
//! commit.
//!
//! This is the private tier of `docs/DESIGN.md` section 4. Everything here
//! is a kernel interface without a section 9 manual page and outside every
//! mapfile: the gate may change it in any commit, and nothing but the gate
//! source defines it. The crate is therefore usable only with the Cargo
//! feature that names the gate commit its declarations were written and
//! checked against, `unstable-gate-cda5b9a49f` (illumos `cda5b9a49f`, the
//! kernel of OpenIndiana Hipster 2026.04 on `oibldofgate` and of the
//! Hephaistos test guests). Without the feature the crate is empty. A
//! consumer that enables it states which kernel it was built for; moving to
//! another gate commit means re-reading every cited line, re-running
//! `xtask kernel-check` against that kernel and renaming the feature.
//!
//! Instead of a manual page, the first line of each item's documentation
//! cites the gate file and line that define it, in the form
//! `` `name`. Private, `uts/common/os/fio.c:1362`. `` (paths relative to
//! `usr/src`). `xtask lint-man --gate <gate>` checks that the cited line
//! exists and mentions the name, so a citation cannot silently go stale
//! against a gate checkout. The local checkout used for the first check was
//! at `0fb1d5d8d3`, which has no change to any cited file since
//! `cda5b9a49f` (`git log cda5b9a49f..0fb1d5d8d3 -- <files>` is empty).
//!
//! The pin also verifies at illumos `7e802e88a3` (OpenIndiana osnet 23295,
//! 29 September 2026): no cited file changed up to that commit, so
//! `xtask lint-man --gate` passes against it, and `xtask kernel-check`
//! against that kernel found both sizes, all 21 offsets and all 13 symbols
//! as declared, `makespecvp` and `specfind` in `specfs`.
//!
//! `xtask kernel-check` covers the crate like every other `-sys` crate: the
//! layout assertions against the running kernel's CTF data, and every
//! symbol against the kernel's symbol table and the module list in
//! `Cargo.toml` (`fs/specfs` for `specfs::makespecvp`).
//!
//! What is here is what an ioctl needs to hand a kernel object to user
//! space as a file descriptor of the calling process, the mechanism of
//! `pipe(2)` (`uts/common/syscall/pipe.c`): a vnode for a device number of
//! the calling driver (`specfs::makespecvp`), opened like `open(2)` would
//! (`vnode::fop_open`), a file structure and descriptor (`file::falloc`,
//! `file::setf`, `file::f_setfd_or`), the undo path
//! (`vnode::fop_close`, `file::unfalloc`, `vnode::vn_rele`), and the
//! way back from a descriptor to the vnode (`file::getf`,
//! `file::releasef`). `disp::servicing_interrupt` lets the safe layer
//! refuse work that must not happen in interrupt context. The safe wrapper is `ddi::private::fd`, behind the
//! `ddi` crate feature of the same name.
//!
//! `modctl` (`sys/modctl.h`) declares the module records, `modctl_t`, their
//! list `modules` and its lock `mod_lock`, so that a module can tell
//! whether another module is loaded without loading it, which no DDI
//! interface does (`ddi_modopen(9F)` loads); illumos-drm's `misc/drm_core`
//! refuses to load next to the legacy `misc/drm` with it. The safe wrapper
//! is `ddi::private::module_loaded`. The three were added on 3 October 2026
//! (one size, 25 offsets, two symbols in `genunix`) and have not yet been
//! through `xtask kernel-check`; the counts above predate them.
#![no_std]
#![allow(non_camel_case_types, non_upper_case_globals, non_snake_case)]
#![deny(improper_ctypes, improper_ctypes_definitions)]
#![warn(missing_docs)]

#[cfg(feature = "unstable-gate-cda5b9a49f")]
pub mod disp;
#[cfg(feature = "unstable-gate-cda5b9a49f")]
pub mod file;
#[cfg(feature = "unstable-gate-cda5b9a49f")]
pub mod modctl;
#[cfg(feature = "unstable-gate-cda5b9a49f")]
pub mod specfs;
#[cfg(feature = "unstable-gate-cda5b9a49f")]
pub mod vnode;

/// The gate commit the declarations were checked against.
#[cfg(feature = "unstable-gate-cda5b9a49f")]
pub const GATE_COMMIT: &str = "cda5b9a49f";
