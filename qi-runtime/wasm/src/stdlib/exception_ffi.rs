//! Exception runtime for WebAssembly (`尝试 / 捕获 / 最终 / 抛出`).
//!
//! Backed by finalized W3C WebAssembly Exception Handling (`try_table` + `exnref`) via
//! LLVM's `-wasm-enable-sjlj -wasm-use-legacy-eh=false`. The compiled Qi `.o` provides
//! the `__c_longjmp` tag and `__wasm_longjmp`, while this module provides the frame stack,
//! `__wasm_setjmp`, `__wasm_setjmp_test`, and `qi_exc_*` runtime entry points on stable Rust.

#![allow(non_snake_case)]

use std::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};
use std::cell::RefCell;
use std::ffi::CStr;
use std::os::raw::c_char;

/// Size of the Wasm SjLj frame buffer (stores `[func_invocation_id: u32, label: u32]` + spare).
const WASM_JMP_BUF_SIZE: usize = 32;

#[repr(C)]
struct WasmJmpBuf {
    func_invocation_id: usize,
    label: u32,
}

extern "C" {
    /// Emitted in module inline assembly by `qi-compiler` for Wasm targets.
    fn __wasm_longjmp(env: *mut u8, val: i32) -> !;
    /// Emitted by `qi-compiler` for Wasm targets so `coro.rs` can catch Qi throws via Wasm EH.
    fn qi_wasm_try_call(
        f: extern "C" fn(*mut std::os::raw::c_void),
        arg: *mut std::os::raw::c_void,
        buf: *mut u8,
    ) -> i32;
}

thread_local! {
    /// Active `尝试` frame stack: `(jmp_buf_ptr, task_local_ramp_depth)`.
    static EXC_STACK: RefCell<Vec<(*mut u8, usize)>> = const { RefCell::new(Vec::new()) };
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
    static GOROUTINE_ERRORS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn frame_layout() -> Layout {
    Layout::from_size_align(WASM_JMP_BUF_SIZE, 8).expect("wasm jmp_buf layout")
}

/// Called by LLVM's Wasm SjLj pass at `setjmp` sites.
#[no_mangle]
pub unsafe extern "C" fn __wasm_setjmp(env: *mut u8, label: u32, func_invocation_id: *const u32) {
    if env.is_null() {
        return;
    }
    let buf = env as *mut WasmJmpBuf;
    (*buf).func_invocation_id = func_invocation_id as usize;
    (*buf).label = label;
}

/// Called by LLVM's Wasm SjLj catchpad to test whether a caught `__c_longjmp` targets this frame.
#[no_mangle]
pub unsafe extern "C" fn __wasm_setjmp_test(env: *const u8, func_invocation_id: *const u32) -> u32 {
    if env.is_null() {
        return 0;
    }
    let buf = env as *const WasmJmpBuf;
    if (*buf).func_invocation_id == func_invocation_id as usize {
        (*buf).label
    } else {
        0
    }
}

/// Allocates a Wasm SjLj buffer and pushes it onto the active exception frame stack.
#[no_mangle]
pub extern "C" fn qi_exc_alloc_frame() -> *mut u8 {
    let layout = frame_layout();
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() {
        handle_alloc_error(layout);
    }
    let depth = crate::stdlib::task_local_ffi::ramp_depth();
    EXC_STACK.with(|s| s.borrow_mut().push((ptr, depth)));
    ptr
}

/// Pops and frees the top exception frame on normal `try` exit or upon entering `catch`.
#[no_mangle]
pub extern "C" fn qi_exc_pop() {
    let popped = EXC_STACK.with(|s| s.borrow_mut().pop().map(|(ptr, _)| ptr));
    if let Some(ptr) = popped {
        unsafe { dealloc(ptr, frame_layout()) };
    }
}

/// Stages the error message into thread-local storage without unwinding yet.
#[no_mangle]
pub extern "C" fn qi_exc_stage(msg: *const c_char) {
    let s = if msg.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(msg) }
            .to_string_lossy()
            .into_owned()
    };
    LAST_ERROR.with(|e| *e.borrow_mut() = s);
}

fn throw_with() -> ! {
    // Peek top frame without allocating any heap locals before `__wasm_longjmp`.
    let top = EXC_STACK.with(|s| s.borrow().last().copied());
    if let Some((ptr, ramp_depth)) = top {
        crate::stdlib::task_local_ffi::unwind_ramps_to(ramp_depth);
        unsafe { __wasm_longjmp(ptr, 1) }
    }
    let msg = LAST_ERROR.with(|e| e.borrow().clone());
    eprintln!("未捕获的异常: {}", msg);
    std::process::exit(1)
}

#[no_mangle]
pub extern "C-unwind" fn qi_exc_throw_staged() -> ! {
    throw_with()
}

#[no_mangle]
pub extern "C-unwind" fn qi_exc_throw(msg: *const c_char) -> ! {
    qi_exc_stage(msg);
    throw_with()
}

/// Returns the staged exception message as an owned RC string.
#[no_mangle]
pub extern "C" fn qi_exc_message() -> *mut c_char {
    let s = LAST_ERROR.with(|e| e.borrow().clone());
    crate::stdlib::qi_str::rc_cstr_from_string(s)
}

#[no_mangle]
pub extern "C" fn qi_exc_clear() {
    LAST_ERROR.with(|e| e.borrow_mut().clear());
}

#[no_mangle]
pub extern "C" fn qi_exc_free_message(s: *mut c_char) {
    crate::stdlib::qi_str::rc_cstr_release(s);
}

/// Runs `f(arg)` under an isolated Wasm EH frame (for `coro.rs` coroutine resume).
pub(crate) fn run_catching_qi_exception(
    f: extern "C" fn(*mut std::os::raw::c_void),
    arg: *mut std::os::raw::c_void,
) -> Option<String> {
    let saved_stack = EXC_STACK.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let saved_err = LAST_ERROR.with(|e| std::mem::take(&mut *e.borrow_mut()));

    let mut stack_buf = [0u8; WASM_JMP_BUF_SIZE];
    let ptr = stack_buf.as_mut_ptr();
    let depth = crate::stdlib::task_local_ffi::ramp_depth();
    EXC_STACK.with(|s| s.borrow_mut().push((ptr, depth)));

    let threw = unsafe { qi_wasm_try_call(f, arg, ptr) } != 0;

    EXC_STACK.with(|s| {
        let mut stack = s.borrow_mut();
        if let Some(pos) = stack.iter().rposition(|&(p, _)| p == ptr) {
            stack.remove(pos);
        }
        for (leaked_ptr, _) in stack.drain(..) {
            unsafe { dealloc(leaked_ptr, frame_layout()) };
        }
        *stack = saved_stack;
    });

    let err = if threw {
        Some(LAST_ERROR.with(|e| std::mem::take(&mut *e.borrow_mut())))
    } else {
        None
    };
    LAST_ERROR.with(|e| *e.borrow_mut() = saved_err);
    err
}

/// Stages an owned Rust `String` without leaking on `__wasm_longjmp`.
pub(crate) fn throw_string_no_leak(err: String) -> ! {
    LAST_ERROR.with(|e| *e.borrow_mut() = err);
    throw_with()
}

// ── Goroutine compatibility hooks ────────────────────────────────────────

pub fn install_qi_panic_hook() {}

pub struct GoroutineGuard;
impl GoroutineGuard {
    pub fn new() -> Self {
        GoroutineGuard
    }
}
impl Default for GoroutineGuard {
    fn default() -> Self {
        Self::new()
    }
}

pub fn goroutine_panic_message(payload: Box<dyn std::any::Any + Send>) -> (String, bool) {
    if let Some(s) = payload.downcast_ref::<String>() {
        (s.clone(), false)
    } else if let Some(s) = payload.downcast_ref::<&str>() {
        ((*s).to_string(), false)
    } else {
        ("goroutine panic".to_string(), false)
    }
}

pub fn record_goroutine_exception(msg: String) {
    GOROUTINE_ERRORS.with(|q| q.borrow_mut().push(msg));
}

#[no_mangle]
pub extern "C" fn qi_exc_goroutine_count() -> i64 {
    GOROUTINE_ERRORS.with(|q| q.borrow().len() as i64)
}

#[no_mangle]
pub extern "C" fn qi_exc_goroutine_take() -> *mut c_char {
    let next = GOROUTINE_ERRORS.with(|q| {
        let mut q = q.borrow_mut();
        if q.is_empty() {
            None
        } else {
            Some(q.remove(0))
        }
    });
    match next {
        Some(s) => crate::stdlib::qi_str::rc_cstr_from_string(s),
        None => crate::stdlib::qi_str::rc_cstr_from_str(""),
    }
}
