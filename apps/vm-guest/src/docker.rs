//! dockerd：起它，跟着它的事件知道有哪些容器在跑、开了哪些端口。

use std::{
    collections::BTreeSet,
    fs,
    io::{self, BufRead},
    path::Path,
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::wire::{Published, Report, Transport};
use serde_json::Value;

use crate::{boot::wait_for_network, connection::Guest, containerd, http};

pub const SOCKET: &str = "/run/docker.sock";

/// 起 dockerd，一直守着；能连了就开始跟着看。
pub fn keep(guest: &Arc<Guest>, daemon_json: &str) -> io::Result<()> {
    let settings = settings(daemon_json);
    fs::create_dir_all("/etc/docker")?;
    // 写坏了的原样交给 dockerd，让它说哪里不对。
    fs::write("/etc/docker/daemon.json", settings.map_or_else(|| daemon_json.to_owned(), |it| it.to_string()))?;
    // `docker run --add-host 名字:host-gateway` 说的是外面的电脑，dockerd 自己会当成这台小 Linux。WSL 的网关不一定是外面
    // 的电脑，随 dockerd。用户自己定了的，命令行上再写它不肯起。
    let names_gateway = !guest.in_wsl() && !daemon_json.contains("host-gateway-ip");
    guest.docker.keep(guest, move || {
        // 找不到 containerd 它隔很久才再找，等有了再起。
        let start = Instant::now();
        while !Path::new(containerd::SOCKET).exists() && start.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(5));
        }
        // 容器的 DNS 照这时的 `/etc/resolv.conf` 定，接上网才有。
        let gateway = wait_for_network(Duration::from_secs(5));
        let mut command = Command::new("dockerd");
        command.args(["-H", &format!("unix://{SOCKET}")]);
        if let Some(gateway) = gateway.filter(|_| names_gateway) {
            command.args(["--host-gateway-ip", &gateway.to_string()]);
        }
        command
    });
    let guest = Arc::clone(guest);
    thread::spawn(move || follow(&guest));
    Ok(())
}

/// 用户的 `daemon.json` 加上这里要的，用户写了的听用户的。不是一个 JSON 对象时为空。
pub fn settings(daemon_json: &str) -> Option<Value> {
    let text = if daemon_json.trim().is_empty() { "{}" } else { daemon_json };
    let mut settings: Value = serde_json::from_str(text).ok()?;
    let ours = [
        ("containerd", containerd::SOCKET.into()),
        ("containerd-namespace", containerd::NAMESPACE.into()),
        // 端口全靠内核转，不给每个端口各起一个进程。
        ("userland-proxy", false.into()),
    ];
    for (name, value) in ours {
        settings.as_object_mut()?.entry(name).or_insert(value);
    }
    Some(settings)
}

/// 跟着看，直到不要它了。
fn follow(guest: &Guest) {
    while guest.docker.wanted() {
        // 刚起来时还没有 socket；它退出时事件也断，都是过一会儿再连。
        if follow_once(guest).is_err() {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn follow_once(guest: &Guest) -> io::Result<()> {
    // 先跟上事件再列，中间起停的才不会漏。
    let events = http::get(
        SOCKET,
        "/events?filters=%7B%22type%22%3A%5B%22container%22%5D%2C%22event%22%3A%5B%22start%22%2C%22die%22%5D%7D",
    )?;
    guest.report(&Report::Docker);
    list(guest)?;
    for event in events.lines() {
        event?;
        list(guest)?;
    }
    Ok(())
}

fn list(guest: &Guest) -> io::Result<()> {
    let containers: Vec<Value> = serde_json::from_reader(http::get(SOCKET, "/containers/json")?)?;
    guest.update(|running| {
        running.containers = containers.len().try_into().unwrap_or(u32::MAX);
        running.docker_ports = containers.iter().flat_map(published).collect();
    });
    Ok(())
}

/// 一个容器开到外面的端口。
fn published(container: &Value) -> Vec<Published> {
    let ports = container["Ports"].as_array().map_or(&[][..], Vec::as_slice);
    let ports = ports.iter().filter_map(|port| {
        let transport = match port["Type"].as_str()? {
            "tcp" => Transport::Tcp,
            "udp" => Transport::Udp,
            _ => return None,
        };
        let address = port["IP"].as_str().and_then(|address| address.parse::<std::net::IpAddr>().ok());
        Some(Published {
            port: port["PublicPort"].as_u64()?.try_into().ok()?,
            transport,
            address: address.filter(|address| !address.is_unspecified()),
        })
    });
    // 没写地址的 docker 列两遍，IPv4 和 IPv6 各一遍。
    ports.collect::<BTreeSet<_>>().into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 没写地址的两行（IPv4 和 IPv6）算一个；没开到外面的不要；只开在本机的带着地址。
    #[test]
    fn ports_opened_to_the_outside() {
        let container: Value = serde_json::from_str(
            r#"{"Ports":[
                {"IP":"0.0.0.0","PrivatePort":80,"PublicPort":8080,"Type":"tcp"},
                {"IP":"::","PrivatePort":80,"PublicPort":8080,"Type":"tcp"},
                {"IP":"127.0.0.1","PrivatePort":53,"PublicPort":5353,"Type":"udp"},
                {"PrivatePort":443,"Type":"tcp"}
            ]}"#,
        )
        .unwrap();
        let (tcp, udp) = (Transport::Tcp, Transport::Udp);
        assert_eq!(
            published(&container),
            [
                Published { port: 5353, transport: udp, address: Some("127.0.0.1".parse().unwrap()) },
                Published { port: 8080, transport: tcp, address: None },
            ]
        );
        assert_eq!(published(&serde_json::json!({ "Ports": null })), []);
    }

    #[test]
    fn the_settings_of_the_user_win() {
        let own = settings("").unwrap();
        assert_eq!(own["containerd-namespace"], "k8s.io");
        let theirs = settings(r#"{"userland-proxy": true, "debug": true}"#).unwrap();
        assert_eq!((&theirs["userland-proxy"], &theirs["debug"]), (&true.into(), &true.into()));
        assert_eq!(settings("{oops"), None);
        assert_eq!(settings("[]"), None);
    }
}
