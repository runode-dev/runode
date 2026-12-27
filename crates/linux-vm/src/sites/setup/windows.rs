//! 根证书放进当前用户的受信任根存储，系统弹窗问一次；再加一条 NRPT 规则，这要管理员权限，另问一次。看这两样在不在
//! 不弹窗。

use std::{ffi::c_void, io, mem, os::windows::process::ExitStatusExt, path::Path, process::ExitStatus, ptr};

use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0},
    Security::Cryptography::{
        CERT_CONTEXT, CERT_FIND_EXISTING, CERT_STORE_ADD_USE_EXISTING, CERT_STORE_PROV_SYSTEM_W,
        CERT_SYSTEM_STORE_CURRENT_USER, CertAddCertificateContextToStore, CertCloseStore, CertCreateCertificateContext,
        CertDeleteCertificateFromStore, CertFindCertificateInStore, CertFreeCertificateContext, CertOpenStore,
        HCERTSTORE, X509_ASN_ENCODING,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
        Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
            RegGetValueW, RegOpenKeyExW,
        },
        Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
    },
    UI::{
        Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::{GetForegroundWindow, SW_HIDE},
    },
};

use super::nrpt;
use crate::{platform::system_program, sites::ADDRESS};

/// 本机加的 NRPT 规则，一条一个子键（MS-GPNRPT）。
const RULES: &str = r"SYSTEM\CurrentControlSet\Services\Dnscache\Parameters\DnsPolicyConfig";
/// 组策略给的规则。
const POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows NT\DNSClient\DnsPolicyConfig";

pub fn set_up(_root: &Path, der: &[u8]) -> io::Result<()> {
    if rules_are_ignored() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a group policy or another program (often a VPN) decides how this computer looks up names, so Windows \
             ignores the rule for local domains",
        ));
    }
    if !has_rule() {
        as_administrator(&nrpt::add())
            .map_err(|err| io::Error::new(err.kind(), format!("Windows does not look up local domains yet: {err}")))?;
        if !has_rule() {
            return Err(io::Error::other("Windows did not keep the rule for looking up local domains"));
        }
    }
    let (store, certificate) = (Store::open()?, Certificate::new(der)?);
    if store.find(&certificate).is_some() {
        return Ok(());
    }
    store
        .add(&certificate)
        .map_err(|err| io::Error::new(err.kind(), format!("Windows does not trust the certificate yet: {err}")))
}

pub fn is_set_up(der: &[u8]) -> bool {
    let trusted = || Some(Store::open().ok()?.find(&Certificate::new(der).ok()?).is_some());
    !rules_are_ignored() && has_rule() && trusted() == Some(true)
}

pub fn undo(_root: &Path, der: &[u8]) -> io::Result<()> {
    if our_rules().next().is_some() {
        as_administrator(&nrpt::remove()).map_err(|err| {
            io::Error::new(err.kind(), format!("Windows still has the rule for looking up local domains: {err}"))
        })?;
    }
    if let Some(found) = Store::open()?.find(&Certificate::new(der)?) {
        found
            .delete()
            .map_err(|err| io::Error::new(err.kind(), format!("Windows still trusts the certificate: {err}")))?;
    }
    Ok(())
}

/// 有 `POLICY` 时系统不看 `RULES`。
fn rules_are_ignored() -> bool {
    Key::open(POLICY).is_some()
}

/// 我们加的规则在，并且指着 `ADDRESS`。
fn has_rule() -> bool {
    our_rules().any(|rule| {
        text(&rule, "GenericDNSServers") == Some(ADDRESS.to_string())
            // 一串名字，各以零结尾。
            && text(&rule, "Name").is_some_and(|names| names.split('\0').any(|name| name == nrpt::namespace()))
    })
}

/// 我们加的规则在注册表里的键。
fn our_rules() -> impl Iterator<Item = String> {
    let names = Key::open(RULES).map(|key| key.children()).unwrap_or_default();
    names
        .into_iter()
        .map(|name| format!(r"{RULES}\{name}"))
        .filter(|rule| text(rule, "Comment") == Some(nrpt::comment()))
}

/// 本机的键 `path` 下 `name` 这个值里的字，末尾的零去掉。
fn text(path: &str, name: &str) -> Option<String> {
    let (path, name) = (wide(path), wide(name));
    let mut buffer = [0u16; 1024];
    let mut size = mem::size_of_val(&buffer) as u32;
    // SAFETY: 名字都以零结尾，`size` 是缓冲的字节数；装不下时报错，`size` 换成要多少。
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_MULTI_SZ,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..size as usize / 2]).trim_end_matches('\0').to_owned())
}

/// 注册表里 `HKEY_LOCAL_MACHINE` 下的一个键。
struct Key(HKEY);

impl Key {
    fn open(path: &str) -> Option<Self> {
        let mut key = ptr::null_mut();
        // SAFETY: 路径以零结尾，成功时把句柄写进这里的变量。
        let status = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, wide(path).as_ptr(), 0, KEY_READ, &mut key) };
        (status == ERROR_SUCCESS).then_some(Self(key))
    }

    fn children(&self) -> Vec<String> {
        let name = |index| {
            // 键名最长 255 个字。
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let (none, unused) = (ptr::null_mut(), ptr::null_mut());
            // SAFETY: `len` 是缓冲装得下几个字，返回时换成写了几个，不算结尾的零。
            let status = unsafe {
                RegEnumKeyExW(self.0, index, name.as_mut_ptr(), &mut len, ptr::null(), none, unused, ptr::null_mut())
            };
            (status == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&name[..len as usize]))
        };
        (0..).map_while(name).collect()
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: 句柄由 `open` 拿到，只关这一次。
        unsafe { RegCloseKey(self.0) };
    }
}

/// 以管理员身份跑一段 PowerShell，等它跑完。系统先弹窗问用户；这个进程已经是管理员时不问。
fn as_administrator(script: &str) -> io::Result<()> {
    let program = system_program(r"WindowsPowerShell\v1.0\powershell.exe");
    let (verb, program) = (wide("runas"), wide(&program.to_string_lossy()));
    let arguments = wide(&nrpt::arguments(script));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // 等它把进程起好才返回，把进程交给我们，出错时不自己弹窗。
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        // 不带前台的窗口时，系统的弹窗只在任务栏上闪。
        // SAFETY: 没有参数，没有前台窗口时返回空。
        hwnd: unsafe { GetForegroundWindow() },
        lpVerb: verb.as_ptr(),
        lpFile: program.as_ptr(),
        lpParameters: arguments.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: 字符串都以零结尾，活到返回之后；这个线程上初始化过 COM 的，最后撤掉自己那一次。
    unsafe {
        let com = CoInitializeEx(ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        let started = ShellExecuteExW(&mut info);
        let failed = io::Error::last_os_error();
        if com >= 0 {
            CoUninitialize();
        }
        if started == 0 {
            return Err(failed);
        }
    }
    let status = wait(info.hProcess)?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("PowerShell failed with {status}"))) }
}

/// 等 `process` 跑完，关掉它的句柄。
fn wait(process: HANDLE) -> io::Result<ExitStatus> {
    let mut code = 0;
    // SAFETY: 句柄归我们，开着，只关这一次。
    unsafe {
        let done =
            WaitForSingleObject(process, INFINITE) == WAIT_OBJECT_0 && GetExitCodeProcess(process, &mut code) != 0;
        let status = if done { Ok(ExitStatus::from_raw(code)) } else { Err(io::Error::last_os_error()) };
        CloseHandle(process);
        status
    }
}

/// 当前用户的受信任根存储，这台电脑上所有用户的也看得到。
struct Store(HCERTSTORE);

impl Store {
    fn open() -> io::Result<Self> {
        let name = wide("Root");
        // SAFETY: 这种存储的参数是它的名字，以零结尾。
        let store = unsafe {
            CertOpenStore(CERT_STORE_PROV_SYSTEM_W, 0, 0, CERT_SYSTEM_STORE_CURRENT_USER, name.as_ptr().cast())
        };
        if store.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(store)) }
    }

    fn find(&self, certificate: &Certificate) -> Option<Certificate> {
        let wanted: *const c_void = certificate.0.cast();
        // SAFETY: 存储和证书都活着；找到的归我们。
        let found = unsafe {
            CertFindCertificateInStore(self.0, X509_ASN_ENCODING, 0, CERT_FIND_EXISTING, wanted, ptr::null())
        };
        (!found.is_null()).then_some(Certificate(found))
    }

    /// 系统弹窗问用户，不同意时报错。
    fn add(&self, certificate: &Certificate) -> io::Result<()> {
        // SAFETY: 存储和证书都活着；不要放进去的那份时可以给空。
        let added = unsafe {
            CertAddCertificateContextToStore(self.0, certificate.0, CERT_STORE_ADD_USE_EXISTING, ptr::null_mut())
        };
        if added == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: 只关这一次；从里面找到的证书各自留着引用。
        unsafe { CertCloseStore(self.0, 0) };
    }
}

struct Certificate(*const CERT_CONTEXT);

impl Certificate {
    fn new(der: &[u8]) -> io::Result<Self> {
        // SAFETY: 指针和长度来自同一个切片，内容在返回前抄走。
        let certificate = unsafe { CertCreateCertificateContext(X509_ASN_ENCODING, der.as_ptr(), der.len() as u32) };
        if certificate.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(certificate)) }
    }

    /// 从找到它的存储里删掉，系统弹窗问用户。
    fn delete(self) -> io::Result<()> {
        let certificate = mem::ManuallyDrop::new(self);
        // SAFETY: 不管成不成，这个函数都把证书放掉，所以不再放一次。
        let deleted = unsafe { CertDeleteCertificateFromStore(certificate.0) };
        if deleted == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

impl Drop for Certificate {
    fn drop(&mut self) {
        // SAFETY: 归我们，只放这一次。
        unsafe { CertFreeCertificateContext(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
