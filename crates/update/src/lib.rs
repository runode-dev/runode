//! 桌面 app 的自动更新：从 GitHub 上最新的 Release 读版本清单（`latest.json`），
//! 比版本号，把这台 Mac 的架构对应的 dmg 下载、把里面的 .app 拷到装着的 Runode.app 旁边的暂存目录里，核对
//! 签名后留着（`Installation::stage`），等 app 退出时和装着的那份原子地对调（`Staged::install`）。
//! 正在跑的进程不受影响，下次启动就是新版本。
//!
//! Windows 上更新包是 setup.exe，签名者证书要和在跑的 runode.exe 一样。Linux 上更新包是
//! AppImage，没有签名，按 `SHA256SUMS` 核对。
//!
//! 只有用 Developer ID 签过名的 .app 才自己更新：新包也要是 Developer ID Application 证书签的，
//! 和在跑的这份出自同一个 Team ID、是同一个 bundle id（`codesign --verify -R`），这就认定了是同一个
//! 发布者的构建，不另做签名。下好时核对一次，退出时装上前再核对一次。
//! 自己打包的（ad-hoc 或 Apple Development 证书签名）、没打包成 .app 的和放在写不了的位置（dmg 里、被系统隔离转移到只读
//! 目录）的都不更新。
//!
//! 下载经 NSURLSession，跟着系统的代理设置和证书。app 自己下载的文件不带隔离属性，换上去以后
//! Gatekeeper 也不会再拦一次。
//!
//! 装到 SSH 远端的发布包也从这里取。

#[cfg(any(windows, test))]
mod authenticode;
pub mod bundle;
mod fetch;
#[cfg(not(any(windows, target_os = "linux")))]
mod install;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

use std::{cmp::Ordering, collections::BTreeMap, fmt, path::Path, time::Duration};

use serde::Deserialize;

#[cfg(not(any(windows, target_os = "linux")))]
pub use install::{Installation, Staged, bundle_of};
#[cfg(target_os = "linux")]
pub use linux::{Installation, Staged};
#[cfg(windows)]
pub use windows::{Installation, Staged};

/// 最新版本的清单：GitHub 上「最新的 Release」（不含预发布）里的 `latest.json`，由发版的 workflow
/// 生成。经这个固定的下载地址取，不经 GitHub 的 API，没有未登录时每小时 60 次的限制。
pub const MANIFEST_URL: &str = "https://github.com/runode-dev/runode/releases/latest/download/latest.json";
/// 新包的签名里要是这个 bundle id。要等于桌面 app 的 `CFBundleIdentifier`，否则正经发布的新包也核对不过；
/// 由桌面的测试核对两边。
pub const BUNDLE_ID: &str = "dev.runode.app";

/// 取清单最多等这么久。
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 下载一个包最多等这么久。
pub(crate) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// 一个发布的版本，就是 `latest.json` 的格式。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Release {
    /// 版本号，比如 `0.2.0`，和新包的 `CFBundleShortVersionString` 一样。
    pub version: String,
    /// Release 的网页：更新说明、手动下载。
    pub page: String,
    /// 各平台的更新包，按 `arch` 的名字：Mac 的 dmg、Windows 的安装包和 Linux 的 AppImage。
    #[serde(default)]
    pub archives: BTreeMap<String, String>,
}

impl Release {
    /// 读清单。版本号不是用点隔开的数字时算读不懂。
    pub fn parse(json: &[u8]) -> Result<Self, Error> {
        let release: Self = serde_json::from_slice(json).map_err(|err| Error::Manifest(err.to_string()))?;
        if version_parts(&release.version).is_none() {
            return Err(Error::Manifest(format!("{:?} is not a version number", release.version)));
        }
        // 新包可信靠签名核对，但 `page` 是原样交给系统打开的，清单被换掉时不能借它打开任意地址。
        let https = |url: &str| url.starts_with("https://");
        if !https(&release.page) || !release.archives.values().all(|url| https(url)) {
            return Err(Error::Manifest("urls in the manifest must be https".into()));
        }
        Ok(release)
    }

    /// 这台机器的更新包；没有时只能手动下载。
    pub fn archive(&self) -> Option<&str> {
        self.archives.get(arch()).map(String::as_str)
    }
}

/// 取最新版本的清单。会阻塞到取到或者出错，最多 `MANIFEST_TIMEOUT`。
pub fn latest() -> Result<Release, Error> {
    Release::parse(&fetch::get(MANIFEST_URL, MANIFEST_TIMEOUT, &|_, _| {})?)
}

/// 这台机器的更新包在清单里的名字：Mac 按架构（`lipo -archs` 的叫法），Windows 是 `windows-x86_64`，Linux 是
/// `linux-` 加 Rust 的架构名。
pub fn arch() -> &'static str {
    if cfg!(windows) {
        return "windows-x86_64";
    }
    if cfg!(target_os = "linux") {
        return match std::env::consts::ARCH {
            "aarch64" => "linux-aarch64",
            "x86_64" => "linux-x86_64",
            _ => "linux-unsupported",
        };
    }
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    }
}

/// `candidate` 比 `current` 新：按点隔开的各段数字比，缺的段算 0（`0.2` 和 `0.2.0` 一样）。有一边
/// 不是这种写法时不算新。
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (Some(candidate), Some(current)) = (version_parts(candidate), version_parts(current)) else {
        return false;
    };
    let len = candidate.len().max(current.len());
    let part = |parts: &[u64], i: usize| parts.get(i).copied().unwrap_or(0);
    (0..len).map(|i| part(&candidate, i).cmp(&part(&current, i))).find(|order| order.is_ne()) == Some(Ordering::Greater)
}

fn version_parts(version: &str) -> Option<Vec<u64>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}

/// 查、下载或者核对更新时出的错。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// 连不上、超时，或者 HTTP 状态不是 2xx。
    Network(String),
    /// 清单读不懂。
    Manifest(String),
    /// 清单里没有这台机器的更新包。
    NoArchive,
    /// 下载的包签名不对，或者版本和清单对不上。
    Rejected(String),
    /// 读写文件、跑 ditto 或 codesign 出错。
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(reason) => write!(f, "network: {reason}"),
            Self::Manifest(reason) => write!(f, "unreadable release manifest: {reason}"),
            Self::NoArchive => write!(f, "no update for {} in the release", arch()),
            Self::Rejected(reason) => write!(f, "the downloaded update was rejected: {reason}"),
            Self::Io(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for Error {}

pub(crate) fn io(path: &Path, err: std::io::Error) -> Error {
    Error::Io(format!("{}: {err}", path.display()))
}
