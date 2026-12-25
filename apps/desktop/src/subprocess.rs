//! 桌面起子进程的各处共用的 `runode_subprocess` 的写法。

pub(crate) use runode_subprocess::{RunError, hide_window, isolate, kill_tree as kill, output_within};
