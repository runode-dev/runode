//! macOS 上的门和进程的起落：launchd 占着 docker 的 socket 和 k3s 的端口，有人连才拉起引擎的进程。

use std::{
    fs::{File, Metadata},
    io,
    net::{Ipv4Addr, TcpListener},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            fs::{MetadataExt, symlink},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use runode_autostart::engine::{self as agent, Sockets};
pub(super) use runode_autostart::engine::{is_installed as is_enabled, uninstall as unregister};
use runode_linux_vm::activated;
pub(super) use runode_linux_vm::splice as relay_docker;
use runode_paths::Dirs;
use runode_types::engine::KUBERNETES_PORT;

use super::{DOCKER, Door, GLANCE, KUBERNETES_INSIDE, Open, Process, client::retry};

/// launchd 替引擎占着的 k3s 的端口在 LaunchAgent 里的名字，docker 的 socket 的是 `DOCKER`。
const KUBERNETES: &str = "kubernetes";

/// 开着别的线程之前调：之后起的线程都挡住 SIGTERM，只由 `wait_terminate` 的那个接。
pub(super) fn prepare() {
    // SAFETY: 只传本地变量的指针。
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &terminate(), std::ptr::null_mut()) };
}

/// 只有 SIGTERM 的信号集。
fn terminate() -> libc::sigset_t {
    // SAFETY: 信号集先清空再用，只传本地变量的指针。
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        set
    }
}

/// 等一个挡住了的 SIGTERM。
fn wait_terminate() {
    let mut signal = 0;
    // SAFETY: 两个指针都活到调用之后。
    unsafe { libc::sigwait(&terminate(), &mut signal) };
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

/// 引擎的进程听着的地方。
pub(super) struct Doors {
    /// 没有 `Door` 的是控制连接。
    listeners: Vec<(Option<Door>, Listener)>,
    glance_port: u16,
    _lock: File,
}

impl Doors {
    pub fn open(dirs: &Dirs) -> io::Result<Self> {
        // 转进虚拟机的每条连接占好几个。
        if let Err(err) = runode_terminal::pty::raise_fd_limit() {
            tracing::warn!("cannot raise the limit on open files: {err}");
        }
        let (control, _, lock) =
            crate::screen_process::listen(dirs, dirs.engine_socket_file(""), dirs.engine_lock_file())?;
        let glance = dirs.engine_socket_file(GLANCE).ok_or_else(|| io::Error::other("no place for the engine"))?;
        let glance = private_listener(&glance)?;
        let glance_kubernetes = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let glance_port = glance_kubernetes.local_addr()?.port();
        let mut listeners = vec![
            (None, Listener::Unix(control)),
            (Some(Door::Glance(Open::Docker)), Listener::Unix(glance)),
            (Some(Door::Glance(Open::Tcp(KUBERNETES_INSIDE))), Listener::Tcp(glance_kubernetes)),
        ];
        let docker = activated(DOCKER)?.into_iter().map(|fd| (Some(Door::Docker), Listener::Unix(fd.into())));
        listeners.extend(docker);
        let kubernetes =
            activated(KUBERNETES)?.into_iter().map(|fd| (Some(Door::Kubernetes), Listener::Tcp(fd.into())));
        listeners.extend(kubernetes);
        Ok(Self { listeners, glance_port, _lock: lock })
    }

    pub fn glance_port(&self) -> io::Result<u16> {
        Ok(self.glance_port)
    }

    /// 接连接，直到 `Process::is_idle`。只在这一个线程里接：launchd 那边还没接的连接，会等到它下次拉起。
    pub fn serve(self, process: &Arc<Process>) {
        let engine = Arc::clone(&process.engine);
        thread::spawn(move || {
            wait_terminate();
            tracing::info!("told to quit, stopping the engine");
            engine.stop();
            std::process::exit(0);
        });
        let mut fds: Vec<_> = self.listeners.iter().map(|(_, listener)| listener.poll_fd()).collect();
        loop {
            if process.is_idle() {
                return;
            }
            // 刚接下一条连接时 `asking` 总不是零。关着时醒得勤一些，连接一条接一条地来也碰得上空档。
            let wait = if process.is_off() { 1_000 } else { 5_000 };
            // SAFETY: `fds` 是本地的数组，长度跟着传。
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait) };
            if ready <= 0 {
                continue;
            }
            for ((door, listener), fd) in self.listeners.iter().zip(&fds) {
                if fd.revents == 0 {
                    continue;
                }
                match (listener.accept(), *door) {
                    (Ok(client), Some(door)) => process.connection(door, client),
                    (Ok(client), None) => process.control(client),
                    (Err(err), _) => {
                        tracing::warn!("cannot accept a connection: {err}");
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }
}

fn private_listener(path: &Path) -> io::Result<UnixListener> {
    let listener = runode_host::bind_fresh(path)?;
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(listener)
}

/// 让 launchd 占着门，有人连就拉起引擎的进程。
pub(super) fn register(dirs: &Dirs) -> io::Result<()> {
    let docker = dirs.engine_socket_file(DOCKER).ok_or_else(|| io::Error::other("the socket path is too long"))?;
    let sockets = Sockets { docker: (DOCKER, &docker), kubernetes: (KUBERNETES, KUBERNETES_PORT) };
    agent::install(dirs, &runode_paths::runode_exe()?, &sockets)
}

/// 启用着的，app 换过地方时让 launchd 改从新地方拉起引擎。
pub(super) use register as refresh;

/// 连一下 docker 的 socket，launchd 就会拉起引擎的进程，它接下连接就开始启动。
pub(super) fn wake(dirs: &Dirs) -> io::Result<()> {
    let docker = dirs.engine_socket_file(DOCKER).ok_or(io::ErrorKind::NotFound)?;
    // launchd 登记完，过一会儿 socket 才出现。
    retry(|| UnixStream::connect(&docker).map(drop))
}

/// 启用之前要有的东西齐了没有。
pub(super) fn require() -> io::Result<()> {
    Ok(())
}

/// 删掉 `root` 之前，把不在里面的先删掉。
pub(super) fn remove_machine(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// 文件实际占了多少字节。
pub(super) fn size_on_disk(file: &Metadata) -> u64 {
    file.blocks() * 512
}

/// docker 连 `door` 这扇门用的地址。
pub(super) fn endpoint(dirs: &Dirs, door: &str) -> Option<String> {
    Some(format!("unix://{}", dirs.engine_socket_file(door)?.display()))
}

/// docker 的 `endpoint` 是这台电脑上的一个 socket，而它不在。
pub(super) fn is_missing(endpoint: &str) -> bool {
    endpoint.strip_prefix("unix://").is_some_and(|socket| !Path::new(socket).exists())
}

/// docker 的插件给这台电脑上所有用户装的地方。
pub(super) fn system_plugins() -> Vec<PathBuf> {
    [
        "/usr/local/lib/docker/cli-plugins",
        "/usr/local/libexec/docker/cli-plugins",
        "/opt/homebrew/lib/docker/cli-plugins",
    ]
    .map(PathBuf::from)
    .into()
}

/// 让 docker 从 `link` 找到下载的 `plugin`；那里已经有的不动。
pub(super) fn link_plugin(_root: &Path, plugin: &Path, link: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(link).is_ok() {
        return Ok(());
    }
    std::fs::create_dir_all(link.parent().unwrap_or(link))?;
    symlink(plugin, link)
}

/// `link` 是 `link_plugin` 放的。
pub(super) fn is_ours(root: &Path, link: &Path) -> bool {
    std::fs::read_link(link).is_ok_and(|target| target.starts_with(root))
}
