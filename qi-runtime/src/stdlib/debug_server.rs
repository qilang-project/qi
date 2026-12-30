//! 内置运行时诊断 HTTP 服务（`/debug/qi`，对标 Go `net/http/pprof`）。
//!
//! 开启方式（二选一）：
//! 1. 环境变量 `QI_DEBUG_ADDR=127.0.0.1:46060`（零代码改动，程序启动即监听）
//! 2. 代码里调用 `标准库.进程统计.启动诊断服务("127.0.0.1:46060")`
//!
//! 端点清单：
//! - `GET /debug/qi`              — 中文实时诊断仪表盘（自动刷新）
//! - `GET /debug/qi/stats`        — 进程统计 JSON（CPU%、RSS、峰值、线程、FD、协程、句柄、对象池）
//! - `GET /debug/qi/history`      — 最近的 CPU / 内存 / 对象 / 协程 / 线程曲线 JSON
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
    super::trace::start_live();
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
            write_http(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                include_bytes!("debug_dashboard.html"),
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
        "/debug/qi/history" => {
            let body = super::trace::history_json();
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

/// 程序入口统一诊断初始化（由生成的 `main` 序言调用一次，无环境变量时 <2µs 返回）：
/// - `QI_TRACE` 非空 → 开始录制时间线（见 trace.rs）
/// - `QI_DEBUG_ADDR` 非空 → 自动启动 `/debug/qi` 后台 HTTP 诊断服务
/// - `QI_DEBUG_STACK=1` → 安装 Unix 崩溃信号处理器
/// - `QI_RC_REPORT=1` / `QI_MEM_PROF=1` / `QI_DEBUG_MEMORY=1` → 立即注册 atexit 内存报告
#[no_mangle]
pub extern "C" fn qi_diag_init() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        super::trace::init_from_env();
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
