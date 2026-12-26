//! 容器和 Kubernetes：一台电脑上有哪些引擎，引擎里的容器、镜像、卷、网络、Pod、工作负载和服务，以及对它们能做的事。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::engine::{EngineCommand, EngineStatus, OwnEngine};

/// 引擎是哪一类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Docker,
    Kubernetes,
}

/// 一台电脑上的哪一个引擎。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EngineId {
    pub kind: EngineKind,
    /// docker 的 context 或 kubeconfig 里 context 的名字。
    pub context: String,
}

/// 一个能连的引擎。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Engine {
    #[serde(flatten)]
    pub id: EngineId,
    /// 连到哪里，比如 `unix:///var/run/docker.sock`、`https://10.0.0.3:6443`。
    pub endpoint: String,
    /// 不写 context 时 docker、kubectl 用的就是它。
    pub current: bool,
}

/// 引擎里的哪一类东西。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Containers,
    Images,
    Volumes,
    Networks,
    Pods,
    Workloads,
    Services,
}

impl ResourceKind {
    pub const DOCKER: [Self; 4] = [Self::Containers, Self::Images, Self::Volumes, Self::Networks];
    pub const KUBERNETES: [Self; 3] = [Self::Pods, Self::Workloads, Self::Services];

    /// 哪一类引擎里有它。
    pub fn engine(self) -> EngineKind {
        if Self::DOCKER.contains(&self) { EngineKind::Docker } else { EngineKind::Kubernetes }
    }
}

/// 列出来的一类东西。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "items", rename_all = "snake_case")]
pub enum Resources {
    Containers(Vec<Container>),
    Images(Vec<Image>),
    Volumes(Vec<Volume>),
    Networks(Vec<Network>),
    Pods(Vec<Pod>),
    Workloads(Vec<Workload>),
    Services(Vec<Service>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: ContainerState,
    /// docker 说的状态，比如 `Up 3 minutes (healthy)`、`Exited (1) 2 hours ago`。
    pub status: String,
    pub ports: Vec<PublishedPort>,
    /// compose 项目里的才有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose: Option<ComposeService>,
    /// Kubernetes 替 Pod 开的才有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod: Option<PodName>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerState {
    Created,
    Running,
    Paused,
    Restarting,
    Removing,
    Exited,
    Dead,
}

impl ContainerState {
    /// 里面有进程。
    pub fn is_up(self) -> bool {
        matches!(self, Self::Running | Self::Paused | Self::Restarting)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ComposeService {
    pub project: String,
    pub service: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PodName {
    pub namespace: String,
    pub name: String,
}

/// 容器发布到宿主机上的一个端口。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PublishedPort {
    /// 只在这个地址上听；所有地址都听时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub host: u16,
    pub container: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub udp: bool,
}

/// 一个容器的详情，列表里没有的那些。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerDetails {
    pub command: Vec<String>,
    /// `名字=值`。
    pub env: Vec<String>,
    pub working_dir: String,
    pub mounts: Vec<Mount>,
    /// 接着的网络和在里面的地址。
    pub networks: Vec<(String, String)>,
    /// 什么时候重新拉起，比如 `no`、`always`。
    pub restart: String,
    /// Unix 秒。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    /// 卷的名字，或者引擎所在的机器上的路径。
    pub source: String,
    pub target: String,
    pub volume: bool,
    pub read_only: bool,
}

/// 一个在跑的容器占多少资源，按 docker 的写法。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerStats {
    pub id: String,
    /// 比如 `0.08%`，占满一个核是 100%。
    pub cpu: String,
    /// 比如 `18.73MiB / 170MiB`。
    pub memory: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub id: String,
    /// `仓库:标签`；没有标签的为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 比如 `102MB`。
    pub size: String,
    /// Unix 秒。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
    /// 有容器在用，停着的也算。
    pub used: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
    pub name: String,
    pub driver: String,
    /// 属于哪个 compose 项目。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub id: String,
    pub name: String,
    pub driver: String,
    /// 属于哪个 compose 项目。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// docker 自带的，删不掉。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub builtin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pod {
    #[serde(flatten)]
    pub name: PodName,
    /// 和 `kubectl get pods` 的 STATUS 一栏一样，比如 `Running`、`CrashLoopBackOff`。
    pub status: String,
    pub health: PodHealth,
    /// 出了错时说的原因。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    pub ready: u32,
    pub containers: Vec<String>,
    pub restarts: u32,
    pub node: String,
    /// Unix 秒。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodHealth {
    /// 容器都就绪了。
    Ready,
    /// 还没就绪，正在起或正在停。
    Pending,
    /// 跑完了。
    Done,
    Failed,
}

/// 工作负载是哪一种。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadKind {
    Deployment,
    StatefulSet,
    DaemonSet,
    Job,
}

impl WorkloadKind {
    /// kubectl 认的名字。
    pub fn name(self) -> &'static str {
        match self {
            Self::Deployment => "deployment",
            Self::StatefulSet => "statefulset",
            Self::DaemonSet => "daemonset",
            Self::Job => "job",
        }
    }

    /// 能改副本数。
    pub fn scales(self) -> bool {
        matches!(self, Self::Deployment | Self::StatefulSet)
    }

    /// 能把 Pod 逐个换新。
    pub fn restarts(self) -> bool {
        self != Self::Job
    }
}

/// 哪一个工作负载。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkloadId {
    #[serde(rename = "type")]
    pub kind: WorkloadKind,
    pub namespace: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workload {
    #[serde(flatten)]
    pub id: WorkloadId,
    pub ready: u32,
    pub wanted: u32,
    pub images: Vec<String>,
    /// Unix 秒。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    pub namespace: String,
    pub name: String,
    /// 比如 `ClusterIP`、`NodePort`、`LoadBalancer`。
    #[serde(rename = "type")]
    pub kind: String,
    pub cluster_ip: String,
    pub ports: Vec<ServicePort>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ServicePort {
    pub port: u16,
    /// 节点上的端口，`NodePort` 和 `LoadBalancer` 的才有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_port: Option<u16>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub udp: bool,
}

/// 对引擎里的东西做一件事。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ContainerAction {
    /// `ids` 是一个或一个 compose 项目的几个容器。
    Containers {
        ids: Vec<String>,
        step: ContainerStep,
    },
    RemoveImage {
        id: String,
    },
    /// 删掉没有标签、也没有容器在用的镜像。
    PruneImages,
    RemoveVolume {
        name: String,
    },
    RemoveNetwork {
        id: String,
    },
    DeletePod {
        #[serde(flatten)]
        pod: PodName,
    },
    DeleteWorkload {
        #[serde(flatten)]
        workload: WorkloadId,
    },
    /// 把工作负载的 Pod 逐个换新。
    RestartWorkload {
        #[serde(flatten)]
        workload: WorkloadId,
    },
    ScaleWorkload {
        #[serde(flatten)]
        workload: WorkloadId,
        replicas: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerStep {
    Start,
    Stop,
    Restart,
    /// 接着跑暂停了的。
    Unpause,
    /// 在跑的先结束。
    Remove,
}

/// 向管容器的进程（`runode --containers`）问的一件事。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum ContainerRequest {
    /// 这台电脑上有哪些引擎，回 `ContainerReply::Engines`。
    Engines,
    /// 回 `ContainerReply::Resources`。
    List { engine: EngineId, resource: ResourceKind },
    /// 回 `ContainerReply::Details`。
    Inspect { engine: EngineId, id: String },
    /// 在跑的容器各占多少资源，要量一两秒，回 `ContainerReply::Stats`。
    Stats { engine: EngineId },
    /// 等 `resource` 有变化，回 `ContainerReply::Revision`。`seen` 是上回回的，和现在的不一样时马上回；没变化时等满
    /// `WATCH_WAIT_SECS` 秒，照旧回同一个。第一次问时为空，马上回。
    Watch { engine: EngineId, resource: ResourceKind, seen: Option<u64> },
    /// 做完才回 `ContainerReply::Done`。
    Act {
        engine: EngineId,
        #[serde(flatten)]
        action: ContainerAction,
    },
    /// 自带的引擎怎么样了，回 `ContainerReply::OwnEngine`。有 `seen` 时等到和它不一样，或者等满 `WATCH_WAIT_SECS` 秒。
    OwnEngine {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seen: Option<EngineStatus>,
    },
    /// 吩咐自带的引擎，回 `ContainerReply::Done`。
    Engine {
        #[serde(flatten)]
        command: EngineCommand,
    },
}

/// `ContainerRequest::Watch` 没有变化时最多等这么多秒。
pub const WATCH_WAIT_SECS: u64 = 25;

/// `ContainerRequest` 的回话。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum ContainerReply {
    Engines(Engines),
    Resources {
        resources: Resources,
    },
    Details {
        details: ContainerDetails,
    },
    Stats {
        stats: Vec<ContainerStats>,
    },
    Revision {
        revision: u64,
    },
    /// 这台电脑上不能用自带的引擎时为空。
    OwnEngine {
        engine: Option<OwnEngine>,
    },
    Done,
}

/// 一台电脑上能用来管容器的东西。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Engines {
    /// docker 命令在哪，没装时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<PathBuf>,
    /// kubectl 命令在哪，没装时为空；只装了 k3s 时是 k3s。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubectl: Option<PathBuf>,
    /// docker 的在前，各自当前的那个排最前面。
    pub engines: Vec<Engine>,
}
