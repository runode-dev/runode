//! 一条远程连接从头到尾：TLS 握手、门禁、按第一帧是终端的
//! `Hello`、`ScreenHello`、`SpeechHello`、`MediaHello`、`FilesHello` 还是桌面设备的 `ChannelHello` 接到宿主、
//! 远程桌面的采集进程、识别、收图片视频的地方、文件服务、项目服务或者本机的端口上搬字节（`bridge`）。门禁阶段的读写都按同一个截止时刻（`GATE_TIMEOUT`）设超时，
//! 对面一个字节一个字节地慢慢发也拖不过它。

use std::{
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use runode_protocol::{
    ClientKind, ClientMsg, Frame, FrameKind,
    media::MediaClientMsg,
    remote::{
        Bytes, ChannelHello, ChannelRefusal, ChannelReply, DeviceId, DeviceKind, EXPORTER_LABEL, EXPORTER_LEN,
        GATE_TIMEOUT, GATE_VERSION, GateClientMsg, GateHostMsg, NONCE_LEN, PUBLIC_KEY_LEN, Purpose, RejectReason,
        SECRET_LEN, read_gate_frame, signed_bytes,
    },
    remote_files::FilesClientMsg,
    screen::ScreenClientMsg,
    speech::SpeechClientMsg,
    write_frame,
};
use rustls::{ServerConnection, StreamOwned};
use serde::Serialize;

use crate::{
    Connect,
    bridge::{Relay, Upstream, bridge, push::PushRequests, unpair::UnpairRequests},
    devices::{self, Device},
    files::random,
    limit::Source,
    listener::{Lane, Shared},
    now_unix,
};

/// 拒绝以后最多等这么久让对面读完回话、自己关连接，免得先关的这边把没读的回话冲掉。
const LINGER: Duration = Duration::from_secs(1);
/// 登录时设备表里的 `last_seen` 比这旧才改写，免得手机频繁重连时一直写文件。
const SEEN_GRANULARITY: u64 = 60;
/// 设备名最多留这么多个字符。
const MAX_DEVICE_NAME: usize = 64;

/// 服务手机连来的 `tcp`（从 `peer` 来）：过了门禁就一直搬到有一边断开，没过就回话后断开。`cut`
/// 被置上时（撤销、关掉远程访问）尽快结束。返回前关掉连接。
pub(crate) fn serve(shared: &Shared, id: u64, tcp: &TcpStream, peer: Source, cut: &AtomicBool) {
    if let Err(err) = run(shared, id, tcp, peer, cut) {
        tracing::debug!("remote connection from {peer} ended: {err}");
    }
    let _ = tcp.shutdown(Shutdown::Both);
}

fn run(shared: &Shared, id: u64, tcp: &TcpStream, peer: Source, cut: &AtomicBool) -> io::Result<()> {
    let _ = tcp.set_nodelay(true);
    if let Err(err) = keep_alive(tcp) {
        tracing::warn!("cannot turn on keepalive for a remote connection: {err}");
    }
    let conn = ServerConnection::new(shared.tls.clone()).map_err(io::Error::other)?;
    let mut tls = StreamOwned::new(conn, Deadline { tcp: tcp.try_clone()?, until: Instant::now() + GATE_TIMEOUT });
    // 握手没完成、超时、门禁消息读不出不算失败：谁都能替同一网段的别人只开 TCP 再关、攒满额度。
    // 占着门禁慢慢拖的由 `GATE_TIMEOUT` 和监听方的名额挡。
    let (nonce, exporter, message) = challenge(shared, &mut tls)?;
    let verdict = if shared.stopping.load(Ordering::Relaxed) || cut.load(Ordering::Relaxed) {
        Err(RejectReason::Disabled)
    } else if shared.limiter().limited(peer, Instant::now()) {
        Err(RejectReason::RateLimited)
    } else {
        match message {
            GateClientMsg::RemoteAuth { device_id, signature } => {
                auth(shared, device_id, &signature, &signed_bytes(&nonce, &exporter, Purpose::Auth), peer)
            }
            GateClientMsg::RemotePair { secret, device_name, public_key, signature, device_kind } => {
                let signed = signed_bytes(&nonce, &exporter, Purpose::Pair);
                let device = Claimed { name: &device_name, kind: device_kind, public_key };
                pair(shared, &secret, device, &signature, &signed, peer)
            }
            // `challenge` 已经拒掉了。
            GateClientMsg::Unknown => return Err(io::Error::other("an unknown gate message")),
        }
    };
    let device_id = match verdict {
        Ok(device_id) => {
            shared.limiter().succeeded(peer, device_id, Instant::now());
            device_id
        }
        Err(reason) => {
            // 只有硬试签名、口令的算失败；设备没登记（撤销后手机自动重试）不算，不然撤销后马上重新
            // 配对也会被挡住。
            if matches!(reason, RejectReason::BadSignature | RejectReason::PairingInvalid) {
                shared.limiter().failed(peer, Instant::now());
            }
            tracing::info!("refused a remote connection from {peer}: {reason:?}");
            return reject(&mut tls, tcp, reason);
        }
    };
    // 先登记再回话：从这里起撤销这台设备会断开这条连接。登记之前刚好撤销的，撤销的检查可能已经
    // 看过了这条连接，这里再看一眼设备表，种类也从这里读。
    shared.attach_device(id, device_id);
    let kind = match devices::find(&shared.dirs, device_id) {
        Ok(Some(device)) => device.kind,
        Ok(None) => return reject(&mut tls, tcp, RejectReason::UnknownDevice),
        Err(err) => {
            tracing::warn!("cannot read the paired device table: {err}");
            return reject(&mut tls, tcp, RejectReason::Disabled);
        }
    };
    send(&mut tls, &GateHostMsg::RemoteAccepted { device_id })?;
    tracing::info!("remote device {device_id} connected from {peer}");
    tls.sock.until = Instant::now() + GATE_TIMEOUT;
    let hello = read_gate_frame(&mut tls)
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "closed before hello"))?;
    // 第一帧定下这条连接接到哪里：终端的宿主、远程桌面的采集进程、识别、收图片视频的地方、文件服务，或者桌面设备的
    // 专用连接。
    let first = first(&hello, kind);
    let lane = match &first {
        Some(First::Channel(ChannelHello::ForwardHello { .. })) => Lane::Forward,
        _ => Lane::Session,
    };
    let (host, relay) = match first {
        Some(First::Terminal) => (forward_hello(&shared.connect, &hello)?, Relay::Terminal(kind)),
        Some(First::Screen) => (forward_hello(&shared.connect_screen, &hello)?, Relay::Frames),
        Some(First::Speech) => (forward_hello(&shared.connect_speech, &hello)?, Relay::Frames),
        Some(First::Media) => (forward_hello(&shared.connect_media, &hello)?, Relay::Frames),
        Some(First::Files) => (forward_hello(&shared.connect_files, &hello)?, Relay::Frames),
        Some(First::Channel(channel)) => match open_channel(shared, kind, channel) {
            Ok(host) => {
                send(&mut tls, &ChannelReply::ChannelReady)?;
                (host, Relay::Raw)
            }
            Err(reason) => {
                tracing::info!("refused a channel to remote device {device_id}: {reason:?}");
                return say_and_close(&mut tls, tcp, &ChannelReply::ChannelRefused { reason });
            }
        },
        None => {
            return Err(io::Error::other(format!("the first frame after the gate is not a hello a {kind:?} sends")));
        }
    };
    shared.settle(id, device_id, lane);
    let StreamOwned { mut conn, sock } = tls;
    drop(sock);
    tcp.set_read_timeout(None)?;
    tcp.set_write_timeout(None)?;
    let mut local = (
        PushRequests { dirs: &shared.dirs, device: device_id },
        UnpairRequests { dirs: &shared.dirs, device: device_id },
    );
    bridge(&mut conn, tcp, &host, cut, relay, &mut local);
    let _ = host.shutdown(Shutdown::Both);
    // 关了连接以后（Windows 上 `serve` 收尾时只关读的一边也一样）对面再发来什么，连接马上被重置，已经交给
    // 系统、手机还没读走的输出跟着丢掉：先只关写的一边，等手机读完、自己关了再收尾。
    if !cut.load(Ordering::Relaxed) && tcp.set_nonblocking(false).is_ok() {
        linger(tcp);
    }
    tracing::info!("remote device {device_id} disconnected");
    Ok(())
}

/// 门禁之后的第一帧要开哪种连接。
enum First {
    Terminal,
    Screen,
    Speech,
    Media,
    Files,
    Channel(ChannelHello),
}

/// `kind` 的设备发来的第一帧 `hello` 要开哪种连接；不是它能发的为 `None`。终端的 `Hello` 要和设备种类对得上。
/// 手机发的 `ChannelHello` 也认出来，由 `open_channel` 回 `ChannelRefusal::NotAllowed`。
fn first(hello: &Frame, kind: DeviceKind) -> Option<First> {
    if hello.kind != FrameKind::Control || hello.channel != 0 {
        return None;
    }
    let client = match kind {
        DeviceKind::Mobile => ClientKind::Mobile,
        DeviceKind::Desktop => ClientKind::Desktop,
    };
    if let Ok(ClientMsg::Hello { client: said, .. }) = hello.message::<ClientMsg>() {
        return (said == client).then_some(First::Terminal);
    }
    if let Ok(ScreenClientMsg::ScreenHello { .. }) = hello.message::<ScreenClientMsg>() {
        return Some(First::Screen);
    }
    if let Ok(SpeechClientMsg::SpeechHello { .. }) = hello.message::<SpeechClientMsg>() {
        return Some(First::Speech);
    }
    if let Ok(MediaClientMsg::MediaHello { .. }) = hello.message::<MediaClientMsg>() {
        return Some(First::Media);
    }
    if let Ok(FilesClientMsg::FilesHello { .. }) = hello.message::<FilesClientMsg>() {
        return Some(First::Files);
    }
    hello.message::<ChannelHello>().ok().map(First::Channel)
}

/// 经 `connect` 要一条新连接，把第一帧 `hello` 原样转过去。
fn forward_hello(connect: &Connect, hello: &Frame) -> io::Result<Upstream> {
    let host = connect()?;
    write_frame(&mut &host, hello.kind, hello.channel, &hello.payload).map_err(io::Error::other)?;
    Ok(Upstream::Unix(host))
}

/// 连本机回环端口最多等这么久。
const FORWARD_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// 给 `kind` 的设备开 `channel` 要的专用连接。
fn open_channel(shared: &Shared, kind: DeviceKind, channel: ChannelHello) -> Result<Upstream, ChannelRefusal> {
    if kind != DeviceKind::Desktop {
        return Err(ChannelRefusal::NotAllowed);
    }
    match channel {
        ChannelHello::ProjectHello { build } => match &shared.connect_project {
            Some(connect) => connect(&build).map(Upstream::Unix),
            None => Err(ChannelRefusal::Unavailable { message: "this runode cannot serve projects".into() }),
        },
        ChannelHello::ForwardHello { port } => forward(port).map(Upstream::Tcp),
    }
}

/// 连本机回环地址上的 `port`：先 IPv4，连不上再 IPv6，都不行时说最后一个原因。
fn forward(port: u16) -> Result<TcpStream, ChannelRefusal> {
    let mut last = None;
    for ip in [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)] {
        match TcpStream::connect_timeout(&SocketAddr::new(ip, port), FORWARD_CONNECT_TIMEOUT) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(err) => last = Some(err),
        }
    }
    let reason = last.map_or_else(String::new, |err| format!(": {err}"));
    Err(ChannelRefusal::Unavailable { message: format!("nothing is listening on port {port}{reason}") })
}

/// 握手、发 `RemoteChallenge`、读手机的门禁消息，返回 nonce、TLS exporter 和那条消息。
fn challenge(
    shared: &Shared,
    tls: &mut StreamOwned<ServerConnection, Deadline>,
) -> io::Result<([u8; NONCE_LEN], [u8; EXPORTER_LEN], GateClientMsg)> {
    while tls.conn.is_handshaking() {
        tls.conn.complete_io(&mut tls.sock)?;
    }
    let nonce = random::<NONCE_LEN>()?;
    let exporter =
        tls.conn.export_keying_material([0u8; EXPORTER_LEN], EXPORTER_LABEL, None).map_err(io::Error::other)?;
    send(
        tls,
        &GateHostMsg::RemoteChallenge {
            version: GATE_VERSION,
            nonce: Bytes(nonce.to_vec()),
            host_name: shared.host_name.clone(),
            node: shared.node.clone(),
        },
    )?;
    match read_control(tls)? {
        GateClientMsg::Unknown => Err(io::Error::other("an unknown gate message")),
        message => Ok((nonce, exporter, message)),
    }
}

/// 已经配对过的设备登录：设备表里有它、签名用它的公钥验得过。
fn auth(
    shared: &Shared,
    id: DeviceId,
    signature: &Bytes,
    signed: &[u8],
    peer: Source,
) -> Result<DeviceId, RejectReason> {
    let (device, last) = match devices::find_with_address(&shared.dirs, id) {
        Ok(Some(found)) => found,
        Ok(None) => return Err(RejectReason::UnknownDevice),
        Err(err) => {
            tracing::warn!("cannot read the paired device table: {err}");
            // 是这边读不了设备表，不是设备被撤销了：回 `UnknownDevice` 手机会删掉还有效的配对。
            return Err(RejectReason::Disabled);
        }
    };
    if !verify(&device.public_key.0, signed, &signature.0) {
        return Err(RejectReason::BadSignature);
    }
    let now = now_unix();
    // 来源（地址或隧道公钥）和这台设备上次的不一样也记一笔：监听重开时要认得出它。按设备比，不看
    // 这个来源这次监听里过没过门禁：DHCP 换了地址、几台设备走同一个出口时，那是别的设备过的。
    if (last.is_new(peer) || now.saturating_sub(device.last_seen) >= SEEN_GRANULARITY)
        && let Err(err) = devices::touch(&shared.dirs, id, now, peer)
    {
        tracing::warn!("cannot record when {id} was last seen: {err}");
    }
    Ok(id)
}

/// 来配对的设备报的自己：名字、种类和以后登录用的公钥。
struct Claimed<'a> {
    name: &'a str,
    kind: DeviceKind,
    public_key: Bytes,
}

/// 第一次配对：口令对得上，签名用设备给的公钥验得过，就登记这台设备。
fn pair(
    shared: &Shared,
    secret: &Bytes,
    claimed: Claimed<'_>,
    signature: &Bytes,
    signed: &[u8],
    peer: Source,
) -> Result<DeviceId, RejectReason> {
    if secret.0.len() != SECRET_LEN {
        return Err(RejectReason::PairingInvalid);
    }
    let Claimed { name, kind, public_key } = claimed;
    let name = device_name(name);
    let device = shared.desk().redeem(&shared.dirs, &secret.0, || {
        let key = &public_key.0;
        if key.len() != PUBLIC_KEY_LEN || key[0] != 0x04 || !verify(key, signed, &signature.0) {
            return Err(RejectReason::BadSignature);
        }
        let device_id = DeviceId(random().map_err(|_| RejectReason::Disabled)?);
        let now = now_unix();
        Ok(Device {
            device_id,
            name: name.clone(),
            kind,
            public_key: public_key.clone(),
            paired_at: now,
            last_seen: now,
        })
    })?;
    tracing::info!("paired remote {:?} device {} ({})", device.kind, device.device_id, device.name);
    // 配对用的这条连接接着用，下一次登录可能隔很久：来源现在就记下。
    if let Err(err) = devices::touch(&shared.dirs, device.device_id, device.last_seen, peer) {
        tracing::warn!("cannot record where {} paired from: {err}", device.device_id);
    }
    Ok(device.device_id)
}

/// `signature`（DER）是不是 `public_key`（X9.63 未压缩）对 `signed` 的 ECDSA P-256 SHA-256 签名。
pub(crate) fn verify(public_key: &[u8], signed: &[u8], signature: &[u8]) -> bool {
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, public_key).verify(signed, signature).is_ok()
}

/// 设备报的名字：去掉控制字符和两头的空白，太长的截短，空的换成一个说得过去的。
fn device_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(MAX_DEVICE_NAME).collect();
    let name = name.trim();
    if name.is_empty() { "unnamed device".into() } else { name.into() }
}

/// 回 `RemoteRejected` 后断开。
fn reject(tls: &mut StreamOwned<ServerConnection, Deadline>, tcp: &TcpStream, reason: RejectReason) -> io::Result<()> {
    say_and_close(tls, tcp, &GateHostMsg::RemoteRejected { reason })
}

/// 发 `message`，关掉 TLS，等手机读完回话再断（`linger`），不然回话可能丢。
fn say_and_close(
    tls: &mut StreamOwned<ServerConnection, Deadline>,
    tcp: &TcpStream,
    message: &impl Serialize,
) -> io::Result<()> {
    send(tls, message)?;
    tls.conn.send_close_notify();
    tls.flush()?;
    linger(tcp);
    Ok(())
}

fn send(tls: &mut StreamOwned<ServerConnection, Deadline>, message: &impl Serialize) -> io::Result<()> {
    let payload = serde_json::to_vec(message).map_err(io::Error::other)?;
    write_frame(tls, FrameKind::Control, 0, &payload).map_err(io::Error::other)?;
    tls.flush()
}

/// 读一条门禁消息：要是通道 0 的控制帧，载荷不超过 `GATE_MAX_PAYLOAD`。
fn read_control(tls: &mut StreamOwned<ServerConnection, Deadline>) -> io::Result<GateClientMsg> {
    let frame = read_gate_frame(tls)
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "closed during the gate"))?;
    if frame.kind != FrameKind::Control || frame.channel != 0 {
        return Err(io::Error::other("a gate message must be a control frame on channel 0"));
    }
    frame.message().map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// TCP keepalive 开始探测前空闲多久。
const KEEPALIVE_IDLE: Duration = Duration::from_secs(20);
/// 两次探测之间隔多久。
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// 连着这么多次探测没回应就断开：空闲的连接在 `KEEPALIVE_IDLE` 加这么多个间隔内发现对面没了。
const KEEPALIVE_PROBES: u32 = 4;
const _: () = assert!(KEEPALIVE_IDLE.as_secs() + KEEPALIVE_INTERVAL.as_secs() * KEEPALIVE_PROBES as u64 <= 60);
/// macOS 的 `TCP_RXT_CONNDROPTIME`（`netinet/tcp.h`，`libc` 里没有）：发出去的数据一直没有回应、
/// 重传这么久（秒）后断开。keepalive 只管空闲的连接，宿主正往手机发输出时对面没了靠这个发现。
#[cfg(target_os = "macos")]
const TCP_RXT_CONNDROPTIME: i32 = 0x80;
/// 有数据没送到时最多重传多久就断开，和 keepalive 发现空闲连接断了的时间相当。macOS 用
/// `TCP_RXT_CONNDROPTIME`（秒），Linux 用 `TCP_USER_TIMEOUT`，Windows 用 `TCP_MAXRT`（秒）：Linux 的
/// keepalive 同样不管有数据没送到的连接，不设它要重传十几分钟才断。
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android", windows))]
const RETRANSMIT_DROP: Duration = Duration::from_secs(60);

/// 让手机静默消失（离开 Wi-Fi、休眠、切网）的连接及时断开：没有这个，半开的连接永远
/// 不会读到结尾，桥接的线程、描述符和宿主里的那条连接都不会放开。不另设应用层的空闲超时：协议
/// 里没有心跳，手机静静看着一个没输出的终端也是正常的连接；对面的系统还在时会回 keepalive 的探测，
/// 不在了才断。
pub(crate) fn keep_alive(tcp: &TcpStream) -> io::Result<()> {
    let socket = socket2::SockRef::from(tcp);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_PROBES);
    socket.set_tcp_keepalive(&keepalive)?;
    #[cfg(target_os = "macos")]
    set_tcp_option(tcp, TCP_RXT_CONNDROPTIME, RETRANSMIT_DROP.as_secs() as i32)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    socket.set_tcp_user_timeout(Some(RETRANSMIT_DROP))?;
    #[cfg(windows)]
    set_tcp_option(tcp, windows_sys::Win32::Networking::WinSock::TCP_MAXRT, RETRANSMIT_DROP.as_secs() as i32)?;
    Ok(())
}

/// 设一个 `IPPROTO_TCP` 层、值是整数的选项（socket2 没有的）。
#[cfg(target_os = "macos")]
fn set_tcp_option(tcp: &TcpStream, name: i32, value: i32) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: 描述符来自 `tcp`；值指向本地变量，长度是它的大小。
    let result = unsafe {
        libc::setsockopt(
            tcp.as_raw_fd(),
            libc::IPPROTO_TCP,
            name,
            (&raw const value).cast(),
            size_of::<i32>() as libc::socklen_t,
        )
    };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// 设一个 `IPPROTO_TCP` 层、值是整数的选项（socket2 没有的）。
#[cfg(windows)]
fn set_tcp_option(tcp: &TcpStream, name: i32, value: i32) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket as _;
    use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, WSAGetLastError, setsockopt};
    // SAFETY: socket 来自 `tcp`；值指向本地变量，长度是它的大小。
    let result = unsafe { setsockopt(tcp.as_raw_socket() as usize, IPPROTO_TCP, name, (&raw const value).cast(), 4) };
    // SAFETY: 只读本线程上一次 socket 调用的错误码。
    if result == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() })) }
}

/// 关掉写的一边，等对面读完回话后关连接（读到结尾），最多等 `LINGER`。
fn linger(tcp: &TcpStream) {
    let _ = tcp.shutdown(Shutdown::Write);
    let deadline = Instant::now() + LINGER;
    let mut buf = [0u8; 1024];
    while let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) {
        if tcp.set_read_timeout(Some(left)).is_err() || !matches!((&*tcp).read(&mut buf), Ok(n) if n > 0) {
            return;
        }
    }
}

/// 读写都不超过 `until` 的 TCP 连接，门禁阶段给 rustls 用。
pub(crate) struct Deadline {
    tcp: TcpStream,
    pub(crate) until: Instant,
}

impl Deadline {
    fn left(&self) -> io::Result<Duration> {
        self.until
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "the gate timed out"))
    }
}

/// 超时（`SO_RCVTIMEO` 到了时系统报的是 `WouldBlock`）一律报成 `TimedOut`，rustls 不会当成「等一下再试」。
fn timed_out(err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::WouldBlock {
        io::Error::new(io::ErrorKind::TimedOut, "the gate timed out")
    } else {
        err
    }
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(Some(self.left()?))?;
        self.tcp.read(buf).map_err(timed_out)
    }
}

impl Write for Deadline {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(Some(self.left()?))?;
        self.tcp.write(buf).map_err(timed_out)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn connections_detect_a_vanished_phone_within_a_minute() {
        use std::os::fd::AsRawFd as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        keep_alive(&tcp).unwrap();
        let get = |level: libc::c_int, name: libc::c_int| {
            let mut value: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: 描述符来自 `tcp`；输出参数指向本地变量，长度如实给出。
            let result =
                unsafe { libc::getsockopt(tcp.as_raw_fd(), level, name, (&raw mut value).cast(), &raw mut len) };
            assert_eq!(result, 0, "{}", io::Error::last_os_error());
            value
        };
        let secs = |duration: Duration| duration.as_secs() as libc::c_int;
        assert_ne!(get(libc::SOL_SOCKET, libc::SO_KEEPALIVE), 0);
        assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL), secs(KEEPALIVE_INTERVAL));
        assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPCNT), KEEPALIVE_PROBES as libc::c_int);
        #[cfg(target_os = "macos")]
        {
            assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPALIVE), secs(KEEPALIVE_IDLE));
            assert_eq!(get(libc::IPPROTO_TCP, TCP_RXT_CONNDROPTIME), secs(RETRANSMIT_DROP));
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT), secs(RETRANSMIT_DROP) * 1000);
    }

    #[cfg(windows)]
    #[test]
    fn connections_detect_a_vanished_phone_within_a_minute() {
        use std::os::windows::io::AsRawSocket as _;
        use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_KEEPCNT, TCP_MAXRT, getsockopt};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        keep_alive(&tcp).unwrap();
        let get = |name: i32| {
            let mut value = 0i32;
            let mut len = 4;
            // SAFETY: socket 来自 `tcp`；输出参数指向本地变量，长度如实给出。
            let result = unsafe {
                getsockopt(tcp.as_raw_socket() as usize, IPPROTO_TCP, name, (&raw mut value).cast(), &raw mut len)
            };
            assert_eq!(result, 0);
            value
        };
        assert_eq!(get(TCP_KEEPCNT), KEEPALIVE_PROBES as i32);
        assert_eq!(get(TCP_MAXRT), RETRANSMIT_DROP.as_secs() as i32);
    }

    #[test]
    fn device_names_are_tidied() {
        assert_eq!(device_name("  Ethan 的 iPhone\n"), "Ethan 的 iPhone");
        assert_eq!(device_name("\u{1b}[31m"), "[31m");
        assert_eq!(device_name(""), "unnamed device");
        assert_eq!(device_name(&"x".repeat(100)).len(), MAX_DEVICE_NAME);
    }
}
