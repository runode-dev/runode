//! 直接向内核要的几样事：挂载、载模块、改时间、关机，以及 vsock 的监听。

use std::{
    ffi::{CStr, CString},
    fs::{self, File},
    io,
    net::{Ipv4Addr, TcpListener},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::Path,
    time::{Duration, Instant},
};

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

fn c_string(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// 挂载 `source` 到 `target`，`target` 没有就先建。
pub fn mount(
    source: &str,
    target: impl AsRef<Path>,
    kind: &str,
    flags: libc::c_ulong,
    options: &str,
) -> io::Result<()> {
    let target = target.as_ref();
    fs::create_dir_all(target)?;
    let (source, kind, options) =
        (c_string(source.as_bytes())?, c_string(kind.as_bytes())?, c_string(options.as_bytes())?);
    let target = c_string(target.as_os_str().as_bytes())?;
    // SAFETY: 四个指针都指着活到调用之后的 C 字符串。
    let result =
        unsafe { libc::mount(source.as_ptr(), target.as_ptr(), kind.as_ptr(), flags, options.as_ptr().cast()) };
    check(result).map(drop)
}

/// 载入一个没压缩的内核模块。
pub fn load_module(path: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    // SAFETY: 描述符开着，参数是空的 C 字符串。
    let result = unsafe { libc::syscall(libc::SYS_finit_module, file.as_raw_fd(), c"".as_ptr(), 0) };
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// 换到 `root` 这个新的根目录。
pub fn enter_root(root: &str) -> io::Result<()> {
    std::env::set_current_dir(root)?;
    mount(".", "/", "", libc::MS_MOVE, "")?;
    std::os::unix::fs::chroot(".")?;
    std::env::set_current_dir("/")
}

pub fn set_host_name(name: &str) -> io::Result<()> {
    // SAFETY: 指针和长度来自同一个切片。
    check(unsafe { libc::sethostname(name.as_ptr().cast(), name.len()) }).map(drop)
}

/// 把钟拨到 Unix 时间的 `ms` 毫秒。
pub fn set_clock(ms: u64) -> io::Result<()> {
    let time = Duration::from_millis(ms);
    // SAFETY: 全零是合法的 `timespec`。
    let mut now: libc::timespec = unsafe { std::mem::zeroed() };
    now.tv_sec = time.as_secs().try_into().map_err(io::Error::other)?;
    now.tv_nsec = time.subsec_nanos().into();
    // SAFETY: 指针指着活着的 `timespec`。
    check(unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &now) }).map(drop)
}

/// 分出一个子进程：在子进程里返回 `None`。只能在还没有起线程时用。
pub fn fork() -> io::Result<Option<libc::pid_t>> {
    // SAFETY: 调用时进程里只有一个线程，子进程里没有被别的线程占着的锁。
    let pid = check(unsafe { libc::fork() })?;
    Ok((pid > 0).then_some(pid))
}

/// 收走结束了的子进程，直到 `child` 结束：没人要的孤儿都归头一个进程收。
pub fn reap_until(child: libc::pid_t) {
    loop {
        // SAFETY: 不要状态时传空指针。
        let pid = unsafe { libc::wait(std::ptr::null_mut()) };
        if pid == child || (pid < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)) {
            return;
        }
    }
}

/// 让自己和以后的子进程只用头 `count` 个核。
pub fn use_cores(count: usize) -> io::Result<()> {
    // SAFETY: 全零是合法的空集合，`CPU_SET` 只写这个集合。
    let mut cores: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    for core in 0..count {
        // SAFETY: 同上。
        unsafe { libc::CPU_SET(core, &mut cores) };
    }
    // SAFETY: 指针指着活着的集合，长度是它的长度。没有那么多核时多写的不算。
    check(unsafe { libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &cores) }).map(drop)
}

/// 一个进程最多能同时开着多少文件，和 systemd 给服务的一样。
pub const MOST_FILES: libc::rlim_t = 524_288;

/// 本进程从现在起能同时开着 `count` 个文件，它起的进程自己最多能提到 `MOST_FILES`。
pub fn limit_files(count: libc::rlim_t) -> io::Result<()> {
    let limit = libc::rlimit { rlim_cur: count, rlim_max: MOST_FILES };
    // SAFETY: 只读传进去的本地结构。
    check(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) }).map(drop)
}

/// 自己和以后的子进程的定时器最多可以晚 `slack` 才响，好和别的凑在一起。
pub fn slacken_timers(slack: Duration) -> io::Result<()> {
    let slack = libc::c_ulong::try_from(slack.as_nanos()).map_err(io::Error::other)?;
    // SAFETY: 这一项只收一个数。
    check(unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, slack) }).map(drop)
}

/// 请 `pid` 结束。
pub fn terminate(pid: u32) {
    signal(pid, libc::SIGTERM);
}

/// 马上结束 `pid`。
pub fn kill(pid: u32) {
    signal(pid, libc::SIGKILL);
}

fn signal(pid: u32, signal: libc::c_int) {
    let Ok(pid) = pid.try_into() else { return };
    // SAFETY: 发信号不碰内存。
    unsafe { libc::kill(pid, signal) };
}

/// 存好盘，然后关机，不返回。
pub fn power_off() -> ! {
    // 除了头一个进程和自己，别的都结束掉，盘才卸得下来。
    // SAFETY: 发信号不碰内存。
    unsafe { libc::kill(-1, libc::SIGKILL) };
    let start = Instant::now();
    // 刚结束的进程还要一会儿才放开手里的文件。
    while !unmount("ext4") && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: 这两个调用都不碰内存。
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
    }
    loop {
        std::thread::park();
    }
}

/// 卸下所有挂载，返回 `kind` 这种文件系统的卸干净了没有。
fn unmount(kind: &str) -> bool {
    let mounts = || fs::read_to_string("/proc/mounts").unwrap_or_default();
    let is_kind = |line: &str| line.split(' ').nth(2) == Some(kind);
    if !mounts().lines().any(is_kind) {
        return true;
    }
    // 后挂的叠在先挂的上面，倒着卸：容器和 Pod 的各种挂载都压着数据盘。根目录这些还用着的卸不掉，不要紧；`/proc`
    // 要留着看挂载。
    for line in mounts().lines().rev() {
        if let Some(target) = line.split(' ').nth(1)
            && !target.starts_with("/proc")
            && let Ok(target) = c_string(target.as_bytes())
        {
            // SAFETY: 指针指着活到调用之后的 C 字符串。
            unsafe { libc::umount2(target.as_ptr(), 0) };
        }
    }
    !mounts().lines().any(is_kind)
}

/// 在 vsock 的 `port` 上等连接。
pub struct Listener(OwnedFd);

impl Listener {
    pub fn bind(port: u32) -> io::Result<Self> {
        // SAFETY: 建 socket 不碰内存；成功时描述符归这里所有。
        let socket = unsafe {
            let fd = check(libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0))?;
            OwnedFd::from_raw_fd(fd)
        };
        // SAFETY: 全零是合法的 `sockaddr_vm`。
        let mut address: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        address.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        address.svm_cid = libc::VMADDR_CID_ANY;
        address.svm_port = port;
        let len = size_of::<libc::sockaddr_vm>() as libc::socklen_t;
        // SAFETY: 地址活到调用之后，长度是它的长度。
        check(unsafe { libc::bind(socket.as_raw_fd(), (&raw const address).cast(), len) })?;
        // 排队的满了，再来的就被拒掉。照内核的上限写，压测时一下子来几百条也排得下。
        // SAFETY: 描述符开着。
        check(unsafe { libc::listen(socket.as_raw_fd(), 4096) })?;
        Ok(Self(socket))
    }

    /// 等下一条连接。标准库没有 vsock 的类型，读写和半关闭用不到地址，借 `UnixStream` 的。
    pub fn accept(&self) -> io::Result<UnixStream> {
        let (fd, none) = (self.0.as_raw_fd(), std::ptr::null_mut());
        // SAFETY: 不要对方的地址时传空指针；成功时描述符归这里所有。
        unsafe {
            let fd = check(libc::accept4(fd, none, std::ptr::null_mut(), libc::SOCK_CLOEXEC))?;
            Ok(UnixStream::from(OwnedFd::from_raw_fd(fd)))
        }
    }
}

/// 不再听，正等在 `accept` 里的线程随之醒来、出错。
pub fn stop_listening(listener: &TcpListener) {
    // SAFETY: 描述符开着，不碰内存。
    unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RD) };
}

/// 默认的网关。
pub fn gateway() -> Option<Ipv4Addr> {
    default_gateway(&fs::read_to_string("/proc/net/route").ok()?)
}

/// `/proc/net/route` 里默认的网关：一行一条，第二、三列是目的地和网关，都是网络序的地址当成本机的整数写的。
fn default_gateway(routes: &str) -> Option<Ipv4Addr> {
    routes.lines().find_map(|route| {
        let mut fields = route.split_whitespace().skip(1);
        let gateway = fields.next().filter(|to| *to == "00000000").and(fields.next())?;
        let gateway = u32::from_str_radix(gateway, 16).ok().filter(|gateway| *gateway != 0)?;
        Some(gateway.to_ne_bytes().into())
    })
}

/// 网卡 `name` 的 IPv4 地址。
pub fn address_of(name: &CStr) -> Option<Ipv4Addr> {
    let mut list = std::ptr::null_mut();
    // SAFETY: 传的是可写的指针，成功后由 `freeifaddrs` 释放。
    check(unsafe { libc::getifaddrs(&raw mut list) }).ok()?;
    let mut found = None;
    let mut next: *const libc::ifaddrs = list;
    // SAFETY: 链表在 `freeifaddrs` 之前一直有效；地址族是 AF_INET 时地址就是 `sockaddr_in`。
    unsafe {
        while let Some(entry) = next.as_ref() {
            next = entry.ifa_next;
            let address = entry.ifa_addr;
            if !address.is_null()
                && libc::c_int::from((*address).sa_family) == libc::AF_INET
                && CStr::from_ptr(entry.ifa_name) == name
            {
                let address = address.cast::<libc::sockaddr_in>().read_unaligned();
                found = Some(u32::from_be(address.sin_addr.s_addr).into());
                break;
            }
        }
        libc::freeifaddrs(list);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_default_gateway() {
        let hex = |address: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(address));
        let head = "Iface\tDestination\tGateway \tFlags\n";
        let near = format!("eth0\t{}\t00000000\t0001\n", hex([192, 168, 64, 0]));
        let out = format!("eth0\t00000000\t{}\t0003\n", hex([192, 168, 64, 1]));
        assert_eq!(default_gateway(&format!("{head}{near}{out}")), Some(Ipv4Addr::new(192, 168, 64, 1)));
        assert_eq!(default_gateway(&format!("{head}{near}")), None);
    }
}
