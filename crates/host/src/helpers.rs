//! 另有进程管的事：手机模拟器归 `runode --simulator`（它要载入 Xcode 的私有框架，崩了不能连累会话），容器和 Kubernetes
//! 归 `runode --containers`。前端要它们办的请求原样转过去，一条连接问一件事。

use std::{
    io,
    path::{Path, PathBuf},
};

use runode_paths::Dirs;
use runode_protocol::{ClientMsg, Frame, HostMsg, read_frame, write_frame};

use crate::launch::{connect_or_launch, launch_containers, launch_simulator};

/// 把 `request` 交给模拟器进程，没在跑就拉起来，等它办完回话。
pub(crate) fn ask_simulators(request: &ClientMsg) -> Result<HostMsg, String> {
    ask(Dirs::from_env().simulator_socket_file(), launch_simulator, request)
        .map_err(|err| format!("cannot reach the simulators: {err}"))
}

/// 把 `request` 交给管容器的进程，没在跑就拉起来，等它办完回话。
pub(crate) fn ask_containers(request: &ClientMsg) -> Result<HostMsg, String> {
    ask(Dirs::from_env().containers_socket_file(), launch_containers, request)
        .map_err(|err| format!("cannot reach the containers: {err}"))
}

/// 把 `request` 交给在 `socket` 上听的进程，没有时用 `launch` 拉起它。
fn ask(socket: Option<PathBuf>, launch: fn(&Path) -> io::Result<u32>, request: &ClientMsg) -> io::Result<HostMsg> {
    let socket = socket.ok_or_else(|| io::Error::other("no place for its socket"))?;
    let stream = connect_or_launch(&socket, || launch(&runode_paths::runode_exe()?))?;
    let frame = Frame::control(request).map_err(io::Error::other)?;
    write_frame(&mut &stream, frame.kind, frame.channel, &frame.payload).map_err(io::Error::other)?;
    let reply = read_frame(&mut &stream).map_err(io::Error::other)?;
    let reply = reply.ok_or_else(|| io::Error::other("its process quit"))?;
    reply.message().map_err(io::Error::other)
}
