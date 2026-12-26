//! 新建模拟器的对话框：平台由打开它的加号定，挑系统和机型、起名字，建好了由窗口打开它的画面。先列已经在那台电脑上的
//! 系统，再在后台补上还能下载的；挑了没下载的，先下载再建。下载在模拟器进程里跑，关掉对话框也接着下。

use std::time::Duration;

use gpui::{
    Action, AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, Render, Role, ScrollHandle, SharedString, Stateful, Subscription, Task, Window, div, prelude::*, px,
    relative,
};
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::simulator::{
    SimulatorDownload, SimulatorDownloadStep, SimulatorId, SimulatorPlatform, SimulatorSystem,
};

use crate::{
    dictation::format_size,
    host_client::hosts::{self, HostId},
    i18n::tr,
    ui::{
        a11y::{Press as _, StaticText as _, heading},
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{Dialog, backdrop, is_dismiss_key},
        font_size::{FontSize, scaled},
        icons::CLOSE_ICON,
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuAnchors, MenuHost, MenuItem, MenuTrigger as _},
        select::SelectTrigger,
        theme::ActiveTheme as _,
    },
};

/// 列系统最多等这么久：还能下载的要上网查。
const LIST_TIMEOUT: Duration = Duration::from_secs(90);
/// 新建最多等这么久。
const CREATE_TIMEOUT: Duration = Duration::from_secs(120);
/// 问下载进度最多等这么久。
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// 下载时每隔这么久问一次进度。
const DOWNLOAD_POLL: Duration = Duration::from_secs(1);
/// 下拉框和输入框的高度。
const FIELD_HEIGHT: f32 = 32.;

pub(in crate::window) enum CreateEvent {
    /// 建好了，要打开它的画面。
    Created { id: SimulatorId, name: String },
    /// 关掉对话框。
    Dismissed,
}

/// 系统菜单的一项，`id` 是 `SimulatorSystem::id`。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
struct PickSystem {
    id: String,
}

/// 机型菜单的一项，`id` 是 `SimulatorModel::id`。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
struct PickModel {
    id: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Combo {
    System,
    Model,
}

impl Combo {
    fn id(self) -> &'static str {
        match self {
            Self::System => "new-simulator-system",
            Self::Model => "new-simulator-model",
        }
    }
}

/// 还能下载的系统查得怎么样了。
#[derive(PartialEq)]
enum Search {
    Running,
    Done,
    Failed(String),
}

/// 对话框在做什么。
#[derive(PartialEq)]
enum Stage {
    Editing,
    Downloading {
        percent: Option<u8>,
    },
    /// 等用户看许可协议。
    License {
        text: SharedString,
    },
    Creating,
}

pub(in crate::window) struct CreateSimulator {
    host: HostId,
    platform: SimulatorPlatform,
    /// 那台电脑上这个平台已有的模拟器的名字，自动起名时避开。
    taken: Vec<String>,
    /// 能挑的系统，已经下载的在前；还没列出来时为空。
    systems: Option<Vec<SimulatorSystem>>,
    search: Search,
    /// 挑着的系统和机型的 id。
    system: Option<String>,
    model: Option<String>,
    name: Entity<InputState>,
    /// 自动填的名字；用户改过名字以后换机型不再动它。
    auto_name: String,
    stage: Stage,
    /// 正在跟着看的下载；换掉、拿掉它就不再跟，下载照样继续。
    follow: Option<Task<()>>,
    /// 用户在这个对话框里同意过的许可协议的全文。
    agreed: String,
    /// 上次没做成的原因。
    error: Option<String>,
    menu: Option<Menu>,
    menu_for: Option<Combo>,
    anchors: MenuAnchors,
    license_scroll: ScrollHandle,
    focus: FocusHandle,
    _events: Subscription,
}

impl EventEmitter<CreateEvent> for CreateSimulator {}

impl Focusable for CreateSimulator {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.stage {
            Stage::Editing => self.name.focus_handle(cx),
            _ => self.focus.clone(),
        }
    }
}

impl MenuHost for CreateSimulator {
    fn menu_slot(&mut self) -> &mut Option<Menu> {
        &mut self.menu
    }

    fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }

    fn menu_label(&self) -> SharedString {
        self.title().into()
    }
}

impl CreateSimulator {
    pub(in crate::window) fn new(
        host: HostId,
        platform: SimulatorPlatform,
        taken: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(String::new(), cx).with_label(|| tr("simulators.create.name")));
        let events = cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Next => this.submit(window, cx),
            InputEvent::Dismiss => this.dismiss(cx),
            InputEvent::Changed(_) | InputEvent::Previous => cx.notify(),
        });
        let this = Self {
            host,
            platform,
            taken,
            systems: None,
            search: Search::Running,
            system: None,
            model: None,
            name,
            auto_name: String::new(),
            stage: Stage::Editing,
            follow: None,
            agreed: String::new(),
            error: None,
            menu: None,
            menu_for: None,
            anchors: MenuAnchors::default(),
            license_scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            _events: events,
        };
        this.list_systems(window, cx);
        this
    }

    fn title(&self) -> String {
        rust_i18n::t!("simulators.create.title", platform = self.platform.system_name()).into_owned()
    }

    /// 在后台列已经下载的系统，列出来以后再列一次，带上还能下载的。
    fn list_systems(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (host, platform) = (self.host.clone(), self.platform);
        cx.spawn_in(window, async move |this, cx| {
            for downloadable in [false, true] {
                let host = host.clone();
                let listed = cx.background_spawn(async move { list(&host, platform, downloadable) }).await;
                let known = this.update_in(cx, |this, window, cx| this.listed(listed, downloadable, window, cx));
                // 连已经下载的都列不出来，多半是没装工具，不用再问。
                if !known.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// 换上列出来的系统，没挑过时挑第一个。返回列没列出来过。
    fn listed(
        &mut self,
        listed: Result<Vec<SimulatorSystem>, String>,
        downloadable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match listed {
            Ok(systems) => {
                self.systems = Some(systems);
                if downloadable {
                    self.search = Search::Done;
                }
                if self.picked_system().is_none() {
                    let first = self.systems.iter().flatten().next().map(|system| system.id.clone());
                    self.choose_system(first, window, cx);
                }
                if let Some(combo) = self.menu_for.filter(|_| self.menu.is_some()) {
                    let items = self.menu_items(combo);
                    self.replace_menu_items(items, cx);
                }
            }
            Err(reason) if self.systems.is_some() => self.search = Search::Failed(reason),
            Err(reason) => {
                self.search = Search::Done;
                self.error = Some(reason);
            }
        }
        cx.notify();
        self.systems.is_some()
    }

    fn picked_system(&self) -> Option<&SimulatorSystem> {
        let id = self.system.as_deref()?;
        self.systems.iter().flatten().find(|system| system.id == id)
    }

    /// 挑上系统 `id`：机型在它上面也有时不变，没有时挑第一个。还没下载的看看是不是正在下。
    fn choose_system(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.system = id;
        self.error = None;
        self.follow = None;
        let Some(system) = self.picked_system() else { return };
        let (id, downloaded) = (system.id.clone(), system.downloaded);
        let kept = system.models.iter().find(|model| Some(&model.id) == self.model.as_ref());
        let model = kept.or_else(|| system.models.first()).map(|model| model.id.clone());
        self.choose_model(model, cx);
        if !downloaded {
            self.follow_download(id, SimulatorDownloadStep::Check, window, cx);
        }
    }

    fn choose_model(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.model = id;
        let name = self.picked_system().and_then(|system| {
            let model = system.models.iter().find(|model| Some(&model.id) == self.model.as_ref())?;
            Some(free_name(&model.name, &self.taken))
        });
        if let Some(name) = name.filter(|_| self.name.read(cx).query() == self.auto_name) {
            self.auto_name.clone_from(&name);
            self.name.update(cx, |input, cx| input.set_query(name, cx));
        }
        cx.notify();
    }

    fn pick_system(&mut self, action: &PickSystem, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_system(Some(action.id.clone()), window, cx);
    }

    fn pick_model(&mut self, action: &PickModel, _: &mut Window, cx: &mut Context<Self>) {
        self.choose_model(Some(action.id.clone()), cx);
    }

    /// 照填的新建；系统还没下载时先下载。
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stage != Stage::Editing || !self.ready(cx) {
            return;
        }
        let Some(system) = self.picked_system() else { return };
        let (id, downloaded) = (system.id.clone(), system.downloaded);
        self.error = None;
        if downloaded {
            self.create(window, cx);
        } else {
            self.enter(Stage::Downloading { percent: None }, window, cx);
            self.follow_download(id, SimulatorDownloadStep::Start { agreed: self.agreed.clone() }, window, cx);
        }
    }

    /// 系统、机型和名字都有了。
    fn ready(&self, cx: &App) -> bool {
        self.picked_system().is_some() && self.model.is_some() && !self.name.read(cx).query().trim().is_empty()
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(system), Some(model)) = (self.system.clone(), self.model.clone()) else { return };
        let name = self.name.read(cx).query().trim().to_owned();
        self.enter(Stage::Creating, window, cx);
        let (host, platform) = (self.host.clone(), self.platform);
        let job = cx.background_spawn({
            let name = name.clone();
            async move {
                let make = |req| ClientMsg::CreateSimulator { req, platform, name, system, model };
                match hosts::link_of(&host).request(make, CREATE_TIMEOUT) {
                    Ok(HostMsg::SimulatorCreated { simulator, .. }) => Ok(simulator),
                    Ok(other) => Err(format!("unexpected answer: {other:?}")),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let created = job.await;
            this.update_in(cx, |this, window, cx| match created {
                Ok(id) => cx.emit(CreateEvent::Created { id, name }),
                Err(reason) => this.fail(reason, window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// 对系统 `id` 的下载做 `step`，之后一直跟到它有了结果。
    fn follow_download(
        &mut self,
        id: String,
        mut step: SimulatorDownloadStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (host, platform) = (self.host.clone(), self.platform);
        let executor = cx.background_executor().clone();
        self.follow = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let (host, system) = (host.clone(), id.clone());
                let state = cx.background_spawn(async move { download(&host, platform, system, step) }).await;
                let running = this.update_in(cx, |this, window, cx| this.downloaded(state, window, cx));
                if !running.unwrap_or(false) {
                    return;
                }
                step = SimulatorDownloadStep::Check;
                executor.timer(DOWNLOAD_POLL).await;
            }
        }));
    }

    /// 照下载的状态换对话框的样子，下完了接着新建。返回还在不在下。
    fn downloaded(
        &mut self,
        state: Result<SimulatorDownload, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match state {
            Ok(SimulatorDownload::Running { percent }) => {
                self.enter(Stage::Downloading { percent }, window, cx);
                return true;
            }
            // 刚挑上这个系统时看到的上回的结果。
            _ if !matches!(self.stage, Stage::Downloading { .. }) => {}
            Ok(SimulatorDownload::Done) => {
                let id = self.system.clone();
                for system in self.systems.iter_mut().flatten().filter(|system| Some(&system.id) == id.as_ref()) {
                    system.downloaded = true;
                }
                // 挑上时就在下载的，名字可能还空着。
                if self.ready(cx) {
                    self.create(window, cx);
                } else {
                    self.enter(Stage::Editing, window, cx);
                }
            }
            Ok(SimulatorDownload::Idle) => self.enter(Stage::Editing, window, cx),
            Ok(SimulatorDownload::License { text }) => {
                self.license_scroll = ScrollHandle::new();
                self.enter(Stage::License { text: text.into() }, window, cx);
            }
            Ok(SimulatorDownload::NoRoom { needed, free }) => {
                let (needed, free) = (format_size(needed), format_size(free));
                let reason = rust_i18n::t!("simulators.create.no_room", needed = needed, free = free);
                self.fail(reason.into_owned(), window, cx);
            }
            Ok(SimulatorDownload::Failed { reason }) => {
                self.fail(rust_i18n::t!("simulators.create.download_failed", reason = reason).into(), window, cx);
            }
            Err(reason) => self.fail(reason, window, cx),
        }
        false
    }

    /// 用户看过许可协议，同意了。
    fn agree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Stage::License { text }, Some(id)) = (&self.stage, self.system.clone()) else { return };
        self.agreed.push_str(text);
        let step = SimulatorDownloadStep::Start { agreed: self.agreed.clone() };
        self.enter(Stage::Downloading { percent: None }, window, cx);
        self.follow_download(id, step, window, cx);
    }

    /// 取消下载，回到表单。
    fn cancel_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(system) = self.system.clone() else { return };
        self.follow = None;
        self.enter(Stage::Editing, window, cx);
        let (host, platform) = (self.host.clone(), self.platform);
        cx.background_spawn(async move {
            if let Err(err) = download(&host, platform, system, SimulatorDownloadStep::Cancel) {
                tracing::warn!("cannot cancel the download of a simulator system: {err}");
            }
        })
        .detach();
    }

    fn fail(&mut self, reason: String, window: &mut Window, cx: &mut Context<Self>) {
        self.error = Some(reason);
        self.enter(Stage::Editing, window, cx);
    }

    /// 换到 `stage`，焦点在对话框里时跟着给它的栏。下载的进展不是用户按出来的，焦点可能在盖在上面的 ssh 询问里。
    fn enter(&mut self, stage: Stage, window: &mut Window, cx: &mut Context<Self>) {
        let moved = std::mem::discriminant(&self.stage) != std::mem::discriminant(&stage);
        self.stage = stage;
        if moved {
            self.menu = None;
            if self.focus.contains_focused(window, cx) {
                window.focus(&self.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }

    fn menu_items(&self, combo: Combo) -> Vec<Option<MenuItem>> {
        match combo {
            Combo::System => self.system_items(),
            Combo::Model => {
                let models = self.picked_system().map(|system| system.models.as_slice()).unwrap_or_default();
                let item = |model: &runode_types::simulator::SimulatorModel| {
                    let pick = Box::new(PickModel { id: model.id.clone() });
                    Some(MenuItem::checkbox(model.name.clone(), None, Some(&model.id) == self.model.as_ref(), pick))
                };
                models.iter().map(item).collect()
            }
        }
    }

    /// 系统菜单：已经下载的，再是还能下载的，各有一行小标题。
    fn system_items(&self) -> Vec<Option<MenuItem>> {
        let mut items = Vec::new();
        for (title, downloaded) in [("simulators.create.downloaded", true), ("simulators.create.downloadable", false)] {
            let group: Vec<_> = self.systems.iter().flatten().filter(|it| it.downloaded == downloaded).collect();
            let note = match &self.search {
                Search::Running if !downloaded => Some(MenuItem::label(tr("simulators.create.searching"), None, None)),
                Search::Failed(reason) if !downloaded => {
                    let failed = MenuItem::label(tr("simulators.create.search_failed"), None, None);
                    Some(failed.with_tooltip(reason.clone()))
                }
                _ => None,
            };
            if group.is_empty() && note.is_none() {
                continue;
            }
            if !items.is_empty() {
                items.push(None);
            }
            items.push(Some(MenuItem::label(tr(title), None, None)));
            items.extend(group.into_iter().map(|system| {
                let pick = Box::new(PickSystem { id: system.id.clone() });
                let picked = Some(&system.id) == self.system.as_ref();
                let size = system.size.map(|size| format_size(size).into());
                Some(MenuItem::checkbox(full_name(system), None, picked, pick).with_shortcut(size))
            }));
            items.extend(note.map(Some));
        }
        items
    }

    fn menu_open(&self, combo: Combo) -> bool {
        self.menu.is_some() && self.menu_for == Some(combo)
    }

    /// 在框 `combo` 下面弹出它的菜单。
    fn open_menu(&mut self, combo: Combo, from_keyboard: bool, cx: &mut Context<Self>) {
        if self.stage != Stage::Editing {
            return;
        }
        self.menu_for = Some(combo);
        let items = self.menu_items(combo);
        // 从最后一项往后找会绕回来，选中第一个能选的。
        let last = items.len().saturating_sub(1);
        self.open_dropdown(items, self.focus_handle(cx), from_keyboard.then_some(last), cx);
    }

    /// 正在新建。
    pub(in crate::window) fn creating(&self) -> bool {
        self.stage == Stage::Creating
    }

    /// 关掉对话框。正在新建时关不掉：停不下来，建好了还要打开它。
    fn dismiss(&self, cx: &mut Context<Self>) {
        if !self.creating() {
            cx.emit(CreateEvent::Dismissed);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if is_dismiss_key(&event.keystroke) {
            cx.stop_propagation();
            self.dismiss(cx);
        } else if event.keystroke.key == "enter" && event.keystroke.modifiers.secondary(cx) {
            cx.stop_propagation();
            self.submit(window, cx);
        }
    }

    /// 点了弹出菜单的框，框里是挑着的值。
    fn select(
        &self,
        combo: Combo,
        label: &str,
        value: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> SelectTrigger {
        // 菜单从框下面往下展开，最高到窗口底边。
        let bottom = f32::from(self.anchors.below(combo.id(), window).y);
        let menu = self.menu_open(combo).then(|| self.render_dropdown_menu_rightward(bottom, window, cx)).flatten();
        let theme = cx.theme();
        let hover_bg = theme.mix(0.06);
        let open = self.menu_open(combo);
        SelectTrigger::new(combo.id(), tr(label), value)
            .aria_expanded(open)
            .relative()
            .h(scaled(FIELD_HEIGHT))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(theme.background)
            .border_1()
            .border_color(theme.input)
            .when(open, |select| select.bg(theme.mix(0.08)))
            .hover(move |select| select.bg(hover_bg))
            .child(self.anchors.track(combo.id()))
            .opens_menu(cx, move |this| this.menu_open(combo), move |this, a11y, _, cx| this.open_menu(combo, a11y, cx))
            .children(menu)
    }

    fn render_form(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let subtle = cx.theme().subtle_foreground;
        let field = |label: &str, field: AnyElement| {
            div().flex().flex_col().gap(px(6.)).child(div().text_color(subtle).child(tr(label))).child(field)
        };
        let system = match (self.picked_system(), &self.systems) {
            (Some(system), _) => full_name(system),
            (None, None) if self.error.is_none() => tr("simulators.create.listing"),
            (None, _) if self.search == Search::Running => tr("simulators.create.searching"),
            (None, _) => tr("simulators.create.no_systems"),
        };
        let model = self.picked_system().and_then(|system| {
            Some(system.models.iter().find(|model| Some(&model.id) == self.model.as_ref())?.name.clone())
        });
        let input = Input::new(&self.name).h(scaled(FIELD_HEIGHT)).px(px(10.)).rounded(px(8.));
        let system = self.select(Combo::System, "simulators.create.system", system, window, cx).into_any_element();
        let model = self
            .select(Combo::Model, "simulators.create.model", model.unwrap_or_default(), window, cx)
            .into_any_element();
        // 挑了没下载的系统，先说清要下多少。
        let note = self.picked_system().filter(|system| !system.downloaded).map(|system| match system.size {
            Some(size) => rust_i18n::t!("simulators.create.will_download_size", size = format_size(size)).into_owned(),
            None => tr("simulators.create.will_download"),
        });
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(field("simulators.create.system", system))
            .child(field("simulators.create.model", model))
            .child(field("simulators.create.name", input.into_any_element()))
            .children(note.map(|note| {
                div()
                    .id("new-simulator-note")
                    .aria_static_text(note.clone())
                    .text_size(FontSize::Small)
                    .text_color(subtle)
                    .child(note)
            }))
    }

    fn render_download(&self, percent: Option<u8>, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (subtle, track, bar) = (theme.subtle_foreground, theme.mix(0.12), theme.primary);
        let name = self.picked_system().map(full_name).unwrap_or_default();
        let label = rust_i18n::t!("simulators.create.downloading", system = name).into_owned();
        let value = percent.map_or_else(|| tr("simulators.create.preparing"), |percent| format!("{percent}%"));
        let used = f32::from(percent.unwrap_or(0)) / 100.;
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .id("new-simulator-progress")
                    .role(Role::ProgressIndicator)
                    .aria_label(label.clone())
                    .aria_value(value.clone())
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(1.)
                    .aria_numeric_value(f64::from(used))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap(px(12.))
                            .child(div().min_w_0().truncate().child(label))
                            .child(div().flex_none().text_color(subtle).child(value)),
                    )
                    .child(
                        div()
                            .h(px(4.))
                            .rounded_full()
                            .bg(track)
                            .child(div().h_full().w(relative(used)).rounded_full().bg(bar)),
                    ),
            )
            .child(
                div()
                    .id("new-simulator-download-note")
                    .aria_static_text(tr("simulators.create.keeps_going"))
                    .text_size(FontSize::Small)
                    .text_color(subtle)
                    .child(tr("simulators.create.keeps_going")),
            )
    }

    fn render_license(&self, text: SharedString, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .id("new-simulator-license-hint")
                    .aria_static_text(tr("simulators.create.license"))
                    .child(tr("simulators.create.license")),
            )
            .child(
                div()
                    .id("new-simulator-license")
                    .aria_static_text(text.clone())
                    .min_h_0()
                    .max_h(scaled(320.))
                    .overflow_y_scroll()
                    .track_scroll(&self.license_scroll)
                    .p(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.input)
                    .bg(theme.background)
                    .text_size(FontSize::Small)
                    .child(text),
            )
    }

    /// 右下角的按钮。
    fn render_footer(&self, cx: &mut Context<Self>) -> Div {
        let button = |id: &'static str, label: String, variant: ButtonVariant| {
            Button::new(id, label).variant(variant).h(scaled(32.)).px(px(14.)).rounded(px(8.)).cursor_pointer()
        };
        let cancel = |label: &str| button("new-simulator-cancel", tr(label), ButtonVariant::Outline);
        let row = div().flex().justify_end().gap(px(8.));
        match &self.stage {
            Stage::Downloading { .. } => row.child(
                cancel("simulators.create.cancel_download")
                    .on_press(cx, |this, window, cx| this.cancel_download(window, cx)),
            ),
            Stage::License { .. } => row
                .child(
                    cancel("simulators.create.decline")
                        .on_press(cx, |this, window, cx| this.enter(Stage::Editing, window, cx)),
                )
                .child(
                    button("new-simulator-agree", tr("simulators.create.agree"), ButtonVariant::Default)
                        .on_press(cx, |this, window, cx| this.agree(window, cx)),
                ),
            Stage::Editing | Stage::Creating => {
                let creating = self.creating();
                let label = if creating {
                    "simulators.create.creating"
                } else if self.picked_system().is_some_and(|system| !system.downloaded) {
                    "simulators.create.download_and_create"
                } else {
                    "simulators.create.create"
                };
                let enabled = !creating && self.ready(cx);
                row.child(
                    cancel("simulators.create.cancel")
                        .disabled(creating)
                        .when(!creating, |button| button.on_press(cx, |this, _, cx| this.dismiss(cx))),
                )
                .child(
                    button("new-simulator-create", tr(label), ButtonVariant::Default)
                        .disabled(!enabled)
                        .when(enabled, |button| button.on_press(cx, |this, window, cx| this.submit(window, cx))),
                )
            }
        }
    }
}

impl Render for CreateSimulator {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.focus_menu(window, cx);
        let title = self.title();
        let creating = self.creating();
        let close = Button::new("new-simulator-close", tr("simulators.create.close"))
            .icon(CLOSE_ICON)
            .icon_size(16.)
            .with_size(ButtonSize::Icon)
            .rounded(px(6.))
            .cursor_pointer()
            .disabled(creating)
            .when(!creating, |button| button.on_press(cx, |this, _, cx| this.dismiss(cx)));
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                heading("new-simulator-title", 1, title.clone())
                    .text_size(FontSize::Heading)
                    .font_weight(FontWeight::BOLD),
            )
            .child(close);
        let destructive = cx.theme().destructive;
        let error: Option<Stateful<Div>> = self.error.clone().filter(|_| self.stage == Stage::Editing).map(|error| {
            div().id("new-simulator-error").aria_static_text(error.clone()).text_color(destructive).child(error)
        });
        let body = match &self.stage {
            // 窗口矮时在里面滚，按钮一直露着。
            Stage::Editing | Stage::Creating => div()
                .id("new-simulator-form")
                .min_h_0()
                .overflow_y_scroll()
                .child(self.render_form(window, cx).children(error))
                .into_any_element(),
            Stage::Downloading { percent } => self.render_download(*percent, cx).into_any_element(),
            Stage::License { text } => self.render_license(text.clone(), cx).into_any_element(),
        };
        let panel = Dialog::new("new-simulator-dialog", title)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::pick_system))
            .on_action(cx.listener(Self::pick_model))
            .w(px(440.))
            .max_w_full()
            .max_h_full()
            .p(px(24.))
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(header)
            .child(body)
            .child(self.render_footer(cx));
        backdrop("new-simulator-backdrop")
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.dismiss(cx)))
            .child(panel)
    }
}

/// 问主机 `host` 上能挑的系统。会阻塞，在后台线程上调。
fn list(host: &HostId, platform: SimulatorPlatform, downloadable: bool) -> Result<Vec<SimulatorSystem>, String> {
    let make = |req| ClientMsg::ListSimulatorSystems { req, platform, downloadable };
    match hosts::link_of(host).request(make, LIST_TIMEOUT) {
        Ok(HostMsg::SimulatorSystems { systems, .. }) => Ok(systems),
        Ok(other) => Err(format!("unexpected answer: {other:?}")),
        Err(err) => Err(format!("{err:#}")),
    }
}

/// 对主机 `host` 上系统 `system` 的下载做 `step`，返回它现在的状态。会阻塞，在后台线程上调。
fn download(
    host: &HostId,
    platform: SimulatorPlatform,
    system: String,
    step: SimulatorDownloadStep,
) -> Result<SimulatorDownload, String> {
    let make = |req| ClientMsg::DownloadSimulatorSystem { req, platform, system, step };
    match hosts::link_of(host).request(make, DOWNLOAD_TIMEOUT) {
        Ok(HostMsg::SimulatorDownload { download, .. }) => Ok(download),
        Ok(other) => Err(format!("unexpected answer: {other:?}")),
        Err(err) => Err(format!("{err:#}")),
    }
}

/// 系统的名字，分几种的写上是哪一种；鸿蒙的设备类型翻译过来。
fn full_name(system: &SimulatorSystem) -> String {
    let detail = match system.detail.as_str() {
        "" => return system.name.clone(),
        "phone" => tr("simulators.create.phone"),
        "foldable" => tr("simulators.create.foldable"),
        "widefold" => tr("simulators.create.widefold"),
        "triplefold" => tr("simulators.create.triplefold"),
        "tablet" => tr("simulators.create.tablet"),
        other => other.to_owned(),
    };
    format!("{} · {detail}", system.name)
}

/// `name`，已经有了时后面加序号。
fn free_name(name: &str, taken: &[String]) -> String {
    let free = |name: &String| !taken.contains(name);
    std::iter::once(name.to_owned())
        .chain((2..).map(|number| format!("{name} {number}")))
        .find(free)
        .expect("an endless range has a free name")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_a_name_that_is_taken() {
        let taken = ["iPhone 18 Pro".to_owned(), "iPhone 18 Pro 2".to_owned()];
        assert_eq!(free_name("iPhone 18 Pro", &taken), "iPhone 18 Pro 3");
        assert_eq!(free_name("iPhone Air", &taken), "iPhone Air");
    }
}
