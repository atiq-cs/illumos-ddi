//! The module framework's own records, `sys/modctl.h` and
//! `uts/common/os/modctl.c`.
//!
//! Every kernel module the framework has heard of has one `modctl_t`, on
//! a circular list whose head, [`modules`], is itself the record of
//! `unix` (krtld copies the first primary module's record into it). There
//! is one record per module name (`mod_modname`): `mod_hold_by_name_common`
//! finds a module by that name, and `mod_filename` is only the name the
//! latest hold used, such as `misc/drm` or the path `modload(8)` was given.
//! The list links and the names change only under [`mod_lock`]; the
//! records are persistent (the comment above the structure): unloading a
//! module frees its `mod_mp`, never the `modctl_t`. A module that must know
//! whether another one is loaded, without loading it (`ddi_modopen(9F)`
//! loads), walks the list under the lock as `mod_name_to_modid` does
//! (`os/modctl.c:4235`).

use ddi_sys::{c_char, c_int, c_void, kmutex_t, modlinkage, size_t};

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
/// The framework's record of one module. The links and the names change
/// under [`mod_lock`]; the state flags (`mod_loaded`, `mod_installed`)
/// change while the module is held busy (`mod_busy`), some of them without
/// `mod_lock`, so a reader that holds only `mod_lock` reads them with
/// volatile loads and treats them as a snapshot.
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
    /// The name the latest hold used, such as `misc/drm` for
    /// `/kernel/misc/amd64/drm`, or the path given to `modload(8)`.
    pub mod_filename: *mut c_char,
    /// The module name, such as `drm`: the last component of the name the
    /// record was created for, and the module's identity.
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
    /// `mod_lock`. Private, `uts/common/sys/modctl.h:552`.
    ///
    /// The adaptive mutex that protects the links of the [`modules`] list,
    /// the names of its records and the reference counts. Thread context
    /// only, and only while the caller does not hold it already (the
    /// framework's own functions assert `!MUTEX_HELD(&mod_lock)`, and a
    /// second `mutex_enter` panics with `recursive mutex_enter`). Hold it
    /// briefly and call nothing while holding it: the whole module
    /// framework, including every module load, waits for it.
    pub static mut mod_lock: kmutex_t;
    /// `modules`. Private, `uts/common/sys/modctl.h:563`.
    ///
    /// The head of the circular, doubly linked list of module records, and
    /// itself the record of `unix`. Its links and those of every record on
    /// the list change only under [`mod_lock`]; a walk starts at
    /// `&modules` and ends when `mod_next` leads back to it.
    pub static mut modules: modctl;
}
