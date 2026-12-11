//! 开着的远程访问监听：拿锁、备好证书、开 TCP 监听、写状态文件、Bonjour 公布，一个线程接连接并
//! 每隔 `REVOKE_CHECK` 看一眼设备表（撤销了的设备断开），每条连接一个线程（`gate::serve`）。丢掉 `Listener` 时
//! 全部停下，连着的连接也断开。

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV6, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use runode_paths::Dirs;
use runode_protocol::remote::{Bytes, ChannelRefusal, DeviceId, bonjour_txt, encode_base64url};
use rustls::{ServerConfig, crypto::ring::default_provider, version::TLS13};

use crate::{
    Connect, UnixStream, addrs, bonjour, devices,
    files::{no_home, write_json},
    gate, identity,
    limit::{RateLimiter, Source},
    pairing::Desk,
    poll,
    status::{ListenerStatus, lock_listener},
    tunnel::{Tunnel, TunnelPorts},
};

/// 还没过门禁的连接最多这么多，再来的直接关掉。
const MAX_GATING: usize = 32;
/// 同一个来源（`Source`）还没过门禁的连接最多这么多，一个来源占不满 `MAX_GATING`。
pub(crate) const MAX_GATING_PER_SOURCE: usize = 4;
/// 同一组来源（`Source::group`：同一个 IPv6 /64 前缀里的地址，或者所有经隧道来的）合起来还没过门禁的
/// 连接最多这么多：换着地址连的也占不满 `MAX_GATING`，但比单个来源宽，局域网里共用一段 /64 的设备
/// 不会互相挤掉。
///
/// 局域网里一台主机有好几段前缀（链路本地、全局、IPv4）时仍能凑满 `MAX_GATING`，所以过过门禁的来源
/// （`RateLimiter::trusted`）这两个名额都不看，只受 `MAX_GATING_PER_SOURCE` 和 `MAX_CONNECTIONS` 管：
/// 连过的手机不会被别人占满的门禁挡在外面。
pub(crate) const MAX_GATING_PER_GROUP: usize = 16;
/// 连接（含已经接到宿主上的）最多这么多。
pub(crate) const MAX_CONNECTIONS: usize = 64;
/// 同一台设备最多同时连着这么多条终端、远程桌面、识别、收图片视频和项目的连接；过了门禁、还没发第一帧的另算，也是这么多。
const MAX_PER_DEVICE: usize = 8;
/// 同一台桌面设备最多同时连着这么多条端口转发的连接。
const MAX_FORWARDS_PER_DEVICE: usize = 32;
/// 隔多久看一次设备表，撤销了的设备在这么久之内断开。
const REVOKE_CHECK: Duration = Duration::from_secs(1);
/// 接受连接出错（比如文件描述符用完了）后等一会儿再接，免得空转。
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
/// 一个监听一轮最多接这么多条就回到 `accept_loop`：连接源源不断涌来时 backlog 一直不空，不封顶的话
/// 接连接的线程回不去，撤销了的设备断不开，`Listener` 丢掉时也停不下来。
const ACCEPT_BATCH: usize = 64;

/// 在哪些地址上听。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bind {
    /// 所有网卡：IPv4 的 `0.0.0.0` 和 IPv6 的 `::`（只收 IPv6，IPv4 由前一个收）。
    All,
    /// 只听这一个地址；这台电脑没有这个地址时开不了。
    Addr(IpAddr),
    /// 只听 `127.0.0.1`，测试用。
    Loopback,
}

/// 桌面设备要读写项目（`ChannelHello::ProjectHello`）时要一条到项目服务的新连接，参数是对面的构建。
/// 开不了时交回回给对面的原因：构建不同是 `ChannelRefusal::BuildMismatch`。
pub type ConnectProject = Arc<dyn Fn(&str) -> Result<UnixStream, ChannelRefusal> + Send + Sync>;

/// 怎么开监听。
#[derive(Clone)]
pub struct Options {
    /// 证书、设备表这些文件放在哪。
    pub dirs: Dirs,
    /// 端口；0 时由系统挑一个（只用于 `Bind::Loopback`）。
    pub port: u16,
    pub bind: Bind,
    /// 给手机看的主机名；`None` 时用电脑名。
    pub host_name: Option<String>,
    /// 用 Bonjour 公布。
    pub advertise: bool,
    /// 另开 iroh 端点，手机不在同一个网络时也连得上。它转给本机回环地址上的监听，
    /// 所以只和 `Bind::All`、`Bind::Loopback` 一起开，配 `Bind::Addr` 时不开。
    pub tunnel: bool,
    /// 门禁过了以后要一条到宿主的新连接。
    pub connect: Connect,
    /// 门禁过了、手机要远程桌面（第一帧是 `ScreenClientMsg::ScreenHello`）时要一条到采集进程的
    /// 新连接。
    pub connect_screen: Connect,
    /// 门禁过了、手机要电脑识别录音（第一帧是 `SpeechClientMsg::SpeechHello`）时要一条到识别的
    /// 新连接。
    pub connect_speech: Connect,
    /// 门禁过了、手机要把图片、视频交给电脑（第一帧是 `MediaClientMsg::MediaHello`）时要一条到收文件的
    /// 新连接。
    pub connect_media: Connect,
    /// 门禁过了、手机要管理电脑上的文件（第一帧是 `FilesClientMsg::FilesHello`）时要一条到文件服务的新连接。
    pub connect_files: Connect,
    /// 桌面设备要读写项目时用；为 `None` 时回 `ChannelRefusal::Unavailable`。
    pub connect_project: Option<ConnectProject>,
}

/// 开着的监听，丢掉时停下。
pub struct Listener {
    shared: Arc<Shared>,
    port: u16,
    addrs: Vec<SocketAddr>,
    wake: poll::WakeTx,
    thread: Option<JoinHandle<()>>,
    _bonjour: Option<bonjour::Registration>,
    _tunnel: Option<Tunnel>,
    /// 一直拿着，丢掉时放开。
    _lock: File,
}

/// 接连接的线程和各条连接的线程共用的。
pub(crate) struct Shared {
    pub(crate) dirs: Dirs,
    pub(crate) host_name: String,
    /// 跨网络连接的地址，`RemoteChallenge` 里带给手机。
    pub(crate) node: Option<String>,
    /// 开监听时写进状态文件的，设备连上、断开时填上 `connected` 重写。
    status: ListenerStatus,
    pub(crate) tls: Arc<ServerConfig>,
    pub(crate) connect: Connect,
    pub(crate) connect_screen: Connect,
    pub(crate) connect_speech: Connect,
    pub(crate) connect_media: Connect,
    pub(crate) connect_files: Connect,
    pub(crate) connect_project: Option<ConnectProject>,
    /// 要停了：门禁阶段的连接回 `RejectReason::Disabled`。
    pub(crate) stopping: AtomicBool,
    connections: Mutex<HashMap<u64, Live>>,
    next_id: AtomicU64,
    limiter: Arc<Mutex<RateLimiter>>,
    desk: Mutex<Desk>,
    /// 经隧道转来的连接是哪个 iroh 对端的，接连接时按对方地址取。
    tunnel_ports: Arc<TunnelPorts>,
}

/// 一条连着的连接。
struct Live {
    /// 手机的连接，断开它时 `shutdown`，那条连接的线程随之醒来结束。
    tcp: TcpStream,
    /// 过了门禁的设备；还在门禁阶段时为 `None`。
    device: Option<DeviceId>,
    /// 第一帧定下的这条连接算哪一类；还没读到第一帧时为 `None`。
    lane: Option<Lane>,
    /// 从哪儿来。
    source: Source,
    cut: Arc<AtomicBool>,
}

/// 设备 `device` 的 `lane` 这一类连接（`None` 是还没发第一帧的）超过 `limit` 条时断开最早的。
fn crowd_out(connections: &HashMap<u64, Live>, device: DeviceId, lane: Option<Lane>, limit: usize) {
    let mut same: Vec<u64> = connections
        .iter()
        .filter(|(_, live)| live.device == Some(device) && live.lane == lane)
        .map(|(&id, _)| id)
        .collect();
    same.sort_unstable();
    let excess = same.len().saturating_sub(limit);
    for old in &same[..excess] {
        if let Some(live) = connections.get(old) {
            tracing::info!("remote device {device} has too many connections, closing an old one");
            cut(live);
        }
    }
}

/// 过了门禁的连接按第一帧分的类，同一台设备的连接只和同一类的挤名额。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Lane {
    /// 终端、远程桌面、识别、收图片视频和项目的连接。
    Session,
    /// 桌面设备的端口转发：浏览器对一个端口就会并发开好几条。
    Forward,
}

impl Shared {
    pub(crate) fn limiter(&self) -> MutexGuard<'_, RateLimiter> {
        self.limiter.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn connections(&self) -> MutexGuard<'_, HashMap<u64, Live>> {
        self.connections.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 连接 `id` 过了门禁，是设备 `device`：之后撤销这台设备时断开它。同一台设备过了门禁、还没发第一帧的连接
    /// 超过 `MAX_PER_DEVICE` 条时断开最早的，反复连上不发第一帧的占不满 `MAX_CONNECTIONS`。
    pub(crate) fn attach_device(&self, id: u64, device: DeviceId) {
        let mut connections = self.connections();
        if let Some(live) = connections.get_mut(&id) {
            live.device = Some(device);
        }
        self.publish(&connections);
        crowd_out(&connections, device, None, MAX_PER_DEVICE);
    }

    /// 设备 `device` 的连接 `id` 读到了第一帧，算 `lane` 这一类。
    ///
    /// 同一台设备同一类的连接超过上限（`MAX_PER_DEVICE`、`MAX_FORWARDS_PER_DEVICE`）时断开这一类里最早的：
    /// 手机反复重连、旧连接又还没被 keepalive 发现断了时（`gate::keep_alive`），不让它们攒到 `MAX_CONNECTIONS`
    /// 把别的连接挡在外面；端口转发开得再多，也挤不掉终端和项目的连接。
    pub(crate) fn settle(&self, id: u64, device: DeviceId, lane: Lane) {
        let mut connections = self.connections();
        if let Some(live) = connections.get_mut(&id) {
            live.lane = Some(lane);
        }
        let limit = match lane {
            Lane::Session => MAX_PER_DEVICE,
            Lane::Forward => MAX_FORWARDS_PER_DEVICE,
        };
        crowd_out(&connections, device, Some(lane), limit);
    }

    /// 连接 `id` 结束了。过了门禁的连接结束时重写状态文件。
    fn remove(&self, id: u64) {
        let mut connections = self.connections();
        if connections.remove(&id).is_some_and(|live| live.device.is_some()) {
            self.publish(&connections);
        }
    }

    /// 把正连着的设备写进状态文件。写不了只记日志。已经停了的不写：
    /// 它的连接线程晚收尾时会把删掉的、或者重开的监听写好的状态文件换回旧的。
    fn publish(&self, connections: &HashMap<u64, Live>) {
        if self.stopping.load(Ordering::Relaxed) {
            return;
        }
        let mut live: Vec<(u64, DeviceId)> =
            connections.iter().filter_map(|(&id, live)| Some((id, live.device?))).collect();
        live.sort_unstable_by_key(|&(id, _)| id);
        let mut connected = Vec::new();
        for (_, device) in live {
            if !connected.contains(&device) {
                connected.push(device);
            }
        }
        let status = ListenerStatus { connected, ..self.status.clone() };
        let written =
            self.dirs.remote_access_status_file().ok_or_else(no_home).and_then(|path| write_json(&path, &status));
        if let Err(err) = written {
            tracing::warn!("cannot update the remote access status: {err}");
        }
    }

    /// 断开设备不在 `known` 里的连接（门禁阶段的不管）。
    fn cut_revoked(&self, known: &HashSet<DeviceId>) {
        for live in self.connections().values() {
            if let Some(device) = live.device
                && !known.contains(&device)
            {
                tracing::info!("remote device {device} was revoked, disconnecting it");
                cut(live);
            }
        }
    }
}

fn cut(live: &Live) {
    live.cut.store(true, Ordering::Relaxed);
    let _ = live.tcp.shutdown(Shutdown::Both);
}

impl Listener {
    /// 开监听。另一个进程已经开着（锁在它手里）、端口被占时返回错误，调用方隔一会儿再试。
    pub fn start(options: Options) -> io::Result<Self> {
        let Options {
            dirs,
            port,
            bind,
            host_name,
            advertise,
            tunnel,
            connect,
            connect_screen,
            connect_speech,
            connect_media,
            connect_files,
            connect_project,
        } = options;
        let lock = lock_listener(&dirs)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::AddrInUse, "another runode process is serving remote access")
        })?;
        let identity = identity::load_or_create(&dirs)?;
        let fingerprint = identity.fingerprint;
        let tls = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&TLS13])
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(vec![identity.cert], identity.key)
            .map_err(io::Error::other)?;
        let listeners = open(bind, port)?;
        let addrs: Vec<SocketAddr> = listeners.iter().map(TcpListener::local_addr).collect::<io::Result<_>>()?;
        let port = addrs.first().map_or(port, SocketAddr::port);
        let host_name = host_name.unwrap_or_else(addrs::host_name);
        let fp = encode_base64url(&fingerprint);
        let limiter = Arc::new(Mutex::new(remembered_limiter(&dirs)));
        let bound = match bind {
            Bind::Addr(addr) => Some(addr),
            Bind::All | Bind::Loopback => None,
        };
        let tunnel = tunnel && bound.is_none();
        let tunnel_ports = Arc::<TunnelPorts>::default();
        let tunnel = tunnel
            .then(|| Tunnel::start(&dirs, port, tunnel_ports.clone(), limiter.clone()))
            .transpose()
            .unwrap_or_else(|err| {
                tracing::warn!("remote access stays on this network only: {err}");
                None
            });
        let node = tunnel.as_ref().map(|tunnel| tunnel.node().to_owned());
        let status = ListenerStatus {
            port,
            fingerprint: Bytes(fingerprint.to_vec()),
            host_name: host_name.clone(),
            connected: Vec::new(),
            node: node.clone(),
            bound,
        };
        write_json(&dirs.remote_access_status_file().ok_or_else(no_home)?, &status)?;
        let shared = Arc::new(Shared {
            dirs,
            host_name: host_name.clone(),
            node,
            status,
            tls: Arc::new(tls),
            connect,
            connect_screen,
            connect_speech,
            connect_media,
            connect_files,
            connect_project,
            stopping: AtomicBool::new(false),
            connections: Mutex::default(),
            next_id: AtomicU64::new(1),
            limiter,
            desk: Mutex::default(),
            tunnel_ports,
        });
        let (wake_rx, wake) = poll::waker()?;
        let thread_shared = shared.clone();
        let thread = thread::Builder::new()
            .name("remote-listener".into())
            .spawn(move || accept_loop(&thread_shared, &listeners, &wake_rx))?;
        let bonjour = if advertise {
            let txt = bonjour_txt(&fingerprint);
            let txt: Vec<(&str, &str)> = txt.iter().map(|(key, value)| (*key, value.as_str())).collect();
            match bonjour::register(&host_name, port, &txt, bound) {
                Ok(registration) => Some(registration),
                Err(err) => {
                    tracing::warn!("cannot advertise remote access over Bonjour: {err}");
                    None
                }
            }
        } else {
            None
        };
        tracing::info!("remote access listening on {addrs:?} as {host_name:?}, certificate {fp}");
        Ok(Self { shared, port, addrs, wake, thread: Some(thread), _bonjour: bonjour, _tunnel: tunnel, _lock: lock })
    }

    /// 实际在听的端口：`Options::port` 是 0 时是系统分配的那个。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 实际在听的地址。
    pub fn local_addrs(&self) -> &[SocketAddr] {
        &self.addrs
    }
}

#[cfg(test)]
impl Listener {
    /// 经隧道转来的连接的登记表，测试里把只走本机的隧道接上来。
    pub(crate) fn tunnel_ports(&self) -> Arc<TunnelPorts> {
        self.shared.tunnel_ports.clone()
    }

    /// 门禁的限速，测试里交给只走本机的隧道。
    pub(crate) fn rate_limiter(&self) -> Arc<Mutex<RateLimiter>> {
        self.shared.limiter.clone()
    }

    /// 还在门禁阶段的连接各从哪儿来。
    pub(crate) fn gating_sources(&self) -> Vec<Source> {
        self.shared.connections().values().filter(|live| live.device.is_none()).map(|live| live.source).collect()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Relaxed);
        poll::wake(&self.wake);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("the remote access listener thread panicked");
        }
        for live in self.shared.connections().values() {
            cut(live);
        }
        if let Some(path) = self.shared.dirs.remote_access_status_file() {
            let _ = std::fs::remove_file(path);
        }
        tracing::info!("remote access stopped");
    }
}

/// 按 `bind` 开 TCP 监听。`Bind::All` 时 IPv6 开不了（系统没开 IPv6）只记日志，端口被占照样报错。
fn open(bind: Bind, port: u16) -> io::Result<Vec<TcpListener>> {
    let listeners = match bind {
        Bind::Loopback => vec![TcpListener::bind((Ipv4Addr::LOCALHOST, port))?],
        Bind::Addr(addr) => vec![TcpListener::bind((addr, port))?],
        Bind::All => {
            let mut listeners = vec![TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))?];
            match listen_v6_only(port) {
                Ok(listener) => listeners.push(listener),
                Err(err) if err.raw_os_error() == Some(NO_IPV6) => {
                    tracing::info!("no IPv6, remote access listens on IPv4 only");
                }
                Err(err) => return Err(err),
            }
            listeners
        }
    };
    for listener in &listeners {
        listener.set_nonblocking(true)?;
    }
    Ok(listeners)
}

/// 系统没开 IPv6 时建 IPv6 socket 报的错。
#[cfg(unix)]
const NO_IPV6: i32 = libc::EAFNOSUPPORT;
#[cfg(windows)]
const NO_IPV6: i32 = windows_sys::Win32::Networking::WinSock::WSAEAFNOSUPPORT;

/// 在 `[::]:port` 上开只收 IPv6 的监听（`IPV6_V6ONLY`）：macOS 默认 IPv6 的监听也收 IPv4，会和
/// `0.0.0.0` 上的那个撞端口。标准库开监听时没法在绑定前设这个选项，所以自己建 socket。socket2 建的
/// socket 和标准库的一样不让子进程继承（宿主拉起的 git 之类），不然监听关了端口还被它们占着。
fn listen_v6_only(port: u16) -> io::Result<TcpListener> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, None)?;
    socket.set_only_v6(true)?;
    // 和标准库开 IPv4 监听时一样，旧连接还在 TIME_WAIT 时也能重新绑定。Windows 上这个选项的意思是
    // 能抢别人占着的端口，标准库也不设。
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0).into())?;
    socket.listen(128)?;
    Ok(socket.into())
}

/// 接连接的线程：`poll` 唤醒端口和各个监听，有连接就接下来起线程服务；每隔 `REVOKE_CHECK` 看一眼
/// 设备表，断开撤销了的设备。唤醒端口有动静（`Listener` 丢掉了）时结束。
fn accept_loop(shared: &Arc<Shared>, listeners: &[TcpListener], wake: &poll::WakeRx) {
    let mut seen_devices = None;
    let mut table_failing = false;
    let mut crowded = false;
    let mut checked_at = Instant::now();
    loop {
        let mut fds: Vec<poll::Entry> = std::iter::once(poll::entry(wake, poll::IN))
            .chain(listeners.iter().map(|listener| poll::entry(listener, poll::IN)))
            .collect();
        if let Err(err) = poll::wait(&mut fds, REVOKE_CHECK) {
            if err.kind() != io::ErrorKind::Interrupted {
                tracing::warn!("failed to wait for remote connections: {err}");
                thread::sleep(ACCEPT_BACKOFF);
            }
            continue;
        }
        if fds[0].revents != 0 || shared.stopping.load(Ordering::Relaxed) {
            return;
        }
        for (listener, fd) in listeners.iter().zip(&fds[1..]) {
            if fd.revents != 0 {
                accept_ready(shared, listener, &mut crowded);
            }
        }
        if checked_at.elapsed() >= REVOKE_CHECK {
            checked_at = Instant::now();
            check_revoked(shared, &mut seen_devices, &mut table_failing);
        }
    }
}

/// 设备表变了（或者第一次看）时读一遍，断开撤销了的设备连着的连接，它们来过的来源也不再算过过
/// 门禁。读不了时不断开谁，下一轮照样重读，一时读失败时刚好撤销的设备也不会漏掉；`failing` 记着
/// 在读不了，警告只记第一次。
fn check_revoked(shared: &Shared, seen: &mut Option<Option<(SystemTime, u64)>>, failing: &mut bool) {
    let stamp = devices::stamp(&shared.dirs);
    if seen.as_ref() == Some(&stamp) {
        return;
    }
    match devices::list_devices(&shared.dirs) {
        Ok(list) => {
            *seen = Some(stamp);
            *failing = false;
            let known: HashSet<DeviceId> = list.iter().map(|device| device.device_id).collect();
            shared.cut_revoked(&known);
            shared.limiter().revoke(&known);
        }
        Err(err) => {
            if *failing {
                tracing::debug!("still cannot read the paired device table: {err}");
            } else {
                tracing::warn!("cannot read the paired device table: {err}");
            }
            *failing = true;
        }
    }
}

/// 把 `listener` 的 backlog 里排着的连接接下来（最多 `ACCEPT_BATCH` 条），各起一个线程服务。
/// `crowded` 记着名额是不是满着。
fn accept_ready(shared: &Arc<Shared>, listener: &TcpListener, crowded: &mut bool) {
    for _ in 0..ACCEPT_BATCH {
        if shared.stopping.load(Ordering::Relaxed) {
            return;
        }
        let (tcp, peer) = match listener.accept() {
            Ok(accepted) => accepted,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                tracing::warn!("failed to accept a remote connection: {err}");
                thread::sleep(ACCEPT_BACKOFF);
                return;
            }
        };
        let source = shared.tunnel_ports.take(peer).map_or_else(|| Source::from(peer.ip()), Source::Tunnel);
        // 被限速的来源不握手、不占线程，直接关掉。
        if shared.limiter().limited(source, Instant::now()) {
            tracing::debug!("dropping a remote connection from rate limited {source}");
            continue;
        }
        if let Err(err) = tcp.set_nonblocking(false) {
            tracing::warn!("failed to set up a remote connection: {err}");
            continue;
        }
        // 名额满着时只在刚满那次记警告，之后记调试日志，免得有人反复建连接把日志刷满。
        let Some((id, cut)) = register(shared, &tcp, source) else {
            if *crowded {
                tracing::debug!("still too many remote connections, dropping one from {source}");
            } else {
                tracing::warn!("too many remote connections, dropping one from {source}");
            }
            *crowded = true;
            continue;
        };
        *crowded = false;
        let thread_shared = shared.clone();
        let spawned = thread::Builder::new().name("remote-connection".into()).spawn(move || {
            gate::serve(&thread_shared, id, &tcp, source, &cut);
            thread_shared.remove(id);
        });
        if let Err(err) = spawned {
            tracing::warn!("failed to start a remote connection thread: {err}");
            shared.remove(id);
        }
    }
}

/// 门禁的限速，先记上设备表里各台设备上次登录的来源（`devices::remembered`）：不然监听一重开（重启、
/// 交接宿主、改名字），别人先占满门禁的名额，连过的手机就过不了门禁，也就再也成不了
/// `RateLimiter::trusted`。表里记着的回环地址先删掉，不凭它信任谁。
fn remembered_limiter(dirs: &Dirs) -> RateLimiter {
    if let Err(err) = devices::forget_loopback(dirs) {
        tracing::warn!("cannot drop loopback addresses from the paired device table: {err}");
    }
    let mut limiter = RateLimiter::default();
    match devices::remembered(dirs) {
        Ok(sources) => {
            let now = Instant::now();
            for (device, source) in sources {
                limiter.succeeded(source, device, now);
            }
        }
        Err(err) => tracing::warn!("cannot read where paired devices last connected from: {err}"),
    }
    limiter
}

/// 登记一条从 `source` 来的新连接，返回它的编号和断开它的开关；连接太多时返回 `None`。
fn register(shared: &Shared, tcp: &TcpStream, source: Source) -> Option<(u64, Arc<AtomicBool>)> {
    let trusted = shared.limiter().trusted(source);
    let mut connections = shared.connections();
    if !room_for(&connections, source, trusted) {
        return None;
    }
    let tcp = tcp.try_clone().ok()?;
    let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
    let cut = Arc::new(AtomicBool::new(false));
    connections.insert(id, Live { tcp, device: None, lane: None, source, cut: cut.clone() });
    Some((id, cut))
}

/// 已经有 `connections` 时还能不能再收一条从 `source` 来的连接。`trusted` 是 `source` 过过门禁：
/// 过过的不受 `MAX_GATING` 和 `MAX_GATING_PER_GROUP` 管。
fn room_for(connections: &HashMap<u64, Live>, source: Source, trusted: bool) -> bool {
    let group = source.group();
    let gating = || connections.values().filter(|live| live.device.is_none());
    let crowded = gating().count() >= MAX_GATING
        || gating().filter(|live| live.source.group() == group).count() >= MAX_GATING_PER_GROUP;
    (trusted || !crowded)
        && gating().filter(|live| live.source == source).count() < MAX_GATING_PER_SOURCE
        && connections.len() < MAX_CONNECTIONS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一条还在门禁阶段、从 `source` 来的连接。
    fn gating(tcp: &TcpStream, source: Source) -> Live {
        Live { tcp: tcp.try_clone().unwrap(), device: None, lane: None, source, cut: Arc::default() }
    }

    fn some_tcp() -> TcpStream {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        TcpStream::connect(server.local_addr().unwrap()).unwrap()
    }

    fn tunnel(n: u8) -> Source {
        Source::Tunnel(iroh::SecretKey::from_bytes(&[n; 32]).public())
    }

    #[test]
    fn rotating_addresses_cannot_shut_out_an_address_that_got_in_before() {
        let tcp = some_tcp();
        // 同一台主机换着几段前缀里的地址占满门禁的名额。
        let mut connections = HashMap::new();
        for i in 0..MAX_GATING {
            let ip = if i % 2 == 0 { format!("2001:db8::{i:x}") } else { format!("fe80::{i:x}") };
            connections.insert(i as u64, gating(&tcp, ip.parse::<IpAddr>().unwrap().into()));
        }
        let phone = Source::from("2001:db8::abcd".parse::<IpAddr>().unwrap());
        assert!(!room_for(&connections, phone, false));
        assert!(room_for(&connections, phone, true));
        // 单个地址的名额照样管。
        for i in 0..MAX_GATING_PER_SOURCE {
            connections.insert(1000 + i as u64, gating(&tcp, phone));
        }
        assert!(!room_for(&connections, phone, true));
    }

    #[test]
    fn one_tunnel_peer_cannot_take_another_ones_place() {
        let tcp = some_tcp();
        let mut connections = HashMap::new();
        for i in 0..MAX_GATING_PER_SOURCE {
            connections.insert(i as u64, gating(&tcp, tunnel(1)));
        }
        assert!(!room_for(&connections, tunnel(1), false));
        assert!(room_for(&connections, tunnel(2), false));
    }

    #[test]
    fn rotating_tunnel_peers_share_one_group() {
        let tcp = some_tcp();
        let mut connections = HashMap::new();
        for n in 0..u8::try_from(MAX_GATING_PER_GROUP).unwrap() {
            connections.insert(u64::from(n), gating(&tcp, tunnel(n)));
        }
        let newcomer = tunnel(200);
        assert!(!room_for(&connections, newcomer, false));
        // 过过门禁的隧道来源和局域网里的地址不受隧道这一组的名额管。
        assert!(room_for(&connections, newcomer, true));
        assert!(room_for(&connections, Source::from(IpAddr::from([192, 0, 2, 1])), false));
    }

    fn paired(dirs: &Dirs, n: u8) -> DeviceId {
        let id = DeviceId([n; 16]);
        let device = devices::Device {
            device_id: id,
            name: format!("phone {n}"),
            kind: runode_protocol::remote::DeviceKind::Mobile,
            public_key: Bytes(vec![4; 65]),
            paired_at: 0,
            last_seen: 0,
        };
        devices::add(dirs, device).unwrap();
        id
    }

    /// 监听重开时，设备表里记着的上次登录的地址和隧道公钥一开始就算过过门禁；设备撤销后不再算。
    #[test]
    fn a_new_listener_trusts_where_devices_last_connected_from() {
        let root = std::env::temp_dir().join(format!("rra-remembered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dirs = Dirs::from_vars(|_| Some(root.clone().into()));
        let id = paired(&dirs, 7);
        let other = paired(&dirs, 8);
        let phone = Source::from("2001:db8::abcd".parse::<IpAddr>().unwrap());
        assert!(!remembered_limiter(&dirs).trusted(phone));
        devices::touch(&dirs, id, 1, phone).unwrap();
        devices::touch(&dirs, id, 2, tunnel(1)).unwrap();
        devices::touch(&dirs, other, 2, tunnel(2)).unwrap();
        let mut limiter = remembered_limiter(&dirs);
        assert!(limiter.trusted(phone));
        assert!(limiter.trusted(tunnel(1)));
        assert!(limiter.trusted(tunnel(2)));
        assert!(!limiter.trusted("2001:db8::abce".parse::<IpAddr>().unwrap().into()));
        assert!(!limiter.trusted(tunnel(3)));

        assert!(devices::revoke_device(&dirs, id).unwrap());
        let known: HashSet<DeviceId> =
            devices::list_devices(&dirs).unwrap().iter().map(|device| device.device_id).collect();
        limiter.revoke(&known);
        assert!(!limiter.trusted(phone));
        assert!(!limiter.trusted(tunnel(1)));
        assert!(limiter.trusted(tunnel(2)));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 设备表里记着的回环地址（本机转进来的连接）不算过过门禁，监听开起来时从表里删掉。
    #[test]
    fn a_new_listener_forgets_loopback_addresses() {
        let root = std::env::temp_dir().join(format!("rra-forget-loopback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dirs = Dirs::from_vars(|_| Some(root.clone().into()));
        let id = paired(&dirs, 7);
        let file = dirs.remote_access_devices_file().unwrap();
        let mut table: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        table["seen_from"] = serde_json::json!([
            { "device_id": id, "ip": "127.0.0.1" },
            { "device_id": id, "ip": "::ffff:127.0.0.1" },
            { "device_id": id, "ip": "192.0.2.1" },
        ]);
        std::fs::write(&file, table.to_string()).unwrap();

        let limiter = remembered_limiter(&dirs);
        assert!(!limiter.trusted(Source::from(IpAddr::from([127, 0, 0, 1]))));
        assert!(limiter.trusted(Source::from(IpAddr::from([192, 0, 2, 1]))));
        let table: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(table["seen_from"], serde_json::json!([{ "device_id": id, "ip": "192.0.2.1" }]));
        let _ = std::fs::remove_dir_all(&root);
    }
}
