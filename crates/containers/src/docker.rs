//! 跑 docker 命令，读它的 JSON 输出。

use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};

use runode_types::container::{
    ComposeService, Container, ContainerAction, ContainerDetails, ContainerState, ContainerStats, ContainerStep,
    Engine, EngineId, EngineKind, Image, Mount, Network, PodName, PublishedPort, ResourceKind, Resources, Volume,
};
use serde::Deserialize;

use crate::{
    time::unix,
    tool::{QUICK, SLOW, docker, docker_in, json_lines, run},
};

/// 只在 docker 自己的网络上才有的几种驱动，自带的网络各一个。
const BUILTIN_NETWORKS: [&str; 3] = ["bridge", "host", "none"];

pub(crate) fn engines() -> io::Result<Vec<Engine>> {
    let text = run(docker()?.args(["context", "ls", "--format", "json"]), QUICK)?;
    let mut engines = parse_contexts(&text)?;
    engines.retain(|engine| reachable(&engine.endpoint));
    Ok(engines)
}

/// 端点是这台电脑上的 socket 时，没有人在听的不算：装了 docker 命令、没装引擎的电脑上也有 `default` 这个 context。
fn reachable(endpoint: &str) -> bool {
    endpoint.strip_prefix("unix://").is_none_or(|path| Path::new(path).exists())
}

/// 本机的引擎里有没有容器在跑，`skip` 认出的 socket 不连。端点在别的机器上的也不问：每次都要另建连接，ssh 的还可能要
/// 用户输密码。
pub(crate) fn any_running(skip: impl Fn(&Path) -> bool) -> io::Result<bool> {
    let mut seen = HashSet::new();
    Ok(engines()?.into_iter().any(|engine| {
        let Some(socket) = local_socket(&engine.endpoint) else { return false };
        if skip(&socket) || !seen.insert(socket) {
            return false;
        }
        let ids = docker_in(&engine.id.context).and_then(|mut docker| run(docker.args(["ps", "--quiet"]), QUICK));
        ids.inspect_err(|err| tracing::debug!("cannot ask {}: {err}", engine.id.context))
            .is_ok_and(|ids| !ids.trim().is_empty())
    }))
}

/// `endpoint` 是这台电脑上的 socket 或命名管道时，它的真实路径：`/var/run/docker.sock` 常是指向别处的符号链接。
fn local_socket(endpoint: &str) -> Option<PathBuf> {
    // 命名管道一打开就是连上去，不解析。
    if let Some(pipe) = endpoint.strip_prefix("npipe://") {
        return Some(pipe.into());
    }
    let path = endpoint.strip_prefix("unix://")?;
    Some(fs::canonicalize(path).unwrap_or_else(|_| path.into()))
}

/// 解 `docker context ls --format json` 的输出，当前的排最前面。
pub fn parse_contexts(text: &str) -> io::Result<Vec<Engine>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Line {
        name: String,
        current: bool,
        docker_endpoint: String,
    }
    let mut lines: Vec<Line> = json_lines(text)?;
    lines.sort_by_key(|line| !line.current);
    Ok(lines
        .into_iter()
        .map(|line| Engine {
            id: EngineId { kind: EngineKind::Docker, context: line.name },
            endpoint: line.docker_endpoint,
            current: line.current,
        })
        .collect())
}

pub(crate) fn list(context: &str, resource: ResourceKind) -> io::Result<Resources> {
    let args: &[&str] = match resource {
        ResourceKind::Containers => &["ps", "--all", "--no-trunc", "--format", "json"],
        ResourceKind::Images => &["image", "ls", "--no-trunc", "--format", "json"],
        ResourceKind::Volumes => &["volume", "ls", "--format", "json"],
        ResourceKind::Networks => &["network", "ls", "--no-trunc", "--format", "json"],
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "docker has no such resources")),
    };
    parse(resource, &run(docker_in(context)?.args(args), QUICK)?)
}

/// 解列 `resource` 的输出。
pub fn parse(resource: ResourceKind, text: &str) -> io::Result<Resources> {
    Ok(match resource {
        ResourceKind::Images => Resources::Images(parse_images(text)?),
        ResourceKind::Volumes => Resources::Volumes(parse_volumes(text)?),
        ResourceKind::Networks => Resources::Networks(parse_networks(text)?),
        _ => Resources::Containers(parse_containers(text)?),
    })
}

fn parse_containers(text: &str) -> io::Result<Vec<Container>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Line {
        #[serde(rename = "ID")]
        id: String,
        names: String,
        image: String,
        state: ContainerState,
        status: String,
        ports: String,
        labels: String,
    }
    let lines: Vec<Line> = json_lines(text)?;
    Ok(lines
        .into_iter()
        .map(|line| {
            let labels = labels(&line.labels);
            let label = |key: &str| labels.get(key).map(|value| (*value).to_owned());
            Container {
                compose: label("com.docker.compose.project").map(|project| ComposeService {
                    project,
                    service: label("com.docker.compose.service").unwrap_or_default(),
                }),
                pod: label("io.kubernetes.pod.name")
                    .map(|name| PodName { namespace: label("io.kubernetes.pod.namespace").unwrap_or_default(), name }),
                ports: parse_ports(&line.ports),
                id: line.id,
                // 被别的容器 `--link` 过的有几个名字，自己的那个不带斜杠。
                name: line.names.split(',').find(|name| !name.contains('/')).unwrap_or(&line.names).to_owned(),
                image: line.image,
                state: line.state,
                status: line.status,
            }
        })
        .collect())
}

/// docker 把标签写成 `键=值,键=值`，值里的逗号不转义：没有等号的那一段是上一个值剩下的，丢掉。
fn labels(text: &str) -> BTreeMap<&str, &str> {
    text.split(',').filter_map(|label| label.split_once('=')).collect()
}

/// 解 `0.0.0.0:8081->80/tcp, [::]:8081->80/tcp, 9000/tcp` 里发布出来的端口。IPv4 和 IPv6 各报一遍的只留一个，连着的一段
/// 逐个列出来。
pub fn parse_ports(text: &str) -> Vec<PublishedPort> {
    let mut ports: Vec<PublishedPort> = Vec::new();
    for published in text.split(", ") {
        let Some((from, to)) = published.split_once("->") else { continue };
        let Some((address, host)) = from.rsplit_once(':') else { continue };
        let (container, protocol) = to.split_once('/').unwrap_or((to, "tcp"));
        let (Some(host), Some(container)) = (range(host), range(container)) else { continue };
        let address = address.trim_start_matches('[').trim_end_matches(']');
        let address = (!matches!(address, "" | "0.0.0.0" | "::")).then(|| address.to_owned());
        for (host, container) in host.zip(container) {
            let port = PublishedPort { address: address.clone(), host, container, udp: protocol == "udp" };
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    ports
}

/// `8000-8003` 或 `8000`。
fn range(text: &str) -> Option<std::ops::RangeInclusive<u16>> {
    let (first, last) = text.split_once('-').unwrap_or((text, text));
    Some(first.parse().ok()?..=last.parse().ok()?)
}

fn parse_images(text: &str) -> io::Result<Vec<Image>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Line {
        #[serde(rename = "ID")]
        id: String,
        repository: String,
        tag: String,
        size: String,
        created_at: String,
        containers: String,
    }
    let lines: Vec<Line> = json_lines(text)?;
    Ok(lines
        .into_iter()
        .map(|line| Image {
            name: (line.repository != "<none>").then(|| match line.tag.as_str() {
                "<none>" => line.repository,
                tag => format!("{}:{tag}", line.repository),
            }),
            id: line.id,
            size: line.size,
            created: unix(&line.created_at),
            used: line.containers.parse().is_ok_and(|containers: u32| containers > 0),
        })
        .collect())
}

fn parse_volumes(text: &str) -> io::Result<Vec<Volume>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Line {
        name: String,
        driver: String,
        labels: String,
    }
    let lines: Vec<Line> = json_lines(text)?;
    Ok(lines
        .into_iter()
        .map(|line| Volume { project: project(&line.labels), name: line.name, driver: line.driver })
        .collect())
}

fn parse_networks(text: &str) -> io::Result<Vec<Network>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Line {
        #[serde(rename = "ID")]
        id: String,
        name: String,
        driver: String,
        labels: String,
    }
    let lines: Vec<Line> = json_lines(text)?;
    Ok(lines
        .into_iter()
        .map(|line| Network {
            project: project(&line.labels),
            builtin: BUILTIN_NETWORKS.contains(&line.name.as_str()),
            id: line.id,
            name: line.name,
            driver: line.driver,
        })
        .collect())
}

fn project(text: &str) -> Option<String> {
    labels(text).get("com.docker.compose.project").map(|project| (*project).to_owned())
}

pub(crate) fn inspect(context: &str, id: &str) -> io::Result<ContainerDetails> {
    parse_details(&run(docker_in(context)?.args(["container", "inspect", "--", id]), QUICK)?)
}

/// 解 `docker container inspect` 一个容器的输出。
pub fn parse_details(text: &str) -> io::Result<ContainerDetails> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Inspected {
        created: String,
        path: String,
        args: Option<Vec<String>>,
        config: Config,
        host_config: HostConfig,
        mounts: Option<Vec<MountPoint>>,
        network_settings: NetworkSettings,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Config {
        env: Option<Vec<String>>,
        #[serde(default)]
        working_dir: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct HostConfig {
        restart_policy: RestartPolicy,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct RestartPolicy {
        name: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct MountPoint {
        #[serde(rename = "Type")]
        kind: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        source: String,
        destination: String,
        #[serde(rename = "RW")]
        writable: bool,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct NetworkSettings {
        networks: Option<BTreeMap<String, Endpoint>>,
    }
    #[derive(Deserialize)]
    struct Endpoint {
        #[serde(rename = "IPAddress", default)]
        address: String,
    }
    let inspected: Vec<Inspected> = serde_json::from_str(text)?;
    let found = inspected.into_iter().next().ok_or_else(|| io::Error::other("docker found no such container"))?;
    Ok(ContainerDetails {
        command: [found.path].into_iter().chain(found.args.unwrap_or_default()).collect(),
        env: found.config.env.unwrap_or_default(),
        working_dir: found.config.working_dir,
        mounts: found
            .mounts
            .unwrap_or_default()
            .into_iter()
            .map(|mount| {
                let volume = mount.kind == "volume";
                Mount {
                    source: if volume { mount.name } else { mount.source },
                    target: mount.destination,
                    volume,
                    read_only: !mount.writable,
                }
            })
            .collect(),
        networks: (found.network_settings.networks.unwrap_or_default().into_iter())
            .map(|(name, endpoint)| (name, endpoint.address))
            .collect(),
        restart: found.host_config.restart_policy.name,
        created: unix(&found.created),
    })
}

pub(crate) fn stats(context: &str) -> io::Result<Vec<ContainerStats>> {
    parse_stats(&run(docker_in(context)?.args(["stats", "--no-stream", "--no-trunc", "--format", "json"]), QUICK)?)
}

/// 解 `docker stats --format json` 的输出。
pub fn parse_stats(text: &str) -> io::Result<Vec<ContainerStats>> {
    #[derive(Deserialize)]
    struct Line {
        #[serde(rename = "ID")]
        id: String,
        #[serde(rename = "CPUPerc")]
        cpu: String,
        #[serde(rename = "MemUsage")]
        memory: String,
    }
    let lines: Vec<Line> = json_lines(text)?;
    Ok(lines.into_iter().map(|line| ContainerStats { id: line.id, cpu: line.cpu, memory: line.memory }).collect())
}

pub(crate) fn act(context: &str, action: &ContainerAction) -> io::Result<()> {
    let mut command = docker_in(context)?;
    match action {
        ContainerAction::Containers { ids, step } => {
            let verb: &[&str] = match step {
                ContainerStep::Start => &["start"],
                ContainerStep::Stop => &["stop"],
                ContainerStep::Restart => &["restart"],
                ContainerStep::Unpause => &["unpause"],
                ContainerStep::Remove => &["rm", "--force"],
            };
            command.arg("container").args(verb).arg("--").args(ids)
        }
        ContainerAction::RemoveImage { id } => command.args(["image", "rm", "--", id]),
        ContainerAction::PruneImages => command.args(["image", "prune", "--force"]),
        ContainerAction::RemoveVolume { name } => command.args(["volume", "rm", "--", name]),
        ContainerAction::RemoveNetwork { id } => command.args(["network", "rm", "--", id]),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "docker cannot do this")),
    };
    run(&mut command, SLOW).map(drop)
}
