//! 读写真文件的几个测试共用的临时目录。

use std::path::PathBuf;

/// 这个测试自己的空目录。
pub fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runode-paths-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
