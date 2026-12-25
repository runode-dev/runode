//! 手机模拟器归单独一个进程（`runode --simulator`）管：它要载入 Xcode 的私有框架，崩了不能连累会话。前端的请求
//! （`ClientMsg::ListSimulators`、`ClientMsg::Simulator`、`ClientMsg::ListSimulatorElements`）原样转给它（`ask`），一条连接
//! 问一件事。

use std::io;

use runode_protocol::{ClientMsg, Frame, HostMsg, read_frame, write_frame};

use crate::launch::{connect_or_launch, launch_simulator};

/// 把 `request` 交给模拟器进程，没在跑就拉起来，等它办完回话。
pub(crate) fn ask(request: &ClientMsg) -> Result<HostMsg, String> {
    let answer = || {
        let socket = runode_paths::Dirs::from_env()
            .simulator_socket_file()
            .ok_or_else(|| io::Error::other("no place for the simulator socket"))?;
        let stream = connect_or_launch(&socket, || launch_simulator(&runode_paths::runode_exe()?))?;
        let frame = Frame::control(request).map_err(io::Error::other)?;
        write_frame(&mut &stream, frame.kind, frame.channel, &frame.payload).map_err(io::Error::other)?;
        let reply = read_frame(&mut &stream).map_err(io::Error::other)?;
        let reply = reply.ok_or_else(|| io::Error::other("the simulator process quit"))?;
        reply.message().map_err(io::Error::other)
    };
    answer().map_err(|err| format!("cannot reach the simulators: {err}"))
}
