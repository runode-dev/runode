//! 在 macOS 上跑这台小 Linux。

mod boot;
mod forward;
mod launchd;
mod machine;

/// 连进虚拟机的一条连接。
pub type Stream = std::os::unix::net::UnixStream;

pub use boot::{boot, data_disk, is_shrinking_disk, settle_disk};
pub use forward::Forwards;
pub use launchd::activated;
pub use machine::{Machine, computer, supported};
