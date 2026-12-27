//! 从别的进程看和吩咐自带的引擎：启用、停用，改设置，问它怎么样了。

use std::{
    ffi::OsString,
    fs, io,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::{Package, setup};
use runode_paths::Dirs;
use runode_types::{
    container::EngineKind,
    engine::{EngineCommand, EngineSettings, EngineStatus, OwnEngine},
};

use super::{Answer, Ask, DOCKER, GLANCE, UNLINKED, WATCH_WAIT, platform, tools};
use crate::host_client::UnixStream;

/// 等引擎的进程起来最多这么久：刚退出过时 launchd 要隔十秒才肯再拉起。
const LAUNCH_WAIT: Duration = Duration::from_secs(15);

/// 引擎的进程没在跑时，隔这么久看一次它起来没有。
const POLL: Duration = Duration::from_millis(300);

/// 没启用时隔这么久看一次。
const DISABLED_POLL: Duration = Duration::from_secs(1);

/// 看一眼有没有容器在跑最多等这么久。
const GLANCE_WAIT: Duration = Duration::from_secs(1);

const SETTINGS: &str = "settings.json";

/// 上次启动时没能把磁盘上限缩小到多少 GB。缩成了，或者用户又改了上限，就没有这个文件。
const UNSHRUNK: &str = "unshrunk";

fn unshrunk(root: &Path) -> Option<u32> {
    fs::read_to_string(root.join(UNSHRUNK)).ok()?.parse().ok()
}

/// 存着的设置，没存过时是给这台电脑的默认值。
pub(super) fn settings(root: &Path) -> io::Result<EngineSettings> {
    match fs::read(root.join(SETTINGS)) {
        Ok(text) => Ok(serde_json::from_slice(&text)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let (cpus, memory) = runode_linux_vm::computer();
            Ok(EngineSettings::for_computer(cpus, memory))
        }
        Err(err) => Err(err),
    }
}

fn save(root: &Path, settings: EngineSettings) -> io::Result<()> {
    let (cpus, memory) = runode_linux_vm::computer();
    let fits = (1..=cpus).contains(&settings.cpus) && (1..=memory).contains(&settings.memory);
    if !fits || !(8..=8192).contains(&settings.disk) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "this computer cannot give the engine that much"));
    }
    fs::create_dir_all(root)?;
    runode_paths::replace_file(&root.join(SETTINGS), &serde_json::to_vec_pretty(&settings)?)
}

/// 启动时要 `wanted` GB 的磁盘，真有 `real`：没能缩小时把设置改成真有的，记在 `UNSHRUNK` 里。用户又改过的不动。
pub(super) fn settle_disk(root: &Path, wanted: u32, real: u32) -> io::Result<()> {
    let settings = settings(root)?;
    if real > wanted && settings.disk == wanted {
        save(root, EngineSettings { disk: real, ..settings })?;
        return fs::write(root.join(UNSHRUNK), wanted.to_string());
    }
    let _ = fs::remove_file(root.join(UNSHRUNK));
    Ok(())
}

/// 问引擎的进程一件事，一直等到它回话；它没在跑时报 `NotFound` 或 `ConnectionRefused`，不拉起它。
fn ask(dirs: &Dirs, ask: &Ask) -> io::Result<Answer> {
    ask_within(dirs, ask, None)
}

/// 有 `limit` 时最多等这么久。
fn ask_within(dirs: &Dirs, ask: &Ask, limit: Option<Duration>) -> io::Result<Answer> {
    let socket = dirs.engine_socket_file("").ok_or(io::ErrorKind::NotFound)?;
    // Windows 上没人听时报的错有好几种。
    let absent = |err| if cfg!(windows) { io::ErrorKind::NotFound.into() } else { err };
    let stream = UnixStream::connect(socket).map_err(absent)?;
    stream.set_read_timeout(limit)?;
    let mut line = serde_json::to_vec(ask)?;
    line.push(b'\n');
    (&stream).write_all(&line)?;
    let mut answer = String::new();
    BufReader::new(&stream).read_line(&mut answer)?;
    if answer.is_empty() {
        return Err(io::ErrorKind::ConnectionReset.into());
    }
    Ok(serde_json::from_str(&answer)?)
}

fn status(dirs: &Dirs, seen: Option<EngineStatus>) -> EngineStatus {
    let deadline = Instant::now() + WATCH_WAIT;
    loop {
        if let Ok(answer) = ask(dirs, &Ask::Status { seen: seen.clone() }) {
            return answer.status;
        }
        // 没在跑就是关着。
        let off = EngineStatus::default();
        if seen.as_ref() != Some(&off) || Instant::now() >= deadline {
            return off;
        }
        thread::sleep(if platform::is_enabled(dirs) { POLL } else { DISABLED_POLL });
    }
}

/// 自带的引擎里有没有用户的容器在跑。它的进程没在跑、刚起来还不答话时当没有，不拉起它。
pub(crate) fn runs_container() -> bool {
    let answer = ask_within(&Dirs::from_env(), &Ask::Status { seen: None }, Some(GLANCE_WAIT));
    answer.is_ok_and(|answer| answer.status.containers > 0)
}

/// 自带的引擎怎么样了；有 `seen` 时等到和它不一样，或者等满 `WATCH_WAIT`。这台电脑上不能用时为空。
pub(crate) fn answer(seen: Option<EngineStatus>) -> io::Result<Option<OwnEngine>> {
    let dirs = Dirs::from_env();
    let Some(root) = dirs.engine_dir().filter(|_| runode_linux_vm::supported()) else { return Ok(None) };
    let status = status(&dirs, seen);
    let settings = settings(&root)?;
    let mut wanted = vec![Package::Image];
    wanted.extend(settings.kubernetes.then_some(Package::K3s));
    wanted.extend(tools::missing(&root, &path(), &settings));
    wanted.retain(|package| !package.is_installed(&root));
    let (cpus, memory) = runode_linux_vm::computer();
    let enabled = platform::is_enabled(&dirs);
    Ok(Some(OwnEngine {
        enabled,
        settings,
        status,
        to_download: wanted.iter().map(|package| package.download_size()).sum(),
        disk_used: fs::metadata(runode_linux_vm::data_disk(&root)).map_or(0, |disk| platform::size_on_disk(&disk)),
        unshrunk: unshrunk(&root),
        domains_set_up: enabled && setup::is_set_up(&root),
        cpus,
        memory,
    }))
}

fn path() -> OsString {
    crate::process_env::user_path(None).unwrap_or_default()
}

/// 办一件事。
pub(crate) fn command(command: &EngineCommand) -> io::Result<()> {
    let dirs = Dirs::from_env();
    let root = dirs.engine_dir().ok_or_else(|| io::Error::other("no home directory"))?;
    match command {
        EngineCommand::Enable { current } => {
            if !runode_linux_vm::supported() {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "this computer cannot run the engine"));
            }
            platform::require()?;
            dirs.create_runtime_dir()?;
            save(&root, settings(&root)?)?;
            fs::write(root.join(UNLINKED), serde_json::to_vec(current)?)?;
            platform::register(&dirs)?;
            start(&dirs, &root)
        }
        EngineCommand::Start => start(&dirs, &root),
        EngineCommand::Stop => stop(&dirs, &Ask::Stop),
        EngineCommand::Set { settings } => {
            if settings.disk != self::settings(&root)?.disk {
                let _ = fs::remove_file(root.join(UNSHRUNK));
            }
            save(&root, *settings)?;
            let _ = ask(&dirs, &Ask::Reload);
            Ok(())
        }
        EngineCommand::SetUpDomains => setup::set_up(&root),
        EngineCommand::Disable => disable(&dirs, &root),
        EngineCommand::Delete => {
            // 系统可能又要用户同意，不同意时引擎和里面的东西都还没动。
            setup::undo(&root)?;
            disable(&dirs, &root)?;
            tools::unlink_plugins(&root);
            platform::remove_machine(&root)?;
            if root.exists() { fs::remove_dir_all(&root) } else { Ok(()) }
        }
    }
}

fn start(dirs: &Dirs, root: &Path) -> io::Result<()> {
    platform::wake(dirs)?;
    if cfg!(windows) || root.join(UNLINKED).exists() {
        retry(|| ask(dirs, &Ask::Link))?;
    }
    Ok(())
}

/// 照 `POLL` 试到办成，最多试 `LAUNCH_WAIT`。
pub(super) fn retry<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let deadline = Instant::now() + LAUNCH_WAIT;
    loop {
        match attempt() {
            Err(_) if Instant::now() < deadline => thread::sleep(POLL),
            done => return done,
        }
    }
}

/// app 或宿主起来时，让启用着的引擎有人连就能起来；没启用时什么也不做。
pub(crate) fn refresh() {
    let dirs = Dirs::from_env();
    if platform::is_enabled(&dirs)
        && let Err(err) = platform::refresh(&dirs)
    {
        tracing::warn!("cannot get the engine ready: {err}");
    }
}

/// dockerd 的配置文件，没有就先建一个空的。
pub(crate) fn daemon_file() -> io::Result<PathBuf> {
    let root = Dirs::from_env().engine_dir().ok_or_else(|| io::Error::other("no home directory"))?;
    let file = runode_linux_vm::daemon_json(&root);
    if !file.exists() {
        fs::create_dir_all(&root)?;
        fs::write(&file, "{\n}\n")?;
    }
    Ok(file)
}

/// 停下引擎用的吩咐。Windows 上它的进程不会自己退出，一起结束。
fn halt() -> Ask {
    if cfg!(windows) { Ask::Quit } else { Ask::Stop }
}

/// 让引擎停下，不等它停好；没在跑时什么也不做。
pub(crate) fn stop_soon() {
    if let Some(stream) = Dirs::from_env().engine_socket_file("").and_then(|socket| UnixStream::connect(socket).ok())
        && let Ok(mut line) = serde_json::to_vec(&halt())
    {
        line.push(b'\n');
        let _ = (&stream).write_all(&line);
    }
}

/// 没在跑的不用停。
fn stop(dirs: &Dirs, how: &Ask) -> io::Result<()> {
    match ask(dirs, how) {
        Err(err) if !matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => Err(err),
        _ => Ok(()),
    }
}

fn disable(dirs: &Dirs, root: &Path) -> io::Result<()> {
    stop(dirs, &halt())?;
    platform::unregister(dirs)?;
    for socket in ["", DOCKER, GLANCE] {
        if let Some(socket) = dirs.engine_socket_file(socket) {
            let _ = fs::remove_file(socket);
        }
    }
    tools::unlink(root, &path());
    let _ = fs::remove_file(root.join(UNLINKED));
    Ok(())
}

/// 界面查东西时连自带的引擎的哪里，它关着时为空：不经用户的 context 连，那样算有人在用，会把它叫醒。
pub(crate) fn reach(kind: EngineKind) -> Option<String> {
    let dirs = Dirs::from_env();
    let answer = ask(&dirs, &Ask::Status { seen: None }).ok()?;
    match kind {
        EngineKind::Docker => platform::endpoint(&dirs, GLANCE),
        EngineKind::Kubernetes => Some(format!("https://127.0.0.1:{}", answer.glance)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_that_did_not_take_goes_back_and_says_so() {
        let root = std::env::temp_dir().join(format!("runode-limit-{}", std::process::id()));
        let seen = |root: &Path| (settings(root).unwrap().disk, unshrunk(root));
        save(&root, EngineSettings { disk: 32, ..settings(&root).unwrap() }).unwrap();
        settle_disk(&root, 32, 32).unwrap();
        assert_eq!(seen(&root), (32, None));
        settle_disk(&root, 32, 128).unwrap();
        assert_eq!(seen(&root), (128, Some(32)));
        // 启动的时候用户又改了。
        save(&root, EngineSettings { disk: 64, ..settings(&root).unwrap() }).unwrap();
        settle_disk(&root, 32, 128).unwrap();
        assert_eq!(seen(&root), (64, None));
        fs::remove_dir_all(&root).unwrap();
    }
}
