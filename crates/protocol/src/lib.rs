//! 管终端会话的宿主进程和各个前端（桌面、命令行、TUI、手机）之间的消息。
//!
//! 一条连接上是一串帧（`frame`）：PTY 的输出、键盘输入和快照原样放在帧里，控制消息
//! （`message`）编成 JSON。同一条连接上的帧按顺序到达，改 VT 状态的操作（改尺寸、换主题）
//! 由宿主在输出流里插一条控制消息标出位置，两边的 VT 在同一个位置做同样的事，才不会分叉。
//!
//! 手机这类别的设备经网络连上来时，先过一段门禁（`remote`）才说这些消息。它们没有自己的 git，
//! 请宿主在会话所在的仓库里读写（`git`）。agent 等回答时经 APNs 给手机推通知（`push`）。另有
//! 派给 agent 的任务和定时（看板，`todo`）、远程桌面（手机看和操控整块屏幕，`screen`）、手机把录音
//! 交给电脑识别（`speech`）、把图片、视频交给电脑（`media`）和管理电脑上的文件（`remote_files`）的消息。
//!
//! 这里只放数据和编解码，只依赖 `runode_types` 和 serde；终端仿真和 PTY 都不碰。

pub mod frame;
pub mod git;
pub mod handoff;
pub mod layout;
pub mod media;
pub mod message;
pub mod push;
pub mod remote;
pub mod remote_files;
pub mod screen;
pub mod speech;
pub mod todo;

pub use frame::{
    Frame, FrameError, FrameKind, MAX_PAYLOAD, read_control, read_frame, read_frame_limited, spawn_control_reader,
    write_control, write_frame,
};
pub use handoff::{
    AtPrompt, HANDOFF_FORMAT, HandoffPart, HandoffPartError, OLDEST_READABLE_HANDOFF_FORMAT, RedactorState,
    ReportToken, RunningCommand, decode_part, encode_part,
};
pub use layout::{PaneLayout, PaneRect, TabLayout, WindowLayout, WorkspaceLayout};
pub use message::{
    AttachMode, BuildId, Caps, ClientKind, ClientMsg, ClipboardContent, Conversation, ERROR_BACKED_UP,
    ERROR_NO_SESSION, ErrorReason, FinishedCommand, GoodbyeReason, HandoffRefusal, HostMsg, MAX_FIND_COMMANDS,
    Placement, SessionId, SessionInfo, ShellProfile, ShellProfileKind, ShellReport,
};
pub use runode_types::tasks::{self, MAX_TASKS, TaskEntry, TaskSource, TaskSourceKind};

/// 宿主给每个会话的 shell 设的环境变量：这个会话的 `SessionId`。在终端里跑的命令行据此知道
/// 自己在哪个会话里。
pub const ENV_SESSION: &str = "RUNODE_SESSION";

/// 宿主给 shell 设的环境变量：宿主监听的 socket 的路径。命令行先连它，没有时才按 runode 的
/// 目录约定去找。
pub const ENV_SOCKET: &str = "RUNODE_SOCKET";

/// 桌面 app 给 shell 设的环境变量：runode 可执行文件的路径，没把它放进 PATH 时也能调用命令行。
pub const ENV_BIN: &str = "RUNODE_BIN";

/// 协议的版本。消息的含义或帧格式变了、旧的一方读不懂时加一；只是加了新的消息种类或带默认值的
/// 字段不用加。交接要用的格式冻结着，加版本号也不能改。
pub const PROTOCOL_VERSION: u32 = 4;
