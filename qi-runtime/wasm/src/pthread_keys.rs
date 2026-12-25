//! Thread-local key functions that Rust's std calls on wasm32-wasip1.
//!
//! std expects them in wasi-libc, but the package Debian and Ubuntu ship is from
//! 2023 and has none, so every program failed to link there with
//! `undefined symbol: pthread_key_create`. Newer wasi-libc needs a newer wasm-ld
//! than those systems have. The target has a single thread, so a plain table is
//! enough. All four must stay together: if one were missing, libc's own object
//! would be linked in and its keys would not match this table.

use std::cell::UnsafeCell;
use std::ffi::{c_int, c_uint, c_void};
use std::ptr;

const MAX_KEYS: usize = 128; // PTHREAD_KEYS_MAX
const EAGAIN: c_int = 6; // wasi errno
const EINVAL: c_int = 28; // wasi errno

type Destructor = Option<unsafe extern "C" fn(*mut c_void)>;

struct Table {
    used: [bool; MAX_KEYS],
    values: [*const c_void; MAX_KEYS],
}

struct SingleThread(UnsafeCell<Table>);

// SAFETY: wasm32-wasip1 has no threads.
unsafe impl Sync for SingleThread {}

static TABLE: SingleThread = SingleThread(UnsafeCell::new(Table {
    used: [false; MAX_KEYS],
    values: [ptr::null(); MAX_KEYS],
}));

/// Destructors are ignored: POSIX runs them when a thread exits, never on
/// process exit, and the only thread here lives as long as the process.
#[no_mangle]
pub unsafe extern "C" fn pthread_key_create(key: *mut c_uint, _destructor: Destructor) -> c_int {
    let table = &mut *TABLE.0.get();
    match table.used.iter().position(|used| !used) {
        Some(slot) => {
            table.used[slot] = true;
            table.values[slot] = ptr::null();
            *key = slot as c_uint;
            0
        }
        None => EAGAIN,
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_key_delete(key: c_uint) -> c_int {
    let table = &mut *TABLE.0.get();
    match table.used.get_mut(key as usize) {
        Some(used) if *used => {
            *used = false;
            0
        }
        _ => EINVAL,
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_setspecific(key: c_uint, value: *const c_void) -> c_int {
    let table = &mut *TABLE.0.get();
    match table.used.get(key as usize) {
        Some(true) => {
            table.values[key as usize] = value;
            0
        }
        _ => EINVAL,
    }
}

#[no_mangle]
pub unsafe extern "C" fn pthread_getspecific(key: c_uint) -> *mut c_void {
    let table = &*TABLE.0.get();
    match table.used.get(key as usize) {
        Some(true) => table.values[key as usize] as *mut c_void,
        _ => ptr::null_mut(),
    }
}
