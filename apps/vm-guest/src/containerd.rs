//! containerd：dockerd 和 k3s 都用它跑容器，放在同一个命名空间里，镜像才是共用的。它们各自的镜像设置只有 docker 的
//! `daemon.json` 这一份，这里照着给 k3s 那边写好。

use std::{fs, io, path::Path, process::Command, sync::Arc};

use serde_json::Value;

use crate::connection::Guest;

pub const SOCKET: &str = "/run/containerd/containerd.sock";

/// Kubernetes 只看这个命名空间，名字是它定的。
pub const NAMESPACE: &str = "k8s.io";

/// 各个镜像仓库怎么连，一个仓库一个目录。
const REGISTRIES: &str = "/etc/containerd/certs.d";

const CONFIG: &str = r#"version = 3
root = "/var/lib/containerd"
state = "/run/containerd"
"#;

/// 只开着 docker 时不要给 Kubernetes 用的部分：它给每个镜像都另记一个名字，`docker images` 里会多出来。
const WITHOUT_KUBERNETES: &str = r#"
disabled_plugins = [
    "io.containerd.grpc.v1.cri",
    "io.containerd.cri.v1.images",
    "io.containerd.cri.v1.runtime",
    "io.containerd.podsandbox.controller.v1.podsandbox",
]
"#;

/// k3s 把容器网络的程序和配置放在它自己的目录里。
const WITH_KUBERNETES: &str = r#"
[plugins."io.containerd.cri.v1.images".registry]
config_path = "/etc/containerd/certs.d"

[plugins."io.containerd.cri.v1.images".pinned_images]
sandbox = "docker.io/rancher/mirrored-pause:3.10.2"

[plugins."io.containerd.cri.v1.runtime".cni]
bin_dirs = ["/var/lib/rancher/k3s/data/cni"]
conf_dir = "/var/lib/rancher/k3s/agent/etc/cni/net.d"

[plugins."io.containerd.transfer.v1.local"]
config_path = "/etc/containerd/certs.d"
max_concurrent_unpacks = 4
"#;

/// 起 containerd，一直守着。`docker` 是 `daemon.json` 的内容；`kubernetes` 时连同给 k3s 用的部分。已经起着的重新起，
/// 在跑的容器不受影响。
pub fn keep(guest: &Arc<Guest>, docker: &Value, kubernetes: bool) -> io::Result<()> {
    guest.containerd.stop();
    fs::create_dir_all(REGISTRIES)?;
    let more = if kubernetes { WITH_KUBERNETES } else { WITHOUT_KUBERNETES };
    fs::write("/etc/containerd/config.toml", format!("{CONFIG}{more}"))?;
    for (name, hosts) in registries(docker) {
        let dir = Path::new(REGISTRIES).join(name);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("hosts.toml"), hosts)?;
    }
    let proxies: Vec<_> = [("HTTP_PROXY", "http-proxy"), ("HTTPS_PROXY", "https-proxy"), ("NO_PROXY", "no-proxy")]
        .into_iter()
        .filter_map(|(variable, key)| Some((variable, docker["proxies"][key].as_str()?.to_owned())))
        .collect();
    guest.containerd.keep(guest, move || {
        let mut command = Command::new("containerd");
        command.envs(proxies.iter().map(|(variable, value)| (variable, value)));
        command
    });
    Ok(())
}

/// 仓库的名字，和它的 `hosts.toml`：docker.io 的镜像站，以及不用加密也肯连的。
fn registries(docker: &Value) -> Vec<(String, String)> {
    let list = |key: &str| docker[key].as_array().into_iter().flatten().filter_map(Value::as_str);
    let host = |url: &str, more: &str| format!("[host.{url:?}]\ncapabilities = [\"pull\", \"resolve\"]\n{more}");
    let mirrors: String = list("registry-mirrors").map(|url| host(url, "")).collect();
    let mut found = Vec::new();
    if !mirrors.is_empty() {
        found.push(("docker.io".into(), format!("server = \"https://registry-1.docker.io\"\n{mirrors}")));
    }
    // 带斜杠的是一段地址，写不成仓库的名字。
    for name in list("insecure-registries").filter(|name| !name.contains('/')) {
        let hosts = host(&format!("https://{name}"), "skip_verify = true\n") + &host(&format!("http://{name}"), "");
        found.push((name.to_owned(), format!("server = \"http://{name}\"\n{hosts}")));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registries_follow_the_settings_of_docker() {
        assert_eq!(registries(&serde_json::json!({})), []);
        let docker = serde_json::json!({
            "registry-mirrors": ["https://mirror.example"],
            "insecure-registries": ["10.0.0.0/8", "nas:5000"],
        });
        let found = registries(&docker);
        assert_eq!(found.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["docker.io", "nas:5000"]);
        assert!(found[0].1.contains("[host.\"https://mirror.example\"]"), "{}", found[0].1);
        assert!(found[1].1.contains("[host.\"http://nas:5000\"]"), "{}", found[1].1);
    }
}
