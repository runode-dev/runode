//! 自带引擎的 WSL 发行版：装上，换成新的，删掉。

use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use runode_subprocess::{RunError, hide_window, output_from, output_within};
use runode_types::engine::CONTEXT;

/// 能用的最老的 WSL：再老的内核里还有第一版的 cgroup，跑不了 k3s。
const OLDEST: (u32, u32, u32) = (2, 5, 1);

/// 问 WSL 一件事、停一个发行版最多等多久。
const LIMIT: Duration = Duration::from_secs(30);

/// 装上或者换新的最多等多久。
const PUT_LIMIT: Duration = Duration::from_secs(600);

/// 系统自带的程序，按完整路径找，免得用到 PATH 上同名的。
pub fn system_program(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32").join(name)
}

/// 发行版的磁盘，镜像、容器和卷都在里面。
pub fn data_disk(root: &Path) -> PathBuf {
    folder(root).join("ext4.vhdx")
}

/// 磁盘多大由 WSL 管。
pub fn is_shrinking_disk(_root: &Path) -> bool {
    false
}

/// 里面挂好了数据盘。多大由 WSL 管，不算比设置里要的大。
pub fn settle_disk(_root: &Path) -> io::Result<u32> {
    Ok(0)
}

fn folder(root: &Path) -> PathBuf {
    root.join("distro")
}

fn wsl<S: AsRef<OsStr>>(args: impl IntoIterator<Item = S>) -> Command {
    let mut command = Command::new(system_program("wsl.exe"));
    command.args(args).env("WSL_UTF8", "1");
    hide_window(&mut command);
    command
}

/// 在发行版里以 root 跑一个程序，它的标准输入输出就是这条命令的。
pub(super) fn inside(program: &[&str]) -> Command {
    let mut command = wsl(["--distribution", CONTEXT, "--user", "root", "--cd", "/", "--exec"]);
    command.args(program);
    command
}

/// 跑完一条命令，返回它的标准输出，出错时带上它说的原因：wsl.exe 自己的写在标准输出上。
fn run(command: &mut Command, input: Stdio, limit: Duration) -> io::Result<String> {
    match output_from(command, input, limit) {
        Ok(output) if output.status.success() => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        Ok(output) => {
            let said = [output.stderr, output.stdout].map(|said| String::from_utf8_lossy(&said).trim().to_owned());
            let reason = said.into_iter().find(|said| !said.is_empty());
            Err(io::Error::other(reason.unwrap_or_else(|| output.status.to_string())))
        }
        Err(RunError::Spawn(err) | RunError::Wait(err)) => Err(err),
        Err(RunError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "WSL does not answer; run `wsl --shutdown` in a terminal or restart Windows, then try again",
        )),
    }
}

/// 没装 WSL 或者太老时报错，写明该怎么办。
pub fn require_wsl() -> io::Result<()> {
    // 没装时系统带的那个 wsl.exe 不认得 `--version`。
    let output = output_within(&mut wsl(["--version"]), LIMIT).ok().filter(|output| output.status.success());
    let reason = match output.and_then(|output| version(&String::from_utf8_lossy(&output.stdout))) {
        Some(version) if version >= OLDEST => return Ok(()),
        Some((major, minor, patch)) => format!(
            "WSL {major}.{minor}.{patch} is too old for the engine; run `wsl --update` in a terminal, then try again"
        ),
        None => "the engine needs the Windows Subsystem for Linux; run `wsl --install --no-distribution` in a \
                 terminal, restart Windows if it asks you to, then try again"
            .to_owned(),
    };
    Err(io::Error::new(io::ErrorKind::Unsupported, reason))
}

/// `wsl --version` 里头一个版本号，就是 WSL 自己的；前面的字跟着系统的语言变。
fn version(text: &str) -> Option<(u32, u32, u32)> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let mut parts = text[start..].split(|c: char| !c.is_ascii_digit()).map(|part| part.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// 有没有叫 `CONTEXT` 的发行版。
fn is_registered() -> io::Result<bool> {
    let names = run(&mut wsl(["--list", "--all", "--quiet"]), Stdio::null(), LIMIT)?;
    Ok(names.lines().any(|name| name.trim().eq_ignore_ascii_case(CONTEXT)))
}

/// 用 `archive` 这份根文件系统装上发行版；已经有的只换掉系统里的文件，镜像、容器和卷留着。
pub fn put_distro(root: &Path, archive: &Path) -> io::Result<()> {
    require_wsl()?;
    if !is_registered()? {
        let mut import = wsl(["--import", CONTEXT]);
        import.arg(folder(root)).arg(archive).args(["--version", "2"]);
        return run(&mut import, Stdio::null(), PUT_LIMIT).map(drop);
    }
    if !data_disk(root).exists() {
        return Err(io::Error::other(format!(
            "there is already a WSL distribution named {CONTEXT} that is not Runode's; export it under another name \
             and unregister it"
        )));
    }
    // 按文件叫 busybox：上次解到一半停了的话，指着它的 `tar` 这些链接还没建好。
    let unpack = &mut inside(&["/bin/busybox", "tar", "-xJf", "-", "-C", "/"]);
    let unpacked = run(unpack, File::open(archive)?.into(), PUT_LIMIT);
    let _ = terminate();
    unpacked.map(drop)
}

/// 停下发行版里还在跑的一切。
pub(super) fn terminate() -> io::Result<()> {
    run(&mut wsl(["--terminate", CONTEXT]), Stdio::null(), LIMIT)
        .map(drop)
        .inspect_err(|err| tracing::warn!("cannot terminate the distribution: {err}"))
}

/// 从 WSL 里删掉装在 `root` 下的发行版，连同里面的数据。没装过时什么也不做。
pub fn unregister(root: &Path) -> io::Result<()> {
    // 磁盘不在这里的，是用户自己同名的发行版。
    if !data_disk(root).exists() || !is_registered()? {
        return Ok(());
    }
    run(&mut wsl(["--unregister", CONTEXT]), Stdio::null(), LIMIT)?;
    if folder(root).exists() { fs::remove_dir_all(folder(root)) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_in_any_language() {
        assert_eq!(version("WSL version: 2.5.9.0\r\nKernel version: 6.6.87.2-1\r\n"), Some((2, 5, 9)));
        assert_eq!(version("WSL 版本: 3.0.5.0\r\n内核版本: 6.18.0\r\n"), Some((3, 0, 5)));
        assert_eq!(version("The Windows Subsystem for Linux is not installed."), None);
        assert_eq!(version("version 2"), None);
    }
}
