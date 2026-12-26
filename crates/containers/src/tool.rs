//! 找到并跑 docker 和 kubectl。

use std::{
    env,
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    time::Duration,
};

use runode_subprocess::{RunError, output_within};
use runode_types::container::EngineKind;

/// 列东西、查状态最多等这么久：context 可能在 ssh 后面。
pub(crate) const QUICK: Duration = Duration::from_secs(30);
/// 停容器、删东西最多等这么久：docker 先等进程自己退 10 秒，几个一起停时更久。
pub(crate) const SLOW: Duration = Duration::from_secs(120);

/// k3s 自己写的 kubeconfig，用户没配过 kubectl 时用它。
const K3S_CONFIG: &str = "/etc/rancher/k3s/k3s.yaml";

static SEARCH_PATH: OnceLock<OsString> = OnceLock::new();

/// 自带的引擎。
struct Own {
    context: &'static str,
    /// 不经 context 连到它的地址。
    reach: fn(EngineKind) -> Option<String>,
}

static OWN: OnceLock<Own> = OnceLock::new();

pub(crate) fn set_own(context: &'static str, reach: fn(EngineKind) -> Option<String>) {
    let _ = OWN.set(Own { context, reach });
}

/// 告诉 `command` 连 `context`；是自带的引擎时用 `flag` 换成直接连的地址。
fn choose(command: &mut Command, context: &str, kind: EngineKind, flag: &str) -> io::Result<()> {
    let own = OWN.get().filter(|own| own.context == context);
    let address = own.map(|own| {
        (own.reach)(kind).ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "the engine is stopped"))
    });
    // docker 不许同时写 context 和地址；kubectl 的地址只换掉 context 里的那一项，凭据照旧要它。
    if kind == EngineKind::Kubernetes || address.is_none() {
        command.args(["--context", context]);
    }
    if let Some(address) = address {
        command.args([flag, &address?]);
    }
    Ok(())
}

pub(crate) fn set_search_path(path: OsString) {
    let _ = SEARCH_PATH.set(path);
}

fn search_path() -> OsString {
    SEARCH_PATH.get().cloned().or_else(|| env::var_os("PATH")).unwrap_or_default()
}

/// 按 PATH 找 `program`。
pub(crate) fn find(program: &str) -> Option<PathBuf> {
    let name = format!("{program}{}", env::consts::EXE_SUFFIX);
    env::split_paths(&search_path()).map(|dir| dir.join(&name)).find(|path| path.is_file())
}

/// 怎么跑 kubectl。
pub(crate) struct Kubectl {
    pub(crate) program: PathBuf,
    /// `program` 是 k3s，kubectl 是它的子命令。
    pub(crate) k3s: bool,
    /// 要另外指定的 kubeconfig。
    pub(crate) config: Option<&'static str>,
}

pub(crate) fn kubectl() -> Option<Kubectl> {
    let (program, k3s) = match find("kubectl") {
        Some(program) => (program, false),
        None => (find("k3s")?, true),
    };
    let own = env::var_os("KUBECONFIG").is_some()
        || env::home_dir().is_some_and(|home| home.join(".kube").join("config").is_file());
    let config = (!own && File::open(Path::new(K3S_CONFIG)).is_ok()).then_some(K3S_CONFIG);
    Some(Kubectl { program, k3s, config })
}

/// 跑 docker 的命令，`context` 里的。
pub(crate) fn docker_in(context: &str) -> io::Result<Command> {
    let mut command = docker()?;
    choose(&mut command, context, EngineKind::Docker, "--host")?;
    Ok(command)
}

pub(crate) fn docker() -> io::Result<Command> {
    find("docker").map(command).ok_or_else(|| missing("docker"))
}

/// 跑 kubectl 的命令，`context` 里的。
pub(crate) fn kubectl_in(context: &str) -> io::Result<Command> {
    let mut command = kubectl_command()?;
    choose(&mut command, context, EngineKind::Kubernetes, "--server")?;
    Ok(command)
}

pub(crate) fn kubectl_command() -> io::Result<Command> {
    let tool = kubectl().ok_or_else(|| missing("kubectl"))?;
    let mut command = command(tool.program);
    if tool.k3s {
        command.arg("kubectl");
    }
    if let Some(config) = tool.config {
        command.env("KUBECONFIG", config);
    }
    Ok(command)
}

fn missing(program: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{program} is not installed"))
}

/// docker 要在 PATH 里找 ssh 和取登录凭据的 `docker-credential-*`，kubectl 找各家云的登录插件。
fn command(program: PathBuf) -> Command {
    let mut command = Command::new(program);
    command.env("PATH", search_path());
    runode_subprocess::hide_window(&mut command);
    command
}

/// 跑完 `command`，返回标准输出。没成功时错误里是它说的话。
pub(crate) fn run(command: &mut Command, timeout: Duration) -> io::Result<String> {
    let name = command.get_program().to_string_lossy().rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
    let output = output_within(command, timeout).map_err(|err| match err {
        RunError::Spawn(err) => io::Error::new(err.kind(), format!("cannot run {name}: {err}")),
        RunError::Wait(err) => io::Error::other(format!("cannot wait for {name}: {err}")),
        RunError::Timeout => {
            io::Error::new(io::ErrorKind::TimedOut, format!("{name} did not finish in {}s", timeout.as_secs()))
        }
    })?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    Err(io::Error::other(if said.is_empty() { format!("{name} failed ({})", output.status) } else { said.to_owned() }))
}

/// `text` 每行一个 JSON，解成 `T`。
pub(crate) fn json_lines<T: serde::de::DeserializeOwned>(text: &str) -> io::Result<Vec<T>> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).map_err(io::Error::from))
        .collect()
}
