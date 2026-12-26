//! 用户的 docker 和 kubectl：缺哪样，怎么让它们找得到自带的引擎。只加一个叫 `CONTEXT` 的 context，不动用户别的配置。

use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    io::Write as _,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use runode_linux_vm::Package;
use runode_paths::Dirs;
use runode_subprocess::{RunError, output_within};
use runode_types::{
    base64,
    engine::{CONTEXT, EngineSettings, KUBERNETES_PORT},
};

/// 改用户的配置最多等这么久。
const LIMIT: Duration = Duration::from_secs(20);

const PLUGINS: [(Package, &str); 2] = [(Package::Compose, "docker-compose"), (Package::Buildx, "docker-buildx")];

/// 用户没装时下载的 docker 和 kubectl 放在这里，runode 的终端把它排在 PATH 最后。
pub(crate) fn bin_dir(dirs: &Dirs) -> Option<PathBuf> {
    Some(dirs.engine_dir()?.join("bin"))
}

/// 用户自己装的 `program`，下载的那份不算。
fn installed(root: &Path, path: &OsStr, program: &str) -> Option<PathBuf> {
    let own = root.join("bin");
    env::split_paths(path).filter(|dir| *dir != own).map(|dir| dir.join(program)).find(|file| file.is_file())
}

/// `program` 用哪一份：用户自己装的，没有时用下载的。
fn program(root: &Path, path: &OsStr, program: &str) -> PathBuf {
    installed(root, path, program).unwrap_or_else(|| root.join("bin").join(program))
}

fn user_plugins() -> Option<PathBuf> {
    Some(env::home_dir()?.join(".docker/cli-plugins"))
}

/// 用户自己装了 docker 的插件 `name`。docker 在它自己的安装目录里也找，那里的插件跟着 docker 一起装。
fn has_plugin(root: &Path, path: &OsStr, name: &str) -> bool {
    let mut dirs =
        vec![PathBuf::from("/usr/local/lib/docker/cli-plugins"), "/usr/local/libexec/docker/cli-plugins".into()];
    dirs.push("/opt/homebrew/lib/docker/cli-plugins".into());
    dirs.extend(user_plugins());
    if let Some(docker) = installed(root, path, "docker").and_then(|docker| fs::canonicalize(docker).ok()) {
        dirs.extend(docker.ancestors().skip(2).take(2).map(|dir| dir.join("lib/docker/cli-plugins")));
    }
    dirs.iter().map(|dir| dir.join(name)).any(|plugin| plugin.is_file() && !is_ours(root, &plugin))
}

fn is_ours(root: &Path, link: &Path) -> bool {
    fs::read_link(link).is_ok_and(|target| target.starts_with(root))
}

/// 照 `settings` 用户还缺哪几样命令行工具，下载过的也列出来。
pub(super) fn missing(root: &Path, path: &OsStr, settings: &EngineSettings) -> Vec<Package> {
    let mut wanted = Vec::new();
    if installed(root, path, "docker").is_none() {
        wanted.push(Package::Docker);
    }
    wanted.extend(PLUGINS.into_iter().filter(|(_, name)| !has_plugin(root, path, name)).map(|(package, _)| package));
    if settings.kubernetes && installed(root, path, "kubectl").is_none() {
        wanted.push(Package::Kubectl);
    }
    wanted
}

fn run(program: &Path, args: &[&OsStr]) -> io::Result<()> {
    match output_within(Command::new(program).args(args), LIMIT) {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
        Err(RunError::Spawn(err) | RunError::Wait(err)) => Err(err),
        Err(RunError::Timeout) => Err(io::ErrorKind::TimedOut.into()),
    }
}

macro_rules! args {
    ($($arg:expr),* $(,)?) => { &[$(OsStr::new($arg)),*] };
}

/// docker 默认连的是这台电脑上的一个 socket，而它不在：没装别的引擎。
fn has_no_engine(docker: &Path) -> bool {
    let mut endpoint = Command::new(docker);
    endpoint.args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]);
    output_within(&mut endpoint, LIMIT).is_ok_and(|out| {
        let endpoint = String::from_utf8_lossy(&out.stdout);
        endpoint.trim().strip_prefix("unix://").is_some_and(|socket| !Path::new(socket).exists())
    })
}

/// 让 docker 有 `CONTEXT` 这个 context，用得上下载的插件；`current` 照 `EngineCommand::Enable`。
pub(super) fn link_docker(root: &Path, path: &OsStr, current: Option<bool>) -> io::Result<()> {
    if let Some(dir) = user_plugins() {
        for (package, name) in PLUGINS {
            let (plugin, link) = (package.path(root), dir.join(name));
            if plugin.is_file() && fs::symlink_metadata(&link).is_err() {
                fs::create_dir_all(&dir)?;
                symlink(plugin, link)?;
            }
        }
    }
    let docker = program(root, path, "docker");
    let socket = Dirs::from_env().engine_socket_file(super::DOCKER).ok_or_else(|| io::Error::other("no socket"))?;
    let host = format!("host=unix://{}", socket.display());
    if run(&docker, args!["context", "inspect", CONTEXT]).is_ok() {
        run(&docker, args!["context", "update", CONTEXT, "--docker", &host])?;
    } else {
        run(&docker, args!["context", "create", CONTEXT, "--description", "Runode", "--docker", &host])?;
    }
    if current.unwrap_or_else(|| has_no_engine(&docker)) {
        run(&docker, args!["context", "use", CONTEXT])
    } else {
        Ok(())
    }
}

/// 照 k3s 的 `config` 让 kubectl 有 `CONTEXT` 这个 context。用户一个 context 都没选时才默认连它。
pub(super) fn link_kubernetes(root: &Path, path: &OsStr, config: &str) -> io::Result<()> {
    let seen = root.join("kubeconfig");
    if fs::read_to_string(&seen).is_ok_and(|seen| seen == config) {
        return Ok(());
    }
    let kubectl = program(root, path, "kubectl");
    let secret = |key: &str| -> io::Result<PathBuf> {
        let value = config.lines().find_map(|line| line.trim().strip_prefix(key)?.strip_prefix(": "));
        let bytes = value.and_then(base64::decode).ok_or_else(|| io::Error::other(format!("k3s gave no {key}")))?;
        let file = root.join(format!("{key}.tmp"));
        let _ = fs::remove_file(&file);
        runode_paths::private_options().write(true).create_new(true).open(&file)?.write_all(&bytes)?;
        Ok(file)
    };
    let files = [secret("certificate-authority-data")?, secret("client-certificate-data")?, secret("client-key-data")?];
    let [authority, certificate, key] = &files;
    let server = format!("https://127.0.0.1:{KUBERNETES_PORT}");
    let done = run(
        &kubectl,
        args![
            "config",
            "set-cluster",
            CONTEXT,
            "--server",
            &server,
            "--embed-certs=true",
            "--certificate-authority",
            authority,
        ],
    )
    .and_then(|()| {
        run(
            &kubectl,
            args![
                "config",
                "set-credentials",
                CONTEXT,
                "--embed-certs=true",
                "--client-certificate",
                certificate,
                "--client-key",
                key,
            ],
        )
    })
    .and_then(|()| run(&kubectl, args!["config", "set-context", CONTEXT, "--cluster", CONTEXT, "--user", CONTEXT]));
    for file in &files {
        let _ = fs::remove_file(file);
    }
    done?;
    if run(&kubectl, args!["config", "current-context"]).is_err() {
        run(&kubectl, args!["config", "use-context", CONTEXT])?;
    }
    let _ = fs::remove_file(&seen);
    runode_paths::private_options().write(true).create_new(true).open(&seen)?.write_all(config.as_bytes())
}

/// 从 docker 和 kubectl 的配置里去掉 `CONTEXT`，本来没有的不算错。
pub(super) fn unlink(root: &Path, path: &OsStr) {
    let docker = program(root, path, "docker");
    // 默认连着它时，先换回 docker 自己的默认，不然删不掉。
    let current = output_within(Command::new(&docker).args(["context", "show"]), LIMIT);
    if current.is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim() == CONTEXT) {
        let _ = run(&docker, args!["context", "use", "default"]);
    }
    let _ = run(&docker, args!["context", "rm", CONTEXT]);
    if !root.join("kubeconfig").exists() {
        return;
    }
    let kubectl = program(root, path, "kubectl");
    let current = output_within(Command::new(&kubectl).args(["config", "current-context"]), LIMIT);
    if current.is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim() == CONTEXT) {
        let _ = run(&kubectl, args!["config", "unset", "current-context"]);
    }
    for what in ["delete-context", "delete-cluster", "delete-user"] {
        let _ = run(&kubectl, args!["config", what, CONTEXT]);
    }
    let _ = fs::remove_file(root.join("kubeconfig"));
}

/// 去掉指着下载的插件的链接。
pub(super) fn unlink_plugins(root: &Path) {
    for (_, name) in PLUGINS {
        if let Some(link) = user_plugins().map(|dir| dir.join(name)).filter(|link| is_ours(root, link)) {
            let _ = fs::remove_file(link);
        }
    }
}

/// `path` 最后加上 `bin_dir`。
pub(crate) fn with_bin_dir(path: OsString, dirs: &Dirs) -> OsString {
    let own = bin_dir(dirs);
    env::join_paths(env::split_paths(&path).filter(|dir| Some(dir) != own.as_ref()).chain(own.clone())).unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_user_lacks_is_wanted() {
        let dir = env::temp_dir().join(format!("runode-tools-{}", std::process::id()));
        let (root, theirs) = (dir.join("engine"), dir.join("theirs"));
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(&theirs).unwrap();
        // 下载过的那份不算用户装的，还要跟着更新。
        fs::write(root.join("bin/docker"), "").unwrap();
        let path = env::join_paths([&theirs, &root.join("bin")]).unwrap();
        let settings = EngineSettings { kubernetes: true, ..EngineSettings::for_computer(8, 16) };
        let wanted = missing(&root, &path, &settings);
        assert!(wanted.contains(&Package::Docker) && wanted.contains(&Package::Kubectl));
        assert_eq!(program(&root, &path, "docker"), root.join("bin/docker"));
        fs::write(theirs.join("docker"), "").unwrap();
        assert!(!missing(&root, &path, &settings).contains(&Package::Docker));
        assert_eq!(program(&root, &path, "docker"), theirs.join("docker"));
        // 没开 k3s 时用不上 kubectl。
        let settings = EngineSettings { kubernetes: false, ..settings };
        assert!(!missing(&root, &path, &settings).contains(&Package::Kubectl));
        fs::remove_dir_all(&dir).unwrap();
    }
}
