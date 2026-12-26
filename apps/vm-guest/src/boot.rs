//! 开机：从 initramfs 换到真正的根文件系统，挂好各处，再分成两个进程：头一个只收孤儿，活都由另一个干。

use std::{
    fs::{self, File},
    io::{self, Read},
    net::Ipv4Addr,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::{
    ext4,
    wire::{self, Start},
};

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
pub const FEATURES: [&str; 3] = ["binfmt_misc", "br_netfilter", "nf_conntrack"];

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

/// 设好自己和各个服务的环境。
///
/// # Safety
///
/// 进程里只有一个线程。
pub unsafe fn set_environment() -> io::Result<()> {
    // 转进来的每条连接占好几个。
    machine::limit_files(machine::MOST_FILES)?;
    // SAFETY: 由调用方担保。
    unsafe {
        std::env::set_var("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
        std::env::set_var("HOME", "/root");
        // `/tmp` 是外面的目录，里面的服务用自己的。
        std::env::set_var("TMPDIR", "/run/tmp");
    }
    Ok(())
}

/// 等外面来连之前能做的准备。
fn prepare() -> io::Result<()> {
    // SAFETY: 这时进程里只有一个线程。
    unsafe { set_environment()? };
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

/// 等到接上了网，最多等 `limit`，返回默认的网关：它比地址晚一点才有。
pub fn wait_for_network(limit: Duration) -> Option<Ipv4Addr> {
    let start = Instant::now();
    loop {
        let gateway = machine::gateway();
        if gateway.is_some() || start.elapsed() >= limit {
            return gateway;
        }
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

/// 数据盘上的文件系统该有多大，GB。
fn disk_size() -> io::Result<u32> {
    let line = fs::read_to_string("/proc/cmdline")?;
    let size = line.split_whitespace().find_map(|word| word.strip_prefix(wire::DISK)?.parse().ok());
    size.ok_or_else(|| io::Error::other("the size of the data disk is missing"))
}

/// 挂上数据盘：头一次用时先建文件系统，该有的大小变了就跟着缩小或撑大。
fn mount_data() -> io::Result<()> {
    wait_for(Path::new(DATA_DISK));
    let gigabytes = disk_size()?;
    let size = format!("{gigabytes}G");
    // 从头到尾开着它，最后问 `sync_all` 才知道有没有哪一笔没写进盘里：resize2fs 有几处不看。
    let disk = File::open(DATA_DISK)?;
    // 外面只在开机前认得出它太大时留了副本，这时认不出的不能缩。
    let size_before = ext4::size(&disk)?;
    // 退出码 1 是修好了，不算错；修不好的下面挂不上。
    let check = |args: &[&str]| {
        if let Err(err) = call("e2fsck", args.iter().copied().chain([DATA_DISK])) {
            say(format_args!("checked the data disk: {err}"));
        }
    };
    match state_of(File::open(DATA_DISK)?)? {
        Disk::Blank => call(
            "mkfs.ext4",
            ["-q", "-m", "0", "-E", "lazy_itable_init=1,lazy_journal_init=1,discard", DATA_DISK, &size],
        )?,
        // 断电没收拾好的，挂载时内核自己照日志补完。
        Disk::Clean => {}
        Disk::Faulty => check(&["-p"]),
        // 这么大的盘，mkfs 把头一份备份放在这一块。
        Disk::Unreadable => check(&["-p", "-b", "32768", "-B", "4096"]),
    }
    let limit = u64::from(gigabytes) << 30;
    if size_before > limit {
        // 查过一遍它才肯动。
        check(&["-f", "-p"]);
        let shrunk = call("resize2fs", [DATA_DISK, &size]);
        // 装不下时它不动盘，照原来的大小接着用；动到一半的不能挂。
        let is_untouched = || {
            let is_clean = state_of(File::open(DATA_DISK)?)? == Disk::Clean;
            io::Result::Ok(is_clean && ext4::size(File::open(DATA_DISK)?)? == size_before)
        };
        if shrunk.is_err() && !is_untouched()? {
            return shrunk;
        }
        // 从后面搬走的东西原来占的地方也还给外面。
        let emptied = shrunk.and_then(|()| call("blkdiscard", ["-o", &limit.to_string(), DATA_DISK]));
        if let Err(err) = emptied {
            say(format_args!("cannot shrink the data disk: {err}"));
        }
        disk.sync_all()?;
    }
    // 删掉的东西随手告诉外面，磁盘文件才小得回去。
    mount(DATA_DISK, "/data", "ext4", libc::MS_NOATIME, "discard")?;
    // 挂上以后再撑：没挂时它要先整盘查一遍才肯动。
    if let Err(err) = call("resize2fs", [DATA_DISK, &size]) {
        say(format_args!("cannot grow the data disk: {err}"));
    }
    fs::create_dir_all(LOGS)?;
    for (kept, shown) in KEPT {
        fs::create_dir_all(kept)?;
        mount(kept, shown, "", libc::MS_BIND, "")?;
    }
    Ok(())
}

/// 数据盘上的文件系统怎么样。
#[derive(Debug, PartialEq, Eq)]
enum Disk {
    /// 还没有文件系统。
    Blank,
    Clean,
    /// 记着出过错。
    Faulty,
    /// 超级块认不出来，里面多半还有东西。
    Unreadable,
}

/// 看盘的开头：超级块和它后面的组描述符全是零的才是没用过的盘。
fn state_of(mut disk: impl Read) -> io::Result<Disk> {
    let mut start = [0; 8192];
    disk.read_exact(&mut start)?;
    // 超级块里的魔数和状态。
    Ok(match start[1024 + 0x38..][..4] {
        [0x53, 0xef, 1, 0] => Disk::Clean,
        [0x53, 0xef, ..] => Disk::Faulty,
        _ if start.iter().all(|byte| *byte == 0) => Disk::Blank,
        _ => Disk::Unreadable,
    })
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
pub fn run_other_architectures(rosetta: Option<&str>) -> io::Result<()> {
    // WSL 里多半已经挂着。
    if !Path::new("/proc/sys/fs/binfmt_misc/register").exists() {
        mount("binfmt_misc", "/proc/sys/fs/binfmt_misc", "binfmt_misc", 0, "")?;
    }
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
    // WSL 里登记是所有发行版共用的，上次的还在，而它开着的那份程序可能在已经删掉的磁盘上。
    let _ = fs::write("/proc/sys/fs/binfmt_misc/foreign", "-1");
    fs::write("/proc/sys/fs/binfmt_misc/register", format!(":foreign:M::{head}{machine}:{mask}:{runner}:{flags}"))
}

/// ELF 头里的机器号。
const X86_64: &str = r"\x3e\x00";
const AARCH64: &str = r"\xb7\x00";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_untouched_disk_gets_a_file_system() {
        let state = |change: &dyn Fn(&mut [u8])| {
            let mut disk = vec![0; 16384];
            change(&mut disk);
            state_of(&*disk).unwrap()
        };
        assert_eq!(state(&|_| {}), Disk::Blank);
        assert_eq!(state(&|disk| disk[1080..1084].copy_from_slice(&[0x53, 0xef, 1, 0])), Disk::Clean);
        assert_eq!(state(&|disk| disk[1080..1084].copy_from_slice(&[0x53, 0xef, 2, 0])), Disk::Faulty);
        // 魔数坏了，或者超级块整个没了，后面的还在。
        assert_eq!(state(&|disk| disk[1100] = 7), Disk::Unreadable);
        assert_eq!(state(&|disk| disk[4096] = 7), Disk::Unreadable);
    }
}
