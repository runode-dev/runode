//! 标题栏右上角的模拟器按钮：当前 workspace 所在的主机（本机或 SSH 主机）装了 Xcode、Android SDK 或 DevEco 时才有。弹出
//! 的菜单列出那台机器上的手机模拟器，开着的在最上面一组、行尾有关机按钮，别的按平台分组、行尾有删除按钮，点一台就开
//! 机、把它的画面吸附到右侧面板上（`screen_viewer`）。平台标题旁的加号打开新建的对话框（`create`）。菜单每次打开时重列
//! 一次，列好之前先给上回的。有模拟器开着时按钮上带个绿点（`set_running`）；别的程序打开的也列出来，灰着，点不了。
//! 命令行的 `runode simulator show` 也从这里打开画面。

mod create;

use std::{collections::HashMap, time::Duration};

use create::{CreateEvent, CreateSimulator};
use gpui::{
    Action, App, Context, Entity, Focusable as _, Global, PromptButton, PromptLevel, Subscription, Window, prelude::*,
    px,
};
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::simulator::{Simulator, SimulatorAction, SimulatorId, SimulatorPlatform, SimulatorState};

use super::{
    Dropdown, TITLEBAR_HEIGHT, ToggleSimulators, WindowView,
    project::{TOGGLE_HEIGHT, TOGGLE_WIDTH, running_dot},
};
use crate::{
    host_client::{
        hosts::{self, HostId},
        remote_screen::{self, Target},
    },
    i18n::tr,
    screen_viewer::SUPPORTED,
    ui::{
        button::Toggle,
        icons::{PHONE_ICON, PLUS_ICON, POWER_ICON, TRASH_ICON},
        menu::{MenuButton, MenuHost as _, MenuItem, MenuTrigger as _},
        tooltip::tooltip,
    },
};

/// 列模拟器最多等这么久：管模拟器的进程没在跑时要先拉起来。
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// 删一台最多等这么久。
const DELETE_TIMEOUT: Duration = Duration::from_secs(90);

/// 各主机上的模拟器，整个 app 一份。
#[derive(Default)]
struct Simulators(HashMap<HostId, HostSimulators>);

impl Global for Simulators {}

#[derive(Default)]
struct HostSimulators {
    /// 装了工具的平台。
    platforms: Vec<SimulatorPlatform>,
    /// 上回列出的，列不出时是原因；还没列过时为空。
    listed: Option<Result<Vec<Simulator>, String>>,
    /// 有开着的，正在开机、关机的也算。
    running: bool,
}

/// 模拟器菜单里点了一台：打开它的画面，关着的先开机。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub(super) struct OpenSimulator {
    host: HostId,
    id: SimulatorId,
    name: String,
}

/// 模拟器菜单里开着的那台行尾的关机按钮。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub(super) struct ShutDownSimulator {
    host: HostId,
    id: SimulatorId,
    name: String,
}

/// 模拟器菜单里关着的那台行尾的删除按钮。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub(super) struct DeleteSimulator {
    host: HostId,
    id: SimulatorId,
    name: String,
    system: String,
}

/// 模拟器菜单里平台标题旁的加号：打开新建的对话框。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub(super) struct NewSimulator {
    host: HostId,
    platform: SimulatorPlatform,
}

/// 开着的新建对话框。
pub(super) struct NewSimulatorDialog {
    pub(super) view: Entity<CreateSimulator>,
    _events: Subscription,
}

/// 这台机器解得了画面、`host` 上的模拟器又连得过去：配对的电脑不行。
fn viewable(host: &HostId) -> bool {
    SUPPORTED && !matches!(host, HostId::Paired(_))
}

/// 在后台查主机 `host` 上装了哪些平台的工具，变了就重画标题栏。
pub(crate) fn find_simulator_tools(host: HostId, cx: &mut App) {
    if !viewable(&host) {
        return;
    }
    let job = cx.background_spawn({
        let host = host.clone();
        async move {
            // 本机只是看几个文件在不在，不为它在启动时拉起模拟器进程。
            if host.is_local() {
                if let Some(path) = crate::process_env::user_path(None) {
                    runode_simulator::set_path(path);
                }
                return Ok(runode_simulator::platforms());
            }
            ask(&host, true).map(|(platforms, _)| platforms)
        }
    });
    cx.spawn(async move |cx| match job.await {
        Ok(platforms) => cx.update(|cx| {
            let known = cx.default_global::<Simulators>().0.entry(host).or_default();
            if known.platforms != platforms {
                known.platforms = platforms;
                cx.refresh_windows();
            }
        }),
        Err(err) => tracing::info!("cannot tell which simulators {host:?} has: {err}"),
    })
    .detach();
}

/// 主机 `host` 上装了哪个平台的工具。
pub(super) fn equipped(host: &HostId, cx: &App) -> bool {
    cx.try_global::<Simulators>().and_then(|known| known.0.get(host)).is_some_and(|known| !known.platforms.is_empty())
}

/// 记下各主机上有没有模拟器开着，变了就重画标题栏。
pub(super) fn set_running<'a>(running: impl IntoIterator<Item = (&'a HostId, bool)>, cx: &mut App) {
    let simulators = cx.default_global::<Simulators>();
    let mut changed = false;
    for (host, running) in running {
        if let Some(known) = simulators.0.get_mut(host) {
            changed |= std::mem::replace(&mut known.running, running) != running;
        }
    }
    if changed {
        cx.refresh_windows();
    }
}

/// 问主机 `host` 装了哪些平台的工具、有哪些模拟器（`platforms_only` 时不列）。会阻塞，在后台线程上调。
fn ask(host: &HostId, platforms_only: bool) -> Result<(Vec<SimulatorPlatform>, Vec<Simulator>), String> {
    let make = |req| ClientMsg::ListSimulators { req, platforms_only };
    match hosts::link_of(host).request(make, LIST_TIMEOUT) {
        Ok(HostMsg::Simulators { platforms, simulators, .. }) => Ok((platforms, simulators)),
        Ok(other) => Err(format!("unexpected answer: {other:?}")),
        Err(err) => Err(format!("{err:#}")),
    }
}

/// 命令行请 app 打开主机 `host` 上模拟器 `id` 的画面：开在最前面的窗口里，窗口不到前台，焦点留在原处。打不开时带
/// 原因。
pub(super) fn show_simulator(host: &HostId, id: SimulatorId, name: String, cx: &mut App) -> Result<(), String> {
    if !viewable(host) {
        return Err("the app cannot show simulators here".into());
    }
    let front = super::front_window(cx).ok_or("there is no Runode window to show it in")?;
    let target = Target::Simulator { host: host.clone(), id, name };
    front
        .update(cx, |view, window, cx| {
            let focused = window.focused(cx);
            view.show_screen_viewer(target, false, window, cx);
            if let Some(focused) = focused {
                window.focus(&focused, cx);
            }
        })
        .map_err(|err| format!("{err:#}"))
}

/// 菜单的各项。
fn items(host: &HostId, known: &HostSimulators) -> Vec<Option<MenuItem>> {
    let simulators = match &known.listed {
        Some(Ok(simulators)) => simulators,
        Some(Err(reason)) => {
            let failed = MenuItem::label(tr("simulators.list_failed"), None, None);
            return vec![Some(failed.with_description(reason.clone()).with_tooltip(reason.clone()))];
        }
        None => return vec![Some(MenuItem::label(tr("simulators.listing"), None, None))],
    };
    let mut items = Vec::new();
    for Group { platform, simulators, unused, empty } in groups(&known.platforms, simulators) {
        if !items.is_empty() {
            items.push(None);
        }
        let title = platform.map_or_else(|| tr("simulators.booted"), |platform| platform.system_name().into());
        let mut title = MenuItem::label(title, None, None);
        if empty {
            title = title.with_description(tr("simulators.empty"));
        }
        if let Some(platform) = platform {
            let button = MenuButton {
                icon: PLUS_ICON,
                tooltip: rust_i18n::t!("simulators.create.title", platform = platform.system_name()).into(),
                secondary_key: None,
            };
            title = title.with_button(button, Box::new(NewSimulator { host: host.clone(), platform }));
        }
        items.push(Some(title));
        let rows = |group: Vec<&Simulator>| group.into_iter().map(|simulator| Some(item(host, simulator))).collect();
        let listed: Vec<_> = rows(simulators);
        items.extend(listed);
        if !unused.is_empty() {
            items.push(Some(MenuItem::submenu(tr("simulators.unused"), rows(unused))));
        }
    }
    items
}

/// 菜单里的一组。
#[derive(Debug, PartialEq)]
struct Group<'a> {
    /// 开着的那一组不分平台，为空。
    platform: Option<SimulatorPlatform>,
    simulators: Vec<&'a Simulator>,
    /// 收进子菜单的，`Simulator::unused` 的那些。
    unused: Vec<&'a Simulator>,
    /// 这个平台一台也没有，开着的也没有。
    empty: bool,
}

/// 菜单分成的几组。开着的不分平台放在最上面一组，免得被别的平台挤到菜单底下看不见；关着的每个平台一组，没有时也留着
/// 标题，新建的加号在它旁边。
fn groups<'a>(platforms: &[SimulatorPlatform], simulators: &'a [Simulator]) -> Vec<Group<'a>> {
    let (running, off): (Vec<_>, Vec<_>) =
        simulators.iter().partition(|simulator| simulator.state != SimulatorState::Shutdown);
    let by_platform = platforms.iter().map(|&platform| {
        let off = off.iter().copied().filter(|simulator| simulator.id.platform == platform);
        let (unused, off) = off.partition(|simulator| simulator.unused);
        let empty = simulators.iter().all(|simulator| simulator.id.platform != platform);
        Group { platform: Some(platform), simulators: off, unused, empty }
    });
    let running_group = (!running.is_empty()).then(|| Group {
        platform: None,
        simulators: running.clone(),
        unused: Vec::new(),
        empty: false,
    });
    running_group.into_iter().chain(by_platform).collect()
}

fn item(host: &HostId, simulator: &Simulator) -> MenuItem {
    let Simulator { id, name, system, state, unused: _, out_of_reach } = simulator.clone();
    let detail = Some(system.clone().into());
    if out_of_reach {
        let reason = match id.platform {
            SimulatorPlatform::Ios => tr("simulators.phones_only"),
            _ => tr("simulators.out_of_reach"),
        };
        return MenuItem::label(name, detail, None).with_description(reason.clone()).with_tooltip(reason);
    }
    let open = OpenSimulator { host: host.clone(), id: id.clone(), name: name.clone() };
    let item = MenuItem::label(name.clone(), detail, Some(Box::new(open))).with_tooltip(name.clone());
    let item = match state {
        SimulatorState::Shutdown => {
            let button = MenuButton {
                icon: TRASH_ICON,
                tooltip: rust_i18n::t!("simulators.delete", key = crate::keybinds::secondary_text("backspace")).into(),
                secondary_key: Some("backspace"),
            };
            return item.with_button(button, Box::new(DeleteSimulator { host: host.clone(), id, name, system }));
        }
        SimulatorState::Booting => item.with_description(tr("simulators.booting")),
        SimulatorState::Booted => item,
    };
    let button = MenuButton {
        icon: POWER_ICON,
        tooltip: rust_i18n::t!("simulators.shutdown", key = crate::keybinds::secondary_text("s")).into(),
        secondary_key: Some("s"),
    };
    let shutdown = ShutDownSimulator { host: host.clone(), id, name };
    item.with_button(button, Box::new(shutdown))
}

impl WindowView {
    /// 标题栏右上角有模拟器按钮：当前 workspace 所在的主机装了工具，它的画面在这里又看得了。
    pub(super) fn simulators_button_shown(&self, cx: &App) -> bool {
        equipped(&self.workspace().host, cx)
    }

    /// 当前 workspace 所在主机上的模拟器；还没查过时为空。
    fn known_simulators<'a>(&self, cx: &'a App) -> Option<&'a HostSimulators> {
        cx.try_global::<Simulators>()?.0.get(&self.workspace().host)
    }

    fn simulators_menu_open(&self) -> bool {
        self.dropdown_shown(Dropdown::Simulators)
    }

    /// 「显示」菜单里的「模拟器」：打开或关掉模拟器菜单；没有按钮时说明要装什么，顺便再查一次，刚装好的不用重启。
    pub(super) fn toggle_simulators(&mut self, _: &ToggleSimulators, window: &mut Window, cx: &mut Context<Self>) {
        if self.simulators_menu_open() {
            self.close_menu(window, cx);
            return;
        }
        if self.simulators_button_shown(cx) {
            self.open_simulators_menu(true, cx);
            return;
        }
        let host = self.workspace().host.clone();
        let detail = if !SUPPORTED {
            "simulators.unsupported"
        } else if viewable(&host) {
            "simulators.no_tools"
        } else {
            "simulators.paired"
        };
        find_simulator_tools(host, cx);
        let (title, detail) = (tr("simulators.none"), tr(detail));
        crate::prompt::tell(window, gpui::PromptLevel::Info, &title, &detail, tr("simulators.ok"), cx);
    }

    fn open_simulators_menu(&mut self, from_keyboard: bool, cx: &mut Context<Self>) {
        let host = self.workspace().host.clone();
        let items = self.known_simulators(cx).map(|known| items(&host, known)).unwrap_or_default();
        let target = self.focus_handle(cx);
        // `show_dropdown` 选中给的那一项之后能选的第一项；第 0 项是第一组的标题。
        self.show_dropdown(Dropdown::Simulators, items, target, from_keyboard.then_some(0), cx);
        self.list_simulators(host, cx);
    }

    /// 在后台列主机 `host` 上的模拟器，菜单还开着就换上新列的。
    fn list_simulators(&mut self, host: HostId, cx: &mut Context<Self>) {
        let job = cx.background_spawn({
            let host = host.clone();
            async move { ask(&host, false) }
        });
        cx.spawn(async move |this, cx| {
            let listed = job.await;
            this.update(cx, |this, cx| {
                let known = cx.default_global::<Simulators>().0.entry(host.clone()).or_default();
                known.listed = Some(listed.map(|(platforms, simulators)| {
                    known.platforms = platforms;
                    simulators
                }));
                if this.simulators_menu_open() && this.workspace().host == host {
                    let items = items(&host, known);
                    this.replace_menu_items(items, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn open_simulator(&mut self, action: &OpenSimulator, window: &mut Window, cx: &mut Context<Self>) {
        let OpenSimulator { host, id, name } = action.clone();
        self.show_screen_viewer(Target::Simulator { host, id, name }, true, window, cx);
    }

    /// 在后台关机，关不了时弹框说原因。
    pub(super) fn shut_down_simulator(
        &mut self,
        action: &ShutDownSimulator,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ShutDownSimulator { host, id, name } = action.clone();
        let job = cx.background_spawn(async move { remote_screen::shut_down(&host, id) });
        cx.spawn_in(window, async move |this, cx| {
            let Err(err) = job.await else { return };
            this.update_in(cx, |_, window, cx| {
                let title = rust_i18n::t!("simulators.shutdown_failed", name = name);
                let detail = format!("{err:#}");
                crate::prompt::tell(window, gpui::PromptLevel::Warning, &title, &detail, tr("simulators.ok"), cx);
            })
            .ok();
        })
        .detach();
    }

    /// 问过以后在后台删掉关着的一台，看着它的页面跟着关掉；删不掉时弹框说原因。
    pub(super) fn delete_simulator(&mut self, action: &DeleteSimulator, window: &mut Window, cx: &mut Context<Self>) {
        let DeleteSimulator { host, id, name, system } = action.clone();
        let answer = crate::prompt::show(
            window,
            PromptLevel::Warning,
            &rust_i18n::t!("simulators.delete_title", name = name),
            Some(&rust_i18n::t!("simulators.delete_detail", system = system)),
            &[PromptButton::new(tr("simulators.delete_confirm")), PromptButton::cancel(tr("simulators.create.cancel"))],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if !matches!(answer.await, Ok(0)) {
                return;
            }
            let (link, simulator) = (host.clone(), id.clone());
            let deleted = cx.background_spawn(async move {
                let make = |req| ClientMsg::Simulator { req, simulator, action: SimulatorAction::Delete };
                hosts::link_of(&link).request(make, DELETE_TIMEOUT)
            });
            let deleted = deleted.await;
            this.update_in(cx, |this, window, cx| match deleted {
                Ok(_) => this.forget_simulator(&host, &id, window, cx),
                Err(err) => {
                    let title = rust_i18n::t!("simulators.delete_failed", name = name);
                    let detail = format!("{err:#}");
                    crate::prompt::tell(window, PromptLevel::Warning, &title, &detail, tr("simulators.ok"), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// 主机 `host` 上的 `id` 删掉了：从记着的清单里去掉，关掉看着它的页面。
    fn forget_simulator(&mut self, host: &HostId, id: &SimulatorId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(HostSimulators { listed: Some(Ok(simulators)), .. }) =
            cx.default_global::<Simulators>().0.get_mut(host)
        {
            simulators.retain(|simulator| simulator.id != *id);
        }
        let shows = |target: &Target| matches!(target, Target::Simulator { host: on, id: shown, .. } if on == host && shown == id);
        let viewer = self.screen_viewers.views().find(|view| shows(view.read(cx).target())).map(Entity::entity_id);
        if let Some(viewer) = viewer {
            self.close_screen_viewer(viewer, window, cx);
        }
    }

    /// 打开新建模拟器的对话框，建好了打开它的画面。
    pub(super) fn new_simulator(&mut self, action: &NewSimulator, window: &mut Window, cx: &mut Context<Self>) {
        let NewSimulator { host, platform } = action.clone();
        let listed = cx.try_global::<Simulators>().and_then(|known| known.0.get(&host)?.listed.as_ref()?.as_ref().ok());
        let taken = listed.into_iter().flatten().filter(|simulator| simulator.id.platform == platform);
        let taken = taken.map(|simulator| simulator.name.clone()).collect();
        let view = cx.new(|cx| CreateSimulator::new(host.clone(), platform, taken, window, cx));
        let events = cx.subscribe_in(&view, window, move |this, _, event: &CreateEvent, window, cx| {
            this.new_simulator = None;
            window.focus(&this.focus_handle(cx), cx);
            if let CreateEvent::Created { id, name } = event {
                let target = Target::Simulator { host: host.clone(), id: id.clone(), name: name.clone() };
                this.show_screen_viewer(target, true, window, cx);
            }
            // 建好时可能盖着 ssh 的询问，焦点留给它。
            this.focus_ask(window, cx);
            cx.notify();
        });
        window.focus(&view.focus_handle(cx), cx);
        self.new_simulator = Some(NewSimulatorDialog { view, _events: events });
        cx.notify();
    }

    /// 标题栏右上角、命令按钮左边的模拟器按钮，菜单挂在它下面，开着时底色亮一些；有模拟器开着时图标右上角带个绿点，
    /// 名字里也说。
    pub(super) fn render_simulators_button(&self, window: &Window, cx: &mut Context<Self>) -> Toggle {
        let open = self.simulators_menu_open();
        let running = self.known_simulators(cx).is_some_and(|known| known.running);
        let label = tr(if running { "simulators.title_running" } else { "simulators.title" });
        Toggle::new("simulators", PHONE_ICON, label.clone())
            .pressed(open)
            .aria_expanded(open)
            .w(px(TOGGLE_WIDTH))
            .h(px(TOGGLE_HEIGHT))
            .children(running.then(|| running_dot(cx)))
            // 菜单开着时不挂提示：按下就开，鼠标停在按钮上，提示到点会盖在菜单上面。
            .when(!open, |button| button.tooltip(tooltip(label, Some(&ToggleSimulators))))
            .opens_menu(cx, Self::simulators_menu_open, |this, a11y, _, cx| this.open_simulators_menu(a11y, cx))
            .when(open, |button| button.children(self.render_dropdown_menu(TITLEBAR_HEIGHT, window, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simulator(platform: SimulatorPlatform, name: &str, state: SimulatorState) -> Simulator {
        let id = SimulatorId { platform, id: name.into() };
        Simulator { id, name: name.into(), system: "27.3".into(), state, unused: false, out_of_reach: false }
    }

    #[test]
    fn running_simulators_come_first_whatever_the_platform() {
        use {SimulatorPlatform::*, SimulatorState::*};
        let new = Simulator { unused: true, ..simulator(Ios, "iPhone Air", Shutdown) };
        let simulators = vec![
            simulator(Ios, "iPad", Shutdown),
            simulator(Ios, "iPhone 18", Booted),
            new,
            simulator(Android, "Pixel 9", Booting),
        ];
        let names = |group: &[&Simulator]| group.iter().map(|it| it.name.clone()).collect::<Vec<_>>();
        let groups: Vec<_> = groups(&[Ios, Android, Harmony], &simulators)
            .into_iter()
            .map(|group| (group.platform, names(&group.simulators), names(&group.unused), group.empty))
            .collect();
        let expected = [
            (None, vec!["iPhone 18".to_owned(), "Pixel 9".into()], vec![], false),
            (Some(Ios), vec!["iPad".into()], vec!["iPhone Air".into()], false),
            (Some(Android), vec![], vec![], false),
            (Some(Harmony), vec![], vec![], true),
        ];
        assert_eq!(groups, expected);
    }
}
