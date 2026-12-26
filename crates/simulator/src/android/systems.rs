//! 新建 Android 模拟器时能挑的系统镜像和机型：下载过的看 SDK 的目录，还能下载的查 Google 的清单，新建、删除和下载用 SDK
//! 的命令行工具。

use std::{
    env, fs,
    fs::OpenOptions,
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use runode_types::simulator::{SimulatorModel, SimulatorSystem};

use super::{
    found,
    sdk::{self, Sdk},
};
use crate::{
    download::Plan,
    tool::{self, QUICK},
};

/// 列出来给人下载的镜像种类；下载过的不限这两种。
const TAGS: [&str; 2] = ["google_apis_playstore", "google_apis"];
/// 下载一个镜像要留出的字节数：压缩包两三 GB，解开后三五 GB。
const ROOM: u64 = 8_000_000_000;
const CREATE_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) fn systems(downloadable: bool) -> io::Result<Vec<SimulatorSystem>> {
    let sdk = found()?;
    let models = models(&tool::text(tools(&sdk, "avdmanager")?.args(["list", "device"]), QUICK)?);
    let mut systems = downloaded(&sdk.root.join("system-images"), abi(), &models);
    if downloadable {
        let mut available = Vec::new();
        for tag in TAGS {
            let index = format!("https://dl.google.com/android/repository/sys-img/{tag}/sys-img2-4.xml");
            available.extend(self::available(&tool::text(&mut tool::curl(&index), QUICK)?, tag, abi(), &models));
        }
        available.retain(|system| systems.iter().all(|known| known.id != system.id));
        newest_first(&mut available);
        // 清单里同一个包可能有几个版本，各算一项。
        available.dedup_by(|a, b| a.id == b.id);
        systems.extend(available);
    }
    Ok(systems)
}

/// 没装 SDK 的命令行工具。
#[derive(Debug)]
pub(crate) struct NoTools;

impl std::fmt::Display for NoTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("install \"Android SDK Command-line Tools\" with Android Studio's SDK Manager first")
    }
}

impl std::error::Error for NoTools {}

/// SDK 的命令行工具里的 `name`，没装时的错误是 `NoTools`。
fn tools(sdk: &Sdk, name: &str) -> io::Result<Command> {
    let file = if cfg!(windows) { format!("{name}.bat") } else { name.to_owned() };
    let versions = fs::read_dir(sdk.root.join("cmdline-tools")).into_iter().flatten().flatten();
    let latest = sdk.root.join("cmdline-tools").join("latest");
    let program = [latest]
        .into_iter()
        .chain(versions.map(|entry| entry.path()))
        .map(|dir| dir.join("bin").join(&file))
        .find(|program| program.is_file())
        .ok_or_else(|| io::Error::other(NoTools))?;
    let mut command = Command::new(program);
    // 它是找 java 的脚本：先看 `JAVA_HOME`，再找 PATH。
    command.env("PATH", tool::search_path());
    if env::var_os("JAVA_HOME").is_none_or(|home| home.is_empty())
        && let Some(java) = studio_java()
    {
        command.env("JAVA_HOME", java);
    }
    Ok(command)
}

/// Android Studio 自带的 Java：只装了 Android Studio 的电脑上没有别的。
fn studio_java() -> Option<PathBuf> {
    let homes = if cfg!(target_os = "macos") {
        let app = "Applications/Android Studio.app/Contents/jbr/Contents/Home";
        vec![Path::new("/").join(app), env::home_dir()?.join(app)]
    } else if cfg!(windows) {
        vec![PathBuf::from(env::var_os("ProgramFiles")?).join(r"Android\Android Studio\jbr")]
    } else {
        vec!["/opt/android-studio/jbr".into(), "/usr/local/android-studio/jbr".into()]
    };
    homes.into_iter().find(|home| home.is_dir())
}

/// 这种 CPU 上跑得快的镜像。
fn abi() -> &'static str {
    if env::consts::ARCH == "aarch64" { "arm64-v8a" } else { "x86_64" }
}

/// `dir` 下装好的手机和平板的镜像，目录是 `<系统>/<种类>/<CPU>`。
fn downloaded(dir: &Path, abi: &str, models: &[SimulatorModel]) -> Vec<SimulatorSystem> {
    let names = |dir: &Path| -> Vec<String> {
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        entries.filter_map(|entry| entry.file_name().into_string().ok()).collect()
    };
    let mut systems = Vec::new();
    for platform in names(dir) {
        for tag in names(&dir.join(&platform)) {
            let for_phones = tag == "default" || tag.starts_with("google_apis");
            // 没下完、删了一半的目录里没有它。
            if for_phones && dir.join(&platform).join(&tag).join(abi).join("source.properties").is_file() {
                systems.push(system(&platform, &tag, abi, None, models));
            }
        }
    }
    newest_first(&mut systems);
    systems
}

/// Google 的清单里 `tag` 这种镜像的正式版。
fn available(index: &str, tag: &str, abi: &str, models: &[SimulatorModel]) -> Vec<SimulatorSystem> {
    let packages = index.split("<remotePackage ").skip(1);
    packages
        .filter_map(|package| {
            let (attributes, _) = package.split_once('>')?;
            let path = between(attributes, "path=\"", "\"")?;
            let ["system-images", platform, package_tag, package_abi] = path.split(';').collect::<Vec<_>>()[..] else {
                return None;
            };
            let version = platform.strip_prefix("android-")?;
            let stable = package.contains("<channelRef ref=\"channel-0\"/>")
                && !attributes.contains("obsolete=\"true\"")
                && version.split('.').all(|part| part.parse::<u32>().is_ok());
            if !stable || package_tag != tag || package_abi != abi {
                return None;
            }
            let size = between(package, "<size>", "</size>")?.trim().parse().ok()?;
            Some(system(platform, tag, abi, Some(size), models))
        })
        .collect()
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    text.split_once(start)?.1.split_once(end).map(|(inside, _)| inside)
}

fn system(platform: &str, tag: &str, abi: &str, size: Option<u64>, models: &[SimulatorModel]) -> SimulatorSystem {
    let kind = if tag.contains("playstore") {
        "Google Play"
    } else if tag.starts_with("google_apis") {
        "Google APIs"
    } else {
        "AOSP"
    };
    let extra = if tag.ends_with("_ps16k") {
        ", 16 KB pages"
    } else if tag.ends_with("_tablet") {
        ", tablet"
    } else {
        ""
    };
    SimulatorSystem {
        id: format!("system-images;{platform};{tag};{abi}"),
        name: sdk::system_name(platform),
        detail: format!("API {}, {kind}{extra}", platform.strip_prefix("android-").unwrap_or(platform)),
        downloaded: size.is_none(),
        size,
        models: models.to_vec(),
    }
}

/// 按 API 级别从新到旧排；同一级的先带 Google Play 的。
fn newest_first(systems: &mut [SimulatorSystem]) {
    systems.sort_by_cached_key(|system| {
        let level = system.id.split(';').nth(1).unwrap_or_default().trim_start_matches("android-");
        let numbers: Vec<u32> = level.split(['.', '-']).map(|part| part.parse().unwrap_or(0)).collect();
        (std::cmp::Reverse(numbers), !system.id.contains("playstore"), system.id.clone())
    });
}

/// `avdmanager list device` 里的手机和平板：带 `Tag` 的是手表、电视这些，名字里带英寸的是没有牌子的旧屏幕。新的 Pixel
/// 排前面。
fn models(said: &str) -> Vec<SimulatorModel> {
    let mut models: Vec<_> = said
        .split("---------")
        .filter_map(|device| {
            let value = |key: &str| {
                device.lines().find_map(|line| line.trim().strip_prefix(key)?.trim().strip_prefix(':')).map(str::trim)
            };
            let id = between(value("id")?, "\"", "\"")?;
            let name = value("Name")?;
            (value("Tag").is_none() && !name.contains('"'))
                .then(|| SimulatorModel { id: id.to_owned(), name: name.to_owned() })
        })
        .collect();
    models.sort_by_key(|model| {
        let number = model.name.strip_prefix("Pixel ").unwrap_or_default();
        let digits = number.find(|c: char| !c.is_ascii_digit()).map_or(number, |end| &number[..end]);
        std::cmp::Reverse(digits.parse::<u32>().unwrap_or(0))
    });
    models
}

/// 新建 AVD，返回它的名字：`name` 里 AVD 的名字不许用的字换成下划线，和别的重名时后面加序号。
pub(crate) fn create(name: &str, system: &str, model: &str) -> io::Result<String> {
    let sdk = found()?;
    let taken: Vec<_> = sdk::avds().into_iter().map(|avd| avd.name).collect();
    let avd = avd_name(name, &taken);
    let mut command = tools(&sdk, "avdmanager")?;
    tool::run(command.args(["create", "avd", "-n", &avd, "-k", system, "-d", model]), CREATE_TIMEOUT)?;
    let config = sdk::avd_home().map(|home| home.join(format!("{avd}.avd")).join("config.ini"));
    let mut config = OpenOptions::new().append(true).open(config.unwrap_or_default())?;
    writeln!(config, "avd.ini.displayname={}", name.replace(['\r', '\n'], " "))?;
    Ok(avd)
}

fn avd_name(name: &str, taken: &[String]) -> String {
    let allowed = |c: char| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' };
    let base: String = name.chars().map(allowed).collect();
    // 名字当参数交给 `avdmanager` 和 `emulator`，不能像个选项。
    let base = if base.trim_start_matches(['_', '-', '.']).is_empty() || base.starts_with('-') {
        format!("Android{base}")
    } else {
        base
    };
    let free = |name: &String| taken.iter().all(|taken| !taken.eq_ignore_ascii_case(name));
    std::iter::once(base.clone())
        .chain((2..).map(|number| format!("{base}_{number}")))
        .find(free)
        .expect("an endless range has a free name")
}

pub(super) fn delete(sdk: &Sdk, avd: &str) -> io::Result<()> {
    tool::run(tools(sdk, "avdmanager")?.args(["delete", "avd", "-n", avd]), CREATE_TIMEOUT).map(drop)
}

pub(crate) fn download_plan(system: &str) -> io::Result<Plan> {
    let sdk = found()?;
    let mut command = tools(&sdk, "sdkmanager")?;
    command.arg(format!("--sdk_root={}", sdk.root.display())).args(["--install", system]);
    Ok(Plan { command, needed: ROOM, disk: sdk.root })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(systems: &[SimulatorSystem]) -> Vec<&str> {
        systems.iter().map(|system| system.id.as_str()).collect()
    }

    #[test]
    fn lists_phones_and_tablets_newest_first() {
        let device =
            |id: &str, name: &str, tag: &str| format!("id: 1 or \"{id}\"\n    Name: {name}\n    OEM : X\n{tag}");
        let said = [
            format!("Available devices definitions:\n{}", device("tv", "Television", "    Tag : android-tv\n")),
            device("Nexus 5", "Nexus 5", ""),
            device("pixel_9a", "Pixel 9a", ""),
            device("pixel_10", "Pixel 10", ""),
            device("4in", "4\" WVGA (Nexus S)", ""),
            device("pixel_tablet", "Pixel Tablet", ""),
        ]
        .join("---------\n");
        let ids: Vec<_> = models(&said).into_iter().map(|model| model.id).collect();
        assert_eq!(ids, ["pixel_10", "pixel_9a", "Nexus 5", "pixel_tablet"]);
    }

    /// 测试版、扩展版、别的 CPU 的和别的种类的不列。
    #[test]
    fn reads_the_stable_images_from_the_index() {
        let package = |path: &str, channel: u32| {
            format!(
                "<remotePackage path=\"system-images;{path}\"><type-details/><channelRef ref=\"channel-{channel}\"/>\
                 <archives><archive><complete><size>123</size></complete></archive></archives></remotePackage>"
            )
        };
        let index = [
            package("android-35;google_apis;arm64-v8a", 0),
            package("android-37.2;google_apis;arm64-v8a", 0),
            package("android-38;google_apis;arm64-v8a", 3),
            package("android-36-ext18;google_apis;arm64-v8a", 0),
            package("android-36;google_apis;x86_64", 0),
            package("android-36;google_apis_ps16k;arm64-v8a", 0),
        ]
        .concat();
        let mut found = available(&index, "google_apis", "arm64-v8a", &[]);
        newest_first(&mut found);
        let expected =
            ["system-images;android-37.2;google_apis;arm64-v8a", "system-images;android-35;google_apis;arm64-v8a"];
        assert_eq!(ids(&found), expected);
        assert_eq!((found[1].name.as_str(), found[1].detail.as_str()), ("Android 15", "API 35, Google APIs"));
        assert_eq!((found[1].size, found[1].downloaded), (Some(123), false));
    }

    #[test]
    fn finds_the_images_on_the_disk() {
        let dir = env::temp_dir().join(format!("runode-images-{}", std::process::id()));
        for image in ["android-30/google_apis", "android-36/google_apis_playstore", "android-36/android-wear"] {
            let image = dir.join(image).join("arm64-v8a");
            fs::create_dir_all(&image).unwrap();
            fs::write(image.join("source.properties"), "").unwrap();
        }
        fs::create_dir_all(dir.join("android-37/default/arm64-v8a")).unwrap();
        let found = downloaded(&dir, "arm64-v8a", &[]);
        fs::remove_dir_all(&dir).unwrap();
        let expected = [
            "system-images;android-36;google_apis_playstore;arm64-v8a",
            "system-images;android-30;google_apis;arm64-v8a",
        ];
        assert_eq!(ids(&found), expected);
        assert!(found.iter().all(|system| system.downloaded));
    }

    #[test]
    fn makes_a_free_avd_name() {
        let taken = ["Pixel_9".to_owned(), "pixel_9_2".to_owned()];
        assert_eq!(avd_name("My Phone", &taken), "My_Phone");
        assert_eq!(avd_name("Pixel 9", &taken), "Pixel_9_3");
        assert_eq!(avd_name("测试", &taken), "Android__");
        assert_eq!(avd_name("-gpu", &taken), "Android-gpu");
    }
}
