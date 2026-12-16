//! 树形列表行尾的一排图标按钮（每个是一个 `Button`）：平时藏着，鼠标移到行上才露出来；
//! 切换着的按钮（固定着的工作流）不悬停也露着。

use std::borrow::Cow;

use gpui::{Context, Div, Window, div, prelude::*, px};

use crate::{
    a11y::{A11yPress, PressDown},
    button::{Button, ButtonSize},
    tooltip::tooltip,
};

type Handler<V> = Box<dyn Fn(&mut V, &mut Window, &mut Context<V>)>;

/// 行尾的一个图标按钮：图标、提示文字和按下时在视图 `V` 上做的事。
pub struct RowButton<V> {
    icon: &'static str,
    text: Cow<'static, str>,
    /// 按下去是切换的，切换着时图标亮一些（`Button::toggled`）；普通按钮为空。
    pub toggled: Option<bool>,
    handler: Handler<V>,
}

pub fn button<V>(
    icon: &'static str,
    text: Cow<'static, str>,
    handler: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> RowButton<V> {
    RowButton { icon, text, toggled: None, handler: Box::new(handler) }
}

/// 一行行尾的按钮。`hovered` 为假（鼠标不在这行）时只露出切换着的，别的按钮在 `a11y`（辅助工具在读）
/// 时照样画给辅助工具，但全透明、不占宽、鼠标点不着，否则不画；一个都没画时名字能排满整行。`enabled` 为假时按不动。
/// 不用 `hidden` 加 `group_hover` 露出来：gpui 在 prepaint 时还不知道这一帧行被悬停，会跳过藏着的
/// 按钮，paint 时却要画它们，就 panic 了。
pub fn row_buttons<V: 'static>(
    buttons: Vec<RowButton<V>>,
    hovered: bool,
    a11y: bool,
    enabled: bool,
    cx: &mut Context<V>,
) -> Option<Div> {
    // 先编号再分：按钮的 id 按它在整排里的位置取，露出别的按钮时切换着的那个 id 不变。
    let (shown, hidden): (Vec<_>, Vec<_>) =
        buttons.into_iter().enumerate().partition(|(_, button)| hovered || button.toggled == Some(true));
    let hidden = if a11y { hidden } else { Vec::new() };
    if shown.is_empty() && hidden.is_empty() {
        return None;
    }
    // 透明的按钮只接辅助工具的按下：鼠标停在行上、却因为刚敲过键不算悬停时，点下去不能按到看不见的按钮。
    let view = cx.entity().downgrade();
    let mut render = |buttons: Vec<(usize, RowButton<V>)>, visible: bool| -> Vec<Button> {
        buttons
            .into_iter()
            .map(|(bi, button)| {
                let handler = button.handler;
                let base = Button::new(("row-button", bi), button.text.clone())
                    .icon(button.icon)
                    .with_size(ButtonSize::IconSm)
                    .toggled(button.toggled)
                    .disabled(!enabled);
                if !visible {
                    return base.when(enabled, |button| button.on_a11y_press(view.clone(), handler));
                }
                base.tooltip(tooltip(button.text, None)).when(enabled, |button| button.on_press_down(cx, handler))
            })
            .collect()
    };
    let row = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .children(render(shown, true))
        .when(!hidden.is_empty(), |row| {
            row.child(div().absolute().right_0().opacity(0.).flex().gap(px(2.)).children(render(hidden, false)))
        });
    Some(row)
}
