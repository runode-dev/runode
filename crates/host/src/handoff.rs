//! 宿主升级时的交接：旧宿主把监听的 socket、锁和各个会话的 PTY 连同状态交给新版本的宿主，
//! shell 和里面跑着的程序不中断，socket 的路径不变。
//!
//! 新宿主（`Host::take_over`）以 `ClientKind::Successor` 连上旧宿主现有的 socket，发
//! `ClientMsg::Handoff`；旧宿主（`give`）检查能不能交、让会话停下来交出状态，回
//! `HostMsg::HandoffBegin` 后在同一条连接上发描述符消息（`runode_protocol::HandoffPart`）。
//!
//! 两阶段提交，提交点是旧宿主收到 `ClientMsg::HandoffReady`、发出 `HandoffPart::Commit`：
//! - 在那之前旧宿主的 PTY 原样留着（交出去的是复制的一份 master），新宿主接手的 PTY 停在闸门上
//!   （`Pty::adopt_paused`），一个字节都不读不写；任何一方出错、超时，新宿主放弃
//!   （`HandoffAbort` 或者断开），旧宿主回滚，接着读、重放冻结期间存下的请求，什么都不丢。
//! - 提交时旧宿主的会话交出 PTY（`Pty::release`，不结束 shell）和没写出去的输入，不再读写；
//!   新宿主写进没写出去的输入、打开闸门、开始接受连接，回 `HandoffDone`。旧宿主手里还留着交出去
//!   的那份 master 的复制，收到 `HandoffDone` 才关掉，随后退出（`Stopped::Handoff`），不删 socket
//!   文件。新宿主没回 `HandoffDone`（提交后死了，或者没收到 `Commit` 放弃了）时，只剩旧宿主握着
//!   PTY：它杀掉新宿主、等它不在了，用留着的 master 把会话接回来，接着服务（`give` 的 `reclaim`）。

mod give;
mod take;

use std::{
    fmt, io,
    net::Shutdown,
    os::{fd::AsRawFd as _, unix::net::UnixStream},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

pub(crate) use give::{Asked, give};
use runode_protocol::{HandoffRefusal, SessionId};

/// 交出会话时默认给新宿主多久收下会话、回 `HandoffReady`（从开始发会话算起，发送本身也在内）。
pub(crate) const DEFAULT_DEADLINE: Duration = Duration::from_secs(20);

/// 旧宿主（默认期限下）从收到新宿主的 `ClientMsg::Handoff` 到不再接受 `HandoffReady`、回滚，最多
/// 这么久，由 `give` 的各段期限加 `DEFAULT_DEADLINE` 得出。新宿主这之后才回 `HandoffReady` 只会被回滚，拉起新宿主的一方等结果时要比它宽。
pub const GIVE_READY_WINDOW: Duration = give::LAUNCH_WAIT
    .checked_add(give::PREPARE_TIMEOUT)
    .unwrap()
    .checked_add(give::DETACH_TIMEOUT)
    .unwrap()
    .checked_add(DEFAULT_DEADLINE)
    .unwrap();

/// 新宿主从准备回 `HandoffReady`（`TakeOverOptions::on_ready` 被调用）到 `Host::take_over` 返回，
/// 最多这么久：等旧宿主的 `Commit`、它没提交就断开时再等它退出完，以及失败时交回各个 PTY。
pub const TAKE_OVER_AFTER_READY: Duration =
    take::COMMIT_TIMEOUT.checked_add(take::EXIT_GRACE).unwrap().checked_add(take::RELEASE_TIMEOUT).unwrap();

/// 拉起新宿主的一方等结果分两段，各有上限，保证它当作失败放弃以后新宿主不会再接手成功（否则会话到了
/// 新宿主手里，拉起的一方却说没交成）。
///
/// 新宿主从它启动起过了这么久就不再回 `HandoffReady`（`TakeOverOptions::ready_by`）。比旧宿主接受
/// `HandoffReady` 的窗口（`GIVE_READY_WINDOW`）宽，旧宿主还肯交时新宿主不会先放弃。
pub const READY_BY: Duration = Duration::from_secs(35);
/// 留给新宿主启动（从被拉起到开始按 `READY_BY` 计时）的余量。
const STARTUP_SLACK: Duration = Duration::from_secs(5);
/// 拉起后等新宿主说「要回 `HandoffReady` 了」最多这么久：只要它从被拉起到开始计时不超过
/// `STARTUP_SLACK`，等的一方放弃时它已经回不了了。
pub const READY_TIMEOUT: Duration = READY_BY.checked_add(STARTUP_SLACK).unwrap();
/// 新宿主说「要回 `HandoffReady` 了」之后再等结果最多这么久，比它那之后最多还要花的 `TAKE_OVER_AFTER_READY` 宽。
pub const RESULT_TIMEOUT: Duration = Duration::from_secs(45);

const _: () = assert!(READY_BY.as_millis() > GIVE_READY_WINDOW.as_millis());
const _: () = assert!(RESULT_TIMEOUT.as_millis() > TAKE_OVER_AFTER_READY.as_millis());

/// `Host::take_over` 的选项。
#[derive(Clone, Default)]
pub struct TakeOverOptions {
    /// 测试用：把自己编的快照的格式版本当成这个。和旧宿主的不同时，会话的屏幕退成从 VT 重放
    /// 重建。`None` 时用这个构建真正的格式版本。
    pub snapshot_format: Option<u16>,
    /// 过了这个时刻就不再回 `HandoffReady`，放弃接手（旧宿主回滚）。拉起新宿主的一方等结果有
    /// 时限，过了时限它当作失败；这里保证它放弃以后这边不会再接手成功。`None` 时不限。
    pub ready_by: Option<Instant>,
    /// 回 `HandoffReady` 之前调一次：从这里起交接最多再花 `TAKE_OVER_AFTER_READY` 就有结果，
    /// 等结果的一方可以据此放宽时限。返回 `Err` 时不回 `HandoffReady`，放弃接手（旧宿主回滚），错误是原因。
    pub on_ready: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
}

impl fmt::Debug for TakeOverOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TakeOverOptions")
            .field("snapshot_format", &self.snapshot_format)
            .field("ready_by", &self.ready_by)
            .field("on_ready", &self.on_ready.is_some())
            .finish()
    }
}

/// 交接成功：接手了几个会话（含还没启动 shell 的），其中哪些的屏幕是从 VT 重放重建的（快照格式
/// 不同或者解不开，回滚历史没能带过来）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TakeOverReport {
    pub sessions: usize,
    pub replayed: Vec<SessionId>,
    /// 旧宿主不因空闲退出（`Host::run_until_idle` 给的是 `Duration::MAX`），接手后要照办；为空时旧宿主没说。
    pub stay: Option<bool>,
}

/// 交接没成。旧宿主照旧跑着、会话都在它手里，这边的 `Host` 也没留下任何状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeOverError {
    /// 旧宿主不交。
    Refused(HandoffRefusal),
    /// 连不上、对面说的不对、接手某个会话失败、旧宿主没提交就走了等等，说明在里面。
    Failed(String),
}

impl fmt::Display for TakeOverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(reason) => write!(f, "the old host refused to hand over: {reason:?}"),
            Self::Failed(reason) => write!(f, "the handoff failed: {reason}"),
        }
    }
}

impl std::error::Error for TakeOverError {}

/// 连在 `stream` 另一头的进程号；对面已经断开时读不到。macOS 上（`LOCAL_PEERPID`）是最近用过
/// 对面那个 socket 的进程：连的一方读时，对方要已经 accept 过这条连接才准，之前读到的是最早建
/// 监听 socket 的进程，监听的 socket 交接过以后那就不是现在的宿主了。Linux 上（`SO_PEERCRED`）
/// 连的一方读到的总是调 `listen` 的进程，同样不跟着交接走。所以新宿主认旧宿主时以 `Welcome`
/// 里自报的为准；接受连接的一方读到的是连上来的进程，一直准。
#[cfg(target_os = "macos")]
pub fn peer_pid(stream: &UnixStream) -> Option<libc::pid_t> {
    let mut pid: libc::pid_t = 0;
    let mut len = libc::socklen_t::try_from(size_of::<libc::pid_t>()).unwrap_or_default();
    // SAFETY: 描述符来自 `stream`；值指向本地变量，长度是它的大小。
    let result = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&raw mut pid).cast(), &raw mut len)
    };
    (result == 0 && pid > 0).then_some(pid)
}

#[cfg(not(target_os = "macos"))]
pub fn peer_pid(stream: &UnixStream) -> Option<libc::pid_t> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = libc::socklen_t::try_from(size_of::<libc::ucred>()).unwrap_or_default();
    // SAFETY: 描述符来自 `stream`；值指向本地变量，长度是它的大小。
    let result = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &raw mut len)
    };
    (result == 0 && cred.pid > 0).then_some(cred.pid)
}

/// 杀掉连在 `stream` 另一头的进程（卡住的新宿主）：它手里那些停着的 PTY 随之关掉，不影响这边。
fn kill_peer(stream: &UnixStream) {
    // SAFETY: 没有参数，总是成功。
    let own = unsafe { libc::getpid() };
    match peer_pid(stream) {
        Some(pid) if pid > 1 && pid != own => {
            tracing::warn!("killing the stuck new host {pid}");
            // SAFETY: 只发信号。
            if unsafe { libc::kill(pid, libc::SIGKILL) } != 0 {
                tracing::warn!("failed to kill the new host {pid}: {}", std::io::Error::last_os_error());
            }
        }
        _ => tracing::warn!("cannot tell which process the stuck new host is"),
    }
}

/// 看门狗：到 `until` 还没撤掉就先做 `expired`、再断开连接，卡在这条连接上发或者读的那边随之失败。
struct Watchdog {
    disarm: mpsc::Sender<()>,
    thread: thread::JoinHandle<bool>,
}

impl Watchdog {
    fn arm(
        stream: &UnixStream,
        until: Instant,
        expired: impl FnOnce(&UnixStream) + Send + 'static,
    ) -> io::Result<Self> {
        let stream = stream.try_clone()?;
        let (disarm, disarmed) = mpsc::channel();
        let thread = thread::Builder::new().name("handoff-watchdog".into()).spawn(move || {
            match disarmed.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    expired(&stream);
                    let _ = stream.shutdown(Shutdown::Both);
                    true
                }
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => false,
            }
        })?;
        Ok(Self { disarm, thread })
    }

    /// 撤掉，返回它是不是已经到期动手了。
    fn disarm(self) -> bool {
        let _ = self.disarm.send(());
        self.thread.join().unwrap_or(true)
    }
}

/// 进程 `pid` 还在跑：已经退出、等着被收尸的不算。
#[cfg(target_os = "macos")]
fn running(pid: libc::pid_t) -> bool {
    // SAFETY: `proc_bsdinfo` 是纯数据的 C 结构，全零是合法的初值。
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(size_of::<libc::proc_bsdinfo>()).unwrap_or(libc::c_int::MAX);
    // SAFETY: 输出参数指向本地变量，长度是它的大小。
    let written = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    written == size && info.pbi_status != libc::SZOMB
}

/// Linux 上信号 0 对等着收尸的进程也成功，看 `/proc/<pid>/stat` 里的状态：`Z`（僵尸）和 `X`（正在消失）
/// 不算。只有 `/proc` 是这个进程所在的 PID 命名空间的（`/proc/self` 指着自己）时，文件没了才说明进程没了：
/// 没挂 `/proc`（比如在 chroot 里）、挂的是别的命名空间的时，活着的进程也查不到，或者查到的是别的进程。
/// 这些情况和别的读不了（描述符用完了、没权限）一样退回信号 0（`signal_alive`），宁可把僵尸当成还在：
/// 认错成死了的话，交接时会去接手它还握着的 PTY。
#[cfg(target_os = "linux")]
fn running(pid: libc::pid_t) -> bool {
    // SAFETY: 没有参数，总是成功。
    let own = unsafe { libc::getpid() };
    let ours = std::fs::read_link("/proc/self").is_ok_and(|link| link.as_os_str() == own.to_string().as_str());
    if ours {
        match std::fs::read(format!("/proc/{pid}/stat")) {
            Ok(stat) => return !matches!(stat_state(&stat), Some(b'Z' | b'X' | b'x')),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH) => {
                return false;
            }
            Err(_) => {}
        }
    }
    signal_alive(pid)
}

/// `/proc/<pid>/stat` 里的进程状态。第二项是括起来的程序名，可以是任意字节（不一定是 UTF-8），里面可能有
/// 空格和括号，状态是最后一个 `)` 后面的那一项。
#[cfg(any(test, target_os = "linux"))]
fn stat_state(stat: &[u8]) -> Option<u8> {
    let end = stat.iter().rposition(|&byte| byte == b')')?;
    stat[end + 1..].iter().copied().find(|byte| !byte.is_ascii_whitespace())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn running(pid: libc::pid_t) -> bool {
    signal_alive(pid)
}

/// 等进程 `pid` 退出完，最多 `take::EXIT_GRACE`，隔一小会儿看一次；到时还在跑返回假。
fn exits_in_grace(pid: libc::pid_t) -> bool {
    let until = Instant::now() + take::EXIT_GRACE;
    while running(pid) {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// 用信号 0 看进程 `pid` 在不在。只有 `ESRCH` 算不在：`EPERM` 是进程在、只是不让给它发信号。等着收尸的
/// 也算在。
#[cfg(any(test, not(target_os = "macos")))]
fn signal_alive(pid: libc::pid_t) -> bool {
    // SAFETY: 信号 0 只检查进程在不在。
    let sent = unsafe { libc::kill(pid, 0) } == 0;
    sent || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// 日志里的毫秒数。
fn ms(duration: Duration) -> u128 {
    duration.as_millis()
}

#[cfg(test)]
mod tests {
    use std::{process::Command, thread};

    use super::*;

    /// 已经退出、还没被收尸的进程不算在跑：交接时靠它判断对面的宿主死了没有。
    #[test]
    fn an_unreaped_process_is_not_running() {
        let mut child = Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = libc::pid_t::try_from(child.id()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while running(pid) {
            assert!(Instant::now() < deadline, "the exited child {pid} still counts as running");
            thread::sleep(Duration::from_millis(10));
        }
        // 到这里还没收尸：它是个僵尸。
        assert!(child.wait().unwrap().success());
        assert!(!running(pid));
    }

    /// 信号 0 探到的 `EPERM` 算在：不让发信号的进程（这里是 1 号进程，测试不以 root 跑时就是这样）还在跑，
    /// 当成死了的话交接时会去接手它还握着的 PTY。收过尸的进程不在了。
    #[test]
    fn a_process_that_refuses_signals_is_alive() {
        assert!(signal_alive(1));
        let mut child = Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = libc::pid_t::try_from(child.id()).unwrap();
        child.wait().unwrap();
        assert!(!signal_alive(pid));
    }

    /// 程序名不是 UTF-8、带空格和括号时也读得出状态：读不出来的话活着的宿主会被当成死了。
    #[test]
    fn the_state_follows_any_program_name() {
        assert_eq!(stat_state(b"42 (runode) S 1 42 42 0 -1"), Some(b'S'));
        assert_eq!(stat_state(b"42 (a) b (c\xff\xfe) R 1 42"), Some(b'R'));
        assert_eq!(stat_state(b"42 (\xc3() Z 1"), Some(b'Z'));
        assert_eq!(stat_state(b"42 (no end"), None);
    }

    /// 活着的进程，程序名不是 UTF-8 时也算在跑。
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_with_a_non_utf8_name_is_running() {
        use std::os::unix::{ffi::OsStrExt as _, process::CommandExt as _};
        let dir = std::env::temp_dir().join(format!("rnh-unit-{}-comm", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 程序名取自 exec 时给的路径，经符号链接也一样；`argv[0]` 照旧，一个程序兼做多个命令的也认得出。
        let program = dir.join(std::ffi::OsStr::from_bytes(b"sl\xffeep"));
        std::os::unix::fs::symlink("/bin/sleep", &program).unwrap();
        let mut child = Command::new(&program).arg0("sleep").arg("30").spawn().unwrap();
        let pid = libc::pid_t::try_from(child.id()).unwrap();
        assert!(running(pid));
        child.kill().unwrap();
        child.wait().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
