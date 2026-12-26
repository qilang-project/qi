//! HTTP/2 server FFI
//!
//! 用 `h2` + `tokio-rustls` 把 HTTP/2 over TLS 暴露给 qi 上层。
//! 设计要点：qi 业务侧仍按 HTTP/1.1 报文处理（处理原始请求字节 函数）。
//! 这里在 runtime 层做 h2 ↔ HTTP/1.1 报文的转换；全程走字节，二进制上传下载不变形。
//!
//! 同时支持 ALPN 回退到 HTTP/1.1：如果客户端不支持 h2，仍走 1.1 路径。

#![allow(non_snake_case)]

use bytes::Bytes;
use h2::server;
use http::Response;
use std::ffi::{c_void, CStr};
use std::io::BufReader;
use std::os::raw::c_char;
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

/// qi 端 处理原始请求字节(应用值, 请求字节句柄) -> 响应字节句柄
/// 传进来的是闭包对象，经 trampoline 调用，首参是闭包对象本身（env）。
/// 用 C-unwind 让 panic 能传播。
type QiProcessFn = unsafe extern "C-unwind" fn(*const c_void, *const c_void, i64) -> i64;

fn cstr_to_string(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe { Some(CStr::from_ptr(p).to_string_lossy().into_owned()) }
}

fn load_certs(path: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("打开证书 {} 失败: {}", path, e))?;
    let mut reader = BufReader::new(file);
    let certs: Result<Vec<_>, _> = rustls_pemfile::certs(&mut reader).collect();
    let certs = certs.map_err(|e| format!("解析证书 {} 失败: {}", path, e))?;
    if certs.is_empty() {
        return Err(format!("{} 不包含证书", path));
    }
    Ok(certs)
}

fn load_private_key(path: &str) -> Result<PrivateKeyDer<'static>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("打开私钥 {} 失败: {}", path, e))?;
    let mut reader = BufReader::new(file);
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|e| format!("解析私钥 {} 失败: {}", path, e))?
        .ok_or_else(|| format!("{} 不包含可用私钥", path))?;
    Ok(key)
}

/// 把 h2 请求拼成 HTTP/1.1 报文字节，供 qi 端 `处理原始请求字节` 解析。
/// - 若请求未显式带 `Host`，用 HTTP/2 `:authority` 补写 `Host` 头；
/// - 按 RFC 9113 §8.2.3 将多条 `cookie` 头用 `"; "` 合并为单条 `Cookie:` 头。
fn build_http1_request(
    method: &str,
    path: &str,
    authority: Option<&str>,
    headers: &http::HeaderMap,
    body: &[u8],
) -> Vec<u8> {
    let mut out = format!("{method} {path} HTTP/1.1\r\n").into_bytes();
    if headers.get(http::header::HOST).is_none() {
        if let Some(auth) = authority.filter(|a| !a.is_empty()) {
            out.extend_from_slice(b"Host: ");
            out.extend_from_slice(auth.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
    }
    let mut cookies: Vec<&[u8]> = Vec::new();
    for (name, value) in headers {
        // 跳过 h2 伪头 (:method, :path, :scheme, :authority) — http::HeaderMap 不含冒号头。
        if name == http::header::COOKIE {
            cookies.push(value.as_bytes());
            continue;
        }
        if name == http::header::TRANSFER_ENCODING {
            continue;
        }
        out.extend_from_slice(name.as_str().as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if !cookies.is_empty() {
        out.extend_from_slice(b"Cookie: ");
        for (i, c) in cookies.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(b"; ");
            }
            out.extend_from_slice(c);
        }
        out.extend_from_slice(b"\r\n");
    }
    if !body.is_empty() && headers.get(http::header::CONTENT_LENGTH).is_none() {
        out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

/// status / headers / body
type ParsedResponse = (u16, Vec<(String, String)>, Vec<u8>);

/// 解析 qi 返回的 HTTP/1.1 响应报文，拆出 status / headers / body（body 原样字节）
fn parse_http1_response(raw: &[u8]) -> Option<ParsedResponse> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head.split("\r\n");
    // "HTTP/1.1 200 OK"
    let status: u16 = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();
    Some((status, headers, raw[header_end + 4..].to_vec()))
}

#[derive(Debug, PartialEq, Eq)]
enum ReadBodyError {
    Stream,
    TooLarge,
}

async fn read_request_body(
    mut body: h2::RecvStream,
    max_bytes: usize,
) -> Result<Vec<u8>, ReadBodyError> {
    let mut buf = Vec::new();
    while let Some(chunk) = body.data().await {
        match chunk {
            Ok(b) => {
                if buf.len().saturating_add(b.len()) > max_bytes {
                    return Err(ReadBodyError::TooLarge);
                }
                let _ = body.flow_control().release_capacity(b.len());
                buf.extend_from_slice(&b);
            }
            Err(_) => return Err(ReadBodyError::Stream),
        }
    }
    Ok(buf)
}

fn call_qi_handler(process_fn_addr: usize, app_addr: usize, request: Vec<u8>) -> Option<Vec<u8>> {
    use crate::stdlib::bytes_ffi::{free_bytes, persistent_arc, register_bytes, take_bytes};
    let req = register_bytes(request);
    let _locals = crate::stdlib::task_local_ffi::TaskScope::enter(None);
    // panic 隔离
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let env = process_fn_addr as *const c_void;
        let func: QiProcessFn = crate::stdlib::closure_ffi::closure_trampoline(env);
        func(env, app_addr as *const c_void, req)
    }));
    free_bytes(req);
    match result {
        // 0 = 处理函数想直接写客户端 socket（SSE / 流式），这里没有可写的 socket
        Ok(0) => {
            eprintln!("[qi-h2] 流式响应不支持 HTTP/2 服务，请用 运行应用_TLS");
            None
        }
        // 负句柄 = 预构建的持久响应（缓存体），只借用不释放
        Ok(h) if h < 0 => persistent_arc(h).map(|a| a.to_vec()),
        Ok(h) => take_bytes(h),
        Err(_) => {
            eprintln!("[qi-h2] handler panic recovered");
            None
        }
    }
}

fn fallback_500() -> (u16, Vec<(String, String)>, Vec<u8>) {
    (
        500,
        vec![("content-type".into(), "text/plain; charset=utf-8".into())],
        b"Internal Server Error".to_vec(),
    )
}

fn send_h2_simple_error(mut respond: server::SendResponse<Bytes>, status: u16, msg: &'static [u8]) {
    if let Ok(resp) = Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .header("content-length", msg.len())
        .body(())
    {
        if let Ok(mut send_stream) = respond.send_response(resp, msg.is_empty()) {
            if !msg.is_empty() {
                let _ = send_stream.send_data(Bytes::from_static(msg), true);
            }
        }
    }
}

/// 构造 h2 响应头：跳过 hop-by-hop 头及非法 header 行（避免单个坏头导致整条 stream 被 reset）。
fn build_h2_response(status: u16, headers: &[(String, String)]) -> Option<Response<()>> {
    let mut resp = Response::builder().status(status).body(()).ok()?;
    for (name, value) in headers {
        let lname = name.to_ascii_lowercase();
        if lname == "connection"
            || lname == "keep-alive"
            || lname == "proxy-connection"
            || lname == "transfer-encoding"
            || lname == "upgrade"
        {
            continue;
        }
        let Ok(hname) = http::header::HeaderName::from_bytes(name.as_bytes()) else {
            eprintln!("[qi-h2] skip invalid response header name: {:?}", name);
            continue;
        };
        let Ok(hval) = http::header::HeaderValue::from_str(value) else {
            eprintln!("[qi-h2] skip invalid response header value for {}", name);
            continue;
        };
        resp.headers_mut().append(hname, hval);
    }
    Some(resp)
}

/// 大小写不敏感检查 HTTP/1.1 响应头是否要求关闭连接（Connection: close）。
fn response_has_connection_close(head: &[u8]) -> bool {
    head.split(|&b| b == b'\n').skip(1).any(|raw_line| {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            return false;
        };
        if !line[..colon]
            .trim_ascii()
            .eq_ignore_ascii_case(b"connection")
        {
            return false;
        }
        line[colon + 1..]
            .split(|&b| b == b',')
            .any(|token| token.trim_ascii().eq_ignore_ascii_case(b"close"))
    })
}

/// 一次 HTTP/2 流处理：拿到 request → 拼 raw HTTP/1.1 → 调 qi → 解析响应 → 发回
async fn handle_h2_stream(
    request: http::Request<h2::RecvStream>,
    mut respond: server::SendResponse<Bytes>,
    process_fn_addr: usize,
    app_addr: usize,
    max_body_bytes: usize,
) {
    let (parts, body) = request.into_parts();
    if let Some(cl) = parts
        .headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
    {
        if cl > max_body_bytes {
            send_h2_simple_error(respond, 413, b"413 Payload Too Large");
            return;
        }
    }

    let method = parts.method.as_str().to_string();
    let path_q = parts
        .uri
        .path_and_query()
        .map(|pq| pq.to_string())
        .unwrap_or_else(|| "/".to_string());
    let authority = parts.uri.authority().map(|a| a.as_str());

    let body_bytes = match read_request_body(body, max_body_bytes).await {
        Ok(b) => b,
        Err(ReadBodyError::TooLarge) => {
            send_h2_simple_error(respond, 413, b"413 Payload Too Large");
            return;
        }
        Err(ReadBodyError::Stream) => {
            eprintln!("[qi-h2] request body stream aborted before EOF");
            return;
        }
    };
    let raw = build_http1_request(&method, &path_q, authority, &parts.headers, &body_bytes);

    let qi_resp =
        tokio::task::spawn_blocking(move || call_qi_handler(process_fn_addr, app_addr, raw))
            .await
            .ok()
            .flatten();

    let (status, headers, body) = match qi_resp.as_deref().and_then(parse_http1_response) {
        Some(t) => t,
        None => fallback_500(),
    };

    let http_resp = match build_h2_response(status, &headers) {
        Some(r) => r,
        None => {
            let (s, h, _) = fallback_500();
            match build_h2_response(s, &h) {
                Some(r) => r,
                None => return,
            }
        }
    };

    let send_result = respond.send_response(http_resp, body.is_empty());
    if let Ok(mut send_stream) = send_result {
        if !body.is_empty() {
            let _ = send_stream.send_data(Bytes::from(body), true);
        }
    }
}

async fn h2_serve_inner(
    cert_path: String,
    key_path: String,
    host: String,
    port: u16,
    process_fn_addr: usize,
    app_addr: usize,
) -> Result<(), String> {
    crate::io::tls_provider::install_default_provider();

    let certs = load_certs(&cert_path)?;
    let key = load_private_key(&key_path)?;

    let mut config = crate::io::tls_provider::server_config()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("ServerConfig: {}", e))?;
    // ALPN：优先 h2，回退 http/1.1
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .map_err(|e| format!("bind {}:{} 失败: {}", host, port, e))?;

    loop {
        let (tcp, _addr) = match listener.accept().await {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[qi-h2] accept: {}", e);
                continue;
            }
        };
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            let tls = match acceptor.accept(tcp).await {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("[qi-h2] tls handshake: {}", e);
                    return;
                }
            };

            let alpn = tls
                .get_ref()
                .1
                .alpn_protocol()
                .map(|s| s.to_vec())
                .unwrap_or_default();

            if alpn == b"h2" {
                let mut conn = match server::handshake(tls).await {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("[qi-h2] h2 handshake: {}", e);
                        return;
                    }
                };
                let max_body_bytes = super::network_ffi::http_max_body_bytes();
                while let Some(result) = conn.accept().await {
                    match result {
                        Ok((request, respond)) => {
                            tokio::spawn(handle_h2_stream(
                                request,
                                respond,
                                process_fn_addr,
                                app_addr,
                                max_body_bytes,
                            ));
                        }
                        Err(e) => {
                            eprintln!("[qi-h2] stream error: {}", e);
                            break;
                        }
                    }
                }
            } else {
                // 客户端不支持 h2 — 回退 HTTP/1.1，把 tokio TLS 流交给同步代码
                // 用 tokio::task::spawn_blocking + tokio runtime 的 TLS handshake 已经完成，
                // 但底层 TcpStream 可能在 nodelay 模式。这里以同步方式读写。
                fallback_http1(tls, process_fn_addr, app_addr).await;
            }
        });
    }
}

/// HTTP/1.1 over TLS 回退路径 — 复用 qi 端的处理逻辑
async fn fallback_http1<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut tls: S,
    process_fn_addr: usize,
    app_addr: usize,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut buf = vec![0u8; 16384];
    // 按请求边界切：一次读可能只有半个请求（大请求体），也可能粘着下一个。
    let mut pending: Vec<u8> = Vec::new();
    let max_body_bytes = super::network_ffi::http_max_body_bytes();
    'conn: loop {
        let (req_len, req_keep_alive) = loop {
            if let Some(frame) = super::network_ffi::parse_http_frame(&pending) {
                break frame;
            }
            if super::network_ffi::http1_buffer_exceeds_limit(&pending, max_body_bytes) {
                let _ = tls.write_all(super::network_ffi::HTTP_413_RESPONSE).await;
                break 'conn;
            }
            match tls.read(&mut buf).await {
                Ok(0) | Err(_) => break 'conn,
                Ok(n) => pending.extend_from_slice(&buf[..n]),
            }
        };
        let request: Vec<u8> = pending.drain(..req_len).collect();
        let raw = super::network_ffi::dechunk_request(&request).unwrap_or(request);
        let resp = tokio::task::spawn_blocking(move || {
            call_qi_handler(process_fn_addr, app_addr, raw)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| {
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 21\r\nConnection: close\r\n\r\nInternal Server Error".to_vec()
        });

        // write_all only hands the data to rustls; without flush the tail of a large
        // response can stay in its buffer while we wait for the next request.
        if tls.write_all(&resp).await.is_err() || tls.flush().await.is_err() {
            break;
        }
        // 只看响应头（大小写不敏感），且尊重请求侧 keep_alive 标志
        let head_end = resp.windows(4).position(|w| w == b"\r\n\r\n");
        let head = &resp[..head_end.unwrap_or(resp.len())];
        if !req_keep_alive || response_has_connection_close(head) {
            break;
        }
    }
    let _ = tls.shutdown().await;
}

/// 启动一个 HTTP/2 over TLS 服务器
/// 这是阻塞调用：内部用 tokio runtime 跑事件循环。
/// 返回 0 表示成功结束；非 0 表示启动失败。
#[no_mangle]
pub extern "C-unwind" fn qi_h2_serve(
    cert_path: *const c_char,
    key_path: *const c_char,
    host: *const c_char,
    port: i64,
    process_fn: *const c_void,
    app_ptr: *const c_void,
) -> i64 {
    let cert_path = match cstr_to_string(cert_path) {
        Some(s) => s,
        None => return -1,
    };
    let key_path = match cstr_to_string(key_path) {
        Some(s) => s,
        None => return -1,
    };
    let host = match cstr_to_string(host) {
        Some(s) => s,
        None => return -1,
    };
    if process_fn.is_null() {
        return -1;
    }
    let port = port as u16;
    let process_fn_addr = process_fn as usize;
    let app_addr = app_ptr as usize;

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("[qi-h2] tokio runtime: {}", e);
            return -1;
        }
    };

    let res = rt.block_on(async move {
        h2_serve_inner(cert_path, key_path, host, port, process_fn_addr, app_addr).await
    });

    if let Err(e) = res {
        eprintln!("[qi-h2] {}", e);
        return -1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdlib::bytes_ffi::{clone_bytes, register_bytes};

    /// 仿 codegen 的闭包对象：slot 0 是 trampoline，首参收到的必须是对象自身。
    #[repr(C)]
    struct FakeClosure {
        trampoline: *const c_void,
        tag: i64,
    }

    /// 回一个 200，body 原样带回请求 body。
    extern "C-unwind" fn echo(env: *const c_void, app: *const c_void, req: i64) -> i64 {
        assert_eq!(unsafe { (*(env as *const FakeClosure)).tag }, 42);
        assert_eq!(app as usize, 7);
        let req = clone_bytes(req).unwrap();
        let body = req.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let mut resp = b"HTTP/1.1 200 OK\r\nX-A: b\r\n\r\n".to_vec();
        resp.extend_from_slice(&req[body..]);
        register_bytes(resp)
    }

    /// 处理函数经 trampoline 调用；NUL、非法 UTF-8、体内的空行都要原样往返。
    #[test]
    fn binary_body_round_trips_through_handler() {
        let c = FakeClosure {
            trampoline: echo as *const c_void,
            tag: 42,
        };
        let body = b"\x00\xff\xfe\r\n\r\n\x89PNG";
        let raw = build_http1_request(
            "POST",
            "/",
            Some("aione.test"),
            &http::HeaderMap::new(),
            body,
        );
        let out = call_qi_handler(&c as *const _ as usize, 7, raw).unwrap();
        let (status, headers, got) = parse_http1_response(&out).unwrap();
        assert_eq!(status, 200);
        assert_eq!(headers, [("X-A".to_string(), "b".to_string())]);
        assert_eq!(got, body);
    }

    #[test]
    fn build_http1_request_synthesizes_host_and_joins_cookies() {
        let mut headers = http::HeaderMap::new();
        headers.append(http::header::COOKIE, "sid=abc".parse().unwrap());
        headers.append(http::header::COOKIE, "csrf=xyz".parse().unwrap());
        headers.insert("x-custom", "1".parse().unwrap());

        let raw = build_http1_request(
            "GET",
            "/hello?a=1",
            Some("aione.superleo.cn"),
            &headers,
            b"",
        );
        let text = String::from_utf8(raw).unwrap();
        assert!(text.starts_with("GET /hello?a=1 HTTP/1.1\r\nHost: aione.superleo.cn\r\n"));
        assert!(text.contains("Cookie: sid=abc; csrf=xyz\r\n"));
        assert!(text.contains("x-custom: 1\r\n"));

        // 若已有 Host 头，不重复合成
        headers.insert(http::header::HOST, "explicit.host".parse().unwrap());
        let raw2 = build_http1_request("GET", "/", Some("authority.host"), &headers, b"");
        let text2 = String::from_utf8(raw2).unwrap();
        assert!(text2.contains("host: explicit.host\r\n"));
        assert!(!text2.contains("Host: authority.host"));
    }

    #[test]
    fn build_h2_response_skips_hop_by_hop_and_invalid_headers() {
        let headers = vec![
            (
                "Content-Type".to_string(),
                "application/octet-stream".to_string(),
            ),
            ("Connection".to_string(), "keep-alive".to_string()),
            ("Transfer-Encoding".to_string(), "chunked".to_string()),
            ("X-Bad-Value".to_string(), "中文非法头".to_string()),
            ("X-Ok".to_string(), "yes".to_string()),
        ];
        let resp = build_h2_response(200, &headers).unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "application/octet-stream"
        );
        assert_eq!(resp.headers().get("x-ok").unwrap(), "yes");
        assert!(resp.headers().get("connection").is_none());
        assert!(resp.headers().get("transfer-encoding").is_none());
        assert!(resp.headers().get("x-bad-value").is_none());
    }

    #[test]
    fn response_has_connection_close_is_case_insensitive() {
        assert!(response_has_connection_close(
            b"HTTP/1.1 200 OK\r\nconnection: close\r\nContent-Length: 0"
        ));
        assert!(response_has_connection_close(
            b"HTTP/1.1 200 OK\r\nConnection: keep-alive, Close"
        ));
        assert!(!response_has_connection_close(
            b"HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nX-Note: close"
        ));
    }

    /// 端到端内存 h2 测试：验证二进制往返 + :authority/多 Cookie、超限回 413、中途 reset 不调 handler。
    #[test]
    fn h2_duplex_binary_oversized_413_and_stream_abort() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);

        extern "C-unwind" fn inspect(env: *const c_void, _app: *const c_void, req: i64) -> i64 {
            assert_eq!(unsafe { (*(env as *const FakeClosure)).tag }, 99);
            CALLS.fetch_add(1, Ordering::SeqCst);
            let req = clone_bytes(req).unwrap();
            let head_end = req.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let head = String::from_utf8_lossy(&req[..head_end]);
            assert!(
                head.contains("Host: demo.local\r\n"),
                "missing Host: {head}"
            );
            assert!(
                head.contains("Cookie: a=1; b=2\r\n"),
                "cookies not joined: {head}"
            );
            let mut resp =
                b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
            resp.extend_from_slice(&req[head_end + 4..]);
            register_bytes(resp)
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let closure = Box::new(FakeClosure {
                trampoline: inspect as *const c_void,
                tag: 99,
            });
            let fn_addr = (&*closure as *const FakeClosure) as usize;
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);

            let srv = tokio::spawn(async move {
                let mut conn = server::handshake(server_io).await.unwrap();
                while let Some(Ok((req, respond))) = conn.accept().await {
                    tokio::spawn(handle_h2_stream(req, respond, fn_addr, 0, 128));
                }
            });

            let (send_req, conn) = h2::client::handshake(client_io).await.unwrap();
            let cli = tokio::spawn(async move {
                let _ = conn.await;
            });

            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                // 1. 正常二进制上传 + 多 Cookie + :authority
                let payload = b"\x00\x89PNG\r\n\r\n\xff\xfe";
                let req = http::Request::builder()
                    .method("POST")
                    .uri("https://demo.local/upload")
                    .header("cookie", "a=1")
                    .header("cookie", "b=2")
                    .body(())
                    .unwrap();
                let mut send_req = send_req.ready().await.unwrap();
                let (resp_fut, mut send_stream) = send_req.send_request(req, false).unwrap();
                send_stream
                    .send_data(Bytes::from_static(payload), true)
                    .unwrap();
                let resp = resp_fut.await.unwrap();
                assert_eq!(resp.status(), 200);
                let mut recv = resp.into_body();
                let mut got = Vec::new();
                while let Some(Ok(chunk)) = recv.data().await {
                    got.extend_from_slice(&chunk);
                }
                assert_eq!(got, payload);
                assert_eq!(CALLS.load(Ordering::SeqCst), 1);

                // 2. 超过 128 字节上限 → 413，且不调业务 handler
                let req2 = http::Request::builder()
                    .method("POST")
                    .uri("https://demo.local/upload")
                    .body(())
                    .unwrap();
                let mut send_req = send_req.ready().await.unwrap();
                let (resp_fut2, mut send_stream2) = send_req.send_request(req2, false).unwrap();
                send_stream2
                    .send_data(Bytes::from(vec![b'x'; 200]), true)
                    .unwrap();
                let resp2 = resp_fut2.await.unwrap();
                assert_eq!(resp2.status(), 413);
                drop(resp2);
                assert_eq!(CALLS.load(Ordering::SeqCst), 1);

                // 3. 客户端发了一半就 reset → 中止，不拿半截数据调 handler
                let req3 = http::Request::builder()
                    .method("POST")
                    .uri("https://demo.local/upload")
                    .body(())
                    .unwrap();
                let mut send_req = send_req.ready().await.unwrap();
                let (resp_fut3, mut send_stream3) = send_req.send_request(req3, false).unwrap();
                send_stream3
                    .send_data(Bytes::from_static(b"half"), false)
                    .unwrap();
                send_stream3.send_reset(h2::Reason::CANCEL);
                drop(resp_fut3);
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                assert_eq!(CALLS.load(Ordering::SeqCst), 1);
            })
            .await
            .expect("h2 duplex test timed out");

            cli.abort();
            srv.abort();
            let _ = srv.await;
            drop(closure);
        });
    }

    /// A keep-alive response must be flushed before waiting for the next request.
    /// `BufStream` holds written bytes until flush, like rustls does under backpressure.
    #[test]
    fn http1_fallback_flushes_keep_alive_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        extern "C-unwind" fn reply(_env: *const c_void, _app: *const c_void, req: i64) -> i64 {
            let _ = clone_bytes(req);
            register_bytes(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec())
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let closure = Box::new(FakeClosure {
                trampoline: reply as *const c_void,
                tag: 99,
            });
            let fn_addr = (&*closure as *const FakeClosure) as usize;
            let (mut client, server_io) = tokio::io::duplex(64 * 1024);
            let srv = tokio::spawn(fallback_http1(
                tokio::io::BufStream::new(server_io),
                fn_addr,
                0,
            ));

            // Twice on one connection: the client keeps it open while reading.
            for _ in 0..2 {
                client
                    .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
                    .await
                    .unwrap();
                let mut got = [0u8; 40];
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    client.read_exact(&mut got),
                )
                .await
                .expect("response was never flushed")
                .unwrap();
                assert!(got.ends_with(b"\r\n\r\nok"));
            }
            drop(client);
            srv.await.unwrap();
            drop(closure);
        });
    }
}
