//! 列表数据结构模块 (List Data Structure Module)
//!
//! 提供动态数组（列表）功能，支持整数、浮点数和字符串类型
//! Provides dynamic array (list) functionality for integers, floats, and strings

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::os::raw::{c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

// 列表类型枚举
enum ListValue {
    Integer(Vec<i64>),
    Float(Vec<f64>),
    String(Vec<String>),
    Pointer(Vec<usize>),
}

/// 句柄 id 的轻哈希器（id 由 NEXT_LIST_ID 自增发放，免 SipHash 开销）。
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(8) ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

type ListRegistry = HashMap<u64, ListValue, BuildHasherDefault<IdHasher>>;

// 全局列表存储（读写锁：get/size/contains/index_of 走并发读锁，写操作走写锁）
static LISTS: RwLock<Option<ListRegistry>> = RwLock::new(None);
// 原子句柄计数器（真并发下 static mut 竞态会发重复句柄 → 堆损坏）
static NEXT_LIST_ID: AtomicU64 = AtomicU64::new(1);

/// 获取下一个列表 ID（原子，真并发安全）
fn next_list_id() -> u64 {
    NEXT_LIST_ID.fetch_add(1, Ordering::Relaxed)
}

fn register_list(value: ListValue) -> i64 {
    let id = next_list_id();
    let mut lists = LISTS.write().unwrap_or_else(|e| e.into_inner());
    lists
        .get_or_insert_with(ListRegistry::default)
        .insert(id, value);
    id as i64
}

/// 内部批量建字符串列表（供 `qi_string_split` 一次加锁完成，免逐项加锁与 CString 往返）。
pub(crate) fn create_string_list_from_vec(items: Vec<String>) -> i64 {
    register_list(ListValue::String(items))
}

#[inline]
fn with_list<R>(list_id: i64, f: impl FnOnce(&ListValue) -> R) -> Option<R> {
    if list_id <= 0 {
        return None;
    }
    let lists = LISTS.read().unwrap_or_else(|e| e.into_inner());
    lists.as_ref()?.get(&(list_id as u64)).map(f)
}

#[inline]
fn with_list_mut<R>(list_id: i64, f: impl FnOnce(&mut ListValue) -> R) -> Option<R> {
    if list_id <= 0 {
        return None;
    }
    let mut lists = LISTS.write().unwrap_or_else(|e| e.into_inner());
    lists.as_mut()?.get_mut(&(list_id as u64)).map(f)
}

// ============================================================================
// 整数列表 (Integer List)
// ============================================================================

/// 创建整数列表
#[no_mangle]
pub extern "C" fn qi_list_int_create() -> i64 {
    register_list(ListValue::Integer(Vec::new()))
}

/// 向整数列表添加元素
#[no_mangle]
pub extern "C" fn qi_list_int_push(list_id: i64, value: i64) -> i64 {
    with_list_mut(list_id, |v| {
        if let ListValue::Integer(list) = v {
            list.push(value);
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 从整数列表获取元素
#[no_mangle]
pub extern "C" fn qi_list_int_get(list_id: i64, index: i64) -> i64 {
    if index < 0 {
        return 0;
    }
    with_list(list_id, |v| {
        if let ListValue::Integer(list) = v {
            list.get(index as usize).copied().unwrap_or(0)
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 设置整数列表元素
#[no_mangle]
pub extern "C" fn qi_list_int_set(list_id: i64, index: i64, value: i64) -> i64 {
    if index < 0 {
        return 0;
    }
    with_list_mut(list_id, |v| {
        if let ListValue::Integer(list) = v {
            if let Some(slot) = list.get_mut(index as usize) {
                *slot = value;
                return 1;
            }
        }
        0
    })
    .unwrap_or(0)
}

/// 获取整数列表大小
#[no_mangle]
pub extern "C" fn qi_list_int_size(list_id: i64) -> i64 {
    with_list(list_id, |v| {
        if let ListValue::Integer(list) = v {
            list.len() as i64
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 弹出整数列表最后一个元素
#[no_mangle]
pub extern "C" fn qi_list_int_pop(list_id: i64) -> i64 {
    with_list_mut(list_id, |v| {
        if let ListValue::Integer(list) = v {
            list.pop().unwrap_or(0)
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 清空整数列表
#[no_mangle]
pub extern "C" fn qi_list_int_clear(list_id: i64) -> i64 {
    with_list_mut(list_id, |v| {
        if let ListValue::Integer(list) = v {
            list.clear();
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 删除整数列表指定位置元素
#[no_mangle]
pub extern "C" fn qi_list_int_remove(list_id: i64, index: i64) -> i64 {
    if index < 0 {
        return 0;
    }
    with_list_mut(list_id, |v| {
        if let ListValue::Integer(list) = v {
            if (index as usize) < list.len() {
                list.remove(index as usize);
                return 1;
            }
        }
        0
    })
    .unwrap_or(0)
}

/// 在整数列表指定位置插入元素
#[no_mangle]
pub extern "C" fn qi_list_int_insert(list_id: i64, index: i64, value: i64) -> i64 {
    if index < 0 {
        return 0;
    }
    with_list_mut(list_id, |v| {
        if let ListValue::Integer(list) = v {
            if (index as usize) <= list.len() {
                list.insert(index as usize, value);
                return 1;
            }
        }
        0
    })
    .unwrap_or(0)
}

/// 检查整数列表是否包含某元素
#[no_mangle]
pub extern "C" fn qi_list_int_contains(list_id: i64, value: i64) -> i64 {
    with_list(list_id, |v| {
        if let ListValue::Integer(list) = v {
            i64::from(list.contains(&value))
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 查找整数在列表中的索引
#[no_mangle]
pub extern "C" fn qi_list_int_index_of(list_id: i64, value: i64) -> i64 {
    with_list(list_id, |v| {
        if let ListValue::Integer(list) = v {
            list.iter()
                .position(|&item| item == value)
                .map_or(-1, |i| i as i64)
        } else {
            -1
        }
    })
    .unwrap_or(-1)
}

// ============================================================================
// 浮点数列表 (Float List)
// ============================================================================

/// 创建浮点数列表
#[no_mangle]
pub extern "C" fn qi_list_float_create() -> i64 {
    register_list(ListValue::Float(Vec::new()))
}

/// 向浮点数列表添加元素
#[no_mangle]
pub extern "C" fn qi_list_float_push(list_id: i64, value: f64) -> i64 {
    with_list_mut(list_id, |v| {
        if let ListValue::Float(list) = v {
            list.push(value);
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 从浮点数列表获取元素
#[no_mangle]
pub extern "C" fn qi_list_float_get(list_id: i64, index: i64) -> f64 {
    if index < 0 {
        return 0.0;
    }
    with_list(list_id, |v| {
        if let ListValue::Float(list) = v {
            list.get(index as usize).copied().unwrap_or(0.0)
        } else {
            0.0
        }
    })
    .unwrap_or(0.0)
}

/// 获取浮点数列表大小
#[no_mangle]
pub extern "C" fn qi_list_float_size(list_id: i64) -> i64 {
    with_list(list_id, |v| {
        if let ListValue::Float(list) = v {
            list.len() as i64
        } else {
            0
        }
    })
    .unwrap_or(0)
}

// ============================================================================
// 字符串列表 (String List)
// ============================================================================

/// 创建字符串列表
#[no_mangle]
pub extern "C" fn qi_list_string_create() -> i64 {
    register_list(ListValue::String(Vec::new()))
}

/// 运行时内部建字符串列表用这个，不要拿 `CString` 去调 [`qi_list_string_push`]：
/// 它按 RC 串读指针前 24 字节的 header，裸 C 串前面可能是未映射的内存。
pub(crate) fn string_list(items: impl IntoIterator<Item = String>) -> i64 {
    register_list(ListValue::String(items.into_iter().collect()))
}

/// 向字符串列表添加元素
#[no_mangle]
pub extern "C" fn qi_list_string_push(list_id: i64, value: *const c_char) -> i64 {
    if list_id <= 0 || value.is_null() {
        return 0;
    }

    let Some(s) = (unsafe { crate::stdlib::qi_str::rc_cstr_as_str_opt(value) }) else {
        return 0;
    };
    let rust_str = s.to_owned();

    with_list_mut(list_id, |v| {
        if let ListValue::String(list) = v {
            list.push(rust_str);
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 字符串列表 → `数组<字符串>`（新数组，元素是新 RC 串）。
///
/// 补的是一个很硌人的缺口：`分割`、数据库查询、`列表库` 攒出来的都是**列表句柄**
/// （一个整数），而 `对于 x 在 y` 和 HTML 模板的 `对于={项 在 表}` 要的是
/// `数组<字符串>`。以前只能一个个 获取字符串 手抄进定长数组，或者干脆写错 ——
/// 把列表句柄直接丢给 对于，循环体一次都不进，还不报错。
#[no_mangle]
pub extern "C" fn qi_list_string_to_array(list_id: i64) -> *mut std::os::raw::c_void {
    let slot: Vec<i64> = with_list(list_id, |v| match v {
        ListValue::String(list) => list
            .iter()
            .map(|s| crate::stdlib::qi_str::rc_cstr_from_str(s) as i64)
            .collect(),
        _ => Vec::new(),
    })
    .unwrap_or_default();
    // 布局与 JSON 的 字段字符串数组 一致：第 0 个 i64 是长度，后面依次是元素指针
    let n = slot.len();
    let p = super::rc_obj::qi_obj_alloc(((n + 1) * 8) as i64);
    unsafe {
        *(p as *mut i64) = n as i64;
        std::ptr::copy_nonoverlapping(slot.as_ptr(), (p as *mut i64).add(1), n);
    }
    p as *mut std::os::raw::c_void
}

/// 从字符串列表获取元素
#[no_mangle]
pub extern "C" fn qi_list_string_get(list_id: i64, index: i64) -> *mut c_char {
    if index < 0 {
        return std::ptr::null_mut();
    }
    with_list(list_id, |v| {
        if let ListValue::String(list) = v {
            if let Some(s) = list.get(index as usize) {
                return crate::stdlib::qi_str::rc_cstr_from_str(s);
            }
        }
        std::ptr::null_mut()
    })
    .unwrap_or(std::ptr::null_mut())
}

/// 获取字符串列表大小
#[no_mangle]
pub extern "C" fn qi_list_string_size(list_id: i64) -> i64 {
    with_list(list_id, |v| {
        if let ListValue::String(list) = v {
            list.len() as i64
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 清空浮点列表（与 qi_list_int_clear 对齐：成功 1，句柄无效或类型不符 0）
#[no_mangle]
pub extern "C" fn qi_list_float_clear(list_id: i64) -> i64 {
    with_list_mut(list_id, |v| {
        if let ListValue::Float(list) = v {
            list.clear();
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 清空字符串列表（同上）
#[no_mangle]
pub extern "C" fn qi_list_string_clear(list_id: i64) -> i64 {
    with_list_mut(list_id, |v| {
        if let ListValue::String(list) = v {
            list.clear();
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

// ============================================================================
// 指针列表 (Pointer List)
// ============================================================================

/// 创建指针列表
#[no_mangle]
pub extern "C" fn qi_list_ptr_create() -> i64 {
    register_list(ListValue::Pointer(Vec::new()))
}

/// 向指针列表添加元素
#[no_mangle]
pub extern "C" fn qi_list_ptr_push(list_id: i64, value: *mut c_void) -> i64 {
    with_list_mut(list_id, |v| {
        if let ListValue::Pointer(list) = v {
            list.push(value as usize);
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// 从指针列表获取元素
#[no_mangle]
pub extern "C" fn qi_list_ptr_get(list_id: i64, index: i64) -> *mut c_void {
    if index < 0 {
        return std::ptr::null_mut();
    }
    with_list(list_id, |v| {
        if let ListValue::Pointer(list) = v {
            list.get(index as usize)
                .map_or(std::ptr::null_mut(), |&p| p as *mut c_void)
        } else {
            std::ptr::null_mut()
        }
    })
    .unwrap_or(std::ptr::null_mut())
}

/// 设置指针列表元素
#[no_mangle]
pub extern "C" fn qi_list_ptr_set(list_id: i64, index: i64, value: *mut c_void) -> i64 {
    if index < 0 {
        return 0;
    }
    with_list_mut(list_id, |v| {
        if let ListValue::Pointer(list) = v {
            if let Some(slot) = list.get_mut(index as usize) {
                *slot = value as usize;
                return 1;
            }
        }
        0
    })
    .unwrap_or(0)
}

/// 获取指针列表大小
#[no_mangle]
pub extern "C" fn qi_list_ptr_size(list_id: i64) -> i64 {
    with_list(list_id, |v| {
        if let ListValue::Pointer(list) = v {
            list.len() as i64
        } else {
            0
        }
    })
    .unwrap_or(0)
}

// ============================================================================
// 通用操作 (Generic Operations)
// ============================================================================

/// 释放列表
#[no_mangle]
pub extern "C" fn qi_list_free(list_id: i64) -> i64 {
    if list_id <= 0 {
        return 0;
    }

    let mut lists = LISTS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(ref mut map) = *lists {
        map.remove(&(list_id as u64));
        return 1;
    }
    0
}

/// 释放字符串（header-aware：qi_list_string_get 返回的是 rc_cstr）
#[no_mangle]
pub extern "C" fn qi_list_free_string(s: *mut c_char) {
    crate::stdlib::qi_str::rc_cstr_release(s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_integer_list() {
        let list_id = qi_list_int_create();
        assert!(list_id > 0);

        assert_eq!(qi_list_int_push(list_id, 10), 1);
        assert_eq!(qi_list_int_push(list_id, 20), 1);
        assert_eq!(qi_list_int_push(list_id, 30), 1);

        assert_eq!(qi_list_int_size(list_id), 3);
        assert_eq!(qi_list_int_get(list_id, 0), 10);
        assert_eq!(qi_list_int_get(list_id, 1), 20);
        assert_eq!(qi_list_int_get(list_id, 2), 30);

        assert_eq!(qi_list_int_contains(list_id, 20), 1);
        assert_eq!(qi_list_int_contains(list_id, 99), 0);

        assert_eq!(qi_list_free(list_id), 1);
    }
}
