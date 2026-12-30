//! 语言级泛型 `字典<K, V>` 的 RC 运行时实现。
//!
//! 内存布局与 `qi_str::BufHeader` / `rc_obj::ObjHeader` / `closure_ffi::CloHeader` 同形：
//! `ptr - 24` 处存放 24 字节 RC 头（`magic = QI_DICT_MAGIC`, `refcount`, `flags`），
//! 与字符串/对象/闭包跨 magic 互认，并接入 `QI_RC_REPORT=1` 的 `LIVE_OBJS` 活跃计数。
//!
//! - 键支持字符串（UTF-8 内容哈希与比较，查/删零堆分配）和 64 位标量位模式（整数/浮点/布尔）。
//! - 值统一按 64 位槽存储；若 `val_is_rc != 0`，写入时先 retain 新值再 release 被覆写的旧值
//!   （自赋值安全），删除/清空/引用归零时经 `val_dtor`（若提供）或 `qi_rc_release_any` 级联释放。

#![allow(non_snake_case)]

use ahash::RandomState;
use hashbrown::hash_map::RawEntryMut;
use hashbrown::HashMap;
use std::borrow::Borrow;
use std::ffi::{c_void, CStr};
use std::hash::{BuildHasher, Hash, Hasher};
use std::os::raw::c_char;
use std::sync::atomic::{fence, AtomicI64, AtomicU64, Ordering};

use super::qi_str::{rc_cstr_as_str, rc_cstr_from_str, IMMORTAL_RC, QI_STR_MAGIC};
use super::rc_obj::{
    diag_dict_alloc, diag_dict_free, mem_prof_enabled, qi_obj_alloc, qi_obj_retain,
    qi_rc_release_any, record_typed_realloc,
};

/// 字典 RC 对象识别 magic —— "QIDICT1"（≠ STR/OBJ/CLO magic）。
pub const QI_DICT_MAGIC: u64 = 0x5149_4449_4354_0001;

const HEADER_SIZE: usize = 24;

#[repr(C)]
struct DictHeader {
    magic: u64,
    refcount: AtomicI64,
    flags: i64,
}

const _: () = assert!(std::mem::size_of::<DictHeader>() == HEADER_SIZE);

/// 静态不朽空字符串 `""`（用于 `字典<K, 字符串>` 缺键下标读取的 BORROWED 返回值）。
#[repr(C)]
struct ImmortalEmptyStr {
    magic: u64,
    refcount: i64,
    capacity: i64,
    nul: u8,
}

static IMMORTAL_EMPTY_STR: ImmortalEmptyStr = ImmortalEmptyStr {
    magic: QI_STR_MAGIC,
    refcount: IMMORTAL_RC,
    capacity: 0,
    nul: 0,
};

#[inline]
fn immortal_empty_str_ptr() -> *const u8 {
    &IMMORTAL_EMPTY_STR.nul as *const u8
}

type ValDtor = extern "C" fn(*mut u8);

/// 短键内联上限（字节）：15 字节 + 1 字节长度 = 16，枚举整体 24 字节，与 String 同大。
/// ≤15 字节的字符串键（如 `"k123456"` / 字段名 / JSON 键）零堆分配、零指针跳转。
const INLINE_KEY_CAP: usize = 15;

enum DictKey {
    Inline { len: u8, buf: [u8; INLINE_KEY_CAP] },
    Heap(Box<str>),
}

impl DictKey {
    #[inline(always)]
    fn as_str(&self) -> &str {
        match self {
            DictKey::Inline { len, buf } => unsafe {
                std::str::from_utf8_unchecked(buf.get_unchecked(..*len as usize))
            },
            DictKey::Heap(s) => s,
        }
    }
}

impl From<&str> for DictKey {
    #[inline(always)]
    fn from(s: &str) -> Self {
        if s.len() <= INLINE_KEY_CAP {
            let mut buf = [0u8; INLINE_KEY_CAP];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            DictKey::Inline {
                len: s.len() as u8,
                buf,
            }
        } else {
            DictKey::Heap(s.into())
        }
    }
}

impl PartialEq for DictKey {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for DictKey {}

impl Hash for DictKey {
    #[inline(always)]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state)
    }
}

impl Borrow<str> for DictKey {
    #[inline(always)]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

enum DictStorage {
    Str(HashMap<DictKey, i64, RandomState>),
    Int(HashMap<i64, i64, RandomState>),
}

struct QiDict {
    storage: DictStorage,
    val_is_rc: bool,
    val_dtor: Option<ValDtor>,
    version: AccessVersion,
}

/// Detects unsynchronized concurrent access, like Go's "concurrent map writes" check.
///
/// Odd means a write is in progress; every finished write leaves a new even value.
/// - Writers claim the dictionary with a CAS before touching it, so overlapping writers
///   are always caught before they can corrupt the table.
/// - Readers only compare the version before and after, which keeps reads cheap. That makes
///   read/write detection best effort: a racing read is reported after it has happened.
struct AccessVersion(AtomicU64);

impl AccessVersion {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Claims write access; returns the version to pass to `end_write`, or `None` on a race.
    #[inline(always)]
    fn try_begin_write(&self) -> Option<u64> {
        let v = self.0.load(Ordering::Relaxed);
        if v & 1 != 0 {
            return None;
        }
        self.0
            .compare_exchange(v, v.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed)
            .ok()
    }

    #[inline(always)]
    fn end_write(&self, begun: u64) {
        self.0.store(begun.wrapping_add(2), Ordering::Release);
    }

    /// Returns the current version, or `None` while a write is in progress.
    #[inline(always)]
    fn try_begin_read(&self) -> Option<u64> {
        let v = self.0.load(Ordering::Acquire);
        (v & 1 == 0).then_some(v)
    }

    /// True if no write started since `begun`.
    #[inline(always)]
    fn read_is_valid(&self, begun: u64) -> bool {
        fence(Ordering::Acquire);
        self.0.load(Ordering::Relaxed) == begun
    }
}

/// Reports a dictionary race and aborts. Not a catchable `抛出`: inside a goroutine that would
/// only be recorded, and the program would carry on with missing data.
#[cold]
#[inline(never)]
fn fatal_concurrent_access(message: &str) -> ! {
    eprintln!("[qi] 致命错误: {}", message);
    eprintln!("  提示：用 `标准库.同步` 的 创建锁/加锁/解锁 保护这个字典，或用通道把修改交给一个任务来做。");
    #[cfg(not(target_arch = "wasm32"))]
    {
        let backtrace_off = std::env::var("QI_BACKTRACE")
            .is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false"));
        if !backtrace_off {
            let bt = super::backtrace_ffi::capture_demangled_backtrace();
            if !bt.trim().is_empty() {
                eprintln!("[qi] 调用栈（已还原中文符号）:\n{}", bt);
            }
        }
    }
    std::process::abort();
}

/// RAII guard that guarantees `end_write` runs even if `f` unwinds.
struct WriteGuard {
    version: *const AccessVersion,
    begun: u64,
}

impl Drop for WriteGuard {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe { (*self.version).end_write(self.begun) };
    }
}

/// Runs `f` with exclusive write access to the dictionary, aborting on a race.
///
/// # Safety
/// `p` must point to a live `QiDict`.
#[inline(always)]
unsafe fn with_write<R>(p: *mut u8, f: impl FnOnce(&mut QiDict) -> R) -> R {
    // Claim through a raw field pointer: no `&mut QiDict` may exist before the claim succeeds.
    let version = std::ptr::addr_of!((*(p as *const QiDict)).version);
    let Some(begun) = (*version).try_begin_write() else {
        fatal_concurrent_access("多个任务同时修改同一个字典");
    };
    let _guard = WriteGuard { version, begun };
    let dict = &mut *(p as *mut QiDict);
    let bytes_before = mem_prof_enabled().then(|| dict.bytes());
    let result = f(dict);
    if bytes_before.is_some_and(|before| before != dict.bytes()) {
        record_typed_realloc(p as usize, p as usize, dict.bytes() as i64);
    }
    result
}

/// Runs the read `f`, aborting if a write overlapped it.
///
/// # Safety
/// `p` must point to a live `QiDict`.
#[inline(always)]
unsafe fn with_read<R>(p: *const u8, f: impl FnOnce(&QiDict) -> R) -> R {
    const RACE: &str = "一个任务正在修改字典，另一个任务同时在读它";
    let version = std::ptr::addr_of!((*(p as *const QiDict)).version);
    let Some(begun) = (*version).try_begin_read() else {
        fatal_concurrent_access(RACE);
    };
    let result = f(&*(p as *const QiDict));
    if !(*version).read_is_valid(begun) {
        fatal_concurrent_access(RACE);
    }
    result
}

impl QiDict {
    /// Memory held by the dictionary and its table, for the memory profiler. String keys
    /// longer than [`INLINE_KEY_CAP`] live in separate allocations that are not counted.
    fn bytes(&self) -> usize {
        std::mem::size_of::<QiDictAlloc>()
            + match &self.storage {
                DictStorage::Str(map) => map.allocation_size(),
                DictStorage::Int(map) => map.allocation_size(),
            }
    }

    #[inline]
    fn retain_val(&self, v: i64) {
        if self.val_is_rc && v != 0 {
            qi_obj_retain(v as usize as *const u8);
        }
    }

    #[inline]
    fn release_val(&self, v: i64) {
        if self.val_is_rc && v != 0 {
            let p = v as usize as *mut u8;
            if let Some(dtor) = self.val_dtor {
                dtor(p);
            } else {
                qi_rc_release_any(p);
            }
        }
    }

    fn clear_entries(&mut self) {
        if self.val_is_rc {
            match &mut self.storage {
                DictStorage::Str(map) => {
                    for (_, v) in map.drain() {
                        if v != 0 {
                            let p = v as usize as *mut u8;
                            if let Some(dtor) = self.val_dtor {
                                dtor(p);
                            } else {
                                qi_rc_release_any(p);
                            }
                        }
                    }
                }
                DictStorage::Int(map) => {
                    for (_, v) in map.drain() {
                        if v != 0 {
                            let p = v as usize as *mut u8;
                            if let Some(dtor) = self.val_dtor {
                                dtor(p);
                            } else {
                                qi_rc_release_any(p);
                            }
                        }
                    }
                }
            }
        } else {
            match &mut self.storage {
                DictStorage::Str(map) => map.clear(),
                DictStorage::Int(map) => map.clear(),
            }
        }
    }
}

impl Drop for QiDict {
    fn drop(&mut self) {
        self.clear_entries();
    }
}

#[repr(C)]
struct QiDictAlloc {
    header: DictHeader,
    inner: QiDict,
}

const _: () = assert!(std::mem::offset_of!(QiDictAlloc, inner) == HEADER_SIZE);

#[inline]
unsafe fn alloc_of_mut(data: *mut u8) -> *mut QiDictAlloc {
    data.sub(HEADER_SIZE) as *mut QiDictAlloc
}

#[inline]
unsafe fn alloc_of(data: *const u8) -> *const QiDictAlloc {
    data.sub(HEADER_SIZE) as *const QiDictAlloc
}

#[inline(always)]
unsafe fn read_key_str<'a>(key: i64) -> &'a str {
    let ptr = key as usize as *const c_char;
    if ptr.is_null() {
        return "";
    }
    CStr::from_ptr(ptr).to_str().unwrap_or("")
}

#[inline(always)]
unsafe fn read_key_rc_str<'a>(key: i64) -> &'a str {
    let ptr = key as usize as *const c_char;
    rc_cstr_as_str(ptr)
}

#[inline(always)]
fn dict_set_str(map: &mut HashMap<DictKey, i64, RandomState>, k: &str, val: i64) -> Option<i64> {
    let hash = BuildHasher::hash_one(map.hasher(), k);
    match map.raw_entry_mut().from_key_hashed_nocheck(hash, k) {
        RawEntryMut::Occupied(mut e) => {
            let prev = *e.get();
            *e.get_mut() = val;
            Some(prev)
        }
        RawEntryMut::Vacant(e) => {
            e.insert_hashed_nocheck(hash, DictKey::from(k), val);
            None
        }
    }
}

/// 内部 retain（调用方已验过 QI_DICT_MAGIC）。
///
/// # Safety
/// `data - 24` 处必须是合法的 `QiDictAlloc`。
pub(crate) unsafe fn dict_retain_raw(data: *const u8) {
    let h = &(*alloc_of(data)).header;
    if h.refcount.load(Ordering::Relaxed) >= IMMORTAL_RC {
        return;
    }
    h.refcount.fetch_add(1, Ordering::Relaxed);
}

/// 内部 release（调用方已验过 QI_DICT_MAGIC）：归零时 drop 整个字典及所有 RC 值。
///
/// # Safety
/// 同 [`dict_retain_raw`]。
pub(crate) unsafe fn dict_release_raw(data: *const u8) {
    let raw = alloc_of_mut(data as *mut u8);
    let h = &(*raw).header;
    if super::rc_obj::weak_try_begin_destroy(data, &h.refcount) {
        diag_dict_free(data);
        drop(Box::from_raw(raw));
    }
}

/// 新建一个 RC 管理的泛型字典（refcount = 1）。
/// - `key_is_str != 0`: 字符串键；否则 64 位标量键。
/// - `val_is_rc != 0`: 值受 RC 管理。
/// - `val_dtor`: 可选类型化值释放函数 `void (*)(void*)`；为 null 时回退 `qi_rc_release_any`。
#[no_mangle]
pub extern "C" fn qi_dict_new(key_is_str: i64, val_is_rc: i64, val_dtor: *const c_void) -> *mut u8 {
    let storage = if key_is_str != 0 {
        DictStorage::Str(HashMap::with_hasher(RandomState::new()))
    } else {
        DictStorage::Int(HashMap::with_hasher(RandomState::new()))
    };
    let dtor: Option<ValDtor> = if val_dtor.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*const c_void, ValDtor>(val_dtor) })
    };
    let boxed = Box::new(QiDictAlloc {
        header: DictHeader {
            magic: QI_DICT_MAGIC,
            refcount: AtomicI64::new(1),
            flags: 0,
        },
        inner: QiDict {
            storage,
            val_is_rc: val_is_rc != 0,
            val_dtor: dtor,
            version: AccessVersion::new(),
        },
    });
    // Nothing in the program calls the debugger hook; this keeps the linker from dropping it.
    std::hint::black_box(qi_dbg_dict_entries as unsafe extern "C" fn(*const u8, u64) -> *const u64);
    let raw = Box::into_raw(boxed);
    let data = unsafe { &mut (*raw).inner as *mut QiDict as *mut u8 };
    diag_dict_alloc(data, std::mem::size_of::<QiDictAlloc>());
    data
}

/// How many entries one [`qi_dbg_dict_entries`] call can describe.
const DBG_DICT_ENTRIES: usize = 256;

/// `[total, described, (key, key_len, value_addr) * described]`.
static DBG_DICT_BUF: [AtomicU64; 2 + 3 * DBG_DICT_ENTRIES] =
    [const { AtomicU64::new(0) }; 2 + 3 * DBG_DICT_ENTRIES];

/// Debugger hook: describes up to 256 entries starting at `skip` without allocating, and
/// returns the buffer. `key` is a pointer to `key_len` UTF-8 bytes, or the 64-bit key itself
/// with `key_len = u64::MAX`. Returns null if `data` is not a dictionary or a write to it
/// was interrupted.
///
/// # Safety
/// `data` must be null or readable 24 bytes before and at the dictionary. Only a debugger
/// that has stopped the process may call this: the buffer is shared.
#[no_mangle]
pub unsafe extern "C" fn qi_dbg_dict_entries(data: *const u8, skip: u64) -> *const u64 {
    if data.is_null() || (*alloc_of(data)).header.magic != QI_DICT_MAGIC {
        return std::ptr::null();
    }
    let dict = &(*alloc_of(data)).inner;
    if dict.version.0.load(Ordering::Relaxed) & 1 != 0 {
        return std::ptr::null();
    }
    let put = |i: usize, v: u64| DBG_DICT_BUF[i].store(v, Ordering::Relaxed);
    let mut described = 0;
    let mut describe = |key: u64, key_len: u64, value: &i64| {
        let at = 2 + 3 * described;
        put(at, key);
        put(at + 1, key_len);
        put(at + 2, value as *const i64 as u64);
        described += 1;
    };
    let total = match &dict.storage {
        DictStorage::Str(map) => {
            for (k, v) in map.iter().skip(skip as usize).take(DBG_DICT_ENTRIES) {
                let k = k.as_str();
                describe(k.as_ptr() as u64, k.len() as u64, v);
            }
            map.len()
        }
        DictStorage::Int(map) => {
            for (k, v) in map.iter().skip(skip as usize).take(DBG_DICT_ENTRIES) {
                describe(*k as u64, u64::MAX, v);
            }
            map.len()
        }
    };
    put(0, total as u64);
    put(1, described as u64);
    DBG_DICT_BUF.as_ptr() as *const u64
}

/// 增引用（null 安全；跨 magic 委托）。
#[no_mangle]
pub extern "C" fn qi_dict_retain(p: *const u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        if magic == QI_DICT_MAGIC {
            dict_retain_raw(p);
        } else {
            qi_obj_retain(p);
        }
    }
}

/// 减引用并在归零时释放字典本体及其全部 RC 值（null 安全；跨 magic 委托）。
#[no_mangle]
pub extern "C" fn qi_dict_release(p: *const u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        if magic == QI_DICT_MAGIC {
            dict_release_raw(p);
        } else {
            qi_rc_release_any(p);
        }
    }
}

/// 插入或覆写键值对。RC 值遵循「先 retain 新值 → 写入 → release 旧值」的自赋值安全顺序。
#[no_mangle]
pub extern "C" fn qi_dict_set(p: *mut u8, key: i64, val: i64) {
    if p.is_null() {
        return;
    }
    unsafe {
        let old = with_write(p, |dict| {
            dict.retain_val(val);
            match &mut dict.storage {
                DictStorage::Str(map) => dict_set_str(map, read_key_str(key), val),
                DictStorage::Int(map) => map.insert(key, val),
            }
        });
        if let Some(prev) = old {
            (*(p as *const QiDict)).release_val(prev);
        }
    }
}

/// RC 字符串键专用写入快路径（编译器 ARC 模式调用）：O(1) 读 header 长度免 strlen/UTF-8 复检 +
/// 单次哈希 + ≤15B 短键内联。
#[no_mangle]
pub extern "C" fn qi_dict_set_rc_str(p: *mut u8, key: i64, val: i64) {
    if p.is_null() {
        return;
    }
    unsafe {
        let old = with_write(p, |dict| {
            dict.retain_val(val);
            match &mut dict.storage {
                DictStorage::Str(map) => dict_set_str(map, read_key_rc_str(key), val),
                DictStorage::Int(map) => map.insert(key, val),
            }
        });
        if let Some(prev) = old {
            (*(p as *const QiDict)).release_val(prev);
        }
    }
}

/// 按键取值；缺键返回 `default_val`（BORROWED，不 retain）。
#[no_mangle]
pub extern "C" fn qi_dict_get(p: *const u8, key: i64, default_val: i64) -> i64 {
    if p.is_null() {
        return default_val;
    }
    unsafe {
        with_read(p, |dict| match &dict.storage {
            DictStorage::Str(map) => map.get(read_key_str(key)).copied().unwrap_or(default_val),
            DictStorage::Int(map) => map.get(&key).copied().unwrap_or(default_val),
        })
    }
}

/// RC 字符串键专用读取快路径（编译器 ARC 模式调用）。
#[no_mangle]
pub extern "C" fn qi_dict_get_rc_str(p: *const u8, key: i64, default_val: i64) -> i64 {
    if p.is_null() {
        return default_val;
    }
    unsafe {
        with_read(p, |dict| match &dict.storage {
            DictStorage::Str(map) => map
                .get(read_key_rc_str(key))
                .copied()
                .unwrap_or(default_val),
            DictStorage::Int(map) => map.get(&key).copied().unwrap_or(default_val),
        })
    }
}

/// 按键取字符串值；缺键返回不朽空串 `""`（BORROWED，永不为 null）。
#[no_mangle]
pub extern "C" fn qi_dict_get_str(p: *const u8, key: i64) -> *const u8 {
    let v = qi_dict_get(p, key, 0);
    if v == 0 {
        immortal_empty_str_ptr()
    } else {
        v as usize as *const u8
    }
}

/// RC 字符串键专用字符串值读取快路径。
#[no_mangle]
pub extern "C" fn qi_dict_get_str_rc_str(p: *const u8, key: i64) -> *const u8 {
    let v = qi_dict_get_rc_str(p, key, 0);
    if v == 0 {
        immortal_empty_str_ptr()
    } else {
        v as usize as *const u8
    }
}

/// 判断键是否存在（1=存在，0=不存在）。
#[no_mangle]
pub extern "C" fn qi_dict_has(p: *const u8, key: i64) -> i64 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        let found = with_read(p, |dict| match &dict.storage {
            DictStorage::Str(map) => map.contains_key(read_key_str(key)),
            DictStorage::Int(map) => map.contains_key(&key),
        });
        i64::from(found)
    }
}

/// 删除键并释放其 RC 值（返回 1 表示原存在并已删除，0 表示不存在）。
#[no_mangle]
pub extern "C" fn qi_dict_remove(p: *mut u8, key: i64) -> i64 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        let removed = with_write(p, |dict| match &mut dict.storage {
            DictStorage::Str(map) => map.remove(read_key_str(key)),
            DictStorage::Int(map) => map.remove(&key),
        });
        if let Some(old) = removed {
            (*(p as *const QiDict)).release_val(old);
            1
        } else {
            0
        }
    }
}

/// 字典元素个数。
#[no_mangle]
pub extern "C" fn qi_dict_len(p: *const u8) -> i64 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        with_read(p, |dict| match &dict.storage {
            DictStorage::Str(map) => map.len() as i64,
            DictStorage::Int(map) => map.len() as i64,
        })
    }
}

/// 清空全部条目并释放所有 RC 值（析构在写临界区外执行，避免重入误报并发中止）。
#[no_mangle]
pub extern "C" fn qi_dict_clear(p: *mut u8) {
    if p.is_null() {
        return;
    }
    let (to_release, val_is_rc, val_dtor) = unsafe {
        with_write(p, |dict| {
            let mut vals = Vec::new();
            if dict.val_is_rc {
                match &mut dict.storage {
                    DictStorage::Str(map) => {
                        vals.reserve(map.len());
                        for (_, v) in map.drain() {
                            if v != 0 {
                                vals.push(v);
                            }
                        }
                    }
                    DictStorage::Int(map) => {
                        vals.reserve(map.len());
                        for (_, v) in map.drain() {
                            if v != 0 {
                                vals.push(v);
                            }
                        }
                    }
                }
            } else {
                match &mut dict.storage {
                    DictStorage::Str(map) => map.clear(),
                    DictStorage::Int(map) => map.clear(),
                }
            }
            (vals, dict.val_is_rc, dict.val_dtor)
        })
    };
    if val_is_rc {
        for v in to_release {
            let ptr = v as usize as *mut u8;
            if let Some(dtor) = val_dtor {
                dtor(ptr);
            } else {
                qi_rc_release_any(ptr);
            }
        }
    }
}

/// 返回全部键的 OWNED RC 数组 `[len, k0, k1, ...]`（每槽 8 字节，与 Qi 数组布局一致）。
/// 字符串键会分配新的 RC 串写入数组槽，由数组释放函数回收。
#[no_mangle]
pub extern "C" fn qi_dict_keys(p: *const u8) -> *mut u8 {
    if p.is_null() {
        let arr = qi_obj_alloc(8);
        unsafe { *(arr as *mut i64) = 0 };
        return arr;
    }
    unsafe {
        with_read(p, |dict| match &dict.storage {
            DictStorage::Str(map) => {
                let n = map.len();
                let arr = qi_obj_alloc(((n + 1) * 8) as i64);
                let slots = arr as *mut i64;
                *slots = n as i64;
                for (i, k) in map.keys().take(n).enumerate() {
                    let s = rc_cstr_from_str(k.as_str());
                    *slots.add(i + 1) = s as usize as i64;
                }
                arr
            }
            DictStorage::Int(map) => {
                let n = map.len();
                let arr = qi_obj_alloc(((n + 1) * 8) as i64);
                let slots = arr as *mut i64;
                *slots = n as i64;
                for (i, k) in map.keys().take(n).enumerate() {
                    *slots.add(i + 1) = *k;
                }
                arr
            }
        })
    }
}

/// 返回全部值的 OWNED RC 数组 `[len, v0, v1, ...]`。
/// 若字典存放 RC 值，每个值槽都会 retain(+1) 归返回数组所有。
#[no_mangle]
pub extern "C" fn qi_dict_values(p: *const u8) -> *mut u8 {
    if p.is_null() {
        let arr = qi_obj_alloc(8);
        unsafe { *(arr as *mut i64) = 0 };
        return arr;
    }
    unsafe {
        with_read(p, |dict| match &dict.storage {
            DictStorage::Str(map) => {
                let n = map.len();
                let arr = qi_obj_alloc(((n + 1) * 8) as i64);
                let slots = arr as *mut i64;
                *slots = n as i64;
                for (i, &v) in map.values().take(n).enumerate() {
                    dict.retain_val(v);
                    *slots.add(i + 1) = v;
                }
                arr
            }
            DictStorage::Int(map) => {
                let n = map.len();
                let arr = qi_obj_alloc(((n + 1) * 8) as i64);
                let slots = arr as *mut i64;
                *slots = n as i64;
                for (i, &v) in map.values().take(n).enumerate() {
                    dict.retain_val(v);
                    *slots.add(i + 1) = v;
                }
                arr
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdlib::qi_str::rc_cstr_release;
    use crate::stdlib::rc_obj::{qi_obj_free, rc_live_counts};
    use std::ffi::CString;

    extern "C" fn test_str_dtor(p: *mut u8) {
        rc_cstr_release(p as *mut c_char);
    }

    #[test]
    fn debugger_hook_lists_entries() {
        unsafe {
            let read = |p: *const u64, i: usize| *p.add(i);
            let ints = qi_dict_new(0, 0, std::ptr::null());
            for k in 0..300 {
                qi_dict_set(ints, k, k * 2);
            }
            let mut seen = std::collections::BTreeMap::new();
            for (skip, expected) in [(0, 256), (256, 44), (300, 0)] {
                let buf = qi_dbg_dict_entries(ints, skip);
                assert_eq!((read(buf, 0), read(buf, 1)), (300, expected));
                for i in 0..expected as usize {
                    assert_eq!(read(buf, 3 + 3 * i), u64::MAX);
                    let value = *(read(buf, 4 + 3 * i) as usize as *const i64);
                    seen.insert(read(buf, 2 + 3 * i) as i64, value);
                }
            }
            assert!(seen.into_iter().eq((0..300).map(|k| (k, k * 2))));
            dict_release_raw(ints);

            let strs = qi_dict_new(1, 0, std::ptr::null());
            let key = CString::new("键").unwrap();
            qi_dict_set(strs, key.as_ptr() as i64, 7);
            let buf = qi_dbg_dict_entries(strs, 0);
            let text = std::slice::from_raw_parts(read(buf, 2) as *const u8, read(buf, 3) as usize);
            assert_eq!(text, "键".as_bytes());
            assert_eq!(*(read(buf, 4) as *const i64), 7);
            dict_release_raw(strs);

            assert!(qi_dbg_dict_entries(std::ptr::null(), 0).is_null());
        }
    }

    #[test]
    fn access_version_detects_overlapping_access() {
        let v = AccessVersion::new();
        let read = v.try_begin_read().unwrap();
        assert!(v.read_is_valid(read));

        let write = v.try_begin_write().unwrap();
        assert!(v.try_begin_write().is_none(), "second writer must lose");
        assert!(v.try_begin_read().is_none(), "read during a write");
        assert!(!v.read_is_valid(read), "write started during the read");
        v.end_write(write);

        // A write that began and finished inside the read is still noticed.
        assert!(!v.read_is_valid(read));
        assert!(v.try_begin_read().is_some());
        assert!(v.try_begin_write().is_some());
    }

    #[test]
    fn test_dict_str_int_basic_and_zero_leak() {
        let (objs0, strs0, _) = rc_live_counts();
        let d = qi_dict_new(1, 0, std::ptr::null());
        assert_eq!(qi_dict_len(d), 0);

        let k1 = CString::new("张三").unwrap();
        let k2 = CString::new("李四").unwrap();
        qi_dict_set(d, k1.as_ptr() as usize as i64, 95);
        qi_dict_set(d, k2.as_ptr() as usize as i64, 88);
        assert_eq!(qi_dict_len(d), 2);
        assert_eq!(qi_dict_has(d, k1.as_ptr() as usize as i64), 1);
        assert_eq!(qi_dict_get(d, k1.as_ptr() as usize as i64, 0), 95);
        assert_eq!(qi_dict_get(d, k2.as_ptr() as usize as i64, 0), 88);

        // Overwrite existing key
        qi_dict_set(d, k1.as_ptr() as usize as i64, 100);
        assert_eq!(qi_dict_len(d), 2);
        assert_eq!(qi_dict_get(d, k1.as_ptr() as usize as i64, 0), 100);

        // Remove
        assert_eq!(qi_dict_remove(d, k2.as_ptr() as usize as i64), 1);
        assert_eq!(qi_dict_remove(d, k2.as_ptr() as usize as i64), 0);
        assert_eq!(qi_dict_len(d), 1);

        // Keys array
        let keys = qi_dict_keys(d);
        unsafe {
            let slots = keys as *const i64;
            assert_eq!(*slots, 1);
            let s_ptr = *slots.add(1) as usize as *mut c_char;
            assert_eq!(CStr::from_ptr(s_ptr).to_str().unwrap(), "张三");
            rc_cstr_release(s_ptr);
        }
        qi_obj_free(keys);

        qi_dict_release(d);
        let (objs1, strs1, _) = rc_live_counts();
        assert_eq!(objs1, objs0);
        assert_eq!(strs1, strs0);
    }

    #[test]
    fn test_dict_rc_string_values_zero_leak() {
        let (objs0, strs0, _) = rc_live_counts();
        let d = qi_dict_new(0, 1, test_str_dtor as *const c_void);

        let s1 = rc_cstr_from_str("你好");
        let s2 = rc_cstr_from_str("世界");
        qi_dict_set(d, 1, s1 as usize as i64);
        qi_dict_set(d, 2, s2 as usize as i64);
        // Caller releases its owned refs; dict still owns them
        rc_cstr_release(s1);
        rc_cstr_release(s2);

        // Missing key returns immortal ""
        let missing = qi_dict_get_str(d, 999);
        unsafe {
            assert_eq!(
                CStr::from_ptr(missing as *const c_char).to_str().unwrap(),
                ""
            );
        }

        // Overwrite key 1 with new value (releases old "你好")
        let s3 = rc_cstr_from_str("更新");
        qi_dict_set(d, 1, s3 as usize as i64);
        rc_cstr_release(s3);

        // Self-overwrite key 1 with its own borrowed value (safe!)
        let cur = qi_dict_get(d, 1, 0);
        qi_dict_set(d, 1, cur);

        // Retain & double release balance
        qi_dict_retain(d);
        qi_dict_release(d);
        assert_eq!(qi_dict_len(d), 2);

        qi_dict_release(d);
        let (objs1, strs1, _) = rc_live_counts();
        assert_eq!(objs1, objs0);
        assert_eq!(strs1, strs0);
    }
}
