//! `runode --containers`：管这台电脑上容器和 Kubernetes 的进程，由宿主按需拉起，没有连接、也不看着哪个引擎的变化时
//! 自己退出。在
//! `containers_socket_file` 上等连接，一条连接问一件事：收一条 `ClientMsg::Containers`，办完回一条 `HostMsg`。

use std::{
    io::{self, BufReader},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use runode_protocol::{ClientMsg, Frame, HostMsg, read_frame_limited, write_frame};
use runode_types::container::{ContainerReply, ContainerRequest};

use crate::{
    host_client::UnixStream,
    screen_process::{CONTROL_LIMIT, listen, serve},
    system_probe::Procs,
};

/// 隔多久才再用 docker 命令问一次有没有容器在跑。
const DOCKER_INTERVAL: Duration = Duration::from_secs(10);

/// 跑管容器的进程，返回进程的退出码。
pub fn run() -> i32 {
    let dirs = runode_paths::Dirs::from_env();
    crate::logging::init_file(dirs.containers_log_file());
    // 从程序坞打开的 app 拉起它时 PATH 里没有用户装的 docker 和 kubectl。
    if let Some(path) = tool_path(&dirs) {
        runode_containers::set_path(path);
    }
    #[cfg(any(target_os = "macos", windows))]
    runode_containers::set_own(runode_types::engine::CONTEXT, crate::engine_process::reach);
    let (listener, socket, _lock) = match listen(&dirs, dirs.containers_socket_file(), dirs.containers_lock_file()) {
        Ok(listening) => listening,
        Err(err) => {
            // 多半是另一个已经在跑（两边同时拉起时由锁决出一个）。
            tracing::info!("the container process does not start: {err}");
            return 1;
        }
    };
    tracing::info!("container process {} listening on {}", std::process::id(), socket.display());
    serve(&listener, runode_containers::watching, connection);
    // 还锁着时删掉 socket 文件：放开锁以后路径可能已经归新的进程了。
    let _ = std::fs::remove_file(&socket);
    tracing::info!("container process {} exits", std::process::id());
    0
}

/// 这台电脑上有没有容器在跑，不为它拉起哪个引擎；`procs` 是现在的进程表。会阻塞一小会儿。
pub(crate) fn any_running(procs: &Procs) -> bool {
    #[cfg(any(target_os = "macos", windows))]
    if crate::engine_process::runs_container() {
        return true;
    }
    procs.runs_container() || docker_runs_container()
}

/// 上回用 docker 命令问到的，还没问到过时当没有。隔 `DOCKER_INTERVAL` 在后台再问一次：引擎正在启动时要等很久。
fn docker_runs_container() -> bool {
    static ANSWERED: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    static ASKING: AtomicBool = AtomicBool::new(false);
    let answered = *ANSWERED.lock().unwrap_or_else(PoisonError::into_inner);
    let due = answered.is_none_or(|(at, _)| at.elapsed() >= DOCKER_INTERVAL);
    if due && !ASKING.swap(true, Ordering::Relaxed) {
        thread::spawn(|| {
            let running = ask_docker();
            *ANSWERED.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), running));
            ASKING.store(false, Ordering::Relaxed);
        });
    }
    answered.is_some_and(|(_, running)| running)
}

fn ask_docker() -> bool {
    let dirs = runode_paths::Dirs::from_env();
    if let Some(path) = tool_path(&dirs) {
        runode_containers::set_path(path);
    }
    let own = dirs.runtime_dir().and_then(|dir| std::fs::canonicalize(dir).ok());
    runode_containers::any_running(|socket| {
        // 这几处有人连就会拉起停着的引擎：自带的（Windows 上是管道），和 systemd 替 dockerd、podman 占着的。后者的容器都
        // 在进程表里。
        let is_own_pipe = || socket.file_name().is_some_and(|pipe| pipe.as_encoded_bytes().starts_with(b"runode-"));
        socket.parent() == own.as_deref()
            || cfg!(windows) && is_own_pipe()
            || cfg!(target_os = "linux") && socket.starts_with("/run")
    })
}

/// 找 docker 和 kubectl 用的 PATH，自带的引擎下载的那份排在最后。
pub(crate) fn tool_path(dirs: &runode_paths::Dirs) -> Option<std::ffi::OsString> {
    let path = crate::process_env::user_path(None);
    #[cfg(any(target_os = "macos", windows))]
    let path = path.map(|path| crate::engine_process::with_bin_dir(path, dirs));
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = dirs;
    path
}

fn connection(stream: UnixStream) -> io::Result<()> {
    let Some(first) = read_frame_limited(&mut BufReader::new(&stream), CONTROL_LIMIT).map_err(io::Error::other)? else {
        return Ok(());
    };
    let reply = match first.message()? {
        ClientMsg::Containers { req, request } => match answer(&request) {
            Ok(reply) => HostMsg::Containers { req, reply },
            Err(err) => HostMsg::Error { req: Some(req), id: None, message: err.to_string(), reason: None },
        },
        _ => HostMsg::Error { req: None, id: None, message: "not a container request".into(), reason: None },
    };
    let frame = Frame::control(&reply).map_err(io::Error::other)?;
    write_frame(&mut &stream, frame.kind, frame.channel, &frame.payload).map_err(io::Error::other)
}

/// 办一件事，办完才回。
fn answer(request: &ContainerRequest) -> io::Result<ContainerReply> {
    Ok(match request {
        ContainerRequest::Engines => ContainerReply::Engines(runode_containers::engines()),
        ContainerRequest::List { engine, resource } => {
            ContainerReply::Resources { resources: runode_containers::list(engine, *resource)? }
        }
        ContainerRequest::Inspect { engine, id } => {
            ContainerReply::Details { details: runode_containers::inspect(engine, id)? }
        }
        ContainerRequest::Stats { engine } => ContainerReply::Stats { stats: runode_containers::stats(engine)? },
        ContainerRequest::Watch { engine, resource, seen } => {
            ContainerReply::Revision { revision: runode_containers::watch(engine, *resource, *seen)? }
        }
        ContainerRequest::Act { engine, action } => {
            runode_containers::act(engine, action)?;
            ContainerReply::Done
        }
        #[cfg(any(target_os = "macos", windows))]
        ContainerRequest::OwnEngine { seen } => {
            ContainerReply::OwnEngine { engine: crate::engine_process::answer(seen.clone())? }
        }
        #[cfg(any(target_os = "macos", windows))]
        ContainerRequest::Engine { command } => {
            crate::engine_process::command(command)?;
            ContainerReply::Done
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        ContainerRequest::OwnEngine { .. } => ContainerReply::OwnEngine { engine: None },
        #[cfg(not(any(target_os = "macos", windows)))]
        ContainerRequest::Engine { .. } => return Err(io::ErrorKind::Unsupported.into()),
    })
}
