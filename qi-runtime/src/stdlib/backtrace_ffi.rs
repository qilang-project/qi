//! 中文符号反修饰与调用栈回溯（`qi_demangle` + 崩溃/异常栈打印）。
//!
//! Qi 编译器把非 ASCII 标识符按 UTF-8 逐字节十六进制编码为 `_Z_<HEX>`
//! （macOS Mach-O 前缀多一个 `_` 即 `__Z_<HEX>`；闭包 trampoline 为 `__tramp__Z_<HEX>`）。
//! 本模块把 `std::backtrace::Backtrace` 中的全部修饰符号还原成可读的中文
//! `包名.函数名`，并支持 `QI_DEBUG_STACK=1` 下安装 Unix 崩溃信号处理器。

#![allow(non_snake_case)]

use std::backtrace::Backtrace;
use std::os::raw::c_char;
use std::sync::OnceLock;

/// 把单个 hex 字符转成 0..=15。
#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 将单个 Qi 修饰符号（如 `_Z_E4B8BBE7A88BE5BA8F24E6B8B2E69F932331`）解码为中文可读形式
/// （如 `主程序.渲染`）。非 Qi 符号返回 `None`。
pub fn demangle_qi_symbol(sym: &str) -> Option<String> {
    let mut s = sym.trim();
    let mut is_tramp = false;
    if let Some(rest) = s
        .strip_prefix("___tramp_")
        .or_else(|| s.strip_prefix("__tramp_"))
    {
        is_tramp = true;
        s = rest;
    }
    let hex = s.strip_prefix("__Z_").or_else(|| s.strip_prefix("_Z_"))?;
    if hex.is_empty() || hex.len() % 2 != 0 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut raw = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_val(bytes[i])?;
        let lo = hex_val(bytes[i + 1])?;
        raw.push((hi << 4) | lo);
        i += 2;
    }
    let decoded = String::from_utf8(raw).ok()?;
    // 去掉 `#元数` 后缀并把 `包名$函数名` 换成 `包名.函数名`
    let base = match decoded.rsplit_once('#') {
        Some((head, arity)) if !arity.is_empty() && arity.chars().all(|c| c.is_ascii_digit()) => {
            head
        }
        _ => decoded.as_str(),
    };
    let readable = base.replace('$', ".");
    if is_tramp {
        Some(format!("{} [函数值入口]", readable))
    } else {
        Some(readable)
    }
}

/// 扫描一整段文本（如 Backtrace 输出），把其中出现的全部 Qi 修饰符号替换成中文名。
pub fn demangle_text(text: &str) -> String {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    while i < n {
        let rest = &text[i..];
        let prefix_len = if rest.starts_with("___tramp__Z_") {
            12
        } else if rest.starts_with("__tramp__Z_") {
            11
        } else if rest.starts_with("__Z_") {
            4
        } else if rest.starts_with("_Z_") {
            3
        } else {
            0
        };
        if prefix_len > 0 {
            // 扫描紧随其后的连续十六进制字符
            let mut j = i + prefix_len;
            while j < n && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            if j > i + prefix_len {
                let candidate = &text[i..j];
                if let Some(cn) = demangle_qi_symbol(candidate) {
                    out.push_str(&cn);
                    i = j;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 抓取当前调用栈并反修饰全部 Qi 中文符号，过滤运行时内部噪声帧。
pub fn capture_demangled_backtrace() -> String {
    let raw = Backtrace::force_capture().to_string();
    let demangled = demangle_text(&raw);
    let mut lines = Vec::new();
    let mut skip_at = false;
    for line in demangled.lines() {
        let trimmed = line.trim();
        let is_internal = trimmed.contains("capture_demangled_backtrace")
            || trimmed.contains("qi_exc_throw")
            || trimmed.contains("throw_with")
            || trimmed.contains("qi_backtrace_string")
            || trimmed.contains("std::backtrace::Backtrace");
        if is_internal {
            skip_at = true;
            continue;
        }
        if skip_at && trimmed.starts_with("at ") {
            skip_at = false;
            continue;
        }
        skip_at = false;
        lines.push(line);
    }
    lines.join("\n")
}

/// FFI：获取反修饰后的中文调用栈字符串（返回 RC 字符串，由调用方常规 ARC 管理）。
#[no_mangle]
pub extern "C" fn qi_backtrace_string() -> *mut c_char {
    crate::stdlib::qi_str::rc_cstr_from_string(capture_demangled_backtrace())
}

/// FFI：打印当前反修饰后的中文调用栈到 stderr。
#[no_mangle]
pub extern "C" fn qi_print_backtrace() {
    eprintln!("=== Qi 调用栈 ===");
    eprintln!("{}", capture_demangled_backtrace());
}

#[cfg(unix)]
extern "C" fn crash_signal_handler(sig: libc::c_int) {
    unsafe {
        let msg: &[u8] = match sig {
            libc::SIGSEGV => {
                "\n[qi-crash] 收到 SIGSEGV (非法内存访问)，原生调用栈如下:\n".as_bytes()
            }
            libc::SIGBUS => "\n[qi-crash] 收到 SIGBUS (总线错误)，原生调用栈如下:\n".as_bytes(),
            libc::SIGILL => "\n[qi-crash] 收到 SIGILL (非法指令)，原生调用栈如下:\n".as_bytes(),
            _ => "\n[qi-crash] 收到致命信号，原生调用栈如下:\n".as_bytes(),
        };
        let _ = libc::write(libc::STDERR_FILENO, msg.as_ptr() as *const _, msg.len());
        let mut addrs: [*mut libc::c_void; 64] = [std::ptr::null_mut(); 64];
        let count = libc::backtrace(addrs.as_mut_ptr(), 64);
        if count > 0 {
            libc::backtrace_symbols_fd(addrs.as_ptr(), count, libc::STDERR_FILENO);
        }
        // 恢复默认处理并重新触发，保留核心转储与正确退出码
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// 安装崩溃信号处理器（幂等，仅 Unix；由 `QI_DEBUG_STACK=1` 触发）。
pub fn install_crash_handler() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        #[cfg(unix)]
        unsafe {
            libc::signal(
                libc::SIGSEGV,
                crash_signal_handler as *const () as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGBUS,
                crash_signal_handler as *const () as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGILL,
                crash_signal_handler as *const () as libc::sighandler_t,
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demangles_chinese_pkg_fn_and_trampoline() {
        // "主程序$渲染#1"
        let sym = "_Z_E4B8BBE7A88BE5BA8F24E6B8B2E69F932331";
        assert_eq!(demangle_qi_symbol(sym).as_deref(), Some("主程序.渲染"));

        let macho = "__Z_E4B8BBE7A88BE5BA8F24E6B8B2E69F932331";
        assert_eq!(demangle_qi_symbol(macho).as_deref(), Some("主程序.渲染"));

        let tramp = "___tramp__Z_E4B8BBE7A88BE5BA8F24E6B8B2E69F932331";
        assert_eq!(
            demangle_qi_symbol(tramp).as_deref(),
            Some("主程序.渲染 [函数值入口]")
        );
    }

    #[test]
    fn demangles_embedded_symbols_in_backtrace_text() {
        let sample = "   0: __Z_E4B8BBE7A88BE5BA8F24E6B8B2E69F932331 + 48\n   1: main + 12";
        let out = demangle_text(sample);
        assert!(out.contains("0: 主程序.渲染 + 48"), "got: {}", out);
        assert!(out.contains("1: main + 12"));
    }

    #[test]
    fn non_qi_symbols_untouched() {
        assert_eq!(demangle_qi_symbol("main"), None);
        assert_eq!(demangle_qi_symbol("_Z_nothex"), None);
    }
}
