//! 新建鸿蒙模拟器时能挑的系统和机型，都用 DevEco 的 `Emulator` 查、建、删和下载。

use std::{
    env, io,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

use runode_types::simulator::{SimulatorModel, SimulatorSystem};
use serde::Deserialize;

use super::{
    found,
    sdk::{self, Sdk},
};
use crate::{
    download::Plan,
    tool::{self, QUICK},
};

/// 手机和平板的设备类型；手表、电视、电脑的不列。
const TYPES: [&str; 5] = ["phone", "foldable", "widefold", "triplefold", "tablet"];
/// 下载一个镜像要留出的字节数：压缩包两 GB 多，解开后将近五 GB。
const ROOM: u64 = 8_000_000_000;
const CREATE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Image {
    device_type: String,
    os_version: String,
    downloaded: String,
}

pub(crate) fn systems(downloadable: bool) -> io::Result<Vec<SimulatorSystem>> {
    let sdk = found()?;
    let mut images = Command::new(&sdk.emulator);
    images.arg("-imageList");
    if !downloadable {
        images.args(["-downloaded", "true"]);
    }
    let images = sdk::json_list(&tool::text(&mut images, QUICK)?)?;
    let profiles = tool::text(Command::new(&sdk.emulator).arg("-screenProfileList"), QUICK)?;
    Ok(listed(images, &profiles))
}

/// `images` 从新到旧排着。同一版系统只有 API 版本不同的几份，没下载过的只留最新的。
fn listed(images: Vec<Image>, profiles: &str) -> Vec<SimulatorSystem> {
    let mut systems: Vec<SimulatorSystem> = Vec::new();
    let (downloaded, rest): (Vec<_>, Vec<_>) = images
        .into_iter()
        .filter(|image| TYPES.contains(&image.device_type.as_str()))
        .partition(|image| image.downloaded == "true");
    for image in downloaded.into_iter().chain(rest) {
        let name = sdk::system_name(&image.os_version).to_owned();
        let downloaded = image.downloaded == "true";
        if !downloaded && systems.iter().any(|known| known.name == name && known.detail == image.device_type) {
            continue;
        }
        systems.push(SimulatorSystem {
            id: format!("{}/{}", image.device_type, image.os_version),
            models: models(profiles, &image.device_type),
            name,
            detail: image.device_type,
            downloaded,
            size: None,
        });
    }
    systems
}

/// `Emulator -screenProfileList` 里 `device_type` 的机型：每种的第一行以类型开头，别的行缩进着。
fn models(profiles: &str, device_type: &str) -> Vec<SimulatorModel> {
    let mut current = "";
    let mut models = Vec::new();
    for line in profiles.lines() {
        let Some((kind, name)) = line.split_once("- ") else { continue };
        if !kind.trim().is_empty() {
            current = kind.trim();
        }
        if current.eq_ignore_ascii_case(device_type) {
            models.push(SimulatorModel { id: name.trim().to_owned(), name: name.trim().to_owned() });
        }
    }
    models
}

/// `SimulatorSystem::id` 里的设备类型和系统版本。
fn parts(system: &str) -> io::Result<(&str, &str)> {
    system.split_once('/').ok_or_else(|| io::Error::other(format!("no HarmonyOS system {system}")))
}

pub(crate) fn create(name: &str, system: &str, model: &str) -> io::Result<String> {
    let sdk = found()?;
    let (device_type, version) = parts(system)?;
    if sdk.instances()?.iter().any(|instance| instance.name == name) {
        return Err(io::Error::other(format!("there is a simulator named {name} already")));
    }
    let model_args = ["-deviceType", device_type, "-osVersion", version, "-screenProfile", model];
    change(&sdk, [["-create", name].as_slice(), &model_args].concat(), name, true).map_err(|err| {
        // 它列得出华为新加的机型，自己带的机型表里却还没有。
        if err.to_string().contains("Unknown ScreenProfile") {
            return io::Error::other(format!(
                "this version of DevEco cannot create a {model} yet: pick another model or update DevEco"
            ));
        }
        err
    })?;
    Ok(name.to_owned())
}

pub(super) fn delete(sdk: &Sdk, name: &str) -> io::Result<()> {
    change(sdk, vec!["-delete", name, "-force"], name, false)
}

/// 用 `Emulator` 建或删实例 `name`，之后它在不在要和 `exists` 一样。做不成时 `Emulator` 照样成功退出，只在输出里说。
fn change(sdk: &Sdk, args: Vec<&str>, name: &str, exists: bool) -> io::Result<()> {
    let output = tool::output(Command::new(&sdk.emulator).args(args), Stdio::null(), CREATE_TIMEOUT)?;
    if sdk.instances()?.iter().any(|instance| instance.name == name) == exists {
        return Ok(());
    }
    let said = [output.stdout, output.stderr].concat();
    Err(io::Error::other(String::from_utf8_lossy(&said).split_whitespace().collect::<Vec<_>>().join(" ")))
}

pub(crate) fn download_plan(system: &str) -> io::Result<Plan> {
    let sdk = found()?;
    let (device_type, version) = parts(system)?;
    let mut command = Command::new(&sdk.emulator);
    // 不带 `-force`：它会替用户同意协议。
    command.args(["-install", "-deviceType", device_type, "-osVersion", version]);
    Ok(Plan { command, needed: ROOM, disk: env::home_dir().unwrap_or_else(|| PathBuf::from("/")) })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILES: &str =
        "2in1  - MateBook Pro\nFoldable  - Mate X8\n  - Mate X7\nPhone  - Mate 90 Pro\n  - Mate 90\n";

    #[test]
    fn reads_the_models_of_a_device_type() {
        let names = |kind| models(PROFILES, kind).into_iter().map(|model| model.name).collect::<Vec<_>>();
        assert_eq!(names("phone"), ["Mate 90 Pro", "Mate 90"]);
        assert_eq!(names("foldable"), ["Mate X8", "Mate X7"]);
        assert!(names("tablet").is_empty());
    }

    /// 下载过的排前面；没下载过的里，同一版系统只留最新的那份，手表和电脑的不列。
    #[test]
    fn lists_the_newest_image_of_each_system() {
        let image = |device_type: &str, version: &str, downloaded: &str| Image {
            device_type: device_type.into(),
            os_version: version.into(),
            downloaded: downloaded.into(),
        };
        let images = vec![
            image("foldable", "HarmonyOS 7.0.0(26.0.1)", "false"),
            image("phone", "HarmonyOS 7.0.0(26.0.1)", "true"),
            image("2in1", "HarmonyOS 7.0.0(26.0.1)", "false"),
            image("phone", "HarmonyOS 7.0.0(26.0.0)", "false"),
            image("foldable", "HarmonyOS 7.0.0(26.0.0)", "false"),
            image("phone", "HarmonyOS 6.1.1(24)", "false"),
        ];
        let systems = listed(images, PROFILES);
        let listed: Vec<_> =
            systems.iter().map(|it| (it.id.as_str(), it.name.as_str(), it.downloaded, it.models.len())).collect();
        let expected = [
            ("phone/HarmonyOS 7.0.0(26.0.1)", "HarmonyOS 7.0.0", true, 2),
            ("foldable/HarmonyOS 7.0.0(26.0.1)", "HarmonyOS 7.0.0", false, 2),
            ("phone/HarmonyOS 6.1.1(24)", "HarmonyOS 6.1.1", false, 2),
        ];
        assert_eq!(listed, expected);
    }
}
