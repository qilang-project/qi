//! HTTP/1.1 连接服务 —— 空闲连接不占线程，处理函数跑在普通线程上。
//!
//! 「一连接一线程」里线程绝大部分时间停在 recv 上等下一条请求；而把处理函数直接
//! 放到 tokio worker 上（`qi_runtime_async_serve`）虽然省，但处理函数一阻塞就拖住
//! 同一 worker 上的所有连接，而且 worker 上不能再 `block_on`。
//!
//! 这里两头都要：
//!   - 连接在 kqueue / epoll 里等，**一次性触发**（EV_DISPATCH / EPOLLONESHOT）。
//!     哪个线程等到了事件，这条连接在重新挂回去之前就只归它；
//!   - 工作线程自己等事件、自己读、自己调处理函数、自己写，没有跨线程交接；
//!   - 处理函数卡住（数据库、大模型、流式响应、WebSocket）时，监视线程补新线程，
//!     让**没卡住**的线程数始终不低于核数。补出来的线程闲够 10 秒自己退出。
//!
//! 套接字一直是阻塞模式、句柄一直在连接池里，所以处理函数能像以前一样拿着
//! 客户端句柄流式写。要升级协议的连接整条交给 Qi 侧的接管函数。
//!
//! Windows 没有 kqueue / epoll，退回一连接一线程，语义相同。

use std::os::raw::c_void;
use std::sync::{Arc, Mutex};

use super::http::TcpConnection;
use super::network_ffi as net;
use crate::stdlib::bytes_ffi;

/// (env, app, 请求字节, 客户端句柄) → 响应字节句柄；0 = 已自行写完
type HandlerFn = extern "C-unwind" fn(*const c_void, *const c_void, i64, i64) -> i64;
/// (env, app, 客户端句柄, 已读字节) → 忽略。接管之后由它负责关闭连接
type TakeoverFn = extern "C-unwind" fn(*const c_void, *const c_void, i64, i64) -> i64;

struct Service {
    handler: usize,
    takeover: usize,
    app: usize,
    max_body: usize,
}

struct Conn {
    handle: i64,
    tcp: Arc<Mutex<TcpConnection>>,
    #[cfg(unix)]
    fd: i32,
    /// 还没凑成一条完整请求的字节。空闲连接这里是空的，不占堆
    pending: Vec<u8>,
}

/// 处理完手头的字节之后，这条连接该怎么办
enum Next {
    Wait,
    Close,
    /// 已经交给接管函数，句柄不再归我们
    Gone,
}

impl Conn {
    fn new(stream: std::net::TcpStream) -> Option<Self> {
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(30)));
        #[cfg(unix)]
        let fd = std::os::fd::AsRawFd::as_raw_fd(&stream);
        let tcp = Arc::new(Mutex::new(TcpConnection::from_stream(stream).ok()?));
        let handle = net::insert_conn(tcp.clone());
        Some(Self {
            handle,
            tcp,
            #[cfg(unix)]
            fd,
            pending: Vec::new(),
        })
    }

    /// 读一批。Unix 上绝不阻塞（没数据 → WouldBlock）；其他平台阻塞读。
    fn read(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        #[cfg(unix)]
        {
            let n = unsafe {
                libc::recv(
                    self.fd,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        }
        #[cfg(not(unix))]
        {
            let mut tcp = self.tcp.lock().unwrap_or_else(|e| e.into_inner());
            tcp.read(buf).map_err(|e| {
                if e.contains("timed out") || e.contains("would block") {
                    std::io::Error::new(std::io::ErrorKind::WouldBlock, e)
                } else if e.contains("interrupted") {
                    std::io::Error::new(std::io::ErrorKind::Interrupted, e)
                } else {
                    std::io::Error::other(e)
                }
            })
        }
    }

    fn write_all(&self, data: &[u8]) -> bool {
        let mut tcp = self.tcp.lock().unwrap_or_else(|e| e.into_inner());
        let mut done = 0;
        while done < data.len() {
            match tcp.write(&data[done..]) {
                Ok(n) if n > 0 => done += n,
                _ => return false,
            }
        }
        true
    }

    /// 读到没有为止，凑齐一条处理一条。
    fn drive(&mut self, svc: &Service, scratch: &mut [u8]) -> Next {
        loop {
            let n = match self.read(scratch) {
                Ok(0) => return Next::Close,
                Ok(n) => n,
                Err(e) => match e.kind() {
                    std::io::ErrorKind::WouldBlock => return Next::Wait,
                    std::io::ErrorKind::Interrupted => continue,
                    _ => return Next::Close,
                },
            };
            // 常见情况：一次读到的就是整条请求，直接在读缓冲上处理，不拷贝
            let next = if self.pending.is_empty() {
                let (used, next) = self.consume(svc, &scratch[..n]);
                self.pending.extend_from_slice(&scratch[used..n]);
                next
            } else {
                self.pending.extend_from_slice(&scratch[..n]);
                let mut data = std::mem::take(&mut self.pending);
                let (used, next) = self.consume(svc, &data);
                if used < data.len() {
                    data.drain(..used);
                    if data.capacity() > 64 * 1024 && data.len() < 4096 {
                        data.shrink_to(4096);
                    }
                    self.pending = data;
                }
                next
            };
            if !matches!(next, Next::Wait) {
                return next;
            }
            // 没读满说明内核里暂时没有了；真有新数据，挂回去会立刻再触发
            if cfg!(unix) && n < scratch.len() {
                return Next::Wait;
            }
        }
    }

    /// 处理 `data` 里所有完整的请求。返回 (用掉的字节数, 接下来怎么办)。
    fn consume(&self, svc: &Service, data: &[u8]) -> (usize, Next) {
        let mut pos = 0;
        while pos < data.len() {
            let rest = &data[pos..];
            if net::http1_header_exceeds_limit(rest) {
                self.write_all(net::HTTP_413_RESPONSE);
                return (data.len(), Next::Close);
            }
            let Some(frame) = net::parse_http_frame_info(rest) else {
                if net::http1_buffer_exceeds_limit(rest, svc.max_body) {
                    self.write_all(net::HTTP_413_RESPONSE);
                    return (data.len(), Next::Close);
                }
                break;
            };
            if frame.bad_request {
                self.write_all(net::HTTP_400_RESPONSE);
                return (data.len(), Next::Close);
            }
            // 整条报文都没超过主体上限，主体就不可能超，省掉一遍头部扫描
            if frame.len > svc.max_body
                && crate::stdlib::web_ffi::request_body_exceeds_limit(rest, svc.max_body)
            {
                self.write_all(net::HTTP_413_RESPONSE);
                return (data.len(), Next::Close);
            }
            if frame.upgrade {
                self.hand_over(svc, rest);
                return (data.len(), Next::Gone);
            }
            pos += frame.len;
            if !self.respond(svc, &rest[..frame.len]) || !frame.keep_alive {
                return (pos, Next::Close);
            }
        }
        (pos, Next::Wait)
    }

    /// 调处理函数并写出响应。返回连接是否还能继续用。
    fn respond(&self, svc: &Service, req: &[u8]) -> bool {
        let dechunked = net::dechunk_request(req);
        let req = dechunked.as_deref().unwrap_or(req);
        let resp = guarded(|| {
            bytes_ffi::with_tls_req_resp(req, |rh| {
                let env = svc.handler as *const c_void;
                let f: HandlerFn = unsafe { crate::stdlib::closure_ffi::closure_trampoline(env) };
                f(env, svc.app as *const c_void, rh, self.handle)
            })
        });
        match resp {
            // 处理函数抛了没人接的异常，或已经自己把响应写完
            None | Some(0) => false,
            Some(bytes_ffi::TLS_RESP_HANDLE) => bytes_ffi::with_tls_resp(|b| self.write_all(b)),
            Some(h) if h < 0 => {
                bytes_ffi::persistent_arc(h).is_some_and(|bytes| self.write_all(&bytes))
            }
            Some(h) => bytes_ffi::take_bytes(h).is_some_and(|bytes| self.write_all(&bytes)),
        }
    }

    fn hand_over(&self, svc: &Service, bytes: &[u8]) {
        let bytes = bytes_ffi::register_bytes(bytes.to_vec());
        let ok = guarded(|| {
            let env = svc.takeover as *const c_void;
            let f: TakeoverFn = unsafe { crate::stdlib::closure_ffi::closure_trampoline(env) };
            f(env, svc.app as *const c_void, self.handle, bytes)
        });
        // Release bytes handle if takeover threw before consuming it (no-op if already freed).
        bytes_ffi::free_bytes(bytes);
        // Only force-close if takeover panicked/threw; on normal return takeover owns the socket.
        if ok.is_none() {
            self.close();
        }
    }

    fn close(&self) {
        net::qi_network_tcp_close(self.handle);
    }
}

/// 在「goroutine」环境里跑一段 Qi 代码：独立的任务级数据，异常不外泄。
fn guarded(f: impl FnOnce() -> i64) -> Option<i64> {
    use crate::stdlib::exception_ffi as ex;
    let _locals = crate::stdlib::task_local_ffi::TaskScope::enter(None);
    let _goroutine = ex::GoroutineGuard::new();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(payload) => {
            let (msg, is_qi_throw) = ex::goroutine_panic_message(payload);
            if !is_qi_throw {
                eprintln!("[qi] goroutine panic: {}", msg);
            }
            ex::record_goroutine_exception(msg);
            None
        }
    }
}

const SCRATCH: usize = 16 * 1024;

/// 服务一个监听句柄，直到收到关闭信号。0 = 正常结束，-1 = 句柄无效。
///
/// `max_body` 是请求主体上限（字节），负数 = 不限。
#[no_mangle]
pub extern "C" fn qi_network_serve_connections(
    server_handle: i64,
    handler: *const c_void,
    takeover: *const c_void,
    app: *const c_void,
    max_body: i64,
) -> i64 {
    let Some(listener) = net::get_listener(server_handle) else {
        return -1;
    };
    if handler.is_null() || takeover.is_null() {
        return -1;
    }
    crate::stdlib::exception_ffi::install_qi_panic_hook();
    let svc = Service {
        handler: handler as usize,
        takeover: takeover as usize,
        app: app as usize,
        max_body: usize::try_from(max_body).unwrap_or(usize::MAX),
    };
    let Some(pool) = pool::Pool::start(svc) else {
        return -1;
    };
    loop {
        match crate::stdlib::signal_ffi::accept_or_shutdown(&listener) {
            // 对端在 accept 之前就断了 → 拿不到地址，丢掉这一条就好
            Ok((stream, _)) => {
                if let Some(conn) = Conn::new(stream) {
                    pool.add(conn);
                }
            }
            Err(e) => {
                if crate::stdlib::signal_ffi::qi_signal_should_shutdown() != 0 {
                    return 0;
                }
                match e.kind() {
                    std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::Interrupted => {}
                    _ if out_of_resources(&e) => {
                        eprintln!("[qi] 暂时无法接受新连接: {}", e);
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    _ => return 0, // 监听套接字被关了
                }
            }
        }
    }
}

/// 描述符 / 内存用尽是暂时的，等一等再接，不能让服务器退出
fn out_of_resources(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            e.raw_os_error(),
            Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)
        )
    }
    #[cfg(not(unix))]
    {
        // WSAEMFILE / WSAENOBUFS
        matches!(e.raw_os_error(), Some(10024 | 10055))
    }
}

#[cfg(not(unix))]
mod pool {
    use super::*;

    pub struct Pool {
        svc: Arc<Service>,
    }

    impl Pool {
        pub fn start(svc: Service) -> Option<Self> {
            Some(Self { svc: Arc::new(svc) })
        }

        pub fn add(&self, mut conn: Conn) {
            let svc = self.svc.clone();
            crate::async_runtime::ffi::global_async_runtime().spawn_blocking(move || {
                let mut scratch = vec![0u8; SCRATCH];
                loop {
                    match conn.drive(&svc, &mut scratch) {
                        Next::Wait => {}
                        Next::Close => return conn.close(),
                        Next::Gone => return,
                    }
                }
            });
        }
    }
}

#[cfg(unix)]
mod pool {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
    use std::sync::OnceLock;
    use std::time::Duration;

    const TICK: Duration = Duration::from_millis(5);
    const IDLE_EXIT: Duration = Duration::from_secs(10);

    /// Per-worker state slot: 0 = empty, even = waiting, odd = busy.
    type Slot = AtomicU64;

    struct Shared {
        svc: Service,
        poller: poller::Poller,
        base: usize,
        slots: Vec<Slot>,
        threads: AtomicUsize,
        waiting: AtomicUsize,
        shutdown: AtomicBool,
        /// Tracks live `Box<Conn>` pointers from `add` until `Close`/`Gone`/`Broken` so
        /// `Pool::drop` can close and free remaining idle connections after all workers exit,
        /// with ZERO mutex locks on the per-request keep-alive hot path.
        live_conns: Mutex<HashMap<i32, usize>>,
        monitor: OnceLock<std::thread::Thread>,
        monitor_asleep: AtomicBool,
    }

    pub struct Pool {
        shared: Arc<Shared>,
        monitor_handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Pool {
        pub fn start(svc: Service) -> Option<Self> {
            let env = |k: &str| {
                std::env::var(k)
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| *n > 0)
            };
            let base = env("QI_ASYNC_WORKERS").unwrap_or_else(num_cpus::get).max(2);
            let max = env("QI_ASYNC_MAX_BLOCKING").unwrap_or(2048).max(base);
            let shared = Arc::new(Shared {
                svc,
                poller: poller::Poller::new()?,
                base,
                slots: (0..max).map(|_| Slot::new(0)).collect(),
                threads: AtomicUsize::new(0),
                waiting: AtomicUsize::new(0),
                shutdown: AtomicBool::new(false),
                live_conns: Mutex::new(HashMap::new()),
                monitor: OnceLock::new(),
                monitor_asleep: AtomicBool::new(false),
            });
            for _ in 0..base {
                shared.spawn_worker();
            }
            if shared.threads.load(SeqCst) == 0 {
                return None;
            }
            let s = shared.clone();
            let monitor_handle = match std::thread::Builder::new()
                .name("qi-web-mon".into())
                .spawn(move || s.monitor())
            {
                Ok(h) => h,
                Err(_) => {
                    shared.shutdown.store(true, SeqCst);
                    shared.poller.wake_all();
                    return None;
                }
            };
            let _ = shared.monitor.set(monitor_handle.thread().clone());
            Some(Self {
                shared,
                monitor_handle: Some(monitor_handle),
            })
        }

        pub fn add(&self, conn: Conn) {
            if self.shared.shutdown.load(SeqCst) {
                conn.close();
                return;
            }
            let fd = conn.fd;
            let ptr = Box::into_raw(Box::new(conn)) as usize;
            {
                let mut live = self
                    .shared
                    .live_conns
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                live.insert(fd, ptr);
            }
            if !self.shared.poller.add(fd, ptr) {
                let mut live = self
                    .shared
                    .live_conns
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                live.remove(&fd);
                // SAFETY: registration failed, ownership remains here.
                unsafe { Box::from_raw(ptr as *mut Conn) }.close();
            }
        }
    }

    impl Drop for Pool {
        fn drop(&mut self) {
            self.shared.shutdown.store(true, SeqCst);
            self.shared.wake_monitor();
            self.shared.poller.wake_all();
            if let Some(h) = self.monitor_handle.take() {
                let _ = h.join();
            }
            // Wait for workers to finish in-flight handlers before returning to caller
            // (prevents UAF of Qi handler/takeover/app pointers on shutdown).
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while self.shared.threads.load(SeqCst) > 0 && std::time::Instant::now() < deadline {
                self.shared.poller.wake_all();
                std::thread::sleep(Duration::from_millis(5));
            }
            // Only reclaim remaining idle connections once all workers have exited.
            if self.shared.threads.load(SeqCst) == 0 {
                let mut live = self
                    .shared
                    .live_conns
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                for (_, ptr) in live.drain() {
                    // SAFETY: no worker threads remain, so no concurrent access to poller pointers.
                    unsafe { Box::from_raw(ptr as *mut Conn) }.close();
                }
            }
        }
    }

    impl Shared {
        fn spawn_worker(self: &Arc<Self>) -> bool {
            if self.shutdown.load(SeqCst) {
                return false;
            }
            // 先占一格；格子满了 = 到线程上限
            let Some(slot) = self
                .slots
                .iter()
                .position(|s| s.compare_exchange(0, 2, SeqCst, SeqCst).is_ok())
            else {
                return false;
            };
            self.threads.fetch_add(1, SeqCst);
            let s = self.clone();
            let ok = std::thread::Builder::new()
                .name("qi-web".into())
                .stack_size(crate::async_runtime::ffi::qi_stack_size())
                .spawn(move || s.work(slot))
                .is_ok();
            if !ok {
                self.threads.fetch_sub(1, SeqCst);
                self.slots[slot].store(0, SeqCst);
            }
            ok
        }

        fn untrack(&self, fd: i32, ptr: usize) {
            let mut live = self.live_conns.lock().unwrap_or_else(|e| e.into_inner());
            if live.get(&fd) == Some(&ptr) {
                live.remove(&fd);
            }
        }

        fn work(&self, slot: usize) {
            let slot = &self.slots[slot];
            let mut scratch = vec![0u8; SCRATCH];
            let mut rearm: Option<(Box<Conn>, usize)> = None;
            loop {
                if self.shutdown.load(SeqCst) {
                    if let Some((conn, ptr)) = rearm.take() {
                        self.untrack(conn.fd, ptr);
                        conn.close();
                    }
                    self.threads.fetch_sub(1, SeqCst);
                    slot.store(0, SeqCst);
                    return;
                }
                self.waiting.fetch_add(1, SeqCst);
                let back = rearm.take().map(|(c, _)| {
                    let fd = c.fd;
                    (fd, Box::into_raw(c) as usize)
                });
                let got = self.poller.wait(back, IDLE_EXIT);
                let was_last = self.waiting.fetch_sub(1, SeqCst) == 1;
                let (ptr, broken) = match got {
                    poller::Event::Shutdown => {
                        self.threads.fetch_sub(1, SeqCst);
                        slot.store(0, SeqCst);
                        return;
                    }
                    poller::Event::Ready(p) => (p, false),
                    poller::Event::Broken(p) => (p, true),
                    poller::Event::Again => continue,
                    poller::Event::Timeout => {
                        if self.shutdown.load(SeqCst) || self.waiting.load(SeqCst) >= self.base {
                            self.threads.fetch_sub(1, SeqCst);
                            slot.store(0, SeqCst);
                            return;
                        }
                        continue;
                    }
                };
                // SAFETY: pointer came from Box::into_raw; one-shot event guarantees sole ownership.
                let mut conn = unsafe { Box::from_raw(ptr as *mut Conn) };
                if broken || self.shutdown.load(SeqCst) {
                    self.untrack(conn.fd, ptr);
                    conn.close();
                    continue;
                }
                slot.fetch_add(1, SeqCst); // 偶 → 奇：开始忙
                if was_last {
                    self.wake_monitor();
                }
                match conn.drive(&self.svc, &mut scratch) {
                    Next::Wait => rearm = Some((conn, ptr)),
                    Next::Close => {
                        self.untrack(conn.fd, ptr);
                        conn.close();
                    }
                    Next::Gone => {
                        self.untrack(conn.fd, ptr);
                    }
                }
                slot.fetch_add(1, SeqCst); // 奇 → 偶
            }
        }

        fn wake_monitor(&self) {
            if self.monitor_asleep.swap(false, SeqCst) {
                if let Some(t) = self.monitor.get() {
                    t.unpark();
                }
            }
        }

        /// 只在「没有线程在等事件」的时候醒着。
        fn monitor(self: Arc<Self>) {
            let mut last = vec![0u64; self.slots.len()];
            let mut calm = 0;
            loop {
                if self.shutdown.load(SeqCst) {
                    return;
                }
                if self.waiting.load(SeqCst) > 0 {
                    calm += 1;
                    if calm > 10 {
                        self.monitor_asleep.store(true, SeqCst);
                        // Re-check shutdown and waiting after setting sleep flag to avoid lost wakeups.
                        if !self.shutdown.load(SeqCst) && self.waiting.load(SeqCst) > 0 {
                            while self.monitor_asleep.load(SeqCst) && !self.shutdown.load(SeqCst) {
                                std::thread::park_timeout(Duration::from_millis(50));
                            }
                        } else {
                            self.monitor_asleep.store(false, SeqCst);
                        }
                        calm = 0;
                    }
                } else {
                    calm = 0;
                }
                if self.shutdown.load(SeqCst) {
                    return;
                }
                let mut stuck = 0;
                for (slot, last) in self.slots.iter().zip(&mut last) {
                    let now = slot.load(SeqCst);
                    if now % 2 == 1 && now == *last {
                        stuck += 1;
                    }
                    *last = now;
                }
                if self.waiting.load(SeqCst) == 0 {
                    let moving = self.threads.load(SeqCst).saturating_sub(stuck);
                    for _ in moving..self.base {
                        if !self.spawn_worker() {
                            break;
                        }
                    }
                }
                std::thread::sleep(TICK);
            }
        }
    }

    mod poller {
        use std::time::Duration;

        pub enum Event {
            Ready(usize),
            /// 挂回去失败：连接还给调用方去关
            Broken(usize),
            /// Shutdown wakeup signal
            Shutdown,
            /// 被信号打断
            Again,
            Timeout,
        }

        pub struct Poller {
            fd: i32,
            wake_r: i32,
            wake_w: i32,
        }

        fn make_wake_pipe() -> Option<(i32, i32)> {
            let mut fds = [0i32; 2];
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return None;
            }
            for &fd in &fds {
                unsafe {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                    let flags = libc::fcntl(fd, libc::F_GETFL);
                    if flags >= 0 {
                        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                    }
                }
            }
            Some((fds[0], fds[1]))
        }

        impl Poller {
            pub fn wake_all(&self) {
                let byte = [1u8; 1];
                let _ =
                    unsafe { libc::write(self.wake_w, byte.as_ptr() as *const libc::c_void, 1) };
            }
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        impl Poller {
            pub fn new() -> Option<Self> {
                let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
                if fd < 0 {
                    return None;
                }
                let Some((wake_r, wake_w)) = make_wake_pipe() else {
                    unsafe { libc::close(fd) };
                    return None;
                };
                // Level-triggered wakeup pipe (udata = 0) wakes every waiting worker on shutdown.
                let mut ev = libc::epoll_event {
                    events: libc::EPOLLIN as u32,
                    u64: 0,
                };
                if unsafe { libc::epoll_ctl(fd, libc::EPOLL_CTL_ADD, wake_r, &mut ev) } != 0 {
                    unsafe {
                        libc::close(wake_r);
                        libc::close(wake_w);
                        libc::close(fd);
                    }
                    return None;
                }
                Some(Self { fd, wake_r, wake_w })
            }

            fn ctl(&self, op: i32, fd: i32, data: usize) -> bool {
                let mut ev = libc::epoll_event {
                    events: (libc::EPOLLIN | libc::EPOLLRDHUP | libc::EPOLLONESHOT) as u32,
                    u64: data as u64,
                };
                unsafe { libc::epoll_ctl(self.fd, op, fd, &mut ev) == 0 }
            }

            pub fn add(&self, fd: i32, data: usize) -> bool {
                self.ctl(libc::EPOLL_CTL_ADD, fd, data)
            }

            pub fn wait(&self, rearm: Option<(i32, usize)>, timeout: Duration) -> Event {
                if let Some((fd, data)) = rearm {
                    if !self.ctl(libc::EPOLL_CTL_MOD, fd, data) {
                        return Event::Broken(data);
                    }
                }
                let mut ev = libc::epoll_event { events: 0, u64: 0 };
                match unsafe { libc::epoll_wait(self.fd, &mut ev, 1, timeout.as_millis() as i32) } {
                    1 if ev.u64 == 0 => Event::Shutdown,
                    1 => Event::Ready(ev.u64 as usize),
                    0 => Event::Timeout,
                    _ => Event::Again,
                }
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        impl Poller {
            pub fn new() -> Option<Self> {
                let fd = unsafe { libc::kqueue() };
                if fd < 0 {
                    return None;
                }
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
                let Some((wake_r, wake_w)) = make_wake_pipe() else {
                    unsafe { libc::close(fd) };
                    return None;
                };
                // Level-triggered wakeup pipe (udata = 0) wakes every waiting worker on shutdown.
                let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
                ev.ident = wake_r as _;
                ev.filter = libc::EVFILT_READ;
                ev.flags = libc::EV_ADD;
                ev.udata = std::ptr::null_mut();
                if unsafe { libc::kevent(fd, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) }
                    != 0
                {
                    unsafe {
                        libc::close(wake_r);
                        libc::close(wake_w);
                        libc::close(fd);
                    }
                    return None;
                }
                Some(Self { fd, wake_r, wake_w })
            }

            fn change(fd: i32, flags: u16, data: usize) -> libc::kevent {
                let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
                ev.ident = fd as _;
                ev.filter = libc::EVFILT_READ;
                ev.flags = flags | libc::EV_DISPATCH;
                ev.udata = data as _;
                ev
            }

            pub fn add(&self, fd: i32, data: usize) -> bool {
                let ev = Self::change(fd, libc::EV_ADD, data);
                let none = std::ptr::null_mut();
                unsafe { libc::kevent(self.fd, &ev, 1, none, 0, std::ptr::null()) == 0 }
            }

            /// 重新挂回去和等待合在一次系统调用里
            pub fn wait(&self, rearm: Option<(i32, usize)>, timeout: Duration) -> Event {
                let change = rearm.map(|(fd, data)| Self::change(fd, libc::EV_ENABLE, data));
                let (changes, n) = match &change {
                    Some(c) => (c as *const libc::kevent, 1),
                    None => (std::ptr::null(), 0),
                };
                let ts = libc::timespec {
                    tv_sec: timeout.as_secs() as _,
                    tv_nsec: 0,
                };
                let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
                match unsafe { libc::kevent(self.fd, changes, n, &mut ev, 1, &ts) } {
                    1 if ev.flags & libc::EV_ERROR != 0 => Event::Broken(ev.udata as usize),
                    1 if (ev.udata as usize) == 0 => Event::Shutdown,
                    1 => Event::Ready(ev.udata as usize),
                    0 => Event::Timeout,
                    // On EINTR the changelist was already applied; on other errors return Broken if rearming.
                    _ => {
                        let err = std::io::Error::last_os_error();
                        if err.kind() != std::io::ErrorKind::Interrupted {
                            if let Some((_, data)) = rearm {
                                return Event::Broken(data);
                            }
                        }
                        Event::Again
                    }
                }
            }
        }

        impl Drop for Poller {
            fn drop(&mut self) {
                unsafe {
                    libc::close(self.wake_r);
                    libc::close(self.wake_w);
                    libc::close(self.fd);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::{Duration, Instant};

    static BLOCKED: AtomicUsize = AtomicUsize::new(0);

    fn path(req: i64) -> String {
        bytes_ffi::with_bytes(req, |b| {
            let line = String::from_utf8_lossy(b);
            line.split(' ').nth(1).unwrap_or("").to_string()
        })
        .unwrap()
    }

    extern "C-unwind" fn handler(_: *const c_void, _: *const c_void, req: i64, client: i64) -> i64 {
        match path(req).as_str() {
            "/slow" => {
                BLOCKED.fetch_add(1, SeqCst);
                std::thread::sleep(Duration::from_millis(500));
            }
            "/stream" => {
                let part = bytes_ffi::register_bytes(b"streamed".to_vec());
                net::qi_network_tcp_write_bytes(client, part);
                bytes_ffi::free_bytes(part);
                return 0;
            }
            "/panic" => std::panic::panic_any("boom".to_string()),
            _ => {}
        }
        bytes_ffi::register_bytes(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec())
    }

    extern "C-unwind" fn takeover(
        _: *const c_void,
        _: *const c_void,
        client: i64,
        bytes: i64,
    ) -> i64 {
        let seen = bytes_ffi::take_bytes(bytes).unwrap();
        let reply = bytes_ffi::register_bytes([b"took:", &seen[..]].concat());
        net::qi_network_tcp_write_bytes(client, reply);
        bytes_ffi::free_bytes(reply);
        net::qi_network_tcp_close(client)
    }

    /// 起一个服务，返回地址。线程随测试进程结束。
    fn start() -> std::net::SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // 闭包对象的第 0 格就是函数指针
        let h: &'static [usize; 2] = Box::leak(Box::new([handler as *const () as usize, 0]));
        let t: &'static [usize; 2] = Box::leak(Box::new([takeover as *const () as usize, 0]));
        let pool = pool::Pool::start(Service {
            handler: h.as_ptr() as usize,
            takeover: t.as_ptr() as usize,
            app: 0,
            max_body: 1000,
        })
        .unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                pool.add(Conn::new(stream.unwrap()).unwrap());
            }
        });
        addr
    }

    fn connect(addr: std::net::SocketAddr) -> TcpStream {
        let s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.set_nodelay(true).unwrap();
        s
    }

    fn ask(s: &mut TcpStream, req: &str) -> String {
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = [0u8; 4096];
        let n = s.read(&mut buf).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    fn rest(s: &mut TcpStream) -> String {
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn serves_keep_alive_split_and_pipelined_requests() {
        let addr = start();
        let mut s = connect(addr);
        for _ in 0..100 {
            assert!(ask(&mut s, "GET / HTTP/1.1\r\n\r\n").ends_with("ok"));
        }
        s.write_all(b"GET / HT").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(ask(&mut s, "TP/1.1\r\n\r\n").ends_with("ok"));
        // 三个请求一次发完，最后一个要求断开 → 恰好三个响应然后 EOF
        s.write_all(
            b"GET / HTTP/1.1\r\n\r\nGET / HTTP/1.1\r\n\r\nGET / HTTP/1.1\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
        assert_eq!(rest(&mut s).matches("200 OK").count(), 3);
    }

    #[test]
    fn streams_hands_over_and_survives_panics() {
        crate::stdlib::exception_ffi::install_qi_panic_hook();
        let addr = start();
        let mut s = connect(addr);
        s.write_all(b"GET /stream HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(rest(&mut s), "streamed");

        let mut s = connect(addr);
        let up = "GET /ws HTTP/1.1\r\nUpgrade: websocket\r\n\r\n";
        s.write_all(up.as_bytes()).unwrap();
        assert_eq!(rest(&mut s), format!("took:{up}"));

        let mut s = connect(addr);
        s.write_all(b"GET /panic HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(rest(&mut s), "");
        assert!(ask(&mut connect(addr), "GET / HTTP/1.1\r\n\r\n").ends_with("ok"));
    }

    #[test]
    fn rejects_oversized_bodies() {
        let addr = start();
        let mut s = connect(addr);
        s.write_all(b"POST / HTTP/1.1\r\nContent-Length: 1001\r\n\r\n")
            .unwrap();
        assert!(rest(&mut s).starts_with("HTTP/1.1 413"));
    }

    #[test]
    fn blocked_handlers_do_not_hold_up_others() {
        let addr = start();
        let count = 8 * num_cpus::get();
        let slow: Vec<_> = (0..count)
            .map(|_| {
                std::thread::spawn(move || ask(&mut connect(addr), "GET /slow HTTP/1.1\r\n\r\n"))
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(5);
        while BLOCKED.load(SeqCst) < count && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(BLOCKED.load(SeqCst), count, "慢请求没有全部同时跑起来");
        assert!(ask(&mut connect(addr), "GET / HTTP/1.1\r\n\r\n").ends_with("ok"));
        for t in slow {
            assert!(t.join().unwrap().ends_with("ok"));
        }
    }
}
