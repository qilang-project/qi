//! 信号 FFI — 监听 SIGINT/SIGTERM 让 qi 程序能做优雅关闭。
//!
//! 关键设计：把"挂在 listener 上的 socket fd"登记进一个 lock-free 数组。
//! 收到信号时 handler 对每个登记过的 fd 做 shutdown(2)，立刻把任何阻塞在
//! accept() 上的线程唤醒（accept 返回 -1）；macOS 上 shutdown 叫不醒监听套接字，
//! 另用自唤醒管道补上（见 accept_or_shutdown）。这样 server 主循环就不再
//! 需要"非阻塞 accept + 50ms 睡眠"那种轮询模式。
//!
//! shutdown(2) 在 Linux 和 macOS 都是 async-signal-safe 的。
//! AtomicI32 的 load/store 也是 lock-free 的，handler 里调用安全。

#![allow(non_snake_case)]

use std::os::raw::c_int;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

static SHOULD_SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// 登记 listener fd 用的小固定数组。一个进程同时挂的 listener 通常 ≤ 4 个
/// （HTTP / HTTPS / HTTP2 / WS），16 槽对所有现实场景都够用。
const MAX_LISTENER_FDS: usize = 16;
const NO_FD: i32 = -1;

// 用 AtomicI32 数组而非 Vec<Mutex<...>>，是因为信号 handler 里不能拿锁
// （会导致死锁）。每个槽 0 = 空，否则存活的 fd。
static LISTENER_FDS: [AtomicI32; MAX_LISTENER_FDS] = {
    // 数组初始化常量必须能 const-evaluate；AtomicI32::new 是 const fn
    const INIT: AtomicI32 = AtomicI32::new(NO_FD);
    [INIT; MAX_LISTENER_FDS]
};

extern "C" fn handler(_sig: c_int) {
    SHOULD_SHUTDOWN.store(true, Ordering::SeqCst);
    // 把所有挂着的 listener fd 都 shutdown 掉，让阻塞的 accept() 立即返回 -1。
    // 注意：不是 close —— close 在 handler 里也安全，但 close 后 fd 可能被
    // 别的线程 reuse，造成"我以为我关的是 listener，其实关的是别人新打开的
    // 文件"那种 race。shutdown(SHUT_RDWR) 只断双向 IO 流，fd 仍归 listener
    // 拥有，accept 主线程后续再正常 close 即可。
    for slot in LISTENER_FDS.iter() {
        let fd = slot.load(Ordering::SeqCst);
        if fd >= 0 {
            shutdown_socket(fd);
        }
    }
    #[cfg(unix)]
    wake::notify();
}

/// 自唤醒管道：信号处理器往里写一个字节，把 poll 在 accept 上的线程叫醒。
///
/// 只靠 shutdown(listener) 不够：Linux 上它会让阻塞的 accept() 返回，但 macOS
/// 对监听套接字做 shutdown 只会得到 ENOTCONN，accept() 照样睡着 —— 进程收到
/// SIGTERM 却永远不退出。
#[cfg(unix)]
mod wake {
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::Once;

    static READ_FD: AtomicI32 = AtomicI32::new(-1);
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);

    /// 建管道（只建一次），返回读端；建不出来返回 -1（poll 会忽略负 fd）。
    pub fn read_fd() -> i32 {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            let mut fds = [-1i32; 2];
            if libc::pipe(fds.as_mut_ptr()) != 0 {
                return;
            }
            for fd in fds {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                // 两端都非阻塞：处理器里的 write 绝不能卡住，drain 读空即返回
                libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
            }
            READ_FD.store(fds[0], Ordering::SeqCst);
            WRITE_FD.store(fds[1], Ordering::SeqCst);
        });
        READ_FD.load(Ordering::SeqCst)
    }

    /// 在信号处理器里调用：只做原子读和 write(2)，都是 async-signal-safe 的。
    pub fn notify() {
        let fd = WRITE_FD.load(Ordering::SeqCst);
        if fd >= 0 {
            unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
        }
    }

    /// 读空管道。
    pub fn drain() {
        let fd = READ_FD.load(Ordering::SeqCst);
        let mut buf = [0u8; 64];
        while fd >= 0 && unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
    }
}

/// 阻塞 accept，但收到关闭信号时返回 `ErrorKind::Interrupted`。
///
/// 管道里的字节在关闭后不读走，所以同时等着的多个 accept 线程都会醒。
#[cfg(unix)]
pub(crate) fn accept_or_shutdown(
    listener: &std::net::TcpListener,
) -> std::io::Result<(std::net::TcpStream, std::net::SocketAddr)> {
    use std::io::{Error, ErrorKind};
    use std::os::fd::AsRawFd;

    let wake_fd = wake::read_fd();
    loop {
        if SHOULD_SHUTDOWN.load(Ordering::SeqCst) {
            return Err(Error::from(ErrorKind::Interrupted));
        }
        let mut fds = [listener.as_raw_fd(), wake_fd].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
            let e = Error::last_os_error();
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if fds[1].revents != 0 {
            // 标志已被重置时，剩下的是过期字节：读走再等，免得空转
            if !SHOULD_SHUTDOWN.load(Ordering::SeqCst) {
                wake::drain();
            }
            continue;
        }
        return listener.accept();
    }
}

/// 非 Unix：shutdown(listener) 已能唤醒 accept，直接阻塞等。
#[cfg(not(unix))]
pub(crate) fn accept_or_shutdown(
    listener: &std::net::TcpListener,
) -> std::io::Result<(std::net::TcpStream, std::net::SocketAddr)> {
    listener.accept()
}

/// 对一个原始套接字做双向 shutdown，唤醒阻塞的 accept()。
#[cfg(unix)]
#[inline]
fn shutdown_socket(fd: i32) {
    unsafe {
        libc::shutdown(fd, libc::SHUT_RDWR);
    }
}

/// Windows：libc 不导出 winsock 的 shutdown，直接链 ws2_32。
/// SD_BOTH = 2；SOCKET 句柄保证可用 32 位表示，i32 → u32 → usize 还原无损。
#[cfg(windows)]
#[inline]
fn shutdown_socket(sock: i32) {
    #[link(name = "ws2_32")]
    extern "system" {
        fn shutdown(s: usize, how: i32) -> i32;
    }
    unsafe {
        shutdown(sock as u32 as usize, 2);
    }
}

/// 安装 SIGINT / SIGTERM handler。多次调用安全。
/// 返回 0
#[no_mangle]
pub extern "C" fn qi_signal_install_shutdown() -> i64 {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    #[cfg(unix)]
    wake::read_fd(); // 处理器装上之前先把管道备好
    ONCE.call_once(|| unsafe {
        libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
    });
    0
}

/// 查询是否收到关闭信号
/// 返回 1 表示应该关闭，0 表示继续
#[no_mangle]
pub extern "C" fn qi_signal_should_shutdown() -> i64 {
    if SHOULD_SHUTDOWN.load(Ordering::SeqCst) {
        1
    } else {
        0
    }
}

/// 重置标志（测试用）
#[no_mangle]
pub extern "C" fn qi_signal_reset() -> i64 {
    SHOULD_SHUTDOWN.store(false, Ordering::SeqCst);
    #[cfg(unix)]
    wake::drain();
    0
}

/// 把一个 listener 的 fd 登记进信号关停名单。
/// 返回登记到的槽位索引（0..MAX_LISTENER_FDS），失败返回 -1（满了）。
#[no_mangle]
pub extern "C" fn qi_signal_register_listener_fd(fd: i32) -> i64 {
    if fd < 0 {
        return -1;
    }
    for (idx, slot) in LISTENER_FDS.iter().enumerate() {
        // 用 CAS 抢一个空槽
        if slot
            .compare_exchange(NO_FD, fd, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return idx as i64;
        }
    }
    -1
}

/// 取消登记 — listener 关闭后调用，腾出槽位。
#[no_mangle]
pub extern "C" fn qi_signal_unregister_listener_fd(fd: i32) -> i64 {
    if fd < 0 {
        return 0;
    }
    for slot in LISTENER_FDS.iter() {
        if slot
            .compare_exchange(fd, NO_FD, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return 1;
        }
    }
    0
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::time::Duration;

    /// 正常连接照收；关闭信号要能叫醒正阻塞着的 accept（macOS 上曾经永远不醒）；
    /// 重置之后还能继续收。标志是进程级的，放在一个测试里按顺序跑。
    #[test]
    fn accept_wakes_on_shutdown_and_recovers_after_reset() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                for _ in 0..2 {
                    tx.send(
                        accept_or_shutdown(&listener)
                            .map(|_| ())
                            .map_err(|e| e.kind()),
                    )
                    .unwrap();
                }
            })
        };
        let wait = Duration::from_secs(5);

        let _c1 = TcpStream::connect(addr).unwrap();
        assert_eq!(rx.recv_timeout(wait).unwrap(), Ok(()));

        std::thread::sleep(Duration::from_millis(100)); // 让它真正睡进 poll
        handler(libc::SIGTERM);
        assert_eq!(
            rx.recv_timeout(wait).unwrap(),
            Err(std::io::ErrorKind::Interrupted)
        );
        worker.join().unwrap();

        qi_signal_reset();
        let _c2 = TcpStream::connect(addr).unwrap();
        assert!(accept_or_shutdown(&listener).is_ok());
    }
}
