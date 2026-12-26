//! runode 自带引擎的小 Linux 里的头一个进程：载模块、挂盘、接上网，起停 dockerd 和 k3s，把外面的连接转给它们，
//! 告诉外面在跑什么。和外面说的话是 `runode_linux_vm::wire`。
//!
//! 带 `--wsl` 时在 WSL 的发行版里跑，由外面的 `wsl.exe` 起：系统已经开好、盘和网都有了，只管起停服务和转连接。

#[cfg(target_os = "linux")]
mod boot;
#[cfg(target_os = "linux")]
mod connection;
#[cfg(target_os = "linux")]
mod containerd;
#[cfg(target_os = "linux")]
mod docker;
#[cfg(target_os = "linux")]
mod http;
#[cfg(target_os = "linux")]
mod kubernetes;
#[cfg(target_os = "linux")]
mod localhost;
#[cfg(target_os = "linux")]
mod log;
#[cfg(target_os = "linux")]
mod machine;
#[cfg(target_os = "linux")]
mod memory;
#[cfg(target_os = "linux")]
mod service;
#[cfg(target_os = "linux")]
mod wsl;

#[cfg(target_os = "linux")]
fn main() {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--wsl") { wsl::run() } else { boot::run() }
}

/// 只在 Linux 里有用；别的系统上编得过，`--workspace` 的检查才不用绕开它。
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::FAILURE
}
