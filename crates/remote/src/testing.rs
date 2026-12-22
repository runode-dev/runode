//! 几个模块的单元测试共用的数据目录和设备。

use std::path::PathBuf;

use runode_paths::Dirs;
use runode_protocol::remote::{Bytes, DeviceId, DeviceKind};

use crate::devices::Device;

/// 临时目录，丢掉时删掉。
pub(crate) struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 一个空的临时目录和落在它里面的 `Dirs`；`name` 在同时跑的测试里不能重。
pub(crate) fn temp_dirs(name: &str) -> (TempRoot, Dirs) {
    let root = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let dirs = Dirs::from_vars(|_| Some(root.clone().into()));
    (TempRoot(root), dirs)
}

/// 配对过的手机，每个 `n` 一台。
pub(crate) fn phone(n: u8) -> Device {
    Device {
        device_id: DeviceId([n; 16]),
        name: format!("phone {n}"),
        kind: DeviceKind::Mobile,
        public_key: Bytes(vec![4; 65]),
        paired_at: 0,
        last_seen: 0,
    }
}
