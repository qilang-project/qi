//! Qi 字符串新模型 — fat-pointer + refcounted shared backing
//!
//! 设计决策（grill 后落定）：
//!   - struct: `{ ptr: *const u8, len: i64, base: *const u8 }`，24 字节按值传
//!   - buffer header: `{ magic: u64, refcount: AtomicI64, capacity: i64 }`，
//!     24 字节，位于 `base - 24` 处
//!   - literals / borrows: `base = null`，clone/drop 走 null 旁路
//!   - UTF-8: 边界一次性验证（lossy），内部使用 `from_utf8_unchecked`
//!   - substring: 零拷贝，共享 backing；refcount++
//!
//! Buffer 内存布局：
//! ```text
//! +-------------------+-------------------+--------------------+
//! | magic (u64)       | refcount (i64)    | capacity (i64)     |
//! +-------------------+-------------------+--------------------+ ← base
//! | data bytes (capacity 字节，UTF-8) + 尾部 NUL                 |
//! +------------------------------------------------------------+
//! ```
//! base 总是指向 data 起点。header 在 `base - 24` 处。数据区尾部带 NUL，
//! 因此 base（以及 rc_cstr_* 返回的指针）本身就是合法 C 字符串。
//!
//! magic 用于 `i8*` C 字符串 ABI 的防御：`qi_string_free` /
//! `qi_string_retain` 收到的裸指针可能不是本分配器分配的（历史
//! `CString::into_raw`、外部库串），magic 不符时宁泄漏不崩溃。
//!
//! refcount >= IMMORTAL_RC 表示 immortal（字面量 emit 的全局常量），
//! 一切增减都 no-op、永不释放。
//!
//! literals / borrows: ptr 指向某个数据区起点（可能是 .rodata，可能是子串
//! 偏移），base = null，永不参与 refcount。

#![allow(non_snake_case)]

use std::alloc::{alloc, dealloc, Layout};
use std::cell::UnsafeCell;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

/// Fat-pointer 字符串 — Qi 的新 字符串 类型在 ABI 上的表示
#[repr(C)]
#[derive(Copy, Clone)]
pub struct QiStr {
    /// 当前视图起点（字面量时指向 rodata，owned 时指向 buffer 数据区，substring 时指向偏移位置）
    pub ptr: *const u8,
    /// 当前视图字节长度
    pub len: i64,
    /// owning buffer 的 data 起点；null 表示这条字符串不参与 refcount
    /// （字面量、外部借入、substring of literal 等）
    pub base: *const u8,
}

unsafe impl Send for QiStr {}
unsafe impl Sync for QiStr {}

/// RC buffer 的识别 magic — header 首 8 字节（"QISRC1" 变体 + 版本号）
pub const QI_STR_MAGIC: u64 = 0x5149_5352_4331_0001;

/// refcount >= 此值 ⇒ immortal：增减皆 no-op，永不释放。
/// codegen 会把字面量 emit 成 refcount = IMMORTAL_RC 的全局常量。
pub const IMMORTAL_RC: i64 = 1 << 61;

/// Owned buffer 的 header，位于 `base - 24`
#[repr(C)]
struct BufHeader {
    magic: u64,
    refcount: AtomicI64,
    capacity: i64,
}

const HEADER_SIZE: usize = std::mem::size_of::<BufHeader>(); // 24

// 布局铁闸：header 必须正好 24 字节（magic/refcount/capacity 各 8）
const _: () = assert!(std::mem::size_of::<BufHeader>() == 24);

#[inline]
unsafe fn header_of(base: *const u8) -> *const BufHeader {
    base.sub(HEADER_SIZE) as *const BufHeader
}

#[inline]
unsafe fn header_of_mut(base: *const u8) -> *mut BufHeader {
    base.sub(HEADER_SIZE) as *mut BufHeader
}

/// 短/中字符串两级线程本地池：
/// - Tier 1 (64B 槽): 24B header + ≤39B 数据 + 1B NUL（短串/键/数字插值，每线程缓存 256 槽）
/// - Tier 2 (256B 槽): 24B header + 40..=231B 数据 + 1B NUL（HTTP 头部/短 JSON 响应，每线程缓存 64 槽）
///
/// 跨线程释放可安全归还至释放线程本地池；线程退出时 Drop 统一释放，零泄漏。
const POOL_MAX_CAP: usize = 39;
const POOL_SLOT_SIZE: usize = HEADER_SIZE + POOL_MAX_CAP + 1; // 64
const POOL_MAX_CACHED: usize = 256;

const POOL_MED_MAX_CAP: usize = 231;
const POOL_MED_SLOT_SIZE: usize = HEADER_SIZE + POOL_MED_MAX_CAP + 1; // 256
const POOL_MED_MAX_CACHED: usize = 64;

const _: () = assert!(POOL_SLOT_SIZE == 64);
const _: () = assert!(POOL_MED_SLOT_SIZE == 256);

#[inline(always)]
fn pool_layout() -> Layout {
    // SAFETY: 64 > 0 且 8 是 2 的幂且 64 % 8 == 0
    unsafe { Layout::from_size_align_unchecked(POOL_SLOT_SIZE, 8) }
}

#[inline(always)]
fn pool_med_layout() -> Layout {
    // SAFETY: 256 > 0 且 8 是 2 的幂且 256 % 8 == 0
    unsafe { Layout::from_size_align_unchecked(POOL_MED_SLOT_SIZE, 8) }
}

struct StrPool {
    small_len: usize,
    small_slots: [*mut u8; POOL_MAX_CACHED],
    med_len: usize,
    med_slots: [*mut u8; POOL_MED_MAX_CACHED],
}

impl StrPool {
    const fn new() -> Self {
        Self {
            small_len: 0,
            small_slots: [std::ptr::null_mut(); POOL_MAX_CACHED],
            med_len: 0,
            med_slots: [std::ptr::null_mut(); POOL_MED_MAX_CACHED],
        }
    }
}

impl Drop for StrPool {
    fn drop(&mut self) {
        let small_l = pool_layout();
        for &slot in &self.small_slots[..self.small_len] {
            unsafe {
                dealloc(slot, small_l);
            }
        }
        self.small_len = 0;
        let med_l = pool_med_layout();
        for &slot in &self.med_slots[..self.med_len] {
            unsafe {
                dealloc(slot, med_l);
            }
        }
        self.med_len = 0;
    }
}

thread_local! {
    static STR_POOL: UnsafeCell<StrPool> = const { UnsafeCell::new(StrPool::new()) };
}

#[inline(always)]
fn buffer_layout(capacity: usize) -> Layout {
    if capacity <= POOL_MAX_CAP {
        pool_layout()
    } else if capacity <= POOL_MED_MAX_CAP {
        pool_med_layout()
    } else {
        // +1 尾部 NUL：让 QiStr.ptr 永远是合法 C 字符串，可直接传给 c_char FFI
        // （strlen/CStr::from_ptr 安全，不越界）。capacity（header 内）仍是真实字节数。
        Layout::from_size_align(size_class(HEADER_SIZE + capacity + 1), 8).expect("invalid layout")
    }
}

/// Rounds a buffer size (> 256) up to one of 8 classes per power of two. The slack (at most
/// 12.5%) is what `qi_string_append` grows into; because it follows from the length alone,
/// the header does not have to record it.
#[inline(always)]
fn size_class(size: usize) -> usize {
    let step = 1usize << (usize::BITS - 1 - (size - 1).leading_zeros() - 3);
    size.saturating_add(step - 1) & !(step - 1)
}

/// How many bytes a string of `len` > [`POOL_MED_MAX_CAP`] bytes can still grow by without
/// leaving its size class. Compiled programs do the same sum inline before appending a
/// literal: keep `emit_append_literal` in `string_append.rs` in step.
#[inline(always)]
fn spare_room(len: usize) -> usize {
    let size = HEADER_SIZE + len + 1;
    let step = 1usize << (usize::BITS - 1 - (size - 1).leading_zeros() - 3);
    size.wrapping_neg() & (step - 1)
}

/// Bytes a string of `len` bytes takes from the allocator.
pub(crate) fn allocated_bytes(len: usize) -> usize {
    buffer_layout(len).size()
}

/// `copy_nonoverlapping` for pieces that are usually a few bytes, without the call.
#[inline(always)]
unsafe fn copy_short(src: *const u8, dst: *mut u8, n: usize) {
    // The two halves overlap when `n` is not a power of two
    macro_rules! halves {
        ($t:ty) => {{
            let last = n - std::mem::size_of::<$t>();
            let (a, b) = (
                (src as *const $t).read_unaligned(),
                (src.add(last) as *const $t).read_unaligned(),
            );
            (dst as *mut $t).write_unaligned(a);
            (dst.add(last) as *mut $t).write_unaligned(b);
        }};
    }
    match n {
        0 => {}
        1 => *dst = *src,
        2..=3 => halves!(u16),
        4..=7 => halves!(u32),
        8..=16 => halves!(u64),
        _ => std::ptr::copy_nonoverlapping(src, dst, n),
    }
}

#[inline(always)]
unsafe fn alloc_str_raw(capacity: usize) -> *mut u8 {
    if capacity <= POOL_MAX_CAP {
        let cached = STR_POOL
            .try_with(|cell| {
                let pool = &mut *cell.get();
                if pool.small_len > 0 {
                    pool.small_len -= 1;
                    Some(pool.small_slots[pool.small_len])
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        if let Some(raw) = cached {
            return raw;
        }
    } else if capacity <= POOL_MED_MAX_CAP {
        let cached = STR_POOL
            .try_with(|cell| {
                let pool = &mut *cell.get();
                if pool.med_len > 0 {
                    pool.med_len -= 1;
                    Some(pool.med_slots[pool.med_len])
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        if let Some(raw) = cached {
            return raw;
        }
    }
    let layout = buffer_layout(capacity);
    let raw = alloc(layout);
    if raw.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    raw
}

#[inline(always)]
unsafe fn dealloc_str_raw(raw: *mut u8, capacity: usize) {
    if capacity <= POOL_MAX_CAP {
        let pushed = STR_POOL
            .try_with(|cell| {
                let pool = &mut *cell.get();
                if pool.small_len < POOL_MAX_CACHED {
                    pool.small_slots[pool.small_len] = raw;
                    pool.small_len += 1;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if pushed {
            return;
        }
    } else if capacity <= POOL_MED_MAX_CAP {
        let pushed = STR_POOL
            .try_with(|cell| {
                let pool = &mut *cell.get();
                if pool.med_len < POOL_MED_MAX_CACHED {
                    pool.med_slots[pool.med_len] = raw;
                    pool.med_len += 1;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if pushed {
            return;
        }
    }
    dealloc(raw, buffer_layout(capacity));
}

/// 已知合法 UTF-8 RC 串指针 → O(1) 读取 header 中的字节长度并返回字节切片。
///
/// # Safety
/// `p` 必须指向以 24 字节 `BufHeader`（`QI_STR_MAGIC`）打头的有效 RC 串（含编译器不朽字面量）。
#[inline(always)]
pub(crate) unsafe fn rc_str_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        return &[];
    }
    let h = header_of(p as *const u8);
    let len = (*h).capacity.max(0) as usize;
    std::slice::from_raw_parts(p as *const u8, len)
}

/// 已知合法 UTF-8 RC 串指针 → O(1) 借用为 `&str`；若 magic 不符则安全退回 `CStr`。
///
/// # Safety
/// `p` 必须为 null 或可读的 RC 串（`p - 24` 可读）。
#[inline(always)]
pub(crate) unsafe fn rc_cstr_as_str<'a>(p: *const c_char) -> &'a str {
    rc_cstr_as_str_opt(p).unwrap_or("")
}

#[inline(always)]
fn can_probe_rc_header(p: *const c_char) -> bool {
    let addr = p as usize;
    // RC string data pointers always follow an 8-byte aligned 24-byte BufHeader.
    // Guard against unaligned non-RC C pointers and pointers within HEADER_SIZE
    // bytes of a 4 KiB page start (where `p - HEADER_SIZE` could cross into an
    // unmapped guard page on non-RC heap/static C strings).
    (addr & 7) == 0 && (addr & 0xfff) >= HEADER_SIZE
}

/// 同 [`rc_cstr_as_str`]，但区分 null / 非法 UTF-8（返回 `None`）。
/// RC 字符串（`QI_STR_MAGIC`）走 O(1) header 长度且免 UTF-8 复检；非 RC 裸 C 串安全回退 `CStr::from_ptr`。
///
/// # Safety
/// `p` 必须为 null 或以 NUL 结尾的有效 C 串。
#[inline(always)]
pub(crate) unsafe fn rc_cstr_as_str_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    if can_probe_rc_header(p) {
        let h = header_of(p as *const u8);
        if (*h).magic == QI_STR_MAGIC {
            let len = (*h).capacity.max(0) as usize;
            let bytes = std::slice::from_raw_parts(p as *const u8, len);
            return Some(std::str::from_utf8_unchecked(bytes));
        }
    }
    CStr::from_ptr(p).to_str().ok()
}

/// 同 [`rc_cstr_as_str_opt`]，返回原始字节切片（O(1) RC header 长度，非 RC 回退 `CStr`）。
///
/// # Safety
/// 同 [`rc_cstr_as_str_opt`]。
#[inline(always)]
pub(crate) unsafe fn rc_cstr_as_bytes_opt<'a>(p: *const c_char) -> Option<&'a [u8]> {
    if p.is_null() {
        return None;
    }
    if can_probe_rc_header(p) {
        let h = header_of(p as *const u8);
        if (*h).magic == QI_STR_MAGIC {
            let len = (*h).capacity.max(0) as usize;
            return Some(std::slice::from_raw_parts(p as *const u8, len));
        }
    }
    Some(CStr::from_ptr(p).to_bytes())
}

/// 分配一个 owned buffer，写入 data 内容，返回 QiStr (refcount = 1)
///
/// data 必须是合法 UTF-8（调用方保证 — 通常来自字面量、from_cstr 验证后、concat
/// 等不破坏 UTF-8 的操作）。
pub fn alloc_owned(data: &[u8]) -> QiStr {
    if data.is_empty() {
        return EMPTY;
    }
    unsafe {
        let raw = alloc_str_raw(data.len());
        // 写 header
        (raw as *mut BufHeader).write(BufHeader {
            magic: QI_STR_MAGIC,
            refcount: AtomicI64::new(1),
            capacity: data.len() as i64,
        });
        let data_ptr = raw.add(HEADER_SIZE);
        std::ptr::copy_nonoverlapping(data.as_ptr(), data_ptr, data.len());
        // 写尾部 NUL（buffer_layout 已多分配 1 字节），使 QiStr.ptr 是合法 C 字符串
        *data_ptr.add(data.len()) = 0;
        super::rc_obj::diag_str_alloc(data.len());
        QiStr {
            ptr: data_ptr,
            len: data.len() as i64,
            base: data_ptr,
        }
    }
}

// ============================================================================
// retain / release 核心 —— QiStr fat-pointer 路径与 rc_cstr 裸指针路径共用
// ============================================================================

/// 进程级一次性防御日志开关（magic 不符的裸指针 → 警告一次，之后静默泄漏）
static NON_RC_WARNED: AtomicBool = AtomicBool::new(false);

#[cold]
fn warn_non_rc_pointer_once() {
    if !NON_RC_WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("qi_string_free: 非 RC 指针,已忽略(后续同类情况将静默泄漏,不再重复警告)");
    }
}

/// retain 核心：base 指向 data 起点（header 在 base-24）。
/// magic 不符 → 一次性警告后 no-op；immortal → no-op；否则 refcount++。
/// OBJ magic（rc_obj 结构体/数组本体，header 同形）→ 委托对象 retain
/// —— 数组<指针>/类型混淆路径下串与对象互认，计数始终平衡。
///
/// # Safety
/// base 非 null，且 base-24 起 24 字节可读（RC buffer 天然满足；
/// 非 RC 的 malloc 指针依赖分配器 header 区域可读 —— 这是 magic 防御的前提）。
#[inline]
unsafe fn retain_base(base: *const u8) {
    let header = header_of(base);
    let magic = (*header).magic;
    if magic != QI_STR_MAGIC {
        if magic == super::rc_obj::QI_OBJ_MAGIC {
            super::rc_obj::obj_retain_raw(base);
            return;
        }
        if magic == super::closure_ffi::QI_CLO_MAGIC {
            super::closure_ffi::clo_retain_raw(base);
            return;
        }
        if magic == super::dict_ffi::QI_DICT_MAGIC {
            super::dict_ffi::dict_retain_raw(base);
            return;
        }
        warn_non_rc_pointer_once();
        return;
    }
    if (*header).refcount.load(Ordering::Relaxed) >= IMMORTAL_RC {
        return;
    }
    (*header).refcount.fetch_add(1, Ordering::Relaxed);
}

/// release 核心：magic 不符 → 一次性警告后直接返回（宁泄漏不崩溃，铁律）；
/// immortal → no-op；否则 refcount--，前值 == 1 时按 capacity 释放整个 buffer。
/// OBJ magic → 委托对象**浅**释放（归零只回收本体，字段泄漏 —— 宁泄漏不崩）。
///
/// # Safety
/// 同 [`retain_base`]。
#[inline]
unsafe fn release_base(base: *const u8) {
    let header = header_of_mut(base);
    let magic = (*header).magic;
    if magic != QI_STR_MAGIC {
        if magic == super::rc_obj::QI_OBJ_MAGIC {
            super::rc_obj::obj_release_shallow(base);
            return;
        }
        if magic == super::closure_ffi::QI_CLO_MAGIC {
            super::closure_ffi::clo_release_raw(base);
            return;
        }
        if magic == super::dict_ffi::QI_DICT_MAGIC {
            super::dict_ffi::dict_release_raw(base);
            return;
        }
        warn_non_rc_pointer_once();
        return;
    }
    if super::rc_obj::weak_try_begin_destroy(base, &(*header).refcount) {
        let cap = (*header).capacity as usize;
        dealloc_str_raw(header as *mut u8, cap);
        super::rc_obj::diag_str_free(cap);
    }
}

/// 编译器内联 ARC 专用冷路径：调用方已在 IR 层确认 `s` 非 null、magic == QI_STR_MAGIC，
/// 且当前线程已是唯一持有者（rc == 1 或刚从 1 减到 0），直接归还线程本地池或释放。
///
/// # Safety
/// `s` 必须是指向合法且已唯一拥有的 RC 字符串 data 指针。
#[no_mangle]
pub unsafe extern "C" fn qi_string_free_unique(s: *mut c_char) {
    let header = header_of_mut(s as *const u8);
    if ((*header).refcount.load(Ordering::Relaxed) & super::rc_obj::HAS_WEAK_BIT) != 0 {
        super::rc_obj::qi_weak_invalidate(s as *const u8);
    }
    let cap = (*header).capacity as usize;
    dealloc_str_raw(header as *mut u8, cap);
    super::rc_obj::diag_str_free(cap);
}

/// `old + add`, consuming the caller's reference to `old`; `add` is only borrowed.
///
/// When that reference is the only one the buffer is extended in place (or `realloc`ed), so
/// repeated appends cost amortized O(added bytes). Shared, immortal, weakly referenced and
/// small strings fall back to concat + release. Either side null / invalid → null, as concat.
///
/// # Safety
/// Both arguments must be null or valid NUL-terminated strings, and the caller must own a
/// reference to `old`.
#[no_mangle]
pub unsafe extern "C" fn qi_string_append(old: *mut c_char, add: *const c_char) -> *mut c_char {
    if let Some(p) = append_in_place(old, add) {
        return p;
    }
    let joined = super::str_format::concat2(old, add);
    rc_cstr_release(old);
    joined
}

#[inline]
unsafe fn append_in_place(old: *mut c_char, add: *const c_char) -> Option<*mut c_char> {
    if old.is_null() || !can_probe_rc_header(old) {
        return None;
    }
    let header = header_of_mut(old as *const u8);
    // rc == 1 exactly: also rules out immortal literals and strings with a weak reference
    if (*header).magic != QI_STR_MAGIC || (*header).refcount.load(Ordering::Acquire) != 1 {
        return None;
    }
    let add = rc_cstr_as_str_opt(add)?.as_bytes();
    let len = (*header).capacity as usize;
    let old_range = old as usize..=old as usize + len;
    if old_range.contains(&(add.as_ptr() as usize)) {
        return None;
    }
    let new_len = len + add.len();
    if len > POOL_MED_MAX_CAP && add.len() <= spare_room(len) {
        let end = (old as *mut u8).add(len);
        copy_short(add.as_ptr(), end, add.len());
        *end.add(add.len()) = 0;
        (*header).capacity = new_len as i64;
        return Some(old);
    }
    let layout = buffer_layout(len);
    let new_size = buffer_layout(new_len).size();
    let mut raw = header as *mut u8;
    if new_size != layout.size() {
        if len <= POOL_MED_MAX_CAP {
            return None; // leaves a pooled slot
        }
        raw = std::alloc::realloc(raw, layout, new_size);
        if raw.is_null() {
            std::alloc::handle_alloc_error(Layout::from_size_align_unchecked(new_size, 8));
        }
    }
    let data = raw.add(HEADER_SIZE);
    std::ptr::copy_nonoverlapping(add.as_ptr(), data.add(len), add.len());
    *data.add(new_len) = 0;
    (*(raw as *mut BufHeader)).capacity = new_len as i64;
    super::rc_obj::diag_str_grow(len, new_len);
    Some(data as *mut c_char)
}

/// 借引用：refcount++（如果 owned 且非 immortal），返回新的 QiStr 实例（共享同一 buffer）
pub fn clone(s: QiStr) -> QiStr {
    if !s.base.is_null() {
        unsafe {
            retain_base(s.base);
        }
    }
    QiStr {
        ptr: s.ptr,
        len: s.len,
        base: s.base,
    }
}

/// 释放：refcount--（如果 owned 且非 immortal），归零时 free buffer。
/// literal/borrow（base=null）与 immortal 时 no-op
pub fn drop_str(s: QiStr) {
    if s.base.is_null() {
        return;
    }
    unsafe {
        release_base(s.base);
    }
}

// ============================================================================
// rc_cstr —— 隐藏 header 引用计数 C 字符串（`i8*` ABI 不变，ptr-24 藏 header）
// ============================================================================

/// 静态 immortal 空串 buffer —— rc_cstr_from_bytes(b"") 的返回目标。
/// 布局与 BufHeader + data 完全一致（repr(C)，8 字节对齐），data 在偏移 24。
#[repr(C)]
struct StaticEmptyBuf {
    magic: u64,
    refcount: AtomicI64,
    capacity: i64,
    data: [u8; 1],
}

static RC_CSTR_EMPTY: StaticEmptyBuf = StaticEmptyBuf {
    magic: QI_STR_MAGIC,
    refcount: AtomicI64::new(IMMORTAL_RC),
    capacity: 0,
    data: [0u8],
};

/// 从字节切片分配一个 RC C 字符串，返回 data 指针（`*mut c_char` ABI）。
///
/// - 空输入 → 返回静态 immortal 空 buffer 的 data 指针（retain/release 皆 no-op）
/// - 数据含内部 NUL 时照存（C 侧 strlen 语义自然截断，不 panic）
/// - 返回的指针满足：ptr-24 处有合法 header，尾部带 NUL，可安全传给
///   `qi_string_retain` / `qi_string_free` 系列
pub fn rc_cstr_from_bytes(data: &[u8]) -> *mut c_char {
    if data.is_empty() {
        // 不走 alloc_owned 的 EMPTY 短路（那个 base=null 无 header）
        return RC_CSTR_EMPTY.data.as_ptr() as *mut c_char;
    }
    alloc_owned(data).ptr as *mut c_char
}

/// 分配一个长度为 `len` 的 RC C 字符串，交给 `fill` 往数据区就地写 —— 一次分配，
/// 不经中间 `String`。header 与尾部 NUL 这里负责。`len == 0` 时不调 `fill`，
/// 返回静态 immortal 空串（与 [`rc_cstr_from_bytes`] 同一口径）。
///
/// # Safety
/// `fill` 拿到的是 `len` 字节**未初始化**的数据区起点，必须恰好写满 `len` 个字节，
/// 且写成合法 UTF-8（QiStr 公约）；不得越界、不得保留该指针。
pub unsafe fn rc_cstr_build(len: usize, fill: impl FnOnce(*mut u8)) -> *mut c_char {
    if len == 0 {
        return RC_CSTR_EMPTY.data.as_ptr() as *mut c_char;
    }
    let raw = alloc_str_raw(len);
    (raw as *mut BufHeader).write(BufHeader {
        magic: QI_STR_MAGIC,
        refcount: AtomicI64::new(1),
        capacity: len as i64,
    });
    let data_ptr = raw.add(HEADER_SIZE);
    fill(data_ptr);
    *data_ptr.add(len) = 0;
    super::rc_obj::diag_str_alloc(len);
    data_ptr as *mut c_char
}

/// 便利函数：从 &str 分配 RC C 字符串
#[inline]
pub fn rc_cstr_from_str(s: &str) -> *mut c_char {
    rc_cstr_from_bytes(s.as_bytes())
}

/// 便利函数：从 String 分配 RC C 字符串（拷贝后丢弃原 String）
#[inline]
pub fn rc_cstr_from_string(s: String) -> *mut c_char {
    rc_cstr_from_bytes(s.as_bytes())
}

/// C FFI 边界：把一个裸 C 字符串（`*const c_char`，来自外部 C 库如 getenv）
/// **拷贝**进一条 Qi 拥有的 RC 堆串，返回 data 指针（ptr-24 带 magic header，rc=1）。
///
/// 语义与安全：Qi 只拥有这份拷贝，按正常 ARC 释放；**原 C 内存一概不碰**
/// （不 free、不改），因此 getenv 之类静态/借来的内存安全，C `malloc` 出来的原串
/// 所有权仍归 C（用户用 `指针` 绑定 + 外部 free 手动回收）。null → immortal 空串。
/// UTF-8 非法字节按 lossy 替换（U+FFFD），保证 QiStr 的 UTF-8 公约。
#[no_mangle]
pub extern "C" fn qi_string_from_cstr(p: *const c_char) -> *mut c_char {
    if p.is_null() {
        return rc_cstr_from_str("");
    }
    let bytes = unsafe { CStr::from_ptr(p).to_bytes() };
    match std::str::from_utf8(bytes) {
        Ok(s) => rc_cstr_from_str(s),
        Err(_) => rc_cstr_from_string(String::from_utf8_lossy(bytes).into_owned()),
    }
}

/// 增引用（C ABI）：null / magic 不符 / immortal 皆 no-op
#[no_mangle]
pub extern "C" fn qi_string_retain(s: *const c_char) {
    if s.is_null() {
        return;
    }
    unsafe {
        retain_base(s as *const u8);
    }
}

/// 减引用：null → 返回；magic 不符 → 一次性防御日志后返回（宁泄漏不崩溃）；
/// immortal → 返回；否则 refcount--，归零时释放整个 buffer（含 header）。
/// 各模块的 `qi_*_free_string` 全部委托到这里。
pub fn rc_cstr_release(s: *mut c_char) {
    if s.is_null() {
        return;
    }
    unsafe {
        release_base(s as *const u8);
    }
}

/// 永远空的字面量字符串，base=null 不需要 free
pub const EMPTY: QiStr = QiStr {
    ptr: std::ptr::null(),
    len: 0,
    base: std::ptr::null(),
};

/// 从 &str 构造一个 owned QiStr（拷贝数据）
pub fn from_str(s: &str) -> QiStr {
    alloc_owned(s.as_bytes())
}

/// 从字节切片构造（lossy UTF-8，可能替换非法字节为 U+FFFD）
pub fn from_bytes_lossy(bytes: &[u8]) -> QiStr {
    match std::str::from_utf8(bytes) {
        Ok(_) => alloc_owned(bytes),
        Err(_) => {
            let lossy = String::from_utf8_lossy(bytes);
            alloc_owned(lossy.as_bytes())
        }
    }
}

/// 把 QiStr 当作 `&str`（**调用方负责保证 ptr/len 都合法且数据是合法 UTF-8**；
/// 这是 trust-the-invariant unchecked 路径，hot path 用）
///
/// # Safety
/// `s.ptr` must point to `s.len` bytes of valid UTF-8 that outlive the returned slice.
#[inline]
pub unsafe fn as_str_unchecked(s: &QiStr) -> &str {
    if s.len <= 0 || s.ptr.is_null() {
        return "";
    }
    let bytes = std::slice::from_raw_parts(s.ptr, s.len as usize);
    std::str::from_utf8_unchecked(bytes)
}

/// 把 QiStr 当作 `&[u8]`（不需要 UTF-8 假设）
#[inline]
pub fn as_bytes(s: &QiStr) -> &[u8] {
    if s.len <= 0 || s.ptr.is_null() {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(s.ptr, s.len as usize) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_safe_to_drop() {
        drop_str(EMPTY);
    }

    #[test]
    fn alloc_clone_drop_roundtrip() {
        let s = from_str("hello");
        assert_eq!(s.len, 5);
        assert_eq!(unsafe { as_str_unchecked(&s) }, "hello");

        let s2 = clone(s);
        assert_eq!(s2.ptr, s.ptr);

        drop_str(s);
        // s2 仍然有效
        assert_eq!(unsafe { as_str_unchecked(&s2) }, "hello");
        drop_str(s2);
    }

    #[test]
    fn refcount_at_one_releases() {
        let s = from_str("foo");
        let base = s.base;
        drop_str(s);
        // base 已释放 — 不能再访问，单纯确保不 panic 即可
        let _ = base;
    }

    #[test]
    fn substring_shares_backing() {
        let s = from_str("hello world");
        // 模拟 substring: 共享 base，refcount++
        let sub = clone(QiStr {
            ptr: unsafe { s.ptr.add(6) },
            len: 5,
            base: s.base,
        });
        assert_eq!(unsafe { as_str_unchecked(&sub) }, "world");
        // 父先 drop，sub 仍有效
        drop_str(s);
        assert_eq!(unsafe { as_str_unchecked(&sub) }, "world");
        drop_str(sub);
    }

    #[test]
    fn literal_no_refcount() {
        let lit = QiStr {
            ptr: c"static".as_ptr().cast(),
            len: 6,
            base: std::ptr::null(),
        };
        // clone / drop 都是 no-op（不动 refcount，不释放）
        let lit2 = clone(lit);
        drop_str(lit);
        drop_str(lit2);
        // 重复 drop 也安全
        drop_str(QiStr {
            ptr: b"x".as_ptr(),
            len: 1,
            base: std::ptr::null(),
        });
    }

    #[test]
    fn empty_string_constant() {
        assert_eq!(EMPTY.len, 0);
        assert!(EMPTY.base.is_null());
        assert_eq!(unsafe { as_str_unchecked(&EMPTY) }, "");
    }

    #[test]
    fn header_layout_is_24_bytes() {
        assert_eq!(HEADER_SIZE, 24);
        // 静态空 buffer 的 data 必须正好在偏移 HEADER_SIZE 处（与 alloc 布局一致）
        let base = &RC_CSTR_EMPTY as *const StaticEmptyBuf as usize;
        let data = RC_CSTR_EMPTY.data.as_ptr() as usize;
        assert_eq!(data - base, HEADER_SIZE);
        // 8 字节对齐
        assert_eq!(base % 8, 0);
    }

    #[test]
    fn alloc_owned_writes_magic() {
        let s = from_str("magic-check");
        unsafe {
            let h = header_of(s.base);
            assert_eq!((*h).magic, QI_STR_MAGIC);
            assert_eq!((*h).capacity, 11);
            assert_eq!((*h).refcount.load(Ordering::Relaxed), 1);
        }
        drop_str(s);
    }

    #[test]
    fn rc_cstr_retain_release_roundtrip() {
        let p = rc_cstr_from_bytes(b"hello rc");
        assert!(!p.is_null());
        unsafe {
            assert_eq!(std::ffi::CStr::from_ptr(p).to_str().unwrap(), "hello rc");
            let h = header_of(p as *const u8);
            assert_eq!((*h).refcount.load(Ordering::Relaxed), 1);
        }
        qi_string_retain(p);
        unsafe {
            let h = header_of(p as *const u8);
            assert_eq!((*h).refcount.load(Ordering::Relaxed), 2);
        }
        rc_cstr_release(p); // 2 → 1
        unsafe {
            assert_eq!(std::ffi::CStr::from_ptr(p).to_bytes(), b"hello rc");
        }
        rc_cstr_release(p); // 1 → 0，释放，不崩
    }

    #[test]
    fn size_classes_are_monotonic_and_tight() {
        for size in 257..70_000usize {
            let c = size_class(size);
            assert!(c >= size && c <= size + size / 8, "{size} -> {c}");
            assert_eq!(size_class(c), c);
            assert!(size_class(size + 1) >= c);
        }
    }

    #[test]
    fn spare_room_ends_exactly_at_the_size_class() {
        for len in POOL_MED_MAX_CAP + 1..70_000 {
            let room = spare_room(len);
            assert_eq!(allocated_bytes(len + room), allocated_bytes(len), "{len}");
            assert!(
                allocated_bytes(len + room + 1) > allocated_bytes(len),
                "{len}"
            );
        }
    }

    #[test]
    fn short_copies_are_exact() {
        let src: Vec<u8> = (1..=40).collect();
        for n in 0..=src.len() {
            let mut dst = [0u8; 48];
            unsafe { copy_short(src.as_ptr(), dst.as_mut_ptr(), n) };
            assert_eq!(dst[..n], src[..n]);
            assert!(dst[n..].iter().all(|b| *b == 0), "{n}");
        }
    }

    #[test]
    fn append_grows_across_every_size_class() {
        unsafe {
            let mut p = rc_cstr_from_bytes(b"x");
            let mut want = String::from("x");
            let piece = rc_cstr_from_str("中a");
            for _ in 0..5000 {
                p = qi_string_append(p, piece);
                want.push_str("中a");
                assert_eq!(rc_str_bytes(p).len(), want.len());
            }
            assert_eq!(CStr::from_ptr(p).to_str().unwrap(), want);
            assert_eq!(CStr::from_ptr(piece).to_str().unwrap(), "中a");
            rc_cstr_release(p);
            rc_cstr_release(piece);
        }
    }

    #[test]
    fn append_never_changes_a_shared_or_immortal_string() {
        unsafe {
            let s = "y".repeat(300);
            let p = rc_cstr_from_str(&s);
            qi_string_retain(p); // second owner
            let q = qi_string_append(p, c"!".as_ptr());
            assert_ne!(p, q);
            assert_eq!(CStr::from_ptr(p).to_str().unwrap(), s);
            assert_eq!(CStr::from_ptr(q).to_str().unwrap(), format!("{s}!"));
            assert_eq!(
                (*header_of(p as *const u8))
                    .refcount
                    .load(Ordering::Relaxed),
                1
            );
            rc_cstr_release(p);
            rc_cstr_release(q);

            let e = rc_cstr_from_bytes(b"");
            let q = qi_string_append(e, c"z".as_ptr());
            assert_eq!(CStr::from_ptr(q).to_bytes(), b"z");
            assert_eq!(CStr::from_ptr(rc_cstr_from_bytes(b"")).to_bytes(), b"");
            rc_cstr_release(q);
        }
    }

    #[test]
    fn append_self_and_null() {
        unsafe {
            for n in [3usize, 100, 1000] {
                let s = "ab".repeat(n);
                let p = rc_cstr_from_str(&s);
                let q = qi_string_append(p, p);
                assert_eq!(CStr::from_ptr(q).to_str().unwrap(), format!("{s}{s}"));
                rc_cstr_release(q);
            }
            let p = rc_cstr_from_bytes(b"abc");
            assert!(qi_string_append(p, std::ptr::null()).is_null());
            assert!(qi_string_append(std::ptr::null_mut(), c"x".as_ptr()).is_null());
        }
    }

    #[test]
    fn rc_cstr_empty_is_immortal() {
        let p1 = rc_cstr_from_bytes(b"");
        let p2 = rc_cstr_from_bytes(b"");
        assert_eq!(p1, p2, "空串应返回同一个静态 buffer");
        unsafe {
            assert_eq!(*p1, 0, "空串 data 是单个 NUL");
        }
        // 任意次 retain/release 皆 no-op，refcount 不变
        qi_string_retain(p1);
        rc_cstr_release(p1);
        rc_cstr_release(p1);
        rc_cstr_release(p1);
        assert_eq!(RC_CSTR_EMPTY.refcount.load(Ordering::Relaxed), IMMORTAL_RC);
        unsafe {
            assert_eq!(*p1, 0, "释放后仍可读（immortal 永不释放）");
        }
    }

    #[test]
    fn rc_cstr_release_foreign_pointer_no_crash() {
        // 用 CString::into_raw 造一个非 RC 指针 —— release/retain 只警告不崩不释放
        let raw = std::ffi::CString::new("foreign").unwrap().into_raw();
        qi_string_retain(raw);
        rc_cstr_release(raw);
        rc_cstr_release(raw);
        unsafe {
            // 指针未被释放、内容未被改动
            assert_eq!(std::ffi::CStr::from_ptr(raw).to_bytes(), b"foreign");
            // 归还给 CString 正常释放，避免测试泄漏
            let _ = std::ffi::CString::from_raw(raw);
        }
    }

    #[test]
    fn rc_cstr_interior_nul_allocates_full_bytes() {
        let p = rc_cstr_from_bytes(b"ab\0cd");
        unsafe {
            // C 侧 strlen 语义：在内部 NUL 处截断
            assert_eq!(std::ffi::CStr::from_ptr(p).to_bytes(), b"ab");
            // 但 buffer 完整存了 5 字节（capacity 是真实字节数）
            let h = header_of(p as *const u8);
            assert_eq!((*h).capacity, 5);
            let full = std::slice::from_raw_parts(p as *const u8, 5);
            assert_eq!(full, b"ab\0cd");
            // 尾部 NUL 仍在
            assert_eq!(*(p as *const u8).add(5), 0);
        }
        rc_cstr_release(p);
    }

    #[test]
    fn immortal_refcount_never_changes() {
        // 手工把一个 owned buffer 置成 immortal，clone/drop 皆 no-op
        let s = from_str("immortal-test");
        unsafe {
            (*header_of_mut(s.base))
                .refcount
                .store(IMMORTAL_RC, Ordering::Relaxed);
        }
        let s2 = clone(s);
        drop_str(s);
        drop_str(s2);
        drop_str(s2);
        unsafe {
            let h = header_of(s.base);
            assert_eq!((*h).refcount.load(Ordering::Relaxed), IMMORTAL_RC);
            // buffer 未被释放，数据仍可读
            assert_eq!(as_str_unchecked(&s), "immortal-test");
        }
        // 故意泄漏（immortal 语义如此）
    }

    #[test]
    fn rc_cstr_from_str_and_string() {
        let p1 = rc_cstr_from_str("你好");
        let p2 = rc_cstr_from_string(String::from("世界"));
        unsafe {
            assert_eq!(std::ffi::CStr::from_ptr(p1).to_str().unwrap(), "你好");
            assert_eq!(std::ffi::CStr::from_ptr(p2).to_str().unwrap(), "世界");
        }
        rc_cstr_release(p1);
        rc_cstr_release(p2);
    }

    #[test]
    fn from_bytes_lossy_handles_invalid() {
        let bad = &[0xFF, 0xFE, b'a'];
        let s = from_bytes_lossy(bad);
        // U+FFFD 替换符是 3 字节 UTF-8，2 个非法字节 → 2 个 FFFD + 'a'
        let st = unsafe { as_str_unchecked(&s) };
        assert!(st.ends_with('a'));
        assert!(st.chars().any(|c| c == '\u{FFFD}'));
        drop_str(s);
    }

    #[test]
    fn rc_cstr_as_str_opt_handles_unaligned_and_page_start_cstr() {
        // Unaligned C string falls back to CStr without reading BufHeader.
        let buf = [b'x', b'h', b'i', 0u8];
        let unaligned = unsafe { buf.as_ptr().add(1) as *const c_char };
        assert_eq!(unsafe { rc_cstr_as_str_opt(unaligned) }, Some("hi"));
        assert_eq!(unsafe { rc_cstr_as_bytes_opt(unaligned) }, Some(&b"hi"[..]));

        // Page-aligned allocation (offset 0 mod 4096): `p - 24` must not be probed.
        let page_layout = Layout::from_size_align(4096, 4096).unwrap();
        let page_ptr = unsafe { alloc(page_layout) };
        assert!(!page_ptr.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(b"page\0".as_ptr(), page_ptr, 5);
            assert!(!can_probe_rc_header(page_ptr as *const c_char));
            assert_eq!(rc_cstr_as_str_opt(page_ptr as *const c_char), Some("page"));
            assert_eq!(
                rc_cstr_as_bytes_opt(page_ptr as *const c_char),
                Some(&b"page"[..])
            );
            dealloc(page_ptr, page_layout);
        }
    }
}
