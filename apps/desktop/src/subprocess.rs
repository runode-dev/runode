//! 限时跑完一个子进程拿输出（`output_within`），以及桌面起子进程的各处共用的 `runode_subprocess` 的写法。

use std::{
    io::{self, Read},
    process::{Command, Output, Stdio},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// `output_within` 没拿到输出的原因。
#[derive(Debug)]
pub(crate) enum RunError {
    /// 拉不起来。
    Spawn(io::Error),
    /// 等它退出时出错。
    Wait(io::Error),
    /// 到点没跑完，已经连同子孙一起结束了。
    Timeout,
}

/// 跑完 `command` 拿输出（标准输入是空的）；`timeout` 内没跑完时连同它拉起的子孙一起结束（`isolate`、`kill`）。
/// 输出另起线程读，多过管道的缓冲时它不会卡在写上；到点时不等这两个线程：脱离了进程组的子孙进程可能还拿着
/// 管道。两个管道都读到头了才收尸：收了尸它的进程号就可能给了别的进程，到点时会杀到别人。
pub(crate) fn output_within(command: &mut Command, timeout: Duration) -> Result<Output, RunError> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    isolate(command);
    let mut child = command.spawn().map_err(RunError::Spawn)?;
    let (stdout, stderr) = (read_all(child.stdout.take()), read_all(child.stderr.take()));
    let deadline = Instant::now() + timeout;
    loop {
        let waited = if stdout.is_finished() && stderr.is_finished() { child.try_wait() } else { Ok(None) };
        match waited {
            Ok(Some(status)) => {
                let (stdout, stderr) = (stdout.join().unwrap_or_default(), stderr.join().unwrap_or_default());
                return Ok(Output { status, stdout, stderr });
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            waited => {
                kill(child.id());
                let _ = child.wait();
                return Err(waited.err().map_or(RunError::Timeout, RunError::Wait));
            }
        }
    }
}

/// 在另一个线程里读完 `pipe`。
fn read_all(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut out);
        }
        out
    })
}

pub(crate) use runode_subprocess::{hide_window, isolate, kill_tree as kill};
