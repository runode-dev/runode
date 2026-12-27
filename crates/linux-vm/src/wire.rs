//! 外面（跑引擎的进程）和小 Linux 里的 `runode-vm-guest` 说的话。
//!
//! 一条连接办一件事：头一行是 JSON 写的 `Open`，说这条连接接到哪里，之后照它的说明走。macOS 上连的是里面的 vsock
//! 端口 `PORT`。Windows 上 `Open::Control` 走里面那个程序的标准输入输出，省掉头一行；别的连 `Report::Hello` 里的
//! `Door`，先 `knock`，之后两边的话都包在 `Framed` 里。
//!
//! 镜像和 app 各发各的版，两边的写法一改就把 `VERSION` 加一，app 只用版本对得上的镜像。

use std::{
    io::{self, BufRead, Read, Write},
    net::{IpAddr, Ipv4Addr},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// 这套写法的版本。
pub const VERSION: u32 = 2;

/// macOS 上写在内核的启动参数里，后面跟着数据盘上的文件系统该有多大，GB：挂上它之前就要知道。
pub const DISK: &str = "runode.disk=";

/// 里面在 vsock 的这个端口上等连接。
pub const PORT: u32 = 1300;

/// 一行最长多少字节，再长当成对面坏了。
const LINE_LIMIT: u64 = 1 << 20;

/// 一个 UDP 包最长多少字节，长度写成两个字节装得下。
pub const DATAGRAM_LIMIT: usize = u16::MAX as usize;

/// 一条连接接到哪里。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Open {
    /// 管着整台小 Linux 的那一条，一直开着：外面每行写一条 `Order`，头一条是 `Order::Start`；里面每行写一条
    /// `Report`。这条断了里面就关机，外面的进程崩了时小 Linux 不会一直留着。
    Control,
    /// 接到 dockerd 的 socket 上，之后两边的字节原样转。
    Docker,
    /// 接到里面的一个 TCP 端口上，之后两边的字节原样转。
    Tcp(u16),
    /// 接到里面的一个 UDP 端口上，之后两边各写一串 `write_datagram`。
    Udp(u16),
    /// 接到这个地址的容器在听的 HTTP 端口上，哪个端口由里面挑，之后两边的字节原样转。
    Container(Ipv4Addr),
}

/// 外面吩咐里面的事。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// 开机后头一件事：把目录挂上，起 dockerd。
    Start(Start),
    /// 开或关 k3s。
    Kubernetes(bool),
    /// 现在是几点，Unix 时间的毫秒数。电脑睡过一觉以后里面的钟会慢。
    Clock(u64),
    /// 停掉容器、存好盘，然后关机。
    Shutdown,
}

/// 开机时要知道的事。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    /// 现在是几点，Unix 时间的毫秒数。
    pub clock: u64,
    /// 从外面共享进来的目录。
    pub shares: Vec<Share>,
    /// 放着外面下载好的程序（k3s）的共享目录。
    pub tools: Option<String>,
    /// Rosetta 所在的共享目录，有它就用它跑 x86-64 的程序。
    pub rosetta: Option<String>,
    /// dockerd 的配置文件的内容，空着就用默认的。
    pub daemon_json: String,
    pub kubernetes: bool,
}

/// 一个共享目录：virtiofs 的标签，和挂到里面的哪个路径。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub tag: String,
    pub path: String,
}

/// 里面告诉外面的事。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Report {
    /// 头一句：里面说的是哪一版；要从 localhost 连它时，门开在哪里。
    Hello {
        version: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        door: Option<Door>,
    },
    /// dockerd 能连了。
    Docker,
    /// k3s 能连了，内容是它的 kubeconfig，里面的地址是 `127.0.0.1:6443`。
    Kubernetes { config: String },
    /// 在跑什么，变了才说。
    Running(Running),
    /// 有一样没起来或者半路退出了，会再起；`log` 是它最后说的几行。
    Failed { what: Service, log: String },
}

/// 里面在 localhost 上等连接的端口。这台电脑上谁都连得到它，所以要说得出口令。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Door {
    pub port: u16,
    pub key: String,
}

/// 里面跑着的服务。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Containerd,
    Docker,
    Kubernetes,
}

/// 里面在跑什么。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    /// 用户的容器有几个在跑，Kubernetes 自己的（`kube-system` 里的）不算。
    pub containers: u32,
    /// 要让外面也连得上的端口，按端口号排好。
    pub ports: Vec<Published>,
    /// 容器的本地域名，按名字排好。
    pub sites: Vec<Site>,
}

/// 一个容器的一个本地域名。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Site {
    /// 域名里 `DOMAIN` 前面的部分，小写，比如 `web`、`web.shop`。
    pub name: String,
    /// 容器的完整 id。
    pub container: String,
    pub address: Ipv4Addr,
}

/// 外面要替里面开的一个端口。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Published {
    pub port: u16,
    pub transport: Transport,
    /// 只开在这个地址上；为空时所有地址都开。
    pub address: Option<IpAddr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Tcp,
    Udp,
}

/// 写一行 JSON。
pub fn write_line(mut out: impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

/// 读一行 JSON；对面关了时为空。
pub fn read_line<T: DeserializeOwned>(input: &mut impl BufRead) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    input.take(LINE_LIMIT).read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the line is cut short"));
    }
    // 不是 JSON 的多半是别的程序的报错，原文比哪里不合写法有用。
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, String::from_utf8_lossy(&line).trim().to_owned()))
}

/// 一个字节一个字节地读一行，后面的字节一个也不多读：它们要原样转走。
fn read_short_line(mut input: impl Read) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut byte = [0];
    while line.len() < 256 {
        input.read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            return Ok(line);
        }
        line.push(byte[0]);
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "the first line is too long"))
}

/// 读头一行，后面的字节留着。
pub fn read_open(input: impl Read) -> io::Result<Open> {
    Ok(serde_json::from_slice(&read_short_line(input)?)?)
}

/// 连上 `Door` 以后先说口令和要接到哪里，等里面答应。答应了才是里面在听，不是别的程序占着这个端口。
pub fn knock(mut stream: impl Read + Write, key: &str, open: &Open) -> io::Result<()> {
    let mut lines = format!("{key}\n").into_bytes();
    write_line(&mut lines, open)?;
    stream.write_all(&lines)?;
    match read_short_line(stream)?.as_slice() {
        [] => Ok(()),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "another program answers")),
    }
}

/// 听连上 `Door` 的说口令，对了才答应。
pub fn let_in(mut stream: impl Read + Write, key: &str) -> io::Result<Open> {
    if read_short_line(&mut stream)? != key.as_bytes() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let open = read_open(&mut stream)?;
    stream.write_all(b"\n")?;
    Ok(open)
}

/// 写一个 UDP 包：两个字节的长度（高位在前），后面是内容。
pub fn write_datagram(mut out: impl Write, data: &[u8]) -> io::Result<()> {
    let len = u16::try_from(data.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut packet = Vec::with_capacity(2 + data.len());
    packet.extend(len.to_be_bytes());
    packet.extend(data);
    out.write_all(&packet)
}

/// 读一个 UDP 包到 `buffer`（`DATAGRAM_LIMIT` 那么大），返回它的长度；对面关了时为空。
pub fn read_datagram(mut input: impl Read, buffer: &mut [u8]) -> io::Result<Option<usize>> {
    let mut len = [0; 2];
    match input.read_exact(&mut len) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = usize::from(u16::from_be_bytes(len));
    input.read_exact(&mut buffer[..len])?;
    Ok(Some(len))
}
