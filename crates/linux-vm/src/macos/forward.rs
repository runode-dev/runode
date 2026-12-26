//! 把虚拟机里开着的端口在这台电脑上也打开，连进来的转进去。一个线程等着所有端口，一个也没开时它不醒。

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

use crate::splice::splice;
use crate::wire::{DATAGRAM_LIMIT, Open, Published, Transport, read_datagram, write_datagram};

/// 一个 UDP 来源这么久没动静就不再替它记着。
const UDP_IDLE: Duration = Duration::from_secs(90);

/// 本机的程序该在这么久里接下连接。
const ANSWER_WITHIN: Duration = Duration::from_millis(200);

/// 连进虚拟机，头一行写上接到哪里。
pub type Connect = Arc<dyn Fn(Open) -> io::Result<UnixStream> + Send + Sync>;

/// 开不了的端口，和系统报的原因；别的程序占着它时原因为空。
type Refused = (Published, Option<String>);

/// 开着的端口，放掉时全部关上。
pub struct Forwards {
    wanted: Arc<Mutex<Vec<Published>>>,
    closed: Arc<AtomicBool>,
    /// 写一个字节叫醒等着的线程。
    wake: UnixStream,
}

impl Forwards {
    /// `connect` 用来连进虚拟机；`refused` 收到开不了的端口，全开得了时是空的。
    pub fn new(connect: Connect, refused: impl Fn(Vec<Refused>) + Send + 'static) -> io::Result<Self> {
        let (wake, woken) = UnixStream::pair()?;
        woken.set_nonblocking(true)?;
        let (wanted, closed) = (Arc::new(Mutex::default()), Arc::new(AtomicBool::new(false)));
        let forwards = Self { wanted: Arc::clone(&wanted), closed: Arc::clone(&closed), wake };
        thread::Builder::new().name("vm-ports".into()).spawn(move || {
            serve(&connect, &refused, &wanted, &closed, &woken);
        })?;
        Ok(forwards)
    }

    /// 换成开这几个端口，已经开着的不动。
    pub fn set(&self, ports: Vec<Published>) {
        *self.wanted.lock().unwrap_or_else(PoisonError::into_inner) = ports;
        self.wake();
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
    refused: &impl Fn(Vec<Refused>),
    wanted: &Mutex<Vec<Published>>,
    closed: &AtomicBool,
    woken: &UnixStream,
) {
    let mut open: BTreeMap<Published, Listening> = BTreeMap::new();
    let mut failed = Vec::new();
    let mut buffer = vec![0; DATAGRAM_LIMIT];
    while !closed.load(Ordering::Acquire) {
        let wanted = wanted.lock().unwrap_or_else(PoisonError::into_inner).clone();
        open.retain(|port, _| wanted.contains(port));
        let mut now = Vec::new();
        for port in wanted {
            if let std::collections::btree_map::Entry::Vacant(entry) = open.entry(port) {
                match listen(port, failed.contains(&(port, None))) {
                    Ok(listening) => drop(entry.insert(listening)),
                    Err(err) if err.kind() == io::ErrorKind::AddrInUse => now.push((port, None)),
                    Err(err) => now.push((port, Some(err.to_string()))),
                }
            }
        }
        if now != failed {
            failed.clone_from(&now);
            refused(now);
        }
        let udp = open.values().any(|it| matches!(it, Listening::Udp(_, sources) if !sources.is_empty()));
        // 开不了的端口过一会儿再试：占着它的程序可能退出了。
        let again = !failed.is_empty();
        let ready = wait(woken, open.values(), (udp || again).then_some(Duration::from_secs(5)));
        let _ = (&mut &*woken).read(&mut [0; 64]);
        for (port, listening) in &mut open {
            let ready = ready.contains(&listening.as_raw_fd());
            match listening {
                Listening::Tcp(listener, only) if ready => accept(connect, listener, *only, port.port),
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

fn accept(connect: &Connect, listener: &TcpListener, only: Option<IpAddr>, port: u16) {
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
        let to = stream.local_addr().map(|address| address.ip().to_canonical());
        if only.is_some_and(|only| to.ok() != Some(only)) {
            continue;
        }
        let connect = Arc::clone(connect);
        thread::spawn(move || {
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_nodelay(true);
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

    use super::*;
    use crate::wire::read_open;

    /// 冒充虚拟机里那一头：说自己收到的 `Open`，再把收到的原样送回去。
    fn echo() -> Connect {
        Arc::new(|open| {
            let (outside, inside) = UnixStream::pair()?;
            crate::wire::write_line(&outside, &open)?;
            thread::spawn(move || {
                let open = read_open(&inside).unwrap();
                if matches!(open, Open::Tcp(_)) {
                    let _ = (&inside).write_all(format!("{open:?} ").as_bytes());
                }
                let _ = io::copy(&mut &inside, &mut &inside);
            });
            Ok(outside)
        })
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
        let forwards = Forwards::new(echo(), |_| {}).unwrap();
        forwards.set(vec![published(port, Transport::Tcp)]);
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
        forwards.set(Vec::new());
        assert!((0..200).any(|_| {
            thread::sleep(Duration::from_millis(10));
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err()
        }));
    }

    #[test]
    fn datagrams_come_back_to_whoever_sent_them() {
        let port = free_port();
        let forwards = Forwards::new(echo(), |_| {}).unwrap();
        forwards.set(vec![published(port, Transport::Udp)]);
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
        forwards.set(Vec::new());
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
            let forwards = Forwards::new(echo(), move |ports| told.send(ports).unwrap()).unwrap();
            forwards.set(vec![port]);
            assert_eq!(refused.recv_timeout(Duration::from_secs(2)), Ok(vec![(port, None)]), "{holder}");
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
        let forwards = Forwards::new(echo(), |ports| panic!("{ports:?} did not open")).unwrap();
        forwards.set(vec![port]);
        connected(port.port);
    }

    #[test]
    fn a_taken_port_is_reported_and_opens_once_it_is_free() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = published(taken.local_addr().unwrap().port(), Transport::Tcp);
        let (told, refused) = std::sync::mpsc::channel();
        let forwards = Forwards::new(echo(), move |ports| told.send(ports).unwrap()).unwrap();
        forwards.set(vec![port]);
        let refused = |wait| refused.recv_timeout(Duration::from_secs(wait)).unwrap();
        assert_eq!(refused(2), [(port, None)]);
        drop(taken);
        forwards.set(vec![port]);
        assert_eq!(refused(8), []);
        connected(port.port);
    }
}
