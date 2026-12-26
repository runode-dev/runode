//! 在 Windows 上，这台小 Linux 是 WSL 的一个发行版：里面的程序由 `wsl.exe` 起，说话走它的标准输入输出，别的连接从
//! localhost 进去。

mod distro;
mod machine;
mod pipe;

/// 连进小 Linux 的一条连接。
pub type Stream = crate::Framed<std::net::TcpStream>;

pub use distro::{data_disk, is_shrinking_disk, put_distro, require_wsl, settle_disk, system_program, unregister};
pub use machine::{Forwards, Machine, boot, computer, supported};
pub use pipe::{Pipe, PipeListener};

pub use crate::docker_paths::relay_docker;
