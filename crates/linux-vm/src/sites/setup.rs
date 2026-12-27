//! 要用户同意才能办的事：让系统信任根证书，Windows 上另外让系统到引擎这里解析 `DOMAIN` 下的域名。

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(windows, test))]
mod nrpt;
#[cfg(windows)]
mod windows;

use std::{io, path::Path};

#[cfg(target_os = "macos")]
use macos as system;
#[cfg(windows)]
use windows as system;

use super::authority::root_certificate;

/// 办好，系统会弹窗请用户同意；已经办好的不再问。
pub fn set_up(root: &Path) -> io::Result<()> {
    system::set_up(root, &root_certificate(root)?)
}

/// `set_up` 办的都还在。
pub fn is_set_up(root: &Path) -> bool {
    root_certificate(root).is_ok_and(|certificate| system::is_set_up(&certificate))
}

/// 撤掉 `set_up` 办的，没办过时什么也不做。
pub fn undo(root: &Path) -> io::Result<()> {
    system::undo(root, &root_certificate(root)?)
}
