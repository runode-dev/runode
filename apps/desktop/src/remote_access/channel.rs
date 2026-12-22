//! 远程访问交到本进程里办的几条通道（文件、图片和视频、录音）共用的写法：起线程应答一条连接，收发一帧。

use std::{io, thread};

use anyhow::bail;
use runode_protocol::{Frame, FrameKind, read_frame_limited, write_control};
use serde::{Serialize, de::DeserializeOwned};

use crate::host_client::UnixStream;

/// 一条新连接，另一头由后台线程跑 `serve`；`label` 用作线程名和日志里的名字。
pub fn connect(
    label: &'static str,
    serve: impl FnOnce(&UnixStream) -> anyhow::Result<()> + Send + 'static,
) -> io::Result<UnixStream> {
    let (ours, theirs) = runode_host::socket_pair()?;
    thread::Builder::new().name(format!("remote-{label}")).spawn(move || {
        if let Err(err) = serve(&ours) {
            tracing::debug!("remote {label} ended: {err:#}");
        }
    })?;
    Ok(theirs)
}

/// 读一帧，载荷不能长过 `max`；对面断开时为 `None`。
pub fn read(stream: &UnixStream, max: u32) -> anyhow::Result<Option<Frame>> {
    Ok(read_frame_limited(&mut &*stream, max)?)
}

/// `frame` 里的控制消息；不是控制帧时返回错误。
pub fn control<M: DeserializeOwned>(frame: &Frame) -> anyhow::Result<M> {
    if frame.kind != FrameKind::Control {
        bail!("expected a control frame, got {:?}", frame.kind);
    }
    Ok(frame.message()?)
}

pub fn send(stream: &UnixStream, message: &impl Serialize) -> anyhow::Result<()> {
    Ok(write_control(&mut &*stream, message)?)
}
