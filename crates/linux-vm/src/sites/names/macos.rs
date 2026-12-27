//! 在系统的 mDNSResponder 里给每个域名登记一条只在本机看得到的 A 记录，不要管理员权限。

use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    io::{self, Read, Write},
    net::Ipv4Addr,
    os::{fd::AsRawFd, unix::net::UnixStream},
    ptr,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use runode_types::engine::Site;

use super::{ADDRESS, TTL};

/// 连不上 mDNSResponder 或者连接断了，过这么久再连。
const AGAIN: Duration = Duration::from_secs(2);

/// 公布着的域名，放掉时全部撤回。
pub struct Names {
    wanted: Arc<Mutex<Vec<String>>>,
    closed: Arc<AtomicBool>,
    /// 写一个字节叫醒等着的线程。
    wake: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Names {
    pub fn new() -> io::Result<Self> {
        let (wake, woken) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        woken.set_nonblocking(true)?;
        let (wanted, closed) = (Arc::new(Mutex::default()), Arc::new(AtomicBool::new(false)));
        let thread = {
            let (wanted, closed) = (Arc::clone(&wanted), Arc::clone(&closed));
            thread::Builder::new().name("vm-names".into()).spawn(move || serve(&wanted, &closed, &woken))?
        };
        Ok(Self { wanted, closed, wake, thread: Some(thread) })
    }

    /// 换成公布这些域名，已经公布的不动。
    pub fn set(&self, sites: &[Site]) {
        let domains = sites.iter().map(|site| site.domain.clone()).collect();
        *self.wanted.lock().unwrap_or_else(PoisonError::into_inner) = domains;
        self.wake();
    }

    fn wake(&self) {
        // 写满了说明叫醒的字节还没读，不用再写。
        let _ = (&self.wake).write(&[0]);
    }
}

impl Drop for Names {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// 登记、撤回和读回话都在这一个线程里：同一条连接上的调用不能同时进行。
fn serve(wanted: &Mutex<Vec<String>>, closed: &AtomicBool, woken: &UnixStream) {
    let mut connection = None;
    while !closed.load(Ordering::Acquire) {
        let domains = wanted.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Err(err) = turn(&mut connection, &domains, woken) {
            tracing::warn!("cannot publish the domains of containers, trying again: {err}");
            connection = None;
            wait(woken, None, Some(AGAIN));
        }
    }
}

/// 换成公布 `domains`，再等到有动静。出错时这条连接不能再用，登记过的都已经失效。
fn turn(connection: &mut Option<Connection>, domains: &[String], woken: &UnixStream) -> io::Result<()> {
    if domains.is_empty() {
        *connection = None;
        wait(woken, None, None);
        return Ok(());
    }
    let connection = match connection {
        Some(connection) => connection,
        None => connection.insert(Connection::open()?),
    };
    connection.publish(domains)?;
    if wait(woken, Some(connection), None) { connection.read() } else { Ok(()) }
}

/// 等到被叫醒，或者 `connection` 上有回话，最多等 `limit`；返回有没有回话。
fn wait(woken: &UnixStream, connection: Option<&Connection>, limit: Option<Duration>) -> bool {
    let entry = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // 负的描述符 poll 不看。
    let mut fds = [entry(woken.as_raw_fd()), entry(connection.map_or(-1, Connection::socket))];
    let limit = limit.map_or(-1, |limit| limit.as_millis().try_into().unwrap_or(libc::c_int::MAX));
    // SAFETY: 指针和个数来自同一个数组，里面的描述符都开着。
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, limit) };
    let _ = (&mut &*woken).read(&mut [0; 64]);
    ready > 0 && fds[1].revents != 0
}

type ServiceRef = *mut c_void;
type RecordRef = *mut c_void;
type Reply = unsafe extern "C" fn(ServiceRef, RecordRef, u32, i32, *mut c_void);

// dns_sd.h，在 libSystem 里，不用另外链接。
unsafe extern "C" {
    fn DNSServiceCreateConnection(service: *mut ServiceRef) -> i32;
    fn DNSServiceRefDeallocate(service: ServiceRef);
    fn DNSServiceRefSockFD(service: ServiceRef) -> i32;
    fn DNSServiceProcessResult(service: ServiceRef) -> i32;
    fn DNSServiceRegisterRecord(
        service: ServiceRef,
        record: *mut RecordRef,
        flags: u32,
        interface_index: u32,
        fullname: *const c_char,
        rrtype: u16,
        rrclass: u16,
        rdlen: u16,
        rdata: *const c_void,
        ttl: u32,
        callback: Reply,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceRemoveRecord(service: ServiceRef, record: RecordRef, flags: u32) -> i32;
}

/// `kDNSServiceFlagsUnique`：这个名字只归我们。
const UNIQUE: u32 = 0x20;
/// `kDNSServiceInterfaceIndexLocalOnly`：只让本机的程序查到，不发到网上。
const LOCAL_ONLY: u32 = u32::MAX;
/// `kDNSServiceErr_NameConflict`。
const CONFLICT: i32 = -65548;
/// `kDNSServiceErr_ServiceNotRunning` 和 `kDNSServiceErr_DefunctConnection`：这条连接不能用了，别的错只关一个域名的事。
const NOT_RUNNING: i32 = -65563;
const DEFUNCT: i32 = -65569;
/// `kDNSServiceType_A` 和 `kDNSServiceClass_IN`。
const A: u16 = 1;
const IN: u16 = 1;

/// 和 mDNSResponder 的一条连接，放掉时上面登记的全部撤回。
struct Connection {
    service: ServiceRef,
    /// 登记过的域名，登记不了的是空的。
    records: HashMap<CString, Option<RecordRef>>,
}

impl Connection {
    fn open() -> io::Result<Self> {
        let mut service = ptr::null_mut();
        // SAFETY: 指针指着这里的变量，成功时写上新的引用。
        check("DNSServiceCreateConnection", unsafe { DNSServiceCreateConnection(&mut service) })?;
        Ok(Self { service, records: HashMap::new() })
    }

    fn socket(&self) -> i32 {
        // SAFETY: 引用在 `self` 放掉时才释放。
        unsafe { DNSServiceRefSockFD(self.service) }
    }

    fn publish(&mut self, domains: &[String]) -> io::Result<()> {
        let service = self.service;
        self.records.retain(|domain, record| {
            let keep = domains.iter().any(|wanted| wanted.as_bytes() == domain.as_bytes());
            if let (false, Some(record)) = (keep, *record) {
                // SAFETY: 这条记录登记在这条连接上，撤回后就从 `records` 里拿掉，不再用。
                unsafe { DNSServiceRemoveRecord(service, record, 0) };
            }
            keep
        });
        for domain in domains {
            let Ok(name) = CString::new(domain.as_str()) else { continue };
            if self.records.contains_key(&name) {
                continue;
            }
            let record = match self.register(&name, ADDRESS) {
                Ok(record) => Some(record),
                Err(error @ (NOT_RUNNING | DEFUNCT)) => return check("DNSServiceRegisterRecord", error),
                Err(error) => {
                    refused(domain, error);
                    None
                }
            };
            self.records.insert(name, record);
        }
        Ok(())
    }

    /// 登记一条记录，之后 `name` 要活到它撤回或者连接释放：回话时要用。
    fn register(&self, name: &CStr, address: Ipv4Addr) -> Result<RecordRef, i32> {
        let address = address.octets();
        let mut record = ptr::null_mut();
        // SAFETY: 名字以 NUL 结尾，地址的长度如实给出，系统在返回前抄走。`context` 指着名字在堆上的内容，搬动 `CString`
        // 时地址不变，记录撤回或者连接释放之后才放掉，之后不会再有回话。
        let error = unsafe {
            DNSServiceRegisterRecord(
                self.service,
                &mut record,
                UNIQUE,
                LOCAL_ONLY,
                name.as_ptr(),
                A,
                IN,
                address.len() as u16,
                address.as_ptr().cast(),
                TTL,
                registered,
                name.as_ptr().cast_mut().cast(),
            )
        };
        if error == 0 { Ok(record) } else { Err(error) }
    }

    /// 读回话，有回话时才调，不然会一直等。
    fn read(&self) -> io::Result<()> {
        // SAFETY: 引用在 `self` 放掉时才释放。
        check("DNSServiceProcessResult", unsafe { DNSServiceProcessResult(self.service) })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: 只释放这一次，登记在上面的记录随之失效，不再用。
        unsafe { DNSServiceRefDeallocate(self.service) };
    }
}

/// 一个域名登记的结果。
unsafe extern "C" fn registered(_: ServiceRef, _: RecordRef, _: u32, error: i32, context: *mut c_void) {
    if error != 0 {
        // SAFETY: `context` 是登记时给的域名，以 NUL 结尾，记录还在时一直活着。
        refused(&unsafe { CStr::from_ptr(context.cast()) }.to_string_lossy(), error);
    }
}

/// 记下一个域名登记不了。
fn refused(domain: &str, error: i32) {
    if error == CONFLICT {
        tracing::warn!("another program on this computer already publishes {domain}");
    } else {
        tracing::warn!("cannot publish {domain}: mDNSResponder error {error}");
    }
}

fn check(what: &str, error: i32) -> io::Result<()> {
    if error == 0 { Ok(()) } else { Err(io::Error::other(format!("{what} failed with {error}"))) }
}

#[cfg(test)]
mod tests {
    use std::{
        net::{IpAddr, ToSocketAddrs},
        time::Instant,
    };

    use runode_types::engine::DOMAIN;

    use super::*;

    /// 等到 `domain` 解析得到（或者解析不到）为止。
    fn wait_until(domain: &str, resolves: bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let found: Vec<IpAddr> = (domain, 80).to_socket_addrs().into_iter().flatten().map(|it| it.ip()).collect();
            // 系统会把同一个地址报两遍。
            if found.is_empty() != resolves && found.iter().all(|address| *address == IpAddr::from(ADDRESS)) {
                return;
            }
            assert!(Instant::now() < deadline, "{domain} resolves to {found:?}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// 域名公布后系统解析得到，换掉和放掉后解析不到；不合规矩的和别的程序占着的名字不影响别的。
    #[test]
    fn the_system_resolves_published_domains() {
        let id = std::process::id();
        let [web, shop] = [format!("web-{id}.{DOMAIN}"), format!("web.shop-{id}.{DOMAIN}")];
        let [long, taken] = [format!("{}.{DOMAIN}", "a".repeat(64)), format!("taken-{id}.{DOMAIN}")];
        let other = Connection::open().unwrap();
        let name = CString::new(taken.as_str()).unwrap();
        other.register(&name, Ipv4Addr::new(127, 0, 0, 2)).unwrap();
        other.read().unwrap();
        let mut refusing = Connection::open().unwrap();
        refusing.publish(&[long.clone(), taken.clone(), web.clone()]).unwrap();
        assert_eq!(refusing.records.values().filter(|record| record.is_none()).count(), 2);
        drop(refusing);
        let names = Names::new().unwrap();
        let site = |domain: &String| Site { domain: domain.clone(), container: "id".into() };
        names.set(&[&long, &taken, &web, &shop].map(site));
        wait_until(&web, true);
        wait_until(&shop, true);
        names.set(&[site(&shop)]);
        wait_until(&web, false);
        wait_until(&shop, true);
        drop(names);
        wait_until(&shop, false);
        // 它的名字要活到它放掉之后。
        drop(other);
    }

    /// 连接断了时报错，由 `serve` 重新登记。
    #[test]
    fn a_broken_connection_is_replaced() {
        let domain = format!("again-{}.{DOMAIN}", std::process::id());
        let (_wake, woken) = UnixStream::pair().unwrap();
        woken.set_nonblocking(true).unwrap();
        let mut connection = None;
        // 头一次等到的是登记的结果。
        turn(&mut connection, std::slice::from_ref(&domain), &woken).unwrap();
        wait_until(&domain, true);
        // SAFETY: 描述符开着；只关掉连接的两个方向，描述符仍归它。
        unsafe { libc::shutdown(connection.as_ref().unwrap().socket(), libc::SHUT_RDWR) };
        turn(&mut connection, std::slice::from_ref(&domain), &woken).unwrap_err();
        connection = None;
        wait_until(&domain, false);
        turn(&mut connection, std::slice::from_ref(&domain), &woken).unwrap();
        wait_until(&domain, true);
    }
}
