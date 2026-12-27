//! 在 WSL 的发行版里跑：吩咐从标准输入来，报告写到标准输出，别的连接从 localhost 上的一扇门进来。

use std::{
    fs,
    io::{self, stdin, stdout},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::fs::symlink,
    path::Path,
    process::exit,
    sync::Arc,
    thread,
    time::Duration,
};

use runode_linux_vm::{
    Framed,
    wire::{Door, Start, let_in},
};

use crate::{
    boot,
    connection::{Guest, control, relay},
    kubernetes,
    localhost::Localhost,
    log::say,
};

/// `/proc/sys` 下至少要这么大的几项。内核是所有发行版共用的，只调大，也只动少了就跑不起来的。
const AT_LEAST: [(&str, u64); 5] = [
    ("net/ipv4/ip_forward", 1),
    ("net/bridge/bridge-nf-call-iptables", 1),
    ("vm/max_map_count", 262_144),
    ("fs/inotify/max_user_instances", 8192),
    ("fs/inotify/max_user_watches", 1_048_576),
];

/// 敲门的最多这么久说出口令。
const KNOCK_LIMIT: Duration = Duration::from_secs(10);

/// 一直跑到外面要它停，或者标准输入断了。
pub fn run() -> ! {
    if let Err(err) = serve() {
        say(format_args!("cannot start: {err}"));
        exit(1);
    }
    exit(0)
}

fn serve() -> io::Result<()> {
    if !Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
        return Err(io::Error::other("WSL does not use cgroup v2; run `wsl --update` in a terminal"));
    }
    // SAFETY: 这时进程里只有一个线程。
    unsafe { boot::set_environment()? };
    for dir in ["/run/tmp", boot::LOGS] {
        fs::create_dir_all(dir)?;
    }
    // 有的内核把这几样编在里面，没有模块可载；真缺了的，要用它的服务会说。
    let _ = boot::call("modprobe", [&["-a"], &boot::FEATURES[..]].concat());
    for (name, least) in AT_LEAST {
        if let Err(err) = raise(&Path::new("/proc/sys").join(name), least) {
            say(format_args!("cannot set {name}: {err}"));
        }
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let key = fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim().to_owned();
    let door = Door { port: listener.local_addr()?.port(), key: key.clone() };
    let guest = Guest::new(Some(Localhost::default()));
    let entered = Arc::clone(&guest);
    thread::spawn(move || {
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    let (guest, key) = (Arc::clone(&entered), key.clone());
                    thread::spawn(move || enter(&guest, stream, &key));
                }
                // 一时开不了更多文件时等别的连接结束。
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    });
    control(&guest, stdin(), stdout(), Some(door));
    Ok(())
}

fn raise(setting: &Path, least: u64) -> io::Result<()> {
    let now = fs::read_to_string(setting)?.trim().parse().unwrap_or(0);
    if now < least { fs::write(setting, least.to_string()) } else { Ok(()) }
}

/// 说对了口令才接进去。
fn enter(guest: &Guest, stream: TcpStream, key: &str) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(KNOCK_LIMIT))?;
    let open = let_in(&stream, key)?;
    stream.set_read_timeout(None)?;
    relay(guest, open, Framed::new(stream))
}

/// 照外面说的准备好：找得到外面下载的程序，也能跑别的架构的程序。
pub fn follow(start: &Start) -> io::Result<()> {
    // 这里的文件上次停了也还在，配置却是照这一次的 `daemon.json` 写的。
    let _ = fs::remove_dir_all("/etc/containerd/certs.d");
    if let Some(tools) = &start.tools {
        let _ = fs::remove_file(kubernetes::TOOLS);
        symlink(tools, kubernetes::TOOLS)?;
    }
    if let Err(err) = boot::run_other_architectures(None) {
        say(format_args!("cannot run programs of other architectures: {err}"));
    }
    Ok(())
}
