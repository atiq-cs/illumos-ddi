//! The module framework's own records, `sys/modctl.h` and
//! `uts/common/os/modctl.c`.
//!
//! Every kernel module the framework has heard of has a `modctl_t` on the
//! circular list headed by `modules`, protected by `mod_lock`. The records
//! are persistent: unloading a module frees its `mod_mp`, never the
//! `modctl_t` (the comment above the structure), so a pointer to one stays
//! valid for the life of the system. Only [`mod_find_by_filename`] is
//! bound, for a module that must know whether another one is loaded
//! without loading it (`ddi_modopen(9F)` loads).

use ddi_sys::{c_char, c_int, c_void, modlinkage, size_t};

ddi_sys::opaque! {
    /// A kernel thread, `struct _kthread`; never touched here.
    _kthread;
    /// The module information of a loaded module, `struct mod_modinfo`;
    /// never touched here.
    mod_modinfo;
    /// An entry of a module's list of requisites, `struct modctl_list`;
    /// never touched here.
    modctl_list;
}

/// The typedef name of [`_kthread`], `kthread_t`.
pub type kthread_t = _kthread;

/// `modctl_t`. Private, `uts/common/sys/modctl.h:499`.
///
/// The framework's record of one module. Every field changes under
/// `mod_lock` or while the module is held busy (`mod_busy`), neither of
/// which a reader outside the framework has, so a reader outside it reads
/// the char flags with volatile loads and treats them as a snapshot.
#[repr(C)]
pub struct modctl {
    /// The next record on the `modules` list.
    pub mod_next: *mut modctl,
    /// The previous record on the `modules` list.
    pub mod_prev: *mut modctl,
    /// The module ID that `modinfo(8)` shows.
    pub mod_id: c_int,
    /// The loaded object, a krtld `struct module`; NULL when not loaded.
    pub mod_mp: *mut c_void,
    /// The thread that holds the module busy.
    pub mod_inprogress_thread: *mut kthread_t,
    /// The module information of the loaded module.
    pub mod_modinfo: *mut mod_modinfo,
    /// The module's `modlinkage(9S)`.
    pub mod_linkage: *mut modlinkage,
    /// The name the module was loaded under, such as `misc/drm` for
    /// `/kernel/misc/amd64/drm` or `genunix` for a primary module.
    pub mod_filename: *mut c_char,
    /// The module name, the last component of `mod_filename`.
    pub mod_modname: *mut c_char,
    /// Non-zero while `mod_inprogress_thread` holds the module.
    pub mod_busy: c_char,
    /// Non-zero while a thread waits for the module to be released.
    pub mod_want: c_char,
    /// Non-zero for a primary module, loaded by krtld at boot.
    pub mod_prim: c_char,
    /// References from dependent modules and stubs.
    pub mod_ref: c_int,
    /// Non-zero while the module is in memory.
    pub mod_loaded: c_char,
    /// Non-zero after a successful `_init(9E)` and before `_fini(9E)`.
    pub mod_installed: c_char,
    /// `MOD_NOAUTOUNLOAD`, `MOD_NONOTIFY`, `MOD_NOUNLOAD`.
    pub mod_loadflags: c_char,
    /// Non-zero when the unload is deferred.
    pub mod_delay_unload: c_char,
    /// The modules this one depends on.
    pub mod_requisites: *mut modctl_list,
    /// Unused; kept for the layout.
    pub mod_unused: *mut c_void,
    /// How often the module was loaded.
    pub mod_loadcnt: c_int,
    /// The number of enabled DTrace probes in the module.
    pub mod_nenabled: c_int,
    /// A copy of the module's text address.
    pub mod_text: *mut c_char,
    /// A copy of the module's text size.
    pub mod_text_size: size_t,
    /// How often the module was loaded or unloaded.
    pub mod_gencount: c_int,
    /// For circular dependency detection while loading.
    pub mod_requisite_loading: *mut modctl,
}
/// The typedef name of [`modctl`].
pub type modctl_t = modctl;

const _: () = assert!(core::mem::size_of::<modctl>() == 144);
const _: () = assert!(core::mem::offset_of!(modctl, mod_next) == 0);
const _: () = assert!(core::mem::offset_of!(modctl, mod_prev) == 8);
const _: () = assert!(core::mem::offset_of!(modctl, mod_id) == 16);
const _: () = assert!(core::mem::offset_of!(modctl, mod_mp) == 24);
const _: () = assert!(core::mem::offset_of!(modctl, mod_inprogress_thread) == 32);
const _: () = assert!(core::mem::offset_of!(modctl, mod_modinfo) == 40);
const _: () = assert!(core::mem::offset_of!(modctl, mod_linkage) == 48);
const _: () = assert!(core::mem::offset_of!(modctl, mod_filename) == 56);
const _: () = assert!(core::mem::offset_of!(modctl, mod_modname) == 64);
const _: () = assert!(core::mem::offset_of!(modctl, mod_busy) == 72);
const _: () = assert!(core::mem::offset_of!(modctl, mod_want) == 73);
const _: () = assert!(core::mem::offset_of!(modctl, mod_prim) == 74);
const _: () = assert!(core::mem::offset_of!(modctl, mod_ref) == 76);
const _: () = assert!(core::mem::offset_of!(modctl, mod_loaded) == 80);
const _: () = assert!(core::mem::offset_of!(modctl, mod_installed) == 81);
const _: () = assert!(core::mem::offset_of!(modctl, mod_loadflags) == 82);
const _: () = assert!(core::mem::offset_of!(modctl, mod_delay_unload) == 83);
const _: () = assert!(core::mem::offset_of!(modctl, mod_requisites) == 88);
const _: () = assert!(core::mem::offset_of!(modctl, mod_unused) == 96);
const _: () = assert!(core::mem::offset_of!(modctl, mod_loadcnt) == 104);
const _: () = assert!(core::mem::offset_of!(modctl, mod_nenabled) == 108);
const _: () = assert!(core::mem::offset_of!(modctl, mod_text) == 112);
const _: () = assert!(core::mem::offset_of!(modctl, mod_text_size) == 120);
const _: () = assert!(core::mem::offset_of!(modctl, mod_gencount) == 128);
const _: () = assert!(core::mem::offset_of!(modctl, mod_requisite_loading) == 136);

unsafe extern "C" {
    /// `mod_find_by_filename`. Private, `uts/common/os/modctl.c:3200`.
    ///
    /// Returns the record whose `mod_filename` is `filename` (with `subdir`
    /// NULL) or `subdir/filename`, or NULL; it never loads anything. Thread
    /// context only: it takes `mod_lock`, an adaptive mutex, and asserts
    /// that the caller does not hold it (`ASSERT(!MUTEX_HELD(&mod_lock))`),
    /// which outside the framework nobody does. The record is returned
    /// without a hold, which is safe because records are persistent; its
    /// fields can change at any moment.
    pub fn mod_find_by_filename(subdir: *mut c_char, filename: *mut c_char) -> *mut modctl;
}
