//! 单行文字输入框。
//!
//! 照 shadcn 分成两样：`InputState` 是管编辑的 entity，`Input` 是包在它外面画边框、底色的组件。
//! `InputState` 管文字编辑（光标、选区、鼠标点选拖选、输入法组字、撤销重做），把文字的变化和回车、
//! Shift+回车、Esc 作为 `InputEvent` 交给调用方；输入框外面的东西由调用方画。回车、Shift+回车、Esc
//! 绑定的是 `SearchNext`、`SearchPrevious`、`EndSearch`。
//!
//! 多行输入框 `TextareaState` 和它共用的编辑内核也在这里：撤销记录 `History`、按字符和按词移动、
//! 字节偏移和输入法用的 UTF-16 偏移之间的换算。

use std::ops::Range;

use gpui::{
    AccessibleAction, AnyElement, App, Bounds, ClipboardItem, Context, DispatchPhase, Div, Element, ElementId, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, Hsla, KeyDownEvent, LayoutId, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, Role, ShapedLine,
    SharedString, Style, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill, point,
    prelude::*, px, relative, size,
};

use gpui::accesskit::ActionData;
use unicode_segmentation::GraphemeCursor;

use crate::{
    actions::{Copy, Cut, Paste, Redo, SelectAll, Undo},
    font_size::scaled,
    theme::{ActiveTheme as _, Theme},
};

actions!(runode, [SearchNext, SearchPrevious, EndSearch]);

const CARET_WIDTH: Pixels = px(1.5);
/// 遮着的输入框里每个字画成的符号。
const MASK: char = '•';
/// 撤销最多能退回的步数。
const UNDO_LIMIT: usize = 100;

/// 输入框交给调用方的事件：文字变了（`Changed`，不含正在组的字）、回车（`Next`）、
/// Shift+回车（`Previous`）和 Esc（`Dismiss`）。
pub enum InputEvent {
    Changed(String),
    Next,
    Previous,
    Dismiss,
}

/// 框里的提示或者报给辅助工具的名字：每次画都调它取一遍，界面换了语言跟着变。
pub(crate) type Hint = Box<dyn Fn() -> SharedString>;

pub struct InputState {
    focus_handle: FocusHandle,
    /// 输入框里的全部文字；输入法组字时也包括正在组的字。
    text: String,
    /// 选区，按字节偏移；为空时就是光标位置。
    selected: Range<usize>,
    /// 光标在选区开头，即选区是从右往左选出来的。
    reversed: bool,
    /// 正在组的字在 `text` 里的范围，确认后才算进 `query`。
    marked: Option<Range<usize>>,
    /// 开始组字时被换掉的文字（组字前选中的）：组着字时照旧算在 `query` 里，确认上屏或组的字删光了才算换掉。
    replaced: String,
    /// 最近一次经 `InputEvent::Changed` 交出去的文字，不含组字。
    query: String,
    /// 按住鼠标拖选中；双击后拖动按词扩展。
    drag: Option<Drag>,
    history: History,
    /// 空着时画的提示，没设时不画。
    placeholder: Option<Hint>,
    /// 报给辅助工具的名字，比如设置项的标题；界面上不画。
    label: Option<Hint>,
    /// 输密码用：每个字画成 `MASK`，不能复制、剪切，辅助工具读不到内容。
    masked: bool,
    /// 上一帧排好的文字、输入框位置和横向滚动量，鼠标点选、输入法摆候选窗都靠它们换算。
    layout: Option<ShapedLine>,
    bounds: Option<Bounds<Pixels>>,
    scroll_x: Pixels,
}

enum Drag {
    Char,
    /// 双击选中的词，拖动时它始终在选区里。
    Word(Range<usize>),
}

/// 编辑的类型，连续同类的编辑合成一步撤销。
#[derive(Clone, Copy, PartialEq)]
pub(super) enum EditKind {
    Insert,
    Delete,
}

/// 撤销、重做时恢复的状态。
pub(super) struct Snapshot {
    pub(super) text: String,
    pub(super) selected: Range<usize>,
    pub(super) reversed: bool,
}

/// 撤销、重做用的编辑前状态。
#[derive(Default)]
pub(super) struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// 上一次编辑的类型，连续打字或连续删除合成一步撤销；挪光标后清空。
    last_edit: Option<EditKind>,
}

impl History {
    /// 编辑前记下当前状态 `now` 供撤销；`kind` 和上一次相同时并进上一步（不调 `now`），`None`
    /// 总是单独一步。
    pub(super) fn record(&mut self, kind: Option<EditKind>, now: impl FnOnce() -> Snapshot) {
        if kind.is_none() || kind != self.last_edit {
            self.undo.push(now());
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
        }
        self.last_edit = kind;
        self.redo.clear();
    }

    /// 挪过光标或选区：下一次编辑不再并进上一步。
    pub(super) fn break_merge(&mut self) {
        self.last_edit = None;
    }

    /// 退回一步：`now` 进重做栈，返回要恢复的状态；没有可退的时什么都不做。
    pub(super) fn undo(&mut self, now: Snapshot) -> Option<Snapshot> {
        let snapshot = self.undo.pop()?;
        self.redo.push(now);
        self.last_edit = None;
        Some(snapshot)
    }

    /// 重做一步：`now` 进撤销栈，返回要恢复的状态；没有可重做的时什么都不做。
    pub(super) fn redo(&mut self, now: Snapshot) -> Option<Snapshot> {
        let snapshot = self.redo.pop()?;
        self.undo.push(now);
        self.last_edit = None;
        Some(snapshot)
    }
}

impl EventEmitter<InputEvent> for InputState {}

impl InputState {
    pub fn new(query: String, cx: &mut Context<Self>) -> Self {
        let end = query.len();
        Self {
            focus_handle: cx.focus_handle(),
            text: query.clone(),
            selected: end..end,
            reversed: false,
            marked: None,
            replaced: String::new(),
            query,
            drag: None,
            history: History::default(),
            placeholder: None,
            label: None,
            masked: false,
            layout: None,
            bounds: None,
            scroll_x: px(0.),
        }
    }

    /// 就地编辑一段已有文字用的输入框：前 `select` 个字节选中，直接打字就替换掉它们。
    pub fn editing(text: String, select: usize, cx: &mut Context<Self>) -> Self {
        let select = (0..=select.min(text.len())).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
        let mut field = Self::new(text, cx);
        field.selected = 0..select;
        field
    }

    /// 空着时画的提示文字，默认不画。
    pub fn with_placeholder<T: Into<SharedString>>(mut self, text: impl Fn() -> T + 'static) -> Self {
        self.set_placeholder(text);
        self
    }

    /// 换掉框空着时显示的提示。
    pub fn set_placeholder<T: Into<SharedString>>(&mut self, text: impl Fn() -> T + 'static) {
        self.placeholder = Some(hint(text));
    }

    /// 报给辅助工具的名字换成 `label`。
    pub fn with_label<T: Into<SharedString>>(mut self, label: impl Fn() -> T + 'static) -> Self {
        self.label = Some(hint(label));
        self
    }

    /// 输密码用的输入框。
    pub fn with_masked(mut self) -> Self {
        self.masked = true;
        self
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// 辅助工具直接写入的文字：换掉全部（可撤销），光标放到末尾，和打字一样发 `Changed`。换行这些控制
    /// 字符和打字时一样滤掉，不然写进配置会多出一行。
    fn set_value(&mut self, value: String, cx: &mut Context<Self>) {
        let value = without_controls(&value);
        self.record(None);
        self.selected = value.len()..value.len();
        self.reversed = false;
        self.marked = None;
        self.text = value;
        self.sync_query(cx);
    }

    /// 换掉整个搜索词，光标放到末尾；不发 `Changed`，调用方自己去搜。
    pub fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.record(None);
        self.selected = query.len()..query.len();
        self.reversed = false;
        self.marked = None;
        self.text = query.clone();
        self.query = query;
        cx.notify();
    }

    fn cursor(&self) -> usize {
        if self.reversed { self.selected.start } else { self.selected.end }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected = offset..offset;
        self.reversed = false;
        self.history.break_merge();
        cx.notify();
    }

    /// 选区的另一端不动，把光标这一端挪到 `offset`。
    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let anchor = if self.reversed { self.selected.end } else { self.selected.start };
        self.reversed = offset < anchor;
        self.selected = offset.min(anchor)..offset.max(anchor);
        self.history.break_merge();
        cx.notify();
    }

    /// 拖选到鼠标所在的字符；双击后的拖选按整词扩展。
    fn drag_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let index = self.index_for_x(x);
        match &self.drag {
            Some(Drag::Char) => self.select_to(index, cx),
            Some(Drag::Word(anchor)) => {
                let word = word_range_at(&self.text, index);
                self.reversed = word.start < anchor.start;
                self.selected = word.start.min(anchor.start)..word.end.max(anchor.end);
                cx.notify();
            }
            None => {}
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { text: self.text.clone(), selected: self.selected.clone(), reversed: self.reversed }
    }

    /// 编辑前记下当前状态供撤销。
    fn record(&mut self, kind: Option<EditKind>) {
        let now = || Snapshot { text: self.text.clone(), selected: self.selected.clone(), reversed: self.reversed };
        self.history.record(kind, now);
    }

    fn restore(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        self.text = snapshot.text;
        self.selected = snapshot.selected;
        self.reversed = snapshot.reversed;
        self.marked = None;
        self.sync_query(cx);
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        // 组字时撤销会和输入法手里的状态对不上。
        if self.marked.is_some() {
            return;
        }
        if let Some(snapshot) = self.history.undo(self.snapshot()) {
            self.restore(snapshot, cx);
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if let Some(snapshot) = self.history.redo(self.snapshot()) {
            self.restore(snapshot, cx);
        }
    }

    /// 把 `range` 换成 `new_text`，光标停在新文字后面。
    fn replace(&mut self, range: Range<usize>, new_text: &str, cx: &mut Context<Self>) {
        self.text.replace_range(range.clone(), new_text);
        let end = range.start + new_text.len();
        self.selected = end..end;
        self.reversed = false;
        self.marked = None;
        self.sync_query(cx);
    }

    /// 去掉组字后的文字有变化时发 `InputEvent::Changed`。
    fn sync_query(&mut self, cx: &mut Context<Self>) {
        let committed = committed_text(&self.text, self.marked.as_ref(), &self.replaced);
        if committed != self.query {
            self.query = committed.clone();
            cx.emit(InputEvent::Changed(committed));
        }
        cx.notify();
    }

    /// 上一帧排好的文字，排完以后文字又改过（打字、`set_query`、输入法组字后还没画）时为空：拿旧的排版
    /// 换算出的位置可能超出现在的文字或落在一个字中间，拿去切字符串就崩了。
    fn fresh_layout(&self) -> Option<&ShapedLine> {
        self.layout.as_ref().filter(|layout| layout.text.as_ref() == self.shown_text())
    }

    /// 画出来的文字：遮着时每个字换成 `MASK`。排版里的位置都按它算，用 `shown_index`、`text_index` 换算。
    fn shown_text(&self) -> std::borrow::Cow<'_, str> {
        if self.masked { MASK.to_string().repeat(self.text.chars().count()).into() } else { self.text.as_str().into() }
    }

    /// `text` 里的字节偏移换成 `shown_text` 里的。
    fn shown_index(&self, index: usize) -> usize {
        if self.masked { masked_offset(&self.text, index) } else { index }
    }

    /// `shown_text` 里的字节偏移换回 `text` 里的。
    fn text_index(&self, index: usize) -> usize {
        if self.masked { unmasked_offset(&self.text, index) } else { index }
    }

    fn index_for_x(&self, x: Pixels) -> usize {
        let (Some(layout), Some(bounds)) = (self.fresh_layout(), self.bounds) else {
            return self.text.len();
        };
        self.text_index(layout.closest_index_for_x(x - bounds.left() + self.scroll_x))
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // 组字时这些键归输入法。
        if self.marked.is_some() {
            return;
        }
        let mods = &event.keystroke.modifiers;
        let cursor = self.cursor();
        let target = match event.keystroke.key.as_str() {
            "left" if to_edge(mods) => 0,
            "left" if by_word(mods) => previous_word(&self.text, cursor),
            "left" if !mods.shift && !self.selected.is_empty() => self.selected.start,
            "left" => previous_char(&self.text, cursor),
            "right" if to_edge(mods) => self.text.len(),
            "right" if by_word(mods) => next_word(&self.text, cursor),
            "right" if !mods.shift && !self.selected.is_empty() => self.selected.end,
            "right" => next_char(&self.text, cursor),
            "up" | "home" => 0,
            "down" | "end" => self.text.len(),
            "backspace" | "delete" => {
                let forward = event.keystroke.key == "delete";
                let range = if !self.selected.is_empty() {
                    self.selected.clone()
                } else if forward {
                    cursor..if by_word(mods) { next_word(&self.text, cursor) } else { next_char(&self.text, cursor) }
                } else if to_edge(mods) {
                    0..cursor
                } else if by_word(mods) {
                    previous_word(&self.text, cursor)..cursor
                } else {
                    previous_char(&self.text, cursor)..cursor
                };
                if !range.is_empty() {
                    self.record(Some(EditKind::Delete));
                    self.replace(range, "", cx);
                }
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        if mods.shift {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
        cx.stop_propagation();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        // 组字时点击不改选区，免得把正在组的字拆开。
        if self.marked.is_some() {
            return;
        }
        let index = self.index_for_x(event.position.x);
        self.drag = match event.click_count {
            2 => {
                let word = word_range_at(&self.text, index);
                self.selected = word.clone();
                self.reversed = false;
                self.history.break_merge();
                cx.notify();
                Some(Drag::Word(word))
            }
            n if n >= 3 => {
                self.select_all(&SelectAll, window, cx);
                None
            }
            _ => {
                if event.modifiers.shift {
                    self.select_to(index, cx);
                } else {
                    self.move_to(index, cx);
                }
                Some(Drag::Char)
            }
        };
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        // 组字时输入法把 Cmd+V 交回来（`doCommandBySelector:`）也会派发到这里：换掉选区会把还没确定的字
        // 当成已经打上的，之后输入法再改它就对不上了。
        if self.marked.is_some() {
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let Some(line) = pasted_line(&text) else {
            return;
        };
        self.record(None);
        self.replace(self.selected.clone(), &line, cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = 0..self.text.len();
        self.reversed = false;
        self.history.break_merge();
        cx.notify();
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.masked {
            copy_selection(&self.text, &self.selected, cx);
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.masked || self.selected.is_empty() || self.marked.is_some() {
            return;
        }
        self.copy(&Copy, window, cx);
        self.record(None);
        self.replace(self.selected.clone(), "", cx);
    }
}

/// 往左一个字：按用户看到的字（扩展字位簇）算，`👩‍💻` 这类连起来的 emoji、带附加符号的字和国旗不拆开。
/// 按整段文字找边界：光标可能落在一个字中间（在 U+0301 前面插进 `e`、输入法给的范围），只看切出来的
/// 那半段会把半个字当成一个字。光标在字中间时到这个字的开头。
pub(super) fn previous_char(text: &str, offset: usize) -> usize {
    match GraphemeCursor::new(offset, text.len(), true).prev_boundary(text, 0) {
        Ok(boundary) => boundary.unwrap_or(0),
        // 整段都给了，不会要更多的上下文；万一要了按码位退一个。
        Err(_) => text[..offset].char_indices().next_back().map_or(0, |(i, _)| i),
    }
}

/// 往右一个字，按整段文字的字位簇算；光标在字中间时到这个字的结尾。
pub(super) fn next_char(text: &str, offset: usize) -> usize {
    match GraphemeCursor::new(offset, text.len(), true).next_boundary(text, 0) {
        Ok(boundary) => boundary.unwrap_or(text.len()),
        Err(_) => text[offset..].chars().next().map_or(text.len(), |c| offset + c.len_utf8()),
    }
}

/// 输入法送来的 `typed` 滤掉控制字符后剩 `kept`，要换掉 `range`：只有控制字符（按 tab 送来的 `\t`）
/// 时不算输入，免得把选中的文字删掉；本来就是空串的是删除，照办。组字（`composing`）时照常换。
/// 去掉组字后的文字：`text` 里正在组的 `marked` 那段换回开始组字时被它换掉的 `replaced`。
pub(super) fn committed_text(text: &str, marked: Option<&Range<usize>>, replaced: &str) -> String {
    match marked {
        Some(marked) => [&text[..marked.start], replaced, &text[marked.end..]].concat(),
        None => text.to_owned(),
    }
}

pub(super) fn ignores_input(typed: &str, kept: &str, range: &Range<usize>, composing: bool) -> bool {
    kept.is_empty() && !composing && (range.is_empty() || !typed.is_empty())
}

/// 按词移动、删除时按着的修饰键：macOS 上是 Option，别处是 Ctrl。
pub(super) fn by_word(mods: &Modifiers) -> bool {
    if cfg!(target_os = "macos") { mods.alt } else { mods.control }
}

/// 移到、删到行首行尾时按着的修饰键：macOS 上是 ⌘；别处没有，用 Home、End。
pub(super) fn to_edge(mods: &Modifiers) -> bool {
    cfg!(target_os = "macos") && mods.platform
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// 往左到上一个词的开头：先跳过非词字符（包括换行），再跳过词字符。
pub(super) fn previous_word(text: &str, offset: usize) -> usize {
    let mut chars = text[..offset].char_indices().rev().peekable();
    while chars.next_if(|(_, c)| !is_word_char(*c)).is_some() {}
    let mut start = chars.peek().map_or(0, |(i, _)| *i);
    for (i, c) in chars {
        if !is_word_char(c) {
            break;
        }
        start = i;
    }
    start
}

/// 往右到下一个词的末尾：先跳过非词字符（包括换行），再跳过词字符。
pub(super) fn next_word(text: &str, offset: usize) -> usize {
    let rest = &text[offset..];
    let mut chars = rest.char_indices().peekable();
    while chars.next_if(|(_, c)| !is_word_char(*c)).is_some() {}
    while chars.next_if(|(_, c)| is_word_char(*c)).is_some() {}
    offset + chars.peek().map_or(rest.len(), |(i, _)| *i)
}

/// 双击选中的范围：点在词上选整个词，否则选连续的同类字符。
pub fn word_range_at(text: &str, offset: usize) -> Range<usize> {
    let Some(c) = text[offset..].chars().next().or_else(|| text[..offset].chars().next_back()) else {
        return offset..offset;
    };
    let same = |x: char| is_word_char(x) == is_word_char(c) && (is_word_char(c) || x == c);
    let start = text[..offset].char_indices().rev().take_while(|(_, x)| same(*x)).last().map_or(offset, |(i, _)| i);
    let end = text[offset..].char_indices().find(|(_, x)| !same(*x)).map_or(text.len(), |(i, _)| offset + i);
    start..end
}

/// 选中了文字时把它复制到剪贴板。
pub(super) fn copy_selection(text: &str, selected: &Range<usize>, cx: &mut App) {
    if !selected.is_empty() {
        cx.write_to_clipboard(ClipboardItem::new_string(text[selected.clone()].to_owned()));
    }
}

/// 输入法按 UTF-16 计的偏移换成 `text` 里的字节偏移；超出末尾的算末尾。
pub(super) fn offset_from_utf16(text: &str, utf16: usize) -> usize {
    let mut count = 0;
    for (i, c) in text.char_indices() {
        if count >= utf16 {
            return i;
        }
        count += c.len_utf16();
    }
    text.len()
}

pub(super) fn offset_to_utf16(text: &str, offset: usize) -> usize {
    text[..offset].encode_utf16().count()
}

pub(super) fn range_from_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    offset_from_utf16(text, range.start)..offset_from_utf16(text, range.end)
}

pub(super) fn range_to_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    offset_to_utf16(text, range.start)..offset_to_utf16(text, range.end)
}

impl Focusable for InputState {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for InputState {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = cx.entity().downgrade();
        div()
            .id("text-field")
            .role(if self.masked { Role::PasswordInput } else { Role::TextInput })
            .when_some(self.label.as_ref(), |el, label| el.aria_label(label()))
            .when_some(self.placeholder.as_ref(), |el, placeholder| el.aria_placeholder(placeholder()))
            // 遮着的报 `MASK` 串，和系统自己的密码框一样不露出明文；不报值时 Windows 上没有 Value 模式，辅助工具填不了。
            .aria_value(if self.masked {
                SharedString::from(MASK.to_string().repeat(self.query.chars().count()))
            } else {
                SharedString::from(self.query.clone())
            })
            .on_a11y_action(AccessibleAction::SetValue, move |data, _, cx| {
                if let Some(ActionData::Value(value)) = data {
                    let value = value.to_string();
                    field.update(cx, |field, cx| field.set_value(value, cx)).ok();
                }
            })
            .key_context("TextField")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(|_, _: &SearchNext, _, cx| cx.emit(InputEvent::Next)))
            .on_action(cx.listener(|_, _: &SearchPrevious, _, cx| cx.emit(InputEvent::Previous)))
            .on_action(cx.listener(|_, _: &EndSearch, _, cx| cx.emit(InputEvent::Dismiss)))
            .size_full()
            .flex()
            .items_center()
            .overflow_hidden()
            .child(InputText { field: cx.entity() })
    }
}

impl EntityInputHandler for InputState {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        // 密码不交给输入法和系统服务读。
        if self.masked {
            return None;
        }
        let range = range_from_utf16(&self.text, &range);
        actual_range.replace(range_to_utf16(&self.text, &range));
        Some(self.text[range].to_owned())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: range_to_utf16(&self.text, &self.selected), reversed: self.reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| range_to_utf16(&self.text, range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.sync_query(cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|range| range_from_utf16(&self.text, &range))
            .or(self.marked.clone())
            .unwrap_or(self.selected.clone());
        // 回车、制表符等由按键绑定处理，不进文字。
        let typed = text;
        let text = without_controls(typed);
        if ignores_input(typed, &text, &range, self.marked.is_some()) {
            return;
        }
        // 组字确认上屏时，开始组字那一刻已经记过了。
        if self.marked.is_none() {
            self.record(Some(EditKind::Insert));
        }
        self.replace(range, &text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 密码框不组字：组字中的文字不进框，确认上屏的文字经 `replace_text_in_range` 进来。
        if self.masked {
            return;
        }
        let range = range
            .map(|range| range_from_utf16(&self.text, &range))
            .or(self.marked.clone())
            .unwrap_or(self.selected.clone());
        if self.marked.is_none() {
            self.record(Some(EditKind::Insert));
            self.replaced = self.text[range.clone()].to_owned();
        }
        self.text.replace_range(range.clone(), text);
        self.marked = (!text.is_empty()).then(|| range.start..range.start + text.len());
        // 输入法给的选区相对于组字开头，按 UTF-16 计。
        self.selected = match selected {
            Some(selected) => {
                let selected = range_from_utf16(text, &selected);
                range.start + selected.start..range.start + selected.end
            }
            None => range.start + text.len()..range.start + text.len(),
        };
        self.reversed = false;
        self.sync_query(cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.fresh_layout()?;
        let range = range_from_utf16(&self.text, &range);
        let x = |index| bounds.left() + layout.x_for_index(self.shown_index(index)) - self.scroll_x;
        Some(Bounds::from_corners(point(x(range.start), bounds.top()), point(x(range.end), bounds.bottom())))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.bounds?;
        let index = self.fresh_layout()?.index_for_x(point.x - bounds.left() + self.scroll_x)?;
        Some(offset_to_utf16(&self.text, self.text_index(index)))
    }
}

/// 输入框的外框（照 shadcn 的 `Input`），里面是 `InputState`：带圆角和左右留白，终端背景色
/// 的底、前景色的字，字号跟着外面的。边框：出错（`invalid`）时是 `Theme::destructive`，
/// 有焦点时是 `Theme::ring`，平时是 `Theme::input`。`prefix` 画在文字前面，子元素画在文字后面。
///
/// 调用方接着写的样式盖在这些上面（render 时先取下调用方写的，铺上外框的，再叠回去）；写了
/// `border_color` 就不再跟着焦点和出错变。
#[derive(IntoElement)]
pub struct Input {
    frame: Frame<InputState>,
    prefix: Option<AnyElement>,
}

impl Input {
    pub fn new(state: &Entity<InputState>) -> Self {
        Self { frame: Frame::new(state), prefix: None }
    }

    /// 内容不对：边框描成出错的颜色。
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.frame.invalid = invalid;
        self
    }

    /// 画在文字前面的东西，比如搜索框的图标。
    pub fn prefix(mut self, prefix: impl IntoElement) -> Self {
        self.prefix = Some(prefix.into_any_element());
        self
    }
}

impl RenderOnce for Input {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (div, state, children) = self.frame.finish(window, cx, |div| div.h(scaled(28.)).flex().items_center());
        div.children(self.prefix).child(gpui::div().flex_1().min_w_0().h_full().child(state)).children(children)
    }
}

/// `Input` 和多行的 `Textarea` 共用的外框：外面的元素、里面管编辑的 entity、出错没有和调用方加的子元素。
pub(crate) struct Frame<T> {
    pub(crate) div: Div,
    state: Entity<T>,
    pub(crate) invalid: bool,
    pub(crate) children: Vec<AnyElement>,
}

impl<T: Focusable> Frame<T> {
    pub(crate) fn new(state: &Entity<T>) -> Self {
        Self { div: div(), state: state.clone(), invalid: false, children: Vec::new() }
    }

    /// 取下调用方写的样式，铺上外框共用的和 `own`，再把调用方的叠回去。返回外面的元素、管编辑的
    /// entity 和调用方加的子元素。
    pub(crate) fn finish(
        self,
        window: &Window,
        cx: &App,
        own: impl FnOnce(Div) -> Div,
    ) -> (Div, Entity<T>, Vec<AnyElement>) {
        let Self { mut div, state, invalid, children } = self;
        let theme = cx.theme();
        let border = frame_border(theme, invalid, state.focus_handle(cx).is_focused(window));
        let user = std::mem::take(div.style());
        // 留白和边框在管编辑的 entity 外面，点到那里也要把焦点交给它，不再往外交给能拿焦点的容器。
        let focus = state.focus_handle(cx);
        let mut div = own(div)
            .px(px(8.))
            .rounded(px(6.))
            .bg(theme.background)
            .border_1()
            .border_color(border)
            .text_color(theme.foreground)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&focus, cx);
                window.prevent_default();
            });
        div.style().refine(&user);
        (div, state, children)
    }
}

/// 外框的边框色：出错优先，其次有焦点，平时是 `Theme::input`。
fn frame_border(theme: &Theme, invalid: bool, focused: bool) -> Hsla {
    if invalid {
        theme.destructive
    } else if focused {
        theme.ring
    } else {
        theme.input
    }
}

/// `Input`、`Textarea` 把样式、交互和子元素转给外面的元素。
macro_rules! forward_frame {
    ($ty:ty) => {
        impl gpui::Styled for $ty {
            fn style(&mut self) -> &mut gpui::StyleRefinement {
                self.frame.div.style()
            }
        }

        impl gpui::InteractiveElement for $ty {
            fn interactivity(&mut self) -> &mut gpui::Interactivity {
                self.frame.div.interactivity()
            }
        }

        impl gpui::ParentElement for $ty {
            fn extend(&mut self, elements: impl IntoIterator<Item = gpui::AnyElement>) {
                self.frame.children.extend(elements);
            }
        }
    };
}
pub(crate) use forward_frame;

forward_frame!(Input);

/// 输入框里的文字、选区和光标，自己排版绘制以便按位置换算字符。
struct InputText {
    field: Entity<InputState>,
}

struct InputTextLayout {
    line: ShapedLine,
    /// 占位文字；有内容时为 `None`。
    placeholder: Option<ShapedLine>,
    scroll_x: Pixels,
    selection: Option<PaintQuad>,
    /// 有选区时不画光标。
    caret: Option<PaintQuad>,
}

impl Element for InputText {
    type RequestLayoutState = ();
    type PrepaintState = InputTextLayout;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> InputTextLayout {
        let field = self.field.read(cx);
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let run = |len: usize, color| TextRun {
            len,
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shown = field.shown_text().into_owned();
        let runs: Vec<TextRun> = match &field.marked {
            Some(marked) => {
                let (start, end) = (field.shown_index(marked.start), field.shown_index(marked.end));
                [
                    run(start, style.color),
                    TextRun {
                        underline: Some(UnderlineStyle { color: Some(style.color), thickness: px(1.), wavy: false }),
                        ..run(end - start, style.color)
                    },
                    run(shown.len() - end, style.color),
                ]
                .into_iter()
                .filter(|run| run.len > 0)
                .collect()
            }
            None => vec![run(shown.len(), style.color)],
        };
        let line = window.text_system().shape_line(shown.into(), font_size, &runs, None);
        let placeholder = field.placeholder.as_ref().filter(|_| field.text.is_empty()).map(|text| {
            let text = text();
            let color = style.color.opacity(cx.theme().muted_foreground.a);
            let run = run(text.len(), color);
            window.text_system().shape_line(text, font_size, &[run], None)
        });

        // 横向滚动到光标露出来为止，文字缩短时也别在右边留空。
        let width = bounds.size.width - CARET_WIDTH;
        let caret_x = line.x_for_index(field.shown_index(field.cursor()));
        let mut scroll_x = field.scroll_x;
        if caret_x - scroll_x > width {
            scroll_x = caret_x - width;
        }
        if caret_x < scroll_x {
            scroll_x = caret_x;
        }
        let max_scroll = line.width() - width;
        if scroll_x > max_scroll {
            scroll_x = max_scroll;
        }
        if scroll_x < px(0.) {
            scroll_x = px(0.);
        }

        let x = |index| bounds.left() + line.x_for_index(field.shown_index(index)) - scroll_x;
        let selection = (!field.selected.is_empty()).then(|| {
            fill(
                Bounds::from_corners(
                    point(x(field.selected.start), bounds.top()),
                    point(x(field.selected.end), bounds.bottom()),
                ),
                style.color.opacity(0.3),
            )
        });
        // 光标跟着字高走（同多行输入框），界面字号改了也装得下字。
        let caret_height = (font_size * 1.25).min(window.line_height());
        let caret = field.selected.is_empty().then(|| {
            fill(
                Bounds::new(
                    point(x(field.cursor()), bounds.center().y - caret_height / 2.),
                    size(CARET_WIDTH, caret_height),
                ),
                style.color,
            )
        });
        InputTextLayout { line, placeholder, scroll_x, selection, caret }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        layout: &mut InputTextLayout,
        window: &mut Window,
        cx: &mut App,
    ) {
        let field = self.field.read(cx);
        let focus_handle = field.focus_handle.clone();
        let focused = focus_handle.is_focused(window);
        let dragging = field.drag.is_some();
        window.handle_input(&focus_handle, crate::input_handler::ElementInput::new(bounds, self.field.clone()), cx);

        let line_height = window.line_height();
        if focused && let Some(selection) = layout.selection.take() {
            window.paint_quad(selection);
        }
        let origin = point(bounds.left() - layout.scroll_x, bounds.top());
        layout.line.paint(origin, line_height, TextAlign::Left, None, window, cx).ok();
        // 没有内容时光标停在占位文字前面。
        if let Some(placeholder) = &layout.placeholder {
            let origin = point(bounds.left() + CARET_WIDTH + px(2.), bounds.top());
            placeholder.paint(origin, line_height, TextAlign::Left, None, window, cx).ok();
        }
        if focused && let Some(caret) = layout.caret.take() {
            window.paint_quad(caret);
        }

        // 拖选时鼠标出了输入框也要跟着选，所以监听整个窗口的移动和松开。
        if dragging {
            let field = self.field.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && event.pressed_button == Some(MouseButton::Left) {
                    field.update(cx, |field, cx| field.drag_to(event.position.x, cx));
                }
            });
            let field = self.field.clone();
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    field.update(cx, |field, _| field.drag = None);
                }
            });
        }

        let line = layout.line.clone();
        let scroll_x = layout.scroll_x;
        self.field.update(cx, |field, _| {
            field.layout = Some(line);
            field.bounds = Some(bounds);
            field.scroll_x = scroll_x;
        });
    }
}

/// 把调用方取文字的闭包收成 `Hint`。
pub(crate) fn hint<T: Into<SharedString>>(text: impl Fn() -> T + 'static) -> Hint {
    Box::new(move || text().into())
}

/// `text` 里第 `index` 个字节在遮成 `MASK` 后的偏移。
fn masked_offset(text: &str, index: usize) -> usize {
    text[..index].chars().count() * MASK.len_utf8()
}

/// 遮成 `MASK` 后的偏移 `index` 换回 `text` 里的字节偏移，落在一个符号中间时取它前面那个字的开头。
fn unmasked_offset(text: &str, index: usize) -> usize {
    text.char_indices().nth(index / MASK.len_utf8()).map_or(text.len(), |(at, _)| at)
}

/// 去掉回车、换行、制表符这些控制字符：输入框只有一行，写进去的文字不带它们。
fn without_controls(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// 粘贴进来的那一行：输入框只有一行，多行内容只取第一个有字的行，控制字符和打字时一样滤掉。
/// 剪贴板以换行开头时第一行是空的，照取会把选中的文字换成空；整段都没有字时返回 `None`，选区不动。
fn pasted_line(text: &str) -> Option<String> {
    text.lines().map(without_controls).find(|line| !line.is_empty())
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;

    /// 遮着时排版按字数算位置，和文字里的字节偏移来回换得回来。
    #[test]
    fn masked_offsets_count_characters() {
        let text = "a密码b";
        let ends: Vec<_> = (0..=text.len()).filter(|&i| text.is_char_boundary(i)).collect();
        for (n, &end) in ends.iter().enumerate() {
            assert_eq!(masked_offset(text, end), n * MASK.len_utf8());
            assert_eq!(unmasked_offset(text, n * MASK.len_utf8()), end);
        }
        assert_eq!(unmasked_offset(text, 1), 0);
    }

    /// 粘贴取第一个有字的行：开头的空行、只有控制字符的行跳过，整段没字时不粘。
    #[test]
    fn paste_takes_the_first_line_with_text() {
        assert_eq!(pasted_line("abc\ndef").as_deref(), Some("abc"));
        assert_eq!(pasted_line("\nabc\ndef").as_deref(), Some("abc"));
        assert_eq!(pasted_line("\r\n\t\n a\tb").as_deref(), Some(" ab"));
        assert_eq!(pasted_line(""), None);
        assert_eq!(pasted_line("\n\r\n\t\n"), None);
    }

    /// 在选中的文字上组字时，选中的照旧算在已确认的文字里，组的字不算。
    #[test]
    fn composing_over_a_selection_keeps_it_committed() {
        assert_eq!(committed_text("a拼c", Some(&(1..4)), "b"), "abc");
        assert_eq!(committed_text("a拼c", Some(&(1..4)), ""), "ac");
        assert_eq!(committed_text("abc", None, "x"), "abc");
    }

    /// 只有控制字符的输入不删选中的文字；空串是删除，照办。
    #[test]
    fn control_only_input_keeps_the_selection() {
        assert!(ignores_input("\t", "", &(0..3), false));
        assert!(ignores_input("\t", "", &(2..2), false));
        assert!(!ignores_input("", "", &(0..3), false));
        assert!(!ignores_input("\t", "", &(0..3), true));
        assert!(!ignores_input("a", "a", &(0..3), false));
    }

    /// 按字挪光标、删字时，连起来的 emoji、组合附加符号和国旗算一个字。
    #[test]
    fn chars_are_grapheme_clusters() {
        let text = "a👩\u{200d}💻e\u{301}🇺🇸";
        let coder = 1..1 + "👩\u{200d}💻".len();
        let accent = coder.end..coder.end + "e\u{301}".len();
        assert_eq!(previous_char(text, coder.end), coder.start);
        assert_eq!(next_char(text, coder.start), coder.end);
        assert_eq!(next_char(text, accent.start), accent.end);
        assert_eq!(previous_char(text, accent.end), accent.start);
        assert_eq!(next_char(text, accent.end), text.len());
        assert_eq!(previous_char(text, text.len()), accent.end);
        // 光标在字中间（ZWJ 前面、附加符号前面）时往两边都到这个字的边界，不停在字里。
        let inside_coder = 1 + "👩".len();
        assert_eq!(next_char(text, inside_coder), coder.end);
        assert_eq!(previous_char(text, inside_coder), coder.start);
        assert_eq!(next_char(text, accent.start + 1), accent.end);
        assert_eq!(previous_char(text, accent.start + 1), accent.start);
        // 国旗的两个区域指示符号之间也一样。
        let flag = accent.end;
        assert_eq!(next_char(text, flag + "🇺".len()), text.len());
        assert_eq!(previous_char(text, flag + "🇺".len()), flag);
    }

    #[test]
    fn written_text_drops_control_characters() {
        assert_eq!(without_controls("a\nb\r\tc\u{7f}中"), "abc中");
    }

    fn at(text: &str) -> impl FnOnce() -> Snapshot {
        let text = text.to_owned();
        move || Snapshot { selected: text.len()..text.len(), text, reversed: false }
    }

    #[test]
    fn same_kind_edits_merge_until_the_caret_moves() {
        let mut history = History::default();
        history.record(Some(EditKind::Insert), at(""));
        history.record(Some(EditKind::Insert), at("a"));
        history.record(Some(EditKind::Delete), at("ab"));
        history.break_merge();
        history.record(Some(EditKind::Delete), at("a"));
        history.record(None, at(""));
        history.record(None, at("x"));
        let undone: Vec<_> = std::iter::from_fn(|| history.undo(at("now")()).map(|s| s.text)).collect();
        assert_eq!(undone, ["x", "", "a", "ab", ""]);
        assert_eq!(history.redo(at("")()).map(|s| s.text).as_deref(), Some("now"));
        // 撤销过后再打字从新的一步开始，重做的记录清掉。
        history.record(Some(EditKind::Insert), at("q"));
        assert!(history.redo(at("")()).is_none());
    }

    /// 提示画的时候才取，换了语言不用重建输入框。
    #[test]
    fn the_placeholder_is_read_when_drawn() {
        let text = Rc::new(Cell::new("Search"));
        let shown = text.clone();
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_global(crate::theme::tests::dark()));
        let (field, cx) =
            cx.add_window_view(|_, cx| InputState::new(String::new(), cx).with_placeholder(move || shown.get()));
        let mut drawn = || {
            let (_, layout) =
                cx.draw(point(px(0.), px(0.)), size(px(200.), px(20.)), |_, _| InputText { field: field.clone() });
            layout.placeholder.unwrap().text
        };
        assert_eq!(drawn(), "Search");
        text.set("搜索");
        assert_eq!(drawn(), "搜索");
    }

    /// 出错时总描出错色，有焦点时描强调色，平时描输入框的淡边。
    #[test]
    fn frame_border_prefers_invalid_then_focus() {
        let ansi = crate::theme::ansi_colors(&[]);
        let theme =
            Theme::new(runode_types::color::Rgb(0xE6, 0xE1, 0xD8), runode_types::color::Rgb(0x17, 0x16, 0x18), ansi);
        assert_eq!(frame_border(&theme, true, true), theme.destructive);
        assert_eq!(frame_border(&theme, false, true), theme.ring);
        assert_eq!(frame_border(&theme, false, false), theme.input);
    }

    /// 外面的容器自己也能拿焦点时，点输入框边上的留白，焦点照样在输入框里。
    #[test]
    fn clicking_the_padding_focuses_the_field() {
        struct Panel(FocusHandle, Entity<InputState>);
        impl Render for Panel {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().track_focus(&self.0).child(Input::new(&self.1))
            }
        }
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_global(crate::theme::tests::dark()));
        let (panel, cx) =
            cx.add_window_view(|_, cx| Panel(cx.focus_handle(), cx.new(|cx| InputState::new(String::new(), cx))));
        cx.simulate_click(point(px(4.), px(14.)), gpui::Modifiers::default());
        assert!(panel.update_in(cx, |panel, window, cx| panel.1.focus_handle(cx).is_focused(window)));
    }
}
