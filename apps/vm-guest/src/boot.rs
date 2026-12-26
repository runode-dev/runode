//! 开机：从 initramfs 换到真正的根文件系统，挂好各处，再分成两个进程：头一个只收孤儿，活都由另一个干。

use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::wire::Start;

use crate::{
    connection,
    log::say,
    machine::{self, mount},
    memory,
};

/// 只读的根文件系统和数据盘，按外面接上来的顺序。
const ROOT_DISK: &str = "/dev/vda";
const DATA_DISK: &str = "/dev/vdb";

/// 日志放在数据盘的这个目录里。
pub const LOGS: &str = "/data/log";

/// 数据盘上的目录，和它们该出现在哪里。
const KEPT: [(&str, &str); 5] = [
    ("/data/containerd", "/var/lib/containerd"),
    ("/data/docker", "/var/lib/docker"),
    ("/data/rancher", "/var/lib/rancher"),
    ("/data/rancher-etc", "/etc/rancher"),
    ("/data/kubelet", "/var/lib/kubelet"),
];

/// 开机时载的模块：没有 udev，设备的驱动不会自己载入；别的用到时由内核叫 modprobe。
const DEVICES: [&str; 4] = ["virtio_net", "virtiofs", "vmw_vsock_virtio_transport", "virtio_rng"];
const FEATURES: [&str; 3] = ["binfmt_misc", "br_netfilter", "nf_conntrack"];

/// `/proc/sys` 下要改的几项：数据库、文件监听多的开发工具和 Kubernetes 常要调高的，以及没存盘的内容最多攒多少。
const SETTINGS: [(&str, &str); 8] = [
    ("vm/dirty_background_bytes", "67108864"),
    ("vm/dirty_bytes", "268435456"),
    ("net/ipv4/ip_forward", "1"),
    ("net/bridge/bridge-nf-call-iptables", "1"),
    ("vm/max_map_count", "262144"),
    ("vm/overcommit_memory", "1"),
    ("fs/inotify/max_user_instances", "8192"),
    ("fs/inotify/max_user_watches", "1048576"),
];

/// 头一个进程的一生。
pub fn run() -> ! {
    if let Err(err) = enter_system() {
        say(format_args!("cannot start: {err}"));
        machine::power_off();
    }
    match machine::fork() {
        Ok(Some(child)) => machine::reap_until(child),
        Ok(None) => {
            let result = prepare().and_then(|()| connection::serve_all());
            say(format_args!("stopped: {result:?}"));
        }
        Err(err) => say(format_args!("cannot fork: {err}")),
    }
    machine::power_off()
}

/// 从 initramfs 换到真正的根文件系统：只读的那一份上面盖一层内存里的，改动关机就没了。
fn enter_system() -> io::Result<()> {
    mount("proc", "/proc", "proc", 0, "")?;
    mount("sysfs", "/sys", "sysfs", 0, "")?;
    mount("devtmpfs", "/dev", "devtmpfs", 0, "")?;
    for name in fs::read_to_string("/modules/order")?.lines() {
        machine::load_module(&Path::new("/modules").join(name)).map_err(|err| told(name, &err))?;
    }
    wait_for(Path::new(ROOT_DISK));
    mount(ROOT_DISK, "/lower", "erofs", libc::MS_RDONLY, "")?;
    mount("tmpfs", "/upper", "tmpfs", 0, "")?;
    fs::create_dir_all("/upper/files")?;
    fs::create_dir_all("/upper/work")?;
    mount("overlay", "/root", "overlay", 0, "lowerdir=/lower,upperdir=/upper/files,workdir=/upper/work")?;
    // initramfs 占着内存，换走以后就删不到了。
    fs::remove_dir_all("/modules")?;
    for dir in ["proc", "sys", "dev"] {
        mount(&format!("/{dir}"), format!("/root/{dir}"), "", libc::MS_MOVE, "")?;
    }
    machine::enter_root("/root")
}

fn told(what: &str, err: &io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{what}: {err}"))
}

fn wait_for(path: &Path) {
    let start = Instant::now();
    while !path.exists() && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(5));
    }
}

/// 等外面来连之前能做的准备。
fn prepare() -> io::Result<()> {
    // SAFETY: 这时进程里只有一个线程。
    unsafe {
        std::env::set_var("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
        std::env::set_var("HOME", "/root");
        // `/tmp` 是外面的目录，里面的服务用自己的。
        std::env::set_var("TMPDIR", "/run/tmp");
    }
    mount("devpts", "/dev/pts", "devpts", 0, "")?;
    mount("tmpfs", "/dev/shm", "tmpfs", 0, "")?;
    mount("tmpfs", "/run", "tmpfs", 0, "")?;
    fs::create_dir_all("/run/tmp")?;
    mount("cgroup2", "/sys/fs/cgroup", "cgroup2", 0, "")?;
    // 开机要快，互不相干的几样同时做。
    thread::scope(|scope| {
        let data = scope.spawn(mount_data);
        let settings = scope.spawn(change_settings);
        let network = start_network();
        [data, settings]
            .into_iter()
            .map(|part| part.join().unwrap_or_else(|_| Err(io::ErrorKind::Other.into())))
            .chain([network])
            .collect()
    })
}

fn change_settings() -> io::Result<()> {
    call("modprobe", [&["-a"], &FEATURES[..]].concat())?;
    for (name, value) in SETTINGS {
        if let Err(err) = fs::write(Path::new("/proc/sys").join(name), value) {
            say(format_args!("cannot set {name}: {err}"));
        }
    }
    // 大页只给要它的程序：一律用的话，堆里零散的小块也各占 2 MB。
    if let Err(err) = fs::write("/sys/kernel/mm/transparent_hugepage/enabled", "madvise") {
        say(format_args!("cannot set the use of huge pages: {err}"));
    }
    memory::bound_cache();
    machine::set_host_name("runode")
}

/// 载好设备的驱动，接上网。拿地址要等外面答应，放到后台，要用网的自己等（`wait_for_network`）。
fn start_network() -> io::Result<()> {
    call("modprobe", [&["-a"], &DEVICES[..]].concat())?;
    call("ip", ["link", "set", "lo", "up"])?;
    call("ip", ["link", "set", "eth0", "up"])?;
    thread::spawn(|| {
        // 一直在后台续租。
        if let Err(err) = call("udhcpc", ["-i", "eth0", "-b", "-S", "-t", "20", "-T", "1", "-A", "1"]) {
            say(format_args!("cannot get an address: {err}"));
        }
    });
    Ok(())
}

/// 等到有了地址，最多等 `limit`。
pub fn wait_for_network(limit: Duration) {
    let start = Instant::now();
    while machine::address_of(c"eth0").is_none() && start.elapsed() < limit {
        thread::sleep(Duration::from_millis(5));
    }
}

/// 跑一条命令，没成就报错。
pub fn call<'a>(program: &str, args: impl IntoIterator<Item = &'a str>) -> io::Result<()> {
    let output = Command::new(program).args(args).stdin(Stdio::null()).output().map_err(|err| told(program, &err))?;
    if output.status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!("{program}: {} {}", output.status, reason.trim())))
}

/// 挂上数据盘：头一次用时先建文件系统，盘被调大过就跟着撑大。
fn mount_data() -> io::Result<()> {
    wait_for(Path::new(DATA_DISK));
    match state_of(DATA_DISK)? {
        None => {
            call("mkfs.ext4", ["-q", "-m", "0", "-E", "lazy_itable_init=1,lazy_journal_init=1,discard", DATA_DISK])?
        }
        // 断电没收拾好的，挂载时内核自己照日志补完。
        Some(CLEAN) => {}
        Some(_) => {
            // 退出码 1 是修好了，不算错；修不好的下面挂不上。
            if let Err(err) = call("e2fsck", ["-p", DATA_DISK]) {
                say(format_args!("checked the data disk: {err}"));
            }
        }
    }
    // 删掉的东西随手告诉外面，磁盘文件才小得回去。
    mount(DATA_DISK, "/data", "ext4", libc::MS_NOATIME, "discard")?;
    // 挂上以后再撑：没挂时它要先整盘查一遍才肯动。
    if let Err(err) = call("resize2fs", [DATA_DISK]) {
        say(format_args!("cannot grow the data disk: {err}"));
    }
    fs::create_dir_all(LOGS)?;
    for (kept, shown) in KEPT {
        fs::create_dir_all(kept)?;
        mount(kept, shown, "", libc::MS_BIND, "")?;
    }
    Ok(())
}

/// ext4 的超级块里，没记着出过错的状态。
const CLEAN: u16 = 1;

/// ext4 的超级块里记着的状态，不是 ext4 时为空。自己看魔数：blkid 分不出「没有文件系统」和「读不了」。
fn state_of(disk: &str) -> io::Result<Option<u16>> {
    let mut fields = [0; 4];
    let mut disk = File::open(disk)?;
    disk.seek(SeekFrom::Start(1024 + 0x38))?;
    disk.read_exact(&mut fields)?;
    let [magic @ .., low, high] = fields;
    Ok((magic == [0x53, 0xef]).then(|| u16::from_le_bytes([low, high])))
}

/// 照外面说的把共享目录挂上，登记怎么跑别的架构的程序。
pub fn follow(start: &Start) {
    if let Err(err) = machine::set_clock(start.clock) {
        say(format_args!("cannot set the clock: {err}"));
    }
    for share in &start.shares {
        if let Err(err) = mount(&share.tag, &share.path, "virtiofs", 0, "") {
            say(format_args!("cannot share {}: {err}", share.path));
        }
    }
    // macOS 上这两个是链接，写 `/tmp/…` 的挂载参数原样传进来，在这里也要找得到。
    for (link, target) in [("/tmp", "/private/tmp"), ("/var/folders", "/private/var/folders")] {
        if Path::new(target).is_dir() {
            let _ = fs::remove_dir_all(link);
            if let Err(err) = symlink(target, link) {
                say(format_args!("cannot link {link}: {err}"));
            }
        }
    }
    if let Some(tag) = &start.tools
        && let Err(err) = mount(tag, crate::kubernetes::TOOLS, "virtiofs", libc::MS_RDONLY, "")
    {
        say(format_args!("cannot share the tools: {err}"));
    }
    if let Err(err) = run_other_architectures(start.rosetta.as_deref()) {
        say(format_args!("cannot run programs of other architectures: {err}"));
    }
}

/// 让内核碰到别的架构的程序时交给谁跑。`F` 是登记时就打开那个程序：容器里看不到它。
fn run_other_architectures(rosetta: Option<&str>) -> io::Result<()> {
    mount("binfmt_misc", "/proc/sys/fs/binfmt_misc", "binfmt_misc", 0, "")?;
    let (machine, runner, flags) = if cfg!(target_arch = "aarch64") {
        match rosetta {
            Some(tag) => {
                mount(tag, "/rosetta", "virtiofs", 0, "")?;
                (X86_64, "/rosetta/rosetta", "OCF")
            }
            None => (X86_64, "/usr/bin/qemu-x86_64", "OCF"),
        }
    } else {
        (AARCH64, "/usr/bin/qemu-aarch64", "OCF")
    };
    // ELF 头里不看的几位：系统 ABI 和版本，以及可执行文件还是位置无关的。
    let mask = r"\xff\xff\xff\xff\xff\xfe\xfe\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff";
    let head = r"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00";
    fs::write("/proc/sys/fs/binfmt_misc/register", format!(":foreign:M::{head}{machine}:{mask}:{runner}:{flags}"))
}

/// ELF 头里的机器号。
const X86_64: &str = r"\x3e\x00";
const AARCH64: &str = r"\xb7\x00";
