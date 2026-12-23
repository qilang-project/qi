//! 标准库.日志 —— 分级结构化日志（文本 / JSON 双格式 + 按文件大小自动轮转）。

#![allow(non_snake_case)]

use chrono::Local;
use std::ffi::CStr;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::raw::c_char;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LogLevel {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

impl LogLevel {
    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "debug" | "调试" => Self::Debug,
            "warn" | "warning" | "警告" => Self::Warn,
            "error" | "错误" => Self::Error,
            _ => Self::Info,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

struct LoggerConfig {
    level: LogLevel,
    json_mode: bool,
    file_path: Option<PathBuf>,
    max_bytes: u64,
}

impl Default for LoggerConfig {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            json_mode: false,
            file_path: None,
            max_bytes: 0,
        }
    }
}

fn logger() -> &'static Mutex<LoggerConfig> {
    static CFG: OnceLock<Mutex<LoggerConfig>> = OnceLock::new();
    CFG.get_or_init(|| Mutex::new(LoggerConfig::default()))
}

fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

fn emit_log(level: LogLevel, msg: &str, fields_json: Option<&str>) {
    let Ok(cfg) = logger().lock() else {
        return;
    };
    if level < cfg.level {
        return;
    }
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
    let line = if cfg.json_mode {
        let mut obj = serde_json::Map::new();
        obj.insert("ts".to_string(), serde_json::Value::String(ts));
        obj.insert(
            "level".to_string(),
            serde_json::Value::String(level.label().to_string()),
        );
        obj.insert(
            "msg".to_string(),
            serde_json::Value::String(msg.to_string()),
        );
        if let Some(fj) = fields_json {
            if let Ok(serde_json::Value::Object(extra)) =
                serde_json::from_str::<serde_json::Value>(fj)
            {
                for (k, v) in extra {
                    obj.insert(k, v);
                }
            }
        }
        serde_json::Value::Object(obj).to_string()
    } else {
        let mut s = format!("[{}] [{}] {}", ts, level.label(), msg);
        if let Some(fj) = fields_json {
            if let Ok(serde_json::Value::Object(extra)) =
                serde_json::from_str::<serde_json::Value>(fj)
            {
                for (k, v) in extra {
                    s.push_str(&format!(" {}={}", k, v));
                }
            }
        }
        s
    };

    if let Some(path) = &cfg.file_path {
        if cfg.max_bytes > 0 {
            if let Ok(md) = std::fs::metadata(path) {
                if md.len() >= cfg.max_bytes {
                    let rotated = PathBuf::from(format!("{}.1", path.display()));
                    let _ = std::fs::rename(path, rotated);
                }
            }
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{}", line);
            return;
        }
    }
    eprintln!("{}", line);
}

#[no_mangle]
pub extern "C" fn qi_log_set_level(level: *const c_char) {
    if let Ok(mut cfg) = logger().lock() {
        cfg.level = LogLevel::parse(cstr_to_str(level));
    }
}

#[no_mangle]
pub extern "C" fn qi_log_set_format(fmt: *const c_char) {
    if let Ok(mut cfg) = logger().lock() {
        let f = cstr_to_str(fmt).trim().to_ascii_lowercase();
        cfg.json_mode = f == "json";
    }
}

/// 设置日志文件路径与单文件轮转上限字节数（路径为空则恢复输出到 stderr；成功返回 1）。
#[no_mangle]
pub extern "C" fn qi_log_set_file(path: *const c_char, max_bytes: i64) -> i64 {
    let p = cstr_to_str(path).trim();
    let Ok(mut cfg) = logger().lock() else {
        return 0;
    };
    if p.is_empty() {
        cfg.file_path = None;
        cfg.max_bytes = 0;
        return 1;
    }
    let pb = PathBuf::from(p);
    if let Some(parent) = pb.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    if OpenOptions::new()
        .create(true)
        .append(true)
        .open(&pb)
        .is_err()
    {
        return 0;
    }
    cfg.file_path = Some(pb);
    cfg.max_bytes = max_bytes.max(0) as u64;
    1
}

#[no_mangle]
pub extern "C" fn qi_log_debug(msg: *const c_char) {
    emit_log(LogLevel::Debug, cstr_to_str(msg), None);
}

#[no_mangle]
pub extern "C" fn qi_log_info(msg: *const c_char) {
    emit_log(LogLevel::Info, cstr_to_str(msg), None);
}

#[no_mangle]
pub extern "C" fn qi_log_warn(msg: *const c_char) {
    emit_log(LogLevel::Warn, cstr_to_str(msg), None);
}

#[no_mangle]
pub extern "C" fn qi_log_error(msg: *const c_char) {
    emit_log(LogLevel::Error, cstr_to_str(msg), None);
}

#[no_mangle]
pub extern "C" fn qi_log_with_fields(
    level: *const c_char,
    msg: *const c_char,
    fields_json: *const c_char,
) {
    emit_log(
        LogLevel::parse(cstr_to_str(level)),
        cstr_to_str(msg),
        Some(cstr_to_str(fields_json)),
    );
}
