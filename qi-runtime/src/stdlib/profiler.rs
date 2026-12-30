//! 插桩式性能剖析器 —— 线程本地无锁聚合 + Self-Time + 调用树火焰图（QI_PROF 编译期门控注入）。
//!
//! 类似 Go pprof + Brendan Gregg 火焰图：编译期（QI_PROF=1）在每个用户函数入口/出口
//! 注入 `qi_prof_enter` / `qi_prof_exit` 计时调用；热路径只在**线程本地**维护调用栈与
//! 局部计数表（零全局锁争用），在顶层函数返回、每 4096 次内层退出或线程退出时批量归并
//! 到全局表。
//!
//! ## 时间语义
//! - **总耗时（wall-inclusive）**：顶层进入至退出的墙钟耗时（递归重入只计最外层，避免膨胀）。
//! - **自身耗时（self-time）**：本帧墙钟耗时减去直接子调用耗时，真实反映「谁在烧 CPU / 等 I/O」。
//! - **调用树（folded stacks）**：按完整调用栈路径累计 self-time，可直接生成交互式 SVG 火焰图
//!   （`QI_PROF_SVG=out.svg`）、Brendan Gregg folded 文本（`QI_PROF_FOLDED=out.folded`）
//!   及带真实时间轴的 Chrome Trace JSON（`QI_TRACE=out.json`，见 trace.rs）。
//!
//! ## 环境变量
//! - `QI_PROF=1`（或 `QI_DEBUG_PROFILE=1`）：启用报告输出
//! - `QI_PROF_SVG=<路径>`：退出时写出交互式 SVG 火焰图
//! - `QI_PROF_FOLDED=<路径>`：退出时写出 folded 栈文本

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// 单个函数的累计统计。
#[derive(Clone, Copy, Default)]
struct Stat {
    name_ptr: usize,
    /// 累计墙钟纳秒（wall-inclusive，仅顶层调用累加）。
    total_ns: u128,
    /// 累计自身纳秒（self-time = 帧耗时 - 子调用耗时）。
    self_ns: u128,
    /// 调用次数（每次 enter 都 +1，含递归重入）。
    calls: u64,
}

/// 全局归并后的剖析数据（函数表 + 调用栈路径 self-time 表）。
#[derive(Default)]
struct GlobalProf {
    stats: HashMap<usize, Stat>,
    stacks: HashMap<Vec<usize>, u128>,
}

/// 线程本地调用栈帧。
struct ActiveFrame {
    key: usize,
    enter_ns: i64,
    child_ns: u128,
}

/// 线程本地无锁剖析状态（每线程一份，热路径零 Mutex）。
struct TlsProf {
    stack: Vec<ActiveFrame>,
    depth: HashMap<usize, u32>,
    local_stats: HashMap<usize, Stat>,
    local_stacks: HashMap<Vec<usize>, u128>,
    pending_exits: u32,
    last_flush_ns: i64,
    /// Finished calls waiting to be handed to the timeline recorder.
    spans: Vec<super::trace::Span>,
}

impl TlsProf {
    fn new() -> Self {
        Self {
            stack: Vec::with_capacity(32),
            depth: HashMap::new(),
            local_stats: HashMap::new(),
            local_stacks: HashMap::new(),
            pending_exits: 0,
            last_flush_ns: now_ns(),
            spans: Vec::new(),
        }
    }

    fn flush_to_global(&mut self) {
        super::trace::add_spans(&mut self.spans);
        if self.local_stats.is_empty() && self.local_stacks.is_empty() {
            self.pending_exits = 0;
            return;
        }
        if let Ok(mut g) = global_prof().lock() {
            for (k, ls) in self.local_stats.drain() {
                let e = g.stats.entry(k).or_insert(Stat {
                    name_ptr: k,
                    total_ns: 0,
                    self_ns: 0,
                    calls: 0,
                });
                e.total_ns += ls.total_ns;
                e.self_ns += ls.self_ns;
                e.calls += ls.calls;
            }
            for (path, ns) in self.local_stacks.drain() {
                *g.stacks.entry(path).or_insert(0) += ns;
            }
        }
        self.pending_exits = 0;
    }
}

impl Drop for TlsProf {
    fn drop(&mut self) {
        self.flush_to_global();
    }
}

fn global_prof() -> &'static Mutex<GlobalProf> {
    static GLOBAL: OnceLock<Mutex<GlobalProf>> = OnceLock::new();
    GLOBAL.get_or_init(|| Mutex::new(GlobalProf::default()))
}

#[inline]
fn now_ns() -> i64 {
    super::trace::epoch().elapsed().as_nanos() as i64
}

thread_local! {
    static TLS_PROF: RefCell<TlsProf> = RefCell::new(TlsProf::new());
}

const FLUSH_BATCH_EXITS: u32 = 4096;

/// Results also leave the thread this often, so that a program ended by a signal, or one being
/// watched live, is not missing the calls of a long-running caller.
const FLUSH_INTERVAL_NS: i64 = 50_000_000;
const MAX_STACK_PATH_DEPTH: usize = 64;

/// 收到中断信号的标志（信号处理器里只做这一个 async-signal-safe 的原子写）。
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
/// 报告已打印保护（atexit 与信号看门狗竞争时只打一次）。
static REPORTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn prof_signal_handler(_sig: libc::c_int) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

pub(crate) fn maybe_register_report() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        if cfg!(test) {
            return;
        }
        unsafe {
            libc::atexit(qi_prof_report);
            #[cfg(unix)]
            {
                libc::signal(
                    libc::SIGINT,
                    prof_signal_handler as *const () as libc::sighandler_t,
                );
                libc::signal(
                    libc::SIGTERM,
                    prof_signal_handler as *const () as libc::sighandler_t,
                );
            }
        }
        std::thread::Builder::new()
            .name("qi-prof-watchdog".into())
            .spawn(|| loop {
                let shutdown = SHUTDOWN.load(Ordering::SeqCst)
                    || crate::stdlib::signal_ffi::qi_signal_should_shutdown() != 0;
                if shutdown {
                    qi_prof_report();
                    std::process::exit(130);
                }
                std::thread::sleep(Duration::from_millis(50));
            })
            .ok();
    });
}

#[inline]
pub(crate) unsafe fn ptr_to_name(ptr: usize) -> String {
    if ptr == 0 {
        return "<未知>".to_string();
    }
    CStr::from_ptr(ptr as *const c_char)
        .to_string_lossy()
        .into_owned()
}

/// 函数入口：线程本地记调用次数 + 压栈，返回进入时刻（纳秒）。热路径零全局锁。
///
/// # Safety
/// `name` 必须是有效的、进程存活期不失效的 C 字符串指针（codegen 传入的 immortal 全局常量）。
#[no_mangle]
pub extern "C" fn qi_prof_enter(name: *const c_char) -> i64 {
    let ts = now_ns();
    if name.is_null() {
        return ts;
    }
    maybe_register_report();
    let key = name as usize;
    let _ = TLS_PROF.try_with(|cell| {
        let mut tls = cell.borrow_mut();
        tls.stack.push(ActiveFrame {
            key,
            enter_ns: ts,
            child_ns: 0,
        });
        *tls.depth.entry(key).or_insert(0) += 1;
        let e = tls.local_stats.entry(key).or_insert(Stat {
            name_ptr: key,
            total_ns: 0,
            self_ns: 0,
            calls: 0,
        });
        e.calls += 1;
    });
    ts
}

impl TlsProf {
    /// Finishes the innermost call: books its total and self time and its stack path.
    fn finish_top(&mut self, now: i64) {
        let Some(frame) = self.stack.pop() else {
            return;
        };
        let key = frame.key;
        let delta = (now - frame.enter_ns).max(0) as u128;
        let self_ns = delta.saturating_sub(frame.child_ns);
        if super::trace::wants_span(delta as u64) {
            self.spans.push(super::trace::Span {
                name: key,
                start_ns: frame.enter_ns as u64,
                dur_ns: delta as u64,
            });
        }
        if let Some(parent) = self.stack.last_mut() {
            parent.child_ns = parent.child_ns.saturating_add(delta);
        }

        // Direct recursion collapses to one entry, and very deep stacks are cut off.
        if self_ns > 0 || self.local_stacks.len() < 8192 {
            let mut path: Vec<usize> =
                Vec::with_capacity((self.stack.len() + 1).min(MAX_STACK_PATH_DEPTH));
            for f in &self.stack {
                if path.last().copied() != Some(f.key) && path.len() + 1 < MAX_STACK_PATH_DEPTH {
                    path.push(f.key);
                }
            }
            if path.last().copied() != Some(key) {
                path.push(key);
            }
            *self.local_stacks.entry(path).or_insert(0) += self_ns;
        }

        let depth = self.depth.entry(key).or_insert(0);
        *depth = depth.saturating_sub(1);
        let outermost = *depth == 0;
        let e = self.local_stats.entry(key).or_insert(Stat {
            name_ptr: key,
            ..Stat::default()
        });
        if outermost {
            e.total_ns += delta;
        }
        e.self_ns += self_ns;
        self.pending_exits += 1;
    }

    /// Position of the call that `qi_prof_enter` answered with `enter_ts`.
    fn find(&self, key: usize, enter_ts: i64) -> Option<usize> {
        self.stack
            .iter()
            .rposition(|f| f.key == key && f.enter_ns == enter_ts)
    }
}

/// Function exit. Calls above this one on the stack ended through an exception that nobody
/// reported, so they are finished here too.
///
/// # Safety
/// `name` as for [`qi_prof_enter`]; `enter_ts` must be what the matching enter returned.
#[no_mangle]
pub extern "C" fn qi_prof_exit(name: *const c_char, enter_ts: i64) {
    let now = now_ns();
    let _ = TLS_PROF.try_with(|cell| {
        let tls = &mut *cell.borrow_mut();
        let Some(pos) = tls.find(name as usize, enter_ts) else {
            return;
        };
        while tls.stack.len() > pos {
            tls.finish_top(now);
        }
        if tls.stack.is_empty()
            || tls.pending_exits >= FLUSH_BATCH_EXITS
            || now - tls.last_flush_ns >= FLUSH_INTERVAL_NS
        {
            tls.flush_to_global();
            tls.last_flush_ns = now;
        }
    });
}

/// An exception landed in a `捕获` block of the call identified by `name` and `enter_ts`:
/// everything it called has ended, so the time spent in the block is not booked to them.
///
/// # Safety
/// As for [`qi_prof_exit`].
#[no_mangle]
pub extern "C" fn qi_prof_unwind(name: *const c_char, enter_ts: i64) {
    let now = now_ns();
    let _ = TLS_PROF.try_with(|cell| {
        let tls = &mut *cell.borrow_mut();
        if let Some(pos) = tls.find(name as usize, enter_ts) {
            while tls.stack.len() > pos + 1 {
                tls.finish_top(now);
            }
        }
    });
}

/// 强制将当前线程的局部统计刷入全局表。
pub(crate) fn flush_current_thread() {
    let _ = TLS_PROF.try_with(|cell| cell.borrow_mut().flush_to_global());
}

/// 采集当前全局热点快照（JSON 格式，供 `/debug/qi/profile` 与 `qi top` 使用）。
pub(crate) fn prof_snapshot_json() -> String {
    flush_current_thread();
    let g = match global_prof().lock() {
        Ok(g) => g,
        Err(_) => return r#"{"enabled":false,"functions":[],"total_self_ms":0.0}"#.to_string(),
    };
    let mut rows: Vec<Stat> = g.stats.values().copied().collect();
    rows.sort_by_key(|stat| std::cmp::Reverse(stat.total_ns));
    let baseline = rows.first().map(|s| s.total_ns).unwrap_or(0).max(1);
    let total_self_ns: u128 = rows.iter().map(|s| s.self_ns).sum();

    let funcs: Vec<serde_json::Value> = rows
        .iter()
        .take(50)
        .map(|s| {
            let nm = unsafe { ptr_to_name(s.name_ptr) };
            let total_ms = s.total_ns as f64 / 1_000_000.0;
            let self_ms = s.self_ns as f64 / 1_000_000.0;
            let avg_us = if s.calls > 0 {
                s.total_ns as f64 / 1_000.0 / s.calls as f64
            } else {
                0.0
            };
            let ratio_pct = s.total_ns as f64 / baseline as f64 * 100.0;
            serde_json::json!({
                "name": nm,
                "calls": s.calls,
                "total_ms": (total_ms * 1000.0).round() / 1000.0,
                "self_ms": (self_ms * 1000.0).round() / 1000.0,
                "avg_us": (avg_us * 1000.0).round() / 1000.0,
                "ratio_pct": (ratio_pct * 10.0).round() / 10.0,
            })
        })
        .collect();

    serde_json::json!({
        "enabled": !rows.is_empty(),
        "total_self_ms": (total_self_ns as f64 / 1_000_000.0 * 1000.0).round() / 1000.0,
        "stack_count": g.stacks.len(),
        "functions": funcs,
    })
    .to_string()
}

/// 生成 Brendan Gregg folded 栈文本（单位：微秒；每行 `父;子 数值`）。
pub(crate) fn prof_folded_string() -> String {
    flush_current_thread();
    let g = match global_prof().lock() {
        Ok(g) => g,
        Err(_) => return String::new(),
    };
    let mut entries: Vec<(String, u64)> = g
        .stacks
        .iter()
        .filter_map(|(path, &ns)| {
            let us = ((ns + 500) / 1_000) as u64;
            if us == 0 {
                return None;
            }
            let names: Vec<String> = path
                .iter()
                .map(|&p| unsafe { ptr_to_name(p) }.replace(';', "_"))
                .collect();
            Some((names.join(";"), us))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    for (stack, us) in entries {
        out.push_str(&format!("{} {}\n", stack, us));
    }
    out
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn flame_color(name: &str) -> String {
    let mut h: u32 = 2166136261;
    for b in name.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16777619);
    }
    let r = 205 + (h % 50);
    let g = 75 + ((h >> 8) % 135);
    let b = 30 + ((h >> 16) % 45);
    format!("rgb({},{},{})", r, g, b)
}

/// 基于当前调用树生成自包含交互式 SVG 火焰图（纯 Rust，无需外部工具）。
pub(crate) fn prof_svg_string() -> String {
    flush_current_thread();
    let folded = prof_folded_string();
    render_flamegraph_svg(&folded, "Qi 性能火焰图 (CPU / Wall Self-Time)")
}

/// 纯函数：将 folded 栈文本渲染为交互式 SVG 火焰图。
pub fn render_flamegraph_svg(folded: &str, title: &str) -> String {
    let mut samples: Vec<(Vec<String>, u64)> = Vec::new();
    let mut total_us: u64 = 0;
    for line in folded.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((stack_part, val_part)) = line.rsplit_once(' ') {
            if let Ok(v) = val_part.parse::<u64>() {
                if v > 0 {
                    let frames: Vec<String> =
                        stack_part.split(';').map(|s| s.to_string()).collect();
                    total_us = total_us.saturating_add(v);
                    samples.push((frames, v));
                }
            }
        }
    }
    if total_us == 0 {
        return format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="900" height="120" viewBox="0 0 900 120"><rect width="100%" height="100%" fill="#fafafa"/><text x="450" y="65" text-anchor="middle" fill="#52525b" font-family="PingFang SC,system-ui,sans-serif" font-size="16">{} — 无数据</text></svg>"##,
            xml_escape(title)
        );
    }
    samples.sort_by(|a, b| a.0.cmp(&b.0));

    let max_depth = samples.iter().map(|(f, _)| f.len()).max().unwrap_or(1);
    let width: f64 = 1200.0;
    let margin: f64 = 16.0;
    let inner_w = width - 2.0 * margin;
    let frame_h: f64 = 20.0;
    let header_h: f64 = 52.0;
    let footer_h: f64 = 36.0;
    let height = header_h + ((max_depth + 1) as f64) * frame_h + footer_h;

    // 按层合并相邻相同栈前缀的块
    struct RectFrame {
        depth: usize,
        name: String,
        start: u64,
        val: u64,
    }
    let mut rects: Vec<RectFrame> = Vec::new();
    // 底层汇总帧 "全部"
    rects.push(RectFrame {
        depth: 0,
        name: "全部".to_string(),
        start: 0,
        val: total_us,
    });

    // 活跃前缀栈：每层记录 (name, start, acc_val)
    let mut active: Vec<(String, u64, u64)> = Vec::new();
    let mut cursor: u64 = 0;

    for (frames, v) in &samples {
        let mut common = 0usize;
        while common < active.len() && common < frames.len() && active[common].0 == frames[common] {
            common += 1;
        }
        // 关闭不再共享的层
        while active.len() > common {
            let depth = active.len();
            let (nm, st, acc) = active.pop().unwrap();
            rects.push(RectFrame {
                depth,
                name: nm,
                start: st,
                val: acc,
            });
        }
        // 给仍在活跃的祖先累加值
        for slot in &mut active {
            slot.2 += *v;
        }
        // 开启新层
        for nm in &frames[common..] {
            active.push((nm.clone(), cursor, *v));
        }
        cursor += *v;
    }
    while !active.is_empty() {
        let depth = active.len();
        let (nm, st, acc) = active.pop().unwrap();
        rects.push(RectFrame {
            depth,
            name: nm,
            start: st,
            val: acc,
        });
    }

    let mut svg = String::with_capacity(rects.len() * 240 + 1024);
    svg.push_str(&format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<style>
  text {{ font-family: "PingFang SC","Microsoft YaHei",system-ui,monospace; }}
  .frame {{ cursor: pointer; }}
  .frame:hover rect {{ stroke: #111827; stroke-width: 1.2; opacity: 0.92; }}
  .label {{ font-size: 12px; fill: #18181b; pointer-events: none; }}
</style>
<rect width="100%" height="100%" fill="#fafafa"/>
<text x="{cx}" y="28" text-anchor="middle" font-size="18" font-weight="600" fill="#18181b">{title}</text>
<text x="{cx}" y="44" text-anchor="middle" font-size="12" fill="#52525b">{total_ms:.3} ms</text>
"##,
        w = width,
        h = height,
        cx = width / 2.0,
        title = xml_escape(title),
        total_ms = total_us as f64 / 1000.0
    ));

    let base_y = height - footer_h - frame_h;
    for r in rects {
        let x = margin + (r.start as f64 / total_us as f64) * inner_w;
        let rw = (r.val as f64 / total_us as f64) * inner_w;
        if rw < 0.8 {
            continue;
        }
        let y = base_y - (r.depth as f64) * frame_h;
        let pct = r.val as f64 / total_us as f64 * 100.0;
        let ms = r.val as f64 / 1000.0;
        let color = if r.depth == 0 {
            "#e4e4e7".to_string()
        } else {
            flame_color(&r.name)
        };
        let escaped = xml_escape(&r.name);
        let tip = format!("{} ({:.3} ms, {:.1}%)", escaped, ms, pct);
        svg.push_str(&format!(
            r##"<g class="frame"><title>{tip}</title><rect x="{x:.1}" y="{y:.1}" width="{rw:.1}" height="{rh:.1}" rx="2" fill="{color}" stroke="#ffffff" stroke-width="0.5"/>"##,
            tip = tip,
            x = x,
            y = y,
            rw = rw.max(1.0),
            rh = frame_h - 1.0,
            color = color
        ));
        // 宽度足够放字时裁切显示函数名
        if rw >= 34.0 {
            let max_chars = ((rw - 8.0) / 10.5).floor() as usize;
            let disp = if max_chars == 0 {
                String::new()
            } else if r.name.chars().count() > max_chars {
                let mut s: String = r.name.chars().take(max_chars.saturating_sub(1)).collect();
                s.push('…');
                xml_escape(&s)
            } else {
                escaped
            };
            if !disp.is_empty() {
                svg.push_str(&format!(
                    r#"<text class="label" x="{tx:.1}" y="{ty:.1}">{disp}</text>"#,
                    tx = x + 4.0,
                    ty = y + 14.0,
                    disp = disp
                ));
            }
        }
        svg.push_str("</g>\n");
    }

    svg.push_str("</svg>\n");
    svg
}

/// atexit 报告：按总耗时降序打印每函数的 调用次数 / 总耗时 / 自身耗时 / 均耗时 / 占比，
/// 并按需写出 `QI_PROF_FOLDED` / `QI_PROF_SVG`。时间线（`QI_TRACE`）见 trace.rs。
#[no_mangle]
pub extern "C" fn qi_prof_report() {
    if REPORTED.swap(true, Ordering::SeqCst) {
        return;
    }
    flush_current_thread();
    super::trace::finish();
    if std::env::var("QI_PROF")
        .map(|v| v == "0" || v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
    {
        return;
    }

    let rows: Vec<Stat> = match global_prof().lock() {
        Ok(g) => {
            let mut v: Vec<Stat> = g.stats.values().copied().collect();
            v.sort_by_key(|stat| std::cmp::Reverse(stat.total_ns));
            v
        }
        Err(_) => return,
    };
    if rows.is_empty() {
        return;
    }
    let baseline = rows.first().map(|s| s.total_ns).unwrap_or(0).max(1);

    eprintln!("=== Qi Profiler (wall-inclusive + self-time) ===");
    eprintln!(
        "{:<26} {:>10} {:>12} {:>12} {:>12} {:>8}",
        "函数", "调用次数", "总耗时(ms)", "自身(ms)", "每次(µs)", "占比%"
    );
    for s in &rows {
        let nm = unsafe { ptr_to_name(s.name_ptr) };
        let total_ms = s.total_ns as f64 / 1_000_000.0;
        let self_ms = s.self_ns as f64 / 1_000_000.0;
        let avg_us = if s.calls > 0 {
            s.total_ns as f64 / 1_000.0 / s.calls as f64
        } else {
            0.0
        };
        let ratio_pct = s.total_ns as f64 / baseline as f64 * 100.0;
        eprintln!(
            "{:<26} {:>10} {:>12.3} {:>12.3} {:>12.3} {:>7.1}%",
            nm, s.calls, total_ms, self_ms, avg_us, ratio_pct
        );
    }
    eprintln!("=== (占比以最大值为 100% 基准；自身耗时已扣除子调用) ===");

    if let Ok(path) = std::env::var("QI_PROF_FOLDED") {
        if !path.is_empty() {
            let folded = prof_folded_string();
            if std::fs::write(&path, folded).is_ok() {
                eprintln!("[qi-prof] 已写出 folded 调用栈: {}", path);
            }
        }
    }
    if let Ok(path) = std::env::var("QI_PROF_SVG") {
        if !path.is_empty() {
            let svg = prof_svg_string();
            if std::fs::write(&path, svg).is_ok() {
                eprintln!("[qi-prof] 已写出火焰图 SVG: {}", path);
            }
        }
    }
}

/// 测试用：读某函数名指针的 (调用次数, 总纳秒)。
#[cfg(test)]
pub fn prof_stat(name: *const c_char) -> Option<(u64, u128)> {
    flush_current_thread();
    let g = global_prof().lock().ok()?;
    g.stats.get(&(name as usize)).map(|s| (s.calls, s.total_ns))
}

/// 测试用：读某函数名指针的自身耗时纳秒。
#[cfg(test)]
pub fn prof_self_stat(name: *const c_char) -> Option<u128> {
    flush_current_thread();
    let g = global_prof().lock().ok()?;
    g.stats.get(&(name as usize)).map(|s| s.self_ns)
}

#[cfg(test)]
struct TestSessionGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for TestSessionGuard {
    fn drop(&mut self) {
        let mut g = global_prof().lock().unwrap_or_else(|e| e.into_inner());
        g.stats.clear();
        g.stacks.clear();
        let _ = TLS_PROF.try_with(|c| {
            let mut tls = c.borrow_mut();
            tls.stack.clear();
            tls.depth.clear();
            tls.local_stats.clear();
            tls.local_stacks.clear();
            tls.pending_exits = 0;
        });
    }
}

#[cfg(test)]
fn test_session() -> TestSessionGuard {
    static TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let lock = TEST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    {
        let mut g = global_prof().lock().unwrap_or_else(|e| e.into_inner());
        g.stats.clear();
        g.stacks.clear();
    }
    let _ = TLS_PROF.try_with(|c| {
        let mut tls = c.borrow_mut();
        tls.stack.clear();
        tls.depth.clear();
        tls.local_stats.clear();
        tls.local_stacks.clear();
        tls.pending_exits = 0;
    });
    TestSessionGuard { _lock: lock }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn test_basic_accum_and_count() {
        let _session = test_session();
        let n = CString::new("测试函数A").unwrap();
        let p = n.as_ptr();
        for _ in 0..5 {
            let t = qi_prof_enter(p);
            std::thread::sleep(std::time::Duration::from_micros(50));
            qi_prof_exit(p, t);
        }
        let (calls, total) = prof_stat(p).expect("应有统计");
        assert_eq!(calls, 5);
        assert!(total > 0, "总耗时应 > 0");
    }

    #[test]
    fn finished_calls_are_visible_while_the_caller_still_runs() {
        let _session = test_session();
        let caller = CString::new("常驻函数").unwrap();
        let callee = CString::new("内层函数").unwrap();
        let outer = qi_prof_enter(caller.as_ptr());
        std::thread::sleep(std::time::Duration::from_millis(60));
        let inner = qi_prof_enter(callee.as_ptr());
        qi_prof_exit(callee.as_ptr(), inner);
        // Asked from another thread: `prof_stat` merges the calling thread's own results.
        let name = callee.as_ptr() as usize;
        let seen = std::thread::spawn(move || prof_stat(name as *const c_char));
        assert_eq!(seen.join().unwrap().map(|s| s.0), Some(1));
        qi_prof_exit(caller.as_ptr(), outer);
    }

    #[test]
    fn test_self_time_subtracts_child_and_builds_flamegraph() {
        let _session = test_session();
        let parent = CString::new("父函数").unwrap();
        let child = CString::new("子函数").unwrap();
        let tp = qi_prof_enter(parent.as_ptr());
        let tc = qi_prof_enter(child.as_ptr());
        std::thread::sleep(std::time::Duration::from_millis(2));
        qi_prof_exit(child.as_ptr(), tc);
        qi_prof_exit(parent.as_ptr(), tp);

        let (_, p_total) = prof_stat(parent.as_ptr()).unwrap();
        let p_self = prof_self_stat(parent.as_ptr()).unwrap();
        let c_self = prof_self_stat(child.as_ptr()).unwrap();
        assert!(c_self >= 1_000_000, "子函数 self_ns 应至少 1ms");
        assert!(p_self < p_total, "父函数 self_ns 应扣除子函数耗时");
        let folded = prof_folded_string();
        assert!(
            folded.contains("父函数;子函数 "),
            "folded 应包含调用路径: {}",
            folded
        );
        let svg = prof_svg_string();
        assert!(svg.contains("<svg") && svg.contains("父函数") && svg.contains("子函数"));
    }

    #[test]
    fn exception_ends_the_callee_at_the_catch() {
        let _session = test_session();
        let sleep = |ms| std::thread::sleep(Duration::from_millis(ms));
        let (outer, thrower) = (
            CString::new("捕获者").unwrap(),
            CString::new("抛出者").unwrap(),
        );
        let t = qi_prof_enter(outer.as_ptr());
        qi_prof_enter(thrower.as_ptr());
        sleep(3);
        // longjmp skipped the exit of 抛出者
        qi_prof_unwind(outer.as_ptr(), t);
        sleep(30);
        qi_prof_exit(outer.as_ptr(), t);

        let (calls, thrown_ns) = prof_stat(thrower.as_ptr()).unwrap();
        assert_eq!(calls, 1);
        assert!(thrown_ns >= 3_000_000, "time before the throw is kept");
        assert!(prof_self_stat(outer.as_ptr()).unwrap() >= 30_000_000);
        assert!(prof_folded_string().contains("捕获者;抛出者 "));
    }

    /// `甲` calls itself, the inner call throws and the outer one catches.
    #[test]
    fn exception_through_recursion_unwinds_to_the_right_call() {
        let _session = test_session();
        let name = CString::new("递归抛出").unwrap();
        let outer = qi_prof_enter(name.as_ptr());
        std::thread::sleep(Duration::from_millis(1));
        qi_prof_enter(name.as_ptr());
        qi_prof_unwind(name.as_ptr(), outer);
        TLS_PROF.with(|c| assert_eq!(c.borrow().stack.len(), 1));
        qi_prof_exit(name.as_ptr(), outer);
        assert_eq!(prof_stat(name.as_ptr()).unwrap().0, 2);
    }

    #[test]
    fn test_recursion_outermost_only() {
        let _session = test_session();
        let n = CString::new("测试递归B").unwrap();
        let p = n.as_ptr();
        let t1 = qi_prof_enter(p);
        std::thread::sleep(std::time::Duration::from_micros(20));
        let t2 = qi_prof_enter(p);
        std::thread::sleep(std::time::Duration::from_micros(20));
        let t3 = qi_prof_enter(p);
        std::thread::sleep(std::time::Duration::from_micros(20));
        qi_prof_exit(p, t3);
        qi_prof_exit(p, t2);
        qi_prof_exit(p, t1);
        let (calls, total) = prof_stat(p).expect("应有统计");
        assert_eq!(calls, 3, "3 次调用");
        assert!(total >= 40_000, "至少最外层墙钟");
        assert!(total < 200_000_000, "只计最外层一次（不因递归重复膨胀）");
    }

    #[test]
    fn test_concurrent_names_isolated() {
        let a = CString::new("并发函数A").unwrap();
        let b = CString::new("并发函数B").unwrap();
        let a_key = a.as_ptr() as usize;
        let b_key = b.as_ptr() as usize;

        {
            let _session = test_session();
            let ta = std::thread::spawn(move || {
                for _ in 0..37 {
                    let p = a_key as *const c_char;
                    let t = qi_prof_enter(p);
                    qi_prof_exit(p, t);
                }
            });
            let tb = std::thread::spawn(move || {
                for _ in 0..53 {
                    let p = b_key as *const c_char;
                    let t = qi_prof_enter(p);
                    qi_prof_exit(p, t);
                }
            });
            ta.join().unwrap();
            tb.join().unwrap();
            assert_eq!(prof_stat(a.as_ptr()).unwrap().0, 37);
            assert_eq!(prof_stat(b.as_ptr()).unwrap().0, 53);
        }

        let _session = test_session();
        let t = qi_prof_enter(a.as_ptr());
        qi_prof_exit(a.as_ptr(), t);
        assert_eq!(prof_stat(a.as_ptr()).unwrap().0, 1);
        assert!(prof_stat(b.as_ptr()).is_none());
    }
}
