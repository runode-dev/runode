//! Windows 上的门和进程的起落。没有 launchd 替它占着门：启用了就由宿主或 app 拉起引擎的进程，它一直开着等连接，宿主
//! 不在了才退出。docker 的门是命名管道。

use std::{
    env,
    fs::{self, File, Metadata},
    io,
    net::{Ipv4Addr, TcpListener},
    os::windows::fs::MetadataExt as _,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use runode_linux_vm::{Pipe, PipeListener};
pub(super) use runode_linux_vm::{relay_docker, require_wsl as require, unregister as remove_machine};
use runode_paths::Dirs;
use runode_types::engine::{CONTEXT, KUBERNETES_PORT};
use sha2::{Digest as _, Sha256};
use uds_windows::UnixListener;

use super::{DOCKER, Door, GLANCE, KUBERNETES_INSIDE, Open, Process};
use crate::host_client::UnixStream;

/// 虚拟机关着时隔多久看一次宿主还在不在。
const HOST_CHECK: Duration = Duration::from_secs(60);

/// 连着这么多次看不到宿主才算它不在了：更新和重启 app 时会断一会儿。
const HOST_MISSES: u32 = 2;

/// 引擎目录里有这个文件就是启用着。
const ENABLED: &str = "enabled";

pub(super) fn prepare() {}

/// 引擎的进程听着的地方。
pub(super) struct Doors {
    control: UnixListener,
    docker: PipeListener,
    glance: PipeListener,
    /// 端口被别的程序占着时为空。
    kubernetes: Option<TcpListener>,
    glance_kubernetes: TcpListener,
    host: Option<PathBuf>,
    _lock: File,
}

impl Doors {
    /// shortcut: k3s 的端口被别的程序占着时 kubectl 连不上，原因只在日志里；有人碰上了再报到状态里
    pub fn open(dirs: &Dirs) -> io::Result<Self> {
        let (control, _, lock) =
            crate::screen_process::listen(dirs, dirs.engine_socket_file(""), dirs.engine_lock_file())?;
        let pipe = |door| PipeListener::bind(&pipe_name(dirs, door).ok_or(io::ErrorKind::NotFound)?);
        let kubernetes = TcpListener::bind((Ipv4Addr::LOCALHOST, KUBERNETES_PORT));
        Ok(Self {
            control,
            docker: pipe(DOCKER)?,
            glance: pipe(GLANCE)?,
            kubernetes: kubernetes.inspect_err(|err| tracing::warn!("cannot open port {KUBERNETES_PORT}: {err}")).ok(),
            glance_kubernetes: TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?,
            host: dirs.host_socket_file(),
            _lock: lock,
        })
    }

    pub fn glance_port(&self) -> io::Result<u16> {
        Ok(self.glance_kubernetes.local_addr()?.port())
    }

    /// 接连接，直到虚拟机关着、宿主也不在了。
    pub fn serve(self, process: &Arc<Process>) {
        let Self { control, docker, glance, kubernetes, glance_kubernetes, host, _lock } = self;
        let accept = move || control.accept().map(|(client, _)| client);
        keep_accepting(process, accept, |process, client: UnixStream| process.control(client));
        keep_accepting(
            process,
            move || docker.accept(),
            |process, client: Pipe| {
                process.connection(Door::Docker, client);
            },
        );
        keep_accepting(
            process,
            move || glance.accept(),
            |process, client: Pipe| {
                process.connection(Door::Glance(Open::Docker), client);
            },
        );
        let ports = kubernetes.map(|listener| (Door::Kubernetes, listener));
        for (door, listener) in
            ports.into_iter().chain([(Door::Glance(Open::Tcp(KUBERNETES_INSIDE)), glance_kubernetes)])
        {
            let accept = move || {
                let client = listener.accept()?.0;
                client.set_nodelay(true)?;
                Ok(client)
            };
            keep_accepting(process, accept, move |process, client| process.connection(door, client));
        }
        let mut misses = 0;
        while misses < HOST_MISSES {
            thread::sleep(HOST_CHECK);
            let here = || host.as_ref().is_some_and(|socket| UnixStream::connect(socket).is_ok());
            misses = if process.is_idle() && !here() { misses + 1 } else { 0 };
        }
    }
}

/// 在另一个线程里一直接连接，接到的交给 `serve`。
fn keep_accepting<T>(
    process: &Arc<Process>,
    accept: impl Fn() -> io::Result<T> + Send + 'static,
    serve: impl Fn(&Arc<Process>, T) + Send + 'static,
) {
    let process = Arc::clone(process);
    thread::spawn(move || {
        loop {
            match accept() {
                Ok(client) => serve(&process, client),
                Err(err) => {
                    tracing::warn!("cannot accept a connection: {err}");
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    });
}

/// `door` 这扇门的管道。管道的名字整台电脑共用，各个用户、各份数据目录要不一样，又要一直不变：docker 的 context 里
/// 记着它。
fn pipe_name(dirs: &Dirs, door: &str) -> Option<String> {
    let place = Sha256::digest(dirs.engine_socket_file(door)?.as_os_str().as_encoded_bytes());
    let place: String = place.iter().take(8).map(|byte| format!("{byte:02x}")).collect();
    Some(format!("{CONTEXT}-{door}-{place}"))
}

fn mark(dirs: &Dirs) -> Option<PathBuf> {
    Some(dirs.engine_dir()?.join(ENABLED))
}

pub(super) fn is_enabled(dirs: &Dirs) -> bool {
    mark(dirs).is_some_and(|mark| mark.exists())
}

/// 记下启用了，宿主和 app 起来时拉起引擎的进程。
pub(super) fn register(dirs: &Dirs) -> io::Result<()> {
    fs::write(mark(dirs).ok_or(io::ErrorKind::NotFound)?, "")
}

pub(super) fn unregister(dirs: &Dirs) -> io::Result<()> {
    match mark(dirs).map(fs::remove_file) {
        Some(Err(err)) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// 引擎的进程没在跑时拉起它，不启动虚拟机。
pub(super) fn wake(dirs: &Dirs) -> io::Result<()> {
    let socket = dirs.engine_socket_file("").ok_or(io::ErrorKind::NotFound)?;
    runode_host::connect_or_launch(&socket, || runode_host::launch_engine(&runode_paths::runode_exe()?)).map(drop)
}

/// 启用着的，让引擎的进程在跑，docker 才连得上来。
pub(super) use wake as refresh;

/// 文件实际占了多少字节。
pub(super) fn size_on_disk(file: &Metadata) -> u64 {
    file.file_size()
}

const PIPES: &str = "npipe:////./pipe/";

/// docker 连 `door` 这扇门用的地址。
pub(super) fn endpoint(dirs: &Dirs, door: &str) -> Option<String> {
    Some(format!("{PIPES}{}", pipe_name(dirs, door)?))
}

/// docker 的 `endpoint` 是这台电脑上的一个管道，而它不在。
pub(super) fn is_missing(endpoint: &str) -> bool {
    endpoint.strip_prefix(PIPES).is_some_and(|name| !PipeListener::exists(name))
}

/// docker 的插件给这台电脑上所有用户装的地方。
pub(super) fn system_plugins() -> Vec<PathBuf> {
    let places = ["ProgramData", "ProgramFiles"].into_iter().filter_map(env::var_os);
    places.map(|dir| Path::new(&dir).join(r"Docker\cli-plugins")).collect()
}

/// 一个文件的长度和修改时间，硬链接和复制出来的都和原来的一样。
fn stamp(file: &Path) -> io::Result<String> {
    let file = fs::metadata(file)?;
    Ok(format!("{} {}", file.file_size(), file.last_write_time()))
}

/// 记着放在 `link` 的是哪个文件。
fn note(root: &Path, link: &Path) -> PathBuf {
    root.join(link.file_name().unwrap_or_default()).with_extension("linked")
}

/// 让 docker 从 `link` 找到下载的 `plugin`；那里已经有的，是以前放的旧的才换。普通用户建不了符号链接，用硬链接，跨盘
/// 时复制。
pub(super) fn link_plugin(root: &Path, plugin: &Path, link: &Path) -> io::Result<()> {
    if fs::symlink_metadata(link).is_ok() {
        if !is_ours(root, link) || stamp(link)? == stamp(plugin)? {
            return Ok(());
        }
        // 正在跑的删不掉，但能挪开，下次换的时候再删。
        let old = note(root, link).with_extension("old");
        let _ = fs::remove_file(&old);
        fs::remove_file(link).or_else(|_| fs::rename(link, &old))?;
    }
    fs::create_dir_all(link.parent().unwrap_or(link))?;
    fs::write(note(root, link), stamp(plugin)?)?;
    fs::hard_link(plugin, link).or_else(|_| fs::copy(plugin, link).map(drop))
}

/// `link` 是 `link_plugin` 放的。
pub(super) fn is_ours(root: &Path, link: &Path) -> bool {
    fs::read_to_string(note(root, link)).is_ok_and(|placed| stamp(link).is_ok_and(|stamp| stamp == placed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_is_replaced_only_when_runode_put_it_there() {
        let dir = env::temp_dir().join(format!("runode-plugins-{}", std::process::id()));
        let (root, link) = (dir.join("engine"), dir.join(r"user\docker-compose.exe"));
        fs::create_dir_all(&root).unwrap();
        let plugin = root.join("docker-compose.exe");
        let there = || fs::read_to_string(&link).unwrap();
        fs::write(&plugin, "old").unwrap();
        link_plugin(&root, &plugin, &link).unwrap();
        assert!(is_ours(&root, &link));
        // 换新版时是换上另一个文件。
        fs::remove_file(&plugin).unwrap();
        fs::write(&plugin, "newer").unwrap();
        assert_eq!(there(), "old");
        link_plugin(&root, &plugin, &link).unwrap();
        assert_eq!(there(), "newer");
        fs::remove_file(&link).unwrap();
        fs::write(&link, "the user's own").unwrap();
        link_plugin(&root, &plugin, &link).unwrap();
        assert!(!is_ours(&root, &link));
        assert_eq!(there(), "the user's own");
        fs::remove_dir_all(&dir).unwrap();
    }
}
