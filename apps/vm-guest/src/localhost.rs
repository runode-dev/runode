//! 在 WSL 里替 Kubernetes 的端口补上监听：WSL 只把有程序在听的端口开到 Windows 上，Kubernetes 的靠内核转、没有程序在听。
//! docker 自己听着它开的端口，不用补。

use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    io,
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{Mutex, PoisonError},
    thread,
    time::Duration,
};

use runode_linux_vm::{
    splice,
    wire::{Published, Transport},
};

use crate::{log::say, machine};

#[derive(Default)]
pub struct Localhost(Mutex<BTreeMap<u16, TcpListener>>);

impl Localhost {
    /// 换成听着 `ports` 里的 TCP 端口，已经听着的不动；别的程序占着的跳过。
    pub fn open(&self, ports: &BTreeSet<Published>) {
        let mut open = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let wanted: BTreeSet<_> = ports.iter().filter(|it| it.transport == Transport::Tcp).map(|it| it.port).collect();
        open.retain(|port, listener| {
            let kept = wanted.contains(port);
            if !kept {
                machine::stop_listening(listener);
            }
            kept
        });
        for port in wanted {
            if let Entry::Vacant(entry) = open.entry(port) {
                match listen(port) {
                    Ok(listener) => {
                        entry.insert(listener);
                    }
                    Err(err) if err.kind() == io::ErrorKind::AddrInUse => {}
                    Err(err) => say(format_args!("cannot open port {port}: {err}")),
                }
            }
        }
    }
}

fn listen(port: u16) -> io::Result<TcpListener> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let accepting = listener.try_clone()?;
    thread::spawn(move || {
        loop {
            match accepting.accept() {
                Ok((stream, _)) => drop(thread::spawn(move || relay(stream, port))),
                // `stop_listening` 过了。
                Err(err) if err.kind() == io::ErrorKind::InvalidInput => break,
                // 一时开不了更多文件时等别的连接结束。
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    });
    Ok(listener)
}

/// 转到网卡地址的同一个端口上，内核再从那里转给服务；转到 localhost 会又绕回这里。
fn relay(stream: TcpStream, port: u16) -> io::Result<()> {
    let address = machine::address_of(c"eth0").ok_or(io::ErrorKind::NetworkUnreachable)?;
    let target = TcpStream::connect_timeout(&(address, port).into(), Duration::from_secs(5))?;
    stream.set_nodelay(true)?;
    target.set_nodelay(true)?;
    splice(stream, target);
    Ok(())
}
