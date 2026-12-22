//! 视口滚动：按像素平滑滚动、翻页、滚到两端和在提示符之间跳转。

use libghostty_vt::terminal::{ScrollViewport, Terminal};
use runode_types::grid::ViewportScroll;

use super::{Session, log_err};

impl Session {
    /// 视口停在最底部，没有翻回滚历史，也没有平滑滚动错开的半行。
    pub fn viewport_at_bottom(&self) -> bool {
        self.terminal.viewport_active().unwrap_or(false) && self.scroll_offset == 0.
    }

    /// 翻回了回滚历史时视口在全部行里的位置：视口顶边在全部行的几成处、视口占全部行的几成，都在 0 到 1
    /// 之间。停在最底部时为空。
    pub fn scrolled_back(&self) -> Option<(f32, f32)> {
        if self.viewport_at_bottom() {
            return None;
        }
        let scrollbar = self.terminal.scrollbar().ok()?;
        if scrollbar.total <= scrollbar.len || scrollbar.total == 0 {
            return None;
        }
        let total = scrollbar.total as f32;
        let top = (scrollbar.offset as f32 - self.scroll_offset).max(0.);
        Some(((top / total).min(1.), (scrollbar.len as f32 / total).min(1.)))
    }

    /// 不开鼠标上报时按像素滚动回滚历史：`lines` 为正往回看，可以是零点几行。凑够整行的
    /// 部分挪视口，剩下的记在 `scroll_offset`，绘制时整屏往下错开这么多，露出视口上面那一行
    /// 的一部分。返回画面是否变了。
    pub fn scroll_smoothly(&mut self, lines: f32) -> bool {
        let top = |terminal: &Terminal<'static>| terminal.scrollbar().map_or(0, |s| s.offset);
        let before = (top(&self.terminal), self.scroll_offset);
        let mut offset = self.scroll_offset + lines;
        let whole = offset.floor();
        if whole != 0. {
            self.move_viewport(ScrollViewport::Delta(-(whole as isize)));
            // 到了历史顶上或者已经在底部时视口挪不动，按实际挪了多少扣。
            offset -= before.0 as f32 - top(&self.terminal) as f32;
        }
        // 视口上面没有行时不能往下错开；在底部继续往下滚时也不会错开成负的。
        let top = top(&self.terminal);
        self.scroll_offset = if top == 0 { 0. } else { offset.clamp(0., 0.999) };
        (top, self.scroll_offset) != before
    }

    /// 滚动视口，让屏幕第 `row` 行落在视口中间。
    pub(super) fn scroll_to_row(&mut self, row: u32) {
        self.scroll_offset = 0.;
        let half = usize::from(self.size.get().rows / 2);
        self.move_viewport(ScrollViewport::Row((row as usize).saturating_sub(half)));
    }

    /// 滚动视口；`Page(n)` 按视口高度翻 n 页，负数往回翻。
    pub fn scroll_viewport(&mut self, scroll: ViewportScroll) {
        self.scroll_offset = 0.;
        let scroll = match scroll {
            ViewportScroll::Top => ScrollViewport::Top,
            ViewportScroll::Bottom => ScrollViewport::Bottom,
            ViewportScroll::Page(pages) => ScrollViewport::Delta(pages * self.size.get().rows as isize),
        };
        self.move_viewport(scroll);
    }

    /// 视口顶上跳过 `prompts` 个提示符，负数往回，靠 shell 集成标在提示符上的记号。那个方向上
    /// 提示符不够时停在最后一个，往后越过最后一个时回到底部。
    pub fn jump_to_prompt(&mut self, prompts: isize) {
        self.scroll_offset = 0.;
        self.move_viewport(ScrollViewport::DeltaPrompt(prompts));
    }

    /// 只挪 VT 的视口，不动 `scroll_offset`。
    pub(super) fn move_viewport(&mut self, scroll: ScrollViewport) {
        log_err("viewport scroll", self.terminal.scroll_viewport(scroll));
    }
}
