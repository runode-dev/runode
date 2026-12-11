//! 手机管理电脑上的文件的一条连接上说的话：列目录、读文件、写文件、新建、改名、移到废纸篓。连接上是
//! `frame` 的帧：控制消息是通道 0 的 `FrameKind::Control`，手机发 `FilesClientMsg`，电脑发 `FilesHostMsg`；
//! 文件的内容是通道 0 的 `FrameKind::Media`，一帧的载荷最多 `MAX_FILES_FRAME` 字节。
//!
//! 手机经远程访问连上来时，过了门禁发的第一帧是 `FilesHello`。电脑回 `Ready`；版本不同时回 `Incompatible`，
//! 随后断开。
//!
//! 之后手机一次发一个请求，等电脑回话再发下一个。每个请求的回话是下面写的那一种，办不了时一律回
//! `Failed`，连接照旧：
//!
//! - `List`：回 `Listing`。
//! - `Read`：回 `Content { len, .. }`，随后若干 `FrameKind::Media` 帧，载荷加起来正好 `len` 字节。
//! - `Write`：手机紧接着发若干 `FrameKind::Media` 帧，载荷加起来正好 `len` 字节，不等电脑回话；电脑收完后回
//!   `Written`。办不了时电脑也先读完这 `len` 字节再回 `Failed`。
//! - `Create`、`Rename`、`Trash`：回 `Done`。
//!
//! 路径都是电脑上的绝对路径，按电脑的写法（Windows 上用 `\`），手机不自己拼：要进子目录、读文件用
//! `FileEntry::path`，在目录里新建用目录的路径加名字。名字只能是一段，不能带分隔符，也不能是 `.`、`..`。
//!
//! 手机发的一帧超过 `MAX_FILES_FRAME`、内容帧的载荷加起来多出 `len`、发到一半来了别的帧时，电脑直接断开。
//! 电脑读文件读到一半文件变短了、凑不够 `len` 字节时也断开。手机不要了（下载、上传到一半取消）就直接断开，
//! 电脑删掉没收完的文件。要边浏览边传大文件时另开一条连接传。
//!
//! 兼容：已有的字段和取值不改，新加的字段带 `#[serde(default)]`，旧的一端读得懂；`FailureKind` 新加的取值
//! 旧的一方读成 `FailureKind::Unknown`。要改已有消息的含义时加 `FILES_VERSION`。

use serde::{Deserialize, Serialize};

/// 这套消息的版本，手机在 `FilesClientMsg::FilesHello` 里报自己的。
pub const FILES_VERSION: u32 = 1;

/// 一帧 `FrameKind::Media` 的载荷最多这么多字节（1 MiB），两个方向都是；手机发的超了电脑断开。
pub const MAX_FILES_FRAME: u32 = 1 << 20;

/// `Write` 的 `len` 最多这么多字节（4 GiB），超了电脑读完后回 `FailureKind::TooLarge`。
pub const MAX_WRITE_BYTES: u64 = 4 << 30;

/// `WriteMode::Edit` 的 `len` 最多这么多字节（8 MiB），超了电脑读完后回 `FailureKind::TooLarge`。
pub const MAX_EDIT_BYTES: u64 = 8 << 20;

/// `Listing::entries` 最多这么多项，多出来的不给，`truncated` 为真。
pub const MAX_LISTING: usize = 10_000;

/// 手机发给电脑的。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FilesClientMsg {
    /// 连接上的第一条。
    FilesHello { version: u32 },
    /// 列目录 `path`；为空时列家目录。
    List {
        #[serde(default)]
        path: Option<String>,
    },
    /// 读普通文件 `path` 的前 `max` 个字节。
    Read { path: String, max: u64 },
    /// 把随后 `len` 字节的内容写成目录 `dir` 下的文件 `name`，怎么对待已有的文件按 `mode`。写完前文件原样不动，
    /// 没收完就断开时不留半截的文件。
    Write { dir: String, name: String, len: u64, mode: WriteMode },
    /// 在目录 `dir` 下新建空文件或目录 `name`。
    Create { dir: String, name: String, is_dir: bool },
    /// 把 `path` 改名成同一目录下的 `name`。
    Rename { path: String, name: String },
    /// 把 `path` 移到电脑的废纸篓（回收站），在电脑上能放回原处。
    Trash { path: String },
}

/// `FilesClientMsg::Write` 怎么对待已有的同名文件。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WriteMode {
    /// 只新建：已经有了时回 `FailureKind::Exists`。
    New,
    /// 有了就整个换掉。
    Replace,
    /// 存改过的文本：文件现在的版本要还是 `version`（读的时候拿到的），不然回 `FailureKind::Changed`；
    /// 文件的权限照旧，`len` 不超过 `MAX_EDIT_BYTES`。
    Edit { version: FileVersion },
}

/// 文件的大小和修改时间（Unix 毫秒），两个都相等就当文件没变过。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileVersion {
    pub size: u64,
    pub modified_ms: u64,
}

/// 目录里的一项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    /// 电脑上的绝对路径。
    pub path: String,
    /// 指向目录的符号链接也算目录。
    pub is_dir: bool,
    /// 文件的字节数，目录为 0。
    pub size: u64,
    /// 修改时间（Unix 毫秒），读不到时为 0。
    pub modified_ms: u64,
}

/// 电脑发给手机的。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FilesHostMsg {
    /// 连上后的第一条。
    Ready,
    /// 手机的 `FILES_VERSION` 和电脑的不同，电脑随后断开。
    Incompatible { version: u32 },
    /// 回 `List`。`path` 是实际列的目录（规范化后的绝对路径），`parent` 是它的上一级，已经是根时为空。
    /// `entries` 目录在前，各自按名字不分大小写排好；不列 `.git`、`.DS_Store` 和名字不是 UTF-8 的。
    Listing {
        path: String,
        #[serde(default)]
        parent: Option<String>,
        entries: Vec<FileEntry>,
        #[serde(default)]
        truncated: bool,
    },
    /// 回 `Read`：随后的内容帧带着文件的前 `len` 个字节；`size` 是整个文件的字节数，`len` 比它小时后面没读。
    Content { len: u64, size: u64, version: FileVersion },
    /// 回 `Write`：写好了，`version` 是写好后文件的版本。
    Written { version: FileVersion },
    /// 回 `Create`、`Rename`、`Trash`。
    Done,
    /// 办不了，`message` 是给人看的英文原因。
    Failed { kind: FailureKind, message: String },
}

/// `FilesHostMsg::Failed` 的种类，手机按它挑提示；别的情况都是 `Other`，看 `message`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// 路径不存在。
    NotFound,
    /// 同名的已经有了。
    Exists,
    /// `WriteMode::Edit` 时文件在读过以后被改过。
    Changed,
    /// 超过 `MAX_WRITE_BYTES` 或 `MAX_EDIT_BYTES`。
    TooLarge,
    /// 名字不合规：空的、带分隔符、是 `.` 或 `..`。
    BadName,
    Other,
    /// 比自己新的一方才有的种类。
    #[serde(other)]
    Unknown,
}
