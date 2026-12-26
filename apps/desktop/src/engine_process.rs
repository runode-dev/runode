//! `runode --engine`：自带的 Docker 引擎的进程。平常没有它：launchd 替它占着 docker 的 socket 和 k3s 的端口，有人连才
//! 拉起它，它再开虚拟机；没人用时先关虚拟机，再过一会儿自己退出。
//!
//! 界面查东西另走 `Door::Glance` 那两处，不算有人在用，也不叫醒关着的虚拟机。

use std::{
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::{Engine, Options, activated, splice, wire::Open};
use runode_paths::Dirs;
use runode_types::{
    container::WATCH_WAIT_SECS,
    engine::{EnginePhase, EngineStatus},
};
use serde::{Deserialize, Serialize};

mod client;
mod tools;

pub(crate) use client::{answer, command, daemon_file, reach, refresh, runs_container, stop_soon};
pub(crate) use tools::{bin_dir, with_bin_dir};

/// launchd 替引擎占着的 socket 在 LaunchAgent 里的名字。
const DOCKER: &str = "docker";
const KUBERNETES: &str = "kubernetes";
/// 界面查 docker 用的 socket。
const GLANCE: &str = "glance";

/// 刚启用、还没告诉用户的 docker 怎么连自带的引擎时，引擎的目录里有这个文件，内容是 `EngineCommand::Enable` 的
/// `current`。没办成的留着，下次启动再来。
const UNLINKED: &str = "unlinked.json";

/// k3s 的接口在虚拟机里的端口。
const KUBERNETES_INSIDE: u16 = 6443;

/// 虚拟机关了、没人用满这么久就退出。
const LINGER: Duration = Duration::from_secs(20);

/// 等情况有变化，最多等这么久。
const WATCH_WAIT: Duration = Duration::from_secs(WATCH_WAIT_SECS);

/// 引擎开着，k3s 最多等这么久。
const KUBERNETES_WAIT: Duration = Duration::from_secs(60);

/// 吩咐引擎的进程的一件事，一条连接一行，回一行 `Answer`。
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
enum Ask {
    /// 有 `seen` 时等到和它不一样，最多等 `WATCH_WAIT`。
    Status { seen: Option<EngineStatus> },
    /// 启动，有 `UNLINKED` 时让用户的 docker 找得到它。已经开着时办好了才回话，不然马上回。
    Link,
    /// 停好了才回话。
    Stop,
    /// 设置文件改了，重读。
    Reload,
}

#[derive(Debug, Serialize, Deserialize)]
struct Answer {
    status: EngineStatus,
    /// 界面查 k3s 用的端口，只在本机听。
    glance: u16,
}

/// 连接从哪里来。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Door {
    Control,
    /// 用户的 docker 和 kubectl，算有人在用。
    Docker,
    Kubernetes,
    /// 界面查东西。
    Glance(Open),
}

enum Listener {
    Unix(UnixListener),
    Tcp(TcpListener),
}

impl Listener {
    fn accept(&self) -> io::Result<UnixStream> {
        let fd = match self {
            Self::Unix(listener) => OwnedFd::from(listener.accept()?.0),
            Self::Tcp(listener) => {
                let stream = listener.accept()?.0;
                stream.set_nodelay(true)?;
                stream.into()
            }
        };
        // 两种流都只读写和关一头，当成 `UnixStream` 用是一样的。
        Ok(fd.into())
    }

    fn poll_fd(&self) -> libc::pollfd {
        let fd = match self {
            Self::Unix(listener) => listener.as_fd().as_raw_fd(),
            Self::Tcp(listener) => listener.as_fd().as_raw_fd(),
        };
        libc::pollfd { fd, events: libc::POLLIN, revents: 0 }
    }
}

/// 跑引擎的进程，返回进程的退出码。
pub fn run() -> i32 {
    // 线程都跟着挡住它，只由专门等它的那个线程接。
    let terminated = block_terminate();
    let dirs = Dirs::from_env();
    crate::logging::init_file(dirs.engine_log_file(false));
    // 转进虚拟机的每条连接占好几个。
    if let Err(err) = runode_terminal::pty::raise_fd_limit() {
        tracing::warn!("cannot raise the limit on open files: {err}");
    }
    match serve(&dirs, terminated) {
        Ok(()) => 0,
        Err(err) => {
            tracing::error!("the engine process quits: {err}");
            1
        }
    }
}

fn serve(dirs: &Dirs, terminated: libc::sigset_t) -> io::Result<()> {
    let nowhere = || io::Error::other("no place for the engine");
    let root = dirs.engine_dir().ok_or_else(nowhere)?;
    let console = dirs.engine_log_file(true).ok_or_else(nowhere)?;
    let (control, _, _lock) =
        crate::screen_process::listen(dirs, dirs.engine_socket_file(""), dirs.engine_lock_file())?;
    let glance = private_listener(&dirs.engine_socket_file(GLANCE).ok_or_else(nowhere)?)?;
    let glance_kubernetes = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let glance_port = glance_kubernetes.local_addr()?.port();
    let mut doors = vec![
        (Door::Control, Listener::Unix(control)),
        (Door::Glance(Open::Docker), Listener::Unix(glance)),
        (Door::Glance(Open::Tcp(KUBERNETES_INSIDE)), Listener::Tcp(glance_kubernetes)),
    ];
    doors.extend(activated(DOCKER)?.into_iter().map(|fd| (Door::Docker, Listener::Unix(fd.into()))));
    doors.extend(activated(KUBERNETES)?.into_iter().map(|fd| (Door::Kubernetes, Listener::Tcp(fd.into()))));

    let path = crate::process_env::user_path(None).unwrap_or_default();
    let settings = client::settings(&root)?;
    let link = Arc::new(Link { root: root.clone(), path: path.clone(), making: Mutex::new(()) });
    let options = Options {
        console,
        tools: {
            let (root, path) = (root.clone(), path.clone());
            Box::new(move |settings| tools::missing(&root, &path, settings))
        },
        installed: {
            let link = Arc::clone(&link);
            Box::new(move || link.make())
        },
        kubeconfig: {
            let (root, path) = (root.clone(), path);
            Box::new(move |config| tools::link_kubernetes(&root, &path, config))
        },
        root: root.clone(),
    };
    let engine = Engine::new(options, settings);
    thread::spawn({
        let engine = Arc::clone(&engine);
        move || {
            wait_terminate(&terminated);
            tracing::info!("told to quit, stopping the engine");
            engine.stop();
            std::process::exit(0);
        }
    });
    tracing::info!("engine process {} is up", std::process::id());
    let (asking, used) = (AtomicUsize::new(0), Mutex::new(Instant::now()));
    let process = Arc::new(Process { engine, root, link, glance_port, asking, used });
    process.accept(&doors);
    tracing::info!("engine process {} exits", std::process::id());
    Ok(())
}

fn private_listener(path: &Path) -> io::Result<UnixListener> {
    let listener = runode_host::bind_fresh(path)?;
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(listener)
}

/// 告诉用户的 docker 怎么连自带的引擎。
struct Link {
    root: PathBuf,
    path: std::ffi::OsString,
    /// 占着它才动用户的配置。
    making: Mutex<()>,
}

impl Link {
    /// 有 `UNLINKED` 时照着办，办成了删掉它。
    fn make(&self) -> io::Result<()> {
        let _alone = self.making.lock().unwrap_or_else(PoisonError::into_inner);
        let unlinked = self.root.join(UNLINKED);
        let current = match std::fs::read(&unlinked) {
            Ok(text) => serde_json::from_slice(&text)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        tools::link_docker(&self.root, &self.path, current)?;
        std::fs::remove_file(unlinked)
    }
}

struct Process {
    engine: Arc<Engine>,
    root: PathBuf,
    link: Arc<Link>,
    glance_port: u16,
    /// 几条 `Door::Control` 的连接开着。
    asking: AtomicUsize,
    /// 最近一次有人用是什么时候：虚拟机开着，用户的 docker、kubectl 连进来，吩咐了它或者在等变化。只看一眼现状的不算，
    /// 看得再勤也照样退出。
    used: Mutex<Instant>,
}

impl Process {
    fn touch(&self) {
        *self.used.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// 没人用满 `LINGER`，也没有连接在等回话。
    fn is_idle(&self) -> bool {
        // 先看 `asking`：办完一件事先记 `used` 再减它，减过了就看得到新的 `used`。
        self.asking.load(Ordering::Acquire) == 0
            && self.used.lock().unwrap_or_else(PoisonError::into_inner).elapsed() >= LINGER
    }

    /// 接连接，直到 `is_idle`。只在这一个线程里接：launchd 那边还没接的连接，会等到它下次拉起。
    fn accept(self: &Arc<Self>, doors: &[(Door, Listener)]) {
        let mut fds: Vec<_> = doors.iter().map(|(_, listener)| listener.poll_fd()).collect();
        loop {
            let off = self.engine.status().phase == EnginePhase::Off;
            if !off {
                self.touch();
            } else if self.is_idle() {
                return;
            }
            // 刚接下一条连接时 `asking` 总不是零。关着时醒得勤一些，连接一条接一条地来也碰得上空档。
            let wait = if off { 1_000 } else { 5_000 };
            // SAFETY: `fds` 是本地的数组，长度跟着传。
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait) };
            if ready <= 0 {
                continue;
            }
            for ((door, listener), fd) in doors.iter().zip(&fds) {
                if fd.revents == 0 {
                    continue;
                }
                match listener.accept() {
                    Ok(client) => self.connection(*door, client),
                    Err(err) => {
                        tracing::warn!("cannot accept a connection: {err}");
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }

    fn connection(self: &Arc<Self>, door: Door, client: UnixStream) {
        let process = Arc::clone(self);
        // 在这个线程里就算上，免得刚接下就被当成没人用。
        let held = matches!(door, Door::Docker | Door::Kubernetes).then(|| self.engine.hold());
        match door {
            Door::Control => _ = self.asking.fetch_add(1, Ordering::Relaxed),
            Door::Docker | Door::Kubernetes => self.touch(),
            Door::Glance(_) => {}
        }
        let run = move || {
            let result = match door {
                Door::Control => process.answer(&client),
                Door::Docker => process.docker(client),
                Door::Kubernetes => process.kubernetes(client),
                Door::Glance(open) => process.engine.open(&open).map(|inside| splice(client, inside)),
            };
            if let Err(err) = result {
                tracing::info!("a {door:?} connection ended: {err}");
            }
            if door == Door::Control {
                process.asking.fetch_sub(1, Ordering::Release);
            }
            drop(held);
        };
        if let Err(err) = thread::Builder::new().name("connection".into()).spawn(run) {
            tracing::warn!("cannot serve a connection: {err}");
        }
    }

    fn docker(&self, mut client: UnixStream) -> io::Result<()> {
        if let Err(err) = self.engine.start() {
            // 照 docker 的写法说明原因，用户的 docker 会原样打印。
            let message = format!("the runode engine did not start: {err}");
            let body = serde_json::json!({ "message": message }).to_string();
            write!(
                client,
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            )?;
            return Err(err);
        }
        splice(client, self.engine.open(&Open::Docker)?);
        Ok(())
    }

    fn kubernetes(&self, client: UnixStream) -> io::Result<()> {
        if !client::settings(&self.root)?.kubernetes {
            return Err(io::Error::other("k3s is off"));
        }
        self.engine.start()?;
        let deadline = Instant::now() + KUBERNETES_WAIT;
        let mut status = self.engine.status();
        while !status.kubernetes {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "k3s does not come up"));
            };
            status = self.engine.wait_change(&status, left);
        }
        splice(client, self.engine.open(&Open::Tcp(KUBERNETES_INSIDE))?);
        Ok(())
    }

    fn answer(self: &Arc<Self>, client: &UnixStream) -> io::Result<()> {
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line)?;
        let ask = serde_json::from_str(&line)?;
        let glanced = matches!(ask, Ask::Status { seen: None });
        let mut status = None;
        match ask {
            Ask::Status { seen: None } => {}
            Ask::Status { seen: Some(seen) } => status = Some(self.engine.wait_change(&seen, WATCH_WAIT)),
            Ask::Link if self.engine.status().phase == EnginePhase::On => self.link(),
            Ask::Link => {
                let process = Arc::clone(self);
                thread::spawn(move || process.link());
            }
            Ask::Stop => self.engine.stop(),
            Ask::Reload => self.engine.set(client::settings(&self.root)?),
        }
        if !glanced {
            self.touch();
        }
        let status = status.unwrap_or_else(|| self.engine.status());
        let mut answer = serde_json::to_vec(&Answer { status, glance: self.glance_port })?;
        answer.push(b'\n');
        (&*client).write_all(&answer)
    }

    fn link(&self) {
        // 没起来的原因在状态里。开机之前告诉过一次 docker；引擎本来就开着，或者那一次没办成时，这里再来。
        if self.engine.start().is_ok() {
            self.engine.docker_linked(self.link.make());
        }
    }
}

/// 从这个线程起不再被 SIGTERM 结束，之后起的线程也一样。
fn block_terminate() -> libc::sigset_t {
    // SAFETY: 信号集先清空再用，只传本地变量的指针。
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

/// 等一个挡住了的 SIGTERM。
fn wait_terminate(set: &libc::sigset_t) {
    let mut signal = 0;
    // SAFETY: 两个指针都活到调用之后。
    unsafe { libc::sigwait(set, &mut signal) };
}
