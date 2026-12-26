//! 引擎要下载的文件。每样按大小和 SHA-256 核对，核对过、解开了才放到正式的位置。

use std::{
    env::consts::ARCH,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use runode_subprocess::{RunError, download, output_within};
use runode_types::engine::Download;
use sha2::{Digest, Sha256};

/// 放虚拟机镜像的仓库，先试前面的：不登录时向哪里要令牌，和仓库的地址。
const REGISTRIES: [(&str, &str); 2] = [
    ("https://ghcr.io/token?scope=repository:runode-dev/engine:pull", "https://ghcr.io/v2/runode-dev/engine"),
    (
        "https://auth.docker.io/token?service=registry.docker.io&scope=repository:runode/engine:pull",
        "https://registry-1.docker.io/v2/runode/engine",
    ),
];

/// 发布了的镜像，一行一份：文件名、字节数、SHA-256、它的 `wire::VERSION`。由发布它们的 CI 改写。
const IMAGES: &str = include_str!("../image/PUBLISHED");

const UNPACK_LIMIT: Duration = Duration::from_secs(120);

/// 虚拟机的镜像、k3s，以及用户没装时给用户用的命令行工具。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Package {
    /// 虚拟机的内核、initramfs 和根文件系统；Windows 上是 WSL 发行版的根文件系统。
    Image,
    K3s,
    Docker,
    Compose,
    Buildx,
    Kubectl,
}

struct Source {
    /// 为空的在 `REGISTRIES` 里，按 SHA-256 取。
    url: Option<&'static str>,
    size: u64,
    sha256: &'static str,
}

impl Source {
    /// 能从哪些地址下，要令牌的带着向哪里要。
    fn places(&self) -> Vec<(String, Option<&'static str>)> {
        match self.url {
            Some(url) => vec![(url.to_owned(), None)],
            None => (REGISTRIES.into_iter())
                .map(|(token, repository)| (format!("{repository}/blobs/sha256:{}", self.sha256), Some(token)))
                .collect(),
        }
    }
}

/// `IMAGES` 里文件名以 `kind` 开头、给 `arch` 架构的那份。
fn image(kind: &str, arch: &str) -> Option<Source> {
    let line = IMAGES.lines().find(|line| line.starts_with(kind) && line.contains(arch))?;
    let mut words = line.split(' ').skip(1);
    Some(Source { url: None, size: words.next()?.parse().ok()?, sha256: words.next()? })
}

impl Package {
    /// 装好以后在 `root` 下的哪里：镜像是一个目录，在 Windows 上是发行版的磁盘文件；别的是一个可执行文件。
    pub fn path(self, root: &Path) -> PathBuf {
        let program = |name: &str| root.join(name).with_extension(std::env::consts::EXE_EXTENSION);
        match self {
            #[cfg(windows)]
            Self::Image => crate::windows::data_disk(root),
            #[cfg(not(windows))]
            Self::Image => root.join("image"),
            Self::K3s => root.join("tools/k3s"),
            Self::Docker => program("bin/docker"),
            Self::Compose => program("cli-plugins/docker-compose"),
            Self::Buildx => program("cli-plugins/docker-buildx"),
            Self::Kubectl => program("bin/kubectl"),
        }
    }

    /// 记着装的是哪一份：内容是它的 SHA-256。
    fn receipt(self, root: &Path) -> PathBuf {
        self.path(root).with_extension("sha256")
    }

    /// 这一版 runode 要的那份装好了。
    pub fn is_installed(self, root: &Path) -> bool {
        fs::read_to_string(self.receipt(root)).is_ok_and(|sha256| sha256 == self.source().sha256)
            && self.path(root).exists()
    }

    pub fn download_size(self) -> u64 {
        self.source().size
    }

    /// 给 x86-64 的 Windows 的那份。
    #[cfg(windows)]
    fn source(self) -> Source {
        match self {
            Self::Image => image("runode-wsl", ARCH).expect("a listed image"),
            Self::K3s => Source {
                url: Some("https://github.com/k3s-io/k3s/releases/download/v1.37.4%2Bk3s1/k3s"),
                size: 81_477_794,
                sha256: "ad6b0a993104a25431e33689048daa021c446e0dbe084da22ab3efe4cea65107",
            },
            Self::Docker => Source {
                url: Some("https://download.docker.com/win/static/stable/x86_64/docker-29.10.2.zip"),
                size: 54_092_216,
                sha256: "3438bfa948dbdc580c02d2f8679589a3ff18876192ee5ec999275b27a67b54bf",
            },
            Self::Compose => Source {
                url: Some(
                    "https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-windows-x86_64.exe",
                ),
                size: 34_348_032,
                sha256: "7a0e8c884521adfb5dbf7c6250f89172cd7f5cb68ce284c401cc3fe1a116f988",
            },
            Self::Buildx => Source {
                url: Some(
                    "https://github.com/docker/buildx/releases/download/v0.39.1/buildx-v0.39.1.windows-amd64.exe",
                ),
                size: 69_929_000,
                sha256: "4a665d2c71f6f87a42313cb8847b8e834e2dfb1626a1b57fcdbaacf41a6c8387",
            },
            Self::Kubectl => Source {
                url: Some("https://dl.k8s.io/release/v1.37.4/bin/windows/amd64/kubectl.exe"),
                size: 63_541_760,
                sha256: "f167b827e2592ab050128d6d73c6d369fad6e6092b89c27ef1c48b923688acee",
            },
        }
    }

    /// 给这台电脑的架构的那份。
    #[cfg(not(windows))]
    fn source(self) -> Source {
        match (self, cfg!(target_arch = "aarch64")) {
            (Self::Image, _) => image("runode-vm", ARCH).expect("a listed image"),
            (Self::K3s, true) => Source {
                url: Some("https://github.com/k3s-io/k3s/releases/download/v1.37.4%2Bk3s1/k3s-arm64"),
                size: 73_728_162,
                sha256: "01b36617b995c4f796072a711c52eb82631cb7340e0de07884b80ff6125118f0",
            },
            (Self::K3s, false) => Source {
                url: Some("https://github.com/k3s-io/k3s/releases/download/v1.37.4%2Bk3s1/k3s"),
                size: 81_477_794,
                sha256: "ad6b0a993104a25431e33689048daa021c446e0dbe084da22ab3efe4cea65107",
            },
            (Self::Docker, true) => Source {
                url: Some("https://download.docker.com/mac/static/stable/aarch64/docker-29.10.2.tgz"),
                size: 10_342_428,
                sha256: "d014808f55a299eb8f61c8c13c47fc673bf8092a92ff87c48b33dc975fe895f6",
            },
            (Self::Docker, false) => Source {
                url: Some("https://download.docker.com/mac/static/stable/x86_64/docker-29.10.2.tgz"),
                size: 11_242_426,
                sha256: "9c6e016313cca6e838e902a8506e3da2aed0ebcbe0f1d40ca483e65e5523a14d",
            },
            (Self::Compose, true) => Source {
                url: Some("https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-darwin-aarch64"),
                size: 31_680_242,
                sha256: "775ddf9cfad37b21a29dd83707481d3806c2a83ed2139bc5f19543857d341d81",
            },
            (Self::Compose, false) => Source {
                url: Some("https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-darwin-x86_64"),
                size: 34_056_496,
                sha256: "59ddcb7f6a077b2b11b361fca4c62a1de20fd44054ec6c98188c9bb993db4fbb",
            },
            (Self::Buildx, true) => Source {
                url: Some("https://github.com/docker/buildx/releases/download/v0.39.1/buildx-v0.39.1.darwin-arm64"),
                size: 65_238_528,
                sha256: "7a7f10602f0826d36b046e8db012b4cbfaa4ba56f9d2a5d374fe5bb7ae864fc4",
            },
            (Self::Buildx, false) => Source {
                url: Some("https://github.com/docker/buildx/releases/download/v0.39.1/buildx-v0.39.1.darwin-amd64"),
                size: 70_487_664,
                sha256: "52f6c18ba57d1d103aaaecd9c38087af124909c83aa8aa66fd6f130fc6c0619d",
            },
            (Self::Kubectl, true) => Source {
                url: Some("https://dl.k8s.io/release/v1.37.4/bin/darwin/arm64/kubectl"),
                size: 59_660_194,
                sha256: "8d1fa50cc2f7d4bce004a0fd91c3e4d25cb4f8af4ba72c0ca2f6087c594b4e70",
            },
            (Self::Kubectl, false) => Source {
                url: Some("https://dl.k8s.io/release/v1.37.4/bin/darwin/amd64/kubectl"),
                size: 63_273_712,
                sha256: "c05ca5243893c412800aae8f5fbec76408775bc4df5bff20c0d174cc8a51f410",
            },
        }
    }
}

/// 装好 `packages` 里还缺的，阻塞到装完、出错或 `cancel` 置位（报 `Interrupted`）。不时调 `progress`。
pub fn install(packages: &[Package], root: &Path, cancel: &AtomicBool, progress: &dyn Fn(Download)) -> io::Result<()> {
    let missing: Vec<_> = packages.iter().filter(|package| !package.is_installed(root)).collect();
    let total = missing.iter().map(|package| package.download_size()).sum();
    let mut done = 0;
    for package in missing {
        let source = package.source();
        let part = root.join(format!("{}.part", &source.sha256[..12]));
        fs::create_dir_all(root)?;
        fetch(&source, &part, cancel, &|got| progress(Download { got: done + got, total }))?;
        put(*package, root, &part)?;
        done += source.size;
    }
    Ok(())
}

/// 把 `source` 下到 `part` 并核对，一个地方取不到就换下一个。
fn fetch(source: &Source, part: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> io::Result<()> {
    let mut errors = Vec::new();
    for (url, token) in source.places() {
        match fetch_from(&url, token, source, part, cancel, progress) {
            Ok(()) => return Ok(()),
            Err(err) if cancel.load(Ordering::Relaxed) => return Err(err),
            Err(err) => {
                tracing::warn!("cannot download {url}: {err}");
                errors.push(format!("{}: {err}", url.split('/').nth(2).unwrap_or(&url)));
            }
        }
    }
    Err(io::Error::other(errors.join("\n")))
}

fn fetch_from(
    url: &str,
    token: Option<&str>,
    source: &Source,
    part: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> io::Result<()> {
    // 上次已经下全、只差核对的不再请求：续传位置在文件末尾时服务器回 416。
    if !fs::metadata(part).is_ok_and(|part| part.len() >= source.size) {
        let token = token.map(|url| anonymous_token(url, &part.with_extension("token"), cancel)).transpose()?;
        download(url, token.as_deref(), part, cancel, progress)?;
    }
    verify(source, part)
}

/// 向仓库的 `url` 要一个不登录也给的令牌，经 `file` 取。
fn anonymous_token(url: &str, file: &Path, cancel: &AtomicBool) -> io::Result<String> {
    remove(file)?;
    download(url, None, file, cancel, &|_| {})?;
    let answer: serde_json::Value = serde_json::from_slice(&fs::read(file)?)?;
    fs::remove_file(file)?;
    answer["token"].as_str().map(str::to_owned).ok_or_else(|| io::Error::other("the registry gave no token"))
}

/// 核对下完的文件，不对就删掉。
fn verify(source: &Source, part: &Path) -> io::Result<()> {
    let mut file = fs::File::open(part)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            len => hasher.update(&buffer[..len]),
        }
    }
    let sha256: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    if sha256 == source.sha256 {
        return Ok(());
    }
    fs::remove_file(part)?;
    Err(io::Error::other("the download is damaged"))
}

/// 解开下好的 `part`，换掉原来装着的。
fn put(package: Package, root: &Path, part: &Path) -> io::Result<()> {
    let path = package.path(root);
    fs::create_dir_all(path.parent().unwrap_or(root))?;
    #[cfg(windows)]
    if package == Package::Image {
        remove(&package.receipt(root))?;
        crate::windows::put_distro(root, part)?;
        return finish(package, root, part);
    }
    let fresh = path.with_extension("new");
    remove(&fresh)?;
    match package {
        Package::Image => {
            fs::create_dir(&fresh)?;
            unpack(part, &fresh, &["kernel", "initrd", "root.erofs", "packages.txt"])?;
        }
        Package::Docker => {
            let unpacked = path.with_extension("unpacked");
            remove(&unpacked)?;
            fs::create_dir(&unpacked)?;
            let program = format!("docker/docker{}", std::env::consts::EXE_SUFFIX);
            unpack(part, &unpacked, &[&program])?;
            fs::rename(unpacked.join(program), &fresh)?;
            remove(&unpacked)?;
        }
        _ => {
            fs::copy(part, &fresh)?;
            #[cfg(unix)]
            fs::set_permissions(&fresh, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        }
    }
    // 换到一半停了的，收据对不上，下次重装。
    remove(&package.receipt(root))?;
    // Windows 上正在跑的程序删不掉，但能挪开，下次换的时候再删。
    let old = path.with_extension("old");
    let _ = remove(&old);
    remove(&path).or_else(|_| fs::rename(&path, &old))?;
    fs::rename(&fresh, &path)?;
    finish(package, root, part)
}

/// 写下装的是哪一份，下载的文件用不着了。
fn finish(package: Package, root: &Path, part: &Path) -> io::Result<()> {
    fs::write(package.receipt(root), package.source().sha256)?;
    fs::remove_file(part)
}

/// 只解出 `files`。macOS 和 Windows 自带的 tar 认得出是用什么压的，zip 也认得。
fn unpack(archive: &Path, to: &Path, files: &[&str]) -> io::Result<()> {
    #[cfg(windows)]
    let tar = crate::windows::system_program("tar.exe");
    #[cfg(not(windows))]
    let tar = "/usr/bin/tar";
    let mut command = Command::new(tar);
    command.arg("-xf").arg(archive).arg("-C").arg(to).args(files);
    match output_within(&mut command, UNPACK_LIMIT) {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_owned())),
        Err(RunError::Spawn(err) | RunError::Wait(err)) => Err(err),
        Err(RunError::Timeout) => Err(io::ErrorKind::TimedOut.into()),
    }
}

/// 删掉 `path`，是目录时连里面的一起；本来就没有不算错。
fn remove(path: &Path) -> io::Result<()> {
    let removed = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
    removed.or_else(|err| if err.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(err) })
}

/// 测试里当成 `package` 已经下载好、装好了。
#[cfg(test)]
pub(crate) fn pretend_installed(root: &Path, package: Package) {
    fs::create_dir_all(package.path(root)).unwrap();
    fs::write(package.receipt(root), package.source().sha256).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_image_is_listed() {
        for (kind, arch) in [("runode-vm", "aarch64"), ("runode-vm", "x86_64"), ("runode-wsl", "x86_64")] {
            let source = image(kind, arch).unwrap();
            assert!(source.size > 0 && source.sha256.len() == 64, "{kind} {arch}");
        }
        for line in IMAGES.lines() {
            let wire = line.rsplit(' ').next().unwrap();
            assert_eq!(wire, crate::wire::VERSION.to_string(), "{line}: publish images that speak this version");
        }
    }

    #[test]
    fn a_damaged_download_is_thrown_away() {
        let dir = std::env::temp_dir().join(format!("runode-packages-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let part = dir.join("part");
        // 只有头几个字节是对的。
        fs::write(&part, b"hell").unwrap();
        let sha256 = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let source = Source { url: Some("https://example.invalid/hello"), size: 5, sha256 };
        assert!(verify(&source, &part).is_err());
        assert!(!part.exists());
        fs::write(&part, b"hello").unwrap();
        verify(&source, &part).unwrap();
        // 已经下全的不再请求，这个地址连不上也行。
        fetch(&source, &part, &AtomicBool::new(false), &|_| {}).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_older_copy_is_replaced() {
        let root = std::env::temp_dir().join(format!("runode-package-swap-{}", std::process::id()));
        let kubectl = Package::Kubectl.path(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(&kubectl, "old").unwrap();
        fs::write(root.join("bin/kubectl.sha256"), "old").unwrap();
        assert!(!Package::Kubectl.is_installed(&root));
        let part = root.join("part");
        fs::write(&part, "new").unwrap();
        put(Package::Kubectl, &root, &part).unwrap();
        assert!(Package::Kubectl.is_installed(&root));
        assert_eq!(fs::read_to_string(kubectl).unwrap(), "new");
        assert!(!part.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
