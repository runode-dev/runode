//! 跑各平台自带的命令行工具。

use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use runode_subprocess::{RunError, output_from};

/// 查状态、点按这类很快就有结果的命令最多等这么久。
pub(crate) const QUICK: Duration = Duration::from_secs(20);
/// 等模拟器起来、开完机、关完机时每隔这么久看一次。
pub(crate) const POLL: Duration = Duration::from_millis(500);

/// 找用户装的工具用的 PATH，没设时用这个进程的。
static SEARCH_PATH: OnceLock<OsString> = OnceLock::new();

pub(crate) fn set_search_path(path: OsString) {
    let _ = SEARCH_PATH.set(path);
}

pub(crate) fn search_path() -> OsString {
    SEARCH_PATH.get().cloned().or_else(|| env::var_os("PATH")).unwrap_or_default()
}

/// 跑完 `command`，返回标准输出。没成功时错误里带上它说的话。
pub(crate) fn run(command: &mut Command, timeout: Duration) -> io::Result<Vec<u8>> {
    let output = output(command, Stdio::null(), timeout)?;
    succeeded(command, output)
}

/// `run`，标准输出当文字返回。
pub(crate) fn text(command: &mut Command, timeout: Duration) -> io::Result<String> {
    run(command, timeout).map(|out| String::from_utf8_lossy(&out).into_owned())
}

/// 这台电脑上各个进程的命令行，一行一个。只有 Unix 上有。
pub(crate) fn processes() -> io::Result<String> {
    text(Command::new("/bin/ps").args(["-axww", "-o", "command="]), QUICK)
}

/// 用系统的 curl 取 `url`，取到的内容写到标准输出。
pub(crate) fn curl(url: &str) -> Command {
    let mut command = Command::new(runode_subprocess::curl_program());
    command.args(["-q", "-fsSL", "--proto", "=https", "--max-time", "15", url]);
    command
}

/// `run`，`text` 从标准输入交给它。
#[cfg(target_os = "macos")]
pub(crate) fn feed(command: &mut Command, text: &str, timeout: Duration) -> io::Result<Vec<u8>> {
    use std::io::Write as _;
    let (stdin, mut writer) = io::pipe()?;
    let text = text.to_owned();
    // 没读标准输入就退出的写不进去，不算错，看它的退出码。
    thread::spawn(move || writer.write_all(text.as_bytes()));
    let output = output(command, stdin.into(), timeout)?;
    succeeded(command, output)
}

/// 跑完 `command`，不管它成没成功。
pub(crate) fn output(command: &mut Command, stdin: Stdio, timeout: Duration) -> io::Result<Output> {
    output_from(command, stdin, timeout).map_err(|err| {
        let name = name(command);
        match err {
            RunError::Spawn(err) => io::Error::new(err.kind(), format!("cannot run {name}: {err}")),
            RunError::Wait(err) => io::Error::other(format!("cannot wait for {name}: {err}")),
            RunError::Timeout => {
                io::Error::new(io::ErrorKind::TimedOut, format!("{name} did not finish in {}s", timeout.as_secs()))
            }
        }
    })
}

fn succeeded(command: &Command, output: Output) -> io::Result<Vec<u8>> {
    if output.status.success() {
        return Ok(output.stdout);
    }
    let said = if output.stderr.trim_ascii().is_empty() { &output.stdout } else { &output.stderr };
    Err(io::Error::other(format!("{} failed: {}", name(command), String::from_utf8_lossy(said).trim())))
}

/// 用 `command` 起模拟器 `name`，等到 `started` 说它起来了；它自己退了、`timeout` 内没起来都是错。它不跟着这个进程退出，日志
/// 写在 `logs` 里。
pub(crate) fn launch(
    mut command: Command,
    name: &str,
    logs: &Path,
    timeout: Duration,
    started: impl Fn() -> io::Result<bool>,
) -> io::Result<()> {
    fs::create_dir_all(logs)?;
    let log = log_file(logs, name);
    let out = File::create(&log)?;
    command.stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
    runode_subprocess::isolate(&mut command);
    let mut child = command.spawn()?;
    let launched = wait_started(&mut child, name, &log, timeout, started);
    // 自己退了的已经收过尸，进程号可能归了别的进程。
    if launched.is_err() && matches!(child.try_wait(), Ok(None)) {
        runode_subprocess::kill_tree(child.id());
    }
    thread::spawn(move || child.wait());
    launched
}

/// 模拟器 `name` 起来时打出的字写在这里。
pub(crate) fn log_file(logs: &Path, name: &str) -> PathBuf {
    logs.join(format!("{name}.log"))
}

/// 等到 `started` 说起来了。`child` 自己退了时，错误里带上日志 `log` 的最后一行。
fn wait_started(
    child: &mut Child,
    name: &str,
    log: &Path,
    timeout: Duration,
    started: impl Fn() -> io::Result<bool>,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    while !started()? {
        if let Some(status) = child.try_wait()? {
            let said = fs::read(log).unwrap_or_default();
            let said = String::from_utf8_lossy(&said);
            let last = said.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default();
            return Err(io::Error::other(format!("the emulator quit ({status}): {last} (log: {})", log.display())));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{name} did not start in {}s (log: {})", timeout.as_secs(), log.display()),
            ));
        }
        thread::sleep(POLL);
    }
    Ok(())
}

/// 给交给手机里的 sh 的参数加引号。
pub(crate) fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn name(command: &Command) -> String {
    command.get_program().to_string_lossy().rsplit(['/', '\\']).next().unwrap_or_default().to_owned()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// 比管道的缓冲还长的字都交得过去；不读也不退出的到点就结束。
    #[test]
    fn feeds_the_text_within_the_time() {
        let long = "字".repeat(100_000);
        assert_eq!(feed(&mut Command::new("/bin/cat"), &long, QUICK).unwrap(), long.as_bytes());
        let err = feed(Command::new("/bin/sleep").arg("30"), &long, Duration::from_millis(200)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
