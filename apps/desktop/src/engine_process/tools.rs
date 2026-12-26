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
use serde_json::Value;

/// 改用户的配置最多等这么久。
const LIMIT: Duration = Duration::from_secs(20);

/// 默认的 docker context 换成自带的引擎之前是哪一个，记在引擎目录的这个文件里。
const BEFORE: &str = "docker-context-before";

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

/// 跑一条命令，返回它的标准输出，去掉头尾的空白。环境里指定的引擎不算：这里读和改的是存着的配置。
fn read(program: &Path, args: &[&OsStr]) -> io::Result<String> {
    let mut command = Command::new(program);
    command.args(args).env_remove("DOCKER_HOST").env_remove("DOCKER_CONTEXT");
    match output_within(&mut command, LIMIT) {
        Ok(output) if output.status.success() => Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
        Ok(output) => Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
        Err(RunError::Spawn(err) | RunError::Wait(err)) => Err(err),
        Err(RunError::Timeout) => Err(io::ErrorKind::TimedOut.into()),
    }
}

fn run(program: &Path, args: &[&OsStr]) -> io::Result<()> {
    read(program, args).map(drop)
}

macro_rules! args {
    ($($arg:expr),* $(,)?) => { &[$(OsStr::new($arg)),*] };
}

const ENDPOINT: &str = "{{.Endpoints.docker.Host}}";

/// docker 默认连的是这台电脑上的一个 socket，而它不在：没装别的引擎。
fn has_no_engine(docker: &Path) -> bool {
    read(docker, args!["context", "inspect", "--format", ENDPOINT])
        .is_ok_and(|endpoint| endpoint.strip_prefix("unix://").is_some_and(|socket| !Path::new(socket).exists()))
}

/// 自带的引擎的 docker 地址。
fn own_endpoint() -> io::Result<String> {
    let socket = Dirs::from_env().engine_socket_file(super::DOCKER).ok_or_else(|| io::Error::other("no socket"))?;
    Ok(format!("unix://{}", socket.display()))
}

/// 已经有的名叫 `CONTEXT` 的 `what` 连的不是自带的引擎，是用户自己的。
fn taken(what: &str) -> io::Error {
    io::Error::other(format!("there is already a {what} named {CONTEXT} that connects elsewhere; rename or remove it"))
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
    let own = own_endpoint()?;
    match read(&docker, args!["context", "inspect", CONTEXT, "--format", ENDPOINT]) {
        Ok(endpoint) if endpoint == own => {}
        Ok(_) => return Err(taken("docker context")),
        Err(_) => {
            let host = format!("host={own}");
            run(&docker, args!["context", "create", CONTEXT, "--description", "Runode", "--docker", &host])?;
        }
    }
    if !current.unwrap_or_else(|| has_no_engine(&docker)) {
        return Ok(());
    }
    let before = read(&docker, args!["context", "show"])?;
    if before != CONTEXT {
        fs::write(root.join(BEFORE), before)?;
        run(&docker, args!["context", "use", CONTEXT])?;
    }
    Ok(())
}

/// kubectl 的配置里名叫 `CONTEXT` 的几样是谁的。
#[derive(Debug, PartialEq, Eq)]
enum Named {
    Nobody,
    /// 连自带的 k3s 的，可能只写了一半。
    Ours,
    /// 用户自己的，连的是别处。
    Theirs,
}

/// 看 `config`（`kubectl config view`）里名叫 `CONTEXT` 的。自带的最先写、最后删的是 cluster，所以没有它的都是用户的。
fn named(config: &Value) -> Named {
    let entry = |list: &str| config[list].as_array()?.iter().find(|entry| entry["name"] == CONTEXT);
    let (context, cluster, user) = (entry("contexts"), entry("clusters"), entry("users"));
    match cluster {
        None if context.is_none() && user.is_none() => Named::Nobody,
        Some(cluster)
            if cluster["cluster"]["server"] == own_server()
                && context.is_none_or(|context| context["context"]["cluster"] == CONTEXT) =>
        {
            Named::Ours
        }
        _ => Named::Theirs,
    }
}

fn read_named(kubectl: &Path) -> io::Result<Named> {
    Ok(named(&serde_json::from_str(&read(kubectl, args!["config", "view", "--output", "json"])?)?))
}

/// 自带的 k3s 的接口的地址。
fn own_server() -> String {
    format!("https://127.0.0.1:{KUBERNETES_PORT}")
}

/// 照 k3s 的 `config` 让 kubectl 有 `CONTEXT` 这个 context。用户一个 context 都没选时才默认连它。
pub(super) fn link_kubernetes(root: &Path, path: &OsStr, config: &str) -> io::Result<()> {
    let seen = root.join("kubeconfig");
    if fs::read_to_string(&seen).is_ok_and(|seen| seen == config) {
        return Ok(());
    }
    let kubectl = program(root, path, "kubectl");
    if read_named(&kubectl)? == Named::Theirs {
        return Err(taken("kubectl context, cluster or user"));
    }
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
    let server = own_server();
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

/// 从 docker 和 kubectl 的配置里去掉 `CONTEXT`，默认连着它的换回原来的。本来没有、或者连的是别处的不动。
pub(super) fn unlink(root: &Path, path: &OsStr) {
    let docker = program(root, path, "docker");
    let endpoint = read(&docker, args!["context", "inspect", CONTEXT, "--format", ENDPOINT]);
    if endpoint.is_ok_and(|endpoint| own_endpoint().is_ok_and(|own| endpoint == own)) {
        // 默认连着它时删不掉。原来的那个可能已经没了。
        if read(&docker, args!["context", "show"]).is_ok_and(|current| current == CONTEXT) {
            let before = fs::read_to_string(root.join(BEFORE));
            if !before.is_ok_and(|before| run(&docker, args!["context", "use", &before]).is_ok()) {
                let _ = run(&docker, args!["context", "use", "default"]);
            }
        }
        let _ = run(&docker, args!["context", "rm", CONTEXT]);
    }
    let _ = fs::remove_file(root.join(BEFORE));
    let kubectl = program(root, path, "kubectl");
    if read_named(&kubectl).is_ok_and(|named| named == Named::Ours) {
        if read(&kubectl, args!["config", "current-context"]).is_ok_and(|current| current == CONTEXT) {
            let _ = run(&kubectl, args!["config", "unset", "current-context"]);
        }
        for what in ["delete-context", "delete-user", "delete-cluster"] {
            let _ = run(&kubectl, args!["config", what, CONTEXT]);
        }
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

    /// 只会管 context 的 docker：一个 context 一个文件，内容是它的地址。
    const DOCKER: &str = r#"#!/bin/sh
cd "$(dirname "$0")/contexts"
name=$3
case "$1 $2" in
"context show") cat ../current ;;
"context use") [ "$3" = default ] || [ -e "$3" ] && printf %s "$3" >../current ;;
"context rm") [ "$(cat ../current)" != "$3" ] && rm "$3" ;;
"context create") while [ $# -gt 1 ]; do [ "$1" = --docker ] && printf %s "${2#host=}" >"$name"; shift; done ;;
"context inspect") [ "$3" = --format ] && name=$(cat ../current); cat "$name" ;;
esac
"#;

    #[test]
    fn docker_goes_back_to_what_it_was_and_foreign_contexts_stay() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = env::temp_dir().join(format!("runode-docker-{}", std::process::id()));
        let (root, theirs) = (dir.join("engine"), dir.join("theirs"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(theirs.join("contexts")).unwrap();
        fs::write(theirs.join("docker"), DOCKER).unwrap();
        fs::set_permissions(theirs.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
        let current = || fs::read_to_string(theirs.join("current")).unwrap();
        let endpoint = |name: &str| fs::read_to_string(theirs.join("contexts").join(name)).ok();
        fs::write(theirs.join("contexts/remote"), "ssh://box").unwrap();
        fs::write(theirs.join("current"), "remote").unwrap();
        let path = theirs.as_os_str();

        // 没说要设成默认的，而用户有别的引擎可连。
        link_docker(&root, path, None).unwrap();
        assert_eq!((current(), endpoint(CONTEXT)), ("remote".into(), own_endpoint().ok()));
        // 已经有了的不重复建，再来一次也不会把原来的记成它自己。
        link_docker(&root, path, Some(true)).unwrap();
        link_docker(&root, path, Some(true)).unwrap();
        assert_eq!(current(), CONTEXT);
        unlink(&root, path);
        assert_eq!((current(), endpoint(CONTEXT)), ("remote".into(), None));

        // 原来的那个没了，换回 docker 自己的默认。
        link_docker(&root, path, Some(true)).unwrap();
        fs::remove_file(theirs.join("contexts/remote")).unwrap();
        unlink(&root, path);
        assert_eq!((current(), endpoint(CONTEXT)), ("default".into(), None));

        // 用户自己有一个同名的。
        fs::write(theirs.join("contexts").join(CONTEXT), "ssh://box").unwrap();
        assert!(link_docker(&root, path, Some(true)).is_err());
        unlink(&root, path);
        assert_eq!((current(), endpoint(CONTEXT)), ("default".into(), Some("ssh://box".into())));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_what_connects_to_the_own_k3s_is_ours() {
        let cluster = |server: &str| serde_json::json!([{ "name": CONTEXT, "cluster": { "server": server } }]);
        let context = |cluster: &str| serde_json::json!([{ "name": CONTEXT, "context": { "cluster": cluster } }]);
        let user = serde_json::json!([{ "name": CONTEXT, "user": {} }]);
        let config = |contexts: &Value, clusters: &Value, users: &Value| {
            named(&serde_json::json!({ "contexts": contexts, "clusters": clusters, "users": users }))
        };
        let (none, own) = (Value::Null, cluster(&own_server()));
        assert_eq!(config(&none, &none, &none), Named::Nobody);
        assert_eq!(config(&context(CONTEXT), &own, &user), Named::Ours);
        // 写到一半停了的，停用时也要收拾。
        assert_eq!(config(&none, &own, &none), Named::Ours);
        assert_eq!(config(&none, &own, &user), Named::Ours);
        assert_eq!(config(&context(CONTEXT), &cluster("https://example.com"), &user), Named::Theirs);
        assert_eq!(config(&context("other"), &own, &none), Named::Theirs);
        assert_eq!(config(&none, &none, &user), Named::Theirs);
    }
}
