//! 看日志、进容器要在终端里跑的命令。

use runode_types::{
    container::{Container, EngineId, EngineKind, Pod},
    shell::Quoting,
};

/// 一打开日志先给最近这么多行。
const TAIL: &str = "--tail=1000";
/// 容器里有 bash 用 bash，没有用 sh。
const SHELL: &str = "command -v bash >/dev/null && exec bash || exec sh";

/// 跟着看容器 `container` 的日志。
pub fn container_logs(engine: &EngineId, container: &Container, quoting: Quoting) -> String {
    join(engine, &["logs", "--follow", TAIL, &container.name], quoting)
}

/// 跟着看 compose 项目 `project` 里各个容器的日志。
pub fn project_logs(engine: &EngineId, project: &str, quoting: Quoting) -> String {
    join(engine, &["compose", "--project-name", project, "logs", "--follow", TAIL], quoting)
}

/// 在容器 `container` 里开一个 shell。
pub fn container_shell(engine: &EngineId, container: &Container, quoting: Quoting) -> String {
    join(engine, &["exec", "--interactive", "--tty", &container.name, "sh", "-c", SHELL], quoting)
}

/// 跟着看 `pod` 里各个容器的日志。
pub fn pod_logs(engine: &EngineId, pod: &Pod, quoting: Quoting) -> String {
    let name = &pod.name;
    let args = ["logs", "--follow", TAIL, "--all-containers", "--prefix", "--namespace", &name.namespace, &name.name];
    join(engine, &args, quoting)
}

/// 在 `pod` 的第一个容器里开一个 shell。
pub fn pod_shell(engine: &EngineId, pod: &Pod, quoting: Quoting) -> String {
    let name = &pod.name;
    let args = ["exec", "--stdin", "--tty", "--namespace", &name.namespace, &name.name, "--", "sh", "-c", SHELL];
    join(engine, &args, quoting)
}

fn join(engine: &EngineId, args: &[&str], quoting: Quoting) -> String {
    let program = match engine.kind {
        EngineKind::Docker => "docker",
        EngineKind::Kubernetes => "kubectl",
    };
    let quoted = ["--context", &engine.context].iter().chain(args).map(|arg| quoting.quote(arg)).collect::<Vec<_>>();
    format!("{program} {}", quoted.join(" "))
}
