//! 根证书放进用户的登录钥匙串，在用户自己的信任设置里设为信任，只用来认网站。改信任设置时系统要用户输密码或者按
//! 指纹，不要管理员；看证书在不在、信不信任不弹窗。

use std::{
    ffi::{OsStr, c_char, c_void},
    fs, io,
    path::Path,
    process::Command,
    ptr,
};

use sha2::{Digest, Sha256};

pub fn set_up(root: &Path, der: &[u8]) -> io::Result<()> {
    let certificate = Certificate::new(der)?;
    let trust: &[&str] = if !certificate.is_trusted() {
        // 不在钥匙串里时，它也一起放进去。
        &["add-trusted-cert", "-r", "trustRoot", "-p", "ssl"]
    } else if !certificate.is_in_keychain() {
        &["add-certificates"]
    } else {
        return Ok(());
    };
    login_keychain()
        .and_then(|keychain| {
            let args = trust.iter().copied().chain(["-k", &keychain]).map(OsStr::new);
            with_file(root, der, |file| security(args.chain([file.as_os_str()])))
        })
        .map(drop)
        .map_err(|err| io::Error::new(err.kind(), format!("macOS does not trust the certificate yet: {err}")))
}

pub fn is_set_up(der: &[u8]) -> bool {
    Certificate::new(der).is_ok_and(|certificate| certificate.is_trusted() && certificate.is_in_keychain())
}

pub fn undo(root: &Path, der: &[u8]) -> io::Result<()> {
    let certificate = Certificate::new(der)?;
    if certificate.trust_settings().is_some() {
        with_file(root, der, |file| security([OsStr::new("remove-trusted-cert"), file.as_os_str()]))
            .map_err(|err| io::Error::new(err.kind(), format!("macOS still trusts the certificate: {err}")))?;
    }
    if certificate.is_in_keychain() {
        let hash: String = Sha256::digest(der).iter().map(|byte| format!("{byte:02X}")).collect();
        security(["delete-certificate", "-Z", &hash].map(OsStr::new))
            .map_err(|err| io::Error::new(err.kind(), format!("the certificate is still in the keychain: {err}")))?;
    }
    Ok(())
}

/// `security` 只认文件里的证书，写一个临时的给它。
fn with_file<T>(root: &Path, der: &[u8], run: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let file = root.join("trust.cer");
    fs::write(&file, der)?;
    let result = run(&file);
    let _ = fs::remove_file(&file);
    result
}

fn login_keychain() -> io::Result<String> {
    // 印出来的带着缩进和引号。
    Ok(security([OsStr::new("login-keychain")])?.trim().trim_matches('"').to_owned())
}

/// 跑系统的 `security`，返回它的标准输出；不限时，它可能在等用户输密码。
fn security<'a>(args: impl IntoIterator<Item = &'a OsStr>) -> io::Result<String> {
    let output = Command::new("/usr/bin/security").args(args).output()?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    // 前面是出错的函数名，后面是系统按用户的语言写的原因，比如用户取消了。
    let reason = said.split_once(": ").map_or(said, |(_, reason)| reason);
    Err(io::Error::other(if reason.is_empty() { output.status.to_string() } else { reason.to_owned() }))
}

type CFTypeRef = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFDataCreate(allocator: CFTypeRef, bytes: *const u8, length: isize) -> CFTypeRef;
    fn CFArrayCreate(
        allocator: CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        callbacks: *const c_void,
    ) -> CFTypeRef;
    fn CFDictionaryCreate(
        allocator: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFTypeRef;
    fn CFStringCreateWithCString(allocator: CFTypeRef, text: *const c_char, encoding: u32) -> CFTypeRef;
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
    fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFNumberGetValue(number: CFTypeRef, kind: isize, value: *mut c_void) -> u8;
    fn CFRelease(object: CFTypeRef);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: CFTypeRef;
    static kSecClassCertificate: CFTypeRef;
    static kSecMatchItemList: CFTypeRef;
    fn SecCertificateCreateWithData(allocator: CFTypeRef, data: CFTypeRef) -> CFTypeRef;
    fn SecItemCopyMatching(query: CFTypeRef, result: *mut CFTypeRef) -> i32;
    fn SecTrustSettingsCopyTrustSettings(certificate: CFTypeRef, domain: u32, settings: *mut CFTypeRef) -> i32;
}

/// 一个 CoreFoundation 的对象，放掉时释放。
struct Object(CFTypeRef);

impl Object {
    /// `object` 是刚建好、归调用方的，没建成时为空。
    fn new(object: CFTypeRef) -> io::Result<Self> {
        if object.is_null() { Err(io::ErrorKind::InvalidData.into()) } else { Ok(Self(object)) }
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: 由建它的函数交来，只释放这一次。
        unsafe { CFRelease(self.0) };
    }
}

struct Certificate(Object);

impl Certificate {
    fn new(der: &[u8]) -> io::Result<Self> {
        // SAFETY: 指针和长度来自同一个切片，内容在返回前抄走。
        let data = Object::new(unsafe { CFDataCreate(ptr::null(), der.as_ptr(), der.len().cast_signed()) })?;
        // SAFETY: `data` 是活着的 CFData；不是证书时返回空。
        Object::new(unsafe { SecCertificateCreateWithData(ptr::null(), data.0) }).map(Self)
    }

    /// 用户自己的信任设置里有它，而且没有改成「永不信任」。
    fn is_trusted(&self) -> bool {
        self.trust_settings().is_some_and(|settings| !denies(&settings))
    }

    /// 用户自己的信任设置里关于它的几条，没有时为空。
    fn trust_settings(&self) -> Option<Object> {
        const USER: u32 = 0;
        let mut settings = ptr::null();
        // SAFETY: 证书活着，`settings` 指着这里的变量，成功时写上归我们的数组。
        let status = unsafe { SecTrustSettingsCopyTrustSettings(self.0.0, USER, &mut settings) };
        Object::new(settings).ok().filter(|_| status == 0)
    }

    fn is_in_keychain(&self) -> bool {
        // SAFETY: 键、值和回调都是框架里的常量或活着的对象，个数如实给出；建好的对象自己留着引用。
        let query = unsafe {
            let only = Object::new(CFArrayCreate(ptr::null(), &self.0.0, 1, &raw const kCFTypeArrayCallBacks));
            only.and_then(|only| {
                Object::new(CFDictionaryCreate(
                    ptr::null(),
                    [kSecClass, kSecMatchItemList].as_ptr(),
                    [kSecClassCertificate, only.0].as_ptr(),
                    2,
                    &raw const kCFTypeDictionaryKeyCallBacks,
                    &raw const kCFTypeDictionaryValueCallBacks,
                ))
            })
        };
        // SAFETY: `query` 是活着的字典；不要结果时可以给空。
        query.is_ok_and(|query| unsafe { SecItemCopyMatching(query.0, ptr::null_mut()) } == 0)
    }
}

/// `SecTrustSettingsCopyTrustSettings` 给的 `settings` 里有一条是「永不信任」。没写结果的一条是信任。
fn denies(settings: &Object) -> bool {
    /// `kSecTrustSettingsResultDeny`。
    const DENY: i32 = 3;
    const UTF8: u32 = 0x0800_0100;
    /// `kCFNumberSInt32Type`。
    const INT32: isize = 3;
    // SAFETY: 文字以 NUL 结尾，内容在返回前抄走。
    let key = unsafe { CFStringCreateWithCString(ptr::null(), c"kSecTrustSettingsResult".as_ptr(), UTF8) };
    let Ok(key) = Object::new(key) else { return false };
    // SAFETY: `settings` 是活着的数组，里面都是字典；下标在个数以内，取出的值归它们自己，这里只看不留。
    unsafe {
        (0..CFArrayGetCount(settings.0)).any(|index| {
            let number = CFDictionaryGetValue(CFArrayGetValueAtIndex(settings.0, index), key.0);
            let mut result = 0i32;
            !number.is_null() && CFNumberGetValue(number, INT32, (&raw mut result).cast()) != 0 && result == DENY
        })
    }
}

#[cfg(test)]
mod tests {
    use rcgen::{CertificateParams, KeyPair};

    use super::*;

    /// 只读，不弹窗：刚生成的证书既不在钥匙串里，也没设过信任。
    #[test]
    fn finds_only_certificates_that_are_there() {
        let key = KeyPair::generate().unwrap();
        let der = CertificateParams::new(["fresh.test".to_owned()]).unwrap().self_signed(&key).unwrap();
        let fresh = Certificate::new(der.der()).unwrap();
        assert!(fresh.trust_settings().is_none() && !fresh.is_in_keychain());
        assert!(!is_set_up(der.der()));
        assert!(Certificate::new(b"not a certificate").is_err());
    }
}
