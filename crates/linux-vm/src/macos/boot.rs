//! 照引擎的设置开一台虚拟机：数据盘、网卡地址，共享进去哪些目录。

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::mpsc,
};

use objc2_foundation::{NSNumber, NSString, NSURL, NSURLIsExcludedFromBackupKey};
use runode_types::engine::EngineSettings;

use super::machine::{Config, Directory, Machine, has_rosetta, random_address};
use crate::{
    engine::Options,
    packages::Package,
    wire::{Share, Start},
};

/// 共享进去的目录：写在 `docker run -v` 里的路径多半在这几处下面，按原来的路径挂。
const SHARED: [&str; 4] = ["/Users", "/Volumes", "/private/tmp", "/private/var/folders"];

const TOOLS_TAG: &str = "tools";
const ROSETTA_TAG: &str = "rosetta";

/// 开机，内核跑起来了才返回，连同要告诉里面的共享目录。停机时 `stopped` 收到一句，出错停的带着原因。
pub fn boot(
    options: &Options,
    settings: &EngineSettings,
    stopped: mpsc::Sender<Option<String>>,
) -> io::Result<(Machine, Start)> {
    let root = &options.root;
    let data = data_disk(root);
    prepare_disk(&data, u64::from(settings.disk) << 30)?;
    let shares: Vec<_> = SHARED.into_iter().filter(|path| fs::metadata(path).is_ok_and(|it| it.is_dir())).collect();
    let shares: Vec<_> = (shares.iter().enumerate())
        .map(|(index, path)| Share { tag: format!("share{index}"), path: (*path).to_owned() })
        .collect();
    let mut directories: Vec<_> = (shares.iter())
        .map(|share| Directory { tag: share.tag.clone(), path: share.path.clone().into(), read_only: false })
        .collect();
    let tools = root.join("tools");
    fs::create_dir_all(&tools)?;
    directories.push(Directory { tag: TOOLS_TAG.into(), path: tools, read_only: true });
    let rosetta = (cfg!(target_arch = "aarch64") && has_rosetta()).then_some(ROSETTA_TAG);
    let image = |name: &str| Package::Image.path(root).join(name);
    let machine = Machine::boot(
        Config {
            cpus: settings.cpus as usize,
            memory: u64::from(settings.memory) << 30,
            kernel: &image("kernel"),
            initrd: &image("initrd"),
            root: &image("root.erofs"),
            data: &data,
            network_address: &network_address(&data.with_extension("mac"))?,
            console: File::create(&options.console)?,
            shares: directories,
            rosetta,
        },
        stopped,
    )?;
    let start = Start { shares, tools: Some(TOOLS_TAG.into()), rosetta: rosetta.map(Into::into), ..Start::default() };
    Ok((machine, start))
}

/// 数据盘：Docker 的镜像、容器和卷，k3s 的数据。
pub fn data_disk(root: &Path) -> PathBuf {
    root.join("data.img")
}

/// 这台虚拟机的网卡地址，头一次随机挑一个，以后都用它：系统按它分 IP，IP 一变 k3s 就要重启一次。
fn network_address(path: &Path) -> io::Result<String> {
    if let Ok(address) = fs::read_to_string(path)
        && !address.is_empty()
    {
        return Ok(address);
    }
    let address = random_address();
    fs::write(path, &address)?;
    Ok(address)
}

/// 数据盘没有就建，比 `size` 小就撑大。文件是稀疏的，写了的部分才占地方。
fn prepare_disk(path: &Path, size: u64) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let fresh = !path.exists();
    let disk = runode_paths::private_options().write(true).create(true).truncate(false).open(path)?;
    if disk.metadata()?.len() < size {
        disk.set_len(size)?;
    }
    if fresh {
        // 一有改动整个文件就要重新备份一遍，时间机器的盘很快就满了。
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: 这一项要的就是装着布尔值的 NSNumber。
        let excluded =
            unsafe { url.setResourceValue_forKey_error(Some(&NSNumber::new_bool(true)), NSURLIsExcludedFromBackupKey) };
        if let Err(err) = excluded {
            tracing::warn!("cannot keep the disk out of the backups: {err}");
        }
    }
    Ok(())
}
