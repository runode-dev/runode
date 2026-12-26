//! 跑 kubectl，读它的 JSON 输出。

use std::{collections::BTreeMap, io};

use runode_types::container::{
    ContainerAction, Engine, EngineId, EngineKind, Pod, PodHealth, PodName, ResourceKind, Resources, Service,
    ServicePort, Workload, WorkloadId, WorkloadKind,
};
use serde::Deserialize;

use crate::{
    time::unix,
    tool::{QUICK, SLOW, kubectl_command, kubectl_in, run},
};

pub(crate) fn engines() -> io::Result<Vec<Engine>> {
    parse_config(&run(kubectl_command()?.args(["config", "view", "--output", "json"]), QUICK)?)
}

/// 解 `kubectl config view -o json` 的输出，当前的 context 排最前面，指着不存在的集群的不要。
pub fn parse_config(text: &str) -> io::Result<Vec<Engine>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "kebab-case")]
    struct Config {
        clusters: Option<Vec<NamedCluster>>,
        contexts: Option<Vec<NamedContext>>,
        #[serde(default)]
        current_context: String,
    }
    #[derive(Deserialize)]
    struct NamedCluster {
        name: String,
        cluster: Cluster,
    }
    #[derive(Deserialize)]
    struct Cluster {
        #[serde(default)]
        server: String,
    }
    #[derive(Deserialize)]
    struct NamedContext {
        name: String,
        context: Context,
    }
    #[derive(Deserialize)]
    struct Context {
        #[serde(default)]
        cluster: String,
    }
    let config: Config = serde_json::from_str(text)?;
    let servers: BTreeMap<String, String> =
        config.clusters.unwrap_or_default().into_iter().map(|named| (named.name, named.cluster.server)).collect();
    let mut engines: Vec<Engine> = (config.contexts.unwrap_or_default().into_iter())
        .filter_map(|named| {
            Some(Engine {
                endpoint: servers.get(&named.context.cluster)?.clone(),
                current: named.name == config.current_context,
                id: EngineId { kind: EngineKind::Kubernetes, context: named.name },
            })
        })
        .collect();
    engines.sort_by_key(|engine| !engine.current);
    Ok(engines)
}

pub(crate) fn list(context: &str, resource: ResourceKind) -> io::Result<Resources> {
    let kinds = match resource {
        ResourceKind::Pods => "pods",
        ResourceKind::Workloads => "deployments,statefulsets,daemonsets,jobs",
        ResourceKind::Services => "services",
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "Kubernetes has no such resources")),
    };
    let text = run(kubectl_in(context)?.args(["get", kinds, "--all-namespaces", "--output", "json"]), QUICK)?;
    parse(resource, &text)
}

/// 解列 `resource` 的输出。
pub fn parse(resource: ResourceKind, text: &str) -> io::Result<Resources> {
    Ok(match resource {
        ResourceKind::Workloads => Resources::Workloads(parse_workloads(text)?),
        ResourceKind::Services => Resources::Services(parse_services(text)?),
        _ => Resources::Pods(parse_pods(text)?),
    })
}

#[derive(Deserialize)]
struct List<T> {
    items: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    name: String,
    #[serde(default)]
    namespace: String,
    creation_timestamp: Option<String>,
    deletion_timestamp: Option<String>,
}

impl Meta {
    fn created(&self) -> Option<i64> {
        self.creation_timestamp.as_deref().and_then(unix)
    }
}

fn parse_pods(text: &str) -> io::Result<Vec<Pod>> {
    #[derive(Deserialize)]
    struct Item {
        metadata: Meta,
        spec: Spec,
        #[serde(default)]
        status: Status,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Spec {
        containers: Vec<Named>,
        #[serde(default)]
        node_name: String,
    }
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct Status {
        phase: String,
        reason: String,
        message: String,
        init_container_statuses: Vec<ContainerStatus>,
        container_statuses: Vec<ContainerStatus>,
    }
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct ContainerStatus {
        ready: bool,
        restart_count: u32,
        state: State,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct State {
        waiting: Option<Stopped>,
        terminated: Option<Stopped>,
    }
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct Stopped {
        reason: String,
        message: String,
        exit_code: i32,
    }
    let list: List<Item> = serde_json::from_str(text)?;
    Ok(list
        .items
        .into_iter()
        .map(|Item { metadata, spec, status }| {
            let ready = status.container_statuses.iter().filter(|container| container.ready).count();
            let restarts = status.container_statuses.iter().map(|container| container.restart_count).sum();
            let done = status.phase == "Succeeded";
            // 卡住的容器说的原因比整个 Pod 的阶段有用，先看初始化容器。
            let stuck =
                (status.init_container_statuses.iter().chain(&status.container_statuses)).find_map(|container| {
                    let state = &container.state;
                    let failed = state.terminated.as_ref().filter(|ended| ended.exit_code != 0);
                    state.waiting.as_ref().or(failed).filter(|stopped| !stopped.reason.is_empty())
                });
            let (reason, message) = match stuck {
                _ if metadata.deletion_timestamp.is_some() => ("Terminating".to_owned(), String::new()),
                Some(stopped) if !done => (stopped.reason.clone(), stopped.message.clone()),
                _ if !status.reason.is_empty() => (status.reason, status.message),
                _ if done => ("Completed".to_owned(), String::new()),
                _ => (status.phase.clone(), status.message),
            };
            // 在建容器、等初始化容器跑完是正常的一步，别的等待原因都是出了错。
            let waiting =
                matches!(reason.as_str(), "ContainerCreating" | "PodInitializing" | "Pending" | "Terminating");
            let health = if done {
                PodHealth::Done
            } else if status.phase == "Failed" || (stuck.is_some() && !waiting) {
                PodHealth::Failed
            } else if status.phase == "Running" && ready == spec.containers.len() && !waiting {
                PodHealth::Ready
            } else {
                PodHealth::Pending
            };
            Pod {
                created: metadata.created(),
                name: PodName { namespace: metadata.namespace, name: metadata.name },
                status: reason,
                health,
                message,
                ready: ready.try_into().unwrap_or(u32::MAX),
                containers: spec.containers.into_iter().map(|container| container.name).collect(),
                restarts,
                node: spec.node_name,
            }
        })
        .collect())
}

fn parse_workloads(text: &str) -> io::Result<Vec<Workload>> {
    #[derive(Deserialize)]
    struct Item {
        kind: String,
        metadata: Meta,
        spec: Spec,
        #[serde(default)]
        status: Status,
    }
    #[derive(Deserialize)]
    struct Spec {
        replicas: Option<u32>,
        completions: Option<u32>,
        template: Template,
    }
    #[derive(Deserialize)]
    struct Template {
        spec: PodSpec,
    }
    #[derive(Deserialize)]
    struct PodSpec {
        containers: Vec<Image>,
    }
    #[derive(Deserialize)]
    struct Image {
        image: String,
    }
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct Status {
        ready_replicas: u32,
        desired_number_scheduled: u32,
        number_ready: u32,
        succeeded: u32,
    }
    let list: List<Item> = serde_json::from_str(text)?;
    let mut workloads: Vec<Workload> = list
        .items
        .into_iter()
        .filter_map(|Item { kind, metadata, spec, status }| {
            let (kind, ready, wanted) = match kind.as_str() {
                "Deployment" => (WorkloadKind::Deployment, status.ready_replicas, spec.replicas.unwrap_or(1)),
                "StatefulSet" => (WorkloadKind::StatefulSet, status.ready_replicas, spec.replicas.unwrap_or(1)),
                "DaemonSet" => (WorkloadKind::DaemonSet, status.number_ready, status.desired_number_scheduled),
                "Job" => (WorkloadKind::Job, status.succeeded, spec.completions.unwrap_or(1)),
                _ => return None,
            };
            Some(Workload {
                created: metadata.created(),
                id: WorkloadId { kind, namespace: metadata.namespace, name: metadata.name },
                ready,
                wanted,
                images: spec.template.spec.containers.into_iter().map(|container| container.image).collect(),
            })
        })
        .collect();
    workloads.sort_by(|a, b| (&a.id.namespace, &a.id.name, a.id.kind).cmp(&(&b.id.namespace, &b.id.name, b.id.kind)));
    Ok(workloads)
}

fn parse_services(text: &str) -> io::Result<Vec<Service>> {
    #[derive(Deserialize)]
    struct Item {
        metadata: Meta,
        spec: Spec,
    }
    #[derive(Deserialize)]
    struct Spec {
        #[serde(rename = "type", default)]
        kind: String,
        #[serde(rename = "clusterIP", default)]
        cluster_ip: String,
        #[serde(default)]
        ports: Vec<Port>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Port {
        port: u16,
        node_port: Option<u16>,
        #[serde(default)]
        protocol: String,
    }
    let list: List<Item> = serde_json::from_str(text)?;
    Ok(list
        .items
        .into_iter()
        .map(|Item { metadata, spec }| Service {
            namespace: metadata.namespace,
            name: metadata.name,
            kind: spec.kind,
            cluster_ip: spec.cluster_ip,
            ports: (spec.ports.into_iter())
                .map(|port| ServicePort { port: port.port, node_port: port.node_port, udp: port.protocol == "UDP" })
                .collect(),
        })
        .collect())
}

pub(crate) fn act(context: &str, action: &ContainerAction) -> io::Result<()> {
    let mut command = kubectl_in(context)?;
    let target = |workload: &WorkloadId| format!("{}/{}", workload.kind.name(), workload.name);
    match action {
        ContainerAction::DeletePod { pod } => {
            command.args(["delete", "pod", "--wait=false", "--namespace", &pod.namespace, "--", &pod.name])
        }
        ContainerAction::DeleteWorkload { workload } => {
            command.args(["delete", "--wait=false", "--namespace", &workload.namespace, "--", &target(workload)])
        }
        ContainerAction::RestartWorkload { workload } => {
            command.args(["rollout", "restart", "--namespace", &workload.namespace, "--", &target(workload)])
        }
        ContainerAction::ScaleWorkload { workload, replicas } => {
            let replicas = format!("--replicas={replicas}");
            command.args(["scale", &replicas, "--namespace", &workload.namespace, "--", &target(workload)])
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "kubectl cannot do this")),
    };
    run(&mut command, SLOW).map(drop)
}
