//! `runode --containers`：管这台电脑上容器和 Kubernetes 的进程，由宿主按需拉起，没有连接、也不看着哪个引擎的变化时
//! 自己退出。在
//! `containers_socket_file` 上等连接，一条连接问一件事：收一条 `ClientMsg::Containers`，办完回一条 `HostMsg`。

use std::io::{self, BufReader};

use runode_protocol::{ClientMsg, Frame, HostMsg, read_frame_limited, write_frame};
use runode_types::container::{ContainerReply, ContainerRequest};

use crate::{
    host_client::UnixStream,
    screen_process::{CONTROL_LIMIT, listen, serve},
};

/// 跑管容器的进程，返回进程的退出码。
pub fn run() -> i32 {
    let dirs = runode_paths::Dirs::from_env();
    crate::logging::init_file(dirs.containers_log_file());
    // 从程序坞打开的 app 拉起它时 PATH 里没有用户装的 docker 和 kubectl。
    if let Some(path) = tool_path(&dirs) {
        runode_containers::set_path(path);
    }
    #[cfg(target_os = "macos")]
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

/// 找 docker 和 kubectl 用的 PATH，自带的引擎下载的那份排在最后。
pub(crate) fn tool_path(dirs: &runode_paths::Dirs) -> Option<std::ffi::OsString> {
    let path = crate::process_env::user_path(None);
    #[cfg(target_os = "macos")]
    let path = path.map(|path| crate::engine_process::with_bin_dir(path, dirs));
    #[cfg(not(target_os = "macos"))]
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
        #[cfg(target_os = "macos")]
        ContainerRequest::OwnEngine { seen } => {
            ContainerReply::OwnEngine { engine: crate::engine_process::answer(seen.clone())? }
        }
        #[cfg(target_os = "macos")]
        ContainerRequest::Engine { command } => {
            crate::engine_process::command(command)?;
            ContainerReply::Done
        }
        #[cfg(not(target_os = "macos"))]
        ContainerRequest::OwnEngine { .. } => ContainerReply::OwnEngine { engine: None },
        #[cfg(not(target_os = "macos"))]
        ContainerRequest::Engine { .. } => return Err(io::ErrorKind::Unsupported.into()),
    })
}
