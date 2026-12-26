//! 手机模拟器：装了哪些、开没开，以及交给它们办的事。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 模拟器是哪家的。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimulatorPlatform {
    Ios,
    Android,
    Harmony,
}

impl SimulatorPlatform {
    /// 给人看的系统名。
    pub fn system_name(self) -> &'static str {
        match self {
            Self::Ios => "iOS",
            Self::Android => "Android",
            Self::Harmony => "HarmonyOS",
        }
    }
}

/// 一台电脑上的哪一台模拟器，开着关着都不变。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SimulatorId {
    pub platform: SimulatorPlatform,
    /// iOS 是 UDID，Android 是 AVD 的名字，鸿蒙是实例的名字。
    pub id: String,
}

/// 一台模拟器。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Simulator {
    #[serde(flatten)]
    pub id: SimulatorId,
    /// 给人看的名字。
    pub name: String,
    /// 系统和版本，比如 `iOS 27.3`；查不到时为空。
    pub system: String,
    pub state: SimulatorState,
    /// Xcode 自动建的、从没开过。别的平台总是 false。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unused: bool,
    /// 开着，但 Runode 看不了也操作不了：别的程序用它自己的目录或 adb 服务开的，或者是手表、电视。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub out_of_reach: bool,
}

/// 新建模拟器时能挑的一个系统。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulatorSystem {
    /// iOS 是版本号，Android 是 SDK 里的包名，鸿蒙是 `设备类型/系统版本`。
    pub id: String,
    /// 系统和版本，比如 `iOS 27.3`。
    pub name: String,
    /// 同一版系统分几种时是哪一种：Android 是 API 级别和镜像的种类，鸿蒙是设备类型；iOS 的为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// 已经在这台电脑上，不用再下载。
    pub downloaded: bool,
    /// 要下载多少字节；下载过的、查不到的为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// 这个系统上能建的机型，新的排前面。
    pub models: Vec<SimulatorModel>,
}

/// 一种机型。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulatorModel {
    pub id: String,
    pub name: String,
}

/// 对一个系统的下载做什么。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum SimulatorDownloadStep {
    /// 开始下载；已经在下载的照旧。`agreed` 是用户看过并同意了的许可协议的全文，几份接在一起。
    Start {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        agreed: String,
    },
    /// 看下到哪了。
    Check,
    Cancel,
}

/// 一个系统下载得怎么样了。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SimulatorDownload {
    /// 没在下载，没下载过，或者取消了。
    Idle,
    /// `percent` 在还说不出进度时为空。
    Running {
        percent: Option<u8>,
    },
    /// 要用户先同意许可协议。`text` 是还没同意过的那几份的全文，同意以后原样加进 `Start` 的 `agreed`。
    License {
        text: String,
    },
    /// 磁盘放不下：要留出 `needed` 字节，只有 `free` 字节。
    NoRoom {
        needed: u64,
        free: u64,
    },
    Failed {
        reason: String,
    },
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimulatorState {
    Shutdown,
    /// 正在开机，还不能操作。
    Booting,
    Booted,
}

/// 机身上的按键和手势。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimulatorButton {
    Home,
    /// iOS 没有。
    Back,
    /// 最近任务。
    AppSwitcher,
    /// 电源键：亮着时锁屏，熄着时点亮。
    Power,
    VolumeUp,
    VolumeDown,
    /// 逆时针转 90 度。
    Rotate,
}

/// 对一台模拟器做的一件事。`Boot` 不管它开没开，`Delete` 要它关着，别的都要它开着。坐标是截图里的像素，左上角是 (0, 0)。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SimulatorAction {
    /// 开机，等到能操作为止；已经开着时什么都不做。
    Boot,
    Shutdown,
    /// 删掉，连同里面的 app 和数据。
    Delete,
    /// 装这台电脑上的一个 app：iOS 是 `.app` 目录或 `.ipa`，Android 是 `.apk`，鸿蒙是 `.hap`。
    Install {
        path: PathBuf,
    },
    /// 打开装好的 app：iOS 是 bundle id，Android 是包名，鸿蒙是 bundle name。
    Launch {
        app: String,
    },
    Tap {
        x: u32,
        y: u32,
    },
    Swipe {
        from: (u32, u32),
        to: (u32, u32),
        duration_ms: u32,
    },
    /// 往有焦点的输入框里打字。
    Type {
        text: String,
    },
    Press {
        button: SimulatorButton,
    },
    /// 截一张 PNG 写到这台电脑上的 `path`。
    Screenshot {
        path: PathBuf,
    },
}

/// 屏幕上的一个界面元素，来自系统给辅助工具的那棵树。坐标是截图里的像素，滚到屏幕外面的可以是负的。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulatorElement {
    /// 在树里的第几层，最外层是 0。一棵树按先父后子排成一列，某个元素的父元素是它前面最近的浅一层的那个。
    pub depth: u32,
    /// 是什么，用系统自己的叫法，如 iOS 的 `Button`、Android 的 `ImageButton`、鸿蒙的 `Text`。
    pub kind: String,
    /// 开发者给的标识：iOS 的 accessibility identifier，Android 的 resource id，鸿蒙的组件 id。没有时为空。
    pub id: String,
    /// 读给人听的名字，没有时为空。
    pub label: String,
    /// 输入框里的字、开关的 0 和 1 这类现在的值，没有时为空。
    pub value: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub enabled: bool,
    pub focused: bool,
}
