//! 看日志、进容器要在终端里跑的命令。名字里有控制字符、打不进终端时都为空（`Quoting::join`）。

use runode_types::{
    container::{Container, EngineId, EngineKind, Engines, Pod},
    shell::Quoting,
};

/// 一打开日志先给最近这么多行。
const TAIL: &str = "--tail=1000";
/// 容器里有 bash 用 bash，没有用 sh。
const SHELL: &str = "command -v bash >/dev/null && exec bash || exec sh";

/// 对引擎 `engine` 跑的命令，写给引号照 `quoting` 写的 shell。
pub struct Commands<'a> {
    program: &'static str,
    engine: &'a EngineId,
    quoting: Quoting,
}

impl<'a> Commands<'a> {
    /// `engines` 是引擎所在的那台电脑报的，看它装的是 kubectl 还是只有 k3s。
    pub fn new(engines: &Engines, engine: &'a EngineId, quoting: Quoting) -> Self {
        let k3s = engines.kubectl.as_ref().is_some_and(|path| path.file_stem().is_some_and(|name| name == "k3s"));
        let program = match engine.kind {
            EngineKind::Docker => "docker",
            EngineKind::Kubernetes if k3s => "k3s kubectl",
            EngineKind::Kubernetes => "kubectl",
        };
        Self { program, engine, quoting }
    }

    /// 跟着看容器 `container` 的日志。
    pub fn container_logs(&self, container: &Container) -> Option<String> {
        self.join(&["logs", "--follow", TAIL, &container.name])
    }

    /// 跟着看 compose 项目 `project` 里各个容器的日志。
    pub fn project_logs(&self, project: &str) -> Option<String> {
        self.join(&["compose", "--project-name", project, "logs", "--follow", TAIL])
    }

    /// 在容器 `container` 里开一个 shell。
    pub fn container_shell(&self, container: &Container) -> Option<String> {
        self.join(&["exec", "--interactive", "--tty", &container.name, "sh", "-c", SHELL])
    }

    /// 跟着看 `pod` 里各个容器的日志。
    pub fn pod_logs(&self, pod: &Pod) -> Option<String> {
        let name = &pod.name;
        self.join(&[
            "logs",
            "--follow",
            TAIL,
            "--all-containers",
            "--prefix",
            "--namespace",
            &name.namespace,
            &name.name,
        ])
    }

    /// 在 `pod` 的第一个容器里开一个 shell。
    pub fn pod_shell(&self, pod: &Pod) -> Option<String> {
        let name = &pod.name;
        self.join(&["exec", "--stdin", "--tty", "--namespace", &name.namespace, &name.name, "--", "sh", "-c", SHELL])
    }

    fn join(&self, args: &[&str]) -> Option<String> {
        let args = ["--context", &self.engine.context].into_iter().chain(args.iter().copied());
        Some(format!("{} {}", self.program, self.quoting.join(args)?))
    }
}
