//! Per-task key/value storage (`标准库.任务存储`).
//!
//! Every task (goroutine, coroutine, HTTP request handler) sees its own set of
//! values. A child task starts with a copy of its parent's values; later writes
//! on either side are invisible to the other.
//!
//! The current task's values live in one thread-local slot. Coroutines migrate
//! between workers, so the scheduler swaps the slot around every resume. The map
//! is behind an `Arc`, which makes inheriting it at spawn time a pointer copy.

use crate::stdlib::qi_str::rc_cstr_from_string;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::Arc;

/// Values owned by one task. `None` means empty, so tasks that never use the
/// module pay no allocation.
pub type TaskLocals = Option<Arc<HashMap<String, String>>>;

thread_local! {
    static SLOT: RefCell<TaskLocals> = const { RefCell::new(None) };
    /// Caller values saved while a coroutine ramp runs on the caller's stack.
    static RAMP_SAVED: RefCell<Vec<TaskLocals>> = const { RefCell::new(Vec::new()) };
}

/// Copy of the current task's values, to hand to a child task.
pub fn snapshot() -> TaskLocals {
    SLOT.with(|s| s.borrow().clone())
}

/// Install `next` as the current values and return the previous ones.
pub fn swap(next: TaskLocals) -> TaskLocals {
    SLOT.with(|s| std::mem::replace(&mut *s.borrow_mut(), next))
}

/// Runs a task body with its own values and restores the previous ones on drop.
/// Worker threads are reused, so without this a task would see leftovers.
pub struct TaskScope {
    prev: TaskLocals,
    prev_ramps: Vec<TaskLocals>,
}

impl TaskScope {
    pub fn enter(values: TaskLocals) -> Self {
        Self {
            prev: swap(values),
            prev_ramps: RAMP_SAVED.with(|r| std::mem::take(&mut *r.borrow_mut())),
        }
    }
}

impl Drop for TaskScope {
    fn drop(&mut self) {
        swap(self.prev.take());
        let ramps = std::mem::take(&mut self.prev_ramps);
        RAMP_SAVED.with(|r| *r.borrow_mut() = ramps);
    }
}

/// Emitted right before a coroutine ramp call. The body runs on the caller's
/// stack until its first suspension, so the caller's values are set aside.
#[no_mangle]
pub extern "C" fn qi_task_ramp_begin() {
    let saved = snapshot();
    RAMP_SAVED.with(|r| r.borrow_mut().push(saved));
}

/// Current depth of `RAMP_SAVED` on this thread (recorded by `try` frames for unwind).
pub fn ramp_depth() -> usize {
    RAMP_SAVED.with(|r| r.borrow().len())
}

/// Unwinds any unfinished coroutine ramps pushed after `depth` (e.g. when a ramp
/// throws before its first suspend) and restores the caller's task locals.
pub fn unwind_ramps_to(depth: usize) {
    let mut restored: Option<TaskLocals> = None;
    RAMP_SAVED.with(|r| {
        let mut stack = r.borrow_mut();
        while stack.len() > depth {
            restored = stack.pop();
        }
    });
    if let Some(caller) = restored {
        let _ = swap(caller);
    }
}

/// Ends the ramp: returns the coroutine's values and restores the caller's.
pub fn ramp_end() -> TaskLocals {
    match RAMP_SAVED.with(|r| r.borrow_mut().pop()) {
        Some(caller) => swap(caller),
        // Program compiled before `qi_task_ramp_begin` existed: inherit only.
        None => snapshot(),
    }
}

unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// Store a value for the current task. Returns 1.
#[no_mangle]
pub extern "C" fn qi_task_local_set(key: *const c_char, value: *const c_char) -> i64 {
    let (key, value) = unsafe { (text(key), text(value)) };
    SLOT.with(|s| {
        let mut slot = s.borrow_mut();
        Arc::make_mut(slot.get_or_insert_with(Default::default)).insert(key, value);
    });
    1
}

/// Value for the current task, or an empty string.
#[no_mangle]
pub extern "C" fn qi_task_local_get(key: *const c_char) -> *mut c_char {
    let key = unsafe { text(key) };
    let value = SLOT.with(|s| s.borrow().as_ref().and_then(|m| m.get(&key).cloned()));
    rc_cstr_from_string(value.unwrap_or_default())
}

/// 1 if the current task has a value for the key.
#[no_mangle]
pub extern "C" fn qi_task_local_has(key: *const c_char) -> i64 {
    let key = unsafe { text(key) };
    SLOT.with(|s| s.borrow().as_ref().is_some_and(|m| m.contains_key(&key))) as i64
}

/// Remove one key. Returns 1 if it existed.
#[no_mangle]
pub extern "C" fn qi_task_local_remove(key: *const c_char) -> i64 {
    let key = unsafe { text(key) };
    SLOT.with(|s| {
        let mut slot = s.borrow_mut();
        match slot.as_mut() {
            Some(m) if m.contains_key(&key) => {
                Arc::make_mut(m).remove(&key);
                1
            }
            _ => 0,
        }
    })
}

/// Remove every value of the current task. Returns 1.
#[no_mangle]
pub extern "C" fn qi_task_local_clear() -> i64 {
    swap(None);
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(k: &str, v: &str) {
        SLOT.with(|s| {
            Arc::make_mut(s.borrow_mut().get_or_insert_with(Default::default))
                .insert(k.into(), v.into());
        });
    }
    fn get(k: &str) -> Option<String> {
        SLOT.with(|s| s.borrow().as_ref().and_then(|m| m.get(k).cloned()))
    }

    #[test]
    fn child_inherits_but_does_not_write_back() {
        swap(None);
        put("id", "parent");
        let inherited = snapshot();
        {
            let _scope = TaskScope::enter(inherited);
            assert_eq!(get("id").as_deref(), Some("parent"));
            put("id", "child");
        }
        assert_eq!(get("id").as_deref(), Some("parent"));
    }

    #[test]
    fn ramp_writes_stay_with_the_coroutine() {
        swap(None);
        put("id", "caller");
        qi_task_ramp_begin();
        put("id", "coroutine");
        let locals = ramp_end();
        assert_eq!(get("id").as_deref(), Some("caller"));
        assert_eq!(locals.unwrap().get("id").unwrap(), "coroutine");
    }

    #[test]
    fn empty_scope_hides_leftovers() {
        swap(None);
        put("id", "old request");
        {
            let _scope = TaskScope::enter(None);
            assert_eq!(get("id"), None);
        }
        assert_eq!(get("id").as_deref(), Some("old request"));
    }
}
