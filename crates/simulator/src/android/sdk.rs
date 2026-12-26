//! Android SDK 里的程序、AVD 的列表和开着的模拟器。

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, PoisonError},
};

use crate::tool::{self, QUICK};

/// 找到的 SDK。
pub(super) struct Sdk {
    pub(super) root: PathBuf,
    adb: PathBuf,
    pub(super) emulator: PathBuf,
}

/// 一个 AVD。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Avd {
    /// `emulator -avd` 认的名字。
    pub(super) name: String,
    pub(super) display_name: String,
    /// 系统版本，如 `Android 16`。
    pub(super) system: String,
}

/// 开着的模拟器。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Emulator {
    /// adb 里的编号，如 `emulator-5554`。
    pub(super) serial: String,
    pub(super) avd: String,
    /// adb 连得上它。
    online: bool,
}

impl Emulator {
    pub(super) fn booted(&self, sdk: &Sdk) -> bool {
        self.online
            && tool::text(sdk.adb(&self.serial).args(["shell", "getprop", "sys.boot_completed"]), QUICK)
                .is_ok_and(|value| value.trim() == "1")
    }
}

impl Sdk {
    /// 依次按环境变量、PATH 里的 adb、Android Studio 的默认位置找。从程序坞打开的 app 没有用户在 shell 里设的
    /// 环境变量，靠 PATH。
    pub(super) fn find() -> Option<Self> {
        let set = |name| env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        let on_path = env::split_paths(&tool::search_path())
            .map(|dir| dir.join(ADB))
            .find(|adb| adb.is_file())
            .and_then(|adb| Some(fs::canonicalize(adb).ok()?.parent()?.parent()?.to_owned()));
        let default = if cfg!(windows) {
            set("LOCALAPPDATA").map(|dir| dir.join("Android").join("Sdk"))
        } else if cfg!(target_os = "macos") {
            env::home_dir().map(|home| home.join("Library/Android/sdk"))
        } else {
            env::home_dir().map(|home| home.join("Android/Sdk"))
        };
        [set("ANDROID_HOME"), set("ANDROID_SDK_ROOT"), on_path, default].into_iter().flatten().find_map(|root| {
            let (adb, emulator) = (root.join("platform-tools").join(ADB), root.join("emulator").join(EMULATOR));
            let sdk = Self { root, adb, emulator };
            (sdk.adb.is_file() && sdk.emulator.is_file()).then_some(sdk)
        })
    }

    /// 对编号是 `serial` 的模拟器里的手机跑 adb。先等它连上：从快照恢复的手机说开机完成以后，adb 还可能断开重连一次。
    pub(super) fn adb(&self, serial: &str) -> Command {
        let mut command = Command::new(&self.adb);
        command.args(["-s", serial, "wait-for-device"]);
        command
    }

    /// 给编号是 `serial` 的模拟器自己的控制台发命令，手机还没连上、连不上时也行。
    pub(super) fn console(&self, serial: &str) -> Command {
        let mut command = Command::new(&self.adb);
        command.args(["-s", serial, "emu"]);
        command
    }

    /// adb 认得出的模拟器，正在退出的也算；和连不连得上。
    pub(super) fn attached(&self) -> io::Result<Vec<(String, bool)>> {
        Ok(emulators(&tool::text(Command::new(&self.adb).arg("devices"), QUICK)?))
    }

    /// 开着的模拟器，开机中的也算。
    pub(super) fn running(&self) -> io::Result<Vec<Emulator>> {
        // 上回开着的几台的编号。第一次开机时手机会重启 adbd，那一会儿 adb 里没有它，它的控制台照样应答。
        static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let seen = || SEEN.lock().unwrap_or_else(PoisonError::into_inner);
        let mut attached = self.attached()?;
        for serial in seen().iter() {
            if attached.iter().all(|(known, _)| known != serial) {
                attached.push((serial.clone(), false));
            }
        }
        let running: Vec<_> = attached
            .into_iter()
            .filter_map(|(serial, online)| {
                // 刚起来、正在退出的模拟器问不到名字。
                let said = tool::text(self.console(&serial).args(["avd", "name"]), QUICK).ok()?;
                let avd = said.lines().next()?.trim().to_owned();
                Some(Emulator { serial, avd, online })
            })
            .collect();
        *seen() = running.iter().map(|emulator| emulator.serial.clone()).collect();
        Ok(running)
    }

    /// 开着的 `avd` 在 adb 里的编号。
    pub(super) fn serial(&self, avd: &str) -> io::Result<String> {
        self.running()?
            .into_iter()
            .find(|emulator| emulator.avd == avd)
            .map(|emulator| emulator.serial)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, format!("{avd} is not running")))
    }

    /// 屏幕按现在的朝向有多少像素。
    pub(super) fn screen_size(&self, serial: &str) -> io::Result<(u32, u32)> {
        let displays = tool::text(self.adb(serial).args(["shell", "dumpsys", "window", "displays"]), QUICK)?;
        current_size(&displays).ok_or_else(|| io::Error::other("cannot read the emulator's screen size"))
    }
}

const ADB: &str = if cfg!(windows) { "adb.exe" } else { "adb" };
const EMULATOR: &str = if cfg!(windows) { "emulator.exe" } else { "emulator" };

/// `adb devices` 列出的模拟器，和连不连得上。
fn emulators(devices: &str) -> Vec<(String, bool)> {
    devices
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(serial, _)| serial.starts_with("emulator-"))
        .map(|(serial, state)| (serial.to_owned(), state.trim() == "device"))
        .collect()
}

/// `dumpsys window displays` 里第一块屏幕的 `cur=宽x高`。
fn current_size(displays: &str) -> Option<(u32, u32)> {
    let size = displays.split_whitespace().find_map(|word| word.strip_prefix("cur="))?;
    let (width, height) = size.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

/// 这个用户的 AVD，按显示的名字排。
pub(super) fn avds() -> Vec<Avd> {
    avd_home().map_or_else(Vec::new, |dir| avds_in(&dir))
}

/// 放 AVD 的目录。
pub(super) fn avd_home() -> Option<PathBuf> {
    let set = |name| env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    set("ANDROID_AVD_HOME")
        .or_else(|| set("ANDROID_USER_HOME").map(|dir| dir.join("avd")))
        .or_else(|| env::home_dir().map(|home| home.join(".android").join("avd")))
}

/// `dir` 里每个 AVD 一个 `<名字>.ini`，指着放它的 `config.ini` 的目录；目录搬过时按它旁边的同名目录找。
fn avds_in(dir: &Path) -> Vec<Avd> {
    let mut avds: Vec<Avd> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.path();
            let name = file.file_name()?.to_str()?.strip_suffix(".ini")?.to_owned();
            let pointer = fs::read_to_string(&file).ok()?;
            let config = ini_value(&pointer, "path")
                .and_then(|path| fs::read_to_string(Path::new(path).join("config.ini")).ok())
                .or_else(|| fs::read_to_string(dir.join(format!("{name}.avd")).join("config.ini")).ok())?;
            let display_name =
                ini_value(&config, "avd.ini.displayname").map_or_else(|| name.replace('_', " "), Into::into);
            let system = ini_value(&config, "image.sysdir.1").map(system_name).unwrap_or_default();
            Some(Avd { name, display_name, system })
        })
        .collect();
    avds.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    avds
}

fn ini_value<'a>(ini: &'a str, key: &str) -> Option<&'a str> {
    ini.lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == key)
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

/// 系统镜像的目录（`system-images/android-36/…`）说的是哪一版 Android；没有对应版本号的照写 API 级别或代号。
pub(super) fn system_name(sysdir: &str) -> String {
    let Some(platform) = sysdir.split(['/', '\\']).find_map(|part| part.strip_prefix("android-")) else {
        return String::new();
    };
    let version = match platform.split('.').next().and_then(|api| api.parse::<u32>().ok()) {
        Some(api @ 33..) => (api - 20).to_string(),
        Some(32) => "12L".into(),
        Some(api @ 29..=31) => (api - 19).to_string(),
        Some(28) => "9".into(),
        Some(27) => "8.1".into(),
        Some(26) => "8.0".into(),
        Some(25) => "7.1".into(),
        Some(24) => "7.0".into(),
        Some(23) => "6.0".into(),
        Some(22) => "5.1".into(),
        Some(21) => "5.0".into(),
        Some(api) => format!("API {api}"),
        None => platform.to_owned(),
    };
    format!("Android {version}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真机和标题行不算；开机中的是 `offline`。
    #[test]
    fn only_emulators_are_listed() {
        let devices = "List of devices attached\nemulator-5554\tdevice\nR5CT1234\tdevice\nemulator-5556\toffline\n\n";
        assert_eq!(emulators(devices), [("emulator-5554".into(), true), ("emulator-5556".into(), false)]);
    }

    /// 手机重启 adbd 的那一会儿 adb 里没有它，控制台还应答就算开着；控制台也不应答了才算关了。
    #[cfg(unix)]
    #[test]
    fn an_emulator_missing_from_adb_for_a_moment_still_runs() {
        let dir = env::temp_dir().join(format!("runode-adb-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let adb = dir.join("adb");
        let script = r#"#!/bin/sh
case $1 in
devices) cat "$0.devices" ;;
*) cat "$0.name" ;;
esac
"#;
        // 由子进程写，这个进程里同时在起别的程序的测试才不会让它开着写、执行不了。
        let written = Command::new("/bin/sh")
            .args(["-c", r#"printf '%s' "$2" > "$1" && chmod +x "$1""#, "sh"])
            .args([adb.as_os_str(), script.as_ref()])
            .status();
        assert!(written.unwrap().success());
        let sdk = Sdk { root: dir.clone(), adb, emulator: PathBuf::new() };
        let running = || -> Vec<_> {
            sdk.running().unwrap().into_iter().map(|emulator| (emulator.avd, emulator.online)).collect()
        };
        fs::write(dir.join("adb.name"), "Pixel_10\r\nOK\r\n").unwrap();
        fs::write(dir.join("adb.devices"), "List of devices attached\nemulator-5554\tdevice\n").unwrap();
        assert_eq!(running(), [("Pixel_10".into(), true)]);
        fs::write(dir.join("adb.devices"), "List of devices attached\n").unwrap();
        assert_eq!(running(), [("Pixel_10".into(), false)]);
        fs::remove_file(dir.join("adb.name")).unwrap();
        assert_eq!(running(), []);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_the_current_screen_size() {
        let displays = "  Display: mDisplayId=0\n    init=1080x2400 420dpi cur=2400x1080 app=2400x1017\n  cur=1x1";
        assert_eq!(current_size(displays), Some((2400, 1080)));
        assert_eq!(current_size("no displays"), None);
    }

    #[test]
    fn names_the_android_version() {
        assert_eq!(system_name("system-images/android-36/google_apis_playstore/arm64-v8a/"), "Android 16");
        assert_eq!(system_name("system-images/android-36.1/google_apis/arm64-v8a/"), "Android 16");
        assert_eq!(system_name(r"system-images\android-32\google_apis\x86_64\"), "Android 12L");
        assert_eq!(system_name("system-images/android-30/default/x86_64/"), "Android 11");
        assert_eq!(system_name("system-images/android-22/google_apis/arm64-v8a/"), "Android 5.1");
        assert_eq!(system_name("system-images/android-Baklava/google_apis/arm64-v8a/"), "Android Baklava");
        assert_eq!(system_name("custom/"), "");
    }

    /// 没写显示名字的把下划线换成空格；指着的目录不在了时用旁边的同名目录；没有配置的不列。
    #[test]
    fn avds_come_from_their_ini_files() {
        let dir = env::temp_dir().join(format!("runode-avds-{}", std::process::id()));
        let avd = |name: &str, path: &str, config: Option<&str>| {
            let home = dir.join(format!("{name}.avd"));
            fs::create_dir_all(&home).unwrap();
            fs::write(dir.join(format!("{name}.ini")), format!("avd.ini.encoding=UTF-8\npath={path}\n")).unwrap();
            if let Some(config) = config {
                fs::write(home.join("config.ini"), config).unwrap();
            }
        };
        avd("Pixel_9", "/nowhere", Some("image.sysdir.1=system-images/android-35/google_apis/arm64-v8a/\n"));
        avd("Tab", "/nowhere", Some("avd.ini.displayname = A Tablet\nimage.sysdir.1 = system-images/android-34/x/\n"));
        avd("Broken", "/nowhere", None);
        let avds = avds_in(&dir);
        fs::remove_dir_all(&dir).unwrap();
        let expected = [("Tab", "A Tablet", "Android 14"), ("Pixel_9", "Pixel 9", "Android 15")];
        let expected = expected.map(|(name, display_name, system)| Avd {
            name: name.into(),
            display_name: display_name.into(),
            system: system.into(),
        });
        assert_eq!(avds, expected);
    }
}
