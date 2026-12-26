//! `runode --engine`：自带的 Docker 引擎的进程。docker 或 kubectl 连上来时它才开虚拟机，没人用时先关虚拟机。
//!
//! 门开在哪、进程什么时候起和退各系统不同，在 `platform` 里：macOS 上平常没有这个进程，launchd 替它占着 docker 的
//! socket 和 k3s 的端口，有人连才拉起它，关了虚拟机再过一会儿自己退出；Windows 上启用了就一直开着，和宿主一起走。
//!
//! 界面查东西另走 `Door::Glance` 那两处，不算有人在用，也不叫醒关着的虚拟机。

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::{Duplex, Engine, Options, splice, wire::Open};
use runode_paths::Dirs;
use runode_types::{
    container::WATCH_WAIT_SECS,
    engine::{EnginePhase, EngineStatus},
};
use serde::{Deserialize, Serialize};

use crate::host_client::UnixStream;

mod client;
#[cfg(target_os = "macos")]
mod macos;
mod tools;
#[cfg(windows)]
mod windows;

pub(crate) use client::{answer, command, daemon_file, reach, refresh, runs_container, stop_soon};
#[cfg(target_os = "macos")]
use macos as platform;
pub(crate) use tools::{bin_dir, with_bin_dir};
#[cfg(windows)]
use windows as platform;

/// 用户的 docker 连的那扇门。
const DOCKER: &str = "docker";
/// 界面查 docker 用的那扇门。
const GLANCE: &str = "glance";

/// 刚启用、还没告诉用户的 docker 怎么连自带的引擎时，引擎的目录里有这个文件，内容是 `EngineCommand::Enable` 的
/// `current`。没办成的留着，下次启动再来。
const UNLINKED: &str = "unlinked.json";

/// k3s 的接口在虚拟机里的端口。
const KUBERNETES_INSIDE: u16 = 6443;

/// 虚拟机关了、没人用满这么久才算闲着。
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
    /// 停好，回了话就退出。
    Quit,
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
    /// 用户的 docker 和 kubectl，算有人在用。
    Docker,
    Kubernetes,
    /// 界面查东西。
    Glance(Open),
}

/// 跑引擎的进程，返回进程的退出码。
pub fn run() -> i32 {
    platform::prepare();
    let dirs = Dirs::from_env();
    crate::logging::init_file(dirs.engine_log_file(false));
    match serve(&dirs) {
        Ok(()) => 0,
        Err(err) => {
            tracing::error!("the engine process quits: {err}");
            1
        }
    }
}

fn serve(dirs: &Dirs) -> io::Result<()> {
    let nowhere = || io::Error::other("no place for the engine");
    let root = dirs.engine_dir().ok_or_else(nowhere)?;
    let console = dirs.engine_log_file(true).ok_or_else(nowhere)?;
    let doors = platform::Doors::open(dirs)?;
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
        disk_settled: {
            let root = root.clone();
            Box::new(move |wanted, real| client::settle_disk(&root, wanted, real))
        },
        root: root.clone(),
    };
    let engine = Engine::new(options, settings);
    tracing::info!("engine process {} is up", std::process::id());
    let glance_port = doors.glance_port()?;
    let (asking, used) = (AtomicUsize::new(0), Mutex::new(Instant::now()));
    let process = Arc::new(Process { engine, root, link, glance_port, asking, used });
    doors.serve(&process);
    tracing::info!("engine process {} exits", std::process::id());
    Ok(())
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
            // Windows 上放在用户那里的插件不是符号链接，下载了新版要重新放。
            Err(err) if err.kind() == io::ErrorKind::NotFound && cfg!(windows) => {
                return tools::link_plugins(&self.root);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        tools::link_plugins(&self.root)?;
        tools::link_docker(&self.root, &self.path, current)?;
        std::fs::remove_file(unlinked)
    }
}

struct Process {
    engine: Arc<Engine>,
    root: PathBuf,
    link: Arc<Link>,
    glance_port: u16,
    /// 几条控制连接开着。
    asking: AtomicUsize,
    /// 最近一次有人用是什么时候：虚拟机开着，用户的 docker、kubectl 连进来，吩咐了它或者在等变化。只看一眼现状的不算，
    /// 看得再勤也照样退出。
    used: Mutex<Instant>,
}

impl Process {
    fn touch(&self) {
        *self.used.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn is_off(&self) -> bool {
        self.engine.status().phase == EnginePhase::Off
    }

    /// 没人用满 `LINGER`，也没有连接在等回话。虚拟机开着就是有人在用。
    fn is_idle(&self) -> bool {
        if !self.is_off() {
            self.touch();
        }
        // 先看 `asking`：办完一件事先记 `used` 再减它，减过了就看得到新的 `used`。
        self.asking.load(Ordering::Acquire) == 0
            && self.used.lock().unwrap_or_else(PoisonError::into_inner).elapsed() >= LINGER
    }

    /// 办控制连接 `client` 上吩咐的事。
    fn control(self: &Arc<Self>, client: UnixStream) {
        let process = Arc::clone(self);
        // 在这个线程里就算上，免得刚接下就被当成没人问。
        self.asking.fetch_add(1, Ordering::Relaxed);
        serve_apart("control", move || {
            let result = process.answer(client);
            process.asking.fetch_sub(1, Ordering::Release);
            result
        });
    }

    /// 把从 `door` 进来的 `client` 接到虚拟机里。
    fn connection(self: &Arc<Self>, door: Door, client: impl Duplex) {
        let process = Arc::clone(self);
        // 在这个线程里就算上，免得刚接下就被当成没人用。
        let held = matches!(door, Door::Docker | Door::Kubernetes).then(|| self.engine.hold());
        if held.is_some() {
            self.touch();
        }
        serve_apart("connection", move || {
            let _held = held;
            match door {
                Door::Docker => process.docker(client),
                Door::Kubernetes => process.kubernetes(client),
                Door::Glance(open) => process.engine.open(&open).map(|inside| splice(client, inside)),
            }
        });
    }

    fn docker(&self, client: impl Duplex) -> io::Result<()> {
        if let Err(err) = self.engine.start() {
            // 照 docker 的写法说明原因，用户的 docker 会原样打印。
            let message = format!("the runode engine did not start: {err}");
            let body = serde_json::json!({ "message": message }).to_string();
            let head = format!(
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                body.len()
            );
            client.write_all((head + &body).as_bytes())?;
            return Err(err);
        }
        platform::relay_docker(client, self.engine.open(&Open::Docker)?);
        Ok(())
    }

    fn kubernetes(&self, client: impl Duplex) -> io::Result<()> {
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

    fn answer(self: &Arc<Self>, client: UnixStream) -> io::Result<()> {
        let mut line = String::new();
        BufReader::new(&client).read_line(&mut line)?;
        let ask = serde_json::from_str(&line)?;
        let glanced = matches!(ask, Ask::Status { seen: None });
        let quit = matches!(ask, Ask::Quit);
        let mut status = None;
        match ask {
            Ask::Status { seen: None } => {}
            Ask::Status { seen: Some(seen) } => status = Some(self.engine.wait_change(&seen, WATCH_WAIT)),
            Ask::Link if self.engine.status().phase == EnginePhase::On => self.link(),
            Ask::Link => {
                let process = Arc::clone(self);
                thread::spawn(move || process.link());
            }
            Ask::Stop | Ask::Quit => self.engine.stop(),
            Ask::Reload => self.engine.set(client::settings(&self.root)?),
        }
        if !glanced {
            self.touch();
        }
        let status = status.unwrap_or_else(|| self.engine.status());
        let mut answer = serde_json::to_vec(&Answer { status, glance: self.glance_port })?;
        answer.push(b'\n');
        let told = Write::write_all(&mut &client, &answer);
        if quit {
            tracing::info!("told to quit");
            // 对面读到了、关了连接才退出：Windows 上不保证进程退出以后，没读的还读得到。
            let _ = client.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = Read::read(&mut &client, &mut [0]);
            std::process::exit(0);
        }
        told
    }

    fn link(&self) {
        // 没起来的原因在状态里。开机之前告诉过一次 docker；引擎本来就开着，或者那一次没办成时，这里再来。
        if self.engine.start().is_ok() {
            self.engine.docker_linked(self.link.make());
        }
    }
}

/// 另起一个线程办一条连接。
fn serve_apart(what: &'static str, run: impl FnOnce() -> io::Result<()> + Send + 'static) {
    let run = move || {
        if let Err(err) = run() {
            tracing::info!("a {what} connection ended: {err}");
        }
    };
    if let Err(err) = thread::Builder::new().name(what.into()).spawn(run) {
        tracing::warn!("cannot serve a connection: {err}");
    }
}
