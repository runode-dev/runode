//! 铺满窗口的整页（引导、手机、设置）共用的几样：大标题和它下面的说明，主按钮，右上角的关闭按钮。

use gpui::{Div, FontWeight, Stateful, prelude::*, px};

use crate::{
    a11y::{heading, static_text},
    button::{Button, ButtonSize, ButtonVariant},
    font_size::{FontSize, scaled},
    icons::CLOSE_ICON,
    kbd::Kbd,
    theme::Theme,
};

/// 一页的大标题，`size` 是基准字号下的点数。
pub fn headline(id: &'static str, text: String, size: f32) -> Stateful<Div> {
    heading(id, 1, text).text_size(scaled(size)).line_height(scaled(size * 1.2)).font_weight(FontWeight::BOLD)
}

/// 大标题下面的一段说明。
pub fn lead(id: &'static str, text: String, theme: &Theme) -> Stateful<Div> {
    static_text(id, text).text_color(theme.foreground.opacity(0.6)).text_size(FontSize::Title).line_height(scaled(24.))
}

/// 主按钮：反色、圆角到底。`text` 是报给辅助工具的名字，`arrow` 时画出来的字后面带个箭头。
pub fn primary(id: &'static str, text: String, arrow: bool) -> Button {
    let shown = if arrow { format!("{text}  →") } else { text.clone() };
    Button::new(id, text)
        .variant(ButtonVariant::Default)
        .with_size(ButtonSize::Lg)
        .rounded_full()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(shown)
}

/// 右上角的关闭按钮：写着 `text` 和 esc 键帽，报给辅助工具的名字是 `name`。挡住它下面拖动窗口的那一条，按下才是
/// 点按钮。
pub fn close_button(id: &'static str, name: String, text: String, theme: &Theme) -> Button {
    Button::new(id, name)
        .variant(ButtonVariant::Ghost)
        .icon(CLOSE_ICON)
        .icon_size(13.)
        .h(scaled(28.))
        .pl(px(9.))
        .pr(px(6.))
        .gap(px(7.))
        .rounded(px(7.))
        .text_color(theme.subtle_foreground)
        .occlude()
        .child(text)
        .child(Kbd::new("esc"))
}
