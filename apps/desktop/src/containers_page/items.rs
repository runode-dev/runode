//! 列出来的东西怎么摆、怎么说：分组、状态、各栏的字、能做的事、端口怎么打开。不碰界面。

use runode_types::container::{
    Container, ContainerAction, ContainerDetails, ContainerState, ContainerStep, Image, Network, Pod, PodHealth,
    PublishedPort, ResourceKind, Resources, Service, Volume, Workload,
};

use crate::{git_panel::ago::ago, i18n::tr};

/// 状态的轻重，定状态点的颜色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    /// 正在变，或者要留意。
    Busy,
    Bad,
    /// 停着、跑完了。
    Idle,
}

/// 对一样东西做的事。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Act {
    Logs,
    Shell,
    Start,
    Restart,
    Stop,
    Remove,
}

impl Act {
    /// 按钮上的字。
    pub fn label(self) -> String {
        tr(match self {
            Self::Logs => "containers.act.logs",
            Self::Shell => "containers.act.shell",
            Self::Start => "containers.act.start",
            Self::Restart => "containers.act.restart",
            Self::Stop => "containers.act.stop",
            Self::Remove => "containers.act.remove",
        })
    }

    /// 正在做时写在状态那一栏的字；开终端的两样不用等。
    pub fn doing(self) -> Option<String> {
        let key = match self {
            Self::Logs | Self::Shell => return None,
            Self::Start => "containers.doing.start",
            Self::Restart => "containers.doing.restart",
            Self::Stop => "containers.doing.stop",
            Self::Remove => "containers.doing.remove",
        };
        Some(tr(key))
    }
}

/// 列表的一栏。
pub struct Column {
    /// 标题的翻译键。
    pub title: &'static str,
    /// 基准字号下的宽度；为空时和名字一起分剩下的宽度。
    pub width: Option<f32>,
    /// 列表至少这么宽（基准字号下）时才显示。
    pub from: f32,
}

const fn column(title: &'static str, width: f32, from: f32) -> Column {
    Column { title, width: Some(width), from }
}

const fn wide(title: &'static str, from: f32) -> Column {
    Column { title, width: None, from }
}

/// 名字后面的各栏，和 `Item::cells` 一一对应。
pub fn columns(resource: ResourceKind) -> &'static [Column] {
    match resource {
        ResourceKind::Containers => {
            &const {
                [
                    wide("containers.column.image", 520.),
                    column("containers.column.ports", 110., 380.),
                    column("containers.column.state", 96., 0.),
                ]
            }
        }
        ResourceKind::Images => {
            &const {
                [
                    column("containers.column.size", 80., 0.),
                    column("containers.column.created", 90., 420.),
                    column("containers.column.used", 80., 340.),
                ]
            }
        }
        ResourceKind::Volumes | ResourceKind::Networks => {
            &const { [wide("containers.column.project", 420.), column("containers.column.driver", 90., 0.)] }
        }
        ResourceKind::Pods => {
            &const {
                [
                    column("containers.column.ready", 56., 420.),
                    column("containers.column.restarts", 72., 520.),
                    column("containers.column.created", 90., 600.),
                    column("containers.column.state", 130., 0.),
                ]
            }
        }
        ResourceKind::Workloads => {
            &const {
                [
                    wide("containers.column.image", 560.),
                    column("containers.column.kind", 100., 400.),
                    column("containers.column.ready", 80., 0.),
                ]
            }
        }
        ResourceKind::Services => {
            &const {
                [
                    column("containers.column.type", 100., 440.),
                    column("containers.column.cluster_ip", 110., 560.),
                    column("containers.column.ports", 130., 0.),
                ]
            }
        }
    }
}

/// 列表里的一样东西。
#[derive(Clone, Copy, Debug)]
pub enum Item<'a> {
    Container(&'a Container),
    Image(&'a Image),
    Volume(&'a Volume),
    Network(&'a Network),
    Pod(&'a Pod),
    Workload(&'a Workload),
    Service(&'a Service),
}

/// `resources` 里的各样东西。
pub fn items(resources: &Resources) -> Vec<Item<'_>> {
    match resources {
        Resources::Containers(all) => all.iter().map(Item::Container).collect(),
        Resources::Images(all) => all.iter().map(Item::Image).collect(),
        Resources::Volumes(all) => all.iter().map(Item::Volume).collect(),
        Resources::Networks(all) => all.iter().map(Item::Network).collect(),
        Resources::Pods(all) => all.iter().map(Item::Pod).collect(),
        Resources::Workloads(all) => all.iter().map(Item::Workload).collect(),
        Resources::Services(all) => all.iter().map(Item::Service).collect(),
    }
}

/// `resources` 里标识是 `id`（`Item::id`）的那一样。
pub fn find<'a>(resources: &'a Resources, id: &str) -> Option<Item<'a>> {
    items(resources).into_iter().find(|item| item.id() == id)
}

impl Item<'_> {
    /// 在这一类里不重样的标识。同一个镜像有几个标签时每个标签一行，所以镜像按标签认。
    pub fn id(self) -> String {
        match self {
            Self::Container(it) => it.id.clone(),
            Self::Image(it) => it.name.clone().unwrap_or_else(|| it.id.clone()),
            Self::Volume(it) => it.name.clone(),
            Self::Network(it) => it.id.clone(),
            Self::Pod(it) => format!("{}/{}", it.name.namespace, it.name.name),
            Self::Workload(it) => format!("{}/{}/{}", it.id.namespace, it.id.kind.name(), it.id.name),
            Self::Service(it) => format!("{}/{}", it.namespace, it.name),
        }
    }

    pub fn name(self) -> String {
        match self {
            // compose 项目里的写服务名，项目名在组头上。
            Self::Container(it) => match &it.compose {
                Some(compose) if !compose.service.is_empty() => compose.service.clone(),
                _ => it.name.clone(),
            },
            Self::Image(it) => it.name.clone().unwrap_or_else(|| tr("containers.untagged")),
            Self::Volume(it) => it.name.clone(),
            Self::Network(it) => it.name.clone(),
            Self::Pod(it) => it.name.name.clone(),
            Self::Workload(it) => it.id.name.clone(),
            Self::Service(it) => it.name.clone(),
        }
    }

    /// 现在的状态；没有状态可说的为空。
    pub fn state(self) -> Option<(Tone, String)> {
        match self {
            Self::Container(it) => Some(container_state(it)),
            Self::Pod(it) => Some(pod_state(it)),
            Self::Workload(it) => Some(workload_state(it)),
            _ => None,
        }
    }

    /// 名字后面各栏的字，照 `columns` 的顺序。
    pub fn cells(self) -> Vec<String> {
        let state = || self.state().map(|(_, text)| text).unwrap_or_default();
        let project = |project: &Option<String>| project.clone().unwrap_or_default();
        let since = |time: Option<i64>| time.map(ago).unwrap_or_default();
        match self {
            Self::Container(it) => {
                let ports: Vec<String> = it.ports.iter().map(|port| format!(":{}", port.host)).collect();
                vec![it.image.clone(), ports.join(" "), state()]
            }
            Self::Image(it) => {
                let used = if it.used { "containers.used" } else { "containers.unused" };
                vec![it.size.clone(), since(it.created), tr(used)]
            }
            Self::Volume(it) => vec![project(&it.project), it.driver.clone()],
            Self::Network(it) => vec![project(&it.project), it.driver.clone()],
            Self::Pod(it) => {
                let ready = format!("{}/{}", it.ready, it.containers.len());
                vec![ready, it.restarts.to_string(), since(it.created), state()]
            }
            Self::Workload(it) => vec![it.images.join(" "), kind_name(it), format!("{}/{}", it.ready, it.wanted)],
            Self::Service(it) => {
                let ports: Vec<String> = it.ports.iter().map(service_port).collect();
                vec![it.kind.clone(), it.cluster_ip.clone(), ports.join(" ")]
            }
        }
    }

    /// 能做的事。
    pub fn acts(self) -> Vec<Act> {
        match self {
            // Pod 的容器删了、停了 Kubernetes 会马上另开，要在 Pod 那一页办。
            Self::Container(it) if it.pod.is_some() => {
                if it.state == ContainerState::Running {
                    vec![Act::Logs, Act::Shell]
                } else {
                    vec![Act::Logs]
                }
            }
            Self::Container(it) => match it.state {
                ContainerState::Running => vec![Act::Logs, Act::Shell, Act::Restart, Act::Stop, Act::Remove],
                ContainerState::Paused => vec![Act::Logs, Act::Start, Act::Stop, Act::Remove],
                ContainerState::Restarting => vec![Act::Logs, Act::Stop, Act::Remove],
                _ => vec![Act::Logs, Act::Start, Act::Remove],
            },
            Self::Image(_) | Self::Volume(_) | Self::Network(_) => vec![Act::Remove],
            Self::Pod(it) if it.ready > 0 => vec![Act::Logs, Act::Shell, Act::Remove],
            Self::Pod(_) => vec![Act::Logs, Act::Remove],
            Self::Workload(it) if it.id.kind.restarts() => vec![Act::Restart, Act::Remove],
            Self::Workload(_) => vec![Act::Remove],
            Self::Service(_) => Vec::new(),
        }
    }

    /// `act` 现在做不了的原因，做得了时为空。
    pub fn blocked(self, act: Act) -> Option<String> {
        match self {
            Self::Image(it) if act == Act::Remove && it.used => Some(tr("containers.why.image_used")),
            Self::Network(it) if act == Act::Remove && it.builtin => Some(tr("containers.why.builtin")),
            _ => None,
        }
    }

    /// `act` 要引擎做什么；开终端的两样和做不了的为空。
    pub fn action(self, act: Act) -> Option<ContainerAction> {
        Some(match (self, act) {
            (Self::Container(it), _) => {
                let step = match act {
                    Act::Start if it.state == ContainerState::Paused => ContainerStep::Unpause,
                    Act::Start => ContainerStep::Start,
                    Act::Restart => ContainerStep::Restart,
                    Act::Stop => ContainerStep::Stop,
                    Act::Remove => ContainerStep::Remove,
                    Act::Logs | Act::Shell => return None,
                };
                ContainerAction::Containers { ids: vec![it.id.clone()], step }
            }
            (Self::Image(_), Act::Remove) => ContainerAction::RemoveImage { id: self.id() },
            (Self::Volume(it), Act::Remove) => ContainerAction::RemoveVolume { name: it.name.clone() },
            (Self::Network(it), Act::Remove) => ContainerAction::RemoveNetwork { id: it.id.clone() },
            (Self::Pod(it), Act::Remove) => ContainerAction::DeletePod { pod: it.name.clone() },
            (Self::Workload(it), Act::Remove) => ContainerAction::DeleteWorkload { workload: it.id.clone() },
            (Self::Workload(it), Act::Restart) => ContainerAction::RestartWorkload { workload: it.id.clone() },
            _ => return None,
        })
    }

    /// 做 `act` 之前要问的话：会怎样。不用问的为空。
    pub fn warning(self, act: Act) -> Option<String> {
        let key = match (self, act) {
            (Self::Container(it), Act::Remove) if it.state.is_up() => "containers.warn.container_up",
            (Self::Container(_), Act::Remove) => "containers.warn.container",
            (Self::Image(_), Act::Remove) => "containers.warn.image",
            (Self::Volume(_), Act::Remove) => "containers.warn.volume",
            (Self::Network(_), Act::Remove) => "containers.warn.network",
            (Self::Pod(_), Act::Remove) => "containers.warn.pod",
            (Self::Workload(_), Act::Remove) => "containers.warn.workload",
            (Self::Workload(_), Act::Restart) => "containers.warn.rollout",
            _ => return None,
        };
        Some(tr(key))
    }

    /// 归在哪一组：compose 项目、命名空间；不归组的为空。
    fn place(self) -> Option<Place> {
        let namespace = |name: &String| Some(Place::Namespace(name.clone()));
        match self {
            Self::Container(Container { pod: Some(_), .. }) => Some(Place::Kubernetes),
            Self::Container(it) => it.compose.as_ref().map(|compose| Place::Project(compose.project.clone())),
            Self::Pod(it) => namespace(&it.name.namespace),
            Self::Workload(it) => namespace(&it.id.namespace),
            Self::Service(it) => namespace(&it.namespace),
            _ => None,
        }
    }

    /// 详情里的各条：说的是什么（翻译键）和内容。
    pub fn facts(self, details: Option<&ContainerDetails>) -> Vec<(&'static str, String)> {
        let mut facts = Vec::new();
        let mut add = |key: &'static str, value: String| {
            if !value.is_empty() {
                facts.push((key, value));
            }
        };
        let since = |time: Option<i64>| time.map(ago).unwrap_or_default();
        match self {
            Self::Container(it) => {
                if it.name != self.name() {
                    add("containers.fact.name", it.name.clone());
                }
                if let Some(pod) = &it.pod {
                    add("containers.fact.pod", format!("{}/{}", pod.namespace, pod.name));
                }
                add("containers.fact.image", it.image.clone());
                if let Some(details) = details {
                    add("containers.fact.command", details.command.join(" "));
                    add("containers.fact.working_dir", details.working_dir.clone());
                    let networks: Vec<String> = (details.networks.iter())
                        .map(|(name, address)| format!("{name} {address}").trim_end().to_owned())
                        .collect();
                    add("containers.fact.networks", networks.join("\n"));
                    add("containers.fact.restart", restart_policy(&details.restart));
                    add("containers.fact.created", since(details.created));
                }
            }
            Self::Image(it) => {
                add("containers.fact.id", it.id.clone());
                add("containers.fact.size", it.size.clone());
                add("containers.fact.created", since(it.created));
            }
            Self::Volume(it) => {
                add("containers.fact.project", it.project.clone().unwrap_or_default());
                add("containers.fact.driver", it.driver.clone());
            }
            Self::Network(it) => {
                add("containers.fact.id", it.id.clone());
                add("containers.fact.project", it.project.clone().unwrap_or_default());
                add("containers.fact.driver", it.driver.clone());
            }
            Self::Pod(it) => {
                add("containers.fact.message", it.message.clone());
                add("containers.fact.namespace", it.name.namespace.clone());
                add("containers.fact.containers", it.containers.join("\n"));
                add("containers.fact.ready", format!("{}/{}", it.ready, it.containers.len()));
                add("containers.fact.restarts", it.restarts.to_string());
                add("containers.fact.node", it.node.clone());
                add("containers.fact.created", since(it.created));
            }
            Self::Workload(it) => {
                add("containers.fact.kind", kind_name(it));
                add("containers.fact.namespace", it.id.namespace.clone());
                add("containers.fact.image", it.images.join("\n"));
                add("containers.fact.ready", format!("{}/{}", it.ready, it.wanted));
                add("containers.fact.created", since(it.created));
            }
            Self::Service(it) => {
                add("containers.fact.type", it.kind.clone());
                add("containers.fact.namespace", it.namespace.clone());
                add("containers.fact.cluster_ip", it.cluster_ip.clone());
            }
        }
        facts
    }

    /// 能从外面连的端口：写在界面上的字，和在浏览器里打开的地址。`endpoint` 是引擎在哪（`Engine::endpoint`）。
    pub fn ports(self, endpoint: &str) -> Vec<(String, Option<Address>)> {
        match self {
            Self::Container(it) => {
                it.ports.iter().map(|port| (published(port), published_address(port, endpoint))).collect()
            }
            Self::Service(it) => (it.ports.iter())
                .map(|port| {
                    let address = port.node_port.filter(|_| !port.udp).map(|node_port| Address {
                        host: engine_host(endpoint),
                        port: node_port,
                        https: is_https(port.port),
                    });
                    (service_port(port), address)
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// 在浏览器里打开的地址。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    /// 端口开在哪台机器上；为空时是引擎命令跑在的那台电脑自己。
    pub host: Option<String>,
    pub port: u16,
    pub https: bool,
}

impl Address {
    /// 端口在本机这个端口上时的网址；开在别的机器上时不看它。
    pub fn url(&self, local_port: u16) -> String {
        let scheme = if self.https { "https" } else { "http" };
        match &self.host {
            Some(host) if host.contains(':') => format!("{scheme}://[{host}]:{}", self.port),
            Some(host) => format!("{scheme}://{host}:{}", self.port),
            None => format!("{scheme}://localhost:{local_port}"),
        }
    }
}

/// 引擎在哪台机器上；就在命令跑在的那台电脑上时为空。
fn engine_host(endpoint: &str) -> Option<String> {
    let (scheme, rest) = endpoint.split_once("://")?;
    if matches!(scheme, "unix" | "npipe" | "fd") {
        return None;
    }
    let authority = rest.split('/').next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => host.split(':').next()?,
    };
    (!host.is_empty() && !is_loopback(host)).then(|| host.to_owned())
}

fn is_loopback(host: &str) -> bool {
    host == "localhost" || host == "::1" || host.starts_with("127.")
}

/// 容器里听这个端口的多半说 HTTPS。
fn is_https(port: u16) -> bool {
    matches!(port, 443 | 6443 | 8443 | 9443)
}

/// 发布的端口在哪里打得开；别的机器上只给它自己连的、UDP 的打不开。
fn published_address(port: &PublishedPort, endpoint: &str) -> Option<Address> {
    let engine = engine_host(endpoint);
    let host = match &port.address {
        Some(address) if is_loopback(address) && engine.is_some() => return None,
        Some(address) if !is_loopback(address) => Some(address.clone()),
        _ => engine,
    };
    (!port.udp).then_some(Address { host, port: port.host, https: is_https(port.container) })
}

fn published(port: &PublishedPort) -> String {
    let address = port.address.as_ref().map(|address| format!("{address}:")).unwrap_or_default();
    let udp = if port.udp { "/udp" } else { "" };
    format!("{address}{} → {}{udp}", port.host, port.container)
}

fn service_port(port: &runode_types::container::ServicePort) -> String {
    let udp = if port.udp { "/udp" } else { "" };
    match port.node_port {
        Some(node_port) => format!("{}:{node_port}{udp}", port.port),
        None => format!("{}{udp}", port.port),
    }
}

fn kind_name(workload: &Workload) -> String {
    use runode_types::container::WorkloadKind::*;
    match workload.id.kind {
        Deployment => "Deployment",
        StatefulSet => "StatefulSet",
        DaemonSet => "DaemonSet",
        Job => "Job",
    }
    .into()
}

fn restart_policy(policy: &str) -> String {
    match policy {
        "" | "no" => tr("containers.restart.never"),
        "always" => tr("containers.restart.always"),
        "unless-stopped" => tr("containers.restart.unless_stopped"),
        "on-failure" => tr("containers.restart.on_failure"),
        other => other.to_owned(),
    }
}

fn container_state(container: &Container) -> (Tone, String) {
    let status = container.status.as_str();
    let (tone, key) = match container.state {
        ContainerState::Running if status.contains("(unhealthy)") => (Tone::Bad, "unhealthy"),
        ContainerState::Running if status.contains("(health: starting)") => (Tone::Busy, "starting"),
        ContainerState::Running => (Tone::Good, "running"),
        ContainerState::Paused => (Tone::Busy, "paused"),
        ContainerState::Restarting => (Tone::Busy, "restarting"),
        ContainerState::Removing => (Tone::Busy, "removing"),
        ContainerState::Created => (Tone::Idle, "created"),
        ContainerState::Dead => (Tone::Bad, "dead"),
        ContainerState::Exited => {
            let code = status.strip_prefix("Exited (").and_then(|rest| rest.split(')').next()).unwrap_or_default();
            // 让它停下时没赶上自己退出的，退出码是收到的信号：SIGKILL 和 SIGTERM。
            if !matches!(code, "" | "0" | "137" | "143") {
                return (Tone::Bad, rust_i18n::t!("containers.state.failed", code = code).into_owned());
            }
            (Tone::Idle, "stopped")
        }
    };
    (tone, tr(&format!("containers.state.{key}")))
}

fn pod_state(pod: &Pod) -> (Tone, String) {
    let tone = match pod.health {
        PodHealth::Ready => Tone::Good,
        PodHealth::Pending => Tone::Busy,
        PodHealth::Done => Tone::Idle,
        PodHealth::Failed => Tone::Bad,
    };
    let key = match pod.status.as_str() {
        "Running" if pod.health == PodHealth::Ready => "running",
        "Running" | "Pending" | "PodInitializing" | "ContainerCreating" => "starting",
        "Terminating" => "stopping",
        "Completed" => "completed",
        // 出错的原因照 kubectl 的写法，拿去搜得到。
        other => return (tone, other.to_owned()),
    };
    (tone, tr(&format!("containers.state.{key}")))
}

fn workload_state(workload: &Workload) -> (Tone, String) {
    let done = workload.id.kind == runode_types::container::WorkloadKind::Job && workload.ready >= workload.wanted;
    let (tone, key) = match workload {
        _ if done => (Tone::Idle, "completed"),
        Workload { wanted: 0, .. } => (Tone::Idle, "scaled_down"),
        it if it.ready >= it.wanted => (Tone::Good, "ready"),
        _ => (Tone::Busy, "not_ready"),
    };
    (tone, tr(&format!("containers.state.{key}")))
}

/// 一组是什么。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// compose 项目。
    Project(String),
    Namespace(String),
    /// 不归组的，别的组也有时才有组头。
    Others,
    /// Kubernetes 替 Pod 开的容器。
    Kubernetes,
}

impl Place {
    /// 记着收起没有用的键。
    pub fn key(&self) -> String {
        match self {
            Self::Project(name) => format!("project/{name}"),
            Self::Namespace(name) => format!("namespace/{name}"),
            Self::Others => "others".into(),
            Self::Kubernetes => "kubernetes".into(),
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Project(name) | Self::Namespace(name) => name.clone(),
            Self::Others => tr("containers.others"),
            Self::Kubernetes => "Kubernetes".into(),
        }
    }

    /// 平时收着：Kubernetes 自己的东西多，又很少要看。
    pub fn folded(&self) -> bool {
        match self {
            Self::Namespace(name) => matches!(name.as_str(), "kube-system" | "kube-public" | "kube-node-lease"),
            Self::Kubernetes => true,
            _ => false,
        }
    }
}

/// 列表上的一组。
#[derive(Debug)]
pub struct Group<'a> {
    pub place: Place,
    pub items: Vec<Item<'a>>,
}

impl Group<'_> {
    /// 组头右边的个数：容器写几个在跑、一共几个，别的只写一共几个。
    pub fn count(&self) -> String {
        let up = self.items.iter().filter(|item| matches!(item, Item::Container(it) if it.state.is_up())).count();
        match self.items.first() {
            Some(Item::Container(_)) => format!("{up}/{}", self.items.len()),
            _ => self.items.len().to_string(),
        }
    }

    /// compose 项目的几个容器一起能做的事，别的组没有。
    pub fn acts(&self) -> Vec<Act> {
        if !matches!(self.place, Place::Project(_)) {
            return Vec::new();
        }
        let up = |item: &Item| matches!(item, Item::Container(it) if it.state.is_up());
        let mut acts = vec![Act::Logs];
        if !self.items.iter().all(up) {
            acts.push(Act::Start);
        }
        if self.items.iter().any(up) {
            acts.extend([Act::Restart, Act::Stop]);
        }
        acts.push(Act::Remove);
        acts
    }

    /// 对这个 compose 项目的几个容器一起做 `act`，要引擎做什么。
    pub fn action(&self, act: Act) -> Option<ContainerAction> {
        let step = match act {
            Act::Start => ContainerStep::Start,
            Act::Restart => ContainerStep::Restart,
            Act::Stop => ContainerStep::Stop,
            Act::Remove => ContainerStep::Remove,
            Act::Logs | Act::Shell => return None,
        };
        Some(ContainerAction::Containers { ids: self.items.iter().map(|item| item.id()).collect(), step })
    }
}

/// 把 `resources` 里名字或镜像带着 `query` 的分组排好：收着的组排后面，组内在跑的容器排前面，其余按名字。
pub fn groups<'a>(resources: &'a Resources, query: &str) -> Vec<Group<'a>> {
    let query = query.trim().to_lowercase();
    let mut groups: Vec<Group> = Vec::new();
    for item in items(resources) {
        let place = item.place();
        let mut texts = vec![item.name()];
        texts.extend(place.iter().map(Place::title));
        if let Item::Container(it) = item {
            texts.extend([it.name.clone(), it.image.clone()]);
        }
        if !query.is_empty() && !texts.iter().any(|text| text.to_lowercase().contains(&query)) {
            continue;
        }
        let place = place.unwrap_or(Place::Others);
        match groups.iter_mut().find(|group| group.place == place) {
            Some(group) => group.items.push(item),
            None => groups.push(Group { place, items: vec![item] }),
        }
    }
    for group in &mut groups {
        group.items.sort_by_key(|item| {
            let down = matches!(item, Item::Container(it) if !it.state.is_up());
            (down, item.name().to_lowercase(), item.id())
        });
    }
    groups.sort_by_key(|group| (group.place.folded(), group.place.clone()));
    groups
}

/// 连不上、列不出时能怎么办（翻译键）；看不出原因的为空。`os` 是引擎命令跑在的那台电脑的系统。
pub fn hint(reason: &str, os: &str) -> Option<&'static str> {
    let reason = reason.to_lowercase();
    if reason.contains("no route to host") && os == "macos" {
        Some("containers.hint.local_network")
    } else if reason.contains("permission denied") && reason.contains("docker") {
        Some("containers.hint.docker_group")
    } else if reason.contains("cannot connect to the docker daemon")
        || reason.contains("connection refused")
        || reason.contains("failed to connect to the docker api")
    {
        Some("containers.hint.not_running")
    } else if reason.contains("unauthorized") || reason.contains("must be logged in") {
        Some("containers.hint.credentials")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use runode_types::container::{ComposeService, PodName, ServicePort};

    use super::*;

    fn container(name: &str, state: ContainerState, status: &str) -> Container {
        Container {
            id: format!("id-{name}"),
            name: name.into(),
            image: "nginx".into(),
            state,
            status: status.into(),
            ports: Vec::new(),
            compose: None,
            pod: None,
        }
    }

    fn of_project(project: &str, service: &str, state: ContainerState) -> Container {
        let compose = Some(ComposeService { project: project.into(), service: service.into() });
        Container { compose, ..container(&format!("{project}-{service}-1"), state, "") }
    }

    #[test]
    fn projects_come_first_and_pods_containers_last() {
        use ContainerState::*;
        let pod = Some(PodName { namespace: "demo".into(), name: "hello".into() });
        let resources = Resources::Containers(vec![
            Container { pod, ..container("k8s_hello", Running, "Up 1 minute") },
            container("redis", Exited, "Exited (0) 1 hour ago"),
            of_project("shop", "web", Exited),
            of_project("shop", "db", Running),
            container("proxy", Running, "Up 1 hour"),
        ]);
        let summary = |query: &str| -> Vec<_> {
            groups(&resources, query)
                .iter()
                .map(|group| (group.place.key(), group.count(), group.items.iter().map(|item| item.name()).collect()))
                .collect::<Vec<(String, String, Vec<String>)>>()
        };
        assert_eq!(
            summary(""),
            [
                ("project/shop".to_owned(), "1/2".to_owned(), vec!["db".to_owned(), "web".into()]),
                ("others".into(), "1/2".into(), vec!["proxy".into(), "redis".into()]),
                ("kubernetes".into(), "1/1".into(), vec!["k8s_hello".into()]),
            ]
        );
        // 按项目名也筛得到。
        assert_eq!(summary("SHOP").len(), 1);
        assert_eq!(summary("redis")[0].2, ["redis"]);
        assert!(summary("nothing").is_empty());

        let shop = &groups(&resources, "shop")[0];
        assert_eq!(shop.acts(), [Act::Logs, Act::Start, Act::Restart, Act::Stop, Act::Remove]);
        assert_eq!(
            shop.action(Act::Stop),
            Some(ContainerAction::Containers {
                ids: vec!["id-shop-db-1".into(), "id-shop-web-1".into()],
                step: ContainerStep::Stop
            })
        );
    }

    #[test]
    fn container_states_read_plainly() {
        use ContainerState::*;
        let state = |state, status| container_state(&container("web", state, status));
        assert_eq!(state(Running, "Up 3 minutes (healthy)"), (Tone::Good, tr("containers.state.running")));
        assert_eq!(state(Running, "Up 3 minutes (unhealthy)"), (Tone::Bad, tr("containers.state.unhealthy")));
        assert_eq!(state(Running, "Up 1 second (health: starting)"), (Tone::Busy, tr("containers.state.starting")));
        assert_eq!(state(Exited, "Exited (0) 2 hours ago"), (Tone::Idle, tr("containers.state.stopped")));
        // `docker stop` 等不到它自己退出时强杀的。
        assert_eq!(state(Exited, "Exited (137) 2 hours ago"), (Tone::Idle, tr("containers.state.stopped")));
        let (tone, text) = state(Exited, "Exited (1) 2 hours ago");
        assert!(tone == Tone::Bad && text.contains('1'), "{text}");
        for status in [Created, Running, Paused, Restarting, Removing, Exited, Dead] {
            assert!(!state(status, "").1.starts_with("containers."), "{status:?}");
        }
    }

    #[test]
    fn what_can_be_done_follows_the_state() {
        use ContainerState::*;
        let running = container("web", Running, "Up");
        assert_eq!(Item::Container(&running).acts(), [Act::Logs, Act::Shell, Act::Restart, Act::Stop, Act::Remove]);
        let paused = container("web", Paused, "Up (Paused)");
        let resume = Item::Container(&paused).action(Act::Start);
        assert!(matches!(resume, Some(ContainerAction::Containers { step: ContainerStep::Unpause, .. })));
        // Pod 的容器在 Pod 那一页管。
        let pod = Some(PodName { namespace: "demo".into(), name: "hello".into() });
        let of_pod = Container { pod, ..container("k8s", Running, "Up") };
        assert_eq!(Item::Container(&of_pod).acts(), [Act::Logs, Act::Shell]);

        let used =
            Image { id: "sha256:1".into(), name: Some("web:1".into()), size: "1MB".into(), created: None, used: true };
        assert!(Item::Image(&used).blocked(Act::Remove).is_some());
        assert_eq!(Item::Image(&used).action(Act::Remove), Some(ContainerAction::RemoveImage { id: "web:1".into() }));
        for act in [Act::Logs, Act::Shell, Act::Start, Act::Stop, Act::Restart, Act::Remove] {
            assert!(!act.label().starts_with("containers."), "{act:?}");
        }
    }

    #[test]
    fn columns_match_the_cells() {
        let container = container("web", ContainerState::Running, "Up");
        let volume = Volume { name: "html".into(), driver: "local".into(), project: None };
        assert_eq!(Item::Container(&container).cells().len(), columns(ResourceKind::Containers).len());
        assert_eq!(Item::Volume(&volume).cells().len(), columns(ResourceKind::Volumes).len());
        for resource in ResourceKind::DOCKER.into_iter().chain(ResourceKind::KUBERNETES) {
            for column in columns(resource) {
                assert!(!tr(column.title).starts_with("containers."), "{}", column.title);
            }
        }
    }

    #[test]
    fn ports_open_where_the_engine_is() {
        let port = |address: Option<&str>| PublishedPort {
            address: address.map(Into::into),
            host: 8080,
            container: 80,
            udp: false,
        };
        let url = |address, endpoint: &str| published_address(&port(address), endpoint).map(|it| it.url(9000));
        // 引擎就在那台电脑上：转到本机的端口上再打开。
        assert_eq!(url(None, "unix:///var/run/docker.sock").as_deref(), Some("http://localhost:9000"));
        assert_eq!(url(Some("127.0.0.1"), "unix:///run/docker.sock").as_deref(), Some("http://localhost:9000"));
        assert_eq!(url(None, "npipe:////./pipe/docker_engine").as_deref(), Some("http://localhost:9000"));
        // 引擎在别的机器上：直接连那台机器；只给它自己连的打不开。
        assert_eq!(url(None, "ssh://me@10.0.0.3").as_deref(), Some("http://10.0.0.3:8080"));
        assert_eq!(url(None, "tcp://[fd00::3]:2375").as_deref(), Some("http://[fd00::3]:8080"));
        assert_eq!(url(Some("127.0.0.1"), "tcp://10.0.0.3:2375"), None);
        assert_eq!(url(Some("192.168.1.5"), "unix:///run/docker.sock").as_deref(), Some("http://192.168.1.5:8080"));
        assert_eq!(published_address(&PublishedPort { udp: true, ..port(None) }, "unix:///run/docker.sock"), None);

        let service = Service {
            namespace: "demo".into(),
            name: "hello".into(),
            kind: "NodePort".into(),
            cluster_ip: "10.43.0.7".into(),
            ports: vec![
                ServicePort { port: 443, node_port: Some(30443), udp: false },
                ServicePort { port: 80, node_port: None, udp: false },
            ],
        };
        let ports = Item::Service(&service).ports("https://10.0.0.3:6443");
        assert_eq!(ports[0].1.as_ref().map(|it| it.url(30443)).as_deref(), Some("https://10.0.0.3:30443"));
        assert_eq!(ports[1], ("80".to_owned(), None));
    }

    #[test]
    fn failures_come_with_a_way_out() {
        let refused =
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?";
        assert_eq!(hint(refused, "linux"), Some("containers.hint.not_running"));
        let denied = "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock";
        assert_eq!(hint(denied, "linux"), Some("containers.hint.docker_group"));
        let blocked = "dial tcp 10.0.0.3:6443: connect: no route to host";
        assert_eq!(hint(blocked, "macos"), Some("containers.hint.local_network"));
        assert_eq!(hint(blocked, "linux"), None);
        assert_eq!(hint("something else", "macos"), None);
    }
}
