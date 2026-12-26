//! k3s：和 dockerd 用同一个 containerd，本机构建的镜像 Pod 直接能用。跟着它的服务知道要替外面开哪些端口，跟着它的
//! Pod 知道有没有人在用。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::wire::{Published, Report, Transport};
use serde_json::Value;

use crate::{boot::wait_for_network, connection::Guest, containerd, http, log::say, machine};

/// 外面下载好的程序挂在这里。
pub const TOOLS: &str = "/opt/runode";

const CONFIG: &str = "/etc/rancher/k3s/k3s.yaml";

/// 不用加密和凭据就能问 Kubernetes 的 socket，`kubectl proxy` 开的。
const API: &str = "/run/kubernetes.sock";

/// k3s 最多用几个核，它的定时器最多晚多久响。它闲着也有上百个定时器，摊在很多核上、各响各的，每秒要把核叫醒上千次。
const CORES: usize = 2;
const TIMER_SLACK: Duration = Duration::from_millis(20);

/// 让 k3s 的程序闲着时更省电，在分出来的子进程里、换成它之前调。
fn rest_more() -> io::Result<()> {
    machine::use_cores(CORES)?;
    machine::slacken_timers(TIMER_SLACK)
}

/// containerd 记着有哪些镜像的库，隔多久看一次它变没变。
const IMAGES: &str = "/var/lib/containerd/io.containerd.metadata.v1.bolt/meta.db";
const IMAGES_CHECK: Duration = Duration::from_secs(5);

/// 停 Pod 时最多等它们自己退出多久。
const STOP_LIMIT: Duration = Duration::from_secs(10);

fn program() -> PathBuf {
    Path::new(TOOLS).join("k3s")
}

/// 起 k3s，一直守着；它能连了就告诉外面，再跟着看它的服务和 Pod。
pub fn keep(guest: &Arc<Guest>) {
    guest.kubernetes.keep(guest, || {
        // k3s 开机时认网卡的地址，还没拿到就起会退出。
        wait_for_network(Duration::from_secs(20));
        let mut command = Command::new(program());
        command.args([
            "server",
            &format!("--container-runtime-endpoint=unix://{}", containerd::SOCKET),
            // 镜像是和 docker 共用的，不由它清理。
            "--kubelet-arg=image-gc-high-threshold=100",
            // 要入口控制器的自己装；这几样各占几十兆内存。
            "--disable=traefik,metrics-server,gateway-api-crd,runtimes",
            "--flannel-backend=host-gw",
            "--node-name=runode",
        ]);
        // SAFETY: 分出来的子进程里只做系统调用，不分配内存、不碰锁。
        unsafe { command.pre_exec(rest_more) };
        command
    });
    let services = Arc::clone(guest);
    thread::spawn(move || follow_services(&services));
    let pods = Arc::clone(guest);
    thread::spawn(move || follow_pods(&pods));
    let images = Arc::clone(guest);
    thread::spawn(move || {
        let mut seen = None;
        while images.kubernetes.wanted() {
            thread::sleep(IMAGES_CHECK);
            let now = fs::metadata(IMAGES).and_then(|images| images.modified()).ok();
            if std::mem::replace(&mut seen, now) != now {
                forget_ids();
            }
        }
    });
}

/// 停掉 k3s 和它起的容器。
pub fn stop(guest: &Guest) {
    guest.kubernetes.stop();
    end_pods(guest);
    // 占位的容器、网络和 `kube-system` 里的也一起清掉。
    let mut crictl = Command::new(program());
    crictl.args(["crictl", "--runtime-endpoint", &format!("unix://{}", containerd::SOCKET), "rmp", "--all", "--force"]);
    match crictl.stdin(Stdio::null()).stdout(Stdio::null()).status() {
        Ok(status) if status.success() => {}
        failed => say(format_args!("cannot remove the pods: {failed:?}")),
    }
    forget_ids();
    guest.update(|running| {
        running.kubernetes_ports.clear();
        running.pods.clear();
    });
}

/// containerd 给 Kubernetes 用的部分把每个镜像的 id 也记成一个名字，留着的话 `docker images` 里会多出来，`docker rmi`
/// 之后镜像也还占着盘。去掉它们；镜像自己的名字还在，Pod 照样认得。
fn forget_ids() {
    let images = |args: &[&str]| {
        let mut command = Command::new(program());
        command.args(["ctr", "--address", containerd::SOCKET, "--namespace", containerd::NAMESPACE, "images"]);
        command.args(args).stdin(Stdio::null()).stderr(Stdio::null()).output()
    };
    let Ok(listed) = images(&["list", "--quiet"]) else { return };
    let listed = String::from_utf8_lossy(&listed.stdout);
    let ids: Vec<_> = listed.lines().filter(|name| name.starts_with("sha256:")).collect();
    if !ids.is_empty() {
        let _ = images(&[&["remove"], &ids[..]].concat());
    }
}

/// 请用户的 Pod 里的程序自己退出，等它们退完。
pub fn end_pods(guest: &Guest) {
    let groups: Vec<_> = guest.pods().iter().flat_map(|pod| groups(pod)).collect();
    for pid in groups.iter().flat_map(|group| processes(group)) {
        machine::terminate(pid);
    }
    let start = Instant::now();
    while groups.iter().any(|group| !processes(group).is_empty()) && start.elapsed() < STOP_LIMIT {
        thread::sleep(Duration::from_millis(20));
    }
}

/// uid 是 `pod` 的 Pod 里各个容器的 cgroup。
fn groups(pod: &str) -> Vec<PathBuf> {
    let classes = ["", "burstable", "besteffort"].map(|class| Path::new("/sys/fs/cgroup/kubepods").join(class));
    let dirs = classes.iter().filter_map(|class| fs::read_dir(class.join(format!("pod{pod}"))).ok());
    dirs.flatten().flatten().map(|entry| entry.path()).filter(|path| path.is_dir()).collect()
}

fn processes(group: &Path) -> Vec<u32> {
    let list = fs::read_to_string(group.join("cgroup.procs")).unwrap_or_default();
    list.lines().filter_map(|pid| pid.parse().ok()).collect()
}

/// 等 k3s 能连了告诉外面，跟着看服务，直到不要它了。
fn follow_services(guest: &Guest) {
    let mut proxy = None;
    while guest.kubernetes.wanted() {
        if proxy.as_mut().is_none_or(Ended::is_over) && Path::new(CONFIG).exists() {
            let _ = fs::remove_file(API);
            let mut command = Command::new(program());
            command.args(["kubectl", "proxy", "--kubeconfig", CONFIG, "--unix-socket", API]);
            // SAFETY: 分出来的子进程里只做系统调用，不分配内存、不碰锁。
            unsafe { command.pre_exec(rest_more) };
            command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            proxy = command.spawn().map(Ended).ok();
        }
        if node_is_ready().unwrap_or(false)
            && let Ok(config) = fs::read_to_string(CONFIG)
        {
            guest.report(&Report::Kubernetes { config });
            let watched = watch("/api/v1/services", published, |services| {
                let ports = services.values().flatten().copied().collect();
                guest.update(|running| running.kubernetes_ports = ports);
            });
            if let Err(err) = watched {
                say(format_args!("cannot follow the services: {err}"));
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// 跟着看用户的 Pod，直到不要 k3s 了。
fn follow_pods(guest: &Guest) {
    while guest.kubernetes.wanted() {
        let _ = watch("/api/v1/pods", containers_of, |pods| {
            let pods = pods.iter().filter_map(|(uid, count)| Some((uid.clone(), (*count)?))).collect();
            guest.update(|running| running.pods = pods);
        });
        thread::sleep(Duration::from_millis(500));
    }
}

/// 能连，这台机器也登记好了，能放 Pod。
fn node_is_ready() -> io::Result<bool> {
    let nodes: Value = serde_json::from_reader(http::get(API, "/api/v1/nodes")?)?;
    let conditions = nodes["items"][0]["status"]["conditions"].as_array().into_iter().flatten();
    Ok(conditions.into_iter().any(|it| it["type"] == "Ready" && it["status"] == "True"))
}

/// 跟着看 `path` 下的东西，按 uid 记着 `read` 从每一样里读出来的，一变就交给 `changed`；头一次等全列出来了才给。
/// Kubernetes 过一阵会自己断开，重来就是。
fn watch<T>(path: &str, read: fn(&Value) -> T, changed: impl Fn(&BTreeMap<String, T>)) -> io::Result<()> {
    let query = "watch=1&sendInitialEvents=true&resourceVersionMatch=NotOlderThan&allowWatchBookmarks=true";
    let events = http::get(API, &format!("{path}?{query}"))?;
    let mut now = BTreeMap::new();
    let mut listed = false;
    for event in serde_json::Deserializer::from_reader(events).into_iter::<Value>() {
        let event = event?;
        let (kind, meta) = (&event["type"], &event["object"]["metadata"]);
        if kind == "BOOKMARK" {
            listed |= meta["annotations"]["k8s.io/initial-events-end"] == "true";
        } else {
            let Some(uid) = meta["uid"].as_str() else { return Err(io::Error::other(event.to_string())) };
            if kind == "DELETED" {
                now.remove(uid);
            } else {
                now.insert(uid.to_owned(), read(&event["object"]));
            }
        }
        if listed {
            changed(&now);
        }
    }
    Ok(())
}

/// 用完就结束的子进程。
struct Ended(Child);

impl Ended {
    fn is_over(&mut self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 用户的一个 Pod 有几个容器在跑，还没起来的算一个；跑完了的和 Kubernetes 自己的为空。
fn containers_of(pod: &Value) -> Option<u32> {
    let phase = pod["status"]["phase"].as_str();
    if pod["metadata"]["namespace"] == "kube-system" || matches!(phase, Some("Succeeded" | "Failed")) {
        return None;
    }
    let states = pod["status"]["containerStatuses"].as_array().into_iter().flatten();
    let running = states.filter(|state| state["state"]["running"].is_object()).count();
    Some(running.try_into().unwrap_or(u32::MAX).max(1))
}

/// 一个服务从外面连得上的端口：NodePort 的，以及 LoadBalancer 的端口本身。
fn published(service: &Value) -> BTreeSet<Published> {
    let balanced = service["spec"]["type"] == "LoadBalancer";
    let mut found = BTreeSet::new();
    for port in service["spec"]["ports"].as_array().into_iter().flatten() {
        let transport = match port["protocol"].as_str() {
            Some("UDP") => Transport::Udp,
            Some("TCP") | None => Transport::Tcp,
            Some(_) => continue,
        };
        for number in [&port["nodePort"], if balanced { &port["port"] } else { &Value::Null }] {
            if let Some(number) = number.as_u64().and_then(|number| number.try_into().ok()) {
                found.insert(Published { port: number, transport, address: None });
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_of_services() {
        let ports =
            |service: Value| published(&service).into_iter().map(|it| (it.port, it.transport)).collect::<Vec<_>>();
        let inner =
            serde_json::json!({ "spec": { "type": "ClusterIP", "ports": [{ "port": 80, "protocol": "TCP" }] } });
        assert_eq!(ports(inner), []);
        let node = serde_json::json!({ "spec": { "type": "NodePort", "ports": [
            { "port": 80, "nodePort": 30080, "protocol": "TCP" },
            { "port": 53, "nodePort": 30053, "protocol": "UDP" },
        ] } });
        assert_eq!(ports(node), [(30053, Transport::Udp), (30080, Transport::Tcp)]);
        let balancer = serde_json::json!({ "spec": { "type": "LoadBalancer", "ports": [
            { "port": 80, "nodePort": 31000, "protocol": "TCP" },
        ] } });
        assert_eq!(ports(balancer), [(80, Transport::Tcp), (31000, Transport::Tcp)]);
    }

    #[test]
    fn pods_that_are_in_use() {
        let pod = |namespace: &str, phase: &str, states: Value| {
            containers_of(&serde_json::json!({
                "metadata": { "namespace": namespace },
                "status": { "phase": phase, "containerStatuses": states },
            }))
        };
        let running = serde_json::json!([{ "state": { "running": {} } }, { "state": { "running": {} } }]);
        assert_eq!(pod("kube-system", "Running", running.clone()), None);
        assert_eq!(pod("default", "Running", running), Some(2));
        assert_eq!(pod("default", "Pending", Value::Null), Some(1));
        assert_eq!(pod("default", "Succeeded", serde_json::json!([{ "state": { "terminated": {} } }])), None);
    }
}
