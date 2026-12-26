//! iOS 模拟器：管理用 Xcode 的 `simctl`，画面和输入用它的私有框架（`framework`），界面元素用 macOS 的（`elements`）。

mod elements;
mod framework;
mod phone;
mod systems;

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io::{self, Read as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use runode_types::simulator::{Simulator, SimulatorAction, SimulatorId, SimulatorPlatform, SimulatorState};
use serde::Deserialize;

pub(crate) use elements::elements;
pub(crate) use phone::Phone;
pub(crate) use systems::{create, download_plan, systems};

use crate::{
    Turn,
    tool::{self, QUICK},
};

/// 开机最多等这么久：换过系统版本以后第一次开机要搬数据。
const BOOT_TIMEOUT: Duration = Duration::from_secs(300);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
/// 关机、打开 app 最多等这么久。
const SLOW: Duration = Duration::from_secs(60);

/// 选中的 Xcode 的 `Contents/Developer`；只装了命令行工具时没有 simctl，为空。
fn developer_dir() -> Option<PathBuf> {
    let said = tool::text(Command::new("/usr/bin/xcode-select").arg("-p"), QUICK).ok()?;
    let dir = PathBuf::from(said.trim());
    dir.join("usr/bin/simctl").is_file().then_some(dir)
}

pub(crate) fn available() -> bool {
    developer_dir().is_some()
}

fn simctl<S: AsRef<OsStr>>(args: impl IntoIterator<Item = S>) -> Command {
    let mut command = Command::new("/usr/bin/xcrun");
    command.arg("simctl").args(args);
    command
}

pub(crate) fn list() -> io::Result<Vec<Simulator>> {
    if !available() {
        return Ok(Vec::new());
    }
    parse_list(&tool::run(&mut simctl(["list", "-j"]), QUICK)?)
}

pub(crate) fn is_on(udid: &str) -> io::Result<bool> {
    Ok(list()?.iter().any(|simulator| simulator.id.id == udid && simulator.state != SimulatorState::Shutdown))
}

pub(crate) fn exists(udid: &str) -> io::Result<bool> {
    let listing: Listing = serde_json::from_slice(&tool::run(&mut simctl(["list", "-j"]), QUICK)?)?;
    Ok(listing.devices.values().flatten().any(|device| device.udid == udid))
}

/// 等开机完成；关着的、没开完就关了的返回 false。
pub(crate) fn wait_booted(udid: &str) -> io::Result<bool> {
    let deadline = Instant::now() + BOOT_TIMEOUT;
    while is_on(udid)? {
        // 等的中途关了机它也一直等，隔一会儿停下来看一次。
        match tool::run(&mut simctl(["bootstatus", udid]), QUICK) {
            Err(err) if err.kind() == io::ErrorKind::TimedOut && Instant::now() < deadline => {}
            waited => return waited.map(|_| true),
        }
    }
    Ok(false)
}

#[derive(Deserialize)]
struct Listing {
    devicetypes: Vec<Model>,
    runtimes: Vec<Runtime>,
    /// 按运行时的编号分的设备。
    devices: BTreeMap<String, Vec<ListedDevice>>,
}

#[derive(Deserialize)]
struct Model {
    identifier: String,
    name: String,
}

#[derive(Deserialize)]
struct Runtime {
    identifier: String,
    name: String,
    /// 旧版 simctl 不给。
    platform: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedDevice {
    udid: String,
    name: String,
    state: String,
    #[serde(default)]
    is_available: bool,
    #[serde(default)]
    device_type_identifier: String,
    /// 从没开过的没有。
    last_used_at: Option<String>,
}

/// `simctl list -j` 里的 iPhone 和 iPad，系统新的排前面；手表、电视的只列开着的，系统删掉了的不列。
fn parse_list(json: &[u8]) -> io::Result<Vec<Simulator>> {
    let Listing { devicetypes, mut runtimes, devices } = serde_json::from_slice(json)?;
    let is_ios = |runtime: &Runtime| match &runtime.platform {
        Some(platform) => platform == "iOS",
        None => runtime.name.starts_with("iOS"),
    };
    runtimes.reverse();
    // Xcode 自动建的都用机型的名字。
    let named_by_xcode = |device: &ListedDevice| {
        let model = devicetypes.iter().find(|model| model.identifier == device.device_type_identifier);
        model.is_some_and(|model| model.name == device.name)
    };
    Ok(runtimes
        .iter()
        .flat_map(|runtime| devices.get(&runtime.identifier).into_iter().flatten().map(move |device| (runtime, device)))
        .filter(|(runtime, device)| {
            device.is_available && (is_ios(runtime) || ["Booted", "Booting"].contains(&device.state.as_str()))
        })
        .map(|(runtime, device)| Simulator {
            id: SimulatorId { platform: SimulatorPlatform::Ios, id: device.udid.clone() },
            name: device.name.clone(),
            system: runtime.name.clone(),
            state: match device.state.as_str() {
                "Booted" => SimulatorState::Booted,
                "Booting" => SimulatorState::Booting,
                _ => SimulatorState::Shutdown,
            },
            unused: device.state == "Shutdown" && device.last_used_at.is_none() && named_by_xcode(device),
            out_of_reach: !is_ios(runtime),
        })
        .collect())
}

/// 关机时一直拿着：没关完的 `simctl` 开不了，要等它关完。
fn shutting_down() -> MutexGuard<'static, ()> {
    static SHUTTING_DOWN: Mutex<()> = Mutex::new(());
    SHUTTING_DOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn manage(udid: &str, action: &SimulatorAction) -> io::Result<()> {
    match action {
        // 关着的先开，等到主屏幕能用。
        SimulatorAction::Boot => {
            drop(shutting_down());
            tool::run(&mut simctl(["bootstatus", udid, "-b"]), BOOT_TIMEOUT)
        }
        SimulatorAction::Shutdown => {
            let _shutting_down = shutting_down();
            tool::run(&mut simctl(["shutdown", udid]), SLOW)
        }
        SimulatorAction::Delete => tool::run(&mut simctl(["delete", udid]), SLOW),
        SimulatorAction::Install { path } => tool::run(simctl(["install", udid]).arg(path), INSTALL_TIMEOUT),
        SimulatorAction::Launch { app } => tool::run(&mut simctl(["launch", udid, app]), SLOW),
        SimulatorAction::Screenshot { path } => {
            let turn = Phone::open(udid, None)?.turn();
            tool::run(simctl(["io", udid, "screenshot", "--type=png"]).arg(path), QUICK)?;
            // 有的 simctl 在手机横过来时照样给竖着的图，点按的坐标就对不上了，转正。
            let degrees = match turn {
                Turn::Left => "270",
                Turn::Right => "90",
                Turn::None | Turn::Half => return Ok(()),
            };
            if png_is_wide(path)? {
                return Ok(());
            }
            tool::run(Command::new("/usr/bin/sips").args(["-r", degrees]).arg(path), QUICK)
        }
        _ => unreachable!("handled by Controls"),
    }
    .map(drop)
}

/// PNG 图片的宽大于高。宽和高是第 16 字节起的两个 4 字节大端数。
fn png_is_wide(path: &Path) -> io::Result<bool> {
    let mut head = [0; 24];
    File::open(path)?.read_exact(&mut head)?;
    Ok(head[16..20] > head[20..24])
}

pub(crate) fn screen_size(udid: &str) -> io::Result<(u32, u32)> {
    use crate::input::Device as _;
    Ok(Phone::open(udid, None)?.size())
}

/// 把 `text` 放进模拟器的剪贴板。Xcode 27 的 `simctl pbcopy` 说成功了却没放进去，要用 `devicectl`；早先的 `devicectl`
/// 没有这条命令。
///
/// shortcut: Xcode 的 Device Hub 开着时会把模拟器的剪贴板同步到 Mac 上，盖掉用户复制的东西，等有不经剪贴板打字的办法时换掉。
fn copy(udid: &str, text: &str) -> io::Result<()> {
    let mut devicectl = Command::new("/usr/bin/xcrun");
    devicectl.args(["devicectl", "device", "pasteboard", "copy", "--device", udid]);
    match tool::feed(&mut devicectl, text, QUICK) {
        Err(err) if err.kind() != io::ErrorKind::TimedOut => {
            tool::feed(&mut simctl(["pbcopy", udid]), text, QUICK).map(drop)
        }
        copied => copied.map(drop),
    }
}

/// 模拟器记着的正在用的键盘；还没弹出过键盘时为空。
fn keyboard(udid: &str) -> io::Result<String> {
    let args = ["spawn", udid, "defaults", "read", "com.apple.keyboard.preferences", "KeyboardLastUsed"];
    let said = tool::output(&mut simctl(args), Stdio::null(), QUICK)?.stdout;
    Ok(String::from_utf8_lossy(&said).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 新系统排前面，没装 app 的运行时、关着的手表和删掉了系统的设备不列；自己起了名字的不算没用过的。
    #[test]
    fn lists_iphones_and_ipads() {
        let json = br#"{
            "devicetypes": [{"identifier": "t.iPhone-Air", "name": "iPhone Air"}],
            "runtimes": [
                {"identifier": "r.iOS-26-0", "name": "iOS 26.0", "platform": "iOS"},
                {"identifier": "r.watchOS-26-0", "name": "watchOS 26.0", "platform": "watchOS"},
                {"identifier": "r.iOS-27-3", "name": "iOS 27.3"}
            ],
            "devices": {
                "r.iOS-26-0": [
                    {"udid": "A", "name": "iPhone 17", "state": "Shutdown", "isAvailable": true,
                     "lastUsedAt": "2026-12-26T04:41:59Z"},
                    {"udid": "G", "name": "iPhone Air", "state": "Shutdown", "isAvailable": true,
                     "deviceTypeIdentifier": "t.iPhone-Air"},
                    {"udid": "H", "name": "Mine", "state": "Shutdown", "isAvailable": true,
                     "deviceTypeIdentifier": "t.iPhone-Air"},
                    {"udid": "B", "name": "iPad", "state": "Booting", "isAvailable": true}
                ],
                "r.watchOS-26-0": [
                    {"udid": "C", "name": "Watch", "state": "Booted", "isAvailable": true},
                    {"udid": "I", "name": "Watch 2", "state": "Shutdown", "isAvailable": true}
                ],
                "r.iOS-27-3": [
                    {"udid": "D", "name": "iPhone 18", "state": "Booted", "isAvailable": true},
                    {"udid": "E", "name": "Gone", "state": "Shutdown", "isAvailable": false}
                ],
                "r.iOS-18-0": [{"udid": "F", "name": "Old", "state": "Shutdown", "isAvailable": false}]
            },
            "pairs": {}
        }"#;
        let simulators = parse_list(json).unwrap();
        let out_of_reach: Vec<_> = simulators.iter().filter(|it| it.out_of_reach).map(|it| &it.name).collect();
        assert_eq!(out_of_reach, ["Watch"]);
        let listed: Vec<_> = simulators
            .into_iter()
            .map(|simulator| (simulator.id.id, simulator.name, simulator.system, simulator.state, simulator.unused))
            .collect();
        let expected = [
            ("D", "iPhone 18", "iOS 27.3", SimulatorState::Booted, false),
            ("C", "Watch", "watchOS 26.0", SimulatorState::Booted, false),
            ("A", "iPhone 17", "iOS 26.0", SimulatorState::Shutdown, false),
            ("G", "iPhone Air", "iOS 26.0", SimulatorState::Shutdown, true),
            ("H", "Mine", "iOS 26.0", SimulatorState::Shutdown, false),
            ("B", "iPad", "iOS 26.0", SimulatorState::Booting, false),
        ];
        let expected =
            expected.map(|(id, name, system, state, unused)| (id.into(), name.into(), system.into(), state, unused));
        assert_eq!(listed, expected);
    }
}
