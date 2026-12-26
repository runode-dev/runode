//! runode 自带引擎用的小 Linux：Docker 和 k3s 跑在里面，按需开机，没人用就关机。

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod packages;
#[cfg(unix)]
mod splice;
pub mod wire;

#[cfg(target_os = "macos")]
pub use macos::{Engine, Options, Use, activated, computer, daemon_json, data_disk, supported};
#[cfg(target_os = "macos")]
pub use packages::Package;
#[cfg(unix)]
pub use splice::splice;
