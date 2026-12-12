//! 预览栏：打开的文件在这里显示，一个文件一个标签。文件标签和终端标签一起排在窗口的标题栏里，由窗口
//! 照 `file_tabs` 画、按 `show_tab` 这些办；点中文件标签时预览盖满终端区，点回终端标签时退到终端后面，
//! 标签都还在。单击打开的是临时标签，标题斜体，再打开别的文件时被换掉；双击文件或标签把它固定下来。
//! 标签能拖动换位置，中键关掉，右键有关闭其他、关闭右侧这些。文本用终端的字体，带行号和相对 HEAD 的改动标记，能按行选中复制，
//! 语法高亮在后台做完再换上；图片按栏宽等比缩小；二进制、读不了、太大的文件只给一句说明。
//! 文件在磁盘上变了就重读，没显示的标签等切过去时再看要不要重读。Markdown 文件默认显示排版后的
//! 样子，在后台解析。读全了的文本文件读完正文就换成编辑器，打开就能改；Markdown
//! 切到源码时是编辑器，排版显示的是磁盘上的内容。
//!
//! 从 Git 面板点开的是 diff 标签，和同一个文件的普通标签分开。
//!
//! 预览栏是一个单独的视图（`PreviewPanel`），一个窗口一个，标签按 workspace 各记一份（`PreviewTabs`），
//! 显示的是 app 经 `set_workspace` 说的那个 workspace 的。字体、栏宽和预览字号经 `set_input` 交进来，
//! 颜色画的时候从主题（`ActiveTheme`）读，git 状态经 `set_git` 交进来；要 app 办的事经 `PreviewEvent` 交出去。
//!
//! 读文件、判断类型和高亮在 `runode_preview`，这里只管状态、后台任务和画：标签在 `tabs`，正文的
//! 行和图片在 `body`，行号旁的改动标记在 `marks`，自动换行在 `wrap`，Markdown 的排版视图在 `markdown`，
//! 编辑器在 `edit`。
//!
//! 顶上一条写着文件路径，右边能打开自动换行、Markdown 文件在排版和源码之间切（这两个整个窗口一份，app
//! 随窗口存档）。
//!
//! 预览能分成左右或上下两块（`tabs::Split`），各显示一个标签，每块有自己顶上的一条。标签仍都排在标题栏里，
//! 点哪个就在当前块里显示，它已经显示在另一块里时当前块换过去；点进另一块也一样。菜单、快捷键和各个操作都对
//! 当前块的标签做。分屏不进存档。

mod body;
mod diff;
mod edit;
pub(crate) mod lsp;
mod markdown;
mod marks;
mod picture;
mod tabs;
mod wrap;

use std::{
    borrow::Cow,
    cell::Cell,
    collections::HashMap,
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::WorkspaceId;
use crate::ui::{
    self as ui,
    a11y::{A11yPress, PressDown, StaticText},
    actions::{Copy, InsertFilePath, SelectAll},
    base_name,
    button::{Button, ButtonSize, Toggle},
    font_size::FontSize,
    icons::{
        ALERT_CAUTION_ICON, ALERT_IMPORTANT_ICON, ALERT_NOTE_ICON, ALERT_TIP_ICON, ALERT_WARNING_ICON, ARROW_UP_ICON,
        CODE_ICON, PENCIL_ICON, WRAP_ICON,
    },
    menu::{Menu, MenuHost},
    panel::{DIVIDER_GRAB_WIDTH, panel_header, panel_shell, split_handle},
    theme::ActiveTheme as _,
    tooltip::tooltip,
};
use gpui::{
    AnyElement, AnyWindowHandle, App, ClipboardItem, Context, DispatchPhase, Div, EventEmitter, FocusHandle, Focusable,
    Image, MouseButton, MouseMoveEvent, MouseUpEvent, Render, RenderImage, Role, SMOOTH_SVG_SCALE_FACTOR, ScrollHandle,
    ScrollStrategy, SharedString, Stateful, SvgRenderer, UniformListScrollHandle, Window, canvas, div,
    linear_color_stop, linear_gradient, prelude::*, px, relative,
};
use runode_git::{self as git, FileStatus, HunkAction, Section};
use runode_preview::{Content, ImageFormat, Span};
use runode_types::pane::{Axis, Direction};

pub(crate) use body::shown_text;
pub use diff::DiffTarget;
pub(crate) use diff::{ask_discard_hunk, hunk_name, hunk_quote, hunk_title};
pub use edit::{GoToLine, SelectNextOccurrence, register_languages};
pub(crate) use markdown::{
    select::{MdPos, TextKey, ordered, pressed, selected_range},
    text::{MdText, Texts, hit},
};

use marks::{Mark, line_marks};
pub use tabs::{Dock, FileTab};
use tabs::{PreviewTabs, Split};

/// 停靠着的预览占终端区的比例的上下限。
const DOCK_RATIO: std::ops::RangeInclusive<f32> = 0.15..=0.85;
/// 分屏时前一块占的比例的上下限。
const SPLIT_RATIO: std::ops::RangeInclusive<f32> = 0.15..=0.85;
/// 辅助工具把分屏的分隔线加减一下，前一块的比例变这么多。
const SPLIT_STEP: f32 = 0.05;

/// 行高比字号多出的部分。
const ROW_EXTRA_HEIGHT: f32 = 8.;
/// 一行最多画这么多列，再长的截掉；复制时仍是整行。
pub(crate) const MAX_COLUMNS: usize = 2000;
/// 正文上下留的空。
const BODY_PADDING: f32 = 6.;
/// 长行右边缘渐隐的宽度。
const FADE_WIDTH: f32 = 24.;

/// 仓库根目录和它解析过符号链接的路径。
type RealRoot = (PathBuf, PathBuf);

/// app 每次画预览栏之前交进来的东西。
#[derive(Clone, PartialEq)]
pub struct Input {
    /// 预览栏的宽度：盖住终端区时是终端区的宽，停靠着时是它那一块的宽。
    pub width: f32,
    /// 正文用的终端字体。
    pub font: SharedString,
    /// 配置的预览字号（`preview-font-size`），正文按它排。
    pub font_size: f32,
    /// 窗口用卡片样式：预览栏是一张卡片，顶上一条和分屏的标题条一样高。
    pub cards: bool,
    /// 窗口底部状态栏这时占的高度，藏起来时是 0；diff 里并排的两张图按除去它的高度摆。
    pub status_bar_height: f32,
}

impl Default for Input {
    fn default() -> Self {
        Self { width: 0., font: SharedString::default(), font_size: 13., cards: false, status_bar_height: 0. }
    }
}

/// 要 app 办的事。
pub enum PreviewEvent {
    /// 当前 workspace 从没有文件标签变成有了，预览到了最前：app 跟着监听目录、重读文件树，重排窗口。
    Opened,
    /// 当前 workspace 的标签都关掉了，预览栏收起；`focused` 时焦点原来在预览栏上，app 把它交回终端。
    Closed { focused: bool },
    /// 当前 workspace 的预览到了最前、盖住终端区：app 重排窗口。
    Fronted,
    /// 在文件树里展开到这个文件，选中它、滚到能看见。
    Reveal(PathBuf),
    /// 自动换行或 Markdown 显示源码的开关变了，app 存档；下次经 `set_options` 交回。
    OptionsChanged,
    /// 把路径打进当前终端，`lines` 是首尾行号（从 1 数）：双击了工作区 diff 里没删掉的一行的行号，
    /// 或者按了 `InsertFilePath`。
    InsertPath { path: PathBuf, lines: Option<(u32, u32)> },
    /// 把这段文字贴进当前终端、焦点交过去，不回车：diff 块头上按了「交给 agent」，文字是这块改动和它的位置，
    /// 用户接着写要 agent 做什么。
    Quote(String),
    /// 按块暂存、丢弃或取消暂存 `root` 仓库里 `file` 的第 `hunk` 块；丢弃已经问过了。做完后 app 调
    /// `PreviewPanel::reload_diff`，接着点下一块时块还对得上。
    ApplyHunk { root: PathBuf, file: git::FileDiff, hunk: usize, action: HunkAction },
}

/// 预览栏打开的文件和读到的内容。
struct Preview {
    path: PathBuf,
    /// 不为空时这是 `path` 的 diff 标签，和同一个文件的普通标签是两个。
    diff: Option<DiffTarget>,
    /// 下次显示时重读：diff 标签是扫描到 git 状态变了；跟着文件变的标签（普通标签、工作区的 diff 标签）
    /// 也可能是监听说不准哪里变了。
    reload: bool,
    /// 固定的标签；临时标签为假，下一个打开的文件会换掉它。
    pinned: bool,
    /// 文件的 git 状态，标签名按它上色；和 `marks` 一起重算。
    status: Option<FileStatus>,
    /// 标签名后面的加了几行、删了几行：普通标签是相对 HEAD 的，diff 标签是它那一段的；和 `marks` 一起重算。
    /// 提交里的 diff 标签不随扫描变，这里为空。
    stat: Option<(usize, usize)>,
    /// 解析过符号链接的路径；监听到的事件里是真实路径，按两个都比一下。读的时候在后台解析好填上，
    /// 读完之前就是 `path`。
    real_path: PathBuf,
    /// 读完之前为空；重读时先留着旧的，读完再换。
    content: Option<Loaded>,
    /// 上次读时文件的大小和修改时间，窗口切回前台时据此判断要不要重读；工作区的 diff 标签也记。
    stamp: Option<Stamp>,
    /// 选中的行：按下的那行和现在拖到的那行，从 0 数。
    selection: Option<(usize, usize)>,
    /// 搜索结果打开时那一行里搜到的那段（行号和字节范围）：正文换成编辑器时只选中它，选区还是那一行时才算。
    hit: Option<(usize, Range<usize>)>,
    /// 按着鼠标在拖选。
    selecting: bool,
    scroll: UniformListScrollHandle,
    /// Markdown 排版视图的滚动位置、选区和下好的网络图片；重读时留着。
    markdown_view: markdown::View,
    /// diff 正文的选区；换上新读的 diff 时清掉。
    diff_selection: diff::DiffSelection,
    /// 每读一次换一个新的，旧的置位让后台高亮停下。后台任务拿着读的那次的这一个，读完时
    /// 和这里的不是同一个（`Arc::ptr_eq`）就说明已经换了文件或又读了一次，丢掉结果。
    cancel: Arc<AtomicBool>,
    /// 行号旁的改动标记，由 `refresh_marks` 在 git 状态变了或重读了文件时重算，不每帧算。
    marks: HashMap<u32, Mark>,
    /// 要滚到的条目（文本的行或 diff 的行）和滚到哪儿。等画的时候再滚：内容可能还没读完，
    /// 换行时条目在第几行也要那时才知道。
    reveal: Cell<Option<(usize, ScrollStrategy)>>,
    /// 能编辑的文本读好后正文换成它。
    editor: Option<edit::Editor>,
}

enum Loaded {
    Text {
        /// 和后台高亮共用，不用再复制一份。
        lines: Arc<Vec<String>>,
        /// 文件太大，只读了前面这些行。
        truncated: bool,
        /// 后台高亮完之前为空；重读时留着上一次的，行对不上也只是颜色暂时不准。
        highlights: Option<Arc<Vec<Vec<Span>>>>,
        /// 最长的一行，列表按它的宽度横向滚动。
        widest: usize,
        /// 自动换行时折好的各段。
        wrap: wrap::WrapCache,
        /// Markdown 文件在后台解析、摊平好的排版视图，解析完之前为空；重读时和高亮一样先留着上一次的。
        markdown: Option<Arc<markdown::Doc>>,
    },
    Image(Arc<Image>),
    /// SVG 在后台画好的位图，太小的已经放大过。
    Svg(Arc<RenderImage>),
    /// diff 标签里改动的图片：改之前和改之后，新加的没有旧图，删掉的没有新图。
    ImageDiff {
        old: Option<Arc<Image>>,
        new: Option<Arc<Image>>,
    },
    /// diff 标签读到的整篇 diff。
    Diff(diff::DiffContent),
    Note(Note),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Note {
    Binary,
    TooLarge,
    Unreadable(String),
    Missing,
    /// diff 标签：文件已经没有这一种改动了（比如全暂存了）。
    NoChanges,
    /// diff 标签：只改了权限或者只改了名，内容没变。
    NoContent,
    /// diff 标签：改动太多或者文件太大，不显示。
    DiffTooLarge,
}

impl Preview {
    /// 能排版显示：不是 diff 标签的 Markdown 文件，也没截断。截断的文件排版到一半会悄悄结束、代码块
    /// 可能切成两半，只给看源码，源码视图末尾有截断的说明。
    fn typesettable(&self) -> bool {
        self.diff.is_none()
            && runode_preview::is_markdown(&self.path)
            && !matches!(self.content, Some(Loaded::Text { truncated: true, .. }))
    }

    fn new(path: PathBuf, diff: Option<DiffTarget>, pinned: bool) -> Self {
        Self {
            real_path: path.clone(),
            path,
            diff,
            reload: false,
            pinned,
            status: None,
            stat: None,
            content: None,
            stamp: None,
            selection: None,
            hit: None,
            selecting: false,
            scroll: UniformListScrollHandle::new(),
            markdown_view: markdown::View::new(),
            diff_selection: diff::DiffSelection::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            marks: HashMap::new(),
            reveal: Cell::new(None),
            editor: None,
        }
    }

    /// 按 git 状态 `git` 重算改动标记和标签上的状态：子模块和嵌套仓库里的文件按它们自己那个
    /// 仓库算；不在仓库里或文件不在仓库下时都没有。字面上不在仓库根下的按真实路径比，仓库根的真实路径
    /// 是 `real_root`，还没解析好时它就是字面的根目录。
    fn refresh_marks(&mut self, git: Option<&git::Repos>, real_root: Option<&RealRoot>) {
        let stat;
        (self.marks, self.status, stat) = git
            .and_then(|git| {
                let rel = self.path.strip_prefix(&git.main.root).ok().map(Path::to_path_buf).or_else(|| {
                    let (_, root) = real_root.filter(|(root, _)| *root == git.main.root)?;
                    self.real_path.strip_prefix(root).ok().map(Path::to_path_buf)
                })?;
                let (repo, rel) = git.locate(&rel);
                Some((line_marks(repo, rel), repo.statuses.get(rel).copied(), repo.head_stat(rel)))
            })
            .unwrap_or_default();
        self.stat = match &self.diff {
            Some(diff) => diff_file(git, diff).map(|file| (file.added, file.removed)),
            None => stat,
        };
    }

    /// 标签名后面显示的加了几行、删了几行，没有改动时为空。
    fn line_stat(&self) -> Option<(usize, usize)> {
        let stat = match (&self.diff, &self.content) {
            (Some(DiffTarget { side: git::DiffSide::Commit { .. }, .. }), Some(Loaded::Diff(content))) => {
                Some(content.stat())
            }
            _ => self.stat,
        };
        stat.filter(|&stat| stat != (0, 0))
    }

    /// 扫描到 git 状态从 `old` 变成了 `new`：重算改动标记；工作区和暂存区的 diff 标签在这个文件的
    /// 那一段改动变了时记下要重读，别的文件、别的仓库变了不管；提交里的不会变。
    fn git_changed(&mut self, old: Option<&git::Repos>, new: Option<&git::Repos>, real_root: Option<&RealRoot>) {
        self.refresh_marks(new, real_root);
        if let Some(diff) = &self.diff
            && diff_file(old, diff) != diff_file(new, diff)
        {
            self.reload = true;
        }
    }

    /// 认这个标签的键，元素 id 用：路径，diff 标签再带上和什么比。按它取、不按下标：关掉、拖动标签后下标整体平移，
    /// 辅助工具的焦点会跳。
    fn key(&self) -> SharedString {
        match &self.diff {
            Some(diff) => format!("{}#{:?}", self.path.display(), diff.side),
            None => self.path.display().to_string(),
        }
        .into()
    }

    /// 标签上的名字；diff 标签带上和什么比：「a.rs（工作区）」「a.rs（已暂存）」「a.rs @ 1a2b3c4」。
    fn name(&self) -> SharedString {
        let name = base_name(&self.path);
        match self.diff.as_ref().map(|diff| &diff.side) {
            None => name,
            Some(git::DiffSide::Worktree) => rust_i18n::t!("preview.diff.worktree_tab", name = name).into_owned(),
            Some(git::DiffSide::Index) => rust_i18n::t!("preview.diff.staged_tab", name = name).into_owned(),
            Some(git::DiffSide::Commit { id, .. }) => format!("{name} @ {}", id.get(..7).unwrap_or(id)),
        }
        .into()
    }

    /// 监听到的这些路径里有没有正在预览的文件。工作区的 diff 标签也看：扫描结果里二进制文件、改动太多的
    /// 文件只记着个大概，再改一次可能和上次一模一样，`git_changed` 看不出来。暂存区和提交里的不随文件变，
    /// 等扫描。
    fn affected_by(&self, paths: &[PathBuf]) -> bool {
        self.follows_file() && paths.iter().any(|path| *path == self.path || *path == self.real_path)
    }

    /// 文件一变内容就跟着变：普通标签和工作区的 diff 标签。
    fn follows_file(&self) -> bool {
        self.diff.as_ref().is_none_or(|diff| diff.side == git::DiffSide::Worktree)
    }

    /// 这个标签要不要重读：还没读过；普通标签是文件在磁盘上变过，diff 标签是 git 状态变过。工作区的 diff
    /// 标签也比文件：窗口在后台、切到了别的 workspace 时听不到文件事件，二进制、改动太多的文件扫描结果
    /// 又看不出再改过一次。`stamp` 是文件现在的大小和修改时间，由调用方在后台取。
    fn stale(&self, stamp: Option<Stamp>) -> bool {
        self.content.is_none() || self.reload || (self.follows_file() && stamp != self.stamp)
    }

    /// 切回来时要不要重读：`stale` 里没读过的那种只算记下要重读的（比如后台 workspace 里跟着改名换上的
    /// 标签），没记下的是第一次读还在路上，不打断它。
    fn needs_refresh(&self, stamp: Option<Stamp>) -> bool {
        self.stale(stamp) && (self.content.is_some() || self.reload)
    }

    fn lines(&self) -> Option<&[String]> {
        match &self.content {
            Some(Loaded::Text { lines, .. }) => Some(lines),
            _ => None,
        }
    }

    /// 画的时候滚到等着的条目；换行时 `wrapped` 把条目换成它的第一段。
    fn apply_reveal(&self, wrapped: Option<&wrap::Wrapped>) {
        if let Some((item, strategy)) = self.reveal.take() {
            let row = wrapped.map_or(item, |wrapped| wrapped.span(item).start);
            self.scroll.scroll_to_item(row, strategy);
        }
    }

    fn selected_lines(&self) -> Option<Range<usize>> {
        let (anchor, head) = self.selection?;
        Some(anchor.min(head)..anchor.max(head) + 1)
    }

    /// 换下或关掉预览时调用：显示过的图片解码结果留在 GPUI 的全局缓存里，不清掉就一直占着内存。
    fn release_image(&self, cx: &mut App) {
        if let Some(content) = &self.content {
            content.release(cx);
        }
    }
}

impl Loaded {
    /// 放掉这份内容里图片的解码结果。
    fn release(&self, cx: &mut App) {
        match self {
            Loaded::Image(image) => ui::release_bitmap(image.clone(), cx),
            Loaded::Svg(image) => ui::drop_render_image(image.clone(), cx),
            Loaded::Text { markdown: Some(doc), .. } => doc.release(cx),
            Loaded::ImageDiff { old, new } => {
                for image in old.iter().chain(new) {
                    ui::release_bitmap(image.clone(), cx);
                }
            }
            _ => {}
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// `git` 里 diff 标签 `diff` 看的那个文件在那一段的改动；提交里的为空（不随扫描变）。
fn diff_file<'a>(git: Option<&'a git::Repos>, diff: &DiffTarget) -> Option<&'a git::FileDiff> {
    let section = match diff.side {
        git::DiffSide::Worktree => Section::Unstaged,
        git::DiffSide::Index => Section::Staged,
        git::DiffSide::Commit { .. } => return None,
    };
    let repo = git?.iter().find(|repo| repo.root == diff.root)?;
    repo.files(section).iter().find(|file| file.path == diff.rel)
}

/// 长行往右还有内容时盖在右边缘的渐隐，提示能横着滚；滚到头了或者没有长行时没有。
fn right_fade(handle: &ScrollHandle, cx: &App) -> Option<Div> {
    let (offset, max) = (handle.offset().x, handle.max_offset().x);
    let bg = cx.theme().background;
    (max > px(1.) && -offset < max - px(1.)).then(|| {
        div().absolute().top_0().right_0().h_full().w(px(FADE_WIDTH)).bg(linear_gradient(
            90.,
            linear_color_stop(bg.opacity(0.), 0.),
            linear_color_stop(bg, 1.),
        ))
    })
}

use runode_files::{Stamp, stamp as file_stamp};

use crate::project_host::ProjectHost;

/// 读本机的 `path` 来预览，读多少按 `runode_preview::limit`。
pub(crate) fn load(path: &Path) -> runode_preview::Content {
    load_from(&ProjectHost::Local, path)
}

/// 经 `project` 读 `path` 来预览。会阻塞。
fn load_from(project: &ProjectHost, path: &Path) -> runode_preview::Content {
    let (max, whole) = runode_preview::limit(path);
    match project.read_limited(path, max, whole) {
        Ok(read) => runode_preview::decode(path, read.bytes, read.cut),
        // 远端交回的只有原因的文字，认不出是不是文件不在了。
        Err(_)
            if !project.is_remote()
                && fs::symlink_metadata(path).is_err_and(|err| err.kind() == io::ErrorKind::NotFound) =>
        {
            runode_preview::Content::Missing
        }
        Err(err) => runode_preview::Content::Unreadable(err),
    }
}

fn gpui_format(format: ImageFormat) -> gpui::ImageFormat {
    match format {
        ImageFormat::Png => gpui::ImageFormat::Png,
        ImageFormat::Jpeg => gpui::ImageFormat::Jpeg,
        ImageFormat::Gif => gpui::ImageFormat::Gif,
        ImageFormat::Webp => gpui::ImageFormat::Webp,
        ImageFormat::Bmp => gpui::ImageFormat::Bmp,
        ImageFormat::Tiff => gpui::ImageFormat::Tiff,
        ImageFormat::Ico => gpui::ImageFormat::Ico,
        ImageFormat::Svg => gpui::ImageFormat::Svg,
    }
}

/// SVG 按自身尺寸画太小时（图标常是 16×16）放大到长边有这么多逻辑像素，放大是重画不是拉伸，
/// 线条照样清楚。
const SVG_MIN_SIDE: f32 = 256.;

/// 画 SVG：先按自身尺寸画，太小的按 `SVG_MIN_SIDE` 再画一遍。
fn render_svg(renderer: &SvgRenderer, bytes: &[u8]) -> Result<Arc<RenderImage>, String> {
    let image = renderer.render_single_frame(bytes, 1.).map_err(|err| err.to_string())?;
    // 按 1 倍画出来的像素是逻辑尺寸的 `SMOOTH_SVG_SCALE_FACTOR` 倍。
    let size = image.size(0);
    let longest = size.width.0.max(size.height.0) as f32 / SMOOTH_SVG_SCALE_FACTOR;
    if longest <= 0. || longest >= SVG_MIN_SIDE {
        return Ok(image);
    }
    renderer.render_single_frame(bytes, SVG_MIN_SIDE / longest).map_err(|err| err.to_string())
}

/// 读到的内容换成预览栏存的样子，在后台做：文本包进 `Arc`、找出最宽的行（字占几格按 `cell_width`）、
/// 画好 SVG，UI 线程只管换上。
fn loaded(content: Content, svg: &SvgRenderer, cell_width: fn(char) -> u8) -> Loaded {
    match content {
        Content::Text(text) => {
            let widest = widest_line(&text.lines, cell_width);
            Loaded::Text {
                lines: Arc::new(text.lines),
                truncated: text.truncated,
                highlights: None,
                widest,
                wrap: wrap::WrapCache::default(),
                markdown: None,
            }
        }
        Content::Image { format: ImageFormat::Svg, bytes } => match render_svg(svg, &bytes) {
            Ok(image) => Loaded::Svg(image),
            Err(err) => Loaded::Note(Note::Unreadable(err)),
        },
        Content::Image { format, bytes } if picture::too_large_to_decode(format, &bytes) => {
            Loaded::Note(Note::TooLarge)
        }
        Content::Image { format, bytes } => Loaded::Image(Arc::new(Image::from_bytes(gpui_format(format), bytes))),
        Content::Binary => Loaded::Note(Note::Binary),
        Content::TooLarge => Loaded::Note(Note::TooLarge),
        Content::Unreadable(err) => Loaded::Note(Note::Unreadable(err)),
        Content::Missing => Loaded::Note(Note::Missing),
    }
}

/// 画出来最宽的那一行。
fn widest_line(lines: &[String], cell_width: fn(char) -> u8) -> usize {
    lines.iter().enumerate().max_by_key(|(_, line)| shown_width(line, cell_width)).map_or(0, |(ix, _)| ix)
}

/// `line` 画出来占几格（制表符展开后），一个字按 `cell_width` 算。
fn shown_width(line: &str, cell_width: fn(char) -> u8) -> usize {
    runode_preview::display_width(line, MAX_COLUMNS, |ch| usize::from(cell_width(ch)))
}

/// 预览栏。
pub struct PreviewPanel {
    /// 各 workspace 的标签，没开过预览的 workspace 不在表里。
    workspaces: HashMap<WorkspaceId, PreviewTabs>,
    /// 各 workspace 里给编辑器起的语言服务器。
    servers: lsp::Servers,
    /// 显示的是哪个 workspace 的标签。
    ws: WorkspaceId,
    input: Input,
    /// 预览栏的焦点：点了预览的文字后 cmd+c 复制选中的行。
    focus: FocusHandle,
    /// 开着的标签右键菜单。
    menu: Option<Menu>,
    /// 在拖分屏的分隔线。
    split_drag: bool,
    /// 预览的文本和 diff 按栏宽自动换行。整个窗口一份，app 存档。
    wrap: bool,
    /// Markdown 文件显示源码而不是排版后的样子。整个窗口一份，app 存档。
    source: bool,
    /// 一个字在终端里占几格，Markdown 表格估列宽用；由 app 给，和终端排版用同一张表。
    cell_width: fn(char) -> u8,
    /// 预览栏所在的窗口：建代码编辑器、给它换文字要窗口，读完文件的后台任务里经它拿。
    window: AnyWindowHandle,
}

impl EventEmitter<PreviewEvent> for PreviewPanel {}

impl Focusable for PreviewPanel {
    /// 当前标签在编辑时是输入框的，否则是预览栏自己的。
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor_focus(cx).unwrap_or_else(|| self.focus.clone())
    }
}

impl MenuHost for PreviewPanel {
    fn menu_slot(&mut self) -> &mut Option<Menu> {
        &mut self.menu
    }

    fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }
}

impl PreviewPanel {
    /// `cell_width` 说一个字在终端里占几格。
    pub fn new(cell_width: fn(char) -> u8, window: AnyWindowHandle, cx: &mut Context<Self>) -> Self {
        Self {
            workspaces: HashMap::new(),
            servers: lsp::Servers::default(),
            ws: 0,
            input: Input::default(),
            focus: cx.focus_handle(),
            menu: None,
            split_drag: false,
            wrap: false,
            source: false,
            cell_width,
            window,
        }
    }

    /// 之后的操作和画的都是 workspace `ws` 的标签，它的文件经 `project` 读写。app 每次对预览栏做什么、画它之前
    /// 都先调。换了 workspace 时重画：app 缓存着它，栏的位置大小不变时照搬上一帧。远端的文件监听不到，切回来时
    /// 不比大小和修改时间，不自己重读。
    pub fn set_workspace(&mut self, ws: WorkspaceId, project: ProjectHost, cx: &mut Context<Self>) {
        self.workspaces.entry(ws).or_default().project = project;
        if self.ws != ws {
            self.ws = ws;
            cx.notify();
        }
    }

    /// 换上 app 画预览栏时的字体、栏宽这些；和上次不同时返回真，app 缓存着它，要叫它重画。
    pub fn set_input(&mut self, input: Input) -> bool {
        let changed = self.input != input;
        self.input = input;
        changed
    }

    /// workspace `ws` 最近读到的 git 状态，改动标记和 diff 按它算。和上次交来的不是同一份时，重算各标签的
    /// 改动标记，这个文件的改动变了的 diff 标签记下要重读。主仓库换了根目录时在单独的线程上解析它的真实路径，
    /// 解析好了再重算一遍。
    pub fn set_git(&mut self, ws: WorkspaceId, git: Option<Arc<git::Repos>>, cx: &mut Context<Self>) {
        let tabs = self.workspaces.entry(ws).or_default();
        let same = crate::git_view::same_repos(&tabs.git, &git);
        if same {
            return;
        }
        let old = std::mem::replace(&mut tabs.git, git);
        for preview in &mut tabs.tabs {
            preview.git_changed(old.as_deref(), tabs.git.as_deref(), tabs.real_root.as_ref());
        }
        // 预览栏是缓存的视图，改动标记变了要自己通知才重画。
        cx.notify();
        let Some(root) = tabs.git.as_ref().map(|git| git.main.root.clone()) else {
            return;
        };
        if tabs.real_root.as_ref().is_some_and(|(known, _)| *known == root) {
            return;
        }
        // 解析好之前先按字面路径占上，扫描接连换来新的 git 状态时不再起线程；按它比和不比一样。
        tabs.real_root = Some((root.clone(), root.clone()));
        // 别的主机上的仓库在本机解析不了，按字面路径比。
        if tabs.project.is_remote() {
            return;
        }
        let job = crate::fs_probe::off_thread(
            {
                let root = root.clone();
                move || fs::canonicalize(&root).ok()
            },
            None,
        );
        cx.spawn(async move |this, cx| {
            let Some(real) = job.await else {
                return;
            };
            this.update(cx, |this, cx| {
                // 解析的期间 workspace 关了或换了仓库的不要。
                let Some(tabs) = this.workspaces.get_mut(&ws) else {
                    return;
                };
                if tabs.git.as_ref().is_none_or(|git| git.main.root != root) {
                    return;
                }
                tabs.real_root = Some((root, real));
                for preview in &mut tabs.tabs {
                    preview.refresh_marks(tabs.git.as_deref(), tabs.real_root.as_ref());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// workspace `ws`（为空时所有 workspace）里改过没存的文件有几个。
    pub fn unsaved(&self, ws: Option<WorkspaceId>) -> usize {
        self.workspaces
            .iter()
            .filter(|(id, _)| ws.is_none_or(|ws| ws == **id))
            .flat_map(|(_, tabs)| &tabs.tabs)
            .filter(|tab| tab.dirty())
            .count()
    }

    /// 放弃 workspace `ws`（为空时所有 workspace）里没存的修改，那些标签退出编辑：关 workspace、关窗口时
    /// 问过了，之后的确认不再为它们问一次。
    pub fn discard_edits(&mut self, ws: Option<WorkspaceId>, cx: &mut Context<Self>) {
        for (_, tabs) in self.workspaces.iter_mut().filter(|(id, _)| ws.is_none_or(|ws| ws == **id)) {
            for tab in tabs.tabs.iter_mut().filter(|tab| tab.dirty()) {
                tab.editor = None;
            }
        }
        cx.notify();
    }

    /// workspace `ws` 关掉了，丢掉它的标签，连同 GPUI 里解码的图片，和关标签时一样。
    pub fn forget_workspace(&mut self, ws: WorkspaceId, cx: &mut App) {
        for tab in self.workspaces.remove(&ws).iter().flat_map(|tabs| &tabs.tabs) {
            tab.release_image(cx);
        }
    }

    /// workspace `ws` 有开着的文件标签，在不在最前都算。
    pub fn shown(&self, ws: WorkspaceId) -> bool {
        self.workspaces.get(&ws).is_some_and(|tabs| !tabs.tabs.is_empty())
    }

    /// workspace `ws` 的预览在最前，盖住终端区或者停靠着、是当前的那边。
    pub fn current(&self, ws: WorkspaceId) -> bool {
        self.workspaces.get(&ws).is_some_and(|tabs| !tabs.tabs.is_empty() && tabs.front)
    }

    /// workspace `ws` 的预览在最前，盖在终端区上。
    pub fn front(&self, ws: WorkspaceId) -> bool {
        self.current(ws) && self.workspaces[&ws].dock.is_none()
    }

    /// workspace `ws` 的预览停靠在哪，没有文件标签或盖着终端区时为空。
    pub fn dock(&self, ws: WorkspaceId) -> Option<Dock> {
        self.workspaces.get(&ws).filter(|tabs| !tabs.tabs.is_empty()).and_then(|tabs| tabs.dock)
    }

    /// 把当前 workspace 的预览停靠到终端区的 `side` 一侧，已经停靠着时只换一侧、大小不变；为空时改回盖住终端区。
    pub fn set_dock(&mut self, side: Option<Direction>, cx: &mut Context<Self>) {
        let tabs = self.tabs_mut();
        let ratio = tabs.dock.map_or(0.5, |dock| dock.ratio);
        tabs.dock = side.map(|side| Dock { side, ratio });
        cx.notify();
    }

    /// 停靠着的预览占终端区的比例，限在 `DOCK_RATIO` 里。
    pub fn set_dock_ratio(&mut self, ratio: f32) {
        if let Some(dock) = &mut self.tabs_mut().dock {
            dock.ratio = ratio.clamp(*DOCK_RATIO.start(), *DOCK_RATIO.end());
        }
    }

    /// 让 workspace `ws` 的预览退到终端后面，切到终端标签、焦点要交给终端时用；标签都留着。
    pub fn send_back(&mut self, ws: WorkspaceId) {
        if let Some(tabs) = self.workspaces.get_mut(&ws) {
            tabs.front = false;
        }
    }

    /// 让当前 workspace 的预览到最前；本来不在最前时告诉 app。
    fn bring_front(&mut self, cx: &mut Context<Self>) {
        let previews = self.tabs_mut();
        if !std::mem::replace(&mut previews.front, true) {
            cx.emit(PreviewEvent::Fronted);
        }
    }

    /// 自动换行、Markdown 显示源码这两个开关，app 随窗口存档。
    pub fn wrap(&self) -> bool {
        self.wrap
    }

    pub fn source(&self) -> bool {
        self.source
    }

    /// 换上存档里的两个开关。
    pub fn set_options(&mut self, wrap: bool, source: bool) {
        (self.wrap, self.source) = (wrap, source);
    }

    /// 当前 workspace 的标签。
    fn tabs(&self) -> Option<&PreviewTabs> {
        self.workspaces.get(&self.ws)
    }

    fn tabs_mut(&mut self) -> &mut PreviewTabs {
        self.workspaces.entry(self.ws).or_default()
    }

    /// 当前预览标签的文件。
    fn preview(&self) -> Option<&Preview> {
        self.tabs()?.active()
    }

    /// 当前 workspace 的第 `ix` 个预览标签。
    fn tab_at(&self, ix: usize) -> Option<&Preview> {
        self.tabs()?.tabs.get(ix)
    }

    /// 当前 workspace 显示着的预览标签：当前的，分屏时还有另一块里的。
    fn shown_tabs(&self) -> Vec<usize> {
        self.tabs().map(|tabs| tabs.shown().collect()).unwrap_or_default()
    }

    /// 当前 workspace 的文件在哪台机器上。
    fn project(&self) -> ProjectHost {
        self.tabs().map(|tabs| tabs.project.clone()).unwrap_or_default()
    }

    fn preview_mut(&mut self) -> Option<&mut Preview> {
        self.workspaces.get_mut(&self.ws)?.active_mut()
    }

    fn preview_shown(&self) -> bool {
        self.shown(self.ws)
    }

    /// 切换自动换行。换行时列表不能横着滚，横向滚过的先滚回左边，不然文字一直错开着。
    fn toggle_preview_wrap(&mut self, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        for preview in self.workspaces.values().flat_map(|tabs| &tabs.tabs) {
            let handle = preview.scroll.0.borrow().base_handle.clone();
            handle.set_offset(gpui::point(px(0.), handle.offset().y));
        }
        self.wrap_editors(cx);
        cx.emit(PreviewEvent::OptionsChanged);
        cx.notify();
    }

    /// Markdown 文件在排版和源码之间切。
    fn toggle_preview_source(&mut self, cx: &mut Context<Self>) {
        self.source = !self.source;
        cx.emit(PreviewEvent::OptionsChanged);
        cx.notify();
    }

    /// 在预览栏里打开 `path` 并切到它的标签：`pin` 时开成固定标签，否则开成临时标签；已经开着
    /// 时重读一次。文件树跟着定位到它。读完是能编辑的文本正文就换成编辑器，焦点不动；临时标签
    /// 改了才固定下来。
    pub fn open(&mut self, path: &Path, pin: bool, cx: &mut Context<Self>) {
        self.open_tab(path, None, pin, cx);
    }

    /// 打开 `path`，再选中第 `line` 行（从 0 数）、滚到中间；正文是编辑器时在编辑器里选中它，有 `hit`
    /// （这一行里的字节范围）时只选中那段，免得接着打字把整行换掉。
    pub fn open_at(&mut self, path: &Path, line: usize, hit: Option<Range<usize>>, pin: bool, cx: &mut Context<Self>) {
        self.open(path, pin, cx);
        // 排版视图不按行定位，显示着排版的 Markdown 先切到源码，选中的那一行才看得到。
        if self.preview().is_some_and(|preview| preview.path == path && self.markdown_shown(preview)) {
            self.toggle_preview_source(cx);
        }
        if let Some(preview) = self.preview_mut().filter(|preview| preview.path == path) {
            preview.selection = Some((line, line));
            preview.hit = hit.clone().map(|hit| (line, hit));
            preview.reveal.set(Some((line, ScrollStrategy::Center)));
            if let Some(editor) = &mut preview.editor {
                match hit {
                    Some(hit) => editor.select_in_line(line, hit, cx),
                    None => editor.select_lines(line..line + 1, cx),
                }
                editor.center_on(line, cx);
            }
        }
    }

    /// 打开 `path` 的普通标签（`diff` 为空）或 diff 标签。
    fn open_tab(&mut self, path: &Path, diff: Option<DiffTarget>, pin: bool, cx: &mut Context<Self>) {
        let shown = self.preview_shown();
        // 提交里的文件工作区里不一定还有，文件树不跟过去。
        let reveal = diff.as_ref().is_none_or(|diff| !matches!(diff.side, git::DiffSide::Commit { .. }));
        let previews = self.tabs_mut();
        let before = previews.active().map(|tab| tab.cancel.clone());
        let replaced = previews.open(path, diff, pin);
        if let Some(old) = replaced {
            old.release_image(cx);
        }
        self.release_hidden(before, cx);
        if shown {
            self.bring_front(cx);
        } else {
            self.tabs_mut().front = true;
            cx.emit(PreviewEvent::Opened);
        }
        if reveal {
            cx.emit(PreviewEvent::Reveal(path.to_path_buf()));
        }
        let active = self.tabs_mut().active;
        self.load_tab(active, cx);
        cx.notify();
    }

    /// 切到第 `ix` 个预览标签：文件树跟着定位到它，还没读过或者磁盘上变过就读。在不在最前不变。
    fn activate_preview(&mut self, ix: usize, cx: &mut Context<Self>) {
        let previews = self.tabs_mut();
        let Some(tab) = previews.tabs.get(ix) else {
            return;
        };
        let path = tab.path.clone();
        let before = previews.active().map(|tab| tab.cancel.clone());
        previews.activate(ix);
        self.release_hidden(before, cx);
        cx.emit(PreviewEvent::Reveal(path));
        self.reload_if(Preview::stale, cx);
        cx.notify();
    }

    /// 原来当前的标签（按它的 `cancel` 认）换下去、不再显示了：图片的解码结果先放掉，切回来时再解码。
    fn release_hidden(&self, before: Option<Arc<AtomicBool>>, cx: &mut App) {
        let Some(tabs) = self.tabs() else {
            return;
        };
        let shown = |tab: &Preview| tabs.shown().any(|ix| std::ptr::eq(&tabs.tabs[ix], tab));
        if let Some(old) = tabs.tabs.iter().find(|tab| before.as_ref().is_some_and(|b| Arc::ptr_eq(&tab.cancel, b)))
            && !shown(old)
        {
            old.release_image(cx);
        }
    }

    /// 只留下 `keep` 为真的预览标签，当前标签关掉了就切到旁边的。都关掉时预览栏收起，焦点在
    /// 预览栏上的交回终端。要关的标签里有改过没存的，先问存还是放弃。
    fn retain_previews(
        &mut self,
        mut keep: impl FnMut(usize, &Preview) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tabs = self.tabs().map_or(&[][..], |tabs| &tabs.tabs[..]);
        let closing: Vec<_> = tabs.iter().enumerate().filter(|(ix, tab)| !keep(*ix, tab)).map(|(_, tab)| tab).collect();
        let dirty = closing.iter().filter(|tab| tab.dirty()).count();
        if dirty == 0 {
            self.close_previews(keep, window, cx);
            return;
        }
        let unsaved: Vec<_> = closing.iter().filter_map(|tab| tab.unsaved_area()).collect();
        let names: Vec<_> = closing.iter().filter(|tab| tab.dirty()).map(|tab| tab.name()).collect();
        // 问的期间标签可能挪了位置，按身份记下要关的。
        let closing: Vec<_> = closing.iter().map(|tab| (tab.path.clone(), tab.diff.clone())).collect();
        let (ws, answer) = (self.ws, self.ask_unsaved(&names, window, cx));
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await.ok();
            if answer == Some(edit::UNSAVED_SAVE) {
                let Ok(saves) = this.update_in(cx, |this, window, cx| {
                    unsaved.into_iter().map(|area| this.save(area, window, cx)).collect::<Vec<_>>()
                }) else {
                    return;
                };
                // 有一个没存下（不覆盖、写不成）就都不关，留着给人看。
                if !futures::future::join_all(saves).await.into_iter().all(|saved| saved) {
                    return;
                }
            } else if answer != Some(edit::UNSAVED_DISCARD) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                // 问的期间切到了别的 workspace 时不关，免得关到那边同名的标签。
                if this.ws != ws {
                    return;
                }
                this.close_previews(|_, tab| !closing.contains(&(tab.path.clone(), tab.diff.clone())), window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn close_previews(
        &mut self,
        keep: impl FnMut(usize, &Preview) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focused = self.focus.contains_focused(window, cx);
        let previews = self.tabs_mut();
        let before = previews.active().map(|tab| (tab.path.clone(), tab.diff.clone()));
        let closed = previews.retain(keep);
        if closed.is_empty() {
            return;
        }
        for tab in &closed {
            tab.release_image(cx);
        }
        if !self.preview_shown() {
            cx.emit(PreviewEvent::Closed { focused });
        } else if self.preview().map(|tab| (tab.path.clone(), tab.diff.clone())) != before {
            let active = self.tabs_mut().active;
            self.activate_preview(active, cx);
            // 关掉的标签带走了输入框的焦点，焦点交给换上来的标签。
            if focused {
                window.focus(&self.focus_handle(cx), cx);
            }
        } else {
            // 分屏的另一块可能换上了别的标签。
            self.reload_if(Preview::stale, cx);
        }
        cx.notify();
    }

    /// 关掉各 workspace 里 `path` 和它下面的文件的标签（连同它们的 diff 标签）：主机 `host`（`ProjectHost::name`）
    /// 上的这个文件删掉了。文件在哪个 workspace 里删的都一样，几个 workspace 可能开在同一个目录下；别的主机上
    /// 同一个路径是另一个文件，不动。只有当前 workspace 关完了发事件，别的 workspace 换上的当前标签切回去时由
    /// `refresh_if_changed` 读。改过没存的标签留着，存的时候再建出文件。
    pub fn close_under(&mut self, path: &Path, host: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let keep = |_: usize, preview: &Preview| !preview.path.starts_with(path) || preview.dirty();
        let current = self.ws;
        let others = self.workspaces.iter_mut().filter(|(ws, tabs)| **ws != current && tabs.project.name() == host);
        for (_, tabs) in others {
            for tab in tabs.retain(keep) {
                tab.release_image(cx);
            }
        }
        if self.project().name() == host {
            self.retain_previews(keep, window, cx);
        }
    }

    /// 主机 `host` 上的 `from` 改了名或挪到了 `to`：各 workspace 里那台主机上它和它下面的文件的预览标签都
    /// 跟过去（剪贴板整个窗口一份，可以跨 workspace 挪）。当前 workspace 的当前标签换了就重读，别的等切过去时再读。
    pub fn moved(&mut self, from: &Path, to: &Path, host: Option<&str>, cx: &mut Context<Self>) {
        let same_host = self.workspaces.values_mut().filter(|tabs| tabs.project.name() == host);
        for old in same_host.flat_map(|tabs| tabs.moved(from, to)) {
            old.release_image(cx);
        }
        for ix in self.shown_tabs() {
            if self.tab_at(ix).is_some_and(|tab| tab.content.is_none()) {
                self.load_tab(ix, cx);
            }
        }
        cx.notify();
    }

    /// 窗口切回前台、切回这个 workspace 时，当前预览的文件变过就重读；在后台时监听到的改动只等到这时。
    /// 别的标签等切过去时再看。
    pub fn refresh_if_changed(&mut self, cx: &mut Context<Self>) {
        self.reload_if(Preview::needs_refresh, cx);
    }

    /// 显示着的预览标签按 `check`（`Preview::stale` 或 `needs_refresh`）要重读就读。不看文件就定了的当场读；
    /// 跟着文件变的标签要比文件的大小和修改时间，在单独的线程上取（`fs_probe::off_thread`）。取回来时
    /// 换了 workspace、它不显示了或已经又读过一次（`cancel` 换了）就不管，切回来时会再比。
    fn reload_if(&mut self, check: fn(&Preview, Option<Stamp>) -> bool, cx: &mut Context<Self>) {
        for ix in self.shown_tabs() {
            self.reload_tab_if(ix, check, cx);
        }
    }

    fn reload_tab_if(&mut self, ix: usize, check: fn(&Preview, Option<Stamp>) -> bool, cx: &mut Context<Self>) {
        let Some(preview) = self.tab_at(ix) else {
            return;
        };
        // 拿上次记下的当作文件现在的，比出来要读的就是不看文件也知道的那些。
        if check(preview, preview.stamp) {
            self.load_tab(ix, cx);
            return;
        }
        // 没读过的上面已经定了（第一次读还在路上的不打断），不随文件变的不用比。
        if preview.content.is_none() || !preview.follows_file() || self.project().is_remote() {
            return;
        }
        let (id, path, cancel) = (self.ws, preview.path.clone(), preview.cancel.clone());
        // 起不了线程时当作变了，重读一次。
        let job = crate::fs_probe::off_thread(move || file_stamp(&path), None);
        cx.spawn(async move |this, cx| {
            let stamp = job.await;
            this.update(cx, |this, cx| {
                let current = this.shown_tabs().into_iter().find(|&ix| {
                    this.tab_at(ix).is_some_and(|preview| this.ws == id && Arc::ptr_eq(&preview.cancel, &cancel))
                });
                if let Some(ix) = current
                    && this.tab_at(ix).is_some_and(|preview| check(preview, stamp))
                {
                    this.load_tab(ix, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// 监听到 `paths` 变了：显示着的预览的文件在里面就重读。别的工作区 diff 标签记下要重读，切过去时再读；
    /// 普通标签切过去时自己比文件的改动时间。
    pub fn files_changed(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        for tab in self.workspaces.get_mut(&self.ws).into_iter().flat_map(|tabs| &mut tabs.tabs) {
            if tab.diff.is_some() && tab.affected_by(paths) {
                tab.reload = true;
            }
        }
        for ix in self.shown_tabs() {
            if self.tab_at(ix).is_some_and(|preview| preview.affected_by(paths)) {
                self.load_tab(ix, cx);
            }
        }
    }

    /// 监听说不准哪里变了（丢了事件、要求重扫）：当作所有文件都变了。显示着的预览跟着文件变的直接重读，
    /// 不按大小和修改时间比，大小没变、修改时间又被设回去的改写也认得出；别的跟着文件变的标签记下要重读，
    /// 切过去时再读，文件没了的也重读。
    pub fn all_files_changed(&mut self, cx: &mut Context<Self>) {
        for tab in self.workspaces.get_mut(&self.ws).into_iter().flat_map(|tabs| &mut tabs.tabs) {
            if tab.follows_file() {
                tab.reload = true;
            }
        }
        for ix in self.shown_tabs() {
            if self.tab_at(ix).is_some_and(Preview::follows_file) {
                self.load_tab(ix, cx);
            }
        }
    }

    /// 在后台读当前 workspace 第 `ix` 个预览标签的文件，读完换上；是文本时接着在后台高亮。diff 标签读 diff。
    fn load_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.tab_at(ix).is_some_and(|preview| preview.diff.is_some()) {
            self.load_diff(ix, cx);
            return;
        }
        let id = self.ws;
        let Some(preview) = self.tabs_mut().tabs.get_mut(ix) else {
            return;
        };
        // 起读之前就清掉要重读的标记：读的期间文件又变了时重新标上，读完不能把它抹掉。
        preview.reload = false;
        preview.cancel.store(true, Ordering::Relaxed);
        preview.cancel = Arc::new(AtomicBool::new(false));
        let cancel = preview.cancel.clone();
        let path = preview.path.clone();
        let is_markdown = runode_preview::is_markdown(&path);
        let svg = cx.svg_renderer();
        let cell_width = self.cell_width;
        let project = self.project();
        let remote = project.is_remote();
        let job = cx.background_spawn({
            let (path, svg, project) = (path.clone(), svg.clone(), project.clone());
            async move {
                if remote {
                    return (loaded(load_from(&project, &path), &svg, cell_width), None, None);
                }
                let real_path = fs::canonicalize(&path).ok();
                let stamp = file_stamp(&path);
                (loaded(load(&path), &svg, cell_width), stamp, real_path)
            }
        });
        cx.spawn(async move |this, cx| {
            let (mut content, stamp, real_path) = job.await;
            let lines = this
                .update(cx, |this, cx| {
                    let (preview, git, real_root) = this.preview_for(id, &cancel)?;
                    preview.stamp = stamp;
                    // 解析不了（文件删了）时留着上次的，重新建出来时监听到的真实路径还对得上。
                    if let Some(real_path) = real_path {
                        preview.real_path = real_path;
                    }
                    // 排版视图的旧文档在新文档解析完之前还显示着，它的图片等换上新文档时再按用没用到放。
                    let (old_highlights, old_markdown) = match preview.content.take() {
                        Some(Loaded::Text { highlights, markdown, .. }) => (highlights, markdown),
                        old => {
                            if let Some(old) = old {
                                old.release(cx);
                            }
                            (None, None)
                        }
                    };
                    let lines = match &mut content {
                        Loaded::Text { lines, highlights, markdown, truncated, .. } => {
                            *highlights = old_highlights;
                            if *truncated {
                                if let Some(old) = old_markdown {
                                    old.release(cx);
                                }
                            } else {
                                *markdown = old_markdown;
                            }
                            if let Some((anchor, head)) = &mut preview.selection {
                                let last = lines.len().saturating_sub(1);
                                *anchor = (*anchor).min(last);
                                *head = (*head).min(last);
                            }
                            Some((lines.clone(), *truncated))
                        }
                        _ => {
                            if let Some(old) = old_markdown {
                                old.release(cx);
                            }
                            preview.selection = None;
                            None
                        }
                    };
                    preview.content = Some(content);
                    preview.refresh_marks(git, real_root);
                    if preview.editor.is_none() && preview.editable() {
                        this.start_editing_quietly(id, path.clone(), cx);
                    } else {
                        this.follow_disk(id, &path, cx);
                    }
                    cx.notify();
                    lines
                })
                .ok()
                .flatten();
            let Some((lines, truncated)) = lines else {
                return;
            };
            if is_markdown && !truncated {
                let doc = cx
                    .background_spawn({
                        let (cancel, lines, path, project) =
                            (cancel.clone(), lines.clone(), path.clone(), project.clone());
                        async move {
                            let blocks = runode_preview::parse_markdown(&lines.join("\n"), &cancel)?;
                            let dir = path.parent().unwrap_or(Path::new("/"));
                            Some(markdown::Doc::new(blocks, dir, cell_width, |path| {
                                picture::picture(&project, path, &svg)
                            }))
                        }
                    })
                    .await;
                this.update(cx, |this, cx| {
                    let font_size = this.input.font_size;
                    if let Some(doc) = doc
                        && let Some((preview, ..)) = this.preview_for(id, &cancel)
                        && let Some(Loaded::Text { markdown: slot, .. }) = &mut preview.content
                    {
                        preview.markdown_view.replace_doc(slot.as_deref(), &doc, font_size);
                        let doc = Arc::new(doc);
                        if let Some(old) = slot.replace(doc.clone()) {
                            old.release_unused(&doc, cx);
                        }
                        this.load_remote_images(id, &cancel, cx);
                        cx.notify();
                    }
                })
                .ok();
            }
            let highlights = cx
                .background_spawn({
                    let cancel = cancel.clone();
                    async move { runode_preview::highlight(&path, &lines, &cancel) }
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some((preview, ..)) = this.preview_for(id, &cancel)
                    && let Some(Loaded::Text { highlights: slot, .. }) = &mut preview.content
                {
                    *slot = highlights.map(Arc::new);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// workspace `id` 里拿着 `cancel` 的那个预览标签、最近读到的 git 状态和仓库根的真实路径（`refresh_marks`
    /// 用）；标签关掉了、换了文件或又读了一次时为空。
    fn preview_for(
        &mut self,
        id: WorkspaceId,
        cancel: &Arc<AtomicBool>,
    ) -> Option<(&mut Preview, Option<&git::Repos>, Option<&RealRoot>)> {
        let tabs = self.workspaces.get_mut(&id)?;
        let preview = tabs.tabs.iter_mut().find(|preview| Arc::ptr_eq(&preview.cancel, cancel))?;
        Some((preview, tabs.git.as_deref(), tabs.real_root.as_ref()))
    }

    fn copy_preview(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.preview() else {
            return;
        };
        // 排版视图复制选中的文字；什么也没选时不复制，不会复制到看不见的源码。
        if self.markdown_shown(preview) {
            if let Some(text) = self.markdown_selected_text(preview) {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            return;
        }
        if let Some(Loaded::Diff(content)) = &preview.content {
            if let Some(text) = content.selected_text(preview.diff_selection.selection) {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            return;
        }
        if let (Some(lines), Some(range)) = (preview.lines(), preview.selected_lines()) {
            let text = lines.get(range).unwrap_or_default().join("\n");
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// 把当前标签的文件路径打进终端，源码里或编辑器里选着行时带上这几行的行号。
    fn insert_preview_path(&mut self, _: &InsertFilePath, _: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.preview() else {
            return;
        };
        let lines = if self.shown_editor(preview).is_some() {
            preview.editor_selected_lines(cx)
        } else if preview.diff.is_none() && !self.markdown_shown(preview) {
            preview.selected_lines()
        } else {
            None
        };
        let lines =
            lines.and_then(|range| Some((u32::try_from(range.start + 1).ok()?, u32::try_from(range.end).ok()?)));
        cx.emit(PreviewEvent::InsertPath { path: preview.path.clone(), lines });
    }

    fn select_all_preview(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.preview().is_some_and(|preview| self.markdown_shown(preview)) {
            self.select_all_markdown(cx);
            return;
        }
        if let Some(preview) = self.preview_mut()
            && let Some(Loaded::Diff(content)) = &preview.content
        {
            preview.diff_selection.selection = content.select_all();
            cx.notify();
            return;
        }
        if let Some(preview) = self.preview_mut()
            && let Some(count) = preview.lines().map(<[String]>::len)
        {
            preview.selection = Some((0, count.saturating_sub(1)));
            cx.notify();
        }
    }

    /// 在第 `ix` 行按下鼠标：按着 Shift 时把选区延到这一行，否则从这一行重新选。
    fn press_preview_line(&mut self, ix: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if let Some(preview) = self.preview_mut() {
            preview.selection = match preview.selection {
                Some((anchor, _)) if extend => Some((anchor, ix)),
                _ => Some((ix, ix)),
            };
            preview.selecting = true;
        }
        cx.notify();
    }

    /// 拖选时鼠标移到第 `tab` 个标签的第 `ix` 行；松开了按键就停。分屏时移到另一块里的行不算。
    fn drag_preview_line(&mut self, tab: usize, ix: usize, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.tabs().is_none_or(|tabs| tabs.active != tab) {
            return;
        }
        let Some(preview) = self.preview_mut().filter(|preview| preview.selecting) else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            preview.selecting = false;
            return;
        }
        if let Some((anchor, head)) = preview.selection
            && head != ix
        {
            preview.selection = Some((anchor, ix));
            cx.notify();
        }
    }

    /// 第 `tab` 个标签的一块，宽 `width`：顶上一条写着路径和开关，下面是正文。分屏时 `current` 说它是不是当前块，
    /// 不是时点进去先换成当前块。
    fn render_block(
        &self,
        tab: usize,
        width: f32,
        current: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let preview = self.tab_at(tab)?;
        let font = self.input.font.clone();
        let toggle = |id: &'static str, icon: &'static str, on: bool, text: Cow<'static, str>| {
            Toggle::new(id, icon, SharedString::from(text.clone()))
                .pressed(on)
                .icon_size(13.)
                .flex_none()
                .size(px(22.))
                .tooltip(tooltip(text, None))
        };
        // 这几个按钮只有按下的处理，辅助工具按不到，另外登记按下时做的事。
        let view = cx.entity().downgrade();
        let typeset = self.markdown_shown(preview);
        let buttons = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .when(preview.typesettable(), |buttons| {
                let text =
                    if typeset { rust_i18n::t!("preview.show_source") } else { rust_i18n::t!("preview.show_rendered") };
                // 悬停提示说按了会怎样，跟着状态换；报给辅助工具的名字不换，开着表示正显示源码。
                buttons.child(
                    toggle("preview-source", CODE_ICON, !typeset, text)
                        .aria_label(rust_i18n::t!("preview.show_source").into_owned())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_preview_source(cx);
                            }),
                        )
                        .on_a11y_press(view.clone(), |this, _, cx| this.toggle_preview_source(cx)),
                )
            })
            .when(matches!(&preview.content, Some(Loaded::Diff(content)) if content.editable()), |buttons| {
                let text = rust_i18n::t!("preview.edit_file");
                buttons.child(
                    Button::new("preview-edit-file", text.clone().into_owned())
                        .icon(PENCIL_ICON)
                        .icon_size(13.)
                        .with_size(ButtonSize::Icon)
                        .flex_none()
                        .size(px(22.))
                        .tooltip(tooltip(text, None))
                        .on_press_down(cx, move |this, _, cx| this.edit_diff_file(tab, cx)),
                )
            })
            // 排版视图的正文总是按栏宽换行（代码块横着滚），自动换行的开关只在源码视图、编辑器和 diff 里有；图片这类不是文字的
            // 没有可折的行，也不给。
            .when(
                !typeset && (preview.diff.is_some() || matches!(preview.content, Some(Loaded::Text { .. }))),
                |buttons| {
                    buttons.child(
                        toggle("preview-wrap", WRAP_ICON, self.wrap, rust_i18n::t!("preview.wrap"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_preview_wrap(cx);
                                }),
                            )
                            .on_a11y_press(view.clone(), |this, _, cx| this.toggle_preview_wrap(cx)),
                    )
                },
            );
        // 按钮至少留出自己的宽度，路径放不下时截断。远端的路径照那边的写法显示。
        let shown = crate::project_host::remote_path(&preview.path);
        let path = div()
            .id("preview-path")
            .aria_static_text(shown.display().to_string())
            .flex_1()
            .min_w_0()
            .truncate()
            // 分屏时当前块的路径写得更清楚。
            .text_color(cx.theme().foreground.opacity(match current {
                None => 0.55,
                Some(true) => 0.85,
                Some(false) => 0.4,
            }))
            .child(ui::display_dir(&shown))
            .tooltip(tooltip(shown.display().to_string(), None));
        // 顶上这条是界面，不跟着正文的 `preview-font-size`；不拖动窗口，标题栏在它上面。
        let header = panel_header(true, cx).pr(px(6.)).text_size(FontSize::Medium).child(path).child(buttons);
        // 正文整个报成一篇文档，以标签上的名字为名。
        let body = div()
            .id("preview-body")
            .role(Role::Document)
            .aria_label(preview.name())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .map(|body| match self.shown_editor(preview) {
                Some(editor) => body.child(self.render_editor(editor, preview.name(), font, window, cx)),
                None => body.child(self.render_preview_body(tab, preview, width, font, window, cx)),
            });
        Some(
            div()
                .id(SharedString::from(format!("preview-block:{}", preview.key())))
                .size_full()
                .min_h_0()
                .flex()
                .flex_col()
                .when(current == Some(false), |block| {
                    block.capture_any_mouse_down(cx.listener(move |this, _, _, cx| this.focus_tab(tab, cx)))
                })
                .child(header)
                .child(body),
        )
    }

    fn render_preview_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let tabs = self.tabs()?;
        let Input { width, font_size, cards, .. } = self.input;
        let blocks = match tabs.split {
            Some(split) => self.render_split(split, tabs.active, window, cx),
            None => self.render_block(tabs.active, width, None, window, cx)?.into_any_element(),
        };
        Some(
            panel_shell("preview-panel", width, cards, cx)
                .key_context("Preview")
                .track_focus(&self.focus)
                .on_action(cx.listener(Self::copy_preview))
                .on_action(cx.listener(Self::select_all_preview))
                .on_action(cx.listener(Self::insert_preview_path))
                .on_action(cx.listener(Self::go_to_line))
                .on_action(cx.listener(Self::select_next_occurrence))
                // 焦点在预览栏里时，关标签页和关分屏的快捷键关的都是预览标签。
                .on_action(cx.listener(Self::close_preview_tab))
                .on_action(cx.listener(Self::close_preview_pane))
                .on_action(cx.listener(Self::close_other_previews))
                .on_action(cx.listener(Self::close_previews_to_right))
                .on_action(cx.listener(Self::close_all_previews))
                .on_action(cx.listener(Self::keep_preview_open))
                .on_action(cx.listener(Self::split_preview_right))
                .on_action(cx.listener(Self::split_preview_down))
                .on_action(cx.listener(Self::unsplit_preview))
                .bg(cx.theme().background)
                .text_size(px(font_size))
                .child(blocks),
        )
    }

    /// 分成两块的预览：当前块显示第 `active` 个标签，中间一条能拖动改大小的分隔线。
    fn render_split(&self, split: Split, active: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let horizontal = split.axis == Axis::Horizontal;
        let (first, second) = if split.active_first { (active, split.other) } else { (split.other, active) };
        let width = self.input.width;
        let (first_width, second_width) =
            if horizontal { ((width - 1.) * split.ratio, (width - 1.) * (1. - split.ratio)) } else { (width, width) };
        let first_block = self.render_block(first, first_width, Some(first == active), window, cx);
        let second_block = self.render_block(second, second_width, Some(second == active), window, cx);
        let handle = split_handle(
            "preview-split-divider",
            !horizontal,
            rust_i18n::t!("divider.preview_split").into_owned(),
            cx,
            |this, double, _| {
                if double {
                    this.set_split_ratio(0.5);
                } else {
                    this.split_drag = true;
                }
            },
            |this, delta, _, cx| {
                let ratio = this.tabs().and_then(|tabs| tabs.split).map_or(0.5, |split| split.ratio);
                this.set_split_ratio(ratio + delta * SPLIT_STEP);
                cx.notify();
            },
        )
        .absolute()
        .map(|handle| {
            let offset = px(-DIVIDER_GRAB_WIDTH / 2.);
            if horizontal {
                handle.top_0().h_full().w(px(DIVIDER_GRAB_WIDTH)).left(relative(split.ratio)).ml(offset)
            } else {
                handle.left_0().w_full().h(px(DIVIDER_GRAB_WIDTH)).top(relative(split.ratio)).mt(offset)
            }
        });
        // 拖着分隔线时鼠标出了预览栏也接着跟，松开就停。
        let drag = self.split_drag.then(|| {
            let view = cx.weak_entity();
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let moved = view.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        moved
                            .update(cx, |this, cx| {
                                if event.pressed_button != Some(MouseButton::Left) {
                                    this.split_drag = false;
                                } else if horizontal {
                                    this.set_split_ratio((event.position.x - bounds.origin.x) / bounds.size.width);
                                } else {
                                    this.set_split_ratio((event.position.y - bounds.origin.y) / bounds.size.height);
                                }
                                cx.notify();
                            })
                            .ok();
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                            view.update(cx, |this, cx| {
                                this.split_drag = false;
                                cx.notify();
                            })
                            .ok();
                        }
                    });
                },
            )
            .absolute()
            .size_full()
        });
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .when(!horizontal, |el| el.flex_col())
            .child(
                div()
                    .flex_none()
                    .map(|el| {
                        if horizontal {
                            el.w(relative(split.ratio)).h_full()
                        } else {
                            el.h(relative(split.ratio)).w_full()
                        }
                    })
                    .min_w_0()
                    .min_h_0()
                    .children(first_block),
            )
            .child(
                div()
                    .flex_none()
                    .bg(cx.theme().border)
                    .map(|el| if horizontal { el.w(px(1.)).h_full() } else { el.h(px(1.)).w_full() }),
            )
            .child(div().flex_1().min_w_0().min_h_0().children(second_block))
            .child(handle)
            .children(drag)
            .into_any_element()
    }

    /// 分屏时前一块占的比例，限在 `SPLIT_RATIO` 里。
    fn set_split_ratio(&mut self, ratio: f32) {
        if let Some(split) = &mut self.tabs_mut().split {
            split.ratio = ratio.clamp(*SPLIT_RATIO.start(), *SPLIT_RATIO.end());
        }
    }

    /// 第 `tab` 个标签显示在分屏的另一块里时把当前块换过去，否则不动。
    fn focus_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
        if self.tabs().is_some_and(|tabs| tabs.other() == Some(tab)) {
            self.activate_preview(tab, cx);
        }
    }
}

impl Render for PreviewPanel {
    /// 当前 workspace 的预览；没有标签时什么也不画。app 把它摆成两种样子：在最前时盖满终端区，挡住下面终端的
    /// 鼠标事件，终端不改尺寸，退到后面时原样露出来；停靠着时摆在终端区的一侧，和终端并排。标签的右键菜单也画在这里。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.focus_menu(window, cx);
        let Some(panel) = self.render_preview_panel(window, cx) else {
            return div().into_any_element();
        };
        panel
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            // 停靠着时点进预览，它成了当前的那边。
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.bring_front(cx)))
            .children(self.render_context_menu(window, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 图片文件解码后太大时按太大处理，不交给 GPUI 解码：BMP 的头里写着 10000×10000，解开要 400MB。
    #[test]
    fn images_too_large_to_decode_are_notes() {
        let mut bmp = vec![0u8; 54];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&54u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&10_000i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&10_000i32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        let svg = SvgRenderer::new(Arc::new(()));
        let cell_width = |_: char| -> u8 { 1 };
        let load = |bytes: Vec<u8>| loaded(Content::Image { format: ImageFormat::Bmp, bytes }, &svg, cell_width);
        assert!(matches!(load(bmp.clone()), Loaded::Note(Note::TooLarge)));
        bmp[18..22].copy_from_slice(&10i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&10i32.to_le_bytes());
        assert!(matches!(load(bmp), Loaded::Image(_)));
    }

    #[test]
    fn picks_the_widest_line() {
        let lines = |texts: &[&str]| texts.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let cell_width = |ch: char| -> u8 { if ch.is_ascii() { 1 } else { 2 } };
        assert_eq!(widest_line(&lines(&["ab", "abcd", "中"]), cell_width), 1);
        // 按画出来的宽度比：汉字两格，制表符展开到下一个制表位。
        assert_eq!(widest_line(&lines(&["abcde", "中文字"]), cell_width), 1);
        assert_eq!(widest_line(&lines(&["abcdefg", "\t\t"]), cell_width), 1);
        assert_eq!(widest_line(&[], cell_width), 0);
    }

    /// 工作区的 diff 标签在听不到文件事件时（窗口在后台、切到了别的 workspace）文件又改了，回来时
    /// 照文件的大小和修改时间认出要重读；暂存区的不随文件变，等扫描。
    #[test]
    fn worktree_diff_tabs_compare_file_stamps() {
        let root = std::env::temp_dir().join(format!("rdr-diff-stamp-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("a.bin");
        fs::write(&path, b"one").unwrap();
        let tab = |side: git::DiffSide| {
            let target = DiffTarget { root: root.clone(), rel: "a.bin".into(), old_rel: None, side };
            let mut tab = Preview::new(path.clone(), Some(target), false);
            tab.content = Some(Loaded::Note(Note::Binary));
            tab.stamp = file_stamp(&path);
            tab
        };
        let (worktree, index) = (tab(git::DiffSide::Worktree), tab(git::DiffSide::Index));
        assert!(!worktree.stale(file_stamp(&path)) && !index.stale(file_stamp(&path)));
        fs::write(&path, b"three").unwrap();
        assert!(worktree.stale(file_stamp(&path)), "文件变了，工作区的 diff 要重读");
        assert!(!index.stale(file_stamp(&path)), "暂存区的 diff 等扫描");
        fs::remove_dir_all(&root).ok();
    }

    /// 说不准哪里变了时（`all_files_changed`）直接重读的是跟着文件变的标签：普通标签和工作区的 diff 标签，
    /// 暂存区的 diff 等扫描。
    #[test]
    fn plain_and_worktree_diff_tabs_follow_the_file() {
        let path = PathBuf::from("/repo/a.rs");
        let diff = |side: git::DiffSide| {
            let target = DiffTarget { root: "/repo".into(), rel: "a.rs".into(), old_rel: None, side };
            Preview::new(path.clone(), Some(target), false)
        };
        assert!(Preview::new(path.clone(), None, false).follows_file());
        assert!(diff(git::DiffSide::Worktree).follows_file());
        assert!(!diff(git::DiffSide::Index).follows_file());
    }

    /// 记下要重读的普通标签切过去时一定重读，不看大小和修改时间：文件没了时记着的和读到的都是空，也要重读。
    #[test]
    fn a_plain_tab_marked_for_reload_is_stale_even_if_the_file_is_gone() {
        let mut tab = Preview::new(PathBuf::from("/nonexistent/runode-preview/a.rs"), None, false);
        tab.content = Some(Loaded::Note(Note::Binary));
        tab.stamp = None;
        assert!(!tab.stale(None));
        tab.reload = true;
        assert!(tab.stale(None));
    }

    /// 刚开的标签第一次读还在路上，切回来时不打断；后台 workspace 里跟着改名换上、还没读过的标签切回来要读。
    #[test]
    fn a_tab_moved_in_the_background_is_read_when_shown_again() {
        let mut previews = PreviewTabs::default();
        previews.open(Path::new("/nonexistent/runode-preview/a.rs"), None, true);
        assert!(!previews.tabs[0].needs_refresh(None));
        previews.moved(Path::new("/nonexistent/runode-preview"), Path::new("/nonexistent/runode-moved"));
        assert!(previews.tabs[0].needs_refresh(None));
    }
}
