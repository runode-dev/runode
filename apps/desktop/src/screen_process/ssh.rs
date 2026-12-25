//! 桌面 app 经 ssh 看这台电脑时，远端跑 `runode --ssh-screen`（`run`），把 ssh 的 stdin、stdout 原样接到采集
//! 进程的 socket 上；看这台电脑上的手机模拟器时跑 `runode --ssh-simulator`（`run_simulator`），接到模拟器进程的
//! socket 上。两头说的都是 `runode_protocol::screen`。

use std::{
    io::{self, Write},
    path::PathBuf,
};

use runode_protocol::{Frame, FrameKind, screen::ScreenHostMsg, write_frame};

use super::client::{connect, refusal};
use crate::host_client::UnixStream;

/// `runode --ssh-screen`，返回退出码。
pub fn run() -> i32 {
    bridge(runode_paths::Dirs::from_env().ssh_screen_log_file(), connect, refusal)
}

/// `runode --ssh-simulator`，返回退出码。
pub fn run_simulator() -> i32 {
    bridge(runode_paths::Dirs::from_env().ssh_simulator_log_file(), crate::simulator_process::connect, |err| {
        ScreenHostMsg::stopped(format!("cannot reach the simulators on this computer: {err}"), None)
    })
}

/// 把 stdin、stdout 接到 `connect` 连上的进程上，任一头断开就退出，返回退出码。连不上时往 stdout 写一条 `refusal`
/// 给的 `ScreenHostMsg::Stopped` 再退出，观看端照常显示。
fn bridge(
    log: Option<PathBuf>,
    connect: fn() -> io::Result<UnixStream>,
    refusal: fn(&io::Error) -> ScreenHostMsg,
) -> i32 {
    // stdout 是协议，出了问题只能看日志。
    crate::logging::init_file(log);
    let stream = match connect() {
        Ok(stream) => stream,
        Err(err) => {
            tracing::warn!("cannot reach the process that shows the screen: {err}");
            if let Ok(frame) = Frame::control(&refusal(&err)) {
                let mut out = io::stdout().lock();
                let _ = write_frame(&mut out, FrameKind::Control, 0, &frame.payload);
                let _ = out.flush();
            }
            return 1;
        }
    };
    crate::host_client::bridge::pump_stdio(stream, "screen-bridge-in", 256 * 1024);
    0
}
