//! 容器的本地域名：让这台电脑解析得到（`names`），把连到它们的 HTTP 和 HTTPS 连接接到容器里。

mod asked;
mod authority;
mod names;
pub mod setup;
#[cfg(test)]
pub mod tests;
mod tls;

use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use runode_types::engine::{DOMAIN, Site};
use rustls::ServerConfig;

use crate::{
    platform::Stream,
    splice::{Duplex, pump, splice},
    wire::{self, Open},
};
use asked::Asked;
use tls::Tls;

#[cfg(windows)]
pub use names::DNS_PORT;
pub use names::{ADDRESS, Names};

/// 连进虚拟机，接到 `Open` 说的地方。
pub type Connect = Arc<dyn Fn(Open) -> io::Result<Stream> + Send + Sync>;

/// 现在有哪些域名，各接到哪个容器。每条连接都拿着一份，引擎停了以后还可能留着。
pub struct Sites {
    connect: Connect,
    /// 引擎的目录，证书放在里面。
    root: PathBuf,
    /// 域名的网页用的端口：HTTP 和 HTTPS。
    ports: [u16; 2],
    /// 整个域名，和它的容器的地址。
    containers: Mutex<HashMap<String, Ipv4Addr>>,
    /// 头一次有人连 HTTPS 时才备好。
    config: Mutex<Option<Arc<ServerConfig>>>,
}

impl Sites {
    /// `root` 是引擎的目录，证书放在里面。
    pub fn new(root: &Path, connect: Connect) -> Arc<Self> {
        Self::on(root, connect, [80, 443])
    }

    /// 域名的网页用别的端口：测试占不了 80 和 443。
    pub fn on(root: &Path, connect: Connect, ports: [u16; 2]) -> Arc<Self> {
        Arc::new(Self { connect, root: root.to_owned(), ports, containers: Mutex::default(), config: Mutex::default() })
    }

    /// 换成这些域名，返回写上了 `DOMAIN` 的整个域名，按域名排好。
    pub fn set(&self, sites: &[wire::Site]) -> Vec<Site> {
        let domain = |site: &wire::Site| format!("{}.{DOMAIN}", site.name);
        *lock(&self.containers) = sites.iter().map(|site| (domain(site), site.address)).collect();
        let whole = |site: &wire::Site| Site { domain: domain(site), container: site.container.clone() };
        let mut sites: Vec<_> = sites.iter().map(whole).collect();
        sites.sort_by(|a, b| a.domain.cmp(&b.domain));
        sites
    }

    /// 域名的网页要开的端口，没有域名时是空的。连到它们的交给 `serve`。
    pub fn ports(&self) -> &[u16] {
        if lock(&self.containers).is_empty() { &[] } else { &self.ports }
    }

    /// 接下连到 `ports` 里的 `port` 的一条连接，两边都完了才返回。不是连某个域名的，`published`（有容器开了这个端口）时
    /// 原样接到那个端口上。
    pub fn serve(&self, stream: TcpStream, port: u16, published: bool) -> io::Result<()> {
        if published && !asked::speaks(&stream)? {
            return self.serve_quiet(stream, port);
        }
        let (asked, heard) = asked::hear(&stream, port == self.ports[1], published)?;
        self.answer(stream, port, published, asked, heard)
    }

    /// 接下连上了却不说话的：有的协议是服务器先开口，浏览器也会先连好、过一会儿才用。先接上容器开的端口，那边先开口就
    /// 一直原样转，客户端先开口就照它连的是什么来。
    fn serve_quiet(&self, stream: TcpStream, port: u16) -> io::Result<()> {
        let inside = Arc::new((self.connect)(Open::Tcp(port))?);
        // 原样转不转，两边谁先开口谁定。
        let raw = Arc::new(OnceLock::new());
        let back = {
            let (client, inside, raw) = (stream.try_clone()?, Arc::clone(&inside), Arc::clone(&raw));
            thread::spawn(move || {
                let mut first = vec![0; 16 << 10];
                let len = inside.read(&mut first).unwrap_or(0);
                if *raw.get_or_init(|| true) {
                    pump_after(&first[..len], &*inside, &client);
                }
            })
        };
        let heard = asked::hear(&stream, port == self.ports[1], true);
        let raw = *raw.get_or_init(|| !matches!(heard, Ok((Asked::Http(_) | Asked::Https(..), _))));
        match heard {
            Ok((_, heard)) if raw => {
                pump_after(&heard, &stream, &*inside);
                let _ = back.join();
                Ok(())
            }
            Ok((asked, heard)) => {
                inside.finish_writing();
                self.answer(stream, port, true, asked, heard)
            }
            Err(err) => {
                inside.finish_writing();
                Err(err)
            }
        }
    }

    /// `heard` 是认出 `asked` 时读到的字节。
    fn answer(&self, stream: TcpStream, port: u16, published: bool, asked: Asked, heard: Vec<u8>) -> io::Result<()> {
        match asked {
            Asked::Http(domain) => self.container(&domain, Heard::new(heard, stream)),
            Asked::Https(domain, accepted, rest) => {
                let stream = Tls::accept(stream, *accepted, rest, self.config()?)?;
                self.container(&domain, stream);
            }
            Asked::Other if published => {
                splice(Heard::new(heard, stream), (self.connect)(Open::Tcp(port))?);
            }
            // 说 TLS 的看不懂明文的回话。
            Asked::Other if heard.first() == Some(&TLS_HANDSHAKE) => {}
            Asked::Other => refuse(stream, "404 Not Found", "No container publishes this port."),
        }
        Ok(())
    }

    /// 接到 `domain` 的容器上。
    fn container(&self, domain: &str, client: impl Duplex) {
        let address = lock(&self.containers).get(domain).copied();
        let Some(address) = address else {
            return refuse(client, "404 Not Found", &format!("No running container is called {domain}."));
        };
        match (self.connect)(Open::Container(address)) {
            Ok(inside) => splice(client, Answering { inside, answered: AtomicBool::new(false) }),
            Err(_) => refuse(client, BAD_GATEWAY.0, BAD_GATEWAY.1),
        }
    }

    fn config(&self) -> io::Result<Arc<ServerConfig>> {
        let mut config = lock(&self.config);
        if let Some(config) = &*config {
            return Ok(Arc::clone(config));
        }
        let fresh = authority::server_config(&self.root)
            .inspect_err(|err| tracing::warn!("cannot prepare the certificates of the local domains: {err}"))?;
        Ok(Arc::clone(config.insert(fresh)))
    }
}

/// TLS 连接开头的一个字节：握手的记录。
const TLS_HANDSHAKE: u8 = 0x16;

const BAD_GATEWAY: (&str, &str) = ("502 Bad Gateway", "The container does not answer on any HTTP port.");

/// 已经从客户端读到了一些的连接，从头再读一遍。
struct Heard {
    bytes: Mutex<io::Cursor<Vec<u8>>>,
    client: TcpStream,
}

impl Heard {
    fn new(bytes: Vec<u8>, client: TcpStream) -> Self {
        Self { bytes: Mutex::new(io::Cursor::new(bytes)), client }
    }
}

impl Duplex for Heard {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        match io::Read::read(&mut *lock(&self.bytes), buffer)? {
            0 => self.client.read(buffer),
            len => Ok(len),
        }
    }

    fn write_all(&self, data: &[u8]) -> io::Result<()> {
        self.client.write_all(data)
    }

    fn finish_writing(&self) {
        self.client.finish_writing();
    }
}

/// 接到容器里的一条流。里面连不上时只是断开，一个字没回就断了的替它回 502。
struct Answering {
    inside: Stream,
    answered: AtomicBool,
}

impl Duplex for Answering {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inside.read(buffer);
        match &read {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => read,
            Ok(0) | Err(_) if !self.answered.swap(true, Ordering::Relaxed) => {
                io::Read::read(&mut response(BAD_GATEWAY.0, BAD_GATEWAY.1).as_bytes(), buffer)
            }
            _ => {
                self.answered.store(true, Ordering::Relaxed);
                read
            }
        }
    }

    fn write_all(&self, data: &[u8]) -> io::Result<()> {
        self.inside.write_all(data)
    }

    fn finish_writing(&self) {
        self.inside.finish_writing();
    }
}

fn response(status: &str, text: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\
         \r\n{text}\n",
        text.len() + 1
    )
}

fn refuse(client: impl Duplex, status: &str, text: &str) {
    if client.write_all(response(status, text).as_bytes()).is_err() {
        return;
    }
    client.finish_writing();
    // 等对面收完、关掉：还有没读的就关，对面可能连回话也收不到。
    let mut rest = [0; 4096];
    while client.read(&mut rest).is_ok_and(|len| len > 0) {}
}

/// 先把 `first` 交给 `to`，再接着抄。
fn pump_after(first: &[u8], from: &impl Duplex, to: &impl Duplex) {
    if to.write_all(first).is_ok() { pump(from, to) } else { to.finish_writing() }
}

/// 域名统一的写法：小写，不带末尾的点。
fn normal(domain: &str) -> String {
    domain.trim_end_matches('.').to_ascii_lowercase()
}

/// 照 `normal` 写的 `domain` 归不归本地域名管。
fn is_local(domain: &str) -> bool {
    domain.strip_suffix(DOMAIN).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
