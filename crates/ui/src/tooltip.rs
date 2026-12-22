//! 悬停提示：鼠标在按钮或标题上停一会儿弹出的一小块文字，有快捷键时跟在说明后面。颜色在提示自己
//! 画的时候从主题读：弹出它的是悬停事件，那时读到的主题可能是别的窗口的。

use super::{font, font_size::FontSize};
use crate::theme::ActiveTheme as _;
use gpui::{
    Action, AnyView, App, Context, FocusHandle, IntoElement, Render, Role, SharedString, Window, div, prelude::*, px,
};

/// 说明再长也不比这宽，多了折行。
const TOOLTIP_MAX_WIDTH: f32 = 420.;
/// 代码样的长说明（`code_tooltip`）最宽、最高这么多，再高的截掉：悬停提示里滚动不了。
const CODE_TOOLTIP_MAX_WIDTH: f32 = 520.;
const CODE_TOOLTIP_MAX_HEIGHT: f32 = 420.;

/// `focus` 有焦点时按下就派发 `action` 的快捷键：同一个动作在不同地方绑的键不一样时（比如终端里外的
/// 粘贴），菜单要写的是派发给 `focus` 的那一个。
pub fn shortcut_text_in(action: &dyn Action, focus: &FocusHandle, window: &Window) -> Option<SharedString> {
    window
        .highest_precedence_binding_for_action_in(action, focus)
        .map(|binding| SharedString::from(crate::keys::text(binding.keystrokes())))
}

/// `action` 在键位表里的快捷键。后加的绑定优先，取最后一个，快捷键改了也跟着变。
pub fn shortcut_text(action: &dyn Action, cx: &App) -> Option<SharedString> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    keymap
        .bindings_for_action(action)
        .next_back()
        .map(|binding| SharedString::from(crate::keys::text(binding.keystrokes())))
}

/// 交给 `.tooltip()` 的构造函数：`text` 说明作用，`action` 绑了快捷键时在后面写上。
/// 快捷键等弹出时才查，查的是那一刻的键位表。
pub fn tooltip(
    text: impl Into<SharedString>,
    action: Option<&dyn Action>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    let action = action.map(Action::boxed_clone);
    move |_, cx| {
        let shortcut = action.as_deref().and_then(|action| shortcut_text(action, cx));
        let hidden = cx.has_active_drag();
        cx.new(|_| Tooltip { text: text.clone(), shortcut, font: None, hidden }).into()
    }
}

/// 交给 `.tooltip()` 的构造函数：一段多行的、代码样的说明（比如提示词），用等宽字体 `font` 小字画，
/// 比普通的悬停提示宽，太高时截掉下面的。
pub fn code_tooltip(
    text: impl Into<SharedString>,
    font: SharedString,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| {
        let hidden = cx.has_active_drag();
        cx.new(|_| Tooltip { text: text.clone(), shortcut: None, font: Some(font.clone()), hidden }).into()
    }
}

struct Tooltip {
    text: SharedString,
    shortcut: Option<SharedString>,
    /// 代码样的说明用的等宽字体。
    font: Option<SharedString>,
    /// 弹出时正拖着东西，什么也不画。GPUI 拖动时照样给经过的元素弹提示，弹出后按那一帧元素的位置判断还要不要
    /// 显示：放下后元素挪了位置、鼠标还在原处，提示就一直留在别的行上。只在弹出时看一次：拖完了照样不画，等鼠标
    /// 移出去再进来另弹一个。
    hidden: bool,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.hidden {
            return div().into_any_element();
        }
        let theme = cx.theme();
        let fg = theme.foreground;
        font::apply(div(), cx)
            .id("tooltip")
            .role(Role::Tooltip)
            .aria_label(self.text.clone())
            .px(px(8.))
            .py(px(4.))
            .flex()
            .gap(px(8.))
            .rounded(px(4.))
            .border_1()
            .border_color(theme.input)
            .bg(theme.mix(0.08))
            .text_color(fg)
            .map(|tooltip| match &self.font {
                Some(font) => tooltip
                    .max_w(px(CODE_TOOLTIP_MAX_WIDTH))
                    .max_h(px(CODE_TOOLTIP_MAX_HEIGHT))
                    .overflow_hidden()
                    .py(px(6.))
                    .font_family(font.clone())
                    .text_size(FontSize::Small),
                None => tooltip.max_w(px(TOOLTIP_MAX_WIDTH)).text_size(FontSize::Body),
            })
            // 字放在能缩的一格里，长的一行才会在最宽处折行，不然撑出框外。
            .child(div().flex_1().min_w_0().child(self.text.clone()))
            .children(
                self.shortcut.clone().map(|shortcut| div().text_color(cx.theme().muted_foreground).child(shortcut)),
            )
            .into_any_element()
    }
}
