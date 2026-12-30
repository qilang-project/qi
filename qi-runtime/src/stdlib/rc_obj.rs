//! RC 对象分配器 —— 结构体本体 / 数组本体（QI_ARC=1 codegen 专用）。
//!
//! 与 qi_str.rs 的 RC 字符串同族：`ptr-24` 处藏 header，i8* ABI 不变。
//! header 布局（与 BufHeader 完全同形，24 字节，8 对齐）：
//! ```text
//! +-------------------+-------------------+----------------+
//! | magic (u64)       | refcount (i64)    | size (i64)     |
//! +-------------------+-------------------+----------------+ ← data（返回给 codegen 的指针）
//! | data bytes (size 字节，零初始化)                          |
//! +--------------------------------------------------------+
//! ```
//!
//! 设计要点：
//! - **绕开 memory_manager**：直接 std::alloc（顺带甩掉热路径全局 RwLock 读锁）。
//! - **零初始化**：结构体/数组的 RC 字段（字符串/嵌套结构体指针槽）天然是
//!   null，释放函数 load 到 null 时安全 no-op。
//! - **跨 magic 互认**：字符串 header（QI_STR_MAGIC）与对象 header
//!   （QI_OBJ_MAGIC）布局同形。类型混淆时（如 数组<指针> 元素既可能是串
//!   也可能是结构体）互相委托：retain 委托对方 retain；release 委托对方的
//!   **浅释放**（对象侧只释放本体，字段泄漏 —— 宁泄漏不崩）。
//! - **magic 全不符** → 一次性警告后 no-op（铁律：宁泄漏，绝不崩溃）。
//!   `qi_rc_release_any`（数组元素动态释放入口）不警告 —— 它的调用点
//!   本来就是"元素类型未知"的保守路径，遇到闭包 fat obj / 外部句柄属预期。
//!
//! QI_ARC=0 时 codegen 仍走 qi_runtime_alloc，本模块所有入口无人调用，
//! 两个分配器互不相见，无双释放可能。
//!
//! ## 已知限制：循环引用不回收
//!
//! Qi 的内存管理是**纯引用计数**（与 Swift/Objective-C ARC 同族），**不带
//! 循环收集器**：两个对象互相强持有（A.字段=B 且 B.字段=A，或闭包捕获了
//! 持有该闭包的结构体）时引用计数永不归零，整环泄漏。建议数据结构避免
//! 强循环（父子结构中让一侧只存整数 id / 句柄而非对象指针）。可用
//! `QI_RC_REPORT=1` 观测进程退出时的活跃对象/字符串/闭包计数来发现此类泄漏。

#![allow(non_snake_case)]

use std::alloc::{alloc, alloc_zeroed, dealloc, Layout};
use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use super::closure_ffi::QI_CLO_MAGIC;
use super::dict_ffi::QI_DICT_MAGIC;
use super::qi_str::{IMMORTAL_RC, QI_STR_MAGIC};

// ─────────────────── 泄漏诊断计数器（QI_RC_REPORT=1 / QI_MEM_PROF=1 时报告） ───────────────────
//
// 三类 RC 分配的活跃计数（alloc++ / 真实 dealloc--）。生产默认关（单次 relaxed 读跳过），
// 开启 QI_RC_REPORT=1 / QI_MEM_PROF=1 / QI_DEBUG_MEMORY=1 / QI_DEBUG_ADDR 时启用。

static LIVE_OBJS: AtomicI64 = AtomicI64::new(0);
static LIVE_STRS: AtomicI64 = AtomicI64::new(0);
static LIVE_CLOS: AtomicI64 = AtomicI64::new(0);
static LIVE_BYTES: AtomicI64 = AtomicI64::new(0);

static POOL_SMALL_HITS: AtomicU64 = AtomicU64::new(0);
static POOL_MED_HITS: AtomicU64 = AtomicU64::new(0);
static POOL_MISSES: AtomicU64 = AtomicU64::new(0);

/// 诊断计数开关状态：0 = 未初始化，1 = 关闭（生产默认零原子开销），2 = 开启。
static RC_DIAG_STATE: AtomicU8 = AtomicU8::new(if cfg!(test) { 2 } else { 0 });
/// 按类型/字节内存剖析开关：0 = 未初始化，1 = 关闭，2 = 开启（QI_MEM_PROF=1 / QI_DEBUG_MEMORY=1 / /debug/qi）。
static MEM_PROF_STATE: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Default)]
struct TypeMemStat {
    live_count: i64,
    live_bytes: i64,
    total_allocs: u64,
    total_bytes: u64,
    peak_live_bytes: i64,
}

#[derive(Clone)]
struct HeapBaseline {
    rss_bytes: i64,
    json_handles: i64,
    goroutines: i64,
    live_objs: i64,
    live_strs: i64,
    live_clos: i64,
    live_bytes: i64,
    types: HashMap<String, TypeMemStat>,
}

#[derive(Default)]
struct MemTracker {
    types: HashMap<String, TypeMemStat>,
    ptrs: HashMap<usize, (String, i64)>,
    baseline: Option<HeapBaseline>,
}

fn mem_tracker() -> &'static Mutex<MemTracker> {
    static TRACKER: OnceLock<Mutex<MemTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(MemTracker::default()))
}

fn env_truthy(key: &str) -> bool {
    std::env::var(key)
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

extern "C" fn rc_report_at_exit() {
    if env_truthy("QI_RC_REPORT") || env_truthy("QI_DEBUG_MEMORY") || env_truthy("QI_MEM_PROF") {
        eprintln!(
            "[qi-rc] 活跃对象={} 活跃字符串={} 活跃闭包={}",
            LIVE_OBJS.load(Ordering::Relaxed),
            LIVE_STRS.load(Ordering::Relaxed),
            LIVE_CLOS.load(Ordering::Relaxed),
        );
    }
    if env_truthy("QI_MEM_PROF") || env_truthy("QI_DEBUG_MEMORY") {
        print_mem_prof_report();
    }
}

fn print_mem_prof_report() {
    let tracker = match mem_tracker().lock() {
        Ok(t) => t,
        Err(_) => return,
    };
    let mut rows: Vec<(&String, &TypeMemStat)> = tracker.types.iter().collect();
    rows.sort_by(|a, b| {
        b.1.live_bytes
            .cmp(&a.1.live_bytes)
            .then_with(|| b.1.total_bytes.cmp(&a.1.total_bytes))
    });
    let (sh, mh, miss) = mem_pool_stats();
    let total_pool = sh + mh + miss;
    let hit_rate = if total_pool > 0 {
        (sh + mh) as f64 / total_pool as f64 * 100.0
    } else {
        0.0
    };
    eprintln!("=== Qi Memory Profiler (按类型内存统计) ===");
    eprintln!(
        "{:<24} {:>10} {:>12} {:>10} {:>12} {:>12}",
        "类型", "活跃数", "活跃字节", "累计分配", "累计字节", "峰值字节"
    );
    for (nm, st) in rows.into_iter().take(30) {
        eprintln!(
            "{:<24} {:>10} {:>12} {:>10} {:>12} {:>12}",
            nm, st.live_count, st.live_bytes, st.total_allocs, st.total_bytes, st.peak_live_bytes
        );
    }
    eprintln!(
        "TLS 对象池: 命中率 {:.1}% (小槽={}, 中槽={}, 堆穿透={}) | 当前活跃字节={}",
        hit_rate,
        sh,
        mh,
        miss,
        LIVE_BYTES.load(Ordering::Relaxed)
    );
    eprintln!("=== (提示：活跃数>0 且非全局缓存的对象需排查循环引用或忘释放句柄) ===");
}

#[cold]
#[inline(never)]
fn init_rc_diag() -> bool {
    let enabled = env_truthy("QI_RC_REPORT")
        || env_truthy("QI_MEM_PROF")
        || env_truthy("QI_DEBUG_MEMORY")
        || std::env::var("QI_DEBUG_ADDR")
            .map(|v| !v.is_empty())
            .unwrap_or(false);
    if enabled {
        if RC_DIAG_STATE
            .compare_exchange(0, 2, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            unsafe {
                libc::atexit(rc_report_at_exit);
            }
        }
        true
    } else {
        let _ = RC_DIAG_STATE.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed);
        RC_DIAG_STATE.load(Ordering::Relaxed) == 2
    }
}

#[cold]
#[inline(never)]
fn init_mem_prof() -> bool {
    let enabled = env_truthy("QI_MEM_PROF")
        || env_truthy("QI_DEBUG_MEMORY")
        || std::env::var("QI_DEBUG_ADDR")
            .map(|v| !v.is_empty())
            .unwrap_or(false);
    if enabled {
        let _ = MEM_PROF_STATE.compare_exchange(0, 2, Ordering::Relaxed, Ordering::Relaxed);
        let _ = init_rc_diag();
        true
    } else {
        let _ = MEM_PROF_STATE.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed);
        MEM_PROF_STATE.load(Ordering::Relaxed) == 2
    }
}

#[inline(always)]
fn rc_diag_enabled() -> bool {
    let s = RC_DIAG_STATE.load(Ordering::Relaxed);
    if s == 1 {
        false
    } else if s == 2 {
        true
    } else {
        init_rc_diag()
    }
}

#[inline(always)]
pub(crate) fn mem_prof_enabled() -> bool {
    let s = MEM_PROF_STATE.load(Ordering::Relaxed);
    if s == 1 {
        false
    } else if s == 2 {
        true
    } else {
        init_mem_prof()
    }
}

/// Turns on the live object counters without the much slower per-type accounting.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn enable_rc_counts_runtime() {
    RC_DIAG_STATE.store(2, Ordering::Relaxed);
}

/// 运行期动态开启按类型内存剖析（供 `/debug/qi` 诊断端使用）。
pub(crate) fn enable_mem_prof_runtime() {
    RC_DIAG_STATE.store(2, Ordering::Relaxed);
    MEM_PROF_STATE.store(2, Ordering::Relaxed);
}

#[inline]
fn record_typed_alloc(ptr: usize, type_name: &str, bytes: i64) {
    LIVE_BYTES.fetch_add(bytes, Ordering::Relaxed);
    if let Ok(mut t) = mem_tracker().lock() {
        if !t.types.contains_key(type_name) {
            t.types
                .insert(type_name.to_string(), TypeMemStat::default());
        }
        let e = t.types.get_mut(type_name).expect("inserted above");
        e.live_count += 1;
        e.live_bytes += bytes;
        e.total_allocs += 1;
        e.total_bytes += bytes.max(0) as u64;
        if e.live_bytes > e.peak_live_bytes {
            e.peak_live_bytes = e.live_bytes;
        }
        if ptr != 0 {
            t.ptrs.insert(ptr, (type_name.to_string(), bytes));
        }
    }
}

#[inline]
fn record_typed_free(ptr: usize, fallback_type: &str, fallback_bytes: i64) {
    if let Ok(mut t) = mem_tracker().lock() {
        let (nm, bytes) = if ptr != 0 {
            t.ptrs
                .remove(&ptr)
                .unwrap_or_else(|| (fallback_type.to_string(), fallback_bytes))
        } else {
            (fallback_type.to_string(), fallback_bytes)
        };
        LIVE_BYTES.fetch_sub(bytes, Ordering::Relaxed);
        if let Some(e) = t.types.get_mut(&nm) {
            e.live_count -= 1;
            e.live_bytes -= bytes;
        }
    }
}

/// Changes the size of an allocation tracked by address, which may have moved.
#[inline]
pub(crate) fn record_typed_realloc(old_ptr: usize, new_ptr: usize, new_bytes: i64) {
    if !mem_prof_enabled() {
        return;
    }
    if let Ok(mut t) = mem_tracker().lock() {
        if let Some((nm, old_bytes)) = t.ptrs.remove(&old_ptr) {
            if let Some(e) = t.types.get_mut(&nm) {
                e.resize(new_bytes - old_bytes);
            }
            t.ptrs.insert(new_ptr, (nm, new_bytes));
        }
    }
}

impl TypeMemStat {
    fn resize(&mut self, delta: i64) {
        LIVE_BYTES.fetch_add(delta, Ordering::Relaxed);
        self.live_bytes += delta;
        self.total_bytes += delta.max(0) as u64;
        self.peak_live_bytes = self.peak_live_bytes.max(self.live_bytes);
    }
}

#[inline(always)]
pub(crate) fn diag_obj_alloc() {
    if rc_diag_enabled() {
        LIVE_OBJS.fetch_add(1, Ordering::Relaxed);
    }
}
#[inline(always)]
pub(crate) fn diag_obj_free() {
    if rc_diag_enabled() {
        LIVE_OBJS.fetch_sub(1, Ordering::Relaxed);
    }
}
/// Bytes held by a string of `len` bytes. Counted by size class, so that appending within
/// one, which compiled programs do without calling the runtime, changes nothing here.
fn str_bytes(len: usize) -> i64 {
    super::qi_str::allocated_bytes(len) as i64
}
#[inline(always)]
pub(crate) fn diag_str_alloc(len: usize) {
    if rc_diag_enabled() {
        LIVE_STRS.fetch_add(1, Ordering::Relaxed);
        if mem_prof_enabled() {
            record_typed_alloc(0, "字符串", str_bytes(len));
        }
    }
}
#[inline(always)]
pub(crate) fn diag_str_free(len: usize) {
    if rc_diag_enabled() {
        LIVE_STRS.fetch_sub(1, Ordering::Relaxed);
        if mem_prof_enabled() {
            record_typed_free(0, "字符串", str_bytes(len));
        }
    }
}
/// A string grew in place from `old_len` to `new_len` bytes.
#[inline(always)]
pub(crate) fn diag_str_grow(old_len: usize, new_len: usize) {
    if mem_prof_enabled() {
        if let Ok(mut t) = mem_tracker().lock() {
            if let Some(e) = t.types.get_mut("字符串") {
                e.resize(str_bytes(new_len) - str_bytes(old_len));
            }
        }
    }
}
/// `size` is the closure's data size, without the header.
#[inline(always)]
pub(crate) fn diag_clo_alloc(size: usize) {
    if rc_diag_enabled() {
        LIVE_CLOS.fetch_add(1, Ordering::Relaxed);
        if mem_prof_enabled() {
            record_typed_alloc(0, "闭包", (HEADER_SIZE + size) as i64);
        }
    }
}
#[inline(always)]
pub(crate) fn diag_clo_free(size: usize) {
    if rc_diag_enabled() {
        LIVE_CLOS.fetch_sub(1, Ordering::Relaxed);
        if mem_prof_enabled() {
            record_typed_free(0, "闭包", (HEADER_SIZE + size) as i64);
        }
    }
}
/// A dictionary was created; its size is reported through [`record_typed_realloc`] as it grows.
#[inline(always)]
pub(crate) fn diag_dict_alloc(data: *const u8, bytes: usize) {
    diag_obj_alloc();
    if mem_prof_enabled() {
        record_typed_alloc(data as usize, "字典", bytes as i64);
    }
}
#[inline(always)]
pub(crate) fn diag_dict_free(data: *const u8) {
    diag_obj_free();
    if mem_prof_enabled() {
        record_typed_free(data as usize, "字典", 0);
    }
}

/// 测试 / 诊断用：读当前活跃计数 (对象, 字符串, 闭包)。
pub fn rc_live_counts() -> (i64, i64, i64) {
    (
        LIVE_OBJS.load(Ordering::Relaxed),
        LIVE_STRS.load(Ordering::Relaxed),
        LIVE_CLOS.load(Ordering::Relaxed),
    )
}

/// 读 TLS 对象池统计 (小槽命中, 中槽命中, 堆穿透)。
pub(crate) fn mem_pool_stats() -> (u64, u64, u64) {
    (
        POOL_SMALL_HITS.load(Ordering::Relaxed),
        POOL_MED_HITS.load(Ordering::Relaxed),
        POOL_MISSES.load(Ordering::Relaxed),
    )
}

/// 读当前追踪到的 RC 活跃字节估算值。
pub(crate) fn mem_live_bytes_total() -> i64 {
    LIVE_BYTES.load(Ordering::Relaxed)
}

/// 生成按类型堆快照 JSON（供 `/debug/qi/heap` 与 `qi top` 使用）。
pub(crate) fn mem_snapshot_json() -> String {
    let (live_objs, live_strs, live_clos) = rc_live_counts();
    let (sh, mh, miss) = mem_pool_stats();
    let total_pool = sh + mh + miss;
    let pool_hit_rate = if total_pool > 0 {
        ((sh + mh) as f64 / total_pool as f64 * 1000.0).round() / 10.0
    } else {
        0.0
    };
    let mut rows: Vec<(String, TypeMemStat)> = mem_tracker()
        .lock()
        .map(|t| {
            t.types
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    rows.sort_by(|a, b| {
        b.1.live_bytes
            .cmp(&a.1.live_bytes)
            .then_with(|| b.1.total_bytes.cmp(&a.1.total_bytes))
    });
    let types_json: Vec<serde_json::Value> = rows
        .into_iter()
        .take(50)
        .map(|(nm, st)| {
            serde_json::json!({
                "type": nm,
                "live_count": st.live_count,
                "live_bytes": st.live_bytes,
                "total_allocs": st.total_allocs,
                "total_bytes": st.total_bytes,
                "peak_live_bytes": st.peak_live_bytes,
            })
        })
        .collect();
    serde_json::json!({
        "mem_prof_enabled": mem_prof_enabled(),
        "live_objects": live_objs,
        "live_strings": live_strs,
        "live_closures": live_clos,
        "live_bytes": LIVE_BYTES.load(Ordering::Relaxed),
        "pool_small_hits": sh,
        "pool_med_hits": mh,
        "pool_misses": miss,
        "pool_hit_rate_pct": pool_hit_rate,
        "types": types_json,
    })
    .to_string()
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn current_rss_bytes() -> i64 {
    super::process_stats_ffi::qi_proc_rss_bytes()
}

#[cfg(target_arch = "wasm32")]
#[inline]
fn current_rss_bytes() -> i64 {
    (core::arch::wasm32::memory_size(0) as i64) * 65536
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn current_goroutines() -> i64 {
    crate::async_runtime::ffi::live_goroutine_count()
}

#[cfg(target_arch = "wasm32")]
#[inline]
fn current_goroutines() -> i64 {
    0
}

/// 标记当前堆状态为基线快照（供后续 `/debug/qi/heap/diff` 查慢泄漏）。
pub(crate) fn mem_mark_baseline() -> String {
    enable_mem_prof_runtime();
    let (live_objs, live_strs, live_clos) = rc_live_counts();
    let rss_bytes = current_rss_bytes();
    let json_handles = super::json_ffi::live_handle_count();
    let goroutines = current_goroutines();
    let live_bytes = LIVE_BYTES.load(Ordering::Relaxed);
    if let Ok(mut t) = mem_tracker().lock() {
        let snap = HeapBaseline {
            rss_bytes,
            json_handles,
            goroutines,
            live_objs,
            live_strs,
            live_clos,
            live_bytes,
            types: t.types.clone(),
        };
        t.baseline = Some(snap);
    }
    serde_json::json!({
        "ok": true,
        "marked_rss_bytes": rss_bytes,
        "marked_live_objects": live_objs,
        "marked_live_bytes": live_bytes,
    })
    .to_string()
}

/// 对比当前堆与基线快照的增量（ΔRSS、Δ对象、Δ字节、按类型增量排序）。
pub(crate) fn mem_diff_json() -> String {
    let (live_objs, live_strs, live_clos) = rc_live_counts();
    let rss_bytes = current_rss_bytes();
    let json_handles = super::json_ffi::live_handle_count();
    let goroutines = current_goroutines();
    let live_bytes = LIVE_BYTES.load(Ordering::Relaxed);

    let tracker = match mem_tracker().lock() {
        Ok(t) => t,
        Err(_) => return r#"{"has_baseline":false}"#.to_string(),
    };
    let Some(base) = &tracker.baseline else {
        return serde_json::json!({
            "has_baseline": false,
            "hint": "请先访问 /debug/qi/heap/mark 拍下基线快照"
        })
        .to_string();
    };

    let mut deltas: Vec<(String, i64, i64, u64)> = Vec::new();
    for (nm, cur) in &tracker.types {
        let prev = base.types.get(nm).cloned().unwrap_or_default();
        let d_cnt = cur.live_count - prev.live_count;
        let d_bytes = cur.live_bytes - prev.live_bytes;
        let d_allocs = cur.total_allocs.saturating_sub(prev.total_allocs);
        if d_cnt != 0 || d_bytes != 0 || d_allocs != 0 {
            deltas.push((nm.clone(), d_cnt, d_bytes, d_allocs));
        }
    }
    deltas.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)));

    let diff_types: Vec<serde_json::Value> = deltas
        .into_iter()
        .take(30)
        .map(|(nm, dc, db, da)| {
            serde_json::json!({
                "type": nm,
                "delta_live_count": dc,
                "delta_live_bytes": db,
                "delta_total_allocs": da,
            })
        })
        .collect();

    serde_json::json!({
        "has_baseline": true,
        "delta_rss_bytes": rss_bytes - base.rss_bytes,
        "delta_live_objects": live_objs - base.live_objs,
        "delta_live_strings": live_strs - base.live_strs,
        "delta_live_closures": live_clos - base.live_clos,
        "delta_live_bytes": live_bytes - base.live_bytes,
        "delta_json_handles": json_handles - base.json_handles,
        "delta_goroutines": goroutines - base.goroutines,
        "types": diff_types,
    })
    .to_string()
}

/// RC object buffer identification magic ("QIOBJC1" variant + version, distinct from QI_STR_MAGIC).
pub const QI_OBJ_MAGIC: u64 = 0x5149_4F42_4A43_0001;

/// Flag bit stored in `refcount` once at least one live weak handle has been created
/// for an RC allocation. Keeps normal retain/release fast-paths zero-overhead while
/// guaranteeing destruction synchronizes with `qi_weak_upgrade` before freeing.
pub(crate) const HAS_WEAK_BIT: i64 = 1 << 60;
/// Bitmask for the strong reference count inside `refcount` (excluding `HAS_WEAK_BIT`).
pub(crate) const RC_COUNT_MASK: i64 = HAS_WEAK_BIT - 1;

const _: () = assert!(HAS_WEAK_BIT < IMMORTAL_RC);

/// 对象 header（位于 data-24 处；与 qi_str::BufHeader 同形）。
#[repr(C)]
struct ObjHeader {
    magic: u64,
    refcount: AtomicI64,
    /// data 区字节数（不含 header）。
    size: i64,
}

const HEADER_SIZE: usize = std::mem::size_of::<ObjHeader>(); // 24

// Layout invariants shared across ObjHeader, BufHeader, CloHeader, and DictHeader.
const _: () = assert!(std::mem::size_of::<ObjHeader>() == 24);
const _: () = assert!(std::mem::offset_of!(ObjHeader, refcount) == 8);

/// Side-table weak control block for live-checked weak references (`弱` fields and
/// `闭包 [弱 x]` captures). Stored in weak slots instead of raw target pointers so
/// reading a dead weak reference cleanly fails instead of causing UAF or pool ABA.
struct WeakCell {
    weak_rc: AtomicI64,
    target: *mut u8,
    immortal: bool,
}

static LIVE_WEAK_CELLS: AtomicI64 = AtomicI64::new(0);

fn weak_table() -> &'static Mutex<HashMap<usize, usize>> {
    static TABLE: OnceLock<Mutex<HashMap<usize, usize>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
pub(crate) fn live_weak_cell_count() -> i64 {
    LIVE_WEAK_CELLS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn weak_table_len() -> usize {
    weak_table().lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Decrements `refcount` and returns `true` iff this call claimed final destruction.
/// If `HAS_WEAK_BIT` was set on the target, invalidates its `WeakCell` under `WEAK_TABLE`
/// before returning `true` so no concurrent `qi_weak_upgrade` can resurrect or alias it.
#[inline]
pub(crate) fn weak_try_begin_destroy(data: *const u8, refcount: &AtomicI64) -> bool {
    let cur = refcount.load(Ordering::Acquire);
    if cur >= IMMORTAL_RC {
        return false;
    }
    if cur == 1 {
        return true;
    }
    let old = refcount.fetch_sub(1, Ordering::AcqRel);
    if old == 1 {
        return true;
    }
    if old == (HAS_WEAK_BIT | 1) {
        qi_weak_invalidate(data);
        return true;
    }
    false
}

/// Invalidates the weak control block for `target` (if any) before deallocation.
/// Safe to call from both Rust drop paths and inline LLVM `qi.arc.obj_dec`.
#[no_mangle]
pub extern "C" fn qi_weak_invalidate(target: *const u8) {
    if target.is_null() {
        return;
    }
    let mut table = weak_table().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cell_addr) = table.remove(&(target as usize)) {
        unsafe {
            let cell = cell_addr as *mut WeakCell;
            (*cell).target = std::ptr::null_mut();
        }
    }
}

/// Creates (or reuses and retains) a live-checked `WeakCell` handle for `target`.
/// Returns null if `target` is null. Never mutates immortal/rodata headers.
#[no_mangle]
pub extern "C" fn qi_weak_create(target: *const u8) -> *mut u8 {
    if target.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        let magic = *(target.sub(HEADER_SIZE) as *const u64);
        let is_rc = magic == QI_OBJ_MAGIC
            || magic == QI_STR_MAGIC
            || magic == QI_CLO_MAGIC
            || magic == QI_DICT_MAGIC;
        if !is_rc {
            let cell = Box::into_raw(Box::new(WeakCell {
                weak_rc: AtomicI64::new(1),
                target: target as *mut u8,
                immortal: true,
            }));
            LIVE_WEAK_CELLS.fetch_add(1, Ordering::Relaxed);
            return cell as *mut u8;
        }
        let rc_ptr = target.sub(16) as *const AtomicI64;
        if (*rc_ptr).load(Ordering::Acquire) >= IMMORTAL_RC {
            let cell = Box::into_raw(Box::new(WeakCell {
                weak_rc: AtomicI64::new(1),
                target: target as *mut u8,
                immortal: true,
            }));
            LIVE_WEAK_CELLS.fetch_add(1, Ordering::Relaxed);
            return cell as *mut u8;
        }
        let mut table = weak_table().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&cell_addr) = table.get(&(target as usize)) {
            let cell = cell_addr as *mut WeakCell;
            (*cell).weak_rc.fetch_add(1, Ordering::Relaxed);
            return cell as *mut u8;
        }
        (*rc_ptr).fetch_or(HAS_WEAK_BIT, Ordering::AcqRel);
        let cell = Box::into_raw(Box::new(WeakCell {
            weak_rc: AtomicI64::new(1),
            target: target as *mut u8,
            immortal: false,
        }));
        LIVE_WEAK_CELLS.fetch_add(1, Ordering::Relaxed);
        table.insert(target as usize, cell as usize);
        cell as *mut u8
    }
}

/// Retains an existing `WeakCell` handle (used when copying a weak field via struct spread).
#[no_mangle]
pub extern "C" fn qi_weak_retain(cell: *const u8) {
    if cell.is_null() {
        return;
    }
    unsafe {
        (*(cell as *const WeakCell))
            .weak_rc
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// Releases a `WeakCell` handle and frees it when its weak refcount hits zero.
#[no_mangle]
pub extern "C" fn qi_weak_release(cell: *mut u8) {
    if cell.is_null() {
        return;
    }
    unsafe {
        let c = cell as *mut WeakCell;
        if (*c).immortal {
            if (*c).weak_rc.fetch_sub(1, Ordering::AcqRel) == 1 {
                drop(Box::from_raw(c));
                LIVE_WEAK_CELLS.fetch_sub(1, Ordering::Relaxed);
            }
            return;
        }
        // Lock-free decrement while weak_rc > 1.
        let mut cur = (*c).weak_rc.load(Ordering::Acquire);
        while cur > 1 {
            match (*c).weak_rc.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(next) => cur = next,
            }
        }
        // Final weak_rc drop synchronizes under WEAK_TABLE with qi_weak_create and qi_weak_invalidate.
        let should_free = {
            let mut table = weak_table().lock().unwrap_or_else(|e| e.into_inner());
            if (*c).weak_rc.fetch_sub(1, Ordering::AcqRel) == 1 {
                let tgt = (*c).target;
                if !tgt.is_null() && table.get(&(tgt as usize)) == Some(&(c as usize)) {
                    table.remove(&(tgt as usize));
                }
                true
            } else {
                false
            }
        };
        if should_free {
            drop(Box::from_raw(c));
            LIVE_WEAK_CELLS.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Attempts to upgrade a `WeakCell` into an owned (+1) strong RC reference.
/// Returns null if the weak handle is null or its target has been destroyed.
#[no_mangle]
pub extern "C" fn qi_weak_upgrade(cell: *const u8) -> *mut u8 {
    if cell.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        let c = cell as *const WeakCell;
        if (*c).immortal {
            return (*c).target;
        }
        let _table = weak_table().lock().unwrap_or_else(|e| e.into_inner());
        let tgt = (*c).target;
        if tgt.is_null() {
            return std::ptr::null_mut();
        }
        let rc_ptr = tgt.sub(16) as *const AtomicI64;
        let mut cur = (*rc_ptr).load(Ordering::Acquire);
        loop {
            if cur >= IMMORTAL_RC {
                return tgt;
            }
            if (cur & RC_COUNT_MASK) == 0 {
                return std::ptr::null_mut();
            }
            match (*rc_ptr).compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return tgt,
                Err(next) => cur = next,
            }
        }
    }
}

/// Returns 1 if the `WeakCell` still points to a live target, else 0.
#[no_mangle]
pub extern "C" fn qi_weak_is_alive(cell: *const u8) -> i64 {
    if cell.is_null() {
        return 0;
    }
    unsafe {
        let c = cell as *const WeakCell;
        if (*c).immortal {
            return i64::from(!(*c).target.is_null());
        }
        let _table = weak_table().lock().unwrap_or_else(|e| e.into_inner());
        let tgt = (*c).target;
        if tgt.is_null() {
            return 0;
        }
        let rc_ptr = tgt.sub(16) as *const AtomicI64;
        let cur = (*rc_ptr).load(Ordering::Acquire);
        i64::from(cur >= IMMORTAL_RC || (cur & RC_COUNT_MASK) > 0)
    }
}

/// 小/中 RC 对象两级线程本地池（覆盖绝大多数结构体、元组、装箱枚举、小数组）：
/// - Tier 1 (64B 槽): 24B header + ≤40B 数据（1~5 字段结构体/元组/选项/结果，每线程缓存 256 槽）
/// - Tier 2 (128B 槽): 24B header + 41..=104B 数据（6~13 字段结构体/小数组，每线程缓存 64 槽）
///
/// 跨线程释放可安全归还至释放线程本地池；线程退出时 Drop 统一释放，零泄漏。
const OBJ_POOL_SMALL_MAX: usize = 40;
const OBJ_POOL_SMALL_SLOT: usize = HEADER_SIZE + OBJ_POOL_SMALL_MAX; // 64
const OBJ_POOL_SMALL_CACHED: usize = 256;

const OBJ_POOL_MED_MAX: usize = 104;
const OBJ_POOL_MED_SLOT: usize = HEADER_SIZE + OBJ_POOL_MED_MAX; // 128
const OBJ_POOL_MED_CACHED: usize = 64;

const _: () = assert!(OBJ_POOL_SMALL_SLOT == 64);
const _: () = assert!(OBJ_POOL_MED_SLOT == 128);

#[inline(always)]
fn obj_pool_small_layout() -> Layout {
    // SAFETY: 64 > 0 且 8 是 2 的幂且 64 % 8 == 0
    unsafe { Layout::from_size_align_unchecked(OBJ_POOL_SMALL_SLOT, 8) }
}

#[inline(always)]
fn obj_pool_med_layout() -> Layout {
    // SAFETY: 128 > 0 且 8 是 2 的幂且 128 % 8 == 0
    unsafe { Layout::from_size_align_unchecked(OBJ_POOL_MED_SLOT, 8) }
}

struct ObjPool {
    small_len: usize,
    small_slots: [*mut u8; OBJ_POOL_SMALL_CACHED],
    med_len: usize,
    med_slots: [*mut u8; OBJ_POOL_MED_CACHED],
}

impl ObjPool {
    const fn new() -> Self {
        Self {
            small_len: 0,
            small_slots: [std::ptr::null_mut(); OBJ_POOL_SMALL_CACHED],
            med_len: 0,
            med_slots: [std::ptr::null_mut(); OBJ_POOL_MED_CACHED],
        }
    }
}

impl Drop for ObjPool {
    fn drop(&mut self) {
        let small_l = obj_pool_small_layout();
        for &slot in &self.small_slots[..self.small_len] {
            unsafe {
                dealloc(slot, small_l);
            }
        }
        self.small_len = 0;
        let med_l = obj_pool_med_layout();
        for &slot in &self.med_slots[..self.med_len] {
            unsafe {
                dealloc(slot, med_l);
            }
        }
        self.med_len = 0;
    }
}

thread_local! {
    static OBJ_POOL: UnsafeCell<ObjPool> = const { UnsafeCell::new(ObjPool::new()) };
}

#[inline]
unsafe fn header_of(data: *const u8) -> *mut ObjHeader {
    data.sub(HEADER_SIZE) as *mut ObjHeader
}

#[inline(always)]
fn obj_layout(size: usize) -> Layout {
    if size <= OBJ_POOL_SMALL_MAX {
        obj_pool_small_layout()
    } else if size <= OBJ_POOL_MED_MAX {
        obj_pool_med_layout()
    } else {
        Layout::from_size_align(HEADER_SIZE + size, 8).expect("invalid obj layout")
    }
}

#[inline(always)]
unsafe fn alloc_obj_zeroed_raw(size: usize) -> *mut u8 {
    if size <= OBJ_POOL_SMALL_MAX {
        let cached = OBJ_POOL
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
            if rc_diag_enabled() {
                POOL_SMALL_HITS.fetch_add(1, Ordering::Relaxed);
            }
            std::ptr::write_bytes(raw.add(HEADER_SIZE), 0, size);
            return raw;
        }
    } else if size <= OBJ_POOL_MED_MAX {
        let cached = OBJ_POOL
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
            if rc_diag_enabled() {
                POOL_MED_HITS.fetch_add(1, Ordering::Relaxed);
            }
            std::ptr::write_bytes(raw.add(HEADER_SIZE), 0, size);
            return raw;
        }
    }
    if rc_diag_enabled() {
        POOL_MISSES.fetch_add(1, Ordering::Relaxed);
    }
    let layout = obj_layout(size);
    let raw = alloc_zeroed(layout);
    if raw.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    raw
}

#[inline(always)]
unsafe fn dealloc_obj_raw(raw: *mut u8, size: usize) {
    if size <= OBJ_POOL_SMALL_MAX {
        let pushed = OBJ_POOL
            .try_with(|cell| {
                let pool = &mut *cell.get();
                if pool.small_len < OBJ_POOL_SMALL_CACHED {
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
    } else if size <= OBJ_POOL_MED_MAX {
        let pushed = OBJ_POOL
            .try_with(|cell| {
                let pool = &mut *cell.get();
                if pool.med_len < OBJ_POOL_MED_CACHED {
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
    dealloc(raw, obj_layout(size));
}

/// 进程级一次性防御日志（对象侧独立于字符串侧的开关）。
static NON_RC_OBJ_WARNED: AtomicBool = AtomicBool::new(false);

#[cold]
fn warn_non_rc_obj_once(who: &str) {
    if !NON_RC_OBJ_WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "{}: 非 RC 对象指针,已忽略(后续同类情况将静默泄漏,不再重复警告)",
            who
        );
    }
}

/// 分配一个 RC 对象（refcount=1，data 区零初始化），返回 data 指针。
/// size <= 0 时按 8 字节分配（空结构体也要一个合法可释放的本体）。
#[no_mangle]
pub extern "C" fn qi_obj_alloc(size: i64) -> *mut u8 {
    let size = if size <= 0 { 8 } else { size as usize };
    unsafe {
        let raw = alloc_obj_zeroed_raw(size);
        // 写 header（data 区已清零，写 magic/refcount/size 即可）
        let h = raw as *mut ObjHeader;
        (*h).magic = QI_OBJ_MAGIC;
        (*h).refcount = AtomicI64::new(1);
        (*h).size = size as i64;
        diag_obj_alloc();
        let data = raw.add(HEADER_SIZE);
        if mem_prof_enabled() {
            record_typed_alloc(data as usize, "对象(未标注)", (HEADER_SIZE + size) as i64);
        }
        data
    }
}

/// 分配一个带类型标签的 RC 对象（供 `QI_MEM_PROF=1` / `qi debug --memory` 代码生成调用）。
/// ABI 与 `qi_obj_alloc` 完全同形（24B header，零结构开销），仅额外登记类型名与字节数。
#[no_mangle]
pub extern "C" fn qi_obj_alloc_typed(size: i64, type_name: *const c_char) -> *mut u8 {
    let size = if size <= 0 { 8 } else { size as usize };
    unsafe {
        let raw = alloc_obj_zeroed_raw(size);
        let h = raw as *mut ObjHeader;
        (*h).magic = QI_OBJ_MAGIC;
        (*h).refcount = AtomicI64::new(1);
        (*h).size = size as i64;
        diag_obj_alloc();
        let data = raw.add(HEADER_SIZE);
        if mem_prof_enabled() {
            let nm = if type_name.is_null() {
                "对象(未标注)".to_string()
            } else {
                CStr::from_ptr(type_name).to_string_lossy().into_owned()
            };
            record_typed_alloc(data as usize, &nm, (HEADER_SIZE + size) as i64);
        }
        data
    }
}

/// 对象浅 retain（供 qi_str 跨 magic 委托；调用方已验过 OBJ magic）。
///
/// # Safety
/// data-24 起 24 字节必须是合法 ObjHeader。
pub(crate) unsafe fn obj_retain_raw(data: *const u8) {
    let h = header_of(data);
    if (*h).refcount.load(Ordering::Relaxed) >= IMMORTAL_RC {
        return;
    }
    (*h).refcount.fetch_add(1, Ordering::Relaxed);
}

/// 对象浅 release（供 qi_str 跨 magic 委托 + qi_rc_release_any）：
/// refcount--，归零时**只释放本体**（不知道字段布局，字段泄漏 —— 宁泄漏不崩）。
///
/// # Safety
/// 同 [`obj_retain_raw`]。
pub(crate) unsafe fn obj_release_shallow(data: *const u8) {
    let h = header_of(data);
    if weak_try_begin_destroy(data, &(*h).refcount) {
        let size = (*h).size as usize;
        if mem_prof_enabled() {
            record_typed_free(data as usize, "对象(未标注)", (HEADER_SIZE + size) as i64);
        }
        dealloc_obj_raw(h as *mut u8, size);
        diag_obj_free();
    }
}

/// 判别一个指针是否为 RC 字符串（STR magic）。null / OBJ / CLO / 其它 → 0。
///
/// 供 codegen 的「延迟解码 future」使用：`异步询问::<T>` 返回的 未来<T> 物理上
/// 装的是**原始回复字符串**（在飞 HTTP），而普通结构体 future 装的是结构体指针。
/// `等待` 在 IR 层用本函数区分两者：STR → JSON 解码建 T；OBJ → 直接就是 T。
/// 前提与 qi_obj_retain 相同：所有 RC 分配的 header 在 base-24 且可读。
#[no_mangle]
pub extern "C" fn qi_rc_is_string(p: *const u8) -> i64 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        i64::from(magic == QI_STR_MAGIC)
    }
}

/// 增引用：null no-op；OBJ magic → refcount++；STR magic → 委托字符串 retain；
/// CLO magic → 委托闭包 retain；其余 → 一次性警告后 no-op。
#[no_mangle]
pub extern "C" fn qi_obj_retain(p: *const u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        if magic == QI_OBJ_MAGIC {
            obj_retain_raw(p);
        } else if magic == QI_STR_MAGIC {
            super::qi_str::qi_string_retain(p as *const std::os::raw::c_char);
        } else if magic == QI_CLO_MAGIC {
            super::closure_ffi::clo_retain_raw(p);
        } else if magic == QI_DICT_MAGIC {
            super::dict_ffi::dict_retain_raw(p);
        } else {
            warn_non_rc_obj_once("qi_obj_retain");
        }
    }
}

/// 减引用（不释放！），返回**旧值**。codegen 的每类型释放函数据此决定是否
/// 走"释放字段 + qi_obj_free"路径（旧值==1 时）。
///
/// - null → 0
/// - OBJ magic → fetch_sub 返回旧值；immortal → 不减，返回当前值（≠1，永不释放）
/// - STR magic → 委托字符串**完整** release，返回 0（调用方不得再走对象释放路径）
/// - CLO magic → 委托闭包**完整** release（归零调 dtor + free），返回 0（同上）
/// - 其余 → 一次性警告后返回 0（泄漏）
#[no_mangle]
pub extern "C" fn qi_obj_dec(p: *const u8) -> i64 {
    if p.is_null() {
        return 0;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        if magic == QI_OBJ_MAGIC {
            let h = header_of(p);
            let cur = (*h).refcount.load(Ordering::Acquire);
            if cur >= IMMORTAL_RC || cur == 1 {
                return cur; // immortal != 1 never frees; cur == 1 unique non-weak fast-path
            }
            let old = (*h).refcount.fetch_sub(1, Ordering::AcqRel);
            if old == (HAS_WEAK_BIT | 1) {
                qi_weak_invalidate(p);
                return 1;
            }
            old & RC_COUNT_MASK
        } else if magic == QI_STR_MAGIC {
            super::qi_str::rc_cstr_release(p as *mut std::os::raw::c_char);
            0
        } else if magic == QI_CLO_MAGIC {
            super::closure_ffi::clo_release_raw(p);
            0
        } else if magic == QI_DICT_MAGIC {
            super::dict_ffi::dict_release_raw(p);
            0
        } else {
            warn_non_rc_obj_once("qi_obj_dec");
            0
        }
    }
}

/// 按 header size 释放对象本体。只应在 qi_obj_dec 返回 1 后调用
/// （codegen 释放函数保证）。null / magic 不符 → 警告后 no-op。
#[no_mangle]
pub extern "C" fn qi_obj_free(p: *mut u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        if magic != QI_OBJ_MAGIC {
            warn_non_rc_obj_once("qi_obj_free");
            return;
        }
        let h = header_of(p);
        let size = (*h).size as usize;
        if mem_prof_enabled() {
            record_typed_free(p as usize, "对象(未标注)", (HEADER_SIZE + size) as i64);
        }
        dealloc_obj_raw(h as *mut u8, size);
        diag_obj_free();
    }
}

/// 动态派发释放 —— 数组<指针> 元素等"编译期不知具体 RC 类型"的保守释放入口：
/// - STR magic → 字符串完整 release
/// - OBJ magic → 对象浅 release（归零只释放本体，字段泄漏）
/// - CLO magic → 闭包**完整** release（dtor 藏在对象末槽，可安全级联释放捕获）
/// - null / 其它（外部句柄…）→ **静默** no-op（此入口调用点
///   本就是元素类型未知的保守路径，混入非 RC 指针属预期，不告警）
#[no_mangle]
pub extern "C" fn qi_rc_release_any(p: *const u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let magic = *(p.sub(HEADER_SIZE) as *const u64);
        if magic == QI_OBJ_MAGIC {
            obj_release_shallow(p);
        } else if magic == QI_STR_MAGIC {
            super::qi_str::rc_cstr_release(p as *mut std::os::raw::c_char);
        } else if magic == QI_CLO_MAGIC {
            super::closure_ffi::clo_release_raw(p);
        } else if magic == QI_DICT_MAGIC {
            super::dict_ffi::dict_release_raw(p);
        }
        // 其余：静默泄漏
    }
}

// ─────────────────── 可增长数组：添加 / 弹出 的存储准备 ───────────────────
//
// 数组本体布局不变：`[len, e0, e1, …]`，每槽 8 字节，对象 header 的 size 是
// **容量**（字节）。`数组<T>()` 只分配一个长度槽，`添加` 时按需翻倍扩容。
//
// 由 codegen 在 `甲.添加(x)` / `甲.弹出()` 处调用，返回值**写回接收者那个
// 变量 / 字段**（扩容可能搬家）。元素的读写、ARC 的 retain/release 仍在
// codegen 里做 —— 这里只管「这块存储能不能原地改」。

/// 新容量（槽数，不含长度槽）：至少放得下 need 个元素，按 2 倍增长，起步 4。
fn grown_slots(cur_slots: usize, need: usize) -> usize {
    let mut cap = cur_slots.max(4);
    while cap < need {
        cap *= 2;
    }
    cap
}

/// 让 `arr` 变成**可以原地修改**、且至少还能再放 `extra` 个元素的数组，
/// 返回（可能是新的）数组指针。调用方必须把返回值写回原来存放 arr 的地方。
///
/// - `arc == 0`（QI_ARC=0 的泄漏模式）：数组本体可能不是 RC 对象，header
///   不可信 —— 每次都拷一份新的（旧的照泄漏模式的规矩不回收）。
/// - 唯一持有（refcount == 1）：容量够就原样返回；不够就 realloc 原地扩容
///   （元素槽整体搬家，所有权随槽转移，不需要 retain/release）。
/// - 被共享（refcount > 1，含 immortal）或不是 RC 对象：**写时复制** ——
///   拷出一份新数组，RC 元素（`elem_rc != 0`）逐个 retain，旧的减一次引用。
///   于是 `乙 = 甲; 甲.添加(x);` 之后 乙 还是原来的长度，不会跟着变，也不会
///   被搬家搬成野指针。函数参数在序言里被 retain 过，所以对参数 添加 也走这条。
#[no_mangle]
pub extern "C" fn qi_array_prepare_mut(
    arr: *mut u8,
    extra: i64,
    elem_rc: i64,
    arc: i64,
) -> *mut u8 {
    let extra = extra.max(0) as usize;
    let len = if arr.is_null() {
        0
    } else {
        unsafe { (*(arr as *const i64)).max(0) as usize }
    };
    let need = len + extra;

    let unique = arc != 0
        && !arr.is_null()
        && unsafe {
            let h = header_of(arr);
            (*h).magic == QI_OBJ_MAGIC && (*h).refcount.load(Ordering::Acquire) == 1
        };

    if unique {
        unsafe {
            let h = header_of(arr);
            let size = (*h).size as usize;
            let need_bytes = (need + 1) * 8;
            if size >= need_bytes {
                return arr;
            }
            let new_slots = grown_slots(size / 8 - 1, need);
            let new_bytes = (new_slots + 1) * 8;
            // 池化小对象槽位是固定尺寸（64B/128B），不能直接用 size 的 layout 调 realloc：
            // 改走新分配 + 拷贝 + 旧槽归还本地池；非池化大对象仍走原地 realloc。
            if size <= OBJ_POOL_MED_MAX {
                let raw = if new_bytes <= OBJ_POOL_MED_MAX {
                    let r = alloc_obj_zeroed_raw(new_bytes);
                    std::ptr::copy_nonoverlapping(h as *const u8, r, HEADER_SIZE + size);
                    r
                } else {
                    let layout = obj_layout(new_bytes);
                    let r = alloc(layout);
                    if r.is_null() {
                        std::alloc::handle_alloc_error(layout);
                    }
                    std::ptr::copy_nonoverlapping(h as *const u8, r, HEADER_SIZE + size);
                    std::ptr::write_bytes(r.add(HEADER_SIZE + size), 0, new_bytes - size);
                    r
                };
                dealloc_obj_raw(h as *mut u8, size);
                let new_h = raw as *mut ObjHeader;
                (*new_h).size = new_bytes as i64;
                let new_data = raw.add(HEADER_SIZE);
                record_typed_realloc(
                    arr as usize,
                    new_data as usize,
                    (HEADER_SIZE + new_bytes) as i64,
                );
                return new_data;
            }
            let raw = std::alloc::realloc(h as *mut u8, obj_layout(size), HEADER_SIZE + new_bytes);
            if raw.is_null() {
                std::alloc::handle_alloc_error(obj_layout(new_bytes));
            }
            // 新增的尾部清零：RC 元素槽必须是 null 才能安全释放
            std::ptr::write_bytes(raw.add(HEADER_SIZE + size), 0, new_bytes - size);
            let h = raw as *mut ObjHeader;
            (*h).size = new_bytes as i64;
            let new_data = raw.add(HEADER_SIZE);
            record_typed_realloc(
                arr as usize,
                new_data as usize,
                (HEADER_SIZE + new_bytes) as i64,
            );
            return new_data;
        }
    }

    // 写时复制 / 泄漏模式：新开一块，拷长度和元素
    let new_slots = if extra == 0 {
        need.max(1)
    } else {
        grown_slots(len, need)
    };
    let fresh = qi_obj_alloc(((new_slots + 1) * 8) as i64);
    if !arr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(arr as *const i64, fresh as *mut i64, len + 1);
            if arc != 0 {
                if elem_rc != 0 {
                    for i in 1..=len {
                        let e = *(fresh as *const i64).add(i) as usize as *const u8;
                        qi_obj_retain(e);
                    }
                }
                // 只放掉我们这一份引用；对方还持有，不会归零。非 RC 对象 /
                // immortal 时 qi_obj_dec 本身就是 no-op（或一次性警告）。
                let magic = *(arr.sub(HEADER_SIZE) as *const u64);
                if magic == QI_OBJ_MAGIC {
                    let old = qi_obj_dec(arr);
                    if old == 1 {
                        // 只有并发竞争才会走到：别人在这期间放掉了它。按释放
                        // 函数的约定，元素引用随旧本体一起交回 —— 我们刚才已为
                        // 新数组 retain 过，旧数组那份要还掉。
                        if elem_rc != 0 {
                            for i in 1..=len {
                                let e = *(arr as *const i64).add(i) as usize as *const u8;
                                qi_rc_release_any(e);
                            }
                        }
                        qi_obj_free(arr);
                    }
                }
            }
        }
    } else {
        unsafe {
            *(fresh as *mut i64) = 0;
        }
    }
    fresh
}

/// 紧凑 `数组<布尔>`（1 字节/元素，布局 `[len: i64, b0: u8, b1: u8, ...]`）的可写准备。
/// 语义与 [`qi_array_prepare_mut`] 完全一致（唯一持有原地复用/扩容，共享时写时复制），
/// 但按 1 字节步长计算容量与拷贝字节数（比 8 字节槽省 8× 内存）。
#[no_mangle]
pub extern "C" fn qi_array_prepare_mut_bool(arr: *mut u8, extra: i64, arc: i64) -> *mut u8 {
    let extra = extra.max(0) as usize;
    let len = if arr.is_null() {
        0
    } else {
        unsafe { (*(arr as *const i64)).max(0) as usize }
    };
    let need = len + extra;

    let unique = arc != 0
        && !arr.is_null()
        && unsafe {
            let h = header_of(arr);
            (*h).magic == QI_OBJ_MAGIC && (*h).refcount.load(Ordering::Acquire) == 1
        };

    if unique {
        unsafe {
            let h = header_of(arr);
            let size = (*h).size as usize;
            let need_bytes = 8 + need;
            if size >= need_bytes {
                return arr;
            }
            let cur_cap = size.saturating_sub(8);
            let new_slots = grown_slots(cur_cap, need);
            let new_bytes = 8 + new_slots;
            if size <= OBJ_POOL_MED_MAX {
                let raw = if new_bytes <= OBJ_POOL_MED_MAX {
                    let r = alloc_obj_zeroed_raw(new_bytes);
                    std::ptr::copy_nonoverlapping(h as *const u8, r, HEADER_SIZE + size);
                    r
                } else {
                    let layout = obj_layout(new_bytes);
                    let r = alloc(layout);
                    if r.is_null() {
                        std::alloc::handle_alloc_error(layout);
                    }
                    std::ptr::copy_nonoverlapping(h as *const u8, r, HEADER_SIZE + size);
                    std::ptr::write_bytes(r.add(HEADER_SIZE + size), 0, new_bytes - size);
                    r
                };
                dealloc_obj_raw(h as *mut u8, size);
                let new_h = raw as *mut ObjHeader;
                (*new_h).size = new_bytes as i64;
                return raw.add(HEADER_SIZE);
            }
            let raw = std::alloc::realloc(h as *mut u8, obj_layout(size), HEADER_SIZE + new_bytes);
            if raw.is_null() {
                std::alloc::handle_alloc_error(obj_layout(new_bytes));
            }
            std::ptr::write_bytes(raw.add(HEADER_SIZE + size), 0, new_bytes - size);
            let h = raw as *mut ObjHeader;
            (*h).size = new_bytes as i64;
            return raw.add(HEADER_SIZE);
        }
    }

    let new_slots = if extra == 0 {
        need.max(1)
    } else {
        grown_slots(len, need)
    };
    let fresh = qi_obj_alloc((8 + new_slots) as i64);
    if !arr.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(arr, fresh, 8 + len);
            if arc != 0 {
                let magic = *(arr.sub(HEADER_SIZE) as *const u64);
                if magic == QI_OBJ_MAGIC && qi_obj_dec(arr) == 1 {
                    qi_obj_free(arr);
                }
            }
        }
    } else {
        unsafe {
            *(fresh as *mut i64) = 0;
        }
    }
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdlib::qi_str::rc_cstr_from_bytes;
    use std::ffi::CStr;

    unsafe fn rc_of(p: *const u8) -> i64 {
        (*header_of(p)).refcount.load(Ordering::Relaxed)
    }

    #[test]
    fn alloc_writes_header_and_zeroes_data() {
        let p = qi_obj_alloc(40);
        assert!(!p.is_null());
        unsafe {
            let h = header_of(p);
            assert_eq!((*h).magic, QI_OBJ_MAGIC);
            assert_eq!((*h).size, 40);
            assert_eq!(rc_of(p), 1);
            for i in 0..40 {
                assert_eq!(*p.add(i), 0, "data 必须零初始化");
            }
        }
        qi_obj_free(p); // rc 仍为 1，直接 free（模拟 dec==1 后的调用）
    }

    #[test]
    fn alloc_zero_size_is_valid() {
        let p = qi_obj_alloc(0);
        assert!(!p.is_null());
        unsafe {
            assert_eq!((*header_of(p)).size, 8);
        }
        assert_eq!(qi_obj_dec(p), 1);
        qi_obj_free(p);
    }

    #[test]
    fn retain_dec_roundtrip() {
        let p = qi_obj_alloc(16);
        qi_obj_retain(p);
        unsafe {
            assert_eq!(rc_of(p), 2);
        }
        assert_eq!(qi_obj_dec(p), 2); // 旧值 2 → 不释放
        assert_eq!(qi_obj_dec(p), 1); // 旧值 1 → 调用方负责 free
        qi_obj_free(p);
    }

    unsafe fn arr_len(p: *const u8) -> i64 {
        *(p as *const i64)
    }

    #[test]
    fn prepare_mut_grows_unique_array_in_place_semantics() {
        // 空数组：只有长度槽
        let mut a = qi_obj_alloc(8);
        for i in 0..100i64 {
            a = qi_array_prepare_mut(a, 1, 0, 1);
            unsafe {
                let n = arr_len(a);
                *(a as *mut i64).add(n as usize + 1) = i * 10;
                *(a as *mut i64) = n + 1;
                assert!((*header_of(a)).size >= (n + 2) * 8);
                assert_eq!(rc_of(a), 1, "扩容不应改变引用计数");
            }
        }
        unsafe {
            assert_eq!(arr_len(a), 100);
            for i in 0..100 {
                assert_eq!(*(a as *const i64).add(i + 1), i as i64 * 10);
            }
        }
        assert_eq!(qi_obj_dec(a), 1);
        qi_obj_free(a);
    }

    #[test]
    fn prepare_mut_copies_shared_array_and_retains_elements() {
        let s = rc_cstr_from_bytes(b"elem");
        let a = qi_obj_alloc(16);
        unsafe {
            *(a as *mut i64) = 1;
            *(a as *mut i64).add(1) = s as usize as i64;
        }
        qi_obj_retain(a); // 两个持有者
        let b = qi_array_prepare_mut(a, 1, 1, 1);
        assert_ne!(a, b, "共享数组必须写时复制");
        unsafe {
            assert_eq!(rc_of(a), 1, "旧数组只放掉我们这一份");
            assert_eq!(rc_of(b), 1);
            assert_eq!(arr_len(b), 1);
            assert_eq!(*(b as *const i64).add(1), s as usize as i64);
            // 字符串 header 与对象 header 同形，rc_of 读得出它的引用计数
            assert_eq!(rc_of(s as *const u8), 2, "元素被两个数组各持有一份");
        }
    }

    #[test]
    fn prepare_mut_unique_with_room_returns_same_pointer() {
        let a = qi_obj_alloc(8 * 5);
        unsafe {
            *(a as *mut i64) = 2;
        }
        assert_eq!(qi_array_prepare_mut(a, 1, 0, 1), a);
        assert_eq!(qi_array_prepare_mut(a, 0, 0, 1), a);
        assert_eq!(qi_obj_dec(a), 1);
        qi_obj_free(a);
    }

    #[test]
    fn null_safety_everywhere() {
        qi_obj_retain(std::ptr::null());
        assert_eq!(qi_obj_dec(std::ptr::null()), 0);
        qi_obj_free(std::ptr::null_mut());
        qi_rc_release_any(std::ptr::null());
    }

    #[test]
    fn foreign_pointer_is_leaked_not_crashed() {
        // 非 RC 分配（无 header）：retain/dec/free 全都 no-op，不崩、不改内容
        let raw = std::ffi::CString::new("foreign-object").unwrap().into_raw();
        qi_obj_retain(raw as *const u8);
        assert_eq!(qi_obj_dec(raw as *const u8), 0);
        qi_obj_free(raw as *mut u8);
        qi_rc_release_any(raw as *const u8);
        unsafe {
            assert_eq!(CStr::from_ptr(raw).to_bytes(), b"foreign-object");
            let _ = std::ffi::CString::from_raw(raw); // 正常归还，避免测试泄漏
        }
    }

    #[test]
    fn obj_retain_delegates_to_string_rc() {
        // 类型混淆：字符串指针误入对象 retain/dec —— 委托字符串 RC，计数平衡
        let s = rc_cstr_from_bytes(b"cross-magic");
        qi_obj_retain(s as *const u8); // 字符串 rc 1 → 2
        assert_eq!(qi_obj_dec(s as *const u8), 0); // 完整 release：2 → 1，返回 0
        unsafe {
            assert_eq!(CStr::from_ptr(s).to_bytes(), b"cross-magic");
        }
        crate::stdlib::qi_str::rc_cstr_release(s); // 1 → 0 释放
    }

    #[test]
    fn string_free_delegates_to_obj_shallow() {
        // 反向混淆：对象指针误入字符串 retain/free —— 委托对象浅 RC
        let p = qi_obj_alloc(24);
        crate::stdlib::qi_str::qi_string_retain(p as *const std::os::raw::c_char); // 1 → 2
        unsafe {
            assert_eq!(rc_of(p), 2);
        }
        crate::stdlib::qi_str::rc_cstr_release(p as *mut std::os::raw::c_char); // 2 → 1
        unsafe {
            assert_eq!(rc_of(p), 1);
        }
        crate::stdlib::qi_str::rc_cstr_release(p as *mut std::os::raw::c_char); // 1 → 0 浅释放本体
    }

    #[test]
    fn release_any_dispatches_by_magic() {
        // 字符串 → 完整释放
        let s = rc_cstr_from_bytes(b"any-str");
        qi_rc_release_any(s as *const u8); // 1 → 0 释放，不崩
                                           // 对象 → 浅释放
        let p = qi_obj_alloc(16);
        qi_obj_retain(p);
        qi_rc_release_any(p as *const u8); // 2 → 1
        unsafe {
            assert_eq!(rc_of(p), 1);
        }
        qi_rc_release_any(p as *const u8); // 1 → 0 释放本体
    }

    #[test]
    fn concurrent_retain_release_is_balanced() {
        let p = qi_obj_alloc(32) as usize;
        let mut handles = Vec::new();
        for _ in 0..8 {
            handles.push(std::thread::spawn(move || {
                for _ in 0..1000 {
                    qi_obj_retain(p as *const u8);
                    assert!(qi_obj_dec(p as *const u8) > 1);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        unsafe {
            assert_eq!(rc_of(p as *const u8), 1);
        }
        assert_eq!(qi_obj_dec(p as *const u8), 1);
        qi_obj_free(p as *mut u8);
    }

    #[test]
    fn prepare_mut_bool_grows_compact_1byte_elements() {
        let mut a = qi_obj_alloc(8);
        for i in 0..200i64 {
            a = qi_array_prepare_mut_bool(a, 1, 1);
            unsafe {
                let n = arr_len(a);
                *a.add(8 + n as usize) = (i & 1) as u8;
                *(a as *mut i64) = n + 1;
                assert!((*header_of(a)).size > 8 + n);
                assert_eq!(rc_of(a), 1);
            }
        }
        unsafe {
            assert_eq!(arr_len(a), 200);
            for i in 0..200usize {
                assert_eq!(*a.add(8 + i), (i & 1) as u8);
            }
        }
        assert_eq!(qi_obj_dec(a), 1);
        qi_obj_free(a);
    }

    #[test]
    fn obj_pool_reuses_and_zeroes_small_and_med_slots() {
        for &sz in &[16i64, 40, 64, 104] {
            let p1 = qi_obj_alloc(sz);
            unsafe {
                std::ptr::write_bytes(p1, 0xAB, sz as usize);
            }
            qi_obj_free(p1);
            let p2 = qi_obj_alloc(sz);
            unsafe {
                for i in 0..(sz as usize) {
                    assert_eq!(*p2.add(i), 0, "pooled slot must be re-zeroed");
                }
            }
            qi_obj_free(p2);
        }
    }

    #[test]
    fn immortal_object_never_freed() {
        let p = qi_obj_alloc(8);
        unsafe {
            (*header_of(p))
                .refcount
                .store(IMMORTAL_RC, Ordering::Relaxed);
        }
        qi_obj_retain(p);
        let v = qi_obj_dec(p);
        assert!(
            v >= IMMORTAL_RC,
            "immortal dec 返回当前巨值，调用方不会 free"
        );
        unsafe {
            assert_eq!(rc_of(p), IMMORTAL_RC, "计数不变");
        }
        // 故意泄漏（immortal 语义）
    }

    fn weak_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
        GUARD
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn weak_ref_upgrades_live_and_blocks_dangling_and_pool_aba() {
        let _g = weak_test_guard();
        let before_cells = live_weak_cell_count();
        let before_table = weak_table_len();
        let p = qi_obj_alloc(24);
        let w1 = qi_weak_create(p);
        let w2 = qi_weak_create(p);
        assert_eq!(w1, w2, "same target shares WeakCell");
        assert_eq!(qi_weak_is_alive(w1), 1);

        let upgraded = qi_weak_upgrade(w1);
        assert_eq!(upgraded, p);
        assert_eq!(qi_obj_dec(upgraded), 2); // strong count drops 2 -> 1

        // Destroy target: strong count drops 1 -> 0 and invalidates WeakCell.
        assert_eq!(qi_obj_dec(p), 1);
        qi_obj_free(p);
        assert_eq!(qi_weak_is_alive(w1), 0);
        assert!(qi_weak_upgrade(w1).is_null(), "dead weak must return null");

        // Reallocate same size from TLS OBJ_POOL (triggers same-address ABA reuse).
        let p2 = qi_obj_alloc(24);
        assert!(
            qi_weak_upgrade(w1).is_null(),
            "old weak ref must stay null even when pool reuses target address"
        );
        assert_eq!(qi_obj_dec(p2), 1);
        qi_obj_free(p2);

        qi_weak_release(w1);
        qi_weak_release(w2);
        assert_eq!(live_weak_cell_count(), before_cells);
        assert_eq!(weak_table_len(), before_table);
    }

    #[test]
    fn weak_ref_works_on_strings_closures_and_immortals() {
        let _g = weak_test_guard();
        let before_cells = live_weak_cell_count();
        let before_table = weak_table_len();

        // Mutable RC string
        let s = rc_cstr_from_bytes(b"weak-string-target");
        let ws = qi_weak_create(s as *const u8);
        let up = qi_weak_upgrade(ws);
        assert_eq!(up, s as *mut u8);
        crate::stdlib::qi_str::rc_cstr_release(up as *mut c_char);
        crate::stdlib::qi_str::rc_cstr_release(s);
        assert!(qi_weak_upgrade(ws).is_null());
        qi_weak_release(ws);

        // Immortal string literal (must never write to rodata header)
        let imm = rc_cstr_from_bytes(b"") as *const u8;
        let wimm = qi_weak_create(imm);
        assert_eq!(qi_weak_upgrade(wimm), imm as *mut u8);
        assert_eq!(qi_weak_is_alive(wimm), 1);
        qi_weak_release(wimm);

        // Null target
        assert!(qi_weak_create(std::ptr::null()).is_null());
        assert!(qi_weak_upgrade(std::ptr::null()).is_null());
        assert_eq!(qi_weak_is_alive(std::ptr::null()), 0);
        qi_weak_retain(std::ptr::null());
        qi_weak_release(std::ptr::null_mut());

        assert_eq!(live_weak_cell_count(), before_cells);
        assert_eq!(weak_table_len(), before_table);
    }

    #[test]
    fn weak_ref_concurrent_upgrade_vs_drop_stress() {
        let _g = weak_test_guard();
        let before_cells = live_weak_cell_count();
        let before_table = weak_table_len();
        use std::sync::{Arc, Barrier};

        for _round in 0..100 {
            let p = qi_obj_alloc(32) as usize;
            let w = qi_weak_create(p as *const u8) as usize;
            let barrier = Arc::new(Barrier::new(5));
            let mut handles = Vec::new();

            for _ in 0..4 {
                let b = barrier.clone();
                qi_weak_retain(w as *const u8);
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    for _ in 0..64 {
                        let up = qi_weak_upgrade(w as *const u8);
                        if !up.is_null() {
                            if qi_obj_dec(up) == 1 {
                                qi_obj_free(up);
                            }
                        }
                    }
                    qi_weak_release(w as *mut u8);
                }));
            }

            barrier.wait();
            if qi_obj_dec(p as *const u8) == 1 {
                qi_obj_free(p as *mut u8);
            }
            for h in handles {
                h.join().unwrap();
            }
            assert!(qi_weak_upgrade(w as *const u8).is_null());
            qi_weak_release(w as *mut u8);
        }
        assert_eq!(live_weak_cell_count(), before_cells);
        assert_eq!(weak_table_len(), before_table);
    }
}
