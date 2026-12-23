//! 内置运行时诊断 HTTP 服务（`/debug/qi`，对标 Go `net/http/pprof`）。
//!
//! 开启方式（二选一）：
//! 1. 环境变量 `QI_DEBUG_ADDR=127.0.0.1:46060`（零代码改动，程序启动即监听）
//! 2. 代码里调用 `标准库.进程统计.启动诊断服务("127.0.0.1:46060")`
//!
//! 端点清单：
//! - `GET /debug/qi`              — 中文实时诊断仪表盘（自动刷新）
//! - `GET /debug/qi/stats`        — 进程统计 JSON（CPU%、RSS、峰值、线程、FD、协程、句柄、对象池）
//! - `GET /debug/qi/heap`         — 按类型 RC 堆分布 JSON
//! - `GET /debug/qi/heap/mark`    — 拍下当前堆基线快照
//! - `GET /debug/qi/heap/diff`    — 对比当前堆与基线增量（慢泄漏定位）
//! - `GET /debug/qi/goroutines`   — 活跃协程转储 JSON（ID、运行耗时、线程名）
//! - `GET /debug/qi/profile`      — CPU 热点 JSON（`?format=folded` / `?format=svg` 出火焰图）
//! - `GET /debug/qi/stack`        — 当前反修饰中文调用栈文本

#![allow(non_snake_case)]

use std::ffi::CStr;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static SERVER_STARTED: AtomicBool = AtomicBool::new(false);

/// 启动后台诊断 HTTP 服务（幂等；成功返回 1，地址无效或端口占用返回 0）。
pub fn start_debug_server(addr: &str) -> bool {
    let addr = addr.trim();
    if addr.is_empty() {
        return false;
    }
    if SERVER_STARTED.swap(true, Ordering::SeqCst) {
        return true;
    }
    super::rc_obj::enable_mem_prof_runtime();
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            SERVER_STARTED.store(false, Ordering::SeqCst);
            eprintln!("[qi-debug] 无法监听诊断地址 {}: {}", addr, e);
            return false;
        }
    };
    let bound = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| addr.to_string());
    eprintln!("[qi-debug] 运行时诊断服务已启动: http://{}/debug/qi", bound);

    std::thread::Builder::new()
        .name("qi-debug-http".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                handle_conn(stream);
            }
        })
        .ok();
    true
}

fn write_http(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut buf = [0u8; 4096];
    let n = match stream.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let raw_path = first_line.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = match raw_path.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw_path, ""),
    };

    match path {
        "/" | "/debug/qi" | "/debug/qi/" => {
            let html = render_dashboard_html();
            write_http(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
            );
        }
        "/debug/qi/stats" => {
            let body = super::process_stats_ffi::stats_json_string();
            write_http(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/debug/qi/heap" => {
            let body = super::rc_obj::mem_snapshot_json();
            write_http(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/debug/qi/heap/mark" => {
            let body = super::rc_obj::mem_mark_baseline();
            write_http(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/debug/qi/heap/diff" => {
            let body = super::rc_obj::mem_diff_json();
            write_http(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/debug/qi/goroutines" => {
            let body = crate::async_runtime::ffi::goroutines_dump_json();
            write_http(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/debug/qi/profile" => {
            if query.contains("format=svg") {
                let svg = super::profiler::prof_svg_string();
                write_http(
                    &mut stream,
                    "200 OK",
                    "image/svg+xml; charset=utf-8",
                    svg.as_bytes(),
                );
            } else if query.contains("format=folded") {
                let folded = super::profiler::prof_folded_string();
                write_http(
                    &mut stream,
                    "200 OK",
                    "text/plain; charset=utf-8",
                    folded.as_bytes(),
                );
            } else {
                let body = super::profiler::prof_snapshot_json();
                write_http(
                    &mut stream,
                    "200 OK",
                    "application/json; charset=utf-8",
                    body.as_bytes(),
                );
            }
        }
        "/debug/qi/stack" => {
            let body = super::backtrace_ffi::capture_demangled_backtrace();
            write_http(
                &mut stream,
                "200 OK",
                "text/plain; charset=utf-8",
                body.as_bytes(),
            );
        }
        _ => {
            write_http(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"Not Found. Try /debug/qi",
            );
        }
    }
}

fn render_dashboard_html() -> String {
    r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>Qi 运行时诊断面板 (/debug/qi)</title>
<style>
  body { font-family: "PingFang SC", system-ui, sans-serif; background:#0f172a; color:#e2e8f0; margin:0; padding:24px; }
  h1 { margin:0 0 16px; font-size:20px; }
  .grid { display:grid; grid-template-columns:repeat(auto-fit,minmax(170px,1fr)); gap:12px; margin-bottom:20px; }
  .card { background:#1e293b; border-radius:10px; padding:14px; border:1px solid #334155; }
  .k { font-size:12px; color:#94a3b8; }
  .v { font-size:22px; font-weight:600; margin-top:4px; color:#38bdf8; }
  .row { display:grid; grid-template-columns:1fr 1fr; gap:16px; }
  @media (max-width:900px) { .row { grid-template-columns:1fr; } }
  table { width:100%; border-collapse:collapse; font-size:13px; }
  th, td { text-align:left; padding:6px 8px; border-bottom:1px solid #334155; }
  th { color:#94a3b8; font-weight:500; }
  .bar { display:flex; gap:10px; margin-bottom:16px; flex-wrap:wrap; }
  a, button { background:#334155; color:#f8fafc; border:none; border-radius:6px; padding:6px 12px; font-size:13px; text-decoration:none; cursor:pointer; }
  a:hover, button:hover { background:#475569; }
  pre { background:#020617; padding:10px; border-radius:6px; overflow:auto; font-size:12px; max-height:220px; }
</style>
</head>
<body>
<h1>Qi 运行时诊断面板 <code>/debug/qi</code></h1>
<div class="bar">
  <button onclick="markBase()">拍下堆基线 (/heap/mark)</button>
  <button onclick="loadDiff()">查看堆增量 (/heap/diff)</button>
  <a href="/debug/qi/profile?format=svg" target="_blank">打开 CPU 火焰图 SVG</a>
  <a href="/debug/qi/stats" target="_blank">原始 stats JSON</a>
  <a href="/debug/qi/goroutines" target="_blank">协程转储 JSON</a>
</div>
<div class="grid" id="cards"></div>
<div class="row">
  <div class="card"><h3>按类型 RC 堆分布</h3><table id="heapTbl"></table></div>
  <div class="card"><h3>CPU 热点 (QI_PROF=1)</h3><table id="profTbl"></table></div>
</div>
<div class="row" style="margin-top:16px;">
  <div class="card"><h3>活跃协程转储</h3><table id="goTbl"></table></div>
  <div class="card"><h3>堆快照增量 Diff</h3><pre id="diffOut">点击上方「拍下堆基线」后查看增量</pre></div>
</div>
<script>
const fmtB = b => b >= 1048576 ? (b/1048576).toFixed(2)+' MB' : b >= 1024 ? (b/1024).toFixed(1)+' KB' : b+' B';
async function refresh() {
  const [st, hp, go, pr] = await Promise.all([
    fetch('/debug/qi/stats').then(r=>r.json()),
    fetch('/debug/qi/heap').then(r=>r.json()),
    fetch('/debug/qi/goroutines').then(r=>r.json()),
    fetch('/debug/qi/profile').then(r=>r.json()),
  ]);
  document.getElementById('cards').innerHTML = [
    ['PID', st.pid],
    ['瞬时 CPU%', st.cpu_percent.toFixed(1)+'%'],
    ['常驻内存 RSS', fmtB(st.rss_bytes)],
    ['峰值 RSS', fmtB(st.peak_rss_bytes)],
    ['活跃协程', st.goroutines],
    ['线程 / FD', st.thread_count + ' / ' + st.open_fd_count],
    ['活跃 RC 对象', hp.live_objects + ' / 串 ' + hp.live_strings],
    ['TLS 池命中率', hp.pool_hit_rate_pct.toFixed(1)+'%'],
  ].map(([k,v])=>`<div class="card"><div class="k">${k}</div><div class="v">${v}</div></div>`).join('');

  document.getElementById('heapTbl').innerHTML = '<tr><th>类型</th><th>活跃数</th><th>活跃字节</th><th>累计分配</th></tr>' +
    (hp.types||[]).slice(0,12).map(t=>`<tr><td>${t.type}</td><td>${t.live_count}</td><td>${fmtB(t.live_bytes)}</td><td>${t.total_allocs}</td></tr>`).join('');

  document.getElementById('profTbl').innerHTML = '<tr><th>函数</th><th>次数</th><th>总计(ms)</th><th>自身(ms)</th></tr>' +
    (pr.functions||[]).slice(0,12).map(f=>`<tr><td>${f.name}</td><td>${f.calls}</td><td>${f.total_ms}</td><td>${f.self_ms}</td></tr>`).join('');

  document.getElementById('goTbl').innerHTML = '<tr><th>协程ID</th><th>运行耗时(ms)</th><th>线程</th></tr>' +
    (go.items||[]).slice(0,15).map(g=>`<tr><td>#${g.id}</td><td>${g.age_ms}</td><td>${g.thread}</td></tr>`).join('');
}
async function markBase() {
  const r = await fetch('/debug/qi/heap/mark').then(r=>r.json());
  document.getElementById('diffOut').textContent = '已拍下基线:\n' + JSON.stringify(r, null, 2);
}
async function loadDiff() {
  const r = await fetch('/debug/qi/heap/diff').then(r=>r.json());
  document.getElementById('diffOut').textContent = JSON.stringify(r, null, 2);
}
refresh();
setInterval(refresh, 2000);
</script>
</body>
</html>"#.to_string()
}

/// 程序入口统一诊断初始化（由生成的 `main` 序言调用一次，无环境变量时 <2µs 返回）：
/// - `QI_DEBUG_ADDR` 非空 → 自动启动 `/debug/qi` 后台 HTTP 诊断服务
/// - `QI_DEBUG_STACK=1` → 安装 Unix 崩溃信号处理器
/// - `QI_RC_REPORT=1` / `QI_MEM_PROF=1` / `QI_DEBUG_MEMORY=1` → 立即注册 atexit 内存报告
#[no_mangle]
pub extern "C" fn qi_diag_init() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        if let Ok(addr) = std::env::var("QI_DEBUG_ADDR") {
            if !addr.trim().is_empty() {
                start_debug_server(&addr);
            }
        }
        if std::env::var("QI_DEBUG_STACK")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            super::backtrace_ffi::install_crash_handler();
        }
        // 触发 RC 诊断开关的惰性初始化（即便全程 0 分配也能按需打印报告）
        let _ = super::rc_obj::mem_prof_enabled();
    });
}

/// FFI：`标准库.进程统计.启动诊断服务(地址: 字符串): 整数`
#[no_mangle]
pub extern "C" fn qi_proc_start_debug_server(addr: *const c_char) -> i64 {
    if addr.is_null() {
        return 0;
    }
    let s = unsafe { CStr::from_ptr(addr) }.to_string_lossy();
    i64::from(start_debug_server(&s))
}
