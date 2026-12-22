//! 窗口外框和右侧面板共用的写法：面板的外框、顶上那一条、标题行和居中的说明，以及改动
//! 行数的标签。颜色从主题读（分隔线是 `Theme::border`），所以只在 render 里调。

use std::time::Duration;

use gpui::{
    AccessibleAction, Animation, AnimationExt as _, AnyElement, App, Context, CursorStyle, Div, ElementId, Hsla,
    MouseButton, MouseDownEvent, Role, SharedString, Stateful, Transformation, Window, accesskit::ActionData, div,
    percentage, prelude::*, px, svg,
};

use crate::{
    a11y::StaticText,
    card::card_style,
    drag_window, hsla,
    icons::{CHEVRON_DOWN_ICON, CHEVRON_RIGHT_ICON, SYNC_ICON},
    theme::{ADDED, ActiveTheme as _, REMOVED},
};

/// 透明标题栏的高度：终端内容从它下面开始，这一条用来拖动窗口，多个标签时也画在这里；
/// 显示侧栏时红绿灯落在侧栏顶上。
pub const TITLEBAR_HEIGHT: f32 = 36.;
/// 卡片样式下卡片的圆角，分屏和面板顶上标题条的高度。
pub const CARD_RADIUS: f32 = 10.;
pub const PANE_HEADER_HEIGHT: f32 = 30.;
/// 分隔线两边各留这么宽能按住拖动。
pub const DIVIDER_GRAB_WIDTH: f32 = 6.;

/// 拖动改两边大小的分隔线把手，位置和大小由调用方接着写；`vertical` 时上下拖。按下时不再往下传，交给
/// `pressed`，`double` 说是不是双击（双击通常是恢复默认）；拖动本身由调用方跟着鼠标办。辅助工具报成叫 `label`
/// 的分隔条，加减一下调 `nudge`，`+1.` 是加、`-1.` 是减。
pub fn split_handle<V: 'static>(
    id: impl Into<ElementId>,
    vertical: bool,
    label: impl Into<SharedString>,
    cx: &mut Context<V>,
    pressed: impl Fn(&mut V, bool, &mut Context<V>) + 'static,
    nudge: impl Fn(&mut V, f32, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let view = cx.entity().downgrade();
    let nudge = std::rc::Rc::new(nudge);
    let step = move |delta: f32| {
        let (view, nudge) = (view.clone(), nudge.clone());
        move |_: Option<&ActionData>, window: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| {
                nudge(this, delta, window, cx);
                cx.notify();
            })
            .ok();
        }
    };
    div()
        .id(id)
        .role(Role::Splitter)
        .aria_label(label.into())
        .cursor(if vertical { CursorStyle::ResizeUpDown } else { CursorStyle::ResizeLeftRight })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                pressed(this, event.click_count >= 2, cx);
                cx.notify();
            }),
        )
        .on_a11y_action(AccessibleAction::Increment, step(1.))
        .on_a11y_action(AccessibleAction::Decrement, step(-1.))
}

/// 加了多少行、删了多少行的标签，「+N」和「−N」。
pub fn added_label(count: usize) -> Div {
    div().flex_none().text_color(hsla(ADDED)).child(format!("+{count}"))
}

pub fn removed_label(count: usize) -> Div {
    div().flex_none().text_color(hsla(REMOVED)).child(format!("−{count}"))
}

/// 右侧面板标签下面那一行：这一页的标题和按钮。
pub fn panel_title() -> Div {
    div().flex_none().h(px(PANE_HEADER_HEIGHT)).px(px(10.)).flex().items_center().gap(px(8.))
}

/// 面板里居中的一句说明，比如不在仓库里、没有改动、预览不了；也报给辅助工具。
pub fn panel_message(text: String, cx: &App) -> Stateful<Div> {
    div()
        .id("panel-message")
        .aria_static_text(text.clone())
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .text_color(cx.theme().muted_foreground)
        // 文字直接放在横排的容器里时按整行的宽度排、缩不下去，长的提示两头被切掉；包一层能缩的才按面板宽度折行。
        .child(div().min_w_0().text_center().child(text))
}

/// 预览栏和右侧面板顶上的一条。经典样式下和标题栏等高，能拖动窗口、双击缩放；卡片样式（`cards`）下是
/// 卡片的标题条，和分屏的一样高。
pub fn panel_header(cards: bool, cx: &App) -> Div {
    let header =
        div().flex_none().px(px(10.)).flex().items_center().gap(px(8.)).border_b_1().border_color(cx.theme().border);
    if cards {
        return header.h(px(PANE_HEADER_HEIGHT));
    }
    header.h(px(TITLEBAR_HEIGHT)).on_mouse_down(MouseButton::Left, drag_window)
}

/// 窗口右侧面板各页的底色，卡片样式（`cards`）和经典样式下各一种。
pub fn side_panel_bg(cards: bool, cx: &App) -> Hsla {
    if cards { cx.theme().surface } else { cx.theme().mix(0.03) }
}

/// 右侧面板的外框：定宽、占满高度、竖着排。经典样式下左边一条分隔线，卡片样式（`cards`）下是一张
/// `Theme::surface` 底的卡片。字号由调用方接着写，经典样式下的底色也是。
pub fn panel_shell(id: &'static str, width: f32, cards: bool, cx: &App) -> Stateful<Div> {
    let shell = if cards {
        card_style(div(), cx.theme()).bg(cx.theme().surface).overflow_hidden()
    } else {
        div().border_l_1().border_color(cx.theme().border)
    };
    shell.id(id).flex_none().w(px(width)).h_full().flex().flex_col()
}

/// 树形列表里展开（`expanded`）或收起的箭头。
pub fn chevron(expanded: bool, cx: &App) -> gpui::Svg {
    svg()
        .flex_none()
        .path(if expanded { CHEVRON_DOWN_ICON } else { CHEVRON_RIGHT_ICON })
        .size(px(12.))
        .text_color(cx.theme().muted_foreground)
}

/// 同步图标；`spinning` 时一直转圈，表示还在连远端。
pub fn sync_icon(id: impl Into<ElementId>, spinning: bool, size: f32, color: Hsla) -> AnyElement {
    let icon = svg().flex_none().path(SYNC_ICON).size(px(size)).text_color(color);
    if !spinning {
        return icon.into_any_element();
    }
    // 不限帧时每一帧都要重画，连带它所在的整个窗口按屏幕刷新率重画。
    let animation = Animation::new(Duration::from_secs(1)).repeat().with_max_fps(12.5);
    icon.with_animation(id, animation, |icon, delta| {
        icon.with_transformation(Transformation::rotate(percentage(delta)))
    })
    .into_any_element()
}
