//! dockerd：起它，跟着它的事件知道有哪些容器在跑、开了哪些端口。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufRead},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::Path,
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::wire::{Published, Report, Site, Transport};
use serde_json::Value;

use crate::{boot::wait_for_network, connection::Guest, containerd, http};

pub const SOCKET: &str = "/run/docker.sock";

/// 一个容器的域名最长多少字节：接上 `DOMAIN` 以后不超过 DNS 的上限。
const SITE_LIMIT: usize = 200;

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
        "/events?filters=%7B%22type%22%3A%5B%22container%22%2C%22network%22%5D%2C%22event%22%3A%5B%22start%22%2C\
         %22die%22%2C%22rename%22%2C%22connect%22%2C%22disconnect%22%5D%7D",
    )?;
    guest.report(&Report::Docker);
    list(guest)?;
    for event in events.lines() {
        let event: Value = serde_json::from_str(&event?)?;
        // 网络的事件报得比 `/containers/json` 里的地址改得早；单问这个容器要等它改完才有回话。
        if event["Type"] == "network"
            && let Some(container) = event["Actor"]["Attributes"]["container"].as_str()
        {
            // 容器这时已经删掉了的，下面列出来就没有它。
            let _ = inspect(container);
        }
        list(guest)?;
    }
    Ok(())
}

fn list(guest: &Guest) -> io::Result<()> {
    let containers: Vec<Value> = serde_json::from_reader(http::get(SOCKET, "/containers/json")?)?;
    guest.update(|running| {
        running.containers = containers.len().try_into().unwrap_or(u32::MAX);
        running.docker_ports = containers.iter().flat_map(published).collect();
        running.sites = sites(&containers);
    });
    Ok(())
}

fn inspect(container: &str) -> io::Result<Value> {
    Ok(serde_json::from_reader(http::get(SOCKET, &format!("/containers/{container}/json"))?)?)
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

/// 各个容器的域名，按名字排好。重名的归先创建的，容器自己的名字又排在 compose 的短名字前面。
fn sites(containers: &[Value]) -> Vec<Site> {
    let mut containers: Vec<_> = containers.iter().collect();
    containers.sort_by_key(|it| (it["Created"].as_i64(), it["Id"].as_str()));
    let mut sites = BTreeMap::new();
    for name_of in [own_name, compose_name] {
        for &container in &containers {
            if let Some(name) = name_of(container)
                && let Some(id) = container["Id"].as_str()
                && let Some(address) = address(container)
            {
                sites.entry(name.clone()).or_insert_with(|| Site { name, container: id.to_owned(), address });
            }
        }
    }
    sites.into_values().collect()
}

fn own_name(container: &Value) -> Option<String> {
    // 用 `--link` 连着它的容器给它起的别名也在里面，写成 `/那个容器/别名`。
    let mut names = container["Names"].as_array()?.iter().filter_map(|name| name.as_str()?.strip_prefix('/'));
    site_name(names.find(|name| !name.contains('/'))?)
}

/// compose 起的容器的短名字：`<服务>.<项目>`。`docker compose run` 临时起的没有，服务的短名字不能让它占了。
fn compose_name(container: &Value) -> Option<String> {
    let label = |name: &str| container["Labels"][format!("com.docker.compose.{name}")].as_str();
    if label("oneoff") == Some("True") {
        return None;
    }
    site_name(&format!("{}.{}", label("service")?, label("project")?))
}

/// 换成能当域名的写法；换不成的为空。
fn site_name(name: &str) -> Option<String> {
    let name = name.to_ascii_lowercase().replace('_', "-");
    let parts: Vec<_> = name.split('.').map(|part| part.trim_matches('-')).collect();
    let fits = |part: &&str| {
        (1..=63).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    let name = parts.join(".");
    (parts.iter().all(fits) && name.len() <= SITE_LIMIT).then_some(name)
}

/// 容器在它的网络里的 IPv4 地址；用主机的网络或者没有网络的为空。
fn address(container: &Value) -> Option<Ipv4Addr> {
    let networks = container["NetworkSettings"]["Networks"].as_object()?;
    networks.values().find_map(|network| network["IPAddress"].as_str()?.parse().ok())
}

/// 一个容器的网页开在哪个端口上；它没在听端口时为空。
pub fn web_port(container: &str, address: Ipv4Addr) -> io::Result<Option<u16>> {
    let container = inspect(container)?;
    let pid = &container["State"]["Pid"];
    // 关掉了 IPv6 的没有 `tcp6`。
    let sockets =
        ["tcp", "tcp6"].map(|table| fs::read_to_string(format!("/proc/{pid}/net/{table}")).unwrap_or_default());
    Ok(pick_port(&listening(&sockets.concat(), address), &exposed(&container)))
}

/// 镜像和 `docker run --expose` 声明的 TCP 端口。
fn exposed(container: &Value) -> BTreeSet<u16> {
    let ports = container["Config"]["ExposedPorts"].as_object();
    ports
        .into_iter()
        .flat_map(|ports| ports.keys())
        .filter_map(|port| port.strip_suffix("/tcp")?.parse().ok())
        .collect()
}

/// `/proc/<pid>/net/tcp` 和 `tcp6` 里，连 `address` 连得到的、在听的端口。
fn listening(sockets: &str, address: Ipv4Addr) -> BTreeSet<u16> {
    let ports = sockets.lines().filter_map(|line| {
        let mut fields = line.split_whitespace().skip(1);
        let (local, _remote, state) = (fields.next()?, fields.next()?, fields.next()?);
        let (ip, port) = local.split_once(':')?;
        let ip = socket_address(ip)?;
        (state == "0A" && (ip.is_unspecified() || ip == address)).then(|| u16::from_str_radix(port, 16).ok())?
    });
    ports.collect()
}

/// 内核把地址按四个字节一组、每组当成本机字节序的整数写成十六进制。
fn socket_address(hex: &str) -> Option<IpAddr> {
    let word = |at: usize| Some(u32::from_str_radix(hex.get(at..at + 8)?, 16).ok()?.to_ne_bytes());
    if hex.len() == 8 {
        return Some(Ipv4Addr::from(word(0)?).into());
    }
    let words = [word(0)?, word(8)?, word(16)?, word(24)?];
    let bytes: [u8; 16] = words.concat().try_into().ok()?;
    Some(Ipv6Addr::from(bytes).to_canonical())
}

/// 先选 80，再选声明过的里面最小的，再选最小的；443 上多半是 TLS，没有别的才选它。
fn pick_port(listening: &BTreeSet<u16>, exposed: &BTreeSet<u16>) -> Option<u16> {
    listening.iter().copied().min_by_key(|port| (*port == 443, *port != 80, !exposed.contains(port), *port))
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
    fn names_that_can_be_domains() {
        let fits = |name| site_name(name).unwrap();
        assert_eq!(fits("My_App"), "my-app");
        assert_eq!(fits("_web-.shop_"), "web.shop");
        let long = "a".repeat(63);
        assert_eq!(fits(&long), long);
        for name in ["", "-", "web.", ".shop", "a..b", "web._", "网页", "a b", "a/b", &"a".repeat(64)] {
            assert_eq!(site_name(name), None, "{name}");
        }
        let limit = [&long[..], &long, &long, &long[..8]].join(".");
        assert_eq!(limit.len(), SITE_LIMIT);
        assert_eq!(fits(&limit), limit);
        assert_eq!(site_name(&format!("{limit}a")), None);
    }

    fn container(id: &str, created: u64, name: &str, compose: Option<(&str, &str)>, address: &str) -> Value {
        let mut labels = serde_json::Map::new();
        if let Some((service, project)) = compose {
            labels.insert("com.docker.compose.service".into(), service.into());
            labels.insert("com.docker.compose.project".into(), project.into());
        }
        serde_json::json!({
            "Id": id, "Created": created, "Names": [format!("/{name}")], "Labels": labels,
            "NetworkSettings": { "Networks": { "net": { "IPAddress": address } } },
        })
    }

    fn named(containers: &[Value]) -> Vec<(String, String)> {
        sites(containers).into_iter().map(|site| (site.name, site.container)).collect()
    }

    #[test]
    fn a_container_of_compose_run_leaves_the_short_name_to_the_service() {
        let mut once = container("1", 1, "shop-web-run-1", Some(("web", "shop")), "172.18.0.2");
        once["Labels"]["com.docker.compose.oneoff"] = "True".into();
        let service = container("2", 2, "shop-web-1", Some(("web", "shop")), "172.18.0.3");
        let names = [("shop-web-1", "2"), ("shop-web-run-1", "1"), ("web.shop", "2")];
        assert_eq!(named(&[once, service]), names.map(|(name, id)| (name.to_owned(), id.to_owned())));
    }

    /// compose 的容器多一个短名字；没有地址的不报；结果按名字排。
    #[test]
    fn each_container_has_its_names() {
        let containers = [
            container("1", 1, "shop-web-1", Some(("web", "shop")), "172.18.0.2"),
            container("2", 2, "Data_Base", None, "172.17.0.2"),
            container("3", 3, "on-the-host", None, ""),
        ];
        let site = |name: &str, container: &str, address: &str| Site {
            name: name.to_owned(),
            container: container.to_owned(),
            address: address.parse().unwrap(),
        };
        assert_eq!(
            sites(&containers),
            [
                site("data-base", "2", "172.17.0.2"),
                site("shop-web-1", "1", "172.18.0.2"),
                site("web.shop", "1", "172.18.0.2"),
            ]
        );
    }

    /// 别的容器给它起的别名不算它的名字，没有地址的网络跳过。
    #[test]
    fn aliases_and_empty_networks_are_skipped() {
        let container: Value = serde_json::from_str(
            r#"{"Id":"1","Created":1,"Names":["/app/db","/db"],"Labels":{},"NetworkSettings":{"Networks":{
                "a":{"IPAddress":""},"b":{"IPAddress":"172.19.0.2"},"c":{"IPAddress":"172.20.0.2"}}}}"#,
        )
        .unwrap();
        let site = Site { name: "db".to_owned(), container: "1".to_owned(), address: Ipv4Addr::new(172, 19, 0, 2) };
        assert_eq!(sites(&[container]), [site]);
    }

    #[test]
    fn the_same_name_goes_to_the_oldest_and_to_own_names_first() {
        let pair = |name: &str, id: &str| (name.to_owned(), id.to_owned());
        let address = "172.17.0.2";
        let containers = [
            container("c", 5, "my_app", None, address),
            container("b", 3, "My-App", None, address),
            container("a", 3, "my-app", None, address),
        ];
        assert_eq!(named(&containers), [pair("my-app", "a")]);
        let containers = [
            container("1", 1, "shop-web-1", Some(("web", "shop")), address),
            container("2", 2, "shop-web-2", Some(("web", "shop")), address),
            container("3", 3, "web.shop", None, address),
        ];
        assert_eq!(named(&containers), [pair("shop-web-1", "1"), pair("shop-web-2", "2"), pair("web.shop", "3")]);
        assert_eq!(named(&containers[..2]), [pair("shop-web-1", "1"), pair("shop-web-2", "2"), pair("web.shop", "1")]);
    }

    /// 只要在听的，并且从容器外面用这个地址连得到。
    #[test]
    fn ports_that_answer_at_the_address() {
        let sockets = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1 1 0 100 0 0 10 0
   1: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 2 1 0 100 0 0 10 0
   2: 0B00007F:A3F1 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 3 1 0 100 0 0 10 0
   3: 020011AC:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 4 1 0 100 0 0 10 0
   4: 020011AC:C350 010011AC:01BB 01 00000000:00000000 00:00000000 00000000     0        0 5 1 0 100 0 0 10 0
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when
   0: 00000000000000000000000000000000:01BB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000
   1: 00000000000000000000000001000000:2328 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000
   2: 0000000000000000FFFF0000020011AC:0FA0 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000
   3: 0000000000000000FFFF00000100007F:0FA1 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000
";
        assert_eq!(listening(sockets, Ipv4Addr::new(172, 17, 0, 2)), BTreeSet::from([80, 443, 3000, 4000]));
        assert_eq!(listening("", Ipv4Addr::new(172, 17, 0, 2)), BTreeSet::new());
    }

    #[test]
    fn the_port_most_likely_to_be_a_page() {
        let pick = |listening: &[u16], exposed: &[u16]| {
            pick_port(&listening.iter().copied().collect(), &exposed.iter().copied().collect())
        };
        assert_eq!(pick(&[22, 80, 3000], &[3000]), Some(80));
        assert_eq!(pick(&[22, 443, 3000, 8080], &[443, 3000, 8080, 9000]), Some(3000));
        assert_eq!(pick(&[443, 5000, 8000], &[443]), Some(5000));
        assert_eq!(pick(&[443], &[80]), Some(443));
        assert_eq!(pick(&[], &[80]), None);
    }

    #[test]
    fn exposed_tcp_ports() {
        let container =
            serde_json::json!({ "Config": { "ExposedPorts": { "80/tcp": {}, "443/udp": {}, "8080/tcp": {} } } });
        assert_eq!(exposed(&container), BTreeSet::from([80, 8080]));
        assert_eq!(exposed(&serde_json::json!({ "Config": {} })), BTreeSet::new());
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
