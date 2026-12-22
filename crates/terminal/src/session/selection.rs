//! 选区：鼠标拖选（libghostty 的手势状态机）、键盘调整、全选，以及取出选中的和整屏的文字。

use std::{
    borrow::Cow,
    time::{Duration, Instant},
};

use libghostty_vt::{
    fmt::{Format, Formatter},
    grid_ref::GridRef,
    point::{self, Point},
    selection::{
        Adjustment,
        gesture::{self, AutoscrollTickEvent, DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent},
    },
};
use runode_types::{grid::GridPoint, input::SelectionAdjust};

use super::{Session, log_err};
use crate::vt::blank_kitty_placeholders;

/// 鼠标选区：libghostty 的手势状态机，加上各类事件复用的对象。
pub(super) struct Selecting {
    gesture: Gesture<'static>,
    press: PressEvent<'static>,
    drag: DragEvent<'static>,
    release: ReleaseEvent<'static>,
    autoscroll: AutoscrollTickEvent<'static>,
    /// 按下事件的时间基准，手势靠两次按下的间隔判断双击、三击。
    epoch: Instant,
    /// 拖动时指针最后的位置和是否选矩形块，自动滚动时沿用。
    pointer: (GridPoint, bool),
}

/// 双击选词时的词边界：Ghostty 默认的那组，加上中文的全角标点。没有标点隔开的一串汉字算一个词。
const WORD_BOUNDARIES: &[char] = &[
    '\0', ' ', '\t', '\'', '"', '│', '`', '|', ':', ';', ',', '(', ')', '[', ']', '{', '}', '<', '>', '$', '，', '。',
    '、', '；', '：', '？', '！', '“', '”', '‘', '’', '（', '）', '《', '》', '【', '】', '「', '」', '『', '』', '…',
    '—',
];

impl Selecting {
    pub(super) fn new() -> libghostty_vt::error::Result<Self> {
        let mut press = PressEvent::new()?;
        press.set_word_boundary_codepoints(WORD_BOUNDARIES)?;
        let mut drag = DragEvent::new()?;
        drag.set_word_boundary_codepoints(WORD_BOUNDARIES)?;
        let mut autoscroll = AutoscrollTickEvent::new()?;
        autoscroll.set_word_boundary_codepoints(WORD_BOUNDARIES)?;
        Ok(Self {
            gesture: Gesture::new()?,
            press,
            drag,
            release: ReleaseEvent::new()?,
            autoscroll,
            epoch: Instant::now(),
            pointer: Default::default(),
        })
    }
}

impl Session {
    pub fn has_selection(&self) -> bool {
        self.terminal.selection().is_ok_and(|s| s.is_some())
    }

    pub fn clear_selection(&mut self) {
        if self.has_selection() {
            log_err("selection clear", self.terminal.set_selection(None));
        }
    }

    /// 左键按下。手势按两次按下的间隔和距离数次数：单击清掉选区、从这里开始拖，
    /// 双击选词，三击选行。`repeat_interval` 是算作连击的最长间隔。
    pub fn select_press(&mut self, at: GridPoint, repeat_interval: Duration) {
        let (x, y) = self.surface_position(at);
        let size = self.size.get();
        let cell = self.viewport_cell(at);
        let s = &mut self.selecting;
        let result = self.terminal.grid_ref(Point::Viewport(cell)).and_then(|grid_ref| {
            let selection = s
                .press
                .set_repeat_distance(f64::from(size.cell_width_px))?
                .set_repeat_interval(repeat_interval)?
                .set_time(s.epoch.elapsed())?
                .set_position(x, y)?
                .apply(&mut s.gesture, &self.terminal, grid_ref)?;
            self.terminal.set_selection(selection)?;
            Ok(())
        });
        log_err("selection press", result);
    }

    /// 按住左键拖动，扩展选区；`rectangle` 时选矩形块。返回是否拖到了网格上下边以外，
    /// 这时要定时调用 `select_autoscroll` 滚动视口。
    pub fn select_drag(&mut self, at: GridPoint, rectangle: bool) -> bool {
        let (x, y) = self.surface_position(at);
        let geometry = self.gesture_geometry();
        let cell = self.viewport_cell(at);
        let s = &mut self.selecting;
        s.pointer = (at, rectangle);
        let result = self.terminal.grid_ref(Point::Viewport(cell)).and_then(|grid_ref| {
            let selection = s.drag.set_rectangle(rectangle)?.set_position(x, y)?.apply(
                &mut s.gesture,
                &self.terminal,
                grid_ref,
                geometry,
            )?;
            self.terminal.set_selection(selection)?;
            Ok(s.gesture.query(&self.terminal).autoscroll()? != gesture::Autoscroll::None)
        });
        log_err("selection drag", result).unwrap_or(false)
    }

    /// 拖到网格外时的定时调用：视口滚一行，再按最后的指针位置扩展选区。返回这次是否滚动了。
    pub fn select_autoscroll(&mut self) -> bool {
        let (at, rectangle) = self.selecting.pointer;
        let (x, y) = self.surface_position(at);
        let geometry = self.gesture_geometry();
        let cell = self.viewport_cell(at);
        let s = &mut self.selecting;
        let result = s.gesture.query(&self.terminal).autoscroll().and_then(|autoscroll| {
            if autoscroll == gesture::Autoscroll::None {
                return Ok(false);
            }
            let selection = s.autoscroll.set_rectangle(rectangle)?.set_position(x, y)?.apply(
                &mut s.gesture,
                &self.terminal,
                cell,
                geometry,
            )?;
            // 没有结果说明起点已不在当前屏幕上（比如切到了备用屏幕），原有选区保持不动。
            if selection.is_some() {
                self.terminal.set_selection(selection)?;
            }
            Ok(selection.is_some())
        });
        log_err("selection autoscroll", result).unwrap_or(false)
    }

    /// 松开左键，结束这次拖动；选区留着。
    pub fn select_release(&mut self, at: GridPoint) {
        let size = self.size.get();
        let inside = (0. ..f32::from(size.cols)).contains(&at.x) && (0. ..f32::from(size.rows)).contains(&at.y);
        let cell = self.viewport_cell(at);
        let grid_ref = inside.then(|| self.terminal.grid_ref(Point::Viewport(cell)).ok()).flatten();
        let s = &mut self.selecting;
        log_err("selection release", s.release.apply(&mut s.gesture, &self.terminal, grid_ref));
    }

    /// 选区的纯文本：软换行处接起来，行尾空白去掉。没有选区时为 `None`。
    pub fn selection_text(&self) -> Option<String> {
        let result = (|| {
            let Some(selection) = self.terminal.selection()? else {
                return Ok(None);
            };
            plain_text(Formatter::new(&self.terminal)?.set_selection(Some(selection))?).map(Some)
        })();
        log_err("selection format", result).flatten()
    }

    /// 选中屏幕和回滚历史里的全部内容。
    pub fn select_all(&mut self) {
        let result = self.terminal.select_all().and_then(|selection| self.terminal.set_selection(selection).map(drop));
        log_err("select all", result);
    }

    /// 用键盘移动选区的终点，并让终点留在视野里。没有选区时返回 `false`，按键照常交给程序。
    pub fn adjust_selection(&mut self, adjustment: SelectionAdjust) -> bool {
        let adjustment = match adjustment {
            SelectionAdjust::Left => Adjustment::Left,
            SelectionAdjust::Right => Adjustment::Right,
            SelectionAdjust::Up => Adjustment::Up,
            SelectionAdjust::Down => Adjustment::Down,
            SelectionAdjust::PageUp => Adjustment::PageUp,
            SelectionAdjust::PageDown => Adjustment::PageDown,
            SelectionAdjust::Home => Adjustment::Home,
            SelectionAdjust::End => Adjustment::End,
        };
        let result = (|| {
            let Some(mut selection) = self.terminal.selection()? else {
                return Ok(None);
            };
            selection.adjust(adjustment)?;
            self.terminal.set_selection(Some(selection))?;
            self.reveal_row(selection.end()).map(Some)
        })();
        match log_err("selection adjust", result).flatten() {
            Some(row) => {
                if let Some(row) = row {
                    self.scroll_to_row(row);
                }
                true
            }
            None => false,
        }
    }

    /// 把视口滚到选区开头；没有选区时什么都不做。
    pub fn scroll_to_selection(&mut self) {
        let result = (|| {
            let Some(selection) = self.terminal.selection()? else {
                return Ok(None);
            };
            self.reveal_row(selection.start())
        })();
        if let Some(row) = log_err("scroll to selection", result).flatten() {
            self.scroll_to_row(row);
        }
    }

    /// `grid_ref` 不在视口里时它在整个屏幕（含回滚历史）中的行号；已经看得到时为 `None`。
    fn reveal_row(&self, grid_ref: GridRef<'_>) -> libghostty_vt::error::Result<Option<u32>> {
        if self.terminal.point_from_grid_ref(grid_ref, point::Space::Viewport)?.is_some() {
            return Ok(None);
        }
        Ok(self.terminal.point_from_grid_ref(grid_ref, point::Space::Screen)?.map(|p| p.y))
    }

    /// 当前屏幕连同回滚历史的纯文本：软换行处接起来，行尾空白去掉。
    pub fn screen_text(&self) -> Option<String> {
        let result = Formatter::new(&self.terminal).and_then(|mut formatter| plain_text(&mut formatter));
        log_err("format screen", result)
    }

    fn gesture_geometry(&self) -> Geometry {
        let size = self.size.get();
        let (cell_width, cell_height) = self.cell_px();
        Geometry {
            columns: u32::from(size.cols.max(1)),
            cell_width: u32::from(cell_width),
            padding_left: 0,
            screen_height: (u32::from(size.rows) * u32::from(cell_height)).max(1),
        }
    }
}

/// `formatter` 范围内的纯文本：软换行处接起来，行尾空白去掉。
fn plain_text(formatter: &mut Formatter<'_, '_>) -> libghostty_vt::error::Result<String> {
    formatter.set_format(Format::Plain)?.set_unwrap(true)?.set_trim(true)?;
    let bytes = formatter.format_alloc(None)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(match blank_kitty_placeholders(&text) {
        Cow::Borrowed(text) => text.to_owned(),
        // 格式化把占位符格算作有字，换成空格以后要补上它的修剪：去掉行尾的空格和末尾的空行。
        Cow::Owned(text) => {
            let text = text.split('\n').map(|line| line.trim_end_matches(' ')).collect::<Vec<_>>().join("\n");
            text.trim_end_matches('\n').to_owned()
        }
    })
}
