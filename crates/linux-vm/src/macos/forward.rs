//! 把虚拟机里开着的端口在这台电脑上也打开，连进来的转进去；有本地域名时，它们的网页用的端口也打开。一个线程等着所有
//! 端口，一个也没开时它不醒。

use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use socket2::{Domain, Protocol, Socket, Type};

use runode_types::engine::{RefusedPort, Site};

use crate::sites::{ADDRESS, Connect, Names, Sites};
use crate::splice::splice;
use crate::wire::{self, DATAGRAM_LIMIT, Open, Published, Transport, read_datagram, write_datagram};

/// 一个 UDP 来源这么久没动静就不再替它记着。
const UDP_IDLE: Duration = Duration::from_secs(90);

/// 本机的程序该在这么久里接下连接。
const ANSWER_WITHIN: Duration = Duration::from_millis(200);

/// 开着的端口，放掉时全部关上。
pub struct Forwards {
    sites: Arc<Sites>,
    names: Names,
    wanted: Arc<Mutex<Vec<Published>>>,
    closed: Arc<AtomicBool>,
    /// 写一个字节叫醒等着的线程。
    wake: UnixStream,
}

impl Forwards {
    /// `connect` 用来连进虚拟机；`refused` 收到开不了的端口，全开得了时是空的。
    pub fn new(
        connect: Connect,
        sites: Arc<Sites>,
        refused: impl Fn(Vec<RefusedPort>) + Send + 'static,
    ) -> io::Result<Self> {
        let (wake, woken) = UnixStream::pair()?;
        woken.set_nonblocking(true)?;
        let (wanted, closed) = (Arc::new(Mutex::default()), Arc::new(AtomicBool::new(false)));
        let forwards = Self {
            sites: Arc::clone(&sites),
            names: Names::new()?,
            wanted: Arc::clone(&wanted),
            closed: Arc::clone(&closed),
            wake,
        };
        thread::Builder::new().name("vm-ports".into()).spawn(move || {
            serve(&connect, &sites, &refused, &wanted, &closed, &woken);
        })?;
        Ok(forwards)
    }

    /// 换成开这几个端口、有这些域名，已经开着的不动；返回整个域名。
    pub fn set(&self, ports: Vec<Published>, sites: &[wire::Site]) -> Vec<Site> {
        let sites = self.sites.set(sites);
        self.names.set(&sites);
        *self.wanted.lock().unwrap_or_else(PoisonError::into_inner) = ports;
        self.wake();
        sites
    }

    fn wake(&self) {
        let _ = (&self.wake).write_all(&[0]);
    }
}

impl Drop for Forwards {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.wake();
    }
}

/// 一个开着的端口。
enum Listening {
    /// 只收连到这个地址的，为空时都收。
    Tcp(TcpListener, Option<IpAddr>),
    Udp(Arc<UdpSocket>, HashMap<SocketAddr, Source>),
}

/// 往一个 UDP 端口发过东西的一个来源，和替它连进虚拟机的那条流。
struct Source {
    stream: UnixStream,
    used: Instant,
}

impl Drop for Source {
    /// 等着转回应的线程还拿着这条流和端口的 socket，关了流它才放手。
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl AsRawFd for Listening {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Tcp(listener, _) => listener.as_raw_fd(),
            Self::Udp(socket, _) => socket.as_raw_fd(),
        }
    }
}

fn serve(
    connect: &Connect,
    sites: &Arc<Sites>,
    refused: &impl Fn(Vec<RefusedPort>),
    wanted: &Mutex<Vec<Published>>,
    closed: &AtomicBool,
    woken: &UnixStream,
) {
    let mut open: BTreeMap<Published, Listening> = BTreeMap::new();
    let mut failed: Vec<(Published, RefusedPort)> = Vec::new();
    let mut buffer = vec![0; DATAGRAM_LIMIT];
    while !closed.load(Ordering::Acquire) {
        let published = wanted.lock().unwrap_or_else(PoisonError::into_inner).clone();
        // 容器开了的不管开在哪个地址上都不另开：1024 以下的反正是全开再挑。
        let for_domains = (sites.ports().iter())
            .filter(|port| !published.iter().any(|it| it.port == **port && it.transport == Transport::Tcp))
            .map(|port| Published { port: *port, transport: Transport::Tcp, address: Some(ADDRESS.into()) });
        let wanted: Vec<_> = published.iter().copied().chain(for_domains).collect();
        open.retain(|port, _| wanted.contains(port));
        let mut now = Vec::new();
        for port in wanted {
            if let std::collections::btree_map::Entry::Vacant(entry) = open.entry(port) {
                let taken = failed.iter().any(|(it, refused)| *it == port && refused.reason.is_none());
                match listen(port, taken) {
                    Ok(listening) => drop(entry.insert(listening)),
                    Err(err) => {
                        let refused = RefusedPort {
                            port: port.port,
                            udp: port.transport == Transport::Udp,
                            reason: (err.kind() != io::ErrorKind::AddrInUse).then(|| err.to_string()),
                            domains: !published.contains(&port),
                        };
                        now.push((port, refused));
                    }
                }
            }
        }
        if now != failed {
            failed.clone_from(&now);
            refused(now.into_iter().map(|(_, refused)| refused).collect());
        }
        let udp = open.values().any(|it| matches!(it, Listening::Udp(_, sources) if !sources.is_empty()));
        // 开不了的端口过一会儿再试：占着它的程序可能退出了。
        let again = !failed.is_empty();
        let ready = wait(woken, open.values(), (udp || again).then_some(Duration::from_secs(5)));
        let _ = (&mut &*woken).read(&mut [0; 64]);
        for (port, listening) in &mut open {
            let ready = ready.contains(&listening.as_raw_fd());
            match listening {
                Listening::Tcp(listener, only) if ready => {
                    accept(connect, sites, listener, *only, port.port, published.contains(port));
                }
                Listening::Udp(socket, sources) => {
                    if ready {
                        receive(connect, socket, sources, port.port, &mut buffer);
                    }
                    sources.retain(|_, source| source.used.elapsed() < UDP_IDLE);
                }
                Listening::Tcp(..) => {}
            }
        }
    }
}

/// 等到有动静，返回哪几个端口上有。
fn wait<'a>(woken: &UnixStream, open: impl Iterator<Item = &'a Listening>, limit: Option<Duration>) -> Vec<RawFd> {
    let entry = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let mut fds: Vec<_> = [woken.as_raw_fd()].into_iter().chain(open.map(AsRawFd::as_raw_fd)).map(entry).collect();
    let limit = limit.map_or(-1, |limit| limit.as_millis().try_into().unwrap_or(libc::c_int::MAX));
    let count = fds.len().try_into().unwrap_or(libc::nfds_t::MAX);
    // SAFETY: 指针和个数来自同一个数组，里面的描述符都开着。
    if unsafe { libc::poll(fds.as_mut_ptr(), count, limit) } <= 0 {
        return Vec::new();
    }
    fds.into_iter().filter(|it| it.revents != 0).map(|it| it.fd).collect()
}

/// 开 `port`；`again` 是上一次报过别的程序占着它。
///
/// 带着 SO_REUSEADDR 时，macOS 让人开在别的程序占着的端口上，本机连过来的却可能到那个程序那里，所以先不带着在每个
/// 地址上试一遍。那样刚断开的连接留下的 TIME_WAIT 也算占着，头一次要连一下，没人应的就不算。
fn listen(port: Published, again: bool) -> io::Result<Listening> {
    const EVERYWHERE: [IpAddr; 2] = [IpAddr::V6(Ipv6Addr::UNSPECIFIED), IpAddr::V4(Ipv4Addr::UNSPECIFIED)];
    let tcp = port.transport == Transport::Tcp;
    let mut only = port.address.filter(|address| *address != EVERYWHERE[0]);
    let mut addresses = only.map_or_else(|| EVERYWHERE.to_vec(), |address| vec![address]);
    let failed = |address, kind| bind(port, address, false).is_err_and(|err| err.kind() == kind);
    // 1024 以下的端口，macOS 只许普通用户开在所有地址上：那就全开，再挑出连到这个地址的。
    if tcp && failed(addresses[0], io::ErrorKind::PermissionDenied) {
        addresses = EVERYWHERE.to_vec();
    } else {
        only = None;
    }
    let answers = |address: &IpAddr| TcpStream::connect_timeout(&(*address, port.port).into(), ANSWER_WITHIN).is_ok();
    if addresses.iter().any(|address| failed(*address, io::ErrorKind::AddrInUse))
        && (again || !tcp || addresses.iter().any(answers))
    {
        return Err(io::ErrorKind::AddrInUse.into());
    }
    let socket = bind(port, addresses[0], true).or_else(|err| match addresses.get(1) {
        Some(address) => bind(port, *address, true),
        None => Err(err),
    })?;
    Ok(match port.transport {
        Transport::Tcp => Listening::Tcp(socket.into(), only),
        Transport::Udp => Listening::Udp(Arc::new(socket.into()), HashMap::new()),
    })
}

/// 在 `address` 上开 `port`，写 `::` 时 IPv4 的也收；`reuse` 只管 TCP。
fn bind(port: Published, address: IpAddr, reuse: bool) -> io::Result<Socket> {
    let address = SocketAddr::new(address, port.port);
    let tcp = port.transport == Transport::Tcp;
    let kind = if tcp { Type::STREAM } else { Type::DGRAM };
    let socket = Socket::new(Domain::for_address(address), kind, None::<Protocol>)?;
    if address.is_ipv6() {
        socket.set_only_v6(!address.ip().is_unspecified())?;
    }
    socket.set_reuse_address(tcp && reuse)?;
    socket.bind(&address.into())?;
    if tcp {
        socket.listen(128)?;
    }
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// `published` 是有容器开了这个端口，不是只为本地域名开的。
fn accept(
    connect: &Connect,
    sites: &Arc<Sites>,
    listener: &TcpListener,
    only: Option<IpAddr>,
    port: u16,
    published: bool,
) {
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return,
            Err(err) => {
                // 描述符用完时那条连接还排着队，马上再接也一样。
                tracing::warn!("cannot accept a connection to port {port}: {err}");
                thread::sleep(Duration::from_millis(100));
                return;
            }
        };
        let Ok(to) = stream.local_addr().map(|address| address.ip().to_canonical()) else { continue };
        let published = published && only.is_none_or(|only| to == only);
        let sites = (to.is_loopback() && sites.ports().contains(&port)).then(|| Arc::clone(sites));
        if !published && sites.is_none() {
            continue;
        }
        let connect = Arc::clone(connect);
        thread::spawn(move || {
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_nodelay(true);
            if let Some(sites) = sites {
                // 对面关得早是常事，不记。
                let _ = sites.serve(stream, port, published);
                return;
            }
            // 里面连不上时直接关掉，和没人听一样。
            if let Ok(inside) = connect(Open::Tcp(port)) {
                splice(stream, inside);
            }
        });
    }
}

fn receive(
    connect: &Connect,
    socket: &Arc<UdpSocket>,
    sources: &mut HashMap<SocketAddr, Source>,
    port: u16,
    buffer: &mut [u8],
) {
    while let Ok((len, from)) = socket.recv_from(buffer) {
        let source = match sources.entry(from) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(fresh) => {
                let Ok(stream) = connect(Open::Udp(port)) else { continue };
                let Ok(replies) = stream.try_clone() else { continue };
                let socket = Arc::clone(socket);
                thread::spawn(move || {
                    let mut buffer = vec![0; DATAGRAM_LIMIT];
                    while let Ok(Some(len)) = read_datagram(&replies, &mut buffer) {
                        let _ = socket.send_to(&buffer[..len], from);
                    }
                });
                fresh.insert(Source { stream, used: Instant::now() })
            }
        };
        source.used = Instant::now();
        if write_datagram(&source.stream, &buffer[..len]).is_err() {
            sources.remove(&from);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpStream;

    use runode_types::engine::DOMAIN;

    use super::*;
    use crate::wire::read_open;

    /// 冒充虚拟机里那一头：说自己收到的 `Open`，再把收到的原样送回去。
    fn echo() -> Connect {
        Arc::new(|open| {
            let (outside, inside) = UnixStream::pair()?;
            crate::wire::write_line(&outside, &open)?;
            thread::spawn(move || {
                let open = read_open(&inside).unwrap();
                if !matches!(open, Open::Udp(_)) {
                    let _ = (&inside).write_all(format!("{open:?} ").as_bytes());
                }
                let _ = io::copy(&mut &inside, &mut &inside);
            });
            Ok(outside)
        })
    }

    /// 域名的网页用 `ports` 的一份。
    fn sites(ports: [u16; 2]) -> Arc<Sites> {
        // 没有人连 HTTPS，用不着这个目录。
        Sites::on(&std::env::temp_dir(), echo(), ports)
    }

    fn forwards(refused: impl Fn(Vec<RefusedPort>) + Send + 'static) -> Forwards {
        Forwards::new(echo(), sites([80, 443]), refused).unwrap()
    }

    /// 别的程序占着的端口。
    fn taken_port(port: u16, domains: bool) -> RefusedPort {
        RefusedPort { port, udp: false, reason: None, domains }
    }

    fn published(port: u16, transport: Transport) -> Published {
        Published { port, transport, address: Some(Ipv4Addr::LOCALHOST.into()) }
    }

    /// 这时没人用的一个端口。
    fn free_port() -> u16 {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port()
    }

    fn connected(port: u16) -> TcpStream {
        for _ in 0..200 {
            if let Ok(stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
                return stream;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("port {port} never opened");
    }

    #[test]
    fn a_connection_goes_through_until_both_sides_are_done() {
        let port = free_port();
        let forwards = forwards(|_| {});
        forwards.set(vec![published(port, Transport::Tcp)], &[]);
        let mut stream = connected(port);
        let sent = vec![b'x'; 1 << 20];
        let writer = {
            let (stream, sent) = (stream.try_clone().unwrap(), sent.clone());
            thread::spawn(move || {
                (&stream).write_all(&sent).unwrap();
                // 只关写的那一半，回来的还要收全。
                stream.shutdown(Shutdown::Write).unwrap();
            })
        };
        let mut back = Vec::new();
        stream.read_to_end(&mut back).unwrap();
        writer.join().unwrap();
        let greeting = format!("Tcp({port}) ");
        assert_eq!(&back[..greeting.len()], greeting.as_bytes());
        assert_eq!(back.len() - greeting.len(), sent.len());

        // 不要这个端口了就关上。
        forwards.set(Vec::new(), &[]);
        assert!((0..200).any(|_| {
            thread::sleep(Duration::from_millis(10));
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err()
        }));
    }

    #[test]
    fn datagrams_come_back_to_whoever_sent_them() {
        let port = free_port();
        let forwards = forwards(|_| {});
        forwards.set(vec![published(port, Transport::Udp)], &[]);
        let client = || {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            socket.connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            socket.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            socket
        };
        let ask = |socket: &UdpSocket, text: &[u8]| {
            let mut buffer = [0; 64];
            for _ in 0..100 {
                let _ = socket.send(text);
                if let Ok(len) = socket.recv(&mut buffer) {
                    return buffer[..len].to_vec();
                }
            }
            panic!("no reply");
        };
        let (one, two) = (client(), client());
        assert_eq!(ask(&one, b"one"), b"one");
        assert_eq!(ask(&two, b"two"), b"two");

        // 不要这个端口了，别的程序就能用它。
        forwards.set(Vec::new(), &[]);
        assert!((0..200).any(|_| {
            thread::sleep(Duration::from_millis(10));
            UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
        }));
    }

    #[test]
    fn a_port_taken_on_any_address_is_reported() {
        let holders: [IpAddr; 4] = [
            Ipv4Addr::UNSPECIFIED.into(),
            Ipv4Addr::LOCALHOST.into(),
            Ipv6Addr::UNSPECIFIED.into(),
            Ipv6Addr::LOCALHOST.into(),
        ];
        for holder in holders {
            let taken = TcpListener::bind((holder, 0)).unwrap();
            let port = Published { address: None, ..published(taken.local_addr().unwrap().port(), Transport::Tcp) };
            let (told, refused) = std::sync::mpsc::channel();
            let forwards = forwards(move |ports| told.send(ports).unwrap());
            forwards.set(vec![port], &[]);
            assert_eq!(
                refused.recv_timeout(Duration::from_secs(2)),
                Ok(vec![taken_port(port.port, false)]),
                "{holder}"
            );
        }
    }

    #[test]
    fn connections_that_just_ended_do_not_hold_the_port() {
        let before = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = published(before.local_addr().unwrap().port(), Transport::Tcp);
        let client = connected(port.port);
        // 先关的一头留着一阵 TIME_WAIT。
        drop(before.accept().unwrap());
        drop((client, before));
        let forwards = forwards(|ports| panic!("{ports:?} did not open"));
        forwards.set(vec![port], &[]);
        connected(port.port);
    }

    #[test]
    fn a_taken_port_is_reported_and_opens_once_it_is_free() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = published(taken.local_addr().unwrap().port(), Transport::Tcp);
        let (told, refused) = std::sync::mpsc::channel();
        let forwards = forwards(move |ports| told.send(ports).unwrap());
        forwards.set(vec![port], &[]);
        let refused = |wait| refused.recv_timeout(Duration::from_secs(wait)).unwrap();
        assert_eq!(refused(2), [taken_port(port.port, false)]);
        drop(taken);
        forwards.set(vec![port], &[]);
        assert_eq!(refused(8), []);
        connected(port.port);
    }

    /// 一个本地域名，和问它要网页的请求。
    fn local_site() -> (wire::Site, String) {
        let name = format!("runode-test-{}", std::process::id());
        let request = format!("GET / HTTP/1.1\r\nHost: {name}.{DOMAIN}\r\n\r\n");
        (wire::Site { name, container: "id".into(), address: SITE_ADDRESS }, request)
    }

    const SITE_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);

    /// 发完 `request`、收完回话。对面直接关了时是空的。
    fn ask(mut stream: TcpStream, request: &str) -> String {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut answer = String::new();
        let _ = stream.write_all(request.as_bytes());
        let _ = stream.shutdown(Shutdown::Write);
        let read = stream.read_to_string(&mut answer);
        assert!(!read.is_err_and(|err| err.kind() == io::ErrorKind::WouldBlock), "no answer to {request}");
        answer
    }

    #[test]
    fn local_domains_open_the_ports_of_their_pages() {
        let ports = [free_port(), free_port()];
        let forwards = Forwards::new(echo(), sites(ports), |ports| panic!("{ports:?} did not open")).unwrap();
        let (site, request) = local_site();
        let (to_site, to_port) = (format!("{:?} {request}", Open::Container(SITE_ADDRESS)), Open::Tcp(ports[0]));
        assert_eq!(forwards.set(Vec::new(), std::slice::from_ref(&site)).len(), 1);
        assert_eq!(ask(connected(ports[0]), &request), to_site);
        assert!(ask(connected(ports[0]), "GET / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404 "));
        connected(ports[1]);

        // 容器也开了它：连域名的还归域名，别的接到容器开的端口上。
        forwards.set(vec![Published { address: None, ..published(ports[0], Transport::Tcp) }], &[site]);
        let other = "GET / HTTP/1.1\r\n\r\n";
        let reached = (0..200).any(|_| {
            thread::sleep(Duration::from_millis(10));
            ask(connected(ports[0]), other) == format!("{to_port:?} {other}")
        });
        assert!(reached);
        assert_eq!(ask(connected(ports[0]), &request), to_site);

        // 没有域名了，容器开的还在，一律原样转；另一个关上。
        forwards.set(vec![Published { address: None, ..published(ports[0], Transport::Tcp) }], &[]);
        assert!((0..200).any(|_| {
            thread::sleep(Duration::from_millis(10));
            TcpStream::connect((Ipv4Addr::LOCALHOST, ports[1])).is_err()
        }));
        assert_eq!(ask(connected(ports[0]), &request), format!("{to_port:?} {request}"));
    }

    /// 从别的地址连进来的看不到本地域名，只连得到容器开的端口。
    #[test]
    fn local_domains_are_only_for_this_computer() {
        // lo0 上总有这个地址，它不算回环地址，正好当作局域网的。
        let from_outside = |port| std::net::SocketAddrV6::new("fe80::1".parse().unwrap(), port, 0, 1);
        let listener = TcpListener::bind((Ipv6Addr::UNSPECIFIED, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let sites = sites([port, 443]);
        let (site, request) = local_site();
        sites.set(&[site]);
        listener.set_nonblocking(true).unwrap();
        let (listening, (_wake, woken)) = (Listening::Tcp(listener, None), UnixStream::pair().unwrap());
        let answer = |published: bool| {
            let stream = TcpStream::connect(from_outside(port)).unwrap();
            // 连上了的不一定马上就排进来。
            assert!(!wait(&woken, [&listening].into_iter(), Some(Duration::from_secs(5))).is_empty());
            let Listening::Tcp(listener, _) = &listening else { unreachable!() };
            let only = (!published).then_some(ADDRESS.into());
            accept(&echo(), &sites, listener, only, port, published);
            ask(stream, &request)
        };
        assert_eq!(answer(false), "");
        assert_eq!(answer(true), format!("{:?} {request}", Open::Tcp(port)));
    }

    #[test]
    fn a_taken_port_of_the_domains_says_so() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = taken.local_addr().unwrap().port();
        let (told, refused) = std::sync::mpsc::channel();
        let sites = sites([port, free_port()]);
        let forwards = Forwards::new(echo(), sites, move |ports| told.send(ports).unwrap()).unwrap();
        let refused = || refused.recv_timeout(Duration::from_secs(2)).unwrap();
        let (site, _) = local_site();
        forwards.set(Vec::new(), std::slice::from_ref(&site));
        assert_eq!(refused(), [taken_port(port, true)]);
        forwards.set(vec![published(port, Transport::Tcp)], &[site]);
        assert_eq!(refused(), [taken_port(port, false)]);
        forwards.set(Vec::new(), &[]);
        assert_eq!(refused(), []);
    }
}
