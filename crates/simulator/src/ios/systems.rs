//! 新建 iOS 模拟器时能挑的系统和机型：下载过的问 `simctl`，还能下载的查 Apple 给 Xcode 用的清单，用 `xcodebuild` 下载。

use std::{collections::BTreeMap, env, io, process::Command};

use runode_types::simulator::{SimulatorModel, SimulatorSystem};
use serde::Deserialize;

use super::{SLOW, simctl};
use crate::{
    download::Plan,
    tool::{self, QUICK},
};

/// Xcode 的「组件」设置页读的那份清单。
const INDEX: &str = "https://devimages-cdn.apple.com/downloads/xcode/simulators/index2.dvtdownloadableindex";
/// 下载一个系统要留出的字节数，Intel 的 Mac 上要下的那种最大，有 10.6 GB。
const ROOM: u64 = 12_000_000_000;

#[derive(Deserialize)]
struct Installed {
    devicetypes: Vec<DeviceType>,
    runtimes: Vec<Runtime>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceType {
    identifier: String,
    name: String,
    product_family: String,
    /// 装得了的系统版本，每一段占一个字节：`27.3` 是 `0x1b0300`。
    #[serde(default)]
    min_runtime_version: u32,
    #[serde(default = "newest")]
    max_runtime_version: u32,
}

fn newest() -> u32 {
    u32::MAX
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    identifier: String,
    version: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    is_available: bool,
    #[serde(default)]
    supported_device_types: Vec<DeviceType>,
}

#[derive(Deserialize)]
struct Index {
    downloadables: Vec<Downloadable>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Downloadable {
    name: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    content_type: String,
    #[serde(default)]
    file_size: u64,
    simulator_version: Option<Version>,
    architectures: Option<Vec<String>>,
    host_requirements: Option<Requirements>,
}

#[derive(Deserialize)]
struct Version {
    version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Requirements {
    min_xcode_version: Option<String>,
    max_xcode_version: Option<String>,
}

fn is_phone(device: &DeviceType) -> bool {
    matches!(device.product_family.as_str(), "iPhone" | "iPad")
}

fn model(device: &DeviceType) -> SimulatorModel {
    SimulatorModel { id: device.identifier.clone(), name: device.name.clone() }
}

fn installed() -> io::Result<Installed> {
    Ok(serde_json::from_slice(&tool::run(&mut simctl(["list", "-j", "devicetypes", "runtimes"]), QUICK)?)?)
}

pub(crate) fn systems(downloadable: bool) -> io::Result<Vec<SimulatorSystem>> {
    let installed = installed()?;
    let mut systems = downloaded(&installed);
    if downloadable {
        let index = tool::text(&mut tool::curl(INDEX), QUICK)?;
        let mut plutil = Command::new("/usr/bin/plutil");
        let index = tool::feed(plutil.args(["-convert", "json", "-o", "-", "-"]), &index, QUICK)?;
        let said = tool::text(Command::new("/usr/bin/xcodebuild").arg("-version"), QUICK)?;
        let xcode = said.split_whitespace().nth(1).unwrap_or_default();
        let available = available(&serde_json::from_slice(&index)?, &installed.devicetypes, xcode, arch());
        let available: Vec<_> =
            available.into_iter().filter(|system| systems.iter().all(|known| known.id != system.id)).collect();
        systems.extend(available);
    }
    Ok(systems)
}

fn arch() -> &'static str {
    if env::consts::ARCH == "aarch64" { "arm64" } else { env::consts::ARCH }
}

/// 下载过的系统。同一个版本有几份时合成一个，机型合在一起。
fn downloaded(installed: &Installed) -> Vec<SimulatorSystem> {
    let mut systems: BTreeMap<Vec<u32>, SimulatorSystem> = BTreeMap::new();
    for runtime in installed.runtimes.iter().filter(|runtime| runtime.platform == "iOS" && runtime.is_available) {
        let models: Vec<_> =
            runtime.supported_device_types.iter().filter(|device| is_phone(device)).map(model).collect();
        let system =
            systems.entry(numbers(&runtime.version)).or_insert_with(|| system(&runtime.version, None, Vec::new()));
        // 机型多的那一份的顺序是对的，少的那份多出来的接在后面。
        let (mut most, rest) = if models.len() > system.models.len() {
            (models, std::mem::take(&mut system.models))
        } else {
            (std::mem::take(&mut system.models), models)
        };
        most.extend(rest.into_iter().filter(|model| !most.contains(model)).collect::<Vec<_>>());
        system.models = most;
    }
    systems.into_values().rev().collect()
}

/// `index` 里版本是 `xcode` 的 Xcode、CPU 是 `arch` 的 Mac 下载得了的正式版系统。
fn available(index: &Index, devices: &[DeviceType], xcode: &str, arch: &str) -> Vec<SimulatorSystem> {
    let mut systems: BTreeMap<Vec<u32>, SimulatorSystem> = BTreeMap::new();
    for entry in &index.downloadables {
        let Some(Version { version }) = &entry.simulator_version else { continue };
        let fits = entry.host_requirements.as_ref().is_none_or(|needs| {
            needs.min_xcode_version.as_ref().is_none_or(|min| numbers(min) <= numbers(xcode))
                && needs.max_xcode_version.as_ref().is_none_or(|max| numbers(max) >= numbers(xcode))
        });
        let stable = !entry.name.contains("beta") && !entry.name.contains("Release Candidate");
        if entry.platform != "com.apple.platform.iphoneos"
            // `xcodebuild` 只会下载磁盘映像，更老的安装包不行。
            || !entry.content_type.to_lowercase().ends_with("diskimage")
            || entry.architectures.as_ref().is_some_and(|supported| !supported.iter().any(|it| it == arch))
            || !fits
            || !stable
        {
            continue;
        }
        let packed = packed(version);
        let models: Vec<_> = devices
            .iter()
            .filter(|device| is_phone(device))
            .filter(|device| (device.min_runtime_version..=device.max_runtime_version).contains(&packed))
            .map(model)
            .collect();
        // 同一个版本有只给 Apple 芯片的和两种芯片都行的，`xcodebuild` 挑小的那种。
        let known = systems.get(&numbers(version)).and_then(|known| known.size).unwrap_or(u64::MAX);
        systems.insert(numbers(version), system(version, Some(entry.file_size.min(known)), models));
    }
    systems.into_values().rev().collect()
}

fn system(version: &str, size: Option<u64>, models: Vec<SimulatorModel>) -> SimulatorSystem {
    SimulatorSystem {
        id: version.to_owned(),
        name: format!("iOS {version}"),
        detail: String::new(),
        downloaded: size.is_none(),
        size,
        models,
    }
}

fn numbers(version: &str) -> Vec<u32> {
    version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// `DeviceType` 里写版本的那种数。
fn packed(version: &str) -> u32 {
    let numbers = numbers(version);
    let part = |ix: usize| numbers.get(ix).copied().unwrap_or(0) & 0xff;
    part(0) << 16 | part(1) << 8 | part(2)
}

pub(crate) fn create(name: &str, system: &str, model: &str) -> io::Result<String> {
    let installed = installed()?;
    let runtime = installed
        .runtimes
        .iter()
        .filter(|runtime| runtime.platform == "iOS" && runtime.is_available && runtime.version == system)
        .find(|runtime| runtime.supported_device_types.iter().any(|device| device.identifier == model))
        .ok_or_else(|| io::Error::other(format!("iOS {system} is not downloaded or does not run on {model}")))?;
    let udid = tool::text(&mut simctl(["create", name, model, &runtime.identifier]), SLOW)?;
    Ok(udid.trim().to_owned())
}

pub(crate) fn download_plan(system: &str) -> Plan {
    let mut command = Command::new("/usr/bin/xcodebuild");
    command.args(["-downloadPlatform", "iOS", "-buildVersion", system]);
    Plan { command, needed: ROOM, disk: "/Library/Developer/CoreSimulator".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, family: &str, min: u32) -> String {
        format!(
            r#"{{"identifier": "t.{name}", "name": "{name}", "productFamily": "{family}", "minRuntimeVersion": {min}}}"#
        )
    }

    fn names(systems: &[SimulatorSystem]) -> Vec<(&str, Option<u64>, Vec<&str>)> {
        let models = |system: &'_ SimulatorSystem| -> Vec<_> { system.models.iter().map(|it| it.name.len()).collect() };
        assert!(systems.iter().all(|system| models(system).iter().all(|len| *len > 0)));
        systems
            .iter()
            .map(|it| (it.id.as_str(), it.size, it.models.iter().map(|model| model.name.as_str()).collect()))
            .collect()
    }

    /// 同一个版本的两份系统合成一个；手表和装不了 app 的系统不列。
    #[test]
    fn merges_the_downloaded_systems_by_version() {
        let (duo, phone, watch) = (device("Duo", "iPhone", 0), device("iPhone", "iPhone", 0), device("W", "Watch", 0));
        let json = format!(
            r#"{{"devicetypes": [], "runtimes": [
                {{"identifier": "a", "version": "27.2", "platform": "iOS", "isAvailable": true,
                  "supportedDeviceTypes": [{duo}]}},
                {{"identifier": "b", "version": "27.2", "platform": "iOS", "isAvailable": true,
                  "supportedDeviceTypes": [{phone}, {watch}, {phone2}]}},
                {{"identifier": "c", "version": "27.10", "platform": "iOS", "isAvailable": true,
                  "supportedDeviceTypes": [{phone}]}},
                {{"identifier": "d", "version": "26.0", "platform": "iOS", "isAvailable": false}},
                {{"identifier": "e", "version": "27.2", "platform": "watchOS", "isAvailable": true}}
            ]}}"#,
            phone2 = device("iPad", "iPad", 0),
        );
        let systems = downloaded(&serde_json::from_str(&json).unwrap());
        assert_eq!(names(&systems), [("27.10", None, vec!["iPhone"]), ("27.2", None, vec!["iPhone", "iPad", "Duo"])]);
        assert!(systems.iter().all(|system| system.downloaded));
    }

    /// 测试版、安装包、这个 Xcode 或这种 CPU 用不了的不列；同一个版本取小的那份；机型按支持的版本筛。
    #[test]
    fn lists_what_this_xcode_can_download() {
        let entry = |name: &str, version: &str, size: u64, rest: &str| {
            format!(
                r#"{{"name": "{name}", "platform": "com.apple.platform.iphoneos", "contentType": "cryptexDiskImage",
                    "fileSize": {size}, "simulatorVersion": {{"version": "{version}", "buildUpdate": "x"}}{rest}}}"#
            )
        };
        let index = format!(
            r#"{{"downloadables": [{}, {}, {}, {}, {}, {}, {{"name": "tvOS", "platform": "com.apple.platform.appletvos"}}]}}"#,
            entry("iOS 26.4", "26.4", 10, r#", "architectures": ["arm64", "x86_64"]"#),
            entry("iOS 26.4", "26.4", 8, r#", "architectures": ["arm64"]"#),
            entry("iOS 27.4 beta", "27.4", 9, ""),
            entry("iOS 16.4", "16.4", 6, r#", "hostRequirements": {"maxXcodeVersion": "26.99.0"}"#),
            entry("iOS 17.5", "17.5", 7, ""),
            entry("iOS 15.0", "15.0", 5, "").replace("cryptexDiskImage", "package"),
        );
        let devices = format!("[{}, {}]", device("New", "iPhone", 0x1a0000), device("Old", "iPad", 0x100000));
        let (index, devices) =
            (serde_json::from_str(&index).unwrap(), serde_json::from_str::<Vec<_>>(&devices).unwrap());
        let on = |arch| available(&index, &devices, "27.3", arch);
        let arm = [("26.4", Some(8), vec!["New", "Old"]), ("17.5", Some(7), vec!["Old"])];
        assert_eq!(names(&on("arm64")), arm);
        assert_eq!(on("x86_64")[0].size, Some(10));
    }
}
