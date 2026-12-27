//! 在 `ADDRESS` 上开一个只答这些域名的 DNS 服务器。系统照 `setup` 加的规则到这里来查，那种规则写不了端口，所以只能
//! 是 53。

use std::{
    io,
    net::UdpSocket,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use runode_types::engine::Site;

use super::{ADDRESS, dns};

pub const PORT: u16 = 53;

/// 公布着的域名，放掉时全部撤回，端口也关好了才返回。
pub struct Names {
    domains: Arc<Mutex<Vec<String>>>,
    socket: Arc<UdpSocket>,
    closed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Names {
    /// 端口开不了时报错。
    pub fn new() -> io::Result<Self> {
        let domains = Arc::new(Mutex::default());
        let socket = Arc::new(UdpSocket::bind((ADDRESS, PORT))?);
        let closed = Arc::new(AtomicBool::new(false));
        let thread = {
            let (domains, socket, closed) = (Arc::clone(&domains), Arc::clone(&socket), Arc::clone(&closed));
            thread::Builder::new().name("vm-names".into()).spawn(move || serve(&socket, &domains, &closed))?
        };
        Ok(Self { domains, socket, closed, thread: Some(thread) })
    }

    /// 换成公布这些域名。
    pub fn set(&self, sites: &[Site]) {
        let domains = sites.iter().map(|site| site.domain.clone()).collect();
        *self.domains.lock().unwrap_or_else(PoisonError::into_inner) = domains;
    }
}

impl Drop for Names {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        // 给自己发一个空的，叫醒等着的线程。
        if self.socket.send_to(&[], (ADDRESS, PORT)).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

fn serve(socket: &UdpSocket, domains: &Mutex<Vec<String>>, closed: &AtomicBool) {
    // 装得下最大的 UDP 包：缓冲小了，Windows 上收到更大的会报错。
    let mut buffer = vec![0; 1 << 16];
    while !closed.load(Ordering::Acquire) {
        let (len, from) = match socket.recv_from(&mut buffer) {
            Ok(received) => received,
            // 上一个应答到的时候，问的程序已经走了。
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => continue,
            Err(err) => {
                tracing::warn!("no longer answering DNS queries on {ADDRESS}:{PORT}: {err}");
                return;
            }
        };
        let answer = dns::answer(&buffer[..len], &domains.lock().unwrap_or_else(PoisonError::into_inner));
        if let Some(answer) = answer {
            let _ = socket.send_to(&answer, from);
        }
    }
}
