//! 预览栏里的 diff 标签，内联显示差异：从 Git 面板点开改动的文件（工作区、已暂存或
//! 某个提交里的），整篇显示，没改的行照常排着，删掉的行红底插在原来的位置，加的行绿底，左边是
//! 新行号和正负号，按文件类型高亮；成对的删掉和加的行里真正改了的字再垫深一点的底色。每块改动
//! 前面一行块头，工作区和暂存区的块头上有按块暂存、取消暂存的复选框和放弃这一块的按钮。顶上一条能跳到上一处、下一处改动，打开时先滚到第一处。
//! 正文能按字拖选，复制出来的是原文，不带行号和正负号。
//!
//! 整篇 diff 由 `runode_git::Repo::file_view` 读；工作区和暂存区的 diff 跟着扫描结果重读，
//! 滚动位置不动，文件已经没有这种改动时写一句「没有改动」，标签留着。

use crate::ui::theme::ActiveTheme as _;
use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::i18n::action_for;
use crate::ui::{
    a11y::{A11yPress, PressDown as _, StaticText},
    button::{Button, ButtonSize},
    checkbox::Checkbox,
    font_size::FontSize,
    hsla,
    icons::{ARROW_DOWN_ICON, SPARKLE_ICON},
    input::word_range_at,
    panel::{added_label, removed_label},
    scrollbar::{row_markers, scrollbar},
    theme::{ADDED, REMOVED, RENAMED},
    tooltip::tooltip,
};
use gpui::{
    AnyElement, App, Axis, Context, DispatchPhase, HighlightStyle, Image, ListHorizontalSizingBehavior, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, PromptButton, PromptLevel, Role, ScrollStrategy,
    SharedString, StyledText, Toggled, Window, canvas, combine_highlights, div, point, prelude::*, px, svg,
    uniform_list,
};
use runode_git::{self as git, DiffRow, DiffSide, DiffView, FileStatus, HunkAction, LineKind, hunk_actionable};
use runode_preview::Span;

use super::{
    ARROW_UP_ICON, BODY_PADDING, Loaded, MAX_COLUMNS, Note, PreviewEvent, PreviewPanel, ROW_EXTRA_HEIGHT,
    body::{TEXT_RIGHT_PADDING, WRAP_SLACK, highlight_style, shown_text},
    file_stamp, gpui_format,
    markdown::{
        select::{MdPos, ordered, selected_range},
        text::{MdText, Texts, hit},
    },
    picture, right_fade, shown_width,
    wrap::{WrapCache, Wrapped, segment},
};

/// 顶上那一条的高度。
const TOOLBAR_HEIGHT: f32 = 26.;
/// 行号后面正负号那一栏的宽度。
const SIGN_WIDTH: f32 = 14.;

/// 预览栏里看哪个文件的哪种 diff。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffTarget {
    /// 文件所在仓库的根目录。
    pub root: PathBuf,
    /// 相对仓库根的路径；改名的文件 `old_rel` 是原来的路径。
    pub rel: PathBuf,
    pub old_rel: Option<PathBuf>,
    pub side: DiffSide,
}

/// diff 标签读到的东西。
pub(super) struct DiffContent {
    view: Arc<DiffView>,
    /// 删掉的行的原文，按出现的先后，给高亮用；`removed_at` 和 `view.rows` 一一对应，删掉的行是它在
    /// `removed` 里的下标。
    removed: Arc<Vec<String>>,
    removed_at: Vec<Option<usize>>,
    /// 新文件各行和删掉的各行的高亮，后台做完之前为空；重读时留着上一次的，行对不上也只是颜色暂时不准。
    new_spans: Option<Arc<Vec<Vec<Span>>>>,
    removed_spans: Option<Arc<Vec<Vec<Span>>>>,
    /// 块里各行真正改了的字（`word_changes`），和高亮一起在后台做；重读时清掉，免得标到别的字上。
    words: Option<Arc<WordChanges>>,
    /// 各块块头在 `view.rows` 里的位置，跳到上一处、下一处改动用。
    headers: Vec<usize>,
    /// 画出来最宽的一行在 `view.rows` 里的位置，列表按它的宽度横向滚动。
    widest: usize,
    /// 自动换行时折好的各段。
    wrap: WrapCache,
}

/// diff 正文里的选择。
#[derive(Default)]
pub(super) struct DiffSelection {
    /// 选区：按下的那端和现在拖到的那端。`row` 是 `view.rows` 里的位置，`offset` 是整行 `shown_text` 里的
    /// 字节，`text` 总是 0，换行的宽度变了也不用换算。
    pub selection: Option<(MdPos, MdPos)>,
    /// 按着鼠标在拖选。
    selecting: bool,
    /// 这一帧画着的各段文字；一段的键是 `view.rows` 里的位置和它在整行 `shown_text` 里从第几个字节起。
    texts: Texts,
}

impl DiffSelection {
    /// 鼠标在 `position` 时落在哪一行的哪个字；没有画着的文字时为空。
    fn hit(&self, position: Point<Pixels>) -> Option<MdPos> {
        hit(&self.texts.borrow(), position).map(|pos| MdPos { row: pos.row, text: 0, offset: pos.text + pos.offset })
    }
}

impl DiffContent {
    /// `cell_width` 说一个字占几格，挑最宽的行用。
    fn new(view: DiffView, cell_width: fn(char) -> u8) -> Self {
        let mut removed = Vec::new();
        let mut removed_at = Vec::with_capacity(view.rows.len());
        let mut headers = Vec::new();
        let (mut widest, mut widest_len) = (0, 0);
        for (ix, row) in view.rows.iter().enumerate() {
            let mut at = None;
            if let DiffRow::Header(_) = row {
                headers.push(ix);
            }
            if let DiffRow::Hunk { hunk, line } = *row {
                let line = &view.file.hunks[hunk].lines[line];
                if line.kind == LineKind::Removed {
                    at = Some(removed.len());
                    removed.push(line.text.clone());
                }
            }
            removed_at.push(at);
            let len = shown_width(row_text(&view, row, &removed, at), cell_width);
            if len > widest_len {
                (widest, widest_len) = (ix, len);
            }
        }
        Self {
            view: Arc::new(view),
            removed: Arc::new(removed),
            removed_at,
            new_spans: None,
            removed_spans: None,
            words: None,
            headers,
            widest,
            wrap: WrapCache::default(),
        }
    }

    /// 第 `ix` 行的原文；块头不能选，为空。
    fn selectable(&self, ix: usize) -> Option<&str> {
        let row = self.view.rows.get(ix).filter(|row| !matches!(row, DiffRow::Header(_)))?;
        Some(row_text(&self.view, row, &self.removed, self.removed_at[ix]))
    }

    /// 选区 `selection` 的原文，一行一行，不带行号、正负号和块头；没选中时为空。
    pub(super) fn selected_text(&self, selection: Option<(MdPos, MdPos)>) -> Option<String> {
        let (start, end) = ordered(selection.filter(|(anchor, head)| anchor != head)?);
        let lines: Vec<_> = (start.row..=end.row)
            .filter_map(|ix| {
                let line = self.selectable(ix)?;
                let source = |shown| runode_preview::source_offset(line, shown, MAX_COLUMNS);
                let from = if ix == start.row { source(start.offset) } else { 0 };
                let to = if ix == end.row { source(end.offset) } else { line.len() };
                Some(&line[from..to])
            })
            .collect();
        Some(lines.join("\n")).filter(|text| !text.is_empty())
    }

    /// 整篇的选区；没有能选的行时为空。
    pub(super) fn select_all(&self) -> Option<(MdPos, MdPos)> {
        let mut rows = (0..self.view.rows.len()).filter(|&ix| self.selectable(ix).is_some());
        let first = rows.next()?;
        let last = rows.next_back().unwrap_or(first);
        let offset = shown_text(self.selectable(last)?).len();
        Some((MdPos { row: first, ..MdPos::default() }, MdPos { row: last, text: 0, offset }))
    }

    /// 加了几行、删了几行。
    pub(super) fn stat(&self) -> (usize, usize) {
        (self.view.file.added, self.view.file.removed)
    }

    /// 列表第 `row` 行（换行时是折出来的一段）在新文件里对应的行，从 0 数。
    pub(super) fn new_line_at(&self, row: usize, wrapped: Option<&Wrapped>) -> Option<usize> {
        let item = wrapped.map_or(Some(row), |wrapped| wrapped.rows.get(row).map(|(item, _)| *item));
        new_line_near(&self.view, item.unwrap_or(usize::MAX))
    }

    /// 新的一边是能打开来编辑的文件：删掉的文件和子模块的条目不是。不查文件现在还在不在工作区。
    pub(super) fn editable(&self) -> bool {
        self.view.file.status != FileStatus::Deleted && !self.view.file.gitlink
    }

    /// 后台的高亮还没做完。换上新读的 diff 时挪过来了旧的高亮，那两份不空，`words` 却是空的，
    /// 所以要连它一起看，不然这时被下一次读取取消掉，就再也不重算了。
    fn unhighlighted(&self) -> bool {
        self.new_spans.is_none() || self.removed_spans.is_none() || self.words.is_none()
    }
}

/// `rows` 第 `item` 行在新文件里对应的行，从 0 数：删掉的行和块头取它后面最近的一行新文件的行，后面
/// 没有时取前面的；`item` 超出时从最后一行算。
fn new_line_near(view: &DiffView, item: usize) -> Option<usize> {
    let new = |row: &DiffRow| match *row {
        DiffRow::Context { new, .. } => Some(new),
        DiffRow::Hunk { hunk, line } => view.file.hunks[hunk].lines[line].new,
        DiffRow::Header(_) => None,
    };
    let item = item.min(view.rows.len().checked_sub(1)?);
    let line = view.rows[item..].iter().chain(view.rows[..item].iter().rev()).find_map(new)?;
    usize::try_from(line).ok()?.checked_sub(1)
}

/// 一行的原文：块外和块里没改的、加的行用新文件的全文（没读全文时用 diff 里的）；删掉的行用 diff
/// 里的；块头是块头。
fn row_text<'a>(view: &'a DiffView, row: &DiffRow, removed: &'a [String], at: Option<usize>) -> &'a str {
    match *row {
        DiffRow::Header(hunk) => &view.file.hunks[hunk].header,
        DiffRow::Context { new, .. } => view.new_line(new).unwrap_or_default(),
        DiffRow::Hunk { hunk, line } => {
            let line = &view.file.hunks[hunk].lines[line];
            match (at, line.new) {
                (Some(at), _) => &removed[at],
                (None, Some(new)) => view.new_line(new).unwrap_or(&line.text),
                (None, None) => &line.text,
            }
        }
    }
}

/// 块里各行改了的字节范围，按 `[块][行]` 放，范围是这一行 `row_text` 里的位置。
type WordChanges = Vec<Vec<Vec<Range<usize>>>>;

/// 每块里紧跟着的一串删掉的行和一串加的行按先后一一配对，用 `git::changed_words` 找出各自改了哪些字；
/// 配不上对的行不标。`cancel` 置上时提前收手，算出来的不全，反正也不会用。
fn word_changes(view: &DiffView, cancel: &AtomicBool) -> WordChanges {
    view.file
        .hunks
        .iter()
        .map(|hunk| {
            let lines = &hunk.lines;
            let run =
                |from: usize, kind| from..from + lines[from..].iter().take_while(|line| line.kind == kind).count();
            let mut words = vec![Vec::new(); lines.len()];
            let mut ix = 0;
            while ix < lines.len() {
                let removed = run(ix, LineKind::Removed);
                let added = run(removed.end, LineKind::Added);
                for (old, new) in removed.zip(added.clone()) {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let line = &lines[new];
                    let text = line.new.and_then(|new| view.new_line(new)).unwrap_or(&line.text);
                    (words[old], words[new]) = git::changed_words(&lines[old].text, text);
                }
                ix = added.end.max(ix + 1);
            }
            words
        })
        .collect()
}

impl PreviewPanel {
    /// 在预览栏里打开 `target` 的 diff 标签：`pin` 时开成固定标签，否则开成临时标签。
    pub fn open_diff(&mut self, target: DiffTarget, pin: bool, cx: &mut Context<Self>) {
        let path = target.root.join(&target.rel);
        self.open_tab(&path, Some(target), pin, cx);
    }

    /// 工作区或暂存区的 diff 标签 `preview` 这一段没有改动了、另一段还有时，指向另一段的 diff；别的为空。
    pub(super) fn other_side_with_changes(&self, preview: &super::Preview) -> Option<DiffTarget> {
        let diff = preview.diff.as_ref()?;
        let side = match diff.side {
            DiffSide::Worktree => DiffSide::Index,
            DiffSide::Index => DiffSide::Worktree,
            DiffSide::Commit { .. } => return None,
        };
        let other = DiffTarget { side, ..diff.clone() };
        super::diff_file(self.tabs()?.git.as_deref(), &other).is_some().then_some(other)
    }

    /// 按块操作做完了：当前显示的是 diff 标签时马上重读，不等扫描。
    pub fn reload_diff(&mut self, cx: &mut Context<Self>) {
        let active = self.tabs_mut().active;
        self.load_diff(active, cx);
    }

    /// 扫描结果换上以后，显示着的 diff 标签对应的 git 状态变了就重读；别的标签等切过去时再读。
    pub fn reload_stale_diff(&mut self, cx: &mut Context<Self>) {
        for ix in self.shown_tabs() {
            if self.tab_at(ix).is_some_and(|preview| preview.diff.is_some() && preview.reload) {
                self.load_diff(ix, cx);
            }
        }
    }

    /// 在后台读第 `ix` 个标签的整篇 diff，读完换上，接着在后台高亮。第一次读时滚到第一处改动，
    /// 重读时滚动位置不动。
    pub(super) fn load_diff(&mut self, ix: usize, cx: &mut Context<Self>) {
        let id = self.ws;
        let Some(tabs) = self.tabs() else {
            return;
        };
        let Some(target) = tabs.tabs.get(ix).and_then(|preview| preview.diff.clone()) else {
            return;
        };
        let repo = tabs.git.as_ref().and_then(|git| git.iter().find(|repo| repo.root == target.root));
        let repo = repo.map(|repo| tabs.project.repo(repo.repo()));
        let remote = tabs.project.is_remote();
        let Some(preview) = self.tabs_mut().tabs.get_mut(ix) else {
            return;
        };
        preview.reload = false;
        preview.cancel.store(true, Ordering::Relaxed);
        preview.cancel = Arc::new(AtomicBool::new(false));
        let cancel = preview.cancel.clone();
        let path = preview.path.clone();
        // 工作区的 diff 记下文件的大小和修改时间。先记再读：读的期间又改了的，下次比出来
        // 不一样，再读一次。
        let stamp_path = (target.side == git::DiffSide::Worktree && !remote).then(|| path.clone());
        let file = path.clone();
        let job = cx.background_spawn(async move {
            // 解析符号链接也在这里。
            let real_path = if remote { None } else { fs::canonicalize(&file).ok() };
            let stamp = stamp_path.and_then(|path| file_stamp(&path));
            // 读出错时是 git 的说明，不当成没有改动。
            let read = || -> Result<_, String> {
                let Some(repo) = repo else { return Ok(None) };
                let Some(view) = repo
                    .file_view(&target.rel, target.old_rel.as_deref(), &target.side)
                    .map_err(|err| crate::git_view::git_error_text(&err))?
                else {
                    return Ok(None);
                };
                // 二进制的图片把改之前和改之后的两张并排显示；新加的没有旧图，删掉的没有新图。
                let image = runode_preview::image_format(&target.rel).filter(|_| view.file.binary).map(|format| {
                    let max_bytes = runode_preview::MAX_IMAGE_BYTES;
                    // 哪边太大都不读进内存。
                    let options = git::ReadOptions { max_bytes };
                    let (Ok(new), Ok(old)) = (
                        repo.new_bytes(&target.rel, &target.side, options),
                        repo.old_bytes(&target.rel, target.old_rel.as_deref(), &target.side, options),
                    ) else {
                        return Loaded::Note(Note::TooLarge);
                    };
                    // 解码后太大的（几百帧的 GIF）也不交给 GPUI 解码。
                    if [&new, &old].into_iter().flatten().any(|bytes| picture::too_large_to_decode(format, bytes)) {
                        return Loaded::Note(Note::TooLarge);
                    }
                    let image = |bytes: Vec<u8>| Arc::new(Image::from_bytes(gpui_format(format), bytes));
                    Loaded::ImageDiff { old: old.map(image), new: new.map(image) }
                });
                Ok(Some((view, image)))
            };
            (stamp, read(), real_path)
        });
        cx.spawn(async move |this, cx| {
            let (stamp, read, real_path) = job.await;
            let (read, error) = match read {
                Ok(read) => (read, None),
                Err(err) => (None, Some(err)),
            };
            let (view, image) = read.unzip();
            let texts = this
                .update(cx, |this, cx| {
                    let cell_width = this.cell_width;
                    let (preview, git, real_root) = this.preview_for(id, &cancel)?;
                    preview.stamp = stamp;
                    // 解析不了时留着上次的。
                    if let Some(real_path) = real_path {
                        preview.real_path = real_path;
                    }
                    // 和上次读到的一样（比如按块暂存后马上读了一次，扫描后又读一次）就留着，不重新高亮；
                    // 上次的高亮还没做完就被这次读取取消了的，重新起。
                    if let (Some(Loaded::Diff(old)), Some(view)) = (&preview.content, &view)
                        && *old.view == *view
                    {
                        return old
                            .unhighlighted()
                            .then(|| (old.view.clone(), Arc::new(old.view.new_lines.clone()), old.removed.clone()));
                    }
                    preview.release_image(cx);
                    let first = !matches!(preview.content, Some(Loaded::Diff(_)));
                    let (old_new, old_removed) = match preview.content.take() {
                        Some(Loaded::Diff(old)) => (old.new_spans, old.removed_spans),
                        _ => (None, None),
                    };
                    let content = match view {
                        None => Loaded::Note(error.map_or(Note::NoChanges, Note::Unreadable)),
                        Some(_) if let Some(Some(image)) = image => image,
                        Some(view) if view.file.binary => Loaded::Note(Note::Binary),
                        Some(view) if view.file.truncated => Loaded::Note(Note::DiffTooLarge),
                        // 没有块又没读到全文（空文件只改了权限这类）才说内容没变；只改了名的读得到全文，照常显示。
                        Some(view) if view.file.hunks.is_empty() && view.new_lines.is_empty() => {
                            Loaded::Note(Note::NoContent)
                        }
                        Some(view) => {
                            let mut content = DiffContent::new(view, cell_width);
                            (content.new_spans, content.removed_spans) = (old_new, old_removed);
                            if first && let Some(&header) = content.headers.first() {
                                preview.reveal.set(Some((header, ScrollStrategy::Top)));
                            }
                            Loaded::Diff(content)
                        }
                    };
                    let texts = match &content {
                        Loaded::Diff(content) => Some((
                            content.view.clone(),
                            Arc::new(content.view.new_lines.clone()),
                            content.removed.clone(),
                        )),
                        _ => None,
                    };
                    preview.selection = None;
                    preview.diff_selection = DiffSelection::default();
                    preview.content = Some(content);
                    preview.refresh_marks(git, real_root);
                    cx.notify();
                    texts
                })
                .ok()
                .flatten();
            let Some((view, new_lines, removed)) = texts else {
                return;
            };
            let (new_spans, removed_spans, words) = cx
                .background_spawn({
                    let cancel = cancel.clone();
                    async move {
                        let new = runode_preview::highlight(&path, &new_lines, &cancel);
                        let removed = runode_preview::highlight(&path, &removed, &cancel);
                        (new, removed, word_changes(&view, &cancel))
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some((preview, ..)) = this.preview_for(id, &cancel)
                    && let Some(Loaded::Diff(content)) = &mut preview.content
                {
                    content.new_spans = new_spans.map(Arc::new);
                    content.removed_spans = removed_spans.map(Arc::new);
                    content.words = Some(Arc::new(words));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// diff 标签的正文：顶上一条写着加减了多少行、能跳到上一处和下一处改动，下面是各行。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_diff_body(
        &self,
        tab: usize,
        content: &DiffContent,
        width: f32,
        font: SharedString,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(preview) = self.tab_at(tab) else {
            return div().into_any_element();
        };
        let view = &content.view;
        let lines = view.new_lines.len().max(view.file.hunks.iter().map(|hunk| hunk.lines.len()).sum());
        // 行号一栏按位数定宽，等宽字体一个数字大约 0.6 个字号宽。
        let number = (lines.max(1).to_string().len() as f32 * font_size * 0.62 + 10.).ceil();
        let row_height = font_size + ROW_EXTRA_HEIGHT;
        // 换行时文字能占的宽度：除去左边框、行号、正负号和右边留的空。块头不折。
        let wrapped = self.wrap.then(|| {
            let text_width = width - 1. - number - SIGN_WIDTH - TEXT_RIGHT_PADDING - WRAP_SLACK;
            let text = |ix: usize| match view.rows.get(ix)? {
                DiffRow::Header(_) => None,
                row => Some(shown_text(row_text(view, row, &content.removed, content.removed_at[ix]))),
            };
            content.wrap.get(text_width, font_size, &font, view.rows.len(), text, cx)
        });
        preview.apply_reveal(wrapped.as_deref());
        // 这一帧画的文字重新登记。
        preview.diff_selection.texts.borrow_mut().clear();
        let rows = wrapped.as_ref().map_or(view.rows.len(), |wrapped| wrapped.rows.len());
        let list = uniform_list(
            "preview-diff",
            rows,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                this.render_diff_rows(tab, range, row_height, number, cx)
            }),
        )
        .when(wrapped.is_none(), |list| {
            list.with_width_from_item(Some(content.widest))
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        })
        .track_scroll(&preview.scroll)
        .size_full()
        .py(px(BODY_PADDING))
        .font_family(font);
        let handle = preview.scroll.0.borrow().base_handle.clone();
        let fade = right_fade(&handle, cx);
        let markers = row_markers(
            rows,
            view.rows.iter().enumerate().filter_map(|(ix, row)| {
                let color = match *row {
                    DiffRow::Hunk { hunk, line } => match view.file.hunks[hunk].lines[line].kind {
                        LineKind::Added => ADDED,
                        LineKind::Removed => REMOVED,
                        LineKind::Context => return None,
                    },
                    _ => return None,
                };
                let rows = wrapped.as_ref().map_or(ix..ix + 1, |wrapped| wrapped.span(ix));
                Some((rows, hsla(color)))
            }),
        );
        let jump = |id: &'static str, icon: &'static str, key: &'static str, forward: bool| {
            // 只有按下的处理，辅助工具按不到，另外登记。
            let view = cx.entity().downgrade();
            Button::new(id, rust_i18n::t!(key))
                .icon(icon)
                .with_size(ButtonSize::IconSm)
                .on_a11y_press(view, move |this, _, cx| this.jump_to_change(tab, forward, row_height, cx))
                .tooltip(tooltip(rust_i18n::t!(key), None))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.jump_to_change(tab, forward, row_height, cx);
                    }),
                )
        };
        let toolbar = div()
            .id("diff-toolbar")
            .role(Role::Toolbar)
            .flex_none()
            .h(px(TOOLBAR_HEIGHT))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(FontSize::Body)
            .border_b_1()
            .border_color(cx.theme().border)
            // 是 0 的那边不写，只加了行的文件不挂着一个 −0。
            .children((view.file.added > 0).then(|| {
                added_label(view.file.added).id("diff-added").aria_static_text(format!("+{}", view.file.added))
            }))
            .children((view.file.removed > 0).then(|| {
                removed_label(view.file.removed).id("diff-removed").aria_static_text(format!("-{}", view.file.removed))
            }))
            .child(div().flex_1())
            .child(jump("diff-previous", ARROW_UP_ICON, "preview.diff.previous_change", false))
            .child(jump("diff-next", ARROW_DOWN_ICON, "preview.diff.next_change", true));
        // 拖选时鼠标出了正文也接着跟。分屏时只有当前块跟：拖选改的是当前标签的。
        let current = self.tabs().is_some_and(|tabs| tabs.active == tab);
        let weak = cx.weak_entity();
        let events = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let view = weak.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        view.update(cx, |this, cx| this.drag_diff(event, cx)).ok();
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        weak.update(cx, |this, _| {
                            if let Some(preview) = this.preview_mut() {
                                preview.diff_selection.selecting = false;
                            }
                        })
                        .ok();
                    }
                });
            },
        )
        .absolute()
        .size_full();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus, cx);
                            this.press_diff(event, cx);
                        }),
                    )
                    .child(list)
                    .when(current, |body| body.child(events))
                    .children(fade)
                    .child(scrollbar("preview-diff-scroll-y", handle.clone(), Axis::Vertical).markers(markers))
                    .child(scrollbar("preview-diff-scroll-x", handle, Axis::Horizontal)),
            )
            .into_any_element()
    }

    /// 在 diff 的正文里按下鼠标：单击从那里重新选（按着 Shift 时把选区延到那里），双击选词，三击选一行。
    fn press_diff(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(preview) = self.preview_mut() else {
            return;
        };
        let Some(Loaded::Diff(content)) = &preview.content else {
            return;
        };
        let view = &mut preview.diff_selection;
        let Some(pos) = view.hit(event.position) else {
            return;
        };
        let at = |offset| MdPos { offset, ..pos };
        view.selection = match (event.click_count, content.selectable(pos.row).map(shown_text)) {
            (2, Some(text)) => {
                let word = word_range_at(&text, pos.offset);
                Some((at(word.start), at(word.end)))
            }
            (3.., Some(text)) => Some((at(0), at(text.len()))),
            _ => match view.selection {
                Some((anchor, _)) if event.modifiers.shift => Some((anchor, pos)),
                _ => Some((pos, pos)),
            },
        };
        // 双击、三击选好的词和行不跟着手抖缩短，只有单击接着拖选。
        view.selecting = event.click_count == 1;
        cx.notify();
    }

    /// 按着鼠标移动时延长选区，拖到正文外面时跟着滚。
    fn drag_diff(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(preview) = self.preview_mut() else {
            return;
        };
        let view = &mut preview.diff_selection;
        if !view.selecting {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            view.selecting = false;
            return;
        }
        let handle = preview.scroll.0.borrow().base_handle.clone();
        let (bounds, max, offset) = (handle.bounds(), handle.max_offset(), handle.offset());
        let past = |at: Pixels, low: Pixels, high: Pixels| at - at.clamp(low, high.max(low));
        let x = offset.x - past(event.position.x, bounds.left(), bounds.right());
        let y = offset.y - past(event.position.y, bounds.top(), bounds.bottom());
        let scrolled = point(x.max(-max.x).min(px(0.)), y.max(-max.y).min(px(0.)));
        let head = view.hit(event.position);
        if scrolled == offset && head == view.selection.map(|(_, head)| head) {
            return;
        }
        handle.set_offset(scrolled);
        if let (Some(head), Some((_, old))) = (head, &mut view.selection) {
            *old = head;
        }
        cx.notify();
    }

    /// 打开 diff 标签的文件来编辑，选中 diff 视口正中那一行在新文件里对应的行。新文件是暂存区或提交里的那一版时，
    /// 行号照它算，和工作区的文件可能差几行。
    pub(super) fn edit_diff_file(&mut self, tab: usize, cx: &mut Context<Self>) {
        self.focus_tab(tab, cx);
        let Some(preview) = self.preview() else {
            return;
        };
        let Some(Loaded::Diff(content)) = &preview.content else {
            return;
        };
        let handle = preview.scroll.0.borrow().base_handle.clone();
        let middle = -f32::from(handle.offset().y) - BODY_PADDING + f32::from(handle.bounds().size.height) / 2.;
        let row = (middle.max(0.) / (self.input.font_size + ROW_EXTRA_HEIGHT)) as usize;
        let wrapped = self.wrap.then(|| content.wrap.current()).flatten();
        let line = content.new_line_at(row, wrapped.as_deref());
        let path = preview.path.clone();
        match line {
            Some(line) => self.open_at(&path, line, None, true, cx),
            None => self.open(&path, true, cx),
        }
    }

    /// 第 `tab` 个标签滚到下一处（`forward`）或上一处改动的块头。
    fn jump_to_change(&mut self, tab: usize, forward: bool, row_height: f32, cx: &mut Context<Self>) {
        let Some(preview) = self.tab_at(tab) else {
            return;
        };
        let Some(Loaded::Diff(content)) = &preview.content else {
            return;
        };
        let offset = -f32::from(preview.scroll.0.borrow().base_handle.offset().y) - BODY_PADDING;
        let top = (offset.max(0.) / row_height).round() as usize;
        // 换行时块头在列表里的位置是它折出来的第一段。
        let wrapped = self.wrap.then(|| content.wrap.current()).flatten();
        let at = |header: usize| wrapped.as_ref().map_or(header, |wrapped| wrapped.span(header).start);
        let mut headers = content.headers.iter().map(|&header| at(header));
        let target = if forward { headers.find(|&row| row > top) } else { headers.rev().find(|&row| row < top) };
        if let Some(row) = target {
            // 非 strict 的 Top 在块头已经露在视口里时不滚，按钮就像没反应。
            preview.scroll.scroll_to_item_strict(row, ScrollStrategy::Top);
            cx.notify();
        }
    }

    /// 块头上的按钮：`action` 为空的是「交给 agent」，把这一块连同路径和行号贴进当前终端（`PreviewEvent::Quote`）。
    #[allow(clippy::too_many_arguments)]
    fn hunk_button(
        &mut self,
        tab: usize,
        hunk: usize,
        action: Option<HunkAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_tab(tab, cx);
        if let Some(action) = action {
            self.diff_hunk_action(hunk, action, window, cx);
            return;
        }
        let Some(preview) = self.preview() else {
            return;
        };
        let (Some(target), Some(Loaded::Diff(content))) = (&preview.diff, &preview.content) else {
            return;
        };
        if let Some(hunk) = content.view.file.hunks.get(hunk) {
            // 交给的 agent 可能在远端，路径照那边的写法。
            let path = crate::project_host::remote_path(&target.root.join(&target.rel));
            cx.emit(PreviewEvent::Quote(hunk_quote(&path, hunk)));
        }
    }

    /// 暂存、丢掉或取消暂存这一块，交给 app 做（`PreviewEvent::ApplyHunk`）。丢掉先问一下。
    /// 用的是这次读到的块，文件在这之后又改过时 git 认不出来，报错后跟着扫描重读即可。
    fn diff_hunk_action(&mut self, hunk: usize, action: HunkAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.preview() else {
            return;
        };
        let (Some(target), Some(Loaded::Diff(content))) = (&preview.diff, &preview.content) else {
            return;
        };
        let (root, file) = (target.root.clone(), content.view.file.clone());
        let run = move |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            cx.emit(PreviewEvent::ApplyHunk { root, file, hunk, action });
        };
        if action != HunkAction::Discard {
            run(self, window, cx);
            return;
        }
        let answer = ask_discard_hunk(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update_in(cx, run).ok();
            }
        })
        .detach();
    }

    /// 这个 diff 的块能不能按块操作：工作区和暂存区里普通文本文件的修改可以；冲突的文件、gitlink、
    /// 新增删除改名的文件和提交里的不行。
    fn diff_hunks_actionable(&self, target: &DiffTarget, view: &DiffView) -> bool {
        if matches!(target.side, DiffSide::Commit { .. }) || !hunk_actionable(&view.file) {
            return false;
        }
        let git = self.tabs().and_then(|tabs| tabs.git.as_ref());
        let repo = git.and_then(|git| git.iter().find(|repo| repo.root == target.root));
        let conflicted = repo.is_some_and(|repo| {
            repo.unstaged.iter().any(|file| file.path == target.rel && file.status == FileStatus::Conflicted)
        });
        !conflicted
    }

    /// diff 的各行：块头带按块操作的按钮；改动的行垫上红绿底色，左边新行号和正负号。双击
    /// 工作区 diff 里没删掉的行的行号，把「路径:新行号」打进终端。
    fn render_diff_rows(
        &self,
        tab: usize,
        range: Range<usize>,
        row_height: f32,
        number: f32,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(preview) = self.tab_at(tab) else {
            return Vec::new();
        };
        let (Some(target), Some(Loaded::Diff(content))) = (&preview.diff, &preview.content) else {
            return Vec::new();
        };
        let view = &content.view;
        let actionable = self.diff_hunks_actionable(target, view);
        let theme = cx.theme().clone();
        let bg = theme.bg_rgb();
        let dim = theme.foreground.opacity(0.4);
        let selection = preview.diff_selection.selection.map(ordered);
        let selected_bg = hsla(bg.mix(RENAMED, 0.30));
        let worktree = target.side == DiffSide::Worktree;
        let full = preview.path.clone();
        // 换行时一项是折出来的一段：列表里的第几项、diff 的哪一行、这一行的哪一段、是不是第一段。
        let wrapped = self.wrap.then(|| content.wrap.current()).flatten();
        let items: Vec<(usize, usize, Option<Range<usize>>, bool)> = match &wrapped {
            Some(wrapped) => range
                .filter_map(|item| {
                    let (ix, piece) = wrapped.rows.get(item)?;
                    Some((item, *ix, Some(piece.clone()), wrapped.starts_item(item)))
                })
                .collect(),
            None => range.map(|ix| (ix, ix, None, true)).collect(),
        };
        items
            .into_iter()
            .filter_map(|(item, ix, piece, first)| view.rows.get(ix).map(|row| (item, ix, *row, piece, first)))
            .map(|(item, ix, row, piece, first)| {
                let base = div().flex_none().h(px(row_height)).w_full().flex().items_center().whitespace_nowrap();
                if let DiffRow::Header(hunk) = row {
                    return self.render_diff_header(tab, hunk, actionable, target, base, cx);
                }
                let (kind, new) = match row {
                    DiffRow::Context { new, .. } => (LineKind::Context, Some(new)),
                    DiffRow::Hunk { hunk, line } => {
                        let line = &view.file.hunks[hunk].lines[line];
                        (line.kind, line.new)
                    }
                    DiffRow::Header(_) => unreachable!("块头在上面画了"),
                };
                let at = content.removed_at[ix];
                let source = row_text(view, &row, &content.removed, at);
                // 新文件的行用全文的高亮；删掉的行用它们连起来的高亮；没读全文时不高亮。
                let spans = match (at, new) {
                    (Some(at), _) => content.removed_spans.as_ref().and_then(|spans| spans.get(at)),
                    (None, Some(new)) if view.new_line(new).is_some() => content
                        .new_spans
                        .as_ref()
                        .and_then(|spans| spans.get(usize::try_from(new).ok()?.checked_sub(1)?)),
                    _ => None,
                };
                let shown = runode_preview::display_line(source, spans.map_or(&[][..], Vec::as_slice), MAX_COLUMNS);
                let mut text = shown.text;
                if shown.cut {
                    text.push('…');
                }
                let selected = selection.and_then(|(start, end)| selected_range(start, end, (ix, 0), text.len()));
                let mut runs: Vec<_> =
                    shown.spans.iter().map(|span| (span.range.clone(), highlight_style(span.style, &theme))).collect();
                let words = match row {
                    DiffRow::Hunk { hunk, line } => content.words.as_ref().and_then(|words| words.get(hunk)?.get(line)),
                    _ => None,
                };
                if let Some(words) = words.filter(|words| !words.is_empty()) {
                    // 借 `display_line` 把范围换到展开制表符、截断以后的位置。
                    let style =
                        runode_preview::Style { color: runode_preview::Color::Foreground, bold: false, italic: false };
                    let words: Vec<_> = words.iter().map(|range| Span { range: range.clone(), style }).collect();
                    let color = bg.mix(if kind == LineKind::Added { ADDED } else { REMOVED }, 0.32);
                    let emphasis = HighlightStyle { background_color: Some(hsla(color)), ..HighlightStyle::default() };
                    let words = runode_preview::display_line(source, &words, MAX_COLUMNS).spans;
                    // 选中的那段不垫：文字自己的底色画在选区的上面，会把它盖住。
                    let words = words.into_iter().flat_map(|span| {
                        let Range { start, end } = span.range;
                        let skip = selected.clone().unwrap_or(end..end);
                        [start..end.min(skip.start), start.max(skip.end)..end].map(|range| (range, emphasis))
                    });
                    runs = combine_highlights(runs, words).collect();
                }
                let piece = piece.unwrap_or(0..text.len());
                let (text, runs) = segment(&text, &runs, &piece);
                let selected = selected
                    .map(|range| range.start.max(piece.start)..range.end.min(piece.end))
                    .filter(|range| !range.is_empty())
                    .map(|range| range.start - piece.start..range.end - piece.start);
                let (sign, tint) = match kind {
                    LineKind::Added => ("+", Some(bg.mix(ADDED, 0.16))),
                    LineKind::Removed => ("-", Some(bg.mix(REMOVED, 0.16))),
                    LineKind::Context => (" ", None),
                };
                let number_cell = |n: Option<u32>| {
                    div()
                        .flex_none()
                        .w(px(number))
                        .pr(px(6.))
                        .flex()
                        .justify_end()
                        .text_color(dim)
                        .children(n.map(|n| n.to_string()))
                };
                let jump = (worktree && kind != LineKind::Removed).then_some(new).flatten();
                let full = full.clone();
                // 行号只写新文件里的，删掉的行不写；折出来的后几段不写行号和正负号。
                let (line_number, sign) = if first { (new, sign) } else { (None, "") };
                // 每行报成一段文字，前面带着正负号；辅助工具读得到看得见的这些行。
                let label = if sign.trim().is_empty() { text.clone() } else { format!("{sign} {text}") };
                base.id(("preview-diff-line", item))
                    .aria_static_text(label)
                    .aria_selected(selected.is_some())
                    // 文字撑满行高，上下两行之间没有点不着的缝。
                    .line_height(px(row_height))
                    .cursor_text()
                    .when_some(tint, |row, tint| row.bg(hsla(tint)))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .cursor_default()
                            .child(number_cell(line_number))
                            .child(div().flex_none().w(px(SIGN_WIDTH)).text_color(dim).child(sign))
                            .when_some(jump, |gutter, line| {
                                gutter.on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                                        if event.click_count >= 2 {
                                            cx.stop_propagation();
                                            let lines = Some((line, line));
                                            cx.emit(PreviewEvent::InsertPath { path: full.clone(), lines });
                                        }
                                    }),
                                )
                            }),
                    )
                    .child(
                        div().flex_none().pr(px(TEXT_RIGHT_PADDING)).text_color(theme.foreground).child(
                            MdText::new(
                                StyledText::new(text).with_highlights(runs),
                                (ix, piece.start),
                                preview.diff_selection.texts.clone(),
                            )
                            .selected(selected.map(|range| (range, selected_bg))),
                        ),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// 一块改动的块头：能按块操作时最左边是复选框，工作区的没勾、勾上是暂存这一块，暂存区的勾着、取消是取消暂存；
    /// 中间是块所在的函数（`hunk_title`）；右边是文字按钮，工作区能按块操作时有放弃这一块，哪种 diff 都有交给
    /// agent。按钮和复选框的名字带上块的 `hunk_name`。
    fn render_diff_header(
        &self,
        tab: usize,
        hunk: usize,
        actionable: bool,
        target: &DiffTarget,
        row: gpui::Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(Loaded::Diff(content)) = self.tab_at(tab).and_then(|preview| preview.content.as_ref()) else {
            return row.into_any_element();
        };
        let header = &content.view.file.hunks[hunk].header;
        let (title, name) = (hunk_title(header), hunk_name(header));
        let check = match (&target.side, actionable) {
            (DiffSide::Worktree, true) => Some((Toggled::False, HunkAction::Stage)),
            (DiffSide::Index, true) => Some((Toggled::True, HunkAction::Unstage)),
            _ => None,
        };
        let mut buttons: Vec<(Option<&'static str>, &'static str, Option<HunkAction>)> = Vec::new();
        if target.side == DiffSide::Worktree && actionable {
            buttons.push((None, "git.discard_hunk", Some(HunkAction::Discard)));
        }
        buttons.push((Some(SPARKLE_ICON), "git.quote_hunk", None));
        // 按钮挂在 diff 的行里，跟着正文的 `preview-font-size` 走，不跟界面字号，才装得进这一行。
        let font_size = self.input.font_size;
        let fg_hsla = cx.theme().foreground;
        let (header_bg, hover_bg) = (cx.theme().mix(0.05), cx.theme().mix(0.12));
        let check = check.map(|(state, action)| {
            let label = action_for(&rust_i18n::t!("git.stage_hunk"), &name);
            Checkbox::new(("preview-diff-hunk-check", hunk), label, state)
                .cursor_pointer()
                .on_press_down(cx, move |this, window, cx| this.hunk_button(tab, hunk, Some(action), window, cx))
        });
        // id 按块号取，不按行号：暂存一块后前面的行少了，行号整体平移，辅助工具会按到别的块上。
        row.id(("preview-diff-header", hunk))
            .role(Role::Group)
            .aria_label(name.clone())
            .px(px(8.))
            .gap(px(6.))
            .bg(header_bg)
            .children(check)
            .child(div().flex_1().min_w_0().truncate().text_color(fg_hsla.opacity(0.5)).child(title))
            .children(buttons.into_iter().enumerate().map(|(bi, (icon, key, action))| {
                // 只有按下的处理，辅助工具按不到，另外登记。
                let view = cx.entity().downgrade();
                let text = rust_i18n::t!(key).into_owned();
                div()
                    .id(("preview-diff-hunk-button", hunk * 4 + bi))
                    .role(Role::Button)
                    .aria_label(action_for(&text, &name))
                    .on_a11y_press(view, move |this, window, cx| this.hunk_button(tab, hunk, action, window, cx))
                    .flex_none()
                    .px(px(6.))
                    .h(px(font_size + ROW_EXTRA_HEIGHT - 3.))
                    .rounded(px(3.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(font_size - 2.))
                    .text_color(fg_hsla.opacity(0.8))
                    .hover(|button| button.bg(hover_bg))
                    .children(icon.map(|icon| svg().path(icon).size(px(12.)).text_color(fg_hsla.opacity(0.75))))
                    .child(text)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.hunk_button(tab, hunk, action, window, cx);
                        }),
                    )
            }))
            .into_any_element()
    }
}

/// 放弃一块改动前问一下；答第一个按钮（放弃）时收到 0。
pub(crate) fn ask_discard_hunk(window: &mut Window, cx: &mut App) -> futures::channel::oneshot::Receiver<usize> {
    crate::prompt::show(
        window,
        PromptLevel::Warning,
        &rust_i18n::t!("preview.diff.discard_hunk_title"),
        Some(&rust_i18n::t!("git.irreversible")),
        &[PromptButton::new(rust_i18n::t!("git.discard_confirm")), PromptButton::cancel(rust_i18n::t!("git.cancel"))],
        cx,
    )
}

/// 块头上写的那一块在哪。
#[derive(Debug, PartialEq, Eq)]
struct HunkPlace {
    /// `@@` 后面 git 认出的所在函数那一段，没有时为空。
    function: Option<String>,
    /// 行号范围（首、尾），新文件里的；只删了行的是旧文件里的。取不出时为空。
    lines: Option<(u32, u32)>,
}

/// 从块头 `@@ -a,b +c,d @@ 函数` 里取出块在哪；格式不对、函数和行号都取不出时为空。
fn hunk_place(header: &str) -> Option<HunkPlace> {
    let rest = header.strip_prefix("@@")?;
    let (ranges, function) = rest.split_once("@@")?;
    let function = Some(function.trim()).filter(|function| !function.is_empty()).map(str::to_owned);
    let range = |sign: char| -> Option<(u32, u32)> {
        let range = ranges.split_whitespace().find_map(|part| part.strip_prefix(sign))?;
        let (start, count) = match range.split_once(',') {
            Some((start, count)) => (start.parse().ok()?, count.parse().ok()?),
            None => (range.parse().ok()?, 1),
        };
        Some((start, count))
    };
    let lines = match range('+') {
        Some((_, 0)) => range('-'),
        new => new,
    }
    .map(|(start, count): (u32, u32)| (start, start.saturating_add(count.max(1) - 1)));
    (function.is_some() || lines.is_some()).then_some(HunkPlace { function, lines })
}

/// 行号范围的写法。
fn lines_text((start, end): (u32, u32)) -> String {
    if start == end {
        rust_i18n::t!("git.hunk_line", line = start).into_owned()
    } else {
        rust_i18n::t!("git.hunk_lines", start = start, end = end).into_owned()
    }
}

/// 块头上写的字：所在的函数，没有时写行号；块头取不出来时照原样。
pub(crate) fn hunk_title(header: &str) -> String {
    match hunk_place(header) {
        Some(HunkPlace { function: Some(function), .. }) => function,
        Some(HunkPlace { lines: Some(lines), .. }) => lines_text(lines),
        _ => header.to_owned(),
    }
}

/// 块报给辅助工具的名字：`hunk_title` 再带上行号，同一个函数里的几块才分得清。
pub(crate) fn hunk_name(header: &str) -> String {
    match hunk_place(header) {
        Some(HunkPlace { function: Some(function), lines: Some(lines) }) => {
            [function, lines_text(lines)].join(rust_i18n::t!("a11y.separator").as_ref())
        }
        _ => hunk_title(header),
    }
}

/// 交给 agent 的一块改动：`路径:起-止`（新文件里的行号，只删了行的用旧文件的），下面是这块 diff。围栏比块里
/// 最长的一串反引号长，不提前收尾。
pub(crate) fn hunk_quote(path: &Path, hunk: &git::Hunk) -> String {
    let new: Vec<u32> = hunk.lines.iter().filter_map(|line| line.new).collect();
    let numbers = if new.is_empty() { hunk.lines.iter().filter_map(|line| line.old).collect() } else { new };
    let place = match (numbers.first(), numbers.last()) {
        (Some(first), Some(last)) if first != last => format!("{}:{first}-{last}", path.display()),
        (Some(first), _) => format!("{}:{first}", path.display()),
        _ => path.display().to_string(),
    };
    let texts = std::iter::once(&hunk.header).chain(hunk.lines.iter().map(|line| &line.text));
    let longest = texts.flat_map(|text| text.split(|c| c != '`')).map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    let mut text = format!("{place}\n{fence}diff\n{}\n", hunk.header);
    for line in &hunk.lines {
        let sign = match line.kind {
            LineKind::Added => '+',
            LineKind::Removed => '-',
            LineKind::Context => ' ',
        };
        text.push(sign);
        text.push_str(&line.text);
        text.push('\n');
    }
    text.push_str(&fence);
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview_panel::tabs::PreviewTabs;
    use runode_git::{FileDiff, Hunk, Line};
    use runode_types::color::Rgb;
    use std::path::Path;

    fn view() -> DiffView {
        let line = |kind, old, new, text: &str| Line { kind, old, new, text: text.into() };
        let file = FileDiff {
            path: "a.rs".into(),
            old_path: None,
            status: FileStatus::Modified,
            added: 1,
            removed: 1,
            hunks: vec![Hunk {
                header: "@@ -1,2 +1,2 @@".into(),
                lines: vec![
                    line(LineKind::Removed, Some(1), None, "old"),
                    line(LineKind::Added, None, Some(1), "a much longer new line"),
                    line(LineKind::Context, Some(2), Some(2), "b"),
                ],
            }],
            binary: false,
            truncated: false,
            gitlink: false,
        };
        let new_lines = vec!["a much longer new line".to_owned(), "b".to_owned(), "c".to_owned()];
        let rows = git::merge_rows(&file, &new_lines).unwrap();
        DiffView { file, new_lines, rows }
    }

    #[test]
    fn maps_diff_rows_to_new_file_lines() {
        // 行：块头、删掉的 old、加的第 1 行、没改的第 2 行、块外的第 3 行。
        let view = view();
        let lines: Vec<_> = (0..6).map(|item| new_line_near(&view, item)).collect();
        assert_eq!(lines, [Some(0), Some(0), Some(0), Some(1), Some(2), Some(2)]);
        let empty = DiffView { rows: Vec::new(), ..view };
        assert_eq!(new_line_near(&empty, 0), None);
    }

    /// 块头写 git 认出的函数；没有时写新文件里的行号，只删了行的写旧文件的，省掉的行数算一行。
    #[test]
    fn hunk_headers_name_their_place() {
        let function = "@@ -116,3 +116,6 @@ fn read_frame(r: &mut impl Read)";
        let lines = |start, end| Some(HunkPlace { function: None, lines: Some((start, end)) });
        assert_eq!(
            hunk_place(function),
            Some(HunkPlace { function: Some("fn read_frame(r: &mut impl Read)".into()), lines: Some((116, 121)) })
        );
        assert_eq!(hunk_place("@@ -1,2 +3,4 @@"), lines(3, 6));
        assert_eq!(hunk_place("@@ -7 +7 @@"), lines(7, 7));
        assert_eq!(hunk_place("@@ -5,2 +4,0 @@"), lines(5, 6));
        assert_eq!(hunk_place("@@ -1 +4294967295,9 @@"), lines(u32::MAX, u32::MAX));
        assert_eq!(hunk_place("not a header"), None);
        // 同一个函数里的两块，报给辅助工具的名字靠行号分开。
        assert_ne!(hunk_name("@@ -1,2 +1,2 @@ fn a()"), hunk_name("@@ -9,2 +9,2 @@ fn a()"));
        assert_eq!(hunk_title("@@ -1,2 +1,2 @@ fn a()"), "fn a()");
    }

    /// 行号取新文件的首尾，只删了行的取旧文件的；代码里的三个反引号不会提前收尾。
    #[test]
    fn hunks_are_quoted_with_their_place() {
        let line = |kind, old, new, text: &str| Line { kind, old, new, text: text.into() };
        let hunk = |lines| Hunk { header: "@@ -3,2 +3,2 @@".into(), lines };
        let changed = hunk(vec![
            line(LineKind::Removed, Some(3), None, "old"),
            line(LineKind::Added, None, Some(3), "new"),
            line(LineKind::Context, Some(4), Some(4), "same"),
        ]);
        assert_eq!(
            hunk_quote(Path::new("src/a.rs"), &changed),
            "src/a.rs:3-4\n```diff\n@@ -3,2 +3,2 @@\n-old\n+new\n same\n```\n"
        );
        let removed = hunk(vec![line(LineKind::Removed, Some(9), None, "let s = \"```\";")]);
        assert_eq!(
            hunk_quote(Path::new("b.md"), &removed),
            "b.md:9\n````diff\n@@ -3,2 +3,2 @@\n-let s = \"```\";\n````\n"
        );
        // 上下文行的前缀是空格，单独一行的围栏照样能收尾，所以外层要比它长。
        let fenced = hunk(vec![line(LineKind::Context, Some(3), Some(3), "````")]);
        assert_eq!(hunk_quote(Path::new("c.md"), &fenced), "c.md:3\n`````diff\n@@ -3,2 +3,2 @@\n ````\n`````\n");
    }

    #[test]
    fn indexes_removed_lines_and_headers() {
        let content = DiffContent::new(view(), |_| 1);
        assert_eq!(content.headers, [0]);
        assert_eq!(content.removed.as_slice(), ["old"]);
        assert_eq!(content.removed_at, [None, Some(0), None, None, None]);
        assert_eq!(content.widest, 2);
        let view = &content.view;
        assert_eq!(row_text(view, &view.rows[4], &content.removed, None), "c");
    }

    /// 跨行复制的是原文：不带行号、正负号和块头，制表符不换成空格；只选一部分时照选的来。
    #[test]
    fn copies_the_selected_source_text() {
        let mut view = view();
        view.file.hunks[0].lines[0].text = "\told".into();
        let content = DiffContent::new(view, |_| 1);
        assert_eq!(content.selected_text(None), None);
        assert_eq!(content.selected_text(content.select_all()).unwrap(), "\told\na much longer new line\nb\nc");
        let pos = |row, offset| MdPos { row, text: 0, offset };
        // 从后往前拖也一样；制表符占四个字节。
        assert_eq!(content.selected_text(Some((pos(2, 6), pos(1, 5)))).unwrap(), "ld\na much");
        assert_eq!(content.selected_text(Some((pos(2, 6), pos(2, 6)))), None);
        // 按下的地方在块头上时，块头不复制。
        assert_eq!(content.selected_text(Some((pos(0, 0), pos(1, 5)))).unwrap(), "\to");
    }

    /// 在窗口里真的拖一遍：跨行拖选、双击选词、全选，复制出来的是原文；双击行号才把路径打进终端。
    #[test]
    fn selects_and_copies_with_the_mouse() {
        let cx = gpui::TestAppContext::single();
        let (panel, cx) = diff_window(cx);
        let copied = |cx: &mut gpui::VisualTestContext| {
            cx.dispatch_action(crate::ui::actions::Copy);
            cx.read_from_clipboard().and_then(|item| item.text())
        };
        let left = MouseButton::Left;
        let click = |cx: &mut gpui::VisualTestContext, position, click_count| {
            let modifiers = gpui::Modifiers::default();
            cx.simulate_event(MouseDownEvent { position, modifiers, button: left, click_count, first_mouse: false });
            cx.simulate_event(MouseUpEvent { position, modifiers, button: left, click_count });
        };
        for wrap in [false, true] {
            panel.update(cx, |panel, cx| {
                panel.wrap = wrap;
                cx.notify();
            });
            cx.run_until_parked();
            // 从删掉的那行第二个字拖到加的那行第六个字后面。
            let (from, to) = (char_at(&panel, cx, 1, 1), char_at(&panel, cx, 2, 6));
            cx.simulate_mouse_down(from, left, gpui::Modifiers::default());
            cx.simulate_mouse_move(to, left, gpui::Modifiers::default());
            cx.simulate_mouse_up(to, left, gpui::Modifiers::default());
            assert_eq!(copied(cx).as_deref(), Some("ld\na much"));
            // 松开以后再移动不改选区。
            let elsewhere = char_at(&panel, cx, 2, 3);
            cx.simulate_mouse_move(elsewhere, None, gpui::Modifiers::default());
            assert_eq!(copied(cx).as_deref(), Some("ld\na much"));
            // 行尾右边的空白算行尾，最后一个字也选上。
            let (from, to) = (char_at(&panel, cx, 1, 30), char_at(&panel, cx, 1, 0));
            cx.simulate_mouse_down(from, left, gpui::Modifiers::default());
            cx.simulate_mouse_move(to, left, gpui::Modifiers::default());
            cx.simulate_mouse_up(to, left, gpui::Modifiers::default());
            assert_eq!(copied(cx).as_deref(), Some("old"));
            let word = char_at(&panel, cx, 2, 3);
            click(cx, word, 2);
            assert_eq!(copied(cx).as_deref(), Some("much"));
            // 双击按着时手动了一下，选中的还是整个词。
            let modifiers = gpui::Modifiers::default();
            cx.simulate_event(MouseDownEvent {
                position: word,
                modifiers,
                button: left,
                click_count: 2,
                first_mouse: false,
            });
            cx.simulate_mouse_move(word + point(px(1.), px(0.)), left, modifiers);
            assert_eq!(copied(cx).as_deref(), Some("much"));
            click(cx, word, 3);
            assert_eq!(copied(cx).as_deref(), Some("a much longer new line"));
            cx.dispatch_action(crate::ui::actions::SelectAll);
            assert_eq!(copied(cx).as_deref(), Some("old\na much longer new line\nb\nc"));
        }
        let inserted = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = inserted.clone();
        cx.update(|_, cx| {
            cx.subscribe(&panel, move |_, event, _| {
                if let PreviewEvent::InsertPath { lines, .. } = event {
                    seen.borrow_mut().push(*lines);
                }
            })
            .detach();
        });
        let text = char_at(&panel, cx, 2, 0);
        click(cx, text, 2);
        assert!(inserted.borrow().is_empty());
        click(cx, text - point(px(SIGN_WIDTH + 4.), px(0.)), 2);
        assert_eq!(*inserted.borrow(), [Some((1, 1))]);
    }

    /// 只显示着 `view` 这份 diff 的预览栏。
    fn diff_window(cx: gpui::TestAppContext) -> (gpui::Entity<PreviewPanel>, &'static mut gpui::VisualTestContext) {
        let cx = Box::leak(Box::new(cx));
        cx.update(|cx| {
            cx.set_global(crate::ui::theme::Theme::new(Rgb(0, 0, 0), Rgb(255, 255, 255), [Rgb(0, 0, 0); 16]))
        });
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let mut panel = PreviewPanel::new(|_| 1, window.window_handle(), cx);
            panel.set_input(super::super::Input { width: 600., ..Default::default() });
            let target = DiffTarget { root: "/r".into(), rel: "a.rs".into(), old_rel: None, side: DiffSide::Worktree };
            let tabs = panel.tabs_mut();
            tabs.open(Path::new("/r/a.rs"), Some(target), true);
            tabs.tabs[0].content = Some(Loaded::Diff(DiffContent::new(view(), |_| 1)));
            panel
        });
        cx.run_until_parked();
        (panel, cx)
    }

    /// 第 `row` 行第 `column` 个字的左半边；测试的字体每个字宽 0.6 个字号。
    fn char_at(
        panel: &gpui::Entity<PreviewPanel>,
        cx: &mut gpui::VisualTestContext,
        row: usize,
        column: usize,
    ) -> Point<Pixels> {
        panel.read_with(cx, |panel, _| {
            let font_size = panel.input.font_size;
            let origin = panel.preview().unwrap().scroll.0.borrow().base_handle.bounds().origin;
            let number = (font_size * 0.62 + 10.).ceil();
            let x = number + SIGN_WIDTH + (column as f32 + 0.2) * font_size * 0.6;
            let y = BODY_PADDING + (row as f32 + 0.5) * (font_size + ROW_EXTRA_HEIGHT);
            origin + point(px(x), px(y))
        })
    }

    #[test]
    fn pairs_removed_with_added_lines_for_word_changes() {
        let mut view = view();
        view.file.hunks[0].lines[0].text = "a longer new line".into();
        assert_eq!(word_changes(&view, &AtomicBool::new(false)), [vec![vec![], vec![2..7], vec![]]]);
    }

    #[test]
    fn carried_over_highlights_still_need_word_changes() {
        let mut content = DiffContent::new(view(), |_| 1);
        assert!(content.unhighlighted());
        // 重读时挪过来的旧高亮。
        (content.new_spans, content.removed_spans) = (Some(Arc::default()), Some(Arc::default()));
        assert!(content.unhighlighted());
        content.words = Some(Arc::default());
        assert!(!content.unhighlighted());
    }

    #[test]
    fn only_this_files_changes_make_the_tab_stale() {
        let diff = |path: &str, added| FileDiff { path: path.into(), added, ..view().file };
        let repos = |files: Vec<FileDiff>| {
            git::Repos::new(git::Snapshot {
                root: "/r".into(),
                git_dir: "/r/.git".into(),
                prefix: PathBuf::new(),
                kind: git::RepoKind::Main,
                staged: Vec::new(),
                unstaged: files,
                statuses: Default::default(),
                ignored: Default::default(),
                head_stats: Default::default(),
                info: Default::default(),
            })
        };
        let target = DiffTarget { root: "/r".into(), rel: "a.rs".into(), old_rel: None, side: DiffSide::Worktree };
        let mut tab = super::super::Preview::new("/r/a.rs".into(), Some(target), true);
        let old = repos(vec![diff("a.rs", 1), diff("b.rs", 1)]);
        tab.git_changed(Some(&old), Some(&repos(vec![diff("a.rs", 1), diff("b.rs", 2)])), None);
        assert!(!tab.reload, "别的文件变了不重读");
        tab.git_changed(Some(&old), Some(&repos(vec![diff("a.rs", 2), diff("b.rs", 1)])), None);
        assert!(tab.reload);
        // 工作区的 diff 标签也跟着文件事件重读：二进制文件再改一次，扫描结果里的改动可能一模一样。
        let binary = FileDiff { binary: true, hunks: Vec::new(), ..diff("a.rs", 0) };
        tab.reload = false;
        tab.git_changed(Some(&repos(vec![binary.clone()])), Some(&repos(vec![binary])), None);
        assert!(!tab.reload);
        assert!(tab.affected_by(&["/r/a.rs".into()]));
        assert!(!tab.affected_by(&["/r/b.rs".into()]));
        // 暂存区的不随文件变，等扫描。
        tab.diff = tab.diff.take().map(|target| DiffTarget { side: DiffSide::Index, ..target });
        assert!(!tab.affected_by(&["/r/a.rs".into()]));
    }

    #[test]
    fn diff_tabs_are_separate_from_file_tabs() {
        let mut previews = PreviewTabs::default();
        let target = DiffTarget { root: "/r".into(), rel: "a.rs".into(), old_rel: None, side: DiffSide::Worktree };
        let staged = DiffTarget { side: DiffSide::Index, ..target.clone() };
        previews.open(Path::new("/r/a.rs"), None, true);
        previews.open(Path::new("/r/a.rs"), Some(target.clone()), true);
        previews.open(Path::new("/r/a.rs"), Some(staged), true);
        assert_eq!(previews.tabs.len(), 3);
        previews.open(Path::new("/r/a.rs"), Some(target), false);
        assert_eq!((previews.tabs.len(), previews.active), (3, 1));
    }
}
