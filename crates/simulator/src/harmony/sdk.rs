//! DevEco 里的程序、模拟器实例的列表和开着的模拟器。

use std::{
    env, io,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde::{Deserialize, de::DeserializeOwned};

use crate::{
    Turn,
    tool::{self, QUICK},
};

/// 找到的 DevEco Studio 或它的命令行工具。
#[derive(Clone)]
pub(super) struct Sdk {
    pub(super) emulator: PathBuf,
    hdc: PathBuf,
}

/// 一个模拟器实例。
#[derive(Debug, PartialEq, Eq, Deserialize)]
pub(super) struct Instance {
    pub(super) name: String,
    #[serde(rename = "isRunning")]
    running: String,
    #[serde(rename = "os.osVersion", default)]
    version: String,
}

impl Instance {
    pub(super) fn is_on(&self) -> bool {
        self.running == "true"
    }

    /// 系统和版本，去掉后面括号里的 API 版本。
    pub(super) fn system(&self) -> &str {
        system_name(&self.version)
    }
}

/// 屏幕现在的样子。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Display {
    /// 手机竖着时的像素尺寸；共享内存里的画面一直是竖着的，手机横过来时内容横躺在里面。
    pub(super) panel: (u32, u32),
    pub(super) turn: Turn,
    /// 亮着。
    pub(super) lit: bool,
}

impl Display {
    /// 屏幕正着看时的像素尺寸。
    pub(super) fn size(self) -> (u32, u32) {
        if self.turn.swaps_sides() { (self.panel.1, self.panel.0) } else { self.panel }
    }
}

const HDC: &str = if cfg!(windows) { "hdc.exe" } else { "hdc" };
const EMULATOR: &str = if cfg!(windows) { "Emulator.exe" } else { "Emulator" };
/// 用户放进 PATH 的目录最多在安装目录下面这么多层：`sdk/default/openharmony/toolchains`。
const PATH_DEPTH: usize = 4;

impl Sdk {
    /// 依次按环境变量、PATH 里的目录、DevEco Studio 的默认位置找。从程序坞打开的 app 没有用户在 shell 里设的环境变量，
    /// 靠 PATH。
    pub(super) fn find() -> Option<Self> {
        let set = |name| env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        let default = if cfg!(windows) {
            set("ProgramFiles").map(|dir| dir.join("Huawei").join("DevEco Studio"))
        } else {
            Some("/Applications/DevEco-Studio.app/Contents".into())
        };
        let path = tool::search_path();
        set("DEVECO_SDK_HOME")
            .and_then(|sdk| Some(sdk.parent()?.to_owned()))
            .and_then(|root| Self::at(&root))
            .or_else(|| env::split_paths(&path).find_map(|dir| dir.ancestors().take(PATH_DEPTH + 1).find_map(Self::at)))
            .or_else(|| Self::at(&default?))
    }

    /// 装在 `root` 的 DevEco Studio 或者命令行工具，两样放模拟器的目录不一样。
    fn at(root: &Path) -> Option<Self> {
        let hdc = root.join("sdk/default/openharmony/toolchains").join(HDC);
        let emulator =
            ["emulator", "tools/emulator"].map(|dir| root.join(dir).join(EMULATOR)).into_iter().find(|it| it.is_file());
        Some(Self { emulator: emulator?, hdc }).filter(|sdk| sdk.hdc.is_file())
    }

    /// 对 hdc 里的 `serial` 跑 hdc。
    pub(super) fn hdc(&self, serial: &str) -> Command {
        let mut command = Command::new(&self.hdc);
        command.args(["-t", serial]);
        command
    }

    /// 在模拟器里跑一行 shell，返回它说的话。跑没跑成只能从话里看，hdc 不带回退出码。
    pub(super) fn shell(&self, serial: &str, line: &str) -> io::Result<String> {
        said(self.hdc(serial).args(["shell", line]), QUICK)
    }

    /// 这个用户的实例。
    pub(super) fn instances(&self) -> io::Result<Vec<Instance>> {
        json_list(&tool::text(Command::new(&self.emulator).args(["-list", "-details"]), QUICK)?)
    }

    /// hdc 连得上的模拟器在 hdc 里的编号和实例名。
    pub(super) fn online(&self) -> io::Result<Vec<(String, String)>> {
        Ok(emulators(&said(Command::new(&self.hdc).args(["list", "targets", "-v"]), QUICK)?)
            .into_iter()
            .filter_map(|serial| {
                // 刚起来、正在关的问不到名字。
                let name = self.shell(&serial, "param get ohos.qemu.hvd.name").ok()?.trim().to_owned();
                Some((serial, name))
            })
            .collect())
    }

    /// 开着的 `name` 在 hdc 里的编号。
    pub(super) fn serial(&self, name: &str) -> io::Result<String> {
        self.online()?
            .into_iter()
            .find(|(_, online)| online == name)
            .map(|(serial, _)| serial)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, format!("{name} is not running")))
    }

    pub(super) fn booted(&self, serial: &str) -> bool {
        self.shell(serial, "param get bootevent.boot.completed").is_ok_and(|value| value.trim() == "true")
    }

    pub(super) fn display(&self, serial: &str) -> io::Result<Display> {
        display(&self.shell(serial, "hidumper -s DisplayManagerService -a -a")?)
            .ok_or_else(|| io::Error::other("cannot read the simulator's screen size"))
    }
}

/// 跑完 hdc 命令，返回它说的话；hdc 自己做不成时照样成功退出，只在输出里说。
pub(super) fn said(command: &mut Command, timeout: Duration) -> io::Result<String> {
    let said = tool::text(command, timeout)?;
    match said.trim_start().strip_prefix("[Fail]") {
        Some(why) => Err(io::Error::other(format!("hdc failed: {}", why.lines().next().unwrap_or_default()))),
        None => Ok(said),
    }
}

/// `HarmonyOS 7.0.0(26.0.1)` 去掉括号里的 API 版本。
pub(super) fn system_name(version: &str) -> &str {
    version.split('(').next().unwrap_or_default().trim()
}

/// `Emulator` 列出的东西：一个 JSON 数组，前面可能有几行别的话；一个也没有时是 `[Empty]`。
pub(super) fn json_list<T: DeserializeOwned>(said: &str) -> io::Result<Vec<T>> {
    let json: String = said.lines().skip_while(|line| line.trim() != "[").collect();
    if json.is_empty() { Ok(Vec::new()) } else { Ok(serde_json::from_str(&json)?) }
}

/// `hdc list targets -v` 里连得上的模拟器；真机的编号不是本机的端口。
fn emulators(targets: &str) -> Vec<String> {
    targets
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|words| words.contains(&"Connected") && words[0].starts_with("127.0.0.1:"))
        .map(|words| words[0].to_owned())
        .collect()
}

/// `hidumper -s DisplayManagerService -a -a` 说的主屏。
fn display(dump: &str) -> Option<Display> {
    let value = |name| dump.lines().find_map(|line| line.strip_prefix(name)).map(str::trim);
    let turn = match value("ScreenRotation:")? {
        "90" => Turn::Right,
        "180" => Turn::Half,
        "270" => Turn::Left,
        _ => Turn::None,
    };
    let bounds: Vec<u32> =
        value("PhyBounds<L,T,W,H>:")?.split(',').filter_map(|number| number.trim().parse().ok()).collect();
    let [_, _, width, height] = bounds[..] else { return None };
    // 0 是亮着，3 是熄了。
    let lit = value("ScreenPowerState:") != Some("3");
    Some(Display { panel: (width, height), turn, lit })
}

/// 本机的 `port` 上没有模拟器：它只在 127.0.0.1 上听。
pub(super) fn is_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// 给新起的模拟器用的 hdc 端口，在它认的范围里挑。
pub(super) fn free_port() -> io::Result<u16> {
    (10000..=16555)
        // 有程序在所有地址上听着时也绑得上，但连得上。
        .find(|&port| is_free(port) && TcpStream::connect(("127.0.0.1", port)).is_err())
        .ok_or_else(|| io::Error::other("no free port for the simulator between 10000 and 16555"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn lists_the_instances_after_other_talk() {
        let said = r#"Config file not found: /nowhere
[
    {
        "hw.hdc.port": "notset",
        "isRunning": "true",
        "name": "Mate 90 Pro",
        "os.osVersion": "HarmonyOS 7.0.0(26.0.1)"
    },
    { "isRunning": "false", "name": "Pad" }
]
"#;
        let found: Vec<Instance> = json_list(said).unwrap();
        let read: Vec<_> = found.iter().map(|it| (it.name.as_str(), it.system(), it.is_on())).collect();
        assert_eq!(read, [("Mate 90 Pro", "HarmonyOS 7.0.0", true), ("Pad", "", false)]);
        assert!(json_list::<Instance>("[Empty]\n").unwrap().is_empty());
        assert!(json_list::<Instance>("[\n{\n").is_err());
    }

    /// 真机、连不上的模拟器不算。
    #[test]
    fn only_connected_emulators_are_listed() {
        let targets = "127.0.0.1:15189\t\tTCP\tOffline\tlocalhost\thdc\n127.0.0.1:15990\t\tTCP\tConnected\tlocalhost\thdc\n\
                       7001005458323933328a\t\tUSB\tConnected\tlocalhost\thdc\n";
        assert_eq!(emulators(targets), ["127.0.0.1:15990"]);
        assert_eq!(emulators("[Empty]\n"), [""; 0]);
    }

    /// 横着时主屏的尺寸对调过来，面板的不变。
    #[test]
    fn reads_the_panel_and_how_it_is_turned() {
        let dump = |rotation: &str, power: u8| {
            format!(
                "ScreenPowerState:             {power}\nScreenRotation:               {rotation}\n\
                 Bounds<L,T,W,H>:              0, 0, 2832, 1280, \nPhyBounds<L,T,W,H>:           0, 0, 1280, 2832, \n"
            )
        };
        let turned = display(&dump("90", 0)).unwrap();
        assert_eq!(turned, Display { panel: (1280, 2832), turn: Turn::Right, lit: true });
        assert_eq!(turned.size(), (2832, 1280));
        let off = display(&dump("0", 3)).unwrap();
        assert_eq!(off, Display { panel: (1280, 2832), turn: Turn::None, lit: false });
        assert_eq!(off.size(), (1280, 2832));
        assert_eq!(display("no displays"), None);
    }

    /// 命令行工具和 DevEco Studio 放模拟器的目录不一样；少一样都不算。
    #[test]
    fn finds_both_layouts() {
        let root = env::temp_dir().join(format!("runode-deveco-{}", std::process::id()));
        let touch = |file: PathBuf| {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        };
        let [tools, studio] = ["tools-only", "Studio"].map(|name| root.join(name));
        touch(tools.join("emulator").join(EMULATOR));
        let lacks_hdc = Sdk::at(&tools).is_none();
        for dir in [&tools, &studio] {
            touch(dir.join("sdk/default/openharmony/toolchains").join(HDC));
        }
        touch(studio.join("tools/emulator").join(EMULATOR));
        let found = [&tools, &studio].map(|dir| Sdk::at(dir).map(|sdk| sdk.emulator));
        fs::remove_dir_all(&root).unwrap();
        assert!(lacks_hdc);
        assert_eq!(
            found,
            [tools.join("emulator").join(EMULATOR), studio.join("tools/emulator").join(EMULATOR)].map(Some)
        );
    }
}
