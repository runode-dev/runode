//! 开关小 Linux：起一个一直开着的 `wsl.exe`，它停了小 Linux 也就停了。

use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs::File,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    process::{ChildStdin, ChildStdout, Stdio},
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use runode_types::engine::{EngineSettings, RefusedPort, Site};
use windows_sys::Win32::System::{
    SystemInformation::{GlobalMemoryStatusEx, IMAGE_FILE_MACHINE_AMD64, MEMORYSTATUSEX},
    Threading::{GetCurrentProcess, IsWow64Process2},
};

use super::{Stream, distro};
use crate::{
    docker_paths,
    engine::Options,
    sites::{ADDRESS, Connect, DNS_PORT, Names, Sites},
    splice::splice,
    wire::{self, Door, Open, Published, Start, Transport, knock},
};

/// 里面的程序，和它在 WSL 里跑时的参数。
const GUEST: [&str; 2] = ["/usr/sbin/runode-vm-guest", "--wsl"];

/// 连里面的门、等它答应最多多久。
const CONNECT_LIMIT: Duration = Duration::from_secs(5);

/// 门开了以后最多等多久才连得上：WSL 隔一会儿才看一次里面开了哪些端口，再在这台电脑上也开。
const DOOR_LIMIT: Duration = Duration::from_secs(15);

/// 这台电脑上能不能跑：里面的程序都是 x86-64 的，WSL 只跑和电脑一样架构的。
pub fn supported() -> bool {
    let (mut process, mut native) = (0, 0);
    // SAFETY: 当前进程的句柄一直有效，两个指针指着本地变量。
    let known = unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) } != 0;
    known && native == IMAGE_FILE_MACHINE_AMD64
}

/// 这台电脑有几个核、多少内存（GB）。
pub fn computer() -> (u32, u32) {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: 指针指着本地的结构，长度已经填好。
    let known = unsafe { GlobalMemoryStatusEx(&mut memory) } != 0;
    let memory = if known { (memory.ullTotalPhys >> 30).max(1) } else { 1 };
    (cores.try_into().unwrap_or(1), memory.try_into().unwrap_or(1))
}

/// 开着的小 Linux。
pub struct Machine {
    /// 里面那个程序的标准输入输出，拿走了就为空。
    control: Mutex<Option<(ChildStdout, ChildStdin)>>,
    door: OnceLock<Door>,
    /// 里面的程序已经退出。
    gone: Arc<AtomicBool>,
}

/// 起里面的程序，连同要告诉它的。它停下、发行版也停好以后 `stopped` 收到一句。
///
/// shortcut: 核数、内存和磁盘归 WSL 统一管，设置里的不起作用；所有发行版也共用一套网络，别的发行版里也有 dockerd 时
/// 两边会改到同一份防火墙规则，占同样的端口。WSL 能给单个发行版设上限、分开网络时再改
pub fn boot(
    options: &Options,
    _settings: &EngineSettings,
    stopped: mpsc::Sender<Option<String>>,
) -> io::Result<(Machine, Start)> {
    let console = File::create(&options.console)?;
    let tools = options.root.join("tools");
    std::fs::create_dir_all(&tools)?;
    let tools = docker_paths::inside(&tools.to_string_lossy())
        .ok_or_else(|| io::Error::other(format!("WSL cannot read {}", options.root.display())))?;
    // 上次引擎的进程是崩掉的话，里面可能还有东西在跑。WSL 不应答时也在这里就报出来，不等 dockerd。
    distro::terminate()?;
    let mut command = distro::inside(&GUEST);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(console).spawn()?;
    let gone = Arc::new(AtomicBool::new(false));
    let machine = Machine {
        control: Mutex::new(child.stdout.take().zip(child.stdin.take())),
        door: OnceLock::new(),
        gone: Arc::clone(&gone),
    };
    thread::Builder::new().name("vm-wait".into()).spawn(move || {
        let _ = child.wait();
        gone.store(true, Ordering::Relaxed);
        let _ = distro::terminate();
        let _ = stopped.send(None);
    })?;
    Ok((machine, Start { tools: Some(tools), ..Start::default() }))
}

impl Machine {
    /// 从里面开的门连进去，接到 `open` 说的地方。
    pub fn connect(&self, open: &Open) -> io::Result<Stream> {
        let door = self.door.get().ok_or(io::ErrorKind::NotConnected)?;
        let stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, door.port).into(), CONNECT_LIMIT)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(CONNECT_LIMIT))?;
        knock(&stream, &door.key, open)?;
        stream.set_read_timeout(None)?;
        Ok(Stream::new(stream))
    }

    /// 管着整个小 Linux 的那条连接，读和写的两头，只能拿一次。
    pub fn control(&self) -> io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
        let control = self.control.lock().unwrap_or_else(PoisonError::into_inner).take();
        let (read, write) = control.ok_or(io::ErrorKind::BrokenPipe)?;
        Ok((Box::new(read), Box::new(write)))
    }

    /// 以后从 `door` 连进去，等到真的连得上。
    pub fn enter_by(&self, door: Door) -> io::Result<()> {
        let _ = self.door.set(door);
        let deadline = Instant::now() + DOOR_LIMIT;
        loop {
            match self.connect(&Open::Docker) {
                Ok(_) => return Ok(()),
                // 它停了的原因另有地方说。
                Err(_) if self.gone.load(Ordering::Relaxed) => return Ok(()),
                Err(err) if Instant::now() >= deadline => {
                    return Err(io::Error::other(format!(
                        "cannot reach the engine through localhost ({err}); if .wslconfig in your home folder sets \
                         localhostForwarding to false, remove that line, run `wsl --shutdown` and try again"
                    )));
                }
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    /// 马上停掉里面的一切。
    pub fn cut_power(&self) {
        thread::spawn(distro::terminate);
    }
}

/// 开不了的端口隔多久再试一次：占着它的程序可能退出了。
const RETRY: Duration = Duration::from_secs(5);

/// 有本地域名时开在 `ADDRESS` 上的端口：解析域名的、域名的网页用的，和容器、服务开的 TCP 端口。放掉时全部关上。
///
/// shortcut: localhost 上的端口由 WSL 开，只转本机的 TCP，UDP 和局域网里别的电脑连不进来，被占着时也不报；有人要用时照
/// macOS 那样由引擎自己开
pub struct Forwards {
    sites: Arc<Sites>,
    /// 换成要开这几个容器和服务的端口、公布这些域名；放掉时开着端口的线程就结束。
    wanted: mpsc::Sender<(Vec<Published>, Vec<Site>)>,
}

impl Forwards {
    /// `connect` 用来连进小 Linux；`refused` 收到开不了的端口，全开得了时是空的。
    pub fn new(
        connect: Connect,
        sites: Arc<Sites>,
        refused: impl Fn(Vec<RefusedPort>) + Send + 'static,
    ) -> io::Result<Self> {
        let (wanted, changes) = mpsc::channel();
        let forwards = Self { sites: Arc::clone(&sites), wanted };
        thread::Builder::new()
            .name("vm-ports".into())
            .spawn(move || keep_open(&connect, &sites, ADDRESS, &refused, &changes))?;
        Ok(forwards)
    }

    /// 换成开这几个端口、有这些域名，已经开着的不动；返回整个域名。
    pub fn set(&self, ports: Vec<Published>, sites: &[wire::Site]) -> Vec<Site> {
        let sites = self.sites.set(sites);
        let _ = self.wanted.send((ports, sites.clone()));
        sites
    }
}

fn keep_open(
    connect: &Connect,
    sites: &Arc<Sites>,
    address: Ipv4Addr,
    refused: &impl Fn(Vec<RefusedPort>),
    changes: &mpsc::Receiver<(Vec<Published>, Vec<Site>)>,
) {
    let (mut published, mut domains) = (Vec::new(), Vec::new());
    let mut names: Option<Names> = None;
    let mut open: BTreeMap<u16, Listening> = BTreeMap::new();
    let mut failed = Vec::new();
    loop {
        let change = if failed.is_empty() {
            changes.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            changes.recv_timeout(RETRY)
        };
        match change {
            Ok(change) => (published, domains) = change,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let for_domains = sites.ports();
        // 要开的端口，和有没有容器开了它。
        let mut wanted: BTreeMap<u16, bool> = for_domains.iter().map(|port| (*port, false)).collect();
        if !for_domains.is_empty() {
            let tcp = published.iter().filter(|port| port.transport == Transport::Tcp);
            wanted.extend(tcp.map(|port| (port.port, true)));
        }
        open.retain(|port, listening| wanted.get(port) == Some(&listening.published));
        let mut now = Vec::new();
        let mut refuse = |port, udp, domains, err: &io::Error| {
            // IIS 这类独占着端口的程序在时报的是没有权限。别的端口报这个也可能是系统留着的，照原话说。
            let taken =
                err.kind() == io::ErrorKind::AddrInUse || domains && err.kind() == io::ErrorKind::PermissionDenied;
            let reason = (!taken).then(|| err.to_string());
            now.push(RefusedPort { port, udp, reason, domains });
        };
        if domains.is_empty() {
            names = None;
        } else if names.is_none() {
            names = Names::new().inspect_err(|err| refuse(DNS_PORT, true, true, err)).ok();
        }
        if let Some(names) = &names {
            names.set(&domains);
        }
        for (port, published) in wanted {
            if let Entry::Vacant(entry) = open.entry(port) {
                match Listening::open((address, port).into(), published, connect, sites) {
                    Ok(listening) => drop(entry.insert(listening)),
                    Err(err) => refuse(port, false, for_domains.contains(&port), &err),
                }
            }
        }
        if now != failed {
            failed.clone_from(&now);
            refused(now);
        }
    }
}

/// 一个开着的端口，放掉时关上，关好了才返回。
struct Listening {
    address: SocketAddr,
    /// 有容器开了它。
    published: bool,
    closed: Arc<AtomicBool>,
    /// 收连接的线程，端口由它拿着。
    accepting: Option<thread::JoinHandle<()>>,
}

impl Listening {
    fn open(address: SocketAddr, published: bool, connect: &Connect, sites: &Arc<Sites>) -> io::Result<Self> {
        let listener = TcpListener::bind(address)?;
        let closed = Arc::new(AtomicBool::new(false));
        let accepting = {
            let (closed, connect, sites) = (Arc::clone(&closed), Arc::clone(connect), Arc::clone(sites));
            thread::Builder::new().name("vm-port".into()).spawn(move || {
                let port = address.port();
                loop {
                    let accepted = listener.accept();
                    if closed.load(Ordering::Acquire) {
                        return;
                    }
                    let stream = match accepted {
                        Ok((stream, _)) => stream,
                        Err(err) => {
                            // 句柄用完时那条连接还排着队，马上再接也一样。
                            tracing::warn!("cannot accept a connection to port {port}: {err}");
                            thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    };
                    let (connect, sites) = (Arc::clone(&connect), Arc::clone(&sites));
                    thread::spawn(move || {
                        let _ = stream.set_nodelay(true);
                        if sites.ports().contains(&port) {
                            // 对面关得早是常事，不记。
                            let _ = sites.serve(stream, port, published);
                        } else if let Ok(inside) = connect(Open::Tcp(port)) {
                            splice(stream, inside);
                        }
                    });
                }
            })?
        };
        Ok(Self { address, published, closed, accepting: Some(accepting) })
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        // 连一下，叫醒等着连接的线程。连不上时是排队的满了，那它本来就醒着。
        let _ = TcpStream::connect_timeout(&self.address, CONNECT_LIMIT);
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use runode_types::engine::DOMAIN;

    use super::*;
    use crate::{sites::tests::inside_pair, splice::Duplex};

    /// 冒充小 Linux：回自己收到的 `Open`，不管问的是什么。
    fn inside() -> Connect {
        Arc::new(|open| {
            let (outside, inside) = inside_pair()?;
            thread::spawn(move || {
                while Duplex::read(&inside, &mut [0; 1024]).is_ok_and(|len| len > 0) {}
                let _ = Duplex::write_all(&inside, format!("{open:?}").as_bytes());
                inside.finish_writing();
            });
            Ok(outside)
        })
    }

    fn free_port() -> u16 {
        TcpListener::bind((ADDRESS, 0)).unwrap().local_addr().unwrap().port()
    }

    /// 连上 `port` 问 `request`，收完回话；连不上时为空。
    fn ask(port: u16, request: &str) -> Option<String> {
        let mut stream = TcpStream::connect_timeout(&(ADDRESS, port).into(), Duration::from_secs(1)).ok()?;
        stream.write_all(request.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        Some(answer)
    }

    fn eventually(what: impl Fn() -> bool) {
        assert!((0..200).any(|_| {
            thread::sleep(Duration::from_millis(10));
            what()
        }));
    }

    #[test]
    fn ports_are_open_while_there_are_domains() {
        let taken = TcpListener::bind((ADDRESS, 0)).unwrap();
        let (page, taken_port, database) = (free_port(), taken.local_addr().unwrap().port(), free_port());
        let (told, refused) = mpsc::channel();
        let sites = Sites::on(&std::env::temp_dir(), inside(), [page, taken_port]);
        // 解析域名的端口这台电脑上开不开得了，不归这个测试管。
        let tell = move |mut ports: Vec<RefusedPort>| {
            ports.retain(|it| it.port != DNS_PORT);
            told.send(ports).unwrap();
        };
        let forwards = Forwards::new(inside(), sites, tell).unwrap();
        let name = format!("runode-test-{}", std::process::id());
        let page_of = |host: &str| ask(page, &format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        let address = Ipv4Addr::new(10, 0, 0, 1);
        let site = wire::Site { name: name.clone(), container: "id".into(), address };
        let published = |port, transport| Published { port, transport, address: None };
        let ports = vec![published(database, Transport::Tcp), published(database, Transport::Udp)];

        forwards.set(ports.clone(), &[]);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(ask(database, "hello"), None);

        forwards.set(ports.clone(), std::slice::from_ref(&site));
        let refusal = RefusedPort { port: taken_port, udp: false, reason: None, domains: true };
        assert_eq!(refused.recv_timeout(Duration::from_secs(5)), Ok(vec![refusal]));
        assert_eq!(ask(database, "hello"), Some(format!("{:?}", Open::Tcp(database))));
        assert_eq!(page_of(&format!("{name}.{DOMAIN}")), Some(format!("{:?}", Open::Container(address))));
        assert!(page_of("localhost").unwrap().starts_with("HTTP/1.1 404 "));

        // 容器也开了网页用的端口。
        forwards.set(vec![published(page, Transport::Tcp)], &[site]);
        eventually(|| page_of("localhost") == Some(format!("{:?}", Open::Tcp(page))));
        assert_eq!(ask(database, "hello"), None);

        forwards.set(ports, &[]);
        assert_eq!(refused.recv_timeout(Duration::from_secs(5)), Ok(Vec::new()));
        assert_eq!(page_of("localhost"), None);
        drop(forwards);
    }
}
