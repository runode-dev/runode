//! 照引擎的设置开一台虚拟机：数据盘、网卡地址，共享进去哪些目录。

use std::{
    ffi::CString,
    fs::{self, File},
    io,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::mpsc,
};

use objc2_foundation::{NSNumber, NSString, NSURL, NSURLIsExcludedFromBackupKey};
use runode_types::engine::EngineSettings;

use super::machine::{Config, Directory, Machine, has_rosetta, random_address};
use crate::{
    engine::Options,
    ext4,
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
    let disk = prepare_disk(root, settings.disk)?;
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
            disk,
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

/// 缩小数据盘之前留的副本。缩到一半断了电，盘就坏了，靠它换回来。
fn kept_disk(root: &Path) -> PathBuf {
    data_disk(root).with_extension("kept")
}

/// 正在把数据盘缩小，东西多时要很久。
pub fn is_shrinking_disk(root: &Path) -> bool {
    kept_disk(root).exists()
}

/// 里面挂好了数据盘，用不着副本了。返回上面的文件系统有多大，GB。
pub fn settle_disk(root: &Path) -> io::Result<u32> {
    match fs::remove_file(kept_disk(root)) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    gigabytes(&File::open(data_disk(root))?)
}

/// `disk` 上的文件系统有多少 GB，零头算一个。
fn gigabytes(disk: &File) -> io::Result<u32> {
    Ok(ext4::size(disk)?.div_ceil(1 << 30).try_into().unwrap_or(u32::MAX))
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

/// 数据盘没有就建，短了就撑长，返回里面该把文件系统弄成多大，都是 GB。文件是稀疏的，写了的部分才占地方，所以缩小以后文件的
/// 长度不用动。
///
/// 文件系统比 `wanted` 大时先留一份副本。留不了，或者上次没缩完、刚换回了副本，就还照现在的大小：东西能接着用比缩小要紧。
fn prepare_disk(root: &Path, wanted: u32) -> io::Result<u32> {
    let (path, kept) = (data_disk(root), kept_disk(root));
    fs::create_dir_all(root)?;
    let unfinished = kept.exists();
    if unfinished {
        tracing::warn!("the disk was not shrunk to the end, going back to the copy");
        fs::rename(&kept, &path)?;
    }
    let fresh = !path.exists();
    let disk = runode_paths::private_options().read(true).write(true).create(true).truncate(false).open(&path)?;
    let length = u64::from(wanted) << 30;
    if disk.metadata()?.len() < length {
        disk.set_len(length)?;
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
    let size = gigabytes(&disk)?;
    if size <= wanted {
        return Ok(wanted);
    }
    if unfinished {
        return Ok(size);
    }
    match clone(&path, &kept) {
        Ok(()) => Ok(wanted),
        Err(err) => {
            tracing::warn!("cannot keep a copy of the disk, so it is not shrunk: {err}");
            Ok(size)
        }
    }
}

/// 两份共用磁盘上的内容，之后改了的部分才另占地方。
fn clone(from: &Path, to: &Path) -> io::Result<()> {
    let [from, to] = [from, to].map(|path| CString::new(path.as_os_str().as_bytes()));
    // SAFETY: 两个指针都指着以零结尾的字符串，活到调用之后。
    if unsafe { libc::clonefile(from?.as_ptr(), to?.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;

    const MARK: u64 = 4096;

    /// 盘上的文件系统有 `size` GB，后面跟着 `mark`。
    fn write(root: &Path, size: u32, mark: &[u8]) {
        let mut disk = File::options().write(true).open(data_disk(root)).unwrap();
        disk.write_all(&[&ext4::pretend(size), mark].concat()).unwrap();
    }

    fn mark(root: &Path) -> String {
        let mut disk = File::open(data_disk(root)).unwrap();
        std::io::Seek::seek(&mut disk, io::SeekFrom::Start(MARK)).unwrap();
        let mut mark = [0; 3];
        disk.read_exact(&mut mark).unwrap();
        String::from_utf8_lossy(&mark).into_owned()
    }

    #[test]
    fn a_disk_is_shrunk_only_with_a_copy_to_go_back_to() {
        let root = std::env::temp_dir().join(format!("runode-disk-{}", std::process::id()));
        // 新的，撑大的，都不用留副本。
        assert_eq!(prepare_disk(&root, 32).unwrap(), 32);
        write(&root, 32, b"old");
        assert_eq!(prepare_disk(&root, 128).unwrap(), 128);
        assert_eq!(fs::metadata(data_disk(&root)).unwrap().len(), 128 << 30);
        assert!(!is_shrinking_disk(&root));

        write(&root, 128, b"old");
        assert_eq!(prepare_disk(&root, 64).unwrap(), 64);
        assert!(is_shrinking_disk(&root));
        // 缩到一半断了：换回副本，这次不再缩。
        write(&root, 64, b"bad");
        assert_eq!(prepare_disk(&root, 64).unwrap(), 128);
        assert_eq!(mark(&root), "old");
        assert_eq!(settle_disk(&root).unwrap(), 128);

        // 缩好了：副本删掉，用缩好的。
        assert_eq!(prepare_disk(&root, 64).unwrap(), 64);
        write(&root, 64, b"new");
        assert_eq!(settle_disk(&root).unwrap(), 64);
        assert!(!is_shrinking_disk(&root));
        assert_eq!((prepare_disk(&root, 64).unwrap(), mark(&root).as_str()), (64, "new"));
        fs::remove_dir_all(&root).unwrap();
    }
}
