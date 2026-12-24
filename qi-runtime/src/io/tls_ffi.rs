//! TLS 模块 FFI 接口
//!
//! 基于 rustls 提供阻塞式 TLS 服务器能力。供 qi-web 等上层使用。
//!
//! 句柄空间：
//! - 配置句柄：服务器证书 + 私钥的 ServerConfig
//! - 监听器句柄：TcpListener + 共享的 ServerConfig（接受新连接时握手）
//! - 连接句柄：握手完成后的 (TcpStream, ServerConnection) 对，作为同步流读写

#![allow(non_snake_case)]

use std::collections::HashMap;
use std::ffi::CStr;
use std::io::{BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::raw::c_char;
use std::sync::{Arc, Mutex, OnceLock};

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

type Stream = StreamOwned<ServerConnection, TcpStream>;

static CONFIG_POOL: OnceLock<Mutex<HashMap<i64, Arc<ServerConfig>>>> = OnceLock::new();
static LISTENER_POOL: OnceLock<Mutex<HashMap<i64, (TcpListener, Arc<ServerConfig>)>>> =
    OnceLock::new();
// 值裹一层 Arc<Mutex>：读写会阻塞，必须先克隆出来放掉池锁，再锁单条连接。
// 否则一条空闲的 keep-alive 连接就会拿着池锁把所有 TLS 连接（含 accept）卡死。
static STREAM_POOL: OnceLock<Mutex<HashMap<i64, Arc<Mutex<Stream>>>>> = OnceLock::new();
static HANDLE_COUNTER: OnceLock<Mutex<i64>> = OnceLock::new();

fn next_handle() -> i64 {
    let counter = HANDLE_COUNTER.get_or_init(|| Mutex::new(0));
    let mut guard = counter.lock().unwrap_or_else(|e| e.into_inner());
    *guard += 1;
    *guard
}

fn config_pool() -> &'static Mutex<HashMap<i64, Arc<ServerConfig>>> {
    CONFIG_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn listener_pool() -> &'static Mutex<HashMap<i64, (TcpListener, Arc<ServerConfig>)>> {
    LISTENER_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stream_pool() -> &'static Mutex<HashMap<i64, Arc<Mutex<Stream>>>> {
    STREAM_POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// TLS 连接句柄从这里起编号，与 TCP 连接句柄（从 1 起）不会相撞。
/// 这样 network_ffi 的 TCP 读写函数看句柄就知道该走 TLS —— qi-web 的
/// HTTP 连接循环不改一行就能跑在 HTTPS 上。
const STREAM_HANDLE_BASE: i64 = 1 << 40;

#[inline]
pub(crate) fn is_stream_handle(handle: i64) -> bool {
    handle >= STREAM_HANDLE_BASE
}

/// 读一段明文字节；对端关闭或句柄无效返回 Ok(0) / Err。
pub(crate) fn stream_read(handle: i64, buf: &mut [u8]) -> std::io::Result<usize> {
    let s = get_stream(handle).ok_or(std::io::ErrorKind::NotConnected)?;
    let n = s.lock().unwrap_or_else(|e| e.into_inner()).read(buf)?;
    Ok(n)
}

/// 把整段明文写完。
pub(crate) fn stream_write_all(handle: i64, data: &[u8]) -> std::io::Result<()> {
    let s = get_stream(handle).ok_or(std::io::ErrorKind::NotConnected)?;
    let mut s = s.lock().unwrap_or_else(|e| e.into_inner());
    s.write_all(data)?;
    s.flush()
}

/// 取出一条连接（只短暂持有池锁）。
fn get_stream(handle: i64) -> Option<Arc<Mutex<Stream>>> {
    stream_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .cloned()
}

fn cstr_to_string(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe { Some(CStr::from_ptr(p).to_string_lossy().into_owned()) }
}

fn install_default_provider_once() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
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

/// 创建一个 TLS 服务器配置
/// cert_path / key_path 都是 PEM 文件路径
/// 成功返回 配置句柄 (>0)，失败返回 -1
#[no_mangle]
pub extern "C" fn qi_tls_create_config(cert_path: *const c_char, key_path: *const c_char) -> i64 {
    install_default_provider_once();

    let cert_path = match cstr_to_string(cert_path) {
        Some(s) => s,
        None => return -1,
    };
    let key_path = match cstr_to_string(key_path) {
        Some(s) => s,
        None => return -1,
    };

    let certs = match load_certs(&cert_path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[qi-tls] {}", e);
            return -1;
        }
    };

    let key = match load_private_key(&key_path) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("[qi-tls] {}", e);
            return -1;
        }
    };

    let config = match ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[qi-tls] 构建 TLS 配置失败: {}", e);
            return -1;
        }
    };

    let handle = next_handle();
    config_pool()
        .lock()
        .unwrap()
        .insert(handle, Arc::new(config));
    handle
}

/// 释放 TLS 配置
#[no_mangle]
pub extern "C" fn qi_tls_free_config(handle: i64) -> i64 {
    config_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&handle);
    0
}

/// TLS 监听
/// 在指定 host:port 绑定一个 TCP 监听器，关联给定的 TLS 配置
/// 端口和 backlog 用 i64 以匹配 qi 的整数 ABI（runtime 内部按需要截断）
#[no_mangle]
pub extern "C" fn qi_tls_listen(
    host: *const c_char,
    port: i64,
    backlog: i64,
    config_handle: i64,
) -> i64 {
    let port = port as u16;
    let _ = backlog; // std 不直接暴露 backlog 控制
    let host = match cstr_to_string(host) {
        Some(s) => s,
        None => return -1,
    };

    let config = {
        let pool = config_pool().lock().unwrap_or_else(|e| e.into_inner());
        match pool.get(&config_handle) {
            Some(c) => c.clone(),
            None => return -1,
        }
    };

    let addr = format!("{}:{}", host, port);
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[qi-tls] 绑定 {} 失败: {}", addr, e);
            return -1;
        }
    };

    let handle = next_handle();
    listener_pool()
        .lock()
        .unwrap()
        .insert(handle, (listener, config));
    handle
}

/// 接受一个 TLS 连接（阻塞，包含 TLS 握手）
/// 成功返回连接句柄 (>0)，失败返回 -1
#[no_mangle]
pub extern "C" fn qi_tls_accept(server_handle: i64) -> i64 {
    // 复制出 listener 引用 + config，避免 accept 时持锁阻塞别的连接
    let (stream, config) = {
        let pool = listener_pool().lock().unwrap_or_else(|e| e.into_inner());
        let (listener, config) = match pool.get(&server_handle) {
            Some(v) => v,
            None => return -1,
        };
        let listener = match listener.try_clone() {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[qi-tls] try_clone listener 失败: {}", e);
                return -1;
            }
        };
        let config = config.clone();
        drop(pool);

        match crate::stdlib::signal_ffi::accept_or_shutdown(&listener) {
            Ok((s, _addr)) => (s, config),
            // 收到关闭信号，不是故障，不打日志
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return -1,
            Err(e) => {
                eprintln!("[qi-tls] accept 失败: {}", e);
                return -1;
            }
        }
    };

    let server_conn = match ServerConnection::new(config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[qi-tls] ServerConnection::new 失败: {}", e);
            return -1;
        }
    };

    // 这里**不**握手：握手要等对端发字节，而 accept 通常只有一个线程在跑，
    // 一个连上来不说话的客户端就能卡住所有新连接。StreamOwned 会在这条连接
    // 第一次读 / 写时自动完成握手，失败则读到空串，由连接自己的协程收尾。
    let tls_stream = StreamOwned::new(server_conn, stream);

    let handle = STREAM_HANDLE_BASE + next_handle();
    stream_pool()
        .lock()
        .unwrap()
        .insert(handle, Arc::new(Mutex::new(tls_stream)));
    handle
}

/// 从 TLS 连接读取一段字符串（最多 buffer_size 字节）。
/// 返回新分配的 C 字符串；读 0 字节或错误时返回空字符串。
/// 调用方负责通过 qi_tls_free_string 释放。
#[no_mangle]
pub extern "C" fn qi_tls_read_string(handle: i64, buffer_size: i64) -> *mut c_char {
    let size = if buffer_size <= 0 {
        4096
    } else {
        buffer_size as usize
    };
    let mut buf = vec![0u8; size];

    let n = stream_read(handle, &mut buf).unwrap_or(0);

    let slice = &buf[..n];
    // 转成有效 UTF-8 字符串（lossy 处理非法字节）
    let text = String::from_utf8_lossy(slice).into_owned();
    crate::stdlib::qi_str::rc_cstr_from_string(text)
}

/// 向 TLS 连接写入 C 字符串
/// 返回写入字节数（< 0 失败）
#[no_mangle]
pub extern "C" fn qi_tls_write_string(handle: i64, data: *const c_char) -> i64 {
    if data.is_null() {
        return -1;
    }
    let bytes = unsafe { CStr::from_ptr(data) }.to_bytes();
    match stream_write_all(handle, bytes) {
        Ok(()) => bytes.len() as i64,
        Err(e) => {
            eprintln!("[qi-tls] write 失败: {}", e);
            -1
        }
    }
}

/// 关闭 TLS 连接
#[no_mangle]
pub extern "C" fn qi_tls_close(handle: i64) -> i64 {
    let removed = stream_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&handle);
    if let Some(s) = removed {
        let mut s = s.lock().unwrap_or_else(|e| e.into_inner());
        // 发送 close_notify。握手没完成就别发：flush 会先去等对端把握手走完
        if !s.conn.is_handshaking() {
            s.conn.send_close_notify();
            let _ = s.flush();
        }
    }
    0
}

/// 关闭 TLS 监听器
#[no_mangle]
pub extern "C" fn qi_tls_server_close(server_handle: i64) -> i64 {
    listener_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&server_handle);
    0
}

/// 释放由 qi_tls_read_string 返回的字符串
/// （委托 rc_cstr_release：非 RC 指针一次性警告后静默泄漏，不崩溃）
#[no_mangle]
pub extern "C" fn qi_tls_free_string(s: *mut c_char) {
    crate::stdlib::qi_str::rc_cstr_release(s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::sync::mpsc;
    use std::time::Duration;

    const CA: &str = include_str!("../../tests/fixtures/tls/ca.pem");

    fn fixture(name: &str) -> CString {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/");
        CString::new(format!("{dir}{name}")).unwrap()
    }

    /// 连上来不说话的客户端不能卡住别人：曾经 accept 里等它握手、
    /// 读的时候又拿着全局池锁，一条空闲连接就让整个 HTTPS 服务停摆。
    #[test]
    fn silent_client_does_not_block_others() {
        let config =
            qi_tls_create_config(fixture("leaf.pem").as_ptr(), fixture("leaf.pk8").as_ptr());
        assert!(config > 0);
        let server = qi_tls_listen(c"127.0.0.1".as_ptr(), 0, 16, config);
        assert!(server > 0);
        let addr = listener_pool().lock().unwrap()[&server]
            .0
            .local_addr()
            .unwrap();

        // 服务端：每条连接一个线程，读一段原样写回
        std::thread::spawn(move || {
            for _ in 0..2 {
                let conn = qi_tls_accept(server);
                std::thread::spawn(move || {
                    let text = qi_tls_read_string(conn, 4096);
                    qi_tls_write_string(conn, text);
                    crate::stdlib::qi_str::rc_cstr_release(text);
                    qi_tls_close(conn);
                });
            }
        });

        let _silent = TcpStream::connect(addr).unwrap();
        std::thread::sleep(Duration::from_millis(100)); // 让服务端先收到它

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut roots = rustls::RootCertStore::empty();
            for c in rustls_pemfile::certs(&mut CA.as_bytes()) {
                roots.add(c.unwrap()).unwrap();
            }
            let config = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            let conn =
                rustls::ClientConnection::new(Arc::new(config), "localhost".try_into().unwrap())
                    .unwrap();
            let mut tls = StreamOwned::new(conn, TcpStream::connect(addr).unwrap());
            tls.write_all(b"ping").unwrap();
            let mut buf = [0u8; 4];
            tls.read_exact(&mut buf).unwrap();
            tx.send(buf).unwrap();
        });
        assert_eq!(&rx.recv_timeout(Duration::from_secs(5)).unwrap(), b"ping");
    }
}
