// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! SQLite's memory allocator in the static (musl) builds.
//!
//! musl's allocator returns freed memory to the kernel at once, so SQLite's stream of
//! short-lived allocations became one `mmap` and one `munmap` per few allocations: on the
//! performance-budget workload about 410,000 of each, where glibc's allocator made almost
//! none, and a third of the run in the kernel's page-fault and TLB work. SQLite lets a
//! program supply its allocator with `sqlite3_config(SQLITE_CONFIG_MALLOC)` before the
//! library starts; this gives SQLite, and only SQLite, mimalloc. Rust code and the C
//! library keep musl's allocator. Builds against the system SQLite (glibc, macOS) are
//! unchanged. [`crate::sqlite_ffi::sqlite_init`] calls [`install`] before the first
//! connection.

use std::ffi::{c_int, c_long, c_void};
use std::sync::OnceLock;
use vapor_os::rusqlite;

use rusqlite::ffi;

/// mimalloc's `mi_option_arena_eager_commit`, which the binding does not name: its place
/// in `mi_option_e` in the `mimalloc.h` of [`MIMALLOC_VERSION`]. `Cargo.toml` pins the
/// binding to one release, and `tests/sqlite_alloc.rs` fails if the bundled mimalloc
/// changes, so this index is rechecked whenever it does.
pub const MI_OPTION_ARENA_EAGER_COMMIT: c_int = 4;

/// The mimalloc release `MI_OPTION_ARENA_EAGER_COMMIT` was checked against (3.3.2).
pub const MIMALLOC_VERSION: c_int = 30302;

unsafe extern "C" fn x_malloc(n: c_int) -> *mut c_void {
    unsafe { libmimalloc_sys::mi_malloc(n.max(0) as usize) }
}

unsafe extern "C" fn x_free(p: *mut c_void) {
    unsafe { libmimalloc_sys::mi_free(p) }
}

unsafe extern "C" fn x_realloc(p: *mut c_void, n: c_int) -> *mut c_void {
    unsafe { libmimalloc_sys::mi_realloc(p, n.max(0) as usize) }
}

unsafe extern "C" fn x_size(p: *mut c_void) -> c_int {
    let size = unsafe { libmimalloc_sys::mi_usable_size(p) };
    size.min(c_int::MAX as usize) as c_int
}

unsafe extern "C" fn x_roundup(n: c_int) -> c_int {
    let size = unsafe { libmimalloc_sys::mi_good_size(n.max(0) as usize) };
    size.min(c_int::MAX as usize) as c_int
}

unsafe extern "C" fn x_init(_: *mut c_void) -> c_int {
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_shutdown(_: *mut c_void) {}

/// Gives SQLite mimalloc, once, before the first connection opens. Returns SQLite's
/// answer: `SQLITE_MISUSE` means SQLite had already started, and it keeps its default.
pub fn install() -> c_int {
    static RESULT: OnceLock<c_int> = OnceLock::new();
    *RESULT.get_or_init(|| {
        // Commit arena memory as it is used rather than up front: the same speed on the
        // performance-budget workload, and about 14 MiB less peak resident memory.
        unsafe { libmimalloc_sys::mi_option_set(MI_OPTION_ARENA_EAGER_COMMIT, 0 as c_long) };
        let methods = ffi::sqlite3_mem_methods {
            xMalloc: Some(x_malloc),
            xFree: Some(x_free),
            xRealloc: Some(x_realloc),
            xSize: Some(x_size),
            xRoundup: Some(x_roundup),
            xInit: Some(x_init),
            xShutdown: Some(x_shutdown),
            pAppData: std::ptr::null_mut(),
        };
        // SQLite copies the methods during the call.
        unsafe {
            ffi::sqlite3_config(
                ffi::SQLITE_CONFIG_MALLOC,
                &methods as *const ffi::sqlite3_mem_methods,
            )
        }
    })
}
