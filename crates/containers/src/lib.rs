//! 这台电脑上的容器和 Kubernetes，不碰界面：找出能用的引擎（`engines`），列出里面的东西（`list`、`inspect`、`stats`），
//! 做一件事（`act`），等着有变化（`watch`），以及看日志、进容器要在终端里跑的命令（`terminal`）。
//!
//! 一律跑用户装的 `docker` 和 `kubectl`，连哪里、用什么凭据都按它们自己的配置。没装的那一类引擎是空的，不报错。

pub mod docker;
pub mod kube;
pub mod terminal;
mod time;
mod tool;
mod watch;

use std::{ffi::OsString, io, path::Path};

use runode_types::container::{
    ContainerAction, ContainerDetails, ContainerStats, EngineId, EngineKind, Engines, ResourceKind, Resources,
};

pub use watch::{watch, watching};

/// 按 `path` 而不是这个进程的 PATH 找 docker 和 kubectl，只有第一次给的算数。
pub fn set_path(path: OsString) {
    tool::set_search_path(path);
}

/// `context` 是自带的引擎：查和操作它时不经 context 连，地址现问 `reach`，它给不出来就是引擎关着。只有第一次给的算数。
pub fn set_own(context: &'static str, reach: fn(EngineKind) -> Option<String>) {
    tool::set_own(context, reach);
}

/// 这台电脑上装没装 docker 或 kubectl。只看文件在不在，不起进程。
pub fn available() -> bool {
    tool::find("docker").is_some() || tool::kubectl().is_some()
}

/// 这台电脑上能用的引擎。一类列不出来时记一条警告，照样给出另一类。
pub fn engines() -> Engines {
    let (docker, kubectl) = (tool::find("docker"), tool::kubectl());
    let mut engines = Vec::new();
    let mut add = |what: &str, found: io::Result<Vec<_>>| match found {
        Ok(found) => engines.extend(found),
        Err(err) => tracing::warn!("cannot list the {what} contexts: {err}"),
    };
    if docker.is_some() {
        add("docker", docker::engines());
    }
    if kubectl.is_some() {
        add("kubectl", kube::engines());
    }
    Engines { docker, kubectl: kubectl.map(|tool| tool.program), engines }
}

/// 本机的 docker 引擎里有没有容器在跑。`skip` 认出的 socket（解开了符号链接的路径）不连，别的机器上的引擎不问。没装
/// docker、问不到时当没有。
pub fn any_running(skip: impl Fn(&Path) -> bool) -> bool {
    tool::find("docker").is_some()
        && docker::any_running(skip)
            .inspect_err(|err| tracing::debug!("cannot list the docker contexts: {err}"))
            .unwrap_or_default()
}

/// 命令行是 `args` 的进程看着在跑的容器。直接装在 Linux 上的 Docker、k3s 和 Podman 给每个容器或 Pod 起一个。
pub fn is_container_process(args: &[&str]) -> bool {
    let program = args.first().and_then(|program| program.rsplit('/').next());
    program.is_some_and(|name| name.starts_with("containerd-shim") || name == "conmon")
}

/// 列出 `engine` 里的一类东西。
pub fn list(engine: &EngineId, resource: ResourceKind) -> io::Result<Resources> {
    if resource.engine() != engine.kind {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "this engine has no such resources"));
    }
    match engine.kind {
        EngineKind::Docker => docker::list(&engine.context, resource),
        EngineKind::Kubernetes => kube::list(&engine.context, resource),
    }
}

/// 容器 `id` 的详情。
pub fn inspect(engine: &EngineId, id: &str) -> io::Result<ContainerDetails> {
    docker::inspect(&engine.context, id)
}

/// `engine` 里在跑的容器各占多少资源，要量一两秒。
pub fn stats(engine: &EngineId) -> io::Result<Vec<ContainerStats>> {
    docker::stats(&engine.context)
}

/// 对 `engine` 里的东西做一件事，做完才返回。
pub fn act(engine: &EngineId, action: &ContainerAction) -> io::Result<()> {
    match engine.kind {
        EngineKind::Docker => docker::act(&engine.context, action),
        EngineKind::Kubernetes => kube::act(&engine.context, action),
    }
}
