//! 控制消息：前端发给宿主的 `ClientMsg` 和宿主发给前端的 `HostMsg`，编成 JSON 放在
//! `FrameKind::Control` 帧里，带着 `type` 字段区分种类。
//!
//! 新旧两边之间什么改动读得懂：
//! - 对面多发了自己不认识的字段：忽略，照常读。
//! - 新加的字段带 `#[serde(default)]`：旧的一方发来的消息里没有它，按默认值读。
//! - 新加的字段是必填的（没有 `#[serde(default)]`）：旧的一方发来的这条消息解析失败。
//! - 新加的消息种类、新加的 `ClientKind`、`GoodbyeReason`、`HandoffRefusal`：旧的一方读成
//!   `Unknown`，能回一句「不认识」或者照常断开，而不是整条读不了；其他枚举（`AttachMode` 等）
//!   新加的取值读不了，整条消息解析失败。
//!
//! 所以加字段时带上 `#[serde(default)]`；改了已有消息的含义、新加必填字段或者新加枚举取值
//! （上面能读成 `Unknown` 的除外）时，加 `PROTOCOL_VERSION`。
//!
//! 升级时新版本的宿主要从旧宿主手里接过会话（`ClientKind::Successor`、`ClientMsg::Handoff`），
//! 而旧宿主可能是任何一个已经发布过的版本，所以下面这些永远冻结，加 `PROTOCOL_VERSION` 也不能改：
//! - 帧头的格式，以及交接时传描述符的消息头（`runode_terminal` 的 `fd_passing`：
//!   小端 u32 字节数加小端 u32 描述符个数）。
//! - `ClientMsg::Hello`、`HostMsg::Welcome`、`HostMsg::Incompatible`，以及交接用的
//!   `ClientMsg::Handoff`、`HandoffReady`、`HandoffAbort`、`HandoffDone`、
//!   `HostMsg::HandoffRefused`、`HandoffBegin`、`Goodbye` 和它们用到的 `HandoffRefusal`、
//!   `GoodbyeReason`：已有字段的名字、类型和含义都不改，以后只能加带 `#[serde(default)]` 的字段；
//!   `HandoffRefusal`、`GoodbyeReason` 可以加新的取值，旧的一方读成 `Unknown`。交接时旧宿主要
//!   给不同版本的前端发 `Goodbye { Handoff }`，前端也要和不同版本的宿主谈握手。
//! - `Hello` 里 `client` 是 `ClientKind::Successor` 的连接，宿主不比对协议版本，照样回
//!   `Welcome`；之后只认交接用的消息。新宿主据此能和协议版本不同的旧宿主谈交接。
//! - 交接时一条描述符消息里数据的编法和 `HandoffPart` 的格式；格式有自己的版本号
//!   `HANDOFF_FORMAT`。
//!
//! `handoff_compat` 测试里存着格式 1 的样例，永远要读得了。

use std::{ffi::OsString, fmt, path::PathBuf, sync::Arc};

pub use runode_types::{
    agent::Conversation,
    session::{InvalidSessionId, SessionId},
    shell::{FinishedCommand, ShellProfile, ShellProfileKind},
};
use runode_types::{
    clipboard::ClipboardAccess,
    container::{ContainerReply, ContainerRequest},
    grid::GridSize,
    session::SessionMeta,
    settings::TermSettings,
    shell::{IntegrationMode, ShellNames},
    simulator::{
        Simulator, SimulatorAction, SimulatorDownload, SimulatorDownloadStep, SimulatorElement, SimulatorId,
        SimulatorPlatform, SimulatorSystem,
    },
};
use serde::{Deserialize, Serialize};

use crate::{
    git::{GitBranch, GitFileDiff, GitRequest, GitStatus},
    layout::WindowLayout,
    push::{ApnsEnv, PushService},
    tasks::TaskSource,
    todo::{Outcome, Schedule, ScheduleRunRecord, Todo, TodoSpec, When},
};

/// 是哪一次构建，由版本号和构建时的标识拼成，宿主和前端各自报。快照格式还没有兼容保证，
/// 两边的构建一样才用快照，否则退回 VT 重放。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BuildId(pub String);

/// 前端的种类，`Hello` 里自报，宿主不核实：宿主按它拦的请求只防误用，不防同一个用户冒充的程序。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Desktop,
    Cli,
    Tui,
    Mobile,
    /// 要接手会话的新版本宿主（`runode --host --take-over`）。宿主对它不比对协议版本，照样回
    /// `Welcome`，见本模块文档里冻结的规则；这条连接接着发 `ClientMsg::Handoff`。
    Successor,
    /// 比自己新的一方才有的种类。旧宿主照样读得了 `Hello`，能按协议版本回 `Incompatible`。
    #[serde(other)]
    Unknown,
}

/// 前端能做什么。缺的项按不能读。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Caps {
    /// 能解宿主这个构建编的快照（`AttachMode::Snapshot`），即自己也跑着同一个 libghostty。
    pub snapshot: bool,
    /// 自己跑着一份 VT，能接 VT 重放（`AttachMode::VtReplay`）。
    pub vt_replay: bool,
    /// 能自己留着 shell 集成报告的东西：宿主把它从 `SessionMeta` 拆出来放进 `HostMsg::Attached::shell`，
    /// 之后只在变了时随 `HostMsg::Meta::shell` 再带。为假时宿主照旧每次整份放在 `meta` 里。
    pub shell_report: bool,
}

/// 连上会话时要什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachMode {
    /// 先给一份快照（`FrameKind::Snapshot` 帧，以 `HostMsg::SnapshotEnd` 结束），再接着给 PTY
    /// 输出。界面上的 VT 解出快照后接着喂输出，和宿主那份一模一样。
    Snapshot,
    /// 构建不一样时的兜底：快照帧里放的是重画当前屏幕的 VT 序列，喂给一份新的 VT 后大致
    /// 复原，回滚历史、DECSC 存的光标等会丢。
    VtReplay,
    /// 不要屏幕内容，只要 `HostMsg::Meta` 这些状态，命令行列会话时用。
    MetaOnly,
}

/// 前端发给宿主的消息。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// 连上后的第一条消息。宿主回 `HostMsg::Welcome`，协议版本对不上时回 `Incompatible`（`client`
    /// 是 `ClientKind::Successor` 时不比对）。
    /// `session` 是发消息的程序自己所在的会话（在 runode 的终端里跑的命令行带上它），宿主据此
    /// 记下是谁在操作别的会话。
    Hello {
        protocol: u32,
        build: BuildId,
        client: ClientKind,
        #[serde(default)]
        caps: Caps,
        #[serde(default)]
        session: Option<SessionId>,
        /// 前端所在设备的名字（桌面填机器名），给别的前端看「尺寸由谁控制」
        /// （`HostMsg::SizeOwner`）。没有时宿主不替它编名字。
        #[serde(default)]
        device: Option<String>,
    },
    /// 要所有会话的列表，宿主回 `SessionList`。
    ListSessions,
    /// 新开一个会话。`req` 是前端自己编的号，宿主回 `Spawned` 时带回来。开好的会话不会自动
    /// 连上，前端接着发 `Attach`。
    Spawn {
        req: u32,
        size: GridSize,
        cwd: Option<PathBuf>,
        /// `cwd` 不是目录（删掉了、卷没挂上）时改从这里开，也不是目录时从家目录。前端不在自己的线程上
        /// 查目录，网络卷挂死时卡住的是宿主开会话的线程。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_cwd: Option<PathBuf>,
        integration: IntegrationMode,
        /// 现在就启动 shell；为假时只开好伪终端，等 `Start`。
        #[serde(default = "yes")]
        start: bool,
        /// 要启动的程序，为空时用用户的 `$SHELL`。
        #[serde(default)]
        shell: Option<String>,
        /// 宿主还没收到过 `SetTheme` 时这个会话的 VT 一开始套的主题，比如配置还没加载完就
        /// 提前开的会话用前端自己读到的配置；收到过时一律用宿主当前的主题。
        #[serde(default)]
        settings: Option<TermSettings>,
        /// shell 出了提示符后接回这场 agent 的对话，恢复窗口时用；接不回的什么都不打。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume: Option<Conversation>,
    },
    /// 启动 `Spawn` 时 `start` 为假的会话的 shell；已经启动过时什么都不做。启动不了时宿主在
    /// 这个会话的输出流里发 `HostMsg::Exited`。
    Start { id: SessionId, integration: IntegrationMode },
    /// 连上一个会话，宿主回 `Attached`。`size` 是前端视图的尺寸，宿主按它改会话的尺寸；
    /// 只看状态（`MetaOnly`）的不带。
    Attach { id: SessionId, size: Option<GridSize>, mode: AttachMode },
    /// 不再看这个会话；会话照旧跑着。
    Detach { id: SessionId },
    /// 前端视图的尺寸变了。宿主改好 PTY 和自己的 VT 后，在输出流里发 `Resized`，前端到那里
    /// 才改自己的 VT。
    Resize { id: SessionId, size: GridSize },
    /// 这个会话在前端是不是当前看着的，宿主据此决定发不发通知。
    Focus { id: SessionId, focused: bool },
    /// ⌘K 清屏。宿主在 VT 回到 ground 时往输出流里插清屏的序列，两份 VT 一起清。
    ClearScreen { id: SessionId },
    /// 结束会话：关掉它的 PTY，进程收到 SIGHUP。
    Kill { id: SessionId },
    /// 换主题：默认颜色、调色板、光标样式和回滚上限，之后新开的会话也用它。宿主应用到自己的
    /// VT 后，在每个会话的输出流里发带着这份设置的 `ThemeApplied`，连着的前端到那里才应用，
    /// 不管是不是自己发的。
    SetTheme { settings: TermSettings },
    /// 改宿主的选项：终端里的程序读写剪贴板（OSC 52）的规矩。
    SetOptions {
        /// 必填字段，宿主不看它，前端一律发 false。
        record_history: bool,
        #[serde(default)]
        clipboard: ClipboardAccess,
    },
    /// 读会话屏幕上的文字，宿主回 `ScreenText`。`lines` 为 `None` 时是当前一屏，否则是从最后
    /// 一个有字的行往上这么多屏幕行，含回滚历史；最上面是终端软折下来的半截时往上补到那一行的
    /// 开头，最多补一屏高。`command` 为 `Some(n)` 时不看 `lines`，读倒数第 n 条命令（1 是最近
    /// 一条）的输出，要 shell 集成标出的提示符。给了 `req` 时，宿主回的 `ScreenText` 和读不了时的
    /// `Error` 都带着它；不给时都不带，前端只能按会话认。
    ReadScreen {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        req: Option<u32>,
        id: SessionId,
        lines: Option<u32>,
        #[serde(default)]
        command: Option<u32>,
    },
    /// 给会话里的程序发控制键，按宿主那份 VT 当前的模式（应用光标键、Kitty 键盘协议等）编码后
    /// 写进去，回 `Done`。`keys` 每项是一个键的写法：`ctrl-c`、`up`、`f5`、`down*3` 这类。
    SendKeys { req: u32, id: SessionId, keys: Vec<String> },
    /// 往会话里粘贴一段文字，程序开着括号粘贴模式（mode 2004）时套上括号，回 `Done`。
    Paste { req: u32, id: SessionId, text: String },
    /// 把 `path` 照会话前台 shell 的写法转义（`Quoting::escape`），后面跟一个空格，当粘贴打进会话，回 `Done`。
    /// 只在 `HostMsg::Welcome` 的 `paste_path` 为真时发。
    PastePath { req: u32, id: SessionId, path: PathBuf },
    /// 要 app 里各个终端摆在哪，宿主转给界面，回 `HostMsg::Layout`。问过的连接之后在布局变了时
    /// 收到 `HostMsg::LayoutChanged`。没有界面连着时宿主照自己手里的布局回；界面自己发时也回宿主手里
    /// 的布局，不转给界面。
    Layout { req: u32 },
    /// 界面里的布局变了（开关窗口、工作区、标签、分屏，换了焦点、调了分屏大小）。只有桌面的界面发，
    /// 不用回；宿主转成 `HostMsg::LayoutChanged` 告诉问过布局的连接。`windows` 是新的布局，宿主记下
    /// 它：没有界面连着时手机、命令行要的布局照它回，在工作区里开终端、新建工作区、改名也由宿主改它，
    /// 界面再连上时用 `Layout` 要回去。不带时宿主手里的布局不变。
    LayoutChanged {
        #[serde(default)]
        windows: Option<Vec<WindowLayout>>,
    },
    /// 界面办完了宿主转来的 `HostMsg::UiRequest`：`ui` 是那条请求的编号，`reply` 原样转给发请求
    /// 的一方。只有桌面的界面发。
    UiReply { ui: u64, reply: Box<HostMsg> },
    /// 在 app 里开一个新终端，宿主转给 app 的界面，回 `Opened`。`near` 是放在哪个会话的分屏
    /// 旁边，为空时放在最前面那个窗口当前的分屏旁边；`cwd` 为空时沿用旁边那个终端的目录。没有界面
    /// 连着时宿主自己开，放进宿主手里的布局里 `near` 所在的工作区（为空时最前面那个窗口当前的工作区），
    /// 一律开成排在最后的新标签；
    /// `focus` 为假时不切过去，不打断用户手上的事。`fold` 说新分屏一开出来折不折叠（只对分出的
    /// 分屏、卡片样式有用）：为空时按配置项 `agent-split-fold`，`from`（发这条命令的会话）里跑着
    /// agent 才折叠，要切过去的也不折叠；为真为假时照办。
    Open {
        req: u32,
        placement: Placement,
        #[serde(default)]
        near: Option<SessionId>,
        #[serde(default)]
        cwd: Option<PathBuf>,
        #[serde(default)]
        focus: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fold: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<SessionId>,
    },
    /// 在 app 里切到显示这个会话的分屏，激活它的窗口，回 `Done`。
    Reveal { req: u32, id: SessionId },
    /// 在 app 最前面的窗口里打开宿主这台电脑上的 `paths`（绝对路径）：文件夹各开成一个工作区，文件开在预览栏里，
    /// 窗口提到前面。宿主转给 app 的界面，回 `Done`；没有界面连着时回 `Error`。
    OpenPaths { req: u32, paths: Vec<PathBuf> },
    /// 在 app 里把会话 `id` 的分屏挪到会话 `near` 的分屏旁边，照 `placement` 放，宿主转给
    /// app 的界面，回 `Done`。`near` 为空时是最前面那个窗口当前的分屏。两个分屏要在同一个窗口里；分屏摆法
    /// 下 `near` 不能是 `id` 自己。`focus` 为假时不切过去。没有界面连着时回 `Error`。
    MovePane {
        req: u32,
        id: SessionId,
        placement: Placement,
        #[serde(default)]
        near: Option<SessionId>,
        #[serde(default)]
        focus: bool,
    },
    /// 在 app 里把会话 `a` 和 `b` 的分屏对调位置，宿主转给 app 的界面，回 `Done`。两个分屏要在同一个窗口
    /// 里，可以在不同的标签里。`focus` 为真时切到 `a`。没有界面连着时回 `Error`。
    SwapPanes {
        req: u32,
        a: SessionId,
        b: SessionId,
        #[serde(default)]
        focus: bool,
    },
    /// 列出宿主这台电脑上 `path` 这个目录里的子目录，回 `HostMsg::Dirs`；`path` 为空时列家目录。
    /// 手机新建工作区时一级级浏览电脑上的目录用它。宿主自己办，不转给界面。
    ListDirs {
        req: u32,
        #[serde(default)]
        path: Option<PathBuf>,
    },
    /// 在 app 最前面那个窗口里开一个目录是 `dir` 的工作区，宿主转给 app 的界面，回 `Opened`：新工作区
    /// 第一个终端的会话。窗口里已经有这个目录的工作区时不新建，回它当前标签里有焦点的那个分屏的会话。
    /// `focus` 为假时不切过去，不打断用户手上的事。`name` 是新工作区在侧栏里的名字，为空时按目录取；
    /// 已经有这个目录的工作区时不改它的名字。没有界面连着时宿主照样在自己手里的布局里办。
    OpenWorkspace {
        req: u32,
        dir: PathBuf,
        #[serde(default)]
        focus: bool,
        #[serde(default)]
        name: Option<String>,
    },
    /// 把第 `window` 个窗口里的第 `workspace` 个工作区改名为 `name`，序号和 `HostMsg::Layout` 里的一样，
    /// 从 1 开始。宿主转给 app 的界面（没有界面连着时自己改手里的布局），回 `Done`；没有这个工作区、
    /// `name` 去掉首尾空白后为空时回 `Error`。
    RenameWorkspace { req: u32, window: u32, workspace: u32, name: String },
    /// 列 `dir` 这个目录里能跑的命令（Makefile 的目标、package.json 的 scripts），回
    /// `HostMsg::Tasks`；`dir` 不是绝对路径、不是目录时回 `Error`。
    /// 宿主自己办，不转给界面。
    ListTasks { req: u32, dir: PathBuf },
    /// 列宿主这台机器上新建终端时可以挑的 shell，回 `HostMsg::Shells`。宿主自己办，不转给界面。
    ListShells { req: u32 },
    /// 列宿主这台机器上的手机模拟器，回 `HostMsg::Simulators`。`platforms_only` 时只查装了哪些平台的工具，不列
    /// 模拟器：列 Android 的会拉起 adb 的后台服务。宿主自己办，不转给界面。
    ListSimulators {
        req: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        platforms_only: bool,
    },
    /// 对宿主这台机器上的一台模拟器做一件事，办完回 `Done`；开机要等它能操作，可能要几分钟。宿主自己办，
    /// 不转给界面。
    Simulator { req: u32, simulator: SimulatorId, action: SimulatorAction },
    /// 读宿主这台机器上一台开着的模拟器屏幕上的界面元素，回 `HostMsg::SimulatorElements`。宿主自己办，不转给界面。
    ListSimulatorElements { req: u32, simulator: SimulatorId },
    /// 列宿主这台机器上新建 `platform` 的模拟器时能挑的系统和机型，回 `HostMsg::SimulatorSystems`。`downloadable` 时
    /// 连还没下载的一起列，要上网查。宿主自己办，不转给界面。
    ListSimulatorSystems {
        req: u32,
        platform: SimulatorPlatform,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        downloadable: bool,
    },
    /// 在宿主这台机器上新建一台叫 `name` 的模拟器，不开机，回 `HostMsg::SimulatorCreated`。`system` 和 `model` 是
    /// `SimulatorSystem`、`SimulatorModel` 的 `id`，系统要下载过。宿主自己办，不转给界面。
    CreateSimulator { req: u32, platform: SimulatorPlatform, name: String, system: String, model: String },
    /// 在宿主这台机器上下载 `system`（`SimulatorSystem` 的 `id`），马上回 `HostMsg::SimulatorDownload`；要知道后来怎么样，
    /// 隔一会儿再用 `Check` 问。没有人问也接着下载。宿主自己办，不转给界面。
    DownloadSimulatorSystem { req: u32, platform: SimulatorPlatform, system: String, step: SimulatorDownloadStep },
    /// 在 app 里打开宿主这台机器上的一台模拟器的画面，没开着的先开机，标题写 `name`。宿主转给 app 的界面，回
    /// `Done`；没有界面连着时回 `Error`。
    ShowSimulator { req: u32, simulator: SimulatorId, name: String },
    /// 向宿主这台机器上的容器和 Kubernetes 问一件事或者做一件事，办完回 `HostMsg::Containers`；`Watch` 要等到有变化。
    /// 宿主自己办，不转给界面。
    Containers { req: u32, request: ContainerRequest },
    /// 在宿主这台机器上按 PATH 找 `programs` 这几个命令，回 `HostMsg::Commands`；`path` 是 shell 报告的
    /// PATH，为空时用登录 shell 配好的，问不到时用新起的 shell 会拿到的。`programs` 多于 `MAX_FIND_COMMANDS`
    /// 个时回 `Error`。宿主自己办，不转给界面。
    FindCommands {
        req: u32,
        #[serde(default, with = "os_text")]
        path: Option<OsString>,
        programs: Vec<String>,
    },
    /// 在会话 `id` 的 shell 当前所在的仓库里读写 git。一条连接上的这些请求按到达的
    /// 先后一件一件办，推送、拉取这类要等网络的会排着后面的。办不了时回的 `Error` 只带 `req`、不带
    /// `id`：错是这件请求的（git 的报错、没有这个会话），不是会话出了事。
    Git { req: u32, id: SessionId, request: GitRequest },
    /// 会话 `id` 里的程序用 OSC 52 写剪贴板，`text` 是解码好的文字（不超过
    /// `clipboard::MAX_CLIPBOARD_BYTES`）。宿主自己发起的请求，只出现在 `HostMsg::UiRequest` 里：
    /// 界面写好后回 `Done`，`req` 为 0（没有发请求的一方，也就没有它的编号）。前端直接发给宿主的
    /// 回 `Error`。
    WriteClipboard { id: SessionId, text: ClipboardContent },
    /// 会话 `id` 里的程序用 OSC 52 读剪贴板，只出现在 `HostMsg::UiRequest`
    /// 里。`ask` 为真时界面先弹框问用户（配置项 `clipboard-read` 是 `ask`），`program` 是那时会话
    /// 前台的程序名，问的时候给用户看。界面回 `HostMsg::ClipboardText`；用户不让读、剪贴板里没有
    /// 文字或者文字太长时 `text` 为空，宿主回给程序一个空的剪贴板。
    ReadClipboard {
        id: SessionId,
        ask: bool,
        #[serde(default)]
        program: Option<String>,
    },
    /// 新版本的宿主（`ClientKind::Successor`）要接手：旧宿主把 PTY 和监听的 socket 交过去后退出。
    /// `min_format`..=`max_format` 是新宿主读得了的交接格式（`handoff::HANDOFF_FORMAT`），旧宿主
    /// 只写自己的那一个，不在范围里时回 `HandoffRefused { UnsupportedFormat }`，否则回
    /// `HandoffBegin`，接着在同一条连接上发描述符消息。
    Handoff {
        #[serde(default)]
        min_format: u32,
        #[serde(default)]
        max_format: u32,
    },
    /// 新宿主收下了所有会话、准备好接手，等旧宿主发 `HandoffPart::Commit`。这是交接的提交点：
    /// 之前旧宿主随时能回滚，之后会话归新宿主。
    HandoffReady,
    /// 新宿主在 `HandoffReady` 之前出了错，放弃接手，旧宿主回滚、照常跑下去。
    HandoffAbort {
        #[serde(default)]
        reason: String,
    },
    /// 新宿主收到 `Commit` 并接管了监听的 socket，旧宿主可以退出了。
    HandoffDone,
    /// 让宿主退出。`kill_sessions` 为假时会话跟着宿主一起留到交接或者下次启动。
    Shutdown { kill_sessions: bool },
    /// 手机登记（`token` 为空时注销）这台电脑给它推通知用的凭据：带中转的官方构建
    /// （`push::OFFICIAL_BUNDLE`）交中转服务给的句柄，没带中转的 Android 构建交 FCM registration token
    /// 原文（带冒号，句柄没有冒号，电脑据此分辨），别的交 APNs 的 device token（十六进制）。
    /// `env` 是 token 所属的 APNs 环境，`bundle` 是 App 的 bundle id（APNs 的 topic；Android 上是
    /// applicationId），`machine` 是手机给这台电脑编的 UUID、`machine_name` 是手机上显示的电脑名，推送时
    /// 原样带回（`push::Notification`）。`service` 是推送经哪家送到手机，Android 的官方 App 报 `Fcm`、`env`
    /// 填 `Production`。只有手机经远程访问连上来时由监听方记进配对设备表、回 `Done`，不到宿主；宿主直接
    /// 收到时回 `Error`。
    PushRegister {
        req: u32,
        token: Option<String>,
        env: ApnsEnv,
        bundle: String,
        machine: String,
        machine_name: String,
        #[serde(default, skip_serializing_if = "PushService::is_apns")]
        service: PushService,
    },
    /// 手机不再连这台电脑（删掉了它，或者重新配对、换下了这一次配对的钥匙）：监听方把发来的这台设备从配对
    /// 设备表里撤掉（推送登记一起），回 `Done`，这条连接随后断开。只有手机经远程访问连上来时由监听方办，
    /// 不到宿主；宿主直接收到时回 `Error`。
    Unpair { req: u32 },
    /// 手机看着终端时每隔一小会儿发一条，宿主不回、什么都不做：iPhone 的 Wi-Fi 一闲下来就省电，
    /// 收发会卡上一两秒，打的字攒着一起到；一直有包来回它就醒着。宿主在 `Welcome` 的 `keep_awake`
    /// 里说自己认得它时手机才发。
    KeepAwake,
    /// 要看板上的任务和定时，宿主回 `Todos`；之后任务或定时有变化时给这条连接发
    /// `TodosChanged`。完成了的任务只给最近的，更早的用 `ListDoneTodos` 翻。下面这几条宿主自己办，宿主在 `Welcome` 的 `todos`
    /// 里说自己认得它们；还没打开任务库、正在交出会话时回
    /// `Error`。
    ListTodos { req: u32 },
    /// 加一张待办的任务（不开始），回 `TodoAdded`。
    AddTodo { req: u32, spec: TodoSpec },
    /// 改任务：`spec` 给了时换掉要做的事（开始过的不能改目录和要不要工作树），`done` 给了时标成
    /// 完成或取消完成；回 `Done`。标成完成后，等它的会话不在了（shell 退出了也算，宿主随后收掉这个会话），
    /// 宿主清掉给它开的工作树和分支：有改动的工作树、有没合并提交的分支留着。
    UpdateTodo {
        req: u32,
        id: String,
        #[serde(default)]
        spec: Option<TodoSpec>,
        #[serde(default)]
        done: Option<bool>,
    },
    /// 删掉任务，回 `Done`。不结束它还在跑的会话，shell 已经退出的收掉；会话不在了时，像标完成一样清掉它的
    /// 工作树和分支。
    RemoveTodo { req: u32, id: String },
    /// 开始任务：在它的目录（要工作树时先新开一个）里开会话、在提示符上跑 agent，回 `Opened`。会话
    /// 还在跑时不再开，回原来那个；shell 已经退出时收掉旧会话再开新的。
    StartTodo { req: u32, id: String },
    /// 接回开始过的任务（完成了的也行）的会话，回 `Opened`：会话还在跑时就是那个；没了时在任务的目录（工作树
    /// 还在时在工作树）里开一个新的，在提示符上跑这家 agent 接着任务那场对话的命令（不能按对话号接的接这个
    /// 目录里最近一次），认不出是哪家时只开 shell。不重跑任务的提示词。
    ResumeTodo { req: u32, id: String },
    /// 翻完成了的任务（完成了多久的都有），完成得晚的在前，跳过前 `offset` 张；`schedule` 给了时只要这个定时
    /// 开出的。回 `DoneTodos`，一次最多 `todo::DONE_TODOS_PAGE` 张。
    ListDoneTodos { req: u32, schedule: Option<String>, offset: u32 },
    /// 翻定时的检查记录（`ScheduleRunRecord`），新的在前，跳过前 `offset` 条。回 `ScheduleRuns`，一次最多
    /// `todo::SCHEDULE_RUNS_PAGE` 条；每个定时只留最近 `runode_todo::SCHEDULE_RUNS_KEPT` 条。没有这个定时时回
    /// `Error`。宿主的 `Welcome::board` 不小于 6 时才认得。
    ListScheduleRuns { req: u32, schedule: String, offset: u32 },
    /// 要一张任务的全部内容，完成了多久的都行，回 `Todo`。这几条要任务标识的消息（`UpdateTodo`、
    /// `RemoveTodo`、`StartTodo`、`ResumeTodo`、`MoveTodo` 和它）都也认编号，写成 `5` 或 `#5`（`Todo::number`）；
    /// 正好也是哪张任务的标识时按标识算。
    GetTodo { req: u32, id: String },
    /// 调任务的先后：挪到 `before` 前面，为空时挪到最后；回 `Done`。
    MoveTodo {
        req: u32,
        id: String,
        #[serde(default)]
        before: Option<String>,
    },
    /// 加一个定时，回 `TodoAdded`。`run`、`run_timeout` 宿主的 `Welcome::board` 不小于 4 时才认得。
    AddSchedule {
        req: u32,
        spec: TodoSpec,
        when: When,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_timeout: Option<u32>,
    },
    /// 改定时，只改给了的部分；改了 `when` 时从现在重新算起。`run` 给空串时清掉，`run_timeout` 给 0 时清回
    /// 默认，这两个宿主的 `Welcome::board` 不小于 4 时才认得。回 `Done`。
    UpdateSchedule {
        req: u32,
        id: String,
        #[serde(default)]
        spec: Option<TodoSpec>,
        #[serde(default)]
        when: Option<When>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_timeout: Option<u32>,
    },
    /// 删掉定时，回 `Done`；它开出来的任务留着。
    RemoveSchedule { req: u32, id: String },
    /// 记下任务的结局（`todo::Outcome`）和结果，agent 做完时报，回 `Done`；完成了的任务也收。结果整个换掉，
    /// `result` 为空时清掉原来的；超过 `todo::RESULT_LIMIT` 个字时宿主截掉后面的。宿主的 `Welcome::board` 不小于 1 时才认得。
    ReportTodo {
        req: u32,
        id: String,
        outcome: Outcome,
        #[serde(default)]
        result: String,
    },
    /// 让还没开始的任务排队（`Todo::queued`；`after` 是要先等的任务，也认编号）或者不再排队，回 `Done`。开始过的、
    /// 等下去会绕回自己的回 `Error`。宿主的 `Welcome::board` 不小于 3 时才认得。
    QueueTodo {
        req: u32,
        id: String,
        queued: bool,
        #[serde(default)]
        after: Option<String>,
    },
    /// 停用或者接着用定时（`Schedule::paused`），回 `Done`。宿主的 `Welcome::board` 不小于 3 时才认得。
    PauseSchedule { req: u32, id: String, paused: bool },
    /// 立即触发一次定时，不等到点，不改它的到点时刻；带 `Schedule::run` 的先跑命令，停用的也照样触发。开出任务
    /// 或者命令开跑后回 `Done`；上次的命令还在跑、上次开出的任务还挡着（`holds_schedule`）时回 `Error`。宿主的
    /// `Welcome::board` 不小于 5 时才认得。
    FireSchedule { req: u32, id: String },
    /// 设看板的并发上限（`HostMsg::Todos::max_running`），回 `Done`。宿主的 `Welcome::board` 不小于 3 时才认得。
    SetMaxRunning { req: u32, max_running: u32 },
    /// 比自己新的一方才有的消息。宿主回 `HostMsg::Error`，连接照旧。
    #[serde(other)]
    Unknown,
}

/// `HostMsg::Error` 的这句开头表示这条连接积压了：宿主没办这条请求，会话还在，前端读完已经发来的
/// 东西后稍后再来。前端按开头认出它，所以一字不能改：新旧宿主和新旧前端要互相认得。
pub const ERROR_BACKED_UP: &str = "the connection is backed up; read what the host already sent first";

/// `HostMsg::Error` 以这句开头（后面跟着会话标识）表示会话已经没了。是前端认错误种类的
/// 约定，不能改字。
pub const ERROR_NO_SESSION: &str = "no session";

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// `HostMsg::Error` 里前端要换成界面语言说的原因。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ErrorReason {
    /// `path` 不存在。
    NotFound { path: PathBuf },
    /// `path` 在，但不是目录。
    NotADirectory { path: PathBuf },
    /// 宿主没有权限读 `path`。
    PermissionDenied { path: PathBuf },
    /// `path` 不是绝对路径。
    NotAbsolute { path: PathBuf },
    /// 装了 Android SDK，没装里面的命令行工具，新建、删除不了模拟器，也下载不了系统。
    NoAndroidCommandLineTools,
    /// 比自己新的宿主才有的原因，前端显示 `message`。
    #[serde(other)]
    Unknown,
}

/// 宿主发给前端的消息。带 `id` 的消息和这个会话的 `FrameKind::Output` 帧在同一条连接上按
/// 顺序到达，`Resized`、`ThemeApplied` 这类标记的位置就是 VT 要做这件事的位置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMsg {
    /// 回 `Hello`。`snapshot_format` 是宿主编的快照的格式版本（libghostty 快照开头的版本号），
    /// 前端解不了这个格式时改要 `VtReplay`。`standalone` 是宿主单独一个进程在跑（`runode --host`）；
    /// 为假时宿主跑在某个 app 的进程里，那个 app 才是它的界面，别的 app 不该接手它的会话、也不该
    /// 让它退出。`handoff` 是宿主交出会话时写的交接格式（`handoff::HANDOFF_FORMAT`），0 是这个
    /// 宿主不会交接。`keep_awake` 是宿主认得 `ClientMsg::KeepAwake`，`todos` 是认得看板的几条
    /// 消息（`ClientMsg::ListTodos` 等），`shells` 是认得 `ClientMsg::ListShells` 和 `ClientMsg::FindCommands`（不认得的
    /// 宿主回的 `Error` 不带请求编号，前端只能干等到超时，所以不认得时不发）。`desktops` 是有几个桌面的界面连着（回桌面的 `Hello` 时不
    /// 算它自己）：退出时不留会话的桌面看到还有别的桌面，只结束自己的会话，不让宿主退出。`os` 是宿主跑在
    /// 什么系统上，取 `std::env::consts::OS` 的值，`home` 是宿主所在用户的家目录，Windows 上也用 `/` 分隔；
    /// 没报时 `os` 为空、`home` 为 `None`，前端要自己去认。
    Welcome {
        protocol: u32,
        build: BuildId,
        host_pid: u32,
        snapshot_format: u16,
        #[serde(default)]
        standalone: bool,
        #[serde(default)]
        handoff: u32,
        #[serde(default)]
        keep_awake: bool,
        #[serde(default)]
        todos: bool,
        /// 认得看板后加的消息到哪一级（`todo::BOARD_LEVEL`）；0 是只认 `todos` 那几条。
        #[serde(default, skip_serializing_if = "is_zero")]
        board: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        shells: bool,
        /// 回 `ClientMsg::ReadScreen` 时带上请求里的 `req`；为假时回话一律不带。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        screen_req: bool,
        #[serde(default, skip_serializing_if = "is_zero")]
        desktops: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        os: String,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            serialize_with = "runode_types::lossy_path::serialize_opt"
        )]
        home: Option<PathBuf>,
        /// 宿主认得 `ClientMsg::PastePath`，也收 `media` 的连接。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        paste_path: bool,
    },
    /// 协议版本对不上，宿主接着关掉连接。
    Incompatible {
        protocol: u32,
        build: BuildId,
        reason: String,
    },
    SessionList {
        sessions: Vec<SessionInfo>,
    },
    /// 回 `Spawn`。
    Spawned {
        req: u32,
        id: SessionId,
    },
    /// 回 `Attach`。`channel` 是这个会话的帧在这条连接上用的通道；
    /// `mode` 是宿主实际给的，前端要快照、构建又不一样时退成 `VtReplay`。之后先是快照帧和
    /// `SnapshotEnd`（`MetaOnly` 时没有），再是输出。`settings` 是宿主那份 VT 现在套着的主题，
    /// `VtReplay` 时前端按它和 `size` 新建自己的 VT 再喂重放（快照里本来就带着）。
    Attached {
        id: SessionId,
        channel: u32,
        size: GridSize,
        mode: AttachMode,
        meta: SessionMeta,
        #[serde(default)]
        settings: Option<TermSettings>,
        /// 连接说了 `Caps::shell_report` 时宿主总带着它，`meta` 里的 `shell_path`、`shell_names` 留空；
        /// 没说的连接上为空，这两项照旧在 `meta` 里。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<ShellReport>,
    },
    /// 快照或 VT 重放发完了，之后的 `Output` 帧接着它喂。
    SnapshotEnd {
        id: SessionId,
    },
    /// 宿主在这里改了 VT 的尺寸；前端的 VT 也在这里改，之后的输出是按新尺寸来的。
    Resized {
        id: SessionId,
        size: GridSize,
    },
    /// 宿主在这里应用了 `settings` 这份主题；前端的 VT 也在这里应用同一份，不用自己当前的
    /// 配置。应用主题会改 VT 的状态（比如重设光标闪烁、按回滚上限丢掉历史），两边要在输出流的
    /// 同一个位置、用同样的设置做：前端自己的配置可能已经又变了，`SetTheme` 也可能是别的前端发的。
    ThemeApplied {
        id: SessionId,
        settings: TermSettings,
    },
    /// 会话对外公布的状态变了：标题、agent、目录、shell 集成报告的东西。
    Meta {
        id: SessionId,
        meta: SessionMeta,
        /// 连接说了 `Caps::shell_report` 时，`meta` 里的 `shell_path`、`shell_names` 总是空的，这两项变了
        /// 才在这里带上；为空是没变，前端沿用上一份（`Attached::shell` 是第一份）。没说的连接照旧
        /// 整份收在 `meta` 里。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<ShellReport>,
    },
    /// shell 集成报告一条命令运行完了，要记进历史时由前端记。
    CommandFinished {
        id: SessionId,
        command: FinishedCommand,
    },
    /// 宿主没法再保证前端的 VT 和自己的一样（比如前端读得太慢、输出被丢掉了），前端要重新
    /// `Attach`。
    Resync {
        id: SessionId,
        reason: String,
    },
    /// 会话里的 shell 退出了。`status` 是退出码，被信号结束等拿不到时为 `None`。
    Exited {
        id: SessionId,
        status: Option<i32>,
    },
    /// 程序响了铃（BEL）。紧跟在含这个 BEL 的那块 `Output` 之后；只看状态（`MetaOnly`）的前端
    /// 也收得到，后台标签据此标出响过铃。
    Bell {
        id: SessionId,
    },
    /// 程序用 OSC 9 或 OSC 777 要求发桌面通知，`title` 可能为空。紧跟在含这条序列的那块 `Output`
    /// 之后；发不发由前端定。
    Notify {
        id: SessionId,
        title: String,
        body: String,
    },
    /// 程序用 CSI 8 t 要求把窗口改成能装下 `rows` 行、`columns` 列的大小，0 是那一维不变。紧跟在
    /// 含这条序列的那块 `Output` 之后。宿主自己不改尺寸，桌面按配置项 `vt-window-resize-allowed`
    /// 决定改不改窗口；手机读成 `Unknown`，不理。
    ResizeWindow {
        id: SessionId,
        rows: u16,
        columns: u16,
    },
    /// 回 `Open`、`OpenWorkspace`：新终端的会话。
    Opened {
        req: u32,
        id: SessionId,
    },
    /// 回 `Reveal` 这类没有别的结果要给的请求：办好了。
    Done {
        req: u32,
    },
    /// 回 `ClientMsg::Git` 里读状态和改仓库的操作：办完以后仓库的样子。会话的目录不在 git 仓库里时
    /// `status` 为空。
    GitStatus {
        req: u32,
        id: SessionId,
        status: Option<GitStatus>,
    },
    /// 回 `GitRequest::Diff`；这个文件在那一段里已经没有改动时 `diff` 为空。
    GitDiff {
        req: u32,
        id: SessionId,
        diff: Option<GitFileDiff>,
    },
    /// 回 `GitRequest::Branches`：本地分支在前，远端分支在后，各按最近一次提交的时间倒序。
    GitBranches {
        req: u32,
        id: SessionId,
        branches: Vec<GitBranch>,
    },
    /// 回 `ReadScreen`：一个逻辑行一个 `\n`（终端软折开的行接回一行），行尾空白去掉。`truncated`
    /// 为真时要的内容开头已经被挤出回滚历史，给的只是还留着的部分。`req` 是回的那条 `ReadScreen`
    /// 的 `req`。
    ScreenText {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        req: Option<u32>,
        id: SessionId,
        text: String,
        #[serde(default)]
        truncated: bool,
    },
    /// 回 `ClientMsg::Layout`。
    Layout {
        req: u32,
        windows: Vec<WindowLayout>,
    },
    /// 电脑上 app 的布局变了，想知道新的布局再发 `ClientMsg::Layout`。
    /// 只发给这条连接上问过 `Layout` 的，不用回。
    LayoutChanged,
    /// 回 `ClientMsg::ListDirs`。`path` 是实际列的目录：规范化后的绝对路径，请求里没给时是家目录。
    /// `dirs` 只有子目录的名字（跟着符号链接看是不是目录，含隐藏目录，不是 UTF-8 的名字跳过），按名字
    /// 不分大小写排好，最多 `MAX_DIRS` 个；多出来的不给，`truncated` 为真。
    Dirs {
        req: u32,
        #[serde(serialize_with = "runode_types::lossy_path::serialize")]
        path: PathBuf,
        dirs: Vec<String>,
        #[serde(default)]
        truncated: bool,
    },
    /// 回 `ClientMsg::ListTasks`。`dir` 是请求里的目录；`sources` 先 Makefile 后 package.json，
    /// 一样都没找到时为空。
    Tasks {
        req: u32,
        #[serde(serialize_with = "runode_types::lossy_path::serialize")]
        dir: PathBuf,
        sources: Vec<TaskSource>,
    },
    /// 回 `ClientMsg::ListShells`。只有 Windows 上的宿主列出 shell，别的系统上为空。
    Shells {
        req: u32,
        shells: Vec<ShellProfile>,
    },
    /// 回 `ClientMsg::ListSimulators`。`platforms` 是这台机器上装了工具、能用模拟器的平台，一台都没建过的也算；
    /// `simulators` 按平台、名字排好。
    Simulators {
        req: u32,
        platforms: Vec<SimulatorPlatform>,
        simulators: Vec<Simulator>,
    },
    /// 回 `ClientMsg::ListSimulatorElements`：最前面的 app 或系统弹窗的元素树，先父后子。
    SimulatorElements {
        req: u32,
        elements: Vec<SimulatorElement>,
    },
    /// 回 `ClientMsg::ListSimulatorSystems`，下载过的排在前面，新的排在前面。
    SimulatorSystems {
        req: u32,
        systems: Vec<SimulatorSystem>,
    },
    /// 回 `ClientMsg::CreateSimulator`。
    SimulatorCreated {
        req: u32,
        simulator: SimulatorId,
    },
    /// 回 `ClientMsg::DownloadSimulatorSystem`。
    SimulatorDownload {
        req: u32,
        download: SimulatorDownload,
    },
    /// 回 `ClientMsg::Containers`。
    Containers {
        req: u32,
        reply: ContainerReply,
    },
    /// 回 `ClientMsg::FindCommands`：和请求里的 `programs` 一一对应，找到的是命令的文件名（Windows 上带着
    /// 扩展名，比如 `claude.cmd`），找不到的为 `None`。
    Commands {
        req: u32,
        found: Vec<Option<String>>,
    },
    /// 宿主转给界面去办的请求（`Open`、`OpenWorkspace`、`RenameWorkspace`、`Reveal`、`OpenPaths`、`ShowSimulator`、`Layout`；
    /// 没有界面连着时除 `Reveal`、`OpenPaths`、`ShowSimulator` 外宿主自己办），只发给登记为界面的连接（`Hello` 里 `client` 是 `Desktop` 的）。
    /// 有几个时，发请求的一方在 `Hello` 里报了所在的会话的，发给连着那个会话的界面里最近和它交互过的，
    /// 挑不出来时发给最近连上的那个。`request` 原样带着发请求一方的 `req`；界面办完了用
    /// `ClientMsg::UiReply` 带着同一个 `ui` 回话。
    ///
    /// 宿主自己也用它替会话请界面读写剪贴板（`ClientMsg::WriteClipboard`、`ClientMsg::ReadClipboard`），
    /// 按那个会话照上面的挑法发。
    UiRequest {
        ui: u64,
        request: Box<ClientMsg>,
    },
    /// 请求没法办，`req`、`id` 是对得上的那条请求的。前端要分辨的两种原因是 `ERROR_BACKED_UP` 和
    /// `ERROR_NO_SESSION`。`message` 是英文的原因；`reason` 是前端能换成自己的话说的几种，认不出或没有时
    /// 显示 `message`。
    Error {
        req: Option<u32>,
        id: Option<SessionId>,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<ErrorReason>,
    },
    /// 宿主要断开这条连接了。
    Goodbye {
        reason: GoodbyeReason,
    },
    /// 回 `ClientMsg::Handoff`：这次不交接，宿主接着关掉连接，会话照旧在它手里。
    HandoffRefused {
        reason: HandoffRefusal,
    },
    /// 回 `ClientMsg::Handoff`：开始交接。`format` 是接下来的描述符消息用的交接格式，`sessions`
    /// 是要交出的会话个数，即 `HandoffPart::Host` 之后跟着几条 `HandoffPart::Session`。这之后
    /// 宿主在这条连接上只发描述符消息，不再发帧。
    HandoffBegin {
        format: u32,
        sessions: u32,
    },
    /// 谁的视图尺寸决定这个会话的尺寸变了，只发给带着尺寸连着这个会话的前端。`mine` 为真是收到的
    /// 这条连接自己；`owner` 是那个前端在 `Hello` 里报的设备名，没有 owner 或者它没报时为空。
    /// 这是状态不是 VT 的标记，尺寸本身照旧只在输出流里的 `Resized` 处改。
    SizeOwner {
        id: SessionId,
        mine: bool,
        #[serde(default)]
        owner: Option<String>,
    },
    /// 回 `ClientMsg::ReadClipboard`：剪贴板里的文字；没读（用户不让读、剪贴板里没有文字、文字
    /// 太长）时为空。只在 `ClientMsg::UiReply` 里出现。
    ClipboardText {
        id: SessionId,
        #[serde(default)]
        text: Option<ClipboardContent>,
    },
    /// 回 `ClientMsg::ListTodos`：任务按先后（`Todo::rank`）排好，定时按建的先后。
    Todos {
        req: u32,
        todos: Vec<Todo>,
        schedules: Vec<Schedule>,
        /// 最多几个任务的 agent 同时在干活（看板上算进行中），0 是不限；到了上限时排队的任务等着。用户直接开始的
        /// 不受它管，但算在里面。
        #[serde(default, skip_serializing_if = "is_zero")]
        max_running: u32,
    },
    /// 回 `ClientMsg::ListDoneTodos`：这一页的任务；`more` 是后面还有。
    DoneTodos {
        req: u32,
        todos: Vec<Todo>,
        more: bool,
    },
    /// 回 `ClientMsg::ListScheduleRuns`：这一页的检查记录；`more` 是后面还有。
    ScheduleRuns {
        req: u32,
        runs: Vec<ScheduleRunRecord>,
        more: bool,
    },
    /// 回 `ClientMsg::GetTodo`。
    Todo {
        req: u32,
        todo: Todo,
    },
    /// 回 `ClientMsg::AddTodo`、`AddSchedule`：新任务或新定时的标识。
    TodoAdded {
        req: u32,
        id: String,
    },
    /// 看板变了（有人增删改、开始了任务、定时到点开了任务），或者 `ListTodos` 列出的任务（包括近期完成的）
    /// 的会话里 agent 的状态、前台是不是 shell 变了、会话结束了，发给问过 `ListTodos` 的连接；要看新的再发一次
    /// `ListTodos`，会话的状态另问。
    TodosChanged,
    /// 比自己新的宿主才有的消息，前端忽略它。
    #[serde(other)]
    Unknown,
}

impl HostMsg {
    /// 编好的一条消息（`Frame::control` 的载荷）回的是哪条请求，没带 `req` 时为空。只认最外层的 `req`，
    /// 不解出整条消息：一条回话大得装不进一帧时，宿主照它改回一条 `Error`，请求方不必等到超时。
    pub fn req_in(payload: &[u8]) -> Option<u32> {
        #[derive(Deserialize)]
        struct Req {
            req: Option<u32>,
        }
        serde_json::from_slice::<Req>(payload).ok()?.req
    }
}

/// `ClientMsg::WriteClipboard`、`HostMsg::ClipboardText` 带的剪贴板里的文字。线上就是一个字符串；
/// `Debug` 只写字节数，带着它的消息（以及包着它们的 `UiRequest`、`UiReply`）怎么记进日志都不会带出
/// 剪贴板的内容。
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClipboardContent(pub String);

impl fmt::Debug for ClipboardContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

impl From<String> for ClipboardContent {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl From<&str> for ClipboardContent {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

/// `HostMsg::Dirs` 一次最多给这么多个子目录。
pub const MAX_DIRS: usize = 1000;

/// `ClientMsg::FindCommands` 一次最多找这么多个命令。
pub const MAX_FIND_COMMANDS: usize = 64;

/// `Open` 的新终端放在哪里。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// 紧跟在旁边那个终端的标签后面的新标签。
    Tab,
    /// 把旁边那个终端一分为二，新终端在右边。
    Right,
    /// 把旁边那个终端一分为二，新终端在下边。
    Down,
}

/// shell 集成报告的东西：shell 自己的 PATH 和函数名，对应 `SessionMeta` 的 `shell_path`、
/// `shell_names`。函数名可能有几百个，宿主只给说了 `Caps::shell_report` 的前端拆出来单独带，没变时
/// 不再发。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellReport {
    /// PATH 是合法的 UTF-8 时写成字符串，不是时才照 `OsString` 的写法写成一串字节。
    #[serde(with = "os_text")]
    pub path: Option<OsString>,
    pub names: Arc<ShellNames>,
}

impl ShellReport {
    /// 从 `meta` 里拿出这两项，`meta` 里留空。
    pub fn take(meta: &mut SessionMeta) -> Self {
        Self { path: meta.shell_path.take(), names: std::mem::take(&mut meta.shell_names) }
    }

    /// 放回 `meta` 里。
    pub fn fill(&self, meta: &mut SessionMeta) {
        meta.shell_path.clone_from(&self.path);
        meta.shell_names = Arc::clone(&self.names);
    }
}

/// `ShellReport::path` 的写法：合法 UTF-8 时是字符串，否则照 serde 给 `OsString` 的默认写法；两种都读。
/// 交接里的路径也用它。
pub(crate) mod os_text {
    use std::ffi::{OsStr, OsString};

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(crate) fn serialize<P: AsRef<OsStr>, S: Serializer>(
        value: &Option<P>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value.as_ref().map(|os| os.as_ref().to_str().ok_or(os.as_ref())) {
            Some(Ok(text)) => serializer.serialize_str(text),
            Some(Err(os)) => os.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, T: From<OsString>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<T>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            Text(String),
            Os(OsString),
        }
        Ok(Option::<Either>::deserialize(deserializer)?.map(|either| match either {
            Either::Text(text) => OsString::from(text).into(),
            Either::Os(os) => os.into(),
        }))
    }
}

/// `SessionList` 里的一个会话。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub size: GridSize,
    /// 会话对外公布的状态，只是 `shell_path`、`shell_names` 总是空的：列会话的都用不着，要它们的
    /// 从 `Attached` 和 `Meta` 拿。
    pub meta: SessionMeta,
    /// 现在连着它的前端有几个。
    #[serde(default)]
    pub clients: u32,
    /// 有桌面的界面连着它（只看状态的也算）；为假的是没有窗口在显示的后台会话。
    #[serde(default)]
    pub claimed: bool,
    /// shell 已经退出，会话还留着给前端看最后的屏幕。
    #[serde(default)]
    pub exited: bool,
    /// 现在决定这个会话尺寸的前端的设备名；没有 owner 或者它没报设备名
    /// 时为空。
    #[serde(default)]
    pub size_owner: Option<String>,
}

/// 宿主为什么断开。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GoodbyeReason {
    /// 前端让它退出（`Shutdown`）。
    Shutdown,
    /// 交接给了新版本的宿主，前端重新连上就是新宿主。
    Handoff,
    /// 宿主出了错。
    Error { message: String },
    /// 比自己新的宿主才有的原因，前端当作连接断了处理。
    #[serde(other)]
    Unknown,
}

/// 宿主为什么不交接。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HandoffRefusal {
    /// 有桌面的界面连着它：多半是旧版本的 app 还开着，要先退出它。
    DesktopConnected,
    /// 已经在交给别的新宿主了，或者有任务会话正在开、一时交不了；过一会儿可以再试。
    Busy,
    /// 宿主跑在某个 app 的进程里（`Welcome::standalone` 为假），会话归那个 app 管。
    NotStandalone,
    /// 宿主写的交接格式 `writes` 不在 `Handoff` 给的范围里。
    UnsupportedFormat { writes: u32 },
    /// 比自己新的宿主才有的原因。
    #[serde(other)]
    Unknown,
}

/// `ClientMsg::Spawn::start` 缺省时为真，即当场启动。
fn yes() -> bool {
    true
}
