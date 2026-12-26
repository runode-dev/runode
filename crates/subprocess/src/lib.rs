//! 起子进程时各处共用的写法：Windows 上不给控制台程序开窗口；结束时连同它再拉起的子孙一起结束（包装脚本
//! 拉起的真程序、凭据 helper 都可能拿着输出的管道），Unix 上让它自成一个进程组、给整组发 SIGKILL，Windows 上
//! 没有进程组，按父子关系结束整棵进程树；限时跑完一个子进程拿输出（`output_within`）；找系统的 curl，写它的配置、
//! 认它的报错，用它下载大文件（`download`）。

mod download;

use std::{
    io::{self, Read},
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub use download::download;

/// Windows 上拉起控制台程序时不开窗口（`CREATE_NO_WINDOW`）：app 和宿主都没有控制台，不然每拉起一次就闪
/// 一个黑窗。别的系统上什么都不做。
pub fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, 0x0800_0000);
    #[cfg(not(windows))]
    let _ = command;
}

/// 拉起之前调：Unix 上让子进程自成一个进程组，组号就是它的进程号；Windows 上不给它开控制台窗口。
pub fn isolate(command: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    hide_window(command);
}

/// 强杀 `isolate` 过的子进程 `pid` 和它的子孙。要在收尸之前调，不然进程号可能已经给了别的进程。
/// shortcut: Windows 上进程已经退出时 taskkill 找不到这棵树，留下的子孙进程不杀；真碰上再改用 Job 对象。
pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(pid) {
        // SAFETY: 只是给自己拉起的那个进程组发信号，不碰内存。
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    #[cfg(windows)]
    {
        let mut command = Command::new("taskkill");
        command.args(["/T", "/F", "/PID", &pid.to_string()]).stdin(Stdio::null()).stdout(Stdio::null());
        hide_window(&mut command);
        let _ = command.stderr(Stdio::null()).status();
    }
}

/// `output_within` 没拿到输出的原因。
#[derive(Debug)]
pub enum RunError {
    /// 拉不起来。
    Spawn(io::Error),
    /// 等它退出时出错。
    Wait(io::Error),
    /// 到点没跑完，已经连同子孙一起结束了。
    Timeout,
}

/// 跑完 `command` 拿输出（标准输入是空的）；`timeout` 内没跑完时连同它拉起的子孙一起结束。
pub fn output_within(command: &mut Command, timeout: Duration) -> Result<Output, RunError> {
    output_from(command, Stdio::null(), timeout)
}

/// 跑完 `command` 拿输出，标准输入是 `stdin`；`timeout` 内没跑完时连同它拉起的子孙一起结束（`isolate`、`kill_tree`）。
/// 输出另起线程读，多过管道的缓冲时它不会卡在写上；到点时不等这两个线程：脱离了进程组的子孙进程可能还拿着
/// 管道。两个管道都读到头了才收尸：收了尸它的进程号就可能给了别的进程，到点时会杀到别人。
pub fn output_from(command: &mut Command, stdin: Stdio, timeout: Duration) -> Result<Output, RunError> {
    command.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped());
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
                kill_tree(child.id());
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

/// 系统的 curl。Windows 上 `Command` 先找 System32 再找 PATH，所以先按 PATH 找 `curl.exe`，用户自己装的
/// 新版排在系统自带的前面；PATH 里的空段和相对段会按当前目录找，不认。
pub fn curl_program() -> PathBuf {
    #[cfg(windows)]
    let program = std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("curl.exe"))
                .find(|exe| exe.is_file())
        })
        .unwrap_or_else(|| "curl.exe".into());
    #[cfg(not(windows))]
    let program = "curl".into();
    program
}

/// curl 的报错说的是 Schannel 查不到证书的吊销状态：`CRYPT_E_NO_REVOCATION_CHECK`、`CRYPT_E_REVOCATION_OFFLINE`。
pub fn revocation_unchecked(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    ["0x80092012", "0x80092013"].iter().any(|code| error.contains(code))
}

/// curl 配置文件（`--config`）里带引号的字符串：反斜杠、引号和控制字符转义，两头的引号也带上。
pub fn curl_config_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0b}' => out.push_str("\\v"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}
