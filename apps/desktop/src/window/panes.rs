//! 标签里的终端区：分屏树、分隔线、拖动分隔线时的遮罩，以及别的终端里的程序（经命令行）正在
//! 操作某个分屏时右上角的驱动标记。

use crate::ui::a11y::RevealOnHover;
use crate::ui::panel::split_handle;
use crate::ui::theme::ActiveTheme as _;
use std::{
    borrow::Cow,
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{
    Action, AnyElement, App, Context, CursorStyle, Div, DragMoveEvent, EntityId, ExternalPaths, Focusable, FontWeight,
    MouseButton, MouseDownEvent, MouseMoveEvent, Role, SharedString, Stateful, Window, canvas, div, prelude::*, px,
    relative,
};
use runode_protocol::SessionId;
use runode_types::{
    agent::AgentKind,
    pane::{Axis, Node},
    session::{DriveAction, Driver},
};

use super::{
    AGENT_MARK_SIZE, CARD_GAP, ClosePane, DIVIDER_GRAB_WIDTH, Divider, NewSplitDown, NewSplitRight, NewTab,
    PANE_HEADER_HEIGHT, PressDown, RATIO_STEP, TogglePaneFold, TogglePaneZoom, WindowView,
    agents::{Mark, Status},
    cards,
    model::Tab,
    pane_float::{MovePaneToWindow, TogglePaneFloat},
    pane_move::{DraggedPane, zone_at},
    status_bar,
    titlebar::{agent_mark, pane_label},
};
use crate::file_tree::DraggedFile;
use crate::ui::a11y::StaticText;
use crate::ui::button::{Button, ButtonSize, ButtonVariant};
use crate::ui::{
    badge::{Badge, BadgeVariant},
    card::Card,
};
use crate::{
    ui::icons::{
        CHEVRON_UP_ICON, CLOSE_ICON, DOCK_ICON, FLOAT_ICON, MAXIMIZE_ICON, MINIMIZE_ICON, MINUS_ICON, POP_OUT_ICON,
        SPLIT_DOWN_ICON, SPLIT_RIGHT_ICON,
    },
    ui::{
        font,
        font_size::{FontSize, scaled},
        tooltip::{shortcut_text, tooltip},
    },
};

/// 没有焦点的分屏蒙上一层背景色，这是蒙层的不透明度。
const UNFOCUSED_DIM: f32 = 0.3;
/// 卡片样式下分屏比这窄时标题条上不放按钮，标题留着位置；分屏、放大和关闭照样能用快捷键和菜单。
const PANE_BUTTONS_MIN_WIDTH: f32 = 280.;
/// 终端区底部每个折叠的分屏最宽这么宽，靠左排；多了平分。
const FOLDED_MAX_WIDTH: f32 = 320.;
/// 驱动标记从最近一次操作起显示这么久，之后自己消失。
const DRIVER_SHOWN_MS: u64 = 10_000;

/// 驱动标记还要显示多久；过了 `DRIVER_SHOWN_MS`、不该再显示时为 `None`。宿主的钟比这边快一点
/// 时算刚刚操作。
fn driver_shown_for(at_ms: u64, now_ms: u64) -> Option<Duration> {
    let ago = now_ms.saturating_sub(at_ms);
    (ago < DRIVER_SHOWN_MS).then(|| Duration::from_millis(DRIVER_SHOWN_MS - ago))
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

/// 驱动方怎么称呼：`name_of` 给出它所在会话的称呼，找不到那个
/// 终端时是会话标识的前 8 位；不在 runode 的终端里跑的程序为 `None`。
fn driver_name(by: Option<&str>, name_of: impl Fn(SessionId) -> Option<String>) -> Option<String> {
    let by = by?;
    let title = by.parse::<SessionId>().ok().and_then(name_of);
    Some(title.unwrap_or_else(|| by.chars().take(8).collect()))
}

/// 驱动标记上的文字：「由 <驱动方> 操作 · <动作>」，按 `locale` 的语言。不写过了几秒，免得标记
/// 显示期间每秒重画一次。
fn driver_text(name: Option<&str>, action: DriveAction, locale: &str) -> String {
    let who = match name {
        Some(name) => name.to_owned(),
        None => rust_i18n::t!("driver.outside", locale = locale).into_owned(),
    };
    let action = match action {
        DriveAction::Input => rust_i18n::t!("driver.action.input", locale = locale),
        DriveAction::Keys => rust_i18n::t!("driver.action.keys", locale = locale),
        DriveAction::Paste => rust_i18n::t!("driver.action.paste", locale = locale),
        DriveAction::ClearScreen => rust_i18n::t!("driver.action.clear_screen", locale = locale),
        DriveAction::Kill => rust_i18n::t!("driver.action.kill", locale = locale),
        DriveAction::Unknown => rust_i18n::t!("driver.action.unknown", locale = locale),
    };
    rust_i18n::t!("driver.badge", locale = locale, who = who, action = action).into_owned()
}

impl Tab {
    /// 这个分屏折叠着：用户折叠过，又不是当前分屏，也不是 `forced_open`。切到它时（比如按方向键过去）
    /// 照样展开着画，所以不浮动的分屏里总有一个是展开的。
    fn folded(&self, id: EntityId) -> bool {
        self.marked_folded(id) && self.forced_open() != Some(id)
    }

    fn marked_folded(&self, id: EntityId) -> bool {
        self.collapsed.contains(&id) && id != self.focused && !self.floats(id)
    }

    /// 不浮动的分屏都折叠着时（焦点在浮着的终端上、别的都折叠过）照样展开着画的那个：排在最前的。
    fn forced_open(&self) -> Option<EntityId> {
        let docked = self.docked_root().leaves();
        if docked.iter().all(|id| self.marked_folded(*id)) { docked.first().copied() } else { None }
    }

    /// 折叠这个分屏时接替它的分屏：标签里另一个展开着的；没有时不能折叠。
    pub(super) fn fold_successor(&self, id: EntityId) -> Option<EntityId> {
        self.docked_root().leaves().into_iter().find(|other| *other != id && !self.folded(*other))
    }

    /// 这个标签里有分屏正被别的终端里的程序操作着（驱动标记还没消失）。
    pub(super) fn driven(&self, now_ms: u64, cx: &App) -> bool {
        self.panes.values().any(|(view, _)| {
            view.read(cx).driver().is_some_and(|driver| driver_shown_for(driver.at_ms, now_ms).is_some())
        })
    }
}

impl WindowView {
    /// 当前标签的终端区：分屏树，或者放大着的那一个终端，上面叠着浮着的终端；workspace 里没有标签时是空的标签区。
    pub(super) fn render_panes(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let now = now_ms();
        let badges = self.driver_badges(now, window, cx);
        // 这一帧画出来的分隔线再记下位置；不在画面上的（比如折叠时拿掉的）查不到，按键调大小时就跳过它。
        self.layout.borrow_mut().splits.clear();
        self.schedule_driver_redraw(now, cx);
        let Some(tab) = self.tab() else {
            return self.render_empty_tab(cx);
        };
        let docked = self.render_docked_panes(tab, &badges, window, cx);
        let floating = self.render_floating_panes(tab, &badges, window, cx);
        let layout = self.layout.clone();
        div()
            .relative()
            .size_full()
            .child(
                canvas(move |bounds, _, _| layout.borrow_mut().area = Some(bounds), |_, (), _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            )
            .child(docked)
            .children(floating)
            .into_any_element()
    }

    /// 标签里不浮动的终端：分屏树，或者放大着的那一个终端。
    fn render_docked_panes(
        &self,
        tab: &Tab,
        badges: &HashMap<EntityId, SharedString>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut root = tab.docked_root();
        // 放大的是浮着的终端时（点了浮着的那块）照常画分屏。
        if tab.zoomed && !tab.floats(tab.focused) {
            return self.render_leaf(tab, tab.focused, badges, false, window, cx);
        }
        if let Node::Leaf(only) = root {
            return self.render_leaf(tab, only, badges, false, window, cx);
        }
        let folded: Vec<EntityId> =
            if cards(cx) { root.leaves().into_iter().filter(|id| tab.folded(*id)).collect() } else { Vec::new() };
        if folded.is_empty() {
            return self.render_node(tab, &root, badges, window, cx);
        }
        // 折叠的分屏从分屏树里拿掉，只剩标题条，在终端区底部排成一行；拿掉的是一份拷贝，原来的树和比例不动，
        // 展开后回到原位。
        for id in &folded {
            root.remove(*id);
        }
        let bar = folded
            .into_iter()
            .map(|id| {
                div()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(FOLDED_MAX_WIDTH))
                    .h_full()
                    .child(self.render_leaf(tab, id, badges, false, window, cx))
            })
            .collect::<Vec<_>>();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(CARD_GAP))
            .child(div().flex_1().min_h_0().child(self.render_node(tab, &root, badges, window, cx)))
            // 卡片的边框各占一像素。
            .child(div().flex_none().h(px(PANE_HEADER_HEIGHT + 2.)).flex().gap(px(CARD_GAP)).children(bar))
            .into_any_element()
    }

    /// 没有标签的 workspace 的终端区：一句说明和新建标签的按钮。接着窗口自己的焦点，快捷键照常派发。
    fn render_empty_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let fg = cx.theme().foreground;
        let shortcut = shortcut_text(&NewTab, cx);
        let button = Button::new("empty-new-tab", rust_i18n::t!("menu.new_tab"))
            .variant(ButtonVariant::Outline)
            .h_auto()
            .py(px(6.))
            .gap(px(8.))
            .text_size(FontSize::Medium)
            .text_color(fg.opacity(0.8))
            .child(rust_i18n::t!("menu.new_tab").into_owned())
            .children(shortcut.map(|shortcut| div().text_color(fg.opacity(0.4)).child(shortcut)))
            .on_press_down(cx, |this, window, cx| this.new_tab(&NewTab, window, cx));
        let empty = div()
            .id("empty-tab")
            .track_focus(&self.empty_focus)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .text_size(FontSize::Medium)
            .text_color(fg.opacity(0.45))
            .child(
                div()
                    .id("empty-tab-hint")
                    .aria_static_text(rust_i18n::t!("workspace.empty"))
                    .child(rust_i18n::t!("workspace.empty").into_owned()),
            )
            .child(button);
        if cards(cx) { Card::new().size_full().child(empty).into_any_element() } else { empty.into_any_element() }
    }

    /// 当前标签里各个正被操作的分屏上要显示的驱动标记。
    fn driver_badges(&self, now: u64, window: &Window, cx: &App) -> HashMap<EntityId, SharedString> {
        let locale = rust_i18n::locale();
        let mut badges = HashMap::new();
        for (pane, (view, _)) in self.tab().into_iter().flat_map(|tab| &tab.panes) {
            let Some(driver) = view.read(cx).driver() else {
                continue;
            };
            if driver_shown_for(driver.at_ms, now).is_none() {
                continue;
            }
            let name = driver_name(driver.by.as_deref(), |id| self.session_label(id, window, cx));
            badges.insert(*pane, driver_text(name.as_deref(), driver.action, &locale).into());
        }
        badges
    }

    /// 会话 `id` 怎么称呼：前台是 agent 时用 agent 的名字，前台是别的程序时用程序名，前台是
    /// shell 时用终端标题（shell 的标题多半只是目录名，看不出是谁，所以排在最后）。在所有窗口里
    /// 找；这个窗口正在更新、从窗口表里读不到，直接用 `self`。
    fn session_label(&self, id: SessionId, window: &Window, cx: &App) -> Option<String> {
        let title_in = |view: &WindowView| {
            view.pane_with_session(id, cx).map(|(_, terminal)| terminal.read(cx)).map(|terminal| {
                if let Some(agent) = terminal.agent().filter(|agent| agent.kind.is_known()) {
                    return agent.kind.display_name().to_owned();
                }
                let meta = terminal.meta();
                match &meta.foreground {
                    Some(program) if !meta.foreground_is_shell => {
                        runode_terminal::pty::program_label(program).to_owned()
                    }
                    _ => terminal.title().to_owned(),
                }
            })
        };
        if let Some(title) = title_in(self) {
            return Some(title);
        }
        let own = window.window_handle();
        cx.windows()
            .into_iter()
            .filter(|handle| *handle != own)
            .filter_map(|handle| handle.downcast::<WindowView>())
            .find_map(|handle| title_in(handle.read(cx).ok()?))
    }

    /// 当前 workspace 里还有驱动标记（分屏上的文字或者标签上的图标）显示着时，到最早的那个该消失
    /// 的时候重画一次，它就自己消失了；标记显示着的时候不重画。已经约好的重画不晚于这个时候就
    /// 留着，晚了（比如切到了另一个 workspace）就换成早的。
    fn schedule_driver_redraw(&mut self, now: u64, cx: &mut Context<Self>) {
        let next = self
            .workspace()
            .tabs
            .iter()
            .flat_map(|tab| tab.panes.values())
            .filter_map(|(view, _)| view.read(cx).driver().map(|driver: &Driver| driver.at_ms))
            .filter_map(|at| driver_shown_for(at, now))
            .min();
        let Some(next) = next else {
            return;
        };
        let due = now + next.as_millis() as u64;
        if self.driver_redraw.as_ref().is_some_and(|(at, _)| *at <= due) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(next).await;
            this.update(cx, |this, cx| {
                this.driver_redraw = None;
                cx.notify();
            })
            .ok();
        });
        self.driver_redraw = Some((due, task));
    }

    /// 一个终端：经典样式下是终端本身，卡片样式和浮着的（`floating`）是带标题条的卡片。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_leaf(
        &self,
        tab: &Tab,
        id: EntityId,
        badges: &HashMap<EntityId, SharedString>,
        floating: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = tab.panes[&id].0.clone();
        let dimmed = !tab.zoomed && !tab.root.is_leaf() && id != tab.focused;
        let layout = self.layout.clone();
        let badge = badges.get(&id).map(|text| driver_badge(("driver-badge", id), text.clone(), cx));
        let cards = cards(cx) || floating;
        let label = pane_label(view.read(cx));
        let mark = tab.pane_mark(id, cx);
        let (split, focused) = (!tab.zoomed && !tab.root.is_leaf(), id == tab.focused);
        let terminal = div()
            .relative()
            .when(!cards, |terminal| terminal.size_full())
            // 终端自己没变时复用上一帧画好的内容：别的终端有输出、分屏标题上的转圈每动一格，上面的
            // `WindowView` 都要重画，不缓存的话每一下都要把所有终端格子重新排一遍。
            .child(super::cached_page(view, window))
            .child(
                canvas(
                    move |bounds, _, _| {
                        layout.borrow_mut().panes.insert(id, bounds);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            // 蒙层没有鼠标处理，点击照样落到下面的终端上。
            .when(dimmed, |leaf| {
                leaf.child(div().absolute().inset_0().bg(cx.theme().background.opacity(UNFOCUSED_DIM)))
            })
            .children(badge)
            .children(self.pane_drop_overlay(id, cx))
            // 拖来的分屏：经过时记下落点画提示，放下时挪到这一块或者对调。浮着的终端不在分屏里，不接。
            .when(!floating, |terminal| {
                terminal
                    .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<DraggedPane>, _, cx| {
                        let dragged = event.drag(cx).pane;
                        this.track_pane_drop(dragged, id, event.bounds, event.event.position, cx);
                    }))
                    .on_drop(cx.listener(move |this, dragged: &DraggedPane, window, cx| {
                        this.pane_drop = None;
                        let bounds = this.layout.borrow().panes.get(&id).copied();
                        if let Some(zone) = bounds.and_then(|bounds| zone_at(bounds, window.mouse_position()))
                            && dragged.pane != id
                        {
                            this.drop_pane_on_pane(dragged.pane, id, zone, window, cx);
                        }
                    }))
            })
            // 从文件树或访达拖来的文件放到这个终端上：切到它，把路径打进去。文件树里的和终端在同一台机器上，
            // 访达里的在这台电脑上。
            .on_drop(cx.listener(move |this, dragged: &DraggedFile, window, cx| {
                this.drop_paths_on_pane(id, std::slice::from_ref(&dragged.path), false, window, cx);
            }))
            .on_drop(cx.listener(move |this, dropped: &ExternalPaths, window, cx| {
                this.drop_paths_on_pane(id, dropped.paths(), true, window, cx);
            }));
        if !cards {
            return pane_group(terminal.id(("pane", id)), label, mark, split, focused).into_any_element();
        }
        let group = SharedString::from(format!("pane-{}", id.as_u64()));
        // 折叠的分屏只画标题条（摆在终端区底部），终端不画；位置照样记下，按方向
        // 切换时能切过去。
        if split && tab.folded(id) {
            let layout = self.layout.clone();
            return pane_group(pane_card(id, cx), label, mark, split, focused)
                .aria_expanded(false)
                .group(group.clone())
                .relative()
                .size_full()
                .overflow_hidden()
                .child(self.render_pane_header(tab, id, group, cx))
                .child(
                    canvas(move |bounds, _, _| _ = layout.borrow_mut().panes.insert(id, bounds), |_, (), _, _| {})
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                )
                .into_any_element();
        }
        // 卡片：上面是标题条，下面是终端。终端四周留一点，它的方角落在卡片的圆角里面。终端用四边
        // 定位撑满标题条下面的部分：百分比的高度在这里会按整张卡片算，比剩下的高出一个标题条。
        let inset = px(4.);
        pane_group(pane_card(id, cx), label, mark, split, focused)
            .when(split, |el| el.aria_expanded(true))
            .group(group.clone())
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_pane_header(tab, id, group, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(terminal.absolute().top_0().left(inset).right(inset).bottom(inset)),
            )
            .into_any_element()
    }

    /// 卡片样式下和浮着的终端顶上的标题条：名字、agent 是哪家、目录（开来跑的命令还在跑时前面是在干活的
    /// 标记），右边是 agent 状态的胶囊和向右、向下分屏，浮动，放大或还原，关闭分屏的按钮，当前分屏一直显示，别的分屏悬停时显示；
    /// 分屏窄于 `PANE_BUTTONS_MIN_WIDTH` 时不放。浮着的终端只有停靠和关闭，一直显示。
    /// 点标题条切到这个分屏，双击放大或还原；浮着的按住标题条拖着挪。
    fn render_pane_header(
        &self,
        tab: &Tab,
        id: EntityId,
        group: SharedString,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let split = !tab.root.is_leaf();
        let current = id == tab.focused;
        let floating = tab.floats(id);
        // 宽度取上一帧画出来的；还没画过时当它够宽。
        let narrow =
            self.layout.borrow().panes.get(&id).is_some_and(|bounds| bounds.size.width < px(PANE_BUTTONS_MIN_WIDTH));
        let view = tab.panes[&id].0.read(cx);
        let (name, dir) = pane_label(view);
        let task_running = view.task().is_some() && view.running().is_some();
        let theme = cx.theme();
        let fg_hsla = theme.foreground;
        let mark = tab.pane_mark(id, cx);
        let spinner = (mark.is_none() && task_running).then(|| task_spinner(id, cx));
        // agent 的名字已经当了标题时不再写一遍。
        let agent_text = mark
            .map(|mark| mark.kind)
            .filter(|kind| kind.is_known() && kind.display_name() != &*name)
            .map(|kind| kind.display_name());
        let agent_name =
            agent_text.map(|text| div().min_w_0().truncate().text_color(theme.subtle_foreground).child(text));
        let dir_text = dir.clone();
        let dir = dir.map(|dir| {
            div()
                .min_w_0()
                // 放不下时依次截短目录、名字（留下几个字），最后是 agent 名和状态胶囊，右边的按钮不让。
                .flex_shrink(1e5)
                .truncate()
                .text_color(theme.muted_foreground)
                .when_some(font::mono(cx), |dir, family| dir.font_family(family))
                .child(dir)
        });
        // 状态写在右边的胶囊里；空闲时不放。
        let status = mark.and_then(|mark| {
            let variant = match mark.status {
                Status::Blocked => BadgeVariant::Warning,
                Status::Working => BadgeVariant::Info,
                Status::Done => BadgeVariant::Success,
                Status::Idle => return None,
            };
            Some(
                Badge::new(mark.status.label())
                    .variant(variant)
                    .flex_shrink_1()
                    .h(scaled(20.))
                    .px(px(9.))
                    .text_size(FontSize::Body)
                    .font_weight(FontWeight::MEDIUM),
            )
        });
        type Handler = fn(&mut WindowView, EntityId, &mut Window, &mut Context<WindowView>);
        let hover_bg = cx.theme().accent;
        let mut button = |key: &'static str,
                          icon: &'static str,
                          text: Cow<'static, str>,
                          action: Option<&dyn Action>,
                          handler: Handler| {
            Button::new(key, text.clone())
                .icon(icon)
                .icon_size(13.)
                .with_size(ButtonSize::Icon)
                .size(px(22.))
                .tooltip(tooltip(text, action))
                .on_press_down(cx, move |this, window, cx| handler(this, id, window, cx))
        };
        let folded = split && tab.folded(id);
        let float = if floating {
            Some(button(
                "pane-float",
                DOCK_ICON,
                rust_i18n::t!("tooltip.dock_split"),
                Some(&TogglePaneFloat),
                |this, id, window, cx| {
                    this.dock_pane(id, window, cx);
                },
            ))
        } else if !folded && tab.can_float(id) {
            Some(button(
                "pane-float",
                FLOAT_ICON,
                rust_i18n::t!("tooltip.float_split"),
                Some(&TogglePaneFloat),
                |this, id, window, cx| {
                    this.float_pane(id, window, cx);
                },
            ))
        } else {
            None
        };
        // 展开和点标题条一样：`focus_pane_from_header` 先把它展开。
        let fold = if folded {
            Some(button(
                "pane-fold",
                CHEVRON_UP_ICON,
                rust_i18n::t!("tooltip.expand_split"),
                None,
                |this, id, window, cx| {
                    this.focus_pane_from_header(id, window, cx);
                },
            ))
        } else if split && !tab.zoomed && !floating && tab.fold_successor(id).is_some() {
            Some(button(
                "pane-fold",
                MINUS_ICON,
                rust_i18n::t!("tooltip.collapse_split"),
                Some(&TogglePaneFold),
                |this, id, window, cx| {
                    this.fold_pane(id, window, cx);
                },
            ))
        } else {
            None
        };
        let pop_out = floating.then(|| {
            button(
                "pane-window",
                POP_OUT_ICON,
                rust_i18n::t!("tooltip.move_split_to_window"),
                Some(&MovePaneToWindow),
                |this, id, window, cx| this.pop_out_pane(id, None, true, window, cx),
            )
        });
        let (zoom_icon, zoom_text) = if tab.zoomed {
            (MINIMIZE_ICON, rust_i18n::t!("tooltip.restore_split"))
        } else {
            (MAXIMIZE_ICON, rust_i18n::t!("menu.zoom_split"))
        };
        let buttons = div()
            .flex_none()
            .flex()
            .gap(px(2.))
            // 折叠的分屏只有展开和关闭两个按钮，一直显示，窄了也不收；浮着的只有停靠和关闭。
            .when(!folded && !floating, |buttons| {
                buttons
                    .child(button(
                        "pane-split-right",
                        SPLIT_RIGHT_ICON,
                        rust_i18n::t!("menu.split_right"),
                        Some(&NewSplitRight),
                        |this, id, window, cx| {
                            this.focus_pane_from_header(id, window, cx);
                            this.new_split_right(&NewSplitRight, window, cx);
                        },
                    ))
                    .child(button(
                        "pane-split-down",
                        SPLIT_DOWN_ICON,
                        rust_i18n::t!("menu.split_down"),
                        Some(&NewSplitDown),
                        |this, id, window, cx| {
                            this.focus_pane_from_header(id, window, cx);
                            this.new_split_down(&NewSplitDown, window, cx);
                        },
                    ))
            })
            .children(fold)
            .children(pop_out)
            .children(float)
            .when(split && !folded && !floating, |buttons| {
                buttons.child(button(
                    "pane-zoom",
                    zoom_icon,
                    zoom_text,
                    Some(&TogglePaneZoom),
                    |this, id, window, cx| {
                        this.focus_pane_from_header(id, window, cx);
                        this.toggle_pane_zoom(&TogglePaneZoom, window, cx);
                    },
                ))
            })
            .child(button(
                "pane-close",
                CLOSE_ICON,
                rust_i18n::t!("tooltip.close_split"),
                Some(&ClosePane),
                |this, id, window, cx| {
                    this.confirm_close_pane(id, window, cx);
                },
            ))
            // 不能用 display 切换：悬停状态在 prepaint 和 paint 之间可能变化，会去画没 prepaint 过的子元素。
            .when(!(current && split) && !folded && !floating, |buttons| buttons.reveal_on_hover(group));
        let dragged = DraggedPane::new(id, name.clone());
        // 报成以分屏名字命名的一组，里面的按钮在辅助工具里有了所属，各分屏的同一种按钮分得清。
        let description = [
            agent_text.map(SharedString::from),
            dir_text,
            mark.filter(|mark| !matches!(mark.status, Status::Idle)).map(|mark| mark.status.label()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(rust_i18n::t!("a11y.separator").as_ref());
        div()
            .id(("pane-header", id))
            .role(Role::Group)
            .aria_label(name.clone())
            .when(!description.is_empty(), |header| header.aria_description(description))
            // 拖浮着的终端的标题是挪它（`start_float_drag`），拖分屏的标题是把它挪到别处。
            .when(!floating, |header| header.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone())))
            .flex_none()
            .h(px(PANE_HEADER_HEIGHT))
            .pl(px(14.))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .text_size(FontSize::Body)
            // 条高定死，界面字号调到最大时默认的行高比条还高，折叠的那条会把字截掉一半；行高收紧到放得下。
            .line_height(relative(1.2))
            .text_color(fg_hsla.opacity(if current || !split { 0.9 } else { 0.55 }))
            .children(spinner)
            .child(
                div()
                    .min_w(scaled(40.))
                    .flex_shrink(100.)
                    .max_w(relative(0.6))
                    .truncate()
                    .text_size(FontSize::Medium)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
            .children(agent_name)
            // 折叠的分屏也写目录：几个都是 bash 时只靠它分得清，放不下就截短。
            .children(dir)
            .child(div().flex_1())
            .children(status)
            .children((!narrow || folded).then_some(buttons))
            // 折叠的分屏整条都能点，点了展开。
            .when(folded, |header| header.cursor_pointer().hover(|header| header.bg(hover_bg)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.focus_pane_from_header(id, window, cx);
                    if floating {
                        this.start_float_drag(id, event.position, None, cx);
                    } else if event.click_count >= 2 {
                        this.toggle_pane_zoom(&TogglePaneZoom, window, cx);
                    }
                }),
            )
    }

    /// 在分屏的标题条上点了一下：切到这个分屏，折叠着的展开。已经是当前分屏时不动，放大着也不还原。
    fn focus_pane_from_header(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut()
            && tab.collapsed.remove(&id)
        {
            self.save(cx);
        }
        if self.tab().is_some_and(|tab| tab.focused == id) {
            window.focus(&self.focus_handle(cx), cx);
        } else {
            self.focus_pane_in_active_tab(id, window, cx);
        }
    }

    /// 把分屏折叠成只剩标题条，收到终端区底部，空出的地方让给别的分屏。折叠的是当前分屏时焦点交给别的
    /// 展开着的分屏。
    fn fold_pane(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut() else {
            return;
        };
        let Some(next) = tab.fold_successor(id) else {
            return;
        };
        tab.collapsed.insert(id);
        if tab.focused == id {
            self.focus_pane_in_active_tab(next, window, cx);
        } else {
            self.save(cx);
            cx.notify();
        }
    }

    /// 快捷键和菜单：折叠当前分屏；切过去看的折叠分屏就地展开。经典样式没有
    /// 标题条可收，放大着时别的分屏都看不见，都不办。
    pub(super) fn toggle_pane_fold(&mut self, _: &TogglePaneFold, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut() else {
            return;
        };
        let id = tab.focused;
        if tab.collapsed.remove(&id) {
            self.save(cx);
            cx.notify();
        } else if cards(cx) && !tab.zoomed && !tab.floats(id) {
            self.fold_pane(id, window, cx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node(
        &self,
        tab: &Tab,
        node: &Node<EntityId>,
        badges: &HashMap<EntityId, SharedString>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let split = match node {
            Node::Leaf(id) => return self.render_leaf(tab, *id, badges, false, window, cx),
            Node::Split(split) => split,
        };
        let (id, axis, ratio) = (split.id, split.axis, split.ratio);
        let horizontal = axis == Axis::Horizontal;
        let first = self.render_node(tab, &split.first, badges, window, cx);
        let second = self.render_node(tab, &split.second, badges, window, cx);
        // 卡片样式下两张卡片之间空出 `CARD_GAP`，空隙本身就是分隔线；经典样式下是一像素的线。
        let cards = cards(cx);
        let line = if cards { cx.theme().foreground.opacity(0.) } else { cx.theme().foreground.opacity(0.15) };
        let gap = if cards { CARD_GAP } else { 1. };
        let grab = if cards { CARD_GAP } else { DIVIDER_GRAB_WIDTH };
        let layout = self.layout.clone();
        div()
            .relative()
            .size_full()
            .flex()
            .when(!horizontal, |split| split.flex_col())
            .child(
                div()
                    .flex_none()
                    .map(
                        |pane| {
                            if horizontal { pane.w(relative(ratio)).h_full() } else { pane.h(relative(ratio)).w_full() }
                        },
                    )
                    .min_w_0()
                    .min_h_0()
                    .child(first),
            )
            .child(
                div()
                    .flex_none()
                    .bg(line)
                    .map(|divider| if horizontal { divider.w(px(gap)).h_full() } else { divider.h(px(gap)).w_full() }),
            )
            .child(div().flex_1().min_w_0().min_h_0().child(second))
            .child(
                canvas(
                    move |bounds, _, _| {
                        layout.borrow_mut().splits.insert(id, bounds);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            // 分隔线只有一像素宽，在它两侧放一条透明的把手供拖动。
            .child(
                split_handle(
                    ("divider", id),
                    !horizontal,
                    rust_i18n::t!("divider.split").into_owned(),
                    cx,
                    move |this, double, cx| {
                        if double {
                            // 双击分隔线让两边一样大。
                            if let Some(tab) = this.tab_mut() {
                                tab.root.set_ratio(id, 0.5);
                            }
                            this.save(cx);
                        } else {
                            this.dragging_divider = Some(Divider::Split(id, axis));
                        }
                    },
                    move |this, delta, _, cx| {
                        if let Some(tab) = this.tab_mut()
                            && let Some(ratio) = tab.root.ratio(id)
                        {
                            tab.root.set_ratio(id, ratio + delta * RATIO_STEP);
                        }
                        this.save(cx);
                    },
                )
                .absolute()
                .map(|handle| {
                    if horizontal {
                        handle.top_0().h_full().w(px(grab)).left(relative(ratio)).ml(px((gap - grab) / 2.))
                    } else {
                        handle.left_0().w_full().h(px(grab)).top(relative(ratio)).mt(px((gap - grab) / 2.))
                    }
                }),
            )
            .into_any_element()
    }

    /// 拖动分隔线期间盖在整个窗口上的一层：接住所有鼠标移动和松开，免得落进终端或侧栏。
    pub(super) fn render_divider_drag(&self, divider: Divider, cx: &mut Context<Self>) -> Div {
        let vertical = matches!(
            divider,
            Divider::Split(_, Axis::Vertical)
                | Divider::GitGraph
                | Divider::GitHubActions(_)
                | Divider::SnappedScreen(_)
                | Divider::Preview(Axis::Vertical)
        );
        div()
            .absolute()
            .size_full()
            .occlude()
            .cursor(if vertical { CursorStyle::ResizeUpDown } else { CursorStyle::ResizeLeftRight })
            // 终端在窗口上监听移动和松开，这里拦下，拖动期间它们收不到。
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                cx.stop_propagation();
                let Some(divider) = this.dragging_divider else {
                    return;
                };
                // 在窗口外松开时收不到松开事件，回来时按键已经没按着了。
                if event.pressed_button != Some(MouseButton::Left) {
                    this.dragging_divider = None;
                    this.save(cx);
                    cx.notify();
                    return;
                }
                let (id, axis) = match divider {
                    Divider::Split(id, axis) => (id, axis),
                    Divider::Sidebar => {
                        // 卡片样式下分隔线落在侧栏和卡片之间的空隙中间。
                        let spacing = if cards(cx) { CARD_GAP / 2. } else { 0. };
                        this.resize_sidebar(f32::from(event.position.x) - spacing);
                        cx.notify();
                        return;
                    }
                    Divider::Panel => {
                        let viewport = f32::from(window.viewport_size().width);
                        // 卡片样式下分隔线和窗口右边之间还有卡片的间距，按经典样式算宽度前先扣掉。
                        let widths = this.right_panel_widths(viewport);
                        let spacing = if cards(cx) {
                            this.right_divider_offset(widths, true) - this.right_divider_offset(widths, false)
                        } else {
                            0.
                        };
                        this.resize_right_panel(f32::from(event.position.x), viewport - spacing);
                        cx.notify();
                        return;
                    }
                    Divider::GitHubActions(si) => {
                        this.resize_actions_section(si, f32::from(event.position.y), cx);
                        cx.notify();
                        return;
                    }
                    Divider::SnappedScreen(id) => {
                        this.resize_snapped_screen(id, f32::from(event.position.y), cx);
                        cx.notify();
                        return;
                    }
                    Divider::Preview(_) => {
                        this.drag_preview_divider(event.position, cx);
                        cx.notify();
                        return;
                    }
                    Divider::GitGraph => {
                        // 卡片样式下面板的卡片底下离窗口底边还有一段间距。
                        let spacing = if cards(cx) { CARD_GAP } else { 0. };
                        let viewport = this.snapped_panel_bottom(cx).unwrap_or_else(|| {
                            f32::from(window.viewport_size().height) - spacing - status_bar::height(cx)
                        });
                        this.resize_git_graph(f32::from(event.position.y), viewport, cx);
                        cx.notify();
                        return;
                    }
                };
                let Some(bounds) = this.layout.borrow().splits.get(&id).copied() else {
                    return;
                };
                let ratio = if axis == Axis::Horizontal {
                    (event.position.x - bounds.origin.x) / bounds.size.width
                } else {
                    (event.position.y - bounds.origin.y) / bounds.size.height
                };
                if let Some(tab) = this.tab_mut() {
                    tab.root.set_ratio(id, ratio);
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.dragging_divider = None;
                    this.save(cx);
                    cx.notify();
                }),
            )
    }
}

/// 把分屏报成一组，名字（`label`）是标题条上写的，说明是目录和 agent 的状态（`mark`）；分了屏（`split`）
/// 时标出它是不是当前分屏。经典样式下是终端本身，卡片样式下是那张卡片。
fn pane_group<E: StatefulInteractiveElement + IntoElement>(
    el: E,
    (name, dir): (SharedString, Option<SharedString>),
    mark: Option<Mark>,
    split: bool,
    focused: bool,
) -> E {
    let description = [dir.map(String::from), mark.map(Mark::describe)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(rust_i18n::t!("a11y.separator").as_ref());
    el.role(Role::Group)
        .aria_label(name)
        .when(!description.is_empty(), |el| el.aria_description(description))
        .when(split, |el| el.aria_selected(focused))
}

/// 装着分屏 `id` 的卡片，边是 `Theme::border`。
fn pane_card(id: EntityId, cx: &App) -> Card {
    Card::new().id(("pane", id)).border_color(cx.theme().border)
}

/// 标题条前面在干活的标记：开来跑的命令还在跑。
fn task_spinner(id: EntityId, cx: &App) -> AnyElement {
    let mark = Mark { kind: AgentKind::Other, status: Status::Working };
    div()
        .id(("pane-task", id))
        .role(Role::Status)
        .aria_label(rust_i18n::t!("tasks.running"))
        .flex_none()
        .w(px(AGENT_MARK_SIZE))
        .flex()
        .justify_center()
        .items_center()
        .child(agent_mark(Some(mark), ("pane-task-spinner", id), AGENT_MARK_SIZE, false, cx))
        .into_any_element()
}

/// 分屏右上角的驱动标记。没有鼠标处理，点击照样落到下面的终端上。
fn driver_badge(id: impl Into<gpui::ElementId>, text: SharedString, cx: &gpui::App) -> Badge {
    Badge::new(text.clone())
        .variant(BadgeVariant::Outline)
        .id(id)
        .role(Role::Status)
        .aria_label(text)
        .absolute()
        .top(px(6.))
        .right(px(10.))
        .max_w(relative(0.8))
        .min_w_0()
        .h_auto()
        .px(px(8.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(cx.theme().mix(0.12).opacity(0.92))
        .text_size(FontSize::Small)
        .text_color(cx.theme().foreground.opacity(0.8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_badge_goes_away_ten_seconds_after_the_drive() {
        assert_eq!(driver_shown_for(1_000, 1_000), Some(Duration::from_secs(10)));
        assert_eq!(driver_shown_for(1_000, 4_250), Some(Duration::from_millis(6_750)));
        assert_eq!(driver_shown_for(1_000, 10_999), Some(Duration::from_millis(1)));
        assert_eq!(driver_shown_for(1_000, 11_000), None);
        // 宿主的钟快一点时算刚刚。
        assert_eq!(driver_shown_for(5_000, 4_000), Some(Duration::from_secs(10)));
    }

    #[test]
    fn the_driver_is_named_by_its_session_or_its_id() {
        let by = "0123456789abcdef0123456789abcdef";
        let known: SessionId = by.parse().unwrap();
        let name_of = |id: SessionId| (id == known).then(|| "Claude Code".to_owned());
        assert_eq!(driver_name(Some(by), name_of).as_deref(), Some("Claude Code"));
        assert_eq!(driver_name(Some("fedcba9876543210fedcba9876543210"), name_of).as_deref(), Some("fedcba98"));
        assert_eq!(driver_name(Some("abc"), name_of).as_deref(), Some("abc"));
        assert_eq!(driver_name(None, name_of), None);
    }

    #[test]
    fn badge_text_names_the_driver_and_the_action() {
        assert_eq!(driver_text(Some("claude"), DriveAction::Input, "zh-Hans"), "由 claude 操作 · 打字");
        assert_eq!(driver_text(Some("claude"), DriveAction::Keys, "en"), "Driven by claude · keys");
        assert_eq!(driver_text(None, DriveAction::Paste, "en"), "Driven by a program outside Runode · paste");
        for action in [DriveAction::ClearScreen, DriveAction::Kill, DriveAction::Unknown] {
            for locale in ["en", "zh-Hans", "zh-Hant"] {
                let text = driver_text(Some("x"), action, locale);
                assert!(!text.contains("driver."), "{locale}: {text}");
            }
        }
    }
}
