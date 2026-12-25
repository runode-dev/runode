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

/// 对一台模拟器做的一件事。除 `Boot` 外都要它开着。坐标是截图里的像素，左上角是 (0, 0)。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SimulatorAction {
    /// 开机，等到能操作为止；已经开着时什么都不做。
    Boot,
    Shutdown,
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
