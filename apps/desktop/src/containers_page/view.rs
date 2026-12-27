//! 容器页怎么画：顶上一行（引擎、个数、搜索），左边的导航，中间的列表，右边选中那一样的详情；连不上、空着和什么
//! 引擎都没有时的说明。

use std::{ops::Range, rc::Rc};

use gpui::{
    AnyElement, App, Axis, Context, ElementId, FontWeight, Hsla, KeyDownEvent, Role, SharedString, Stateful, Window,
    canvas, div, prelude::*, px, svg, uniform_list,
};
use runode_types::container::{EngineKind, ResourceKind};

use super::{
    ContainersEvent, ContainersPage, PickEngine,
    items::{self, Act, Item, Place, Tone},
    own::{self, EnableKubernetes, IntroduceEngine},
    sections,
};
use crate::{
    i18n::{action_for, tr},
    ui::{
        a11y::{Press as _, PressDown as _, StaticText as _, heading},
        button::{Button, ButtonSize, ButtonVariant},
        dialog::is_dismiss_key,
        font_size::{self, FontSize, scaled},
        icons::{
            ARROW_LEFT_ICON, CLOSE_ICON, CONTAINER_ICON, DISK_ICON, EYE_ICON, GLOBE_ICON, LAYERS_ICON, MINUS_ICON,
            NETWORK_ICON, PLAY_ICON, PLUG_ICON, PLUS_ICON, POD_ICON, REFRESH_ICON, SEARCH_ICON, STOP_ICON,
            TERMINAL_ICON, TRASH_ICON, VIEW_LIST_ICON, WORKLOAD_ICON,
        },
        input::Input,
        menu::{MenuHost as _, MenuItem, MenuTrigger as _},
        panel::{chevron, panel_message},
        row_buttons::{RowButton, button, row_buttons},
        scrollbar::scrollbar,
        select::SelectTrigger,
        theme::{ActiveTheme as _, Theme},
        tooltip::tooltip,
    },
};

/// 列表一行、组头和各栏标题的高度，下面的宽度也都按基准字号写。
const ROW_HEIGHT: f32 = 32.;
const NAV_WIDTH: f32 = 148.;
/// 页窄时导航只留图标。
const NARROW_NAV_WIDTH: f32 = 44.;
const DETAIL_WIDTH: f32 = 320.;
/// 比这窄时导航只留图标。
const NARROW: f32 = 560.;
/// 比这窄时有引擎可挑就不写标题。
const TITLED: f32 = 400.;
/// 比这窄时详情占住列表的位置，不再并排。
const COMPACT: f32 = 760.;

/// 列表里的一行。
pub(super) enum Line {
    Group { place: Place, count: String, open: bool, acts: Vec<Act> },
    Item(Row),
}

/// 列表里一样东西的一行。
pub(super) struct Row {
    pub(super) id: String,
    name: String,
    state: Option<(Tone, String)>,
    cells: Vec<String>,
    acts: Vec<Act>,
    /// 在有组头的组里，往里缩一些。
    nested: bool,
}

/// 按显示的东西取的元素 id。
fn named(prefix: &str, id: &str) -> ElementId {
    ElementId::Name(format!("{prefix}-{id}").into())
}

fn act_icon(act: Act) -> &'static str {
    match act {
        Act::Logs => VIEW_LIST_ICON,
        Act::Shell => TERMINAL_ICON,
        Act::Start => PLAY_ICON,
        Act::Restart => REFRESH_ICON,
        Act::Stop => STOP_ICON,
        Act::Remove => TRASH_ICON,
    }
}

fn section_icon(section: ResourceKind) -> &'static str {
    match section {
        ResourceKind::Containers => CONTAINER_ICON,
        ResourceKind::Images => LAYERS_ICON,
        ResourceKind::Volumes => DISK_ICON,
        ResourceKind::Networks => NETWORK_ICON,
        ResourceKind::Pods => POD_ICON,
        ResourceKind::Workloads => WORKLOAD_ICON,
        ResourceKind::Services => PLUG_ICON,
    }
}

/// 翻译键里这一类叫什么。
fn section_key(section: ResourceKind) -> &'static str {
    match section {
        ResourceKind::Containers => "containers",
        ResourceKind::Images => "images",
        ResourceKind::Volumes => "volumes",
        ResourceKind::Networks => "networks",
        ResourceKind::Pods => "pods",
        ResourceKind::Workloads => "workloads",
        ResourceKind::Services => "services",
    }
}

fn section_name(section: ResourceKind) -> String {
    tr(&format!("containers.section.{}", section_key(section)))
}

fn kind_name(kind: EngineKind) -> &'static str {
    match kind {
        EngineKind::Docker => "Docker",
        EngineKind::Kubernetes => "Kubernetes",
    }
}

fn tone_color(tone: Tone, theme: &Theme) -> Hsla {
    match tone {
        Tone::Good => theme.success,
        Tone::Busy => theme.warning,
        Tone::Bad => theme.destructive,
        Tone::Idle => theme.muted_foreground.opacity(0.5),
    }
}

/// 写状态的字：平常的和别的栏一样淡，要留意的带颜色。
fn tone_text(tone: Tone, theme: &Theme) -> Hsla {
    match tone {
        Tone::Good | Tone::Idle => theme.muted_foreground,
        Tone::Busy => theme.warning_text,
        Tone::Bad => theme.destructive,
    }
}

fn dot(tone: Tone, theme: &Theme) -> gpui::Div {
    div().flex_none().size(px(7.)).rounded_full().bg(tone_color(tone, theme))
}

/// 图标按钮，`label` 是提示，也是报给辅助工具的名字。
pub(super) fn icon_button(id: impl Into<ElementId>, icon: &'static str, label: String) -> Button {
    Button::new(id, label.clone()).icon(icon).with_size(ButtonSize::Icon).cursor_pointer().tooltip(tooltip(label, None))
}

impl ContainersPage {
    /// 列表现在的各行。筛选着时组都展开。
    pub(super) fn lines(&self, cx: &App) -> Vec<Line> {
        let Some(resources) = self.resources() else { return Vec::new() };
        let query = self.query(cx);
        let groups = items::groups(resources, query);
        // 都不归组时不要组头。
        let headed = groups.iter().any(|group| group.place != Place::Others);
        let mut lines = Vec::new();
        for group in groups {
            let open = !query.trim().is_empty() || group.place.folded() == self.toggled.contains(&group.place.key());
            if headed {
                let (count, acts) = (group.count(), group.acts());
                lines.push(Line::Group { place: group.place.clone(), count, open, acts });
            }
            if !open && headed {
                continue;
            }
            lines.extend(group.items.iter().map(|item| {
                let id = item.id();
                // 正在做的事盖过原来的状态，写在最后有状态的那一栏。
                let doing = self.doing.get(&id).and_then(|act| act.doing());
                let state = item.state();
                let mut cells = item.cells();
                if let (Some(doing), Some(cell)) = (&doing, cells.last_mut()) {
                    cell.clone_from(doing);
                }
                Line::Item(Row {
                    name: item.name(),
                    state: doing.map(|doing| (Tone::Busy, doing)).or(state),
                    cells,
                    acts: item.acts().into_iter().filter(|act| item.blocked(*act).is_none()).collect(),
                    nested: headed,
                    id,
                })
            }));
        }
        lines
    }

    /// 顶上一行：标题、引擎、个数，右边是搜索和关闭；`listing` 是下面列着东西，没有时不要个数和搜索。
    fn render_header(&mut self, page: f32, listing: bool, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let narrow = page < NARROW;
        let title = match &self.computer.name {
            Some(name) => rust_i18n::t!("containers.title_on", name = name.as_str()).into_owned(),
            None => tr("containers.title"),
        };
        let has_engine = self.engine().is_some();
        // 再窄就放不下标题了，让给引擎和搜索。
        let titled = !has_engine || page >= TITLED;
        let select = has_engine.then(|| self.render_engine_select(narrow, window, cx));
        let all = self.resources().map(items::items).filter(|all| listing && !all.is_empty());
        let summary = all.map(|all| {
            let up = all.iter().filter(|item| matches!(item, Item::Container(it) if it.state.is_up())).count();
            let text = if self.section == ResourceKind::Containers {
                rust_i18n::t!("containers.running", count = up)
            } else {
                rust_i18n::t!("containers.total", count = all.len())
            };
            text.into_owned()
        });
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let summary = summary.filter(|_| !narrow).map(|text| {
            div()
                .id("containers-summary")
                .aria_static_text(text.clone())
                .min_w_0()
                .truncate()
                .text_color(muted)
                .child(text)
        });
        let unused = listing
            && self.section == ResourceKind::Images
            && self.resources().is_some_and(|it| {
                items::items(it)
                    .iter()
                    .any(|item| matches!(item, Item::Image(image) if image.name.is_none() && !image.used))
            });
        let prune = unused.then(|| {
            Button::new("containers-prune", tr("containers.prune"))
                .variant(ButtonVariant::Outline)
                .cursor_pointer()
                .on_press(cx, |this, window, cx| this.prune_images(window, cx))
        });
        let search = (has_engine && listing).then(|| {
            Input::new(&self.search)
                .prefix(svg().flex_none().path(SEARCH_ICON).size(px(13.)).text_color(muted))
                .flex_1()
                .min_w(scaled(90.))
                .max_w(scaled(220.))
                .h(scaled(26.))
                .px(px(8.))
                .gap(px(6.))
                .rounded(px(6.))
                .bg(cx.theme().field)
        });
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .py(px(12.))
            .when(titled, |header| {
                header.child(
                    heading("containers-title", 1, title)
                        .min_w_0()
                        .truncate()
                        .text_size(FontSize::Heading)
                        .font_weight(FontWeight::BOLD),
                )
            })
            .children(select)
            .children(summary)
            .children(self.render_own_controls(cx))
            .child(div().flex_1())
            .children(prune)
            .children(search)
            .child(
                icon_button("containers-close", CLOSE_ICON, tr("containers.close"))
                    .on_press(cx, |_, _, cx| cx.emit(ContainersEvent::Close)),
            )
    }

    fn engine_menu_open(&self) -> bool {
        self.menu().is_some()
    }

    fn toggle_engine_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine_menu_open() {
            self.close_menu(window, cx);
            return;
        }
        let shown = self.engine().map(|engine| engine.id.clone());
        let own_kubernetes = self.lacks_kubernetes(cx);
        let mut items = Vec::new();
        for kind in [EngineKind::Docker, EngineKind::Kubernetes] {
            let of_kind: Vec<_> = self.engines().iter().filter(|engine| engine.id.kind == kind).collect();
            let offered = own_kubernetes && kind == EngineKind::Kubernetes;
            if of_kind.is_empty() && !offered {
                continue;
            }
            if !items.is_empty() {
                items.push(None);
            }
            items.push(Some(MenuItem::label(kind_name(kind).into(), None, None)));
            items.extend(of_kind.into_iter().map(|engine| {
                let pick = PickEngine { kind, context: engine.id.context.clone() };
                let checked = shown.as_ref() == Some(&engine.id);
                let item = MenuItem::checkbox(own::name(engine), None, checked, Box::new(pick));
                if engine.endpoint.is_empty() || engine.id == own::own_id(kind) {
                    return Some(item);
                }
                Some(item.with_description(engine.endpoint.clone()).with_tooltip(engine.endpoint.clone()))
            }));
            if offered {
                items.push(Some(MenuItem::new(
                    tr("containers.own.enable_kubernetes"),
                    Box::new(EnableKubernetes),
                    true,
                    cx,
                )));
            }
        }
        if self.own_engine(cx).is_some_and(|own| !own.enabled) {
            items.push(None);
            items.push(Some(MenuItem::new(tr("containers.own.introduce"), Box::new(IntroduceEngine), true, cx)));
        }
        self.open_dropdown(items, self.focus.clone(), None, cx);
        self.set_menu_width(300.);
    }

    /// 挑引擎的框：写着现在看的 context，菜单挂在它下面。
    fn render_engine_select(&mut self, narrow: bool, window: &Window, cx: &mut Context<Self>) -> SelectTrigger {
        let theme = cx.theme();
        let (muted, border, hover_bg) = (theme.muted_foreground, theme.control_border, theme.mix(0.07));
        let value = self.engine().map(own::name).unwrap_or_default();
        let open = self.engine_menu_open();
        let bottom = self.select_bottom.clone();
        let menu = self.render_dropdown_menu_rightward(self.select_bottom.get(), window, cx);
        SelectTrigger::new("containers-engine", tr("containers.engine"), value)
            .when(!narrow, |select| {
                select.leading(div().flex_none().text_color(muted).child(kind_name(self.section.engine())))
            })
            .aria_expanded(open)
            .relative()
            .flex_shrink_1()
            .min_w(scaled(90.))
            .max_w(scaled(280.))
            .h(scaled(26.))
            .pl(px(10.))
            .pr(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(border)
            .hover(move |trigger| trigger.bg(hover_bg))
            .closes_menu(cx, Self::engine_menu_open)
            .on_press_down(cx, |this, window, cx| this.toggle_engine_menu(window, cx))
            .child(
                canvas(move |bounds, _, _| bottom.set(f32::from(bounds.bottom())), |_, (), _, _| {})
                    .absolute()
                    .size_full(),
            )
            .children(menu)
    }

    /// 左边的导航：Docker 和 Kubernetes 各一组，没有那类引擎的不列。
    fn render_nav(&self, narrow: bool, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let theme = cx.theme().clone();
        let groups: Vec<_> = [EngineKind::Docker, EngineKind::Kubernetes]
            .into_iter()
            .filter(|kind| self.engines().iter().any(|engine| engine.id.kind == *kind))
            .map(|kind| {
                let name = kind_name(kind);
                let title = (!narrow).then(|| {
                    heading(name, 2, name)
                        .px(px(10.))
                        .pt(px(10.))
                        .pb(px(4.))
                        .text_size(FontSize::Small)
                        .text_color(theme.muted_foreground)
                });
                let tabs = sections(kind).iter().map(|&section| {
                    let selected = section == self.section;
                    let color = if selected { theme.foreground } else { theme.subtle_foreground };
                    let (selected_bg, hover_bg) = (theme.accent_selected, theme.accent);
                    let label = section_name(section);
                    div()
                        .id(section_key(section))
                        .role(Role::Tab)
                        .aria_label(label.clone())
                        .aria_selected(selected)
                        .h(scaled(28.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_color(color)
                        .map(|tab| if selected { tab.bg(selected_bg) } else { tab.hover(|tab| tab.bg(hover_bg)) })
                        .child(svg().flex_none().path(section_icon(section)).size(px(14.)).text_color(color))
                        .when(!narrow, |tab| tab.child(div().min_w_0().truncate().child(label.clone())))
                        .when(narrow, |tab| tab.justify_center().px(px(0.)).tooltip(tooltip(label, None)))
                        .on_press(cx, move |this, _, cx| this.show_section(section, cx))
                });
                let tabs = div()
                    .id(SharedString::from(format!("containers-tabs-{name}")))
                    .role(Role::TabList)
                    .aria_label(name)
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .children(tabs.collect::<Vec<_>>());
                div().flex().flex_col().when(narrow, |group| group.pb(px(8.))).children(title).child(tabs)
            })
            .collect();
        div()
            .id("containers-nav")
            .flex_none()
            .w(scaled(if narrow { NARROW_NAV_WIDTH } else { NAV_WIDTH }))
            .h_full()
            .overflow_y_scroll()
            .p(px(if narrow { 6. } else { 8. }))
            .border_r_1()
            .border_color(theme.border)
            .children(groups)
    }

    /// 各栏的标题。
    fn render_columns(&self, width: f32, cx: &App) -> gpui::Div {
        let muted = cx.theme().muted_foreground;
        let cell = |title: String, width: Option<f32>| {
            div()
                .min_w_0()
                .truncate()
                .map(|cell| match width {
                    Some(width) => cell.flex_none().w(scaled(width)),
                    None => cell.flex_1(),
                })
                .child(title)
        };
        div()
            .flex_none()
            .h(scaled(26.))
            .px(px(16.))
            .flex()
            .items_center()
            .gap(px(12.))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(FontSize::Small)
            .text_color(muted)
            .child(cell(tr("containers.column.name"), None))
            .children(
                (items::columns(self.section).iter())
                    .filter(|column| width >= column.from)
                    .map(|column| cell(tr(column.title), column.width)),
            )
    }

    /// 中间的列表，`width` 是它的宽度（基准字号下）。
    fn render_list(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let Some(resources) = self.resources() else {
            return match &self.error {
                Some(reason) => self.render_problem(reason.clone(), cx),
                None => panel_message(tr("containers.loading"), cx).size_full().into_any_element(),
            };
        };
        if items::items(resources).is_empty() {
            let key = format!("containers.empty.{}", section_key(self.section));
            return panel_message(tr(&key), cx).size_full().into_any_element();
        }
        let lines = Rc::new(self.lines(cx));
        if lines.is_empty() {
            let text = rust_i18n::t!("containers.no_match", query = self.query(cx)).into_owned();
            return panel_message(text, cx).size_full().into_any_element();
        }
        let list = uniform_list(
            "containers-lines",
            lines.len(),
            cx.processor(move |this, range: Range<usize>, window, cx| {
                let a11y = window.is_a11y_active();
                (lines[range].iter()).map(|line| this.render_line(line, width, a11y, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .size_full()
        .p(px(6.));
        let scroll = self.list_scroll.0.borrow().base_handle.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_columns(width, cx))
            .child(
                div()
                    .id("containers-list")
                    .role(Role::Tree)
                    .aria_label(section_name(self.section))
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(list)
                    .child(scrollbar("containers-scroll", scroll, Axis::Vertical)),
            )
            .into_any_element()
    }

    fn render_line(&self, line: &Line, width: f32, a11y: bool, cx: &mut Context<Self>) -> AnyElement {
        match line {
            Line::Group { place, count, open, acts } => self.render_group(place, count, *open, acts, a11y, cx),
            Line::Item(row) => self.render_row(row, width, a11y, cx),
        }
    }

    /// 一行行尾的按钮，悬停时露出来，盖在各栏上面、不挤动它们，所以要最后画。
    fn end_buttons(
        &self,
        id: &str,
        selected: bool,
        buttons: Vec<RowButton<Self>>,
        a11y: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let hovered = self.hovered.as_deref() == Some(id);
        let buttons = row_buttons(buttons, hovered, a11y, true, cx)?;
        let theme = cx.theme();
        let row_bg = if selected { theme.accent_selected } else { theme.accent };
        let base = theme.background;
        let end = div().absolute().right(px(6.)).top_0().h_full().pl(px(8.)).flex().items_center();
        let end = end.when(hovered, |end| {
            // 悬停的底色可能是半透明的，垫一层页的底色才盖得住下面的字。
            let cover = || div().absolute().top_0().left_0().size_full();
            end.child(cover().bg(base)).child(cover().bg(row_bg))
        });
        Some(end.child(buttons))
    }

    /// 一行的外壳：高度，选中和悬停的底色。
    fn line_shell(&self, id: &str, selected: bool, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let (hover_bg, selected_bg) = {
            let theme = cx.theme();
            (theme.accent, theme.accent_selected)
        };
        let hovered = self.hovered.as_deref() == Some(id);
        let key = id.to_owned();
        div()
            .id(named("container-line", id))
            .role(Role::TreeItem)
            .relative()
            .w_full()
            .h(scaled(ROW_HEIGHT))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |line| line.bg(selected_bg))
            .when(!selected && hovered, |line| line.bg(hover_bg))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hovered = Some(key.clone());
                } else if this.hovered.as_ref() == Some(&key) {
                    this.hovered = None;
                }
                cx.notify();
            }))
    }

    fn render_group(
        &self,
        place: &Place,
        count: &str,
        open: bool,
        acts: &[Act],
        a11y: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (key, title) = (place.key(), place.title());
        let buttons = acts
            .iter()
            .map(|&act| {
                let key = key.clone();
                button(act_icon(act), act.label().into(), move |this: &mut Self, window, cx| {
                    this.act_on_group(&key, act, window, cx)
                })
            })
            .collect();
        let muted = cx.theme().muted_foreground;
        let project = matches!(place, Place::Project(_))
            .then(|| div().flex_none().text_size(FontSize::Small).text_color(muted).child("compose"));
        let end = self.end_buttons(&key, false, buttons, a11y, cx);
        self.line_shell(&key, false, cx)
            .aria_label(title.clone())
            .aria_description(count.to_owned())
            .aria_level(1)
            .aria_expanded(open)
            .gap(px(6.))
            .child(chevron(open, cx))
            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(title))
            .children(project)
            .child(div().flex_none().text_size(FontSize::Small).text_color(muted).child(count.to_owned()))
            .children(end)
            .on_press(cx, move |this, _, cx| this.toggle_group(&key, cx))
            .into_any_element()
    }

    fn render_row(&self, row: &Row, width: f32, a11y: bool, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected.as_ref() == Some(&row.id);
        let buttons = row
            .acts
            .iter()
            .filter(|_| !self.doing.contains_key(&row.id))
            .map(|&act| {
                let id = row.id.clone();
                button(act_icon(act), act.label().into(), move |this: &mut Self, window, cx| {
                    this.act_on(&id, act, window, cx)
                })
            })
            .collect();
        let end = self.end_buttons(&row.id, selected, buttons, a11y, cx);
        let shell = self.line_shell(&row.id, selected, cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let columns = items::columns(self.section);
        let cells = columns.iter().zip(&row.cells).filter(|(column, _)| width >= column.from).map(|(column, text)| {
            let color = match &row.state {
                Some((tone, state)) if state == text => tone_text(*tone, theme),
                _ => muted,
            };
            div()
                .id(column.title)
                .min_w_0()
                .truncate()
                .map(|cell| match column.width {
                    Some(width) => cell.flex_none().w(scaled(width)),
                    None => cell.flex_1(),
                })
                .text_color(color)
                .when_some(full_text(text), |cell, text| cell.tooltip(tooltip(text, None)))
                .child(text.clone())
        });
        let cells: Vec<_> = cells.collect();
        // 名字、状态之外的各栏接在后面读，栏名也读出来，不然只听到几个数。
        let described: Vec<String> = (columns.iter().zip(&row.cells))
            .filter(|(_, text)| !text.is_empty())
            .map(|(column, text)| format!("{} {text}", tr(column.title)))
            .collect();
        let id = row.id.clone();
        shell
            .aria_label(row.name.clone())
            .aria_description(described.join(", "))
            .aria_level(if row.nested { 2 } else { 1 })
            .aria_selected(selected)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    // 缩进用占位的，写成 padding 会让这一栏比表头里的宽。
                    .when(row.nested, |name| name.child(div().flex_none().w(px(10.))))
                    .children(row.state.as_ref().map(|(tone, _)| dot(*tone, theme)))
                    .child(
                        div()
                            .id("name")
                            .min_w_0()
                            .truncate()
                            .when_some(full_text(&row.name), |name, text| name.tooltip(tooltip(text, None)))
                            .child(row.name.clone()),
                    ),
            )
            .children(cells)
            .children(end)
            .on_press(cx, move |this, window, cx| {
                window.focus(&this.focus, cx);
                let id = (this.selected.as_ref() != Some(&id)).then(|| id.clone());
                this.select(id, cx)
            })
            .into_any_element()
    }

    /// 列不出来：连不上哪个引擎、能怎么办、原话，以及重试。
    fn render_problem(&self, reason: String, cx: &mut Context<Self>) -> AnyElement {
        let engine = self.engine().map(own::name).unwrap_or_default();
        let title = rust_i18n::t!("containers.unreachable", engine = engine).into_owned();
        let hint = items::hint(&reason, &self.computer.os).map(tr);
        self.render_notice("containers-problem", title, hint, Some(reason), cx)
            .child(
                Button::new("containers-retry", tr("containers.retry"))
                    .variant(ButtonVariant::Outline)
                    .cursor_pointer()
                    .on_press(cx, |this, _, cx| this.follow(cx)),
            )
            .into_any_element()
    }

    /// 居中的一段说明：标题、说明和小字的原话，按钮由调用方接在下面。
    pub(super) fn render_notice(
        &self,
        id: &'static str,
        title: String,
        detail: Option<String>,
        reason: Option<String>,
        cx: &App,
    ) -> gpui::Div {
        let theme = cx.theme();
        let spoken = [Some(title.clone()), detail.clone(), reason.clone()];
        let spoken = spoken.into_iter().flatten().collect::<Vec<_>>().join("\n");
        div().size_full().flex().flex_col().items_center().justify_center().gap(px(12.)).p(px(24.)).child(
            div()
                .id(id)
                .aria_static_text(spoken)
                .max_w(scaled(440.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .text_center()
                .child(div().text_size(FontSize::Large).font_weight(FontWeight::SEMIBOLD).child(title))
                .children(detail.map(|detail| div().text_color(theme.subtle_foreground).child(detail)))
                .children(
                    reason.map(|reason| {
                        div().text_size(FontSize::Small).text_color(theme.muted_foreground).child(reason)
                    }),
                ),
        )
    }

    /// 一个引擎都没有：说清缺什么，Linux 上给出官方的安装命令。
    fn render_no_engine(&self, cx: &mut Context<Self>) -> AnyElement {
        let recheck = Button::new("containers-recheck", tr("containers.recheck"))
            .cursor_pointer()
            .on_press(cx, |this, _, cx| this.find_engines(cx));
        if let Some(Err(reason)) = &self.engines {
            let title = tr("containers.engines_failed");
            let notice = self.render_notice("containers-none", title, None, Some(reason.clone()), cx);
            return notice.child(recheck.variant(ButtonVariant::Outline)).into_any_element();
        }
        let linux = self.computer.os == "linux";
        let detail = tr(if linux { "containers.none_detail_linux" } else { "containers.none_detail" });
        let install = |id: &'static str, key: &str, command: &'static str, cx: &mut Context<Self>| {
            Button::new(id, tr(key))
                .variant(ButtonVariant::Outline)
                .cursor_pointer()
                .on_press(cx, move |_, _, cx| Self::install(command, cx))
        };
        let buttons = div()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap(px(8.))
            .when(linux, |buttons| {
                let docker = "curl -fsSL https://get.docker.com | sudo sh";
                let k3s = "curl -sfL https://get.k3s.io | sh -";
                buttons
                    .child(install("containers-install-docker", "containers.install_docker", docker, cx))
                    .child(install("containers-install-k3s", "containers.install_k3s", k3s, cx))
            })
            .child(recheck.variant(ButtonVariant::Ghost));
        self.render_notice("containers-none", tr("containers.none"), Some(detail), None, cx)
            .child(buttons)
            .into_any_element()
    }

    /// 右边选中那一样的详情；`compact` 时它占住列表的位置，左上角多一个返回。
    fn render_detail(&self, item: Item, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = item.id();
        let name = item.name();
        let doing = self.doing.get(&id).and_then(|act| act.doing());
        let state = doing.clone().map(|doing| (Tone::Busy, doing)).or_else(|| item.state());
        let state = state.map(|(tone, text)| {
            div()
                .id("container-state")
                .aria_static_text(text.clone())
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(tone_text(tone, &theme))
                .child(dot(tone, &theme))
                .child(text)
        });
        let title = div()
            .flex()
            .items_start()
            .gap(px(8.))
            .when(compact, |title| {
                title.child(
                    icon_button("container-back", ARROW_LEFT_ICON, tr("containers.back"))
                        .on_press(cx, |this, _, cx| this.select(None, cx)),
                )
            })
            .child(
                heading("container-name", 2, name.clone())
                    .flex_1()
                    .min_w_0()
                    .text_size(FontSize::Title)
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .when(!compact, |title| {
                title.child(
                    icon_button("container-unselect", CLOSE_ICON, tr("containers.close_detail"))
                        .on_press(cx, |this, _, cx| this.select(None, cx)),
                )
            });
        let busy = doing.is_some();
        let acts = item.acts();
        let several = acts.len() > 1;
        let buttons: Vec<_> = (acts.into_iter())
            .map(|act| {
                let (id, label, why) = (id.clone(), act.label(), item.blocked(act));
                let disabled = busy || why.is_some();
                // 和别的排在一起时删除只画图标，一行才放得下。
                let icon_only = several && act == Act::Remove;
                let hint = why.clone().or_else(|| icon_only.then(|| label.clone()));
                Button::new(named("container-act", &format!("{act:?}")), label.clone())
                    .variant(ButtonVariant::Outline)
                    .map(|button| match icon_only {
                        true => button
                            .icon(act_icon(act))
                            .icon_size(12.)
                            .with_size(ButtonSize::IconSm)
                            .size(scaled(22.))
                            .rounded(px(6.)),
                        false => button.with_size(ButtonSize::Sm),
                    })
                    .aria_label(action_for(&label, &name))
                    .disabled(disabled)
                    .when_some(why, |button, why| button.aria_description(why))
                    .when_some(hint, |button, hint| button.tooltip(tooltip(hint, None)))
                    .when(!disabled, |button| {
                        button.cursor_pointer().on_press(cx, move |this, window, cx| this.act_on(&id, act, window, cx))
                    })
            })
            .collect();
        let buttons = (!buttons.is_empty()).then(|| div().flex().flex_wrap().gap(px(6.)).children(buttons));
        let details = self.details.as_ref().filter(|(of, _)| *of == id).map(|(_, details)| details);
        let mut body: Vec<AnyElement> = Vec::new();
        body.extend(state.map(IntoElement::into_any_element));
        body.extend(buttons.map(IntoElement::into_any_element));
        if let Some(stats) = &self.stats {
            body.push(fact("containers.fact.cpu", stats.cpu.clone(), &theme));
            body.push(fact("containers.fact.memory", stats.memory.clone(), &theme));
        }
        if let Item::Workload(it) = item
            && it.id.kind.scales()
        {
            body.push(self.render_replicas(&id, it.wanted, cx));
        }
        body.extend(self.render_domains(item, cx));
        body.extend(self.render_ports(item, cx));
        body.extend(item.facts(details).into_iter().map(|(key, value)| fact(key, value, &theme)));
        if let Some(details) = details {
            let mounts = details.mounts.iter().map(|mount| {
                let read_only =
                    if mount.read_only { format!(" · {}", tr("containers.read_only")) } else { String::new() };
                format!("{} → {}{read_only}", mount.source, mount.target)
            });
            let mounts = mounts.collect::<Vec<_>>().join("\n");
            if !mounts.is_empty() {
                body.push(fact("containers.fact.mounts", mounts, &theme));
            }
            body.extend(self.render_env(&details.env, cx));
        }
        div()
            .id("container-detail")
            .role(Role::Group)
            .aria_label(name)
            .h_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(12.))
            .map(|detail| {
                if compact {
                    detail.flex_1().min_w_0()
                } else {
                    detail.flex_none().w(scaled(DETAIL_WIDTH)).border_l_1().border_color(theme.border)
                }
            })
            .child(title.flex_none().px(px(16.)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        div()
                            .id("container-facts")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.detail_scroll)
                            .px(px(16.))
                            .pb(px(16.))
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .children(body),
                    )
                    .child(scrollbar("container-facts-scroll", self.detail_scroll.clone(), Axis::Vertical)),
            )
            .into_any_element()
    }

    /// 详情里容器的本地域名，能在浏览器里打开的是链接；用户还没同意过的，下面带着请他同意的按钮。
    fn render_domains(&self, item: Item, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Item::Container(container) = item else { return None };
        let domains = self.domains(&container.id, cx);
        if domains.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let domains: Vec<_> = (domains.into_iter())
            .map(|(domain, url)| match url {
                Some(url) => {
                    let name = rust_i18n::t!("containers.domains.open", address = url).into_owned();
                    link(named("container-domain", &domain), name, domain)
                        .on_press(cx, move |_, _, cx| cx.open_url(&url))
                        .into_any_element()
                }
                None => div()
                    .id(named("container-domain", &domain))
                    .aria_static_text(domain.clone())
                    .max_w_full()
                    .truncate()
                    .tooltip(tooltip(domain.clone(), None))
                    .child(domain)
                    .into_any_element(),
            })
            .collect();
        let set_up = self.render_set_up_domains(cx);
        let domains = div().flex_1().min_w_0().flex().flex_col().items_start().gap(px(4.)).children(domains);
        let domains = domains.children(set_up.map(|button| button.mt(px(2.))));
        Some(fact_row("containers.fact.domains", &theme).child(domains).into_any_element())
    }

    /// 详情里的端口，能在浏览器里打开的是链接。
    fn render_ports(&self, item: Item, cx: &mut Context<Self>) -> Option<AnyElement> {
        let endpoint = self.engine()?.endpoint.clone();
        let ports = item.ports(&endpoint);
        if ports.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let ports: Vec<_> = (ports.into_iter())
            .map(|(text, address)| match address {
                Some(address) => {
                    let name = rust_i18n::t!("containers.open_port", port = address.port).into_owned();
                    link(named("container-port", &text), name, text)
                        .on_press(cx, move |this, _, cx| this.open_port(address.clone(), cx))
                        .into_any_element()
                }
                None => div()
                    .id(named("container-port", &text))
                    .aria_static_text(text.clone())
                    .child(text)
                    .into_any_element(),
            })
            .collect();
        let ports = div().flex_1().min_w_0().flex().flex_col().items_start().gap(px(4.)).children(ports);
        Some(fact_row("containers.fact.ports", &theme).child(ports).into_any_element())
    }

    /// 改副本数：减一个、现在几个、加一个。
    fn render_replicas(&self, id: &str, wanted: u32, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let step = |key: &str, icon, replicas: Option<u32>, cx: &mut Context<Self>| {
            let id = id.to_owned();
            icon_button(named("container-replicas", key), icon, tr(&format!("containers.{key}")))
                .disabled(replicas.is_none())
                .when_some(replicas, |button, replicas| {
                    button.on_press(cx, move |this, window, cx| this.scale(&id, replicas, window, cx))
                })
        };
        let count = wanted.to_string();
        fact_row("containers.fact.replicas", &theme)
            .items_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(step("fewer", MINUS_ICON, wanted.checked_sub(1), cx))
                    .child(div().id("container-wanted").aria_static_text(count.clone()).child(count))
                    .child(step("more", PLUS_ICON, wanted.checked_add(1), cx)),
            )
            .into_any_element()
    }

    /// 环境变量：值里常有密码，平时遮住。
    fn render_env(&self, env: &[String], cx: &mut Context<Self>) -> Option<AnyElement> {
        if env.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let show = self.show_values;
        let toggle_label = tr(if show { "containers.hide_values" } else { "containers.show_values" });
        let toggle = icon_button("container-env-values", EYE_ICON, toggle_label).toggled(Some(show)).on_press(
            cx,
            |this, _, cx| {
                this.show_values = !this.show_values;
                cx.notify();
            },
        );
        let rows = env.iter().map(|entry| {
            let (name, value) = entry.split_once('=').unwrap_or((entry, ""));
            let value = if show { value } else { "••••••" };
            let text = format!("{name} = {value}");
            div()
                .id(named("container-env", name))
                .aria_static_text(text)
                .child(div().text_color(theme.subtle_foreground).child(name.to_owned()))
                .child(div().text_color(theme.muted_foreground).text_size(FontSize::Small).child(value.to_owned()))
        });
        let head = div().flex().items_center().gap(px(4.)).child(label("containers.fact.env", &theme)).child(toggle);
        let list = div().flex().flex_col().gap(px(6.)).children(rows.collect::<Vec<_>>());
        Some(div().flex().flex_col().gap(px(4.)).child(head).child(list).into_any_element())
    }

    /// 没办成的事，横在列表上面，由用户关掉。
    fn render_failure(&self, text: String, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme();
        div()
            .flex_none()
            .mx(px(16.))
            .mb(px(10.))
            .px(px(12.))
            .py(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(6.))
            .bg(theme.destructive.opacity(0.12))
            .child(div().id("containers-failure").aria_static_text(text.clone()).flex_1().min_w_0().child(text))
            .child(icon_button("containers-failure-close", CLOSE_ICON, tr("containers.dismiss")).on_press(
                cx,
                |this, _, cx| {
                    this.failure = None;
                    this.dismiss_own_trouble(cx);
                    cx.notify();
                },
            ))
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if is_dismiss_key(&event.keystroke) {
            cx.stop_propagation();
            if self.selected.is_some() {
                self.select(None, cx)
            } else {
                cx.emit(ContainersEvent::Close)
            }
            return;
        }
        match event.keystroke.key.as_str() {
            "down" => self.move_selection(true, cx),
            "up" => self.move_selection(false, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// 详情里在浏览器里打开的链接，放不下时截断；`name` 报给辅助工具，也是悬停时的提示。
fn link(id: ElementId, name: String, text: String) -> Button {
    Button::new(id, name.clone())
        .variant(ButtonVariant::Link)
        .with_size(ButtonSize::Sm)
        .icon(GLOBE_ICON)
        .icon_size(12.)
        .max_w_full()
        .gap(px(5.))
        .justify_start()
        .cursor_pointer()
        .tooltip(tooltip(name, None))
        .child(div().min_w_0().truncate().child(text))
}

/// 详情里一条的名目。
fn label(key: &str, theme: &Theme) -> gpui::Div {
    div().text_size(FontSize::Small).text_color(theme.muted_foreground).child(tr(key))
}

/// 详情里的一条：名目在左，右边是调用方接着写的内容。
fn fact_row(key: &str, theme: &Theme) -> gpui::Div {
    div().flex().gap(px(12.)).child(label(key, theme).flex_none().w(scaled(76.)).pt(px(1.)))
}

/// 详情里只有字的一条，长的折行。
fn fact(key: &'static str, value: String, theme: &Theme) -> AnyElement {
    let lines: Vec<_> = value.lines().map(|line| div().child(line.to_owned())).collect();
    fact_row(key, theme)
        .id(key)
        .aria_static_text(format!("{}: {value}", tr(key)))
        .child(div().flex_1().min_w_0().flex().flex_col().gap(px(2.)).children(lines))
        .into_any_element()
}

/// 栏里的字长到多半放不下时悬停看全。
fn full_text(text: &str) -> Option<SharedString> {
    (text.chars().count() > 18).then(|| text.to_owned().into())
}

impl Render for ContainersPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.focus_menu(window, cx);
        // 折成基准字号下的宽度，和各处写的点数比；头一帧还没量过，按宽的画。
        let measured = self.width.get() / font_size::scale(cx);
        let page = if measured > 0. { measured } else { f32::MAX };
        let (narrow, compact) = (page < NARROW, page < COMPACT);
        let selected = self.selected.clone().filter(|id| self.item(id).is_some());
        let nav_width = if narrow { NARROW_NAV_WIDTH } else { NAV_WIDTH };
        let detail_width = if selected.is_some() { DETAIL_WIDTH } else { 0. };

        let failure = self.failure.clone().or_else(|| self.own_trouble(cx));
        let failure = failure.map(|text| self.render_failure(text, cx));
        // 一个引擎都没有时，知道了自带的能不能用才说得清接下来做什么。
        let looking = self.engines.is_none() || (self.engine().is_none() && self.own.read(cx).is_looking());
        let own = if looking { None } else { self.render_own(cx) };
        let header = self.render_header(page, own.is_none(), window, cx).into_any_element();
        let body = if let Some(own) = own {
            own
        } else if looking {
            panel_message(tr("containers.looking"), cx).size_full().into_any_element()
        } else if self.engine().is_none() {
            self.render_no_engine(cx)
        } else {
            let detail =
                selected.as_deref().and_then(|id| self.item(id)).map(|item| self.render_detail(item, compact, cx));
            let list = (detail.is_none() || !compact).then(|| {
                let list = self.render_list(page - nav_width - detail_width, cx);
                div().flex_1().min_w_0().h_full().child(list)
            });
            let nav = self.render_nav(narrow, cx);
            div().size_full().flex().child(nav).children(list).children(detail).into_any_element()
        };
        let border = cx.theme().border;
        let width = self.width.clone();
        let view = cx.entity().downgrade();
        div()
            .id("containers")
            .role(Role::Group)
            .aria_label(tr("containers.title"))
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::pick_engine))
            .on_action(cx.listener(Self::introduce_own))
            .on_action(cx.listener(Self::enable_kubernetes))
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .text_size(FontSize::Body)
            .text_color(cx.theme().foreground)
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let measured = f32::from(bounds.size.width);
                        if (width.replace(measured) - measured).abs() > 0.5 {
                            // 画的时候发的通知不会再要一帧，等这一帧画完再通知。
                            cx.defer(move |cx| {
                                view.update(cx, |_, cx| cx.notify()).ok();
                            });
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .child(header)
            .children(failure)
            .child(div().flex_1().min_h_0().border_t_1().border_color(border).child(body))
    }
}
