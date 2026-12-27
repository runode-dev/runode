//! 让这台电脑把容器的本地域名解析到 `ADDRESS`，别的电脑看不到。

#[cfg(any(windows, test))]
mod dns;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::net::Ipv4Addr;

#[cfg(target_os = "macos")]
pub use macos::Names;
#[cfg(windows)]
pub use windows::{Names, PORT as DNS_PORT};

/// Windows 上 WSL 占着 127.0.0.1 上容器开的端口，所以另用一个回环地址。
pub const ADDRESS: Ipv4Addr = if cfg!(windows) { Ipv4Addr::new(127, 0, 80, 1) } else { Ipv4Addr::LOCALHOST };

/// 解析的结果让系统记多少秒。容器停了域名就没了，不能记久。
const TTL: u32 = 5;
