//! 用系统的 curl 下载大文件。

use std::{
    fs, io,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

/// 把 `url` 下到 `part`，接着上次没下完的部分下，不时调 `progress(已有的字节)`；`cancel` 置位时停下，报
/// `Interrupted`。要令牌才给的带上 `bearer`，它会出现在进程表里，只能是谁都拿得到的那种。跟环境变量里的代理；macOS、
/// Windows 10 起和常见的 Linux 发行版都自带 curl，不必为下载另带 HTTP 和 TLS 库。Windows 上的 curl 用
/// Schannel，查不到证书吊销状态（代理或网络拦了吊销列表）时整个握手失败，这时不查吊销重下一次，所以下完的
/// 文件要由调用方另外核对内容。
pub fn download(
    url: &str,
    bearer: Option<&str>,
    part: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> io::Result<()> {
    match download_once(url, bearer, part, cancel, progress, false) {
        Err(err) if cfg!(windows) && crate::revocation_unchecked(&err.to_string()) => {
            download_once(url, bearer, part, cancel, progress, true)
        }
        result => result,
    }
}

fn download_once(
    url: &str,
    bearer: Option<&str>,
    part: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
    no_revoke: bool,
) -> io::Result<()> {
    let mut command = Command::new(crate::curl_program());
    crate::hide_window(&mut command);
    command
        // 不读 `~/.curlrc`，只在最前面才管用。
        .arg("-q")
        .args(["--fail", "--location", "--silent", "--show-error", "--continue-at", "-"])
        // 连不上的源（比如国内连 HuggingFace）早点放弃、换下一个；连上了但一直没数据也算失败。
        .args(["--connect-timeout", "10", "--speed-limit", "1024", "--speed-time", "30"])
        .arg("--output")
        .arg(part)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(bearer) = bearer {
        // 跳转到别的主机时 curl 自己不带它。
        command.args(["--oauth2-bearer", bearer]);
    }
    if no_revoke {
        command.arg("--ssl-no-revoke");
    }
    let mut child = command.spawn().map_err(|err| io::Error::new(err.kind(), format!("cannot run curl: {err}")))?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        progress(fs::metadata(part).map_or(0, |m| m.len()));
        thread::sleep(Duration::from_millis(250));
    };
    if !status.success() {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        return Err(io::Error::other(format!("curl {status}: {}", stderr.trim())));
    }
    Ok(())
}
