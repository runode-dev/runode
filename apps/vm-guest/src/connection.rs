//! 外面来的连接：管着整台机器的那一条，以及要接到 dockerd 和各个端口上的。

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use runode_linux_vm::{
    Duplex, splice,
    wire::{
        self, DATAGRAM_LIMIT, Door, Open, Order, Published, Report, Running, Site, read_datagram, read_line, read_open,
        write_datagram, write_line,
    },
};
use serde_json::Value;

use crate::{boot, containerd, docker, kubernetes, localhost::Localhost, log::say, machine, service::Service, wsl};

/// 整台机器的状态，各条连接和守着服务的线程共用。
pub struct Guest {
    pub containerd: Arc<Service>,
    pub docker: Arc<Service>,
    pub kubernetes: Arc<Service>,
    /// 管着整台机器的那条连接，往上写 `Report`。
    control: Mutex<Option<Box<dyn Write + Send>>>,
    running: Mutex<(RunningNow, Running)>,
    /// 在 WSL 里跑时，Kubernetes 的端口在 localhost 上补的监听。
    localhost: Option<Localhost>,
}

/// 在跑什么，端口按从哪里来的分开记。
#[derive(Default)]
pub struct RunningNow {
    pub containers: u32,
    /// 用户的各个 Pod（`kube-system` 里的不算）有几个容器，按 Pod 的 uid。
    pub pods: BTreeMap<String, u32>,
    pub docker_ports: BTreeSet<Published>,
    pub kubernetes_ports: BTreeSet<Published>,
    /// 容器的本地域名，按名字排好。
    pub sites: Vec<Site>,
}

impl Guest {
    /// `localhost` 只在 WSL 里跑时有。
    pub fn new(localhost: Option<Localhost>) -> Arc<Self> {
        Arc::new(Self {
            containerd: Arc::new(Service::new(wire::Service::Containerd)),
            docker: Arc::new(Service::new(wire::Service::Docker)),
            kubernetes: Arc::new(Service::new(wire::Service::Kubernetes)),
            control: Mutex::default(),
            running: Mutex::default(),
            localhost,
        })
    }

    pub fn in_wsl(&self) -> bool {
        self.localhost.is_some()
    }

    pub fn report(&self, report: &Report) {
        if let Some(control) = &mut *lock(&self.control)
            && let Err(err) = write_line(control, report)
        {
            say(format_args!("cannot report: {err}"));
        }
    }

    /// 用户的 Pod 的 uid。
    pub fn pods(&self) -> Vec<String> {
        lock(&self.running).0.pods.keys().cloned().collect()
    }

    /// 本地域名指着的容器里，地址是 `address` 的那个的 id。
    fn container_at(&self, address: Ipv4Addr) -> Option<String> {
        lock(&self.running).0.sites.iter().find(|site| site.address == address).map(|site| site.container.clone())
    }

    /// 改在跑什么，和上次说的不一样才告诉外面。
    pub fn update(&self, change: impl FnOnce(&mut RunningNow)) {
        let mut running = lock(&self.running);
        let (now, told) = &mut *running;
        change(now);
        if let Some(localhost) = &self.localhost {
            localhost.open(&now.kubernetes_ports);
        }
        let ports = now.docker_ports.union(&now.kubernetes_ports).copied().collect();
        let containers = now.containers + now.pods.values().sum::<u32>();
        let fresh = Running { containers, ports, sites: now.sites.clone() };
        if *told != fresh {
            told.clone_from(&fresh);
            // 拿着锁说：两处同时改时，后改的要后说。
            self.report(&Report::Running(fresh));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 一直收连接，每条开一个线程。
pub fn serve_all() -> io::Result<()> {
    let guest = Guest::new(None);
    let listener = machine::Listener::bind(wire::PORT)?;
    loop {
        let stream = match listener.accept() {
            Ok(stream) => stream,
            Err(err) => {
                // 一时开不了更多文件时等别的连接结束。
                say(format_args!("cannot accept a connection: {err}"));
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let guest = Arc::clone(&guest);
        thread::spawn(move || {
            // 对面关得早是常事，不记。
            let _ = serve(&guest, stream);
        });
    }
}

fn serve(guest: &Arc<Guest>, stream: UnixStream) -> io::Result<()> {
    match read_open(&stream)? {
        Open::Control => {
            control(guest, stream.try_clone()?, stream, None);
            machine::power_off()
        }
        Open::Udp(port) => datagrams(&stream, port),
        open => relay(guest, open, stream),
    }
}

/// 把一条连接接到 dockerd、一个 TCP 端口或者一个容器的网页上，两边都完了才返回。
pub fn relay(guest: &Guest, open: Open, stream: impl Duplex) -> io::Result<()> {
    match open {
        Open::Docker => splice(stream, UnixStream::connect(docker::SOCKET)?),
        Open::Tcp(port) => {
            let target = connect(port)?;
            target.set_nodelay(true)?;
            splice(stream, target);
        }
        Open::Container(address) => {
            let container = guest.container_at(address).ok_or(io::ErrorKind::AddrNotAvailable)?;
            let port = docker::web_port(&container, address)?.ok_or(io::ErrorKind::ConnectionRefused)?;
            let target = TcpStream::connect_timeout(&(address, port).into(), Duration::from_secs(5))?;
            target.set_nodelay(true)?;
            splice(stream, target);
        }
        Open::Control | Open::Udp(_) => return Err(io::ErrorKind::Unsupported.into()),
    }
    Ok(())
}

/// 听外面的吩咐，直到要关机或者对面没了，再把都在跑的停好。
pub fn control(guest: &Arc<Guest>, orders: impl Read, reports: impl Write + Send + 'static, door: Option<Door>) {
    *lock(&guest.control) = Some(Box::new(reports));
    guest.report(&Report::Hello { version: wire::VERSION, door });
    let result = follow(guest, orders);
    say(format_args!("shutting down: {result:?}"));
    guest.kubernetes.stop();
    kubernetes::end_pods(guest);
    guest.docker.stop();
    guest.containerd.stop();
}

fn follow(guest: &Arc<Guest>, orders: impl Read) -> io::Result<()> {
    let mut orders = BufReader::new(orders);
    let mut docker_settings = Value::Null;
    while let Some(order) = read_line(&mut orders)? {
        match order {
            Order::Start(start) => {
                if guest.in_wsl() {
                    wsl::follow(&start)?;
                } else {
                    boot::follow(&start);
                }
                docker_settings = docker::settings(&start.daemon_json).unwrap_or_default();
                containerd::keep(guest, &docker_settings, start.kubernetes)?;
                docker::keep(guest, &start.daemon_json)?;
                if start.kubernetes {
                    kubernetes::keep(guest);
                }
            }
            Order::Kubernetes(true) => {
                containerd::keep(guest, &docker_settings, true)?;
                kubernetes::keep(guest);
            }
            Order::Kubernetes(false) => {
                kubernetes::stop(guest);
                containerd::keep(guest, &docker_settings, false)?;
            }
            // WSL 自己对时，钟也是所有发行版共用的。
            Order::Clock(_) if guest.in_wsl() => {}
            Order::Clock(ms) => machine::set_clock(ms)?,
            Order::Shutdown => break,
        }
    }
    Ok(())
}

/// 这台机器上能连到服务的地址：先本机，Kubernetes 的端口有的只在网卡的地址上有。
fn addresses(port: u16) -> impl Iterator<Item = SocketAddr> {
    let own = machine::address_of(c"eth0");
    [Some(Ipv4Addr::LOCALHOST), own].into_iter().flatten().map(move |address| (IpAddr::V4(address), port).into())
}

fn connect(port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::from(io::ErrorKind::ConnectionRefused);
    for address in addresses(port) {
        match TcpStream::connect_timeout(&address, Duration::from_secs(5)) {
            Ok(stream) => return Ok(stream),
            Err(err) => last = err,
        }
    }
    Err(last)
}

/// 外面的一个 UDP 来源对应一条连接，在这里也占一个自己的端口，回包才找得到它。
fn datagrams(stream: &UnixStream, port: u16) -> io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect((Ipv4Addr::LOCALHOST, port))?;
    let (replies, back) = (socket.try_clone()?, stream.try_clone()?);
    // 外面那头走了，收回包的线程要跟着结束，所以收一会儿就看一眼。
    replies.set_read_timeout(Some(Duration::from_secs(5)))?;
    let open = Arc::new(());
    let watched = Arc::downgrade(&open);
    thread::spawn(move || {
        let mut buffer = vec![0; DATAGRAM_LIMIT];
        while watched.strong_count() > 0 {
            match replies.recv(&mut buffer) {
                Ok(len) if write_datagram(&back, &buffer[..len]).is_ok() => {}
                // 还没有人在听那个端口时报拒绝，等一下可能就有了。
                Err(err) if err.kind() != io::ErrorKind::BrokenPipe => {}
                _ => break,
            }
        }
    });
    let mut buffer = vec![0; DATAGRAM_LIMIT];
    while let Some(len) = read_datagram(stream, &mut buffer)? {
        let _ = socket.send(&buffer[..len]);
    }
    drop(open);
    Ok(())
}
