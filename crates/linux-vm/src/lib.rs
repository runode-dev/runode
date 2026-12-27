//! runode 自带引擎用的小 Linux：Docker 和 k3s 跑在里面，按需开机，没人用就关机。

#[cfg(any(windows, test))]
mod docker_paths;
#[cfg(any(target_os = "macos", windows))]
mod engine;
pub mod ext4;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", windows))]
mod packages;
#[cfg(any(target_os = "macos", windows))]
mod sites;
mod splice;
#[cfg(windows)]
mod windows;
pub mod wire;

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
use windows as platform;

#[cfg(any(target_os = "macos", windows))]
pub use engine::{Engine, Options, Use, daemon_json};
#[cfg(target_os = "macos")]
pub use macos::activated;
#[cfg(any(target_os = "macos", windows))]
pub use packages::Package;
#[cfg(any(target_os = "macos", windows))]
pub use platform::{computer, data_disk, supported};
#[cfg(any(target_os = "macos", windows))]
pub use sites::setup;
pub use splice::{Duplex, Framed, splice};
#[cfg(windows)]
pub use windows::{Pipe, PipeListener, relay_docker, require_wsl, unregister};
