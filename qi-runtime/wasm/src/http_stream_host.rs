//! WASM HTTP stream FFI (`标准库.HTTP流` + `qi_llm_stream_open_raw` backend).
//!
//! Backed by `http_host::WasmHttpResponse` (`Cursor<Vec<u8>>`) since wasm32-wasip1 is
//! single-threaded and browser/Worker HTTP runs via synchronous `qi_host_http_call`.
//! Preserves exact native FFI signatures, handle numbering, state codes, and UTF-8
//! multi-byte boundary safety.

use std::collections::HashMap;
use std::io::Read;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::http_host::{http_request_raw, WasmHttpResponse};
use crate::stdlib::qi_str::rc_cstr_from_string;

pub const STATE_DATA: i64 = 0;
pub const STATE_TIMEOUT: i64 = 1;
pub const STATE_EOF: i64 = 2;
pub const STATE_ERROR: i64 = 3;
pub const STATE_NO_STREAM: i64 = 4;

const READ_BUF: usize = 8 * 1024;
static NEXT_HANDLE: AtomicI64 = AtomicI64::new(700_001);

struct WasmHttpStream {
    status: i64,
    headers: String,
    response: Mutex<WasmHttpResponse>,
    last_state: Mutex<i64>,
    error_msg: Mutex<String>,
    partial_char: Mutex<Vec<u8>>,
    finished: Mutex<bool>,
}

static STREAMS: OnceLock<Mutex<HashMap<i64, Arc<WasmHttpStream>>>> = OnceLock::new();

fn pool() -> &'static Mutex<HashMap<i64, Arc<WasmHttpStream>>> {
    STREAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_stream(handle: i64) -> Option<Arc<WasmHttpStream>> {
    pool().lock().ok()?.get(&handle).cloned()
}

fn read_cstr(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe { std::ffi::CStr::from_ptr(p) }
        .to_str()
        .ok()
        .map(|s| s.to_string())
}

fn empty_cstr() -> *mut c_char {
    rc_cstr_from_string(String::new())
}

fn set_state(stream: &WasmHttpStream, state: i64) {
    if let Ok(mut s) = stream.last_state.lock() {
        *s = state;
    }
}

fn set_error(stream: &WasmHttpStream, msg: String) {
    if let Ok(mut e) = stream.error_msg.lock() {
        *e = msg;
    }
    set_state(stream, STATE_ERROR);
}

pub(crate) fn register_response(response: WasmHttpResponse) -> i64 {
    let status = response.status().as_u16() as i64;
    let headers = response.headers_json().to_string();
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let stream = Arc::new(WasmHttpStream {
        status,
        headers,
        response: Mutex::new(response),
        last_state: Mutex::new(STATE_DATA),
        error_msg: Mutex::new(String::new()),
        partial_char: Mutex::new(Vec::new()),
        finished: Mutex::new(false),
    });
    match pool().lock() {
        Ok(mut p) => {
            p.insert(handle, stream);
            handle
        }
        Err(_) => -2,
    }
}

#[no_mangle]
pub extern "C" fn qi_http_stream_open(
    method: *const c_char,
    url: *const c_char,
    headers_json: *const c_char,
    body: *const c_char,
    _connect_timeout_ms: i64,
    _total_timeout_ms: i64,
) -> i64 {
    let (Some(method_text), Some(url_text)) = (read_cstr(method), read_cstr(url)) else {
        return -1;
    };
    if url_text.trim().is_empty() {
        return -1;
    }
    let method_upper = method_text.trim().to_ascii_uppercase();
    match method_upper.as_str() {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" => {}
        _ => return -1,
    }
    let headers_text = read_cstr(headers_json).unwrap_or_default();
    if !headers_text.trim().is_empty() {
        match serde_json::from_str::<serde_json::Value>(&headers_text) {
            Ok(serde_json::Value::Object(_)) => {}
            _ => return -1,
        }
    }
    let body_text = read_cstr(body).unwrap_or_default();
    match http_request_raw(&method_upper, &url_text, &body_text, &headers_text) {
        Ok(resp) => register_response(resp),
        Err(_) => -3,
    }
}

fn read_chunk(stream: &WasmHttpStream) -> Option<Vec<u8>> {
    if stream.finished.lock().map(|v| *v).unwrap_or(false) {
        set_state(stream, STATE_EOF);
        return None;
    }
    let mut buf = vec![0u8; READ_BUF];
    let n = match stream.response.lock() {
        Ok(mut resp) => match resp.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                set_error(stream, format!("读取响应体失败: {}", e));
                return None;
            }
        },
        Err(_) => {
            set_error(stream, "流锁异常".to_string());
            return None;
        }
    };
    if n == 0 {
        if let Ok(mut done) = stream.finished.lock() {
            *done = true;
        }
        set_state(stream, STATE_EOF);
        return None;
    }
    buf.truncate(n);
    Some(buf)
}

#[no_mangle]
pub extern "C" fn qi_http_stream_status(handle: i64) -> i64 {
    match get_stream(handle) {
        Some(s) => s.status,
        None => -1,
    }
}

#[no_mangle]
pub extern "C" fn qi_http_stream_headers(handle: i64) -> *mut c_char {
    match get_stream(handle) {
        Some(s) => rc_cstr_from_string(s.headers.clone()),
        None => empty_cstr(),
    }
}

#[no_mangle]
pub extern "C" fn qi_http_stream_read_bytes(handle: i64, _timeout_ms: i64) -> i64 {
    let Some(stream) = get_stream(handle) else {
        return 0;
    };
    match read_chunk(&stream) {
        Some(bytes) => {
            set_state(&stream, STATE_DATA);
            crate::stdlib::bytes_ffi::register_bytes(bytes)
        }
        None => 0,
    }
}

#[no_mangle]
pub extern "C" fn qi_http_stream_read(handle: i64, _timeout_ms: i64) -> *mut c_char {
    let Some(stream) = get_stream(handle) else {
        return empty_cstr();
    };
    let new_bytes = match read_chunk(&stream) {
        Some(b) => b,
        None => {
            if stream.last_state.lock().map(|s| *s).unwrap_or(STATE_EOF) == STATE_EOF {
                let leftover = stream
                    .partial_char
                    .lock()
                    .map(|mut b| std::mem::take(&mut *b))
                    .unwrap_or_default();
                if !leftover.is_empty() {
                    set_error(
                        &stream,
                        format!(
                            "响应体结尾有 {} 个字节凑不成完整字符（不是合法 UTF-8）",
                            leftover.len()
                        ),
                    );
                }
            }
            return empty_cstr();
        }
    };

    let mut pending = match stream.partial_char.lock() {
        Ok(mut held) => {
            let mut v = std::mem::take(&mut *held);
            v.extend_from_slice(&new_bytes);
            v
        }
        Err(_) => new_bytes,
    };

    let valid_len = match std::str::from_utf8(&pending) {
        Ok(_) => pending.len(),
        Err(e) => {
            if e.error_len().is_some() {
                set_error(
                    &stream,
                    format!("响应体含非法 UTF-8 字节（偏移 {}）", e.valid_up_to()),
                );
                return empty_cstr();
            }
            e.valid_up_to()
        }
    };
    let tail = pending.split_off(valid_len);
    if let Ok(mut held) = stream.partial_char.lock() {
        *held = tail;
    }

    set_state(&stream, STATE_DATA);
    match String::from_utf8(pending) {
        Ok(s) => rc_cstr_from_string(s),
        Err(e) => rc_cstr_from_string(String::from_utf8_lossy(e.as_bytes()).into_owned()),
    }
}

#[no_mangle]
pub extern "C" fn qi_http_stream_state(handle: i64) -> i64 {
    match get_stream(handle) {
        Some(s) => s.last_state.lock().map(|v| *v).unwrap_or(STATE_ERROR),
        None => STATE_NO_STREAM,
    }
}

#[no_mangle]
pub extern "C" fn qi_http_stream_error(handle: i64) -> *mut c_char {
    match get_stream(handle) {
        Some(s) => rc_cstr_from_string(s.error_msg.lock().map(|v| v.clone()).unwrap_or_default()),
        None => empty_cstr(),
    }
}

#[no_mangle]
pub extern "C" fn qi_http_stream_close(handle: i64) -> i64 {
    let removed = pool().lock().ok().and_then(|mut p| p.remove(&handle));
    if removed.is_some() {
        1
    } else {
        0
    }
}
