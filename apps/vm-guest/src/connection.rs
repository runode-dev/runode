//! 外面来的连接：管着整台机器的那一条，以及要接到 dockerd 和各个端口上的。

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufReader},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use runode_linux_vm::{
    splice,
    wire::{
        self, DATAGRAM_LIMIT, Open, Order, Published, Report, Running, read_datagram, read_line, read_open,
        write_datagram, write_line,
    },
};
use serde_json::Value;

use crate::{boot, containerd, docker, kubernetes, log::say, machine, service::Service};

/// 整台机器的状态，各条连接和守着服务的线程共用。
pub struct Guest {
    pub containerd: Arc<Service>,
    pub docker: Arc<Service>,
    pub kubernetes: Arc<Service>,
    /// 管着整台机器的那条连接，往上写 `Report`。
    control: Mutex<Option<UnixStream>>,
    running: Mutex<(RunningNow, Running)>,
}

/// 在跑什么，端口按从哪里来的分开记。
#[derive(Default)]
pub struct RunningNow {
    pub containers: u32,
    /// 用户的各个 Pod（`kube-system` 里的不算）有几个容器，按 Pod 的 uid。
    pub pods: BTreeMap<String, u32>,
    pub docker_ports: BTreeSet<Published>,
    pub kubernetes_ports: BTreeSet<Published>,
}

impl Guest {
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

    /// 改在跑什么，和上次说的不一样才告诉外面。
    pub fn update(&self, change: impl FnOnce(&mut RunningNow)) {
        let mut running = lock(&self.running);
        let (now, told) = &mut *running;
        change(now);
        let ports = now.docker_ports.union(&now.kubernetes_ports).copied().collect();
        let fresh = Running { containers: now.containers + now.pods.values().sum::<u32>(), ports };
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
    let guest = Arc::new(Guest {
        containerd: Arc::new(Service::new(wire::Service::Containerd)),
        docker: Arc::new(Service::new(wire::Service::Docker)),
        kubernetes: Arc::new(Service::new(wire::Service::Kubernetes)),
        control: Mutex::default(),
        running: Mutex::default(),
    });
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
            let result = control(guest, stream);
            say(format_args!("shutting down: {result:?}"));
            guest.kubernetes.stop();
            kubernetes::end_pods(guest);
            guest.docker.stop();
            guest.containerd.stop();
            machine::power_off()
        }
        Open::Docker => {
            let docker = UnixStream::connect(docker::SOCKET)?;
            splice(stream, docker);
            Ok(())
        }
        Open::Tcp(port) => {
            let target = connect(port)?;
            target.set_nodelay(true)?;
            splice(stream, target);
            Ok(())
        }
        Open::Udp(port) => datagrams(&stream, port),
    }
}

/// 听外面的吩咐，直到要关机或者对面没了。
fn control(guest: &Arc<Guest>, stream: UnixStream) -> io::Result<()> {
    *lock(&guest.control) = Some(stream.try_clone()?);
    guest.report(&Report::Hello { version: wire::VERSION });
    let mut orders = BufReader::new(stream);
    let mut docker_settings = Value::Null;
    while let Some(order) = read_line(&mut orders)? {
        match order {
            Order::Start(start) => {
                boot::follow(&start);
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
