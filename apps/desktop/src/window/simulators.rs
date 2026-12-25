//! 标题栏右上角的模拟器按钮：当前 workspace 所在的主机（本机或 SSH 主机）装了 Xcode、Android SDK 或 DevEco 时才有。弹出
//! 的菜单按平台列出那台机器上的手机模拟器，点一台就开机、把它的画面吸附到右侧面板上（`screen_viewer`），开着的行尾有
//! 关机按钮。菜单每次打开时重列一次，列好之前先给上回的。命令行的 `runode simulator show` 也从这里打开画面。

use std::{collections::HashMap, time::Duration};

use gpui::{Action, App, Context, Focusable as _, Global, Window, prelude::*, px};
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::simulator::{Simulator, SimulatorAction, SimulatorId, SimulatorPlatform, SimulatorState};

use super::{
    Dropdown, TITLEBAR_HEIGHT, ToggleSimulators, WindowView,
    project::{TOGGLE_HEIGHT, TOGGLE_WIDTH},
};
use crate::{
    host_client::{
        hosts::{self, HostId},
        remote_screen::Target,
    },
    i18n::tr,
    screen_viewer::SUPPORTED,
    ui::{
        button::Toggle,
        icons::{PHONE_ICON, POWER_ICON},
        menu::{MenuButton, MenuHost as _, MenuItem, MenuTrigger as _},
        tooltip::tooltip,
    },
};

/// 列模拟器最多等这么久：管模拟器的进程没在跑时要先拉起来。
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// 关机最多等这么久：Android 模拟器要先把内存存成快照。
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(90);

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

/// 菜单的各项：每个平台一组，开着的排在前面。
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
    for platform in &known.platforms {
        let none = match platform {
            SimulatorPlatform::Ios => "simulators.no_ios",
            SimulatorPlatform::Android => "simulators.no_android",
            SimulatorPlatform::Harmony => "simulators.no_harmony",
        };
        let group = running_first(simulators, *platform);
        if !items.is_empty() {
            items.push(None);
        }
        let title = MenuItem::label(platform.system_name().into(), None, None);
        items.push(Some(if group.is_empty() { title.with_description(tr(none)) } else { title }));
        items.extend(group.into_iter().map(|simulator| Some(item(host, simulator))));
    }
    items
}

/// `platform` 的几台，开着的在前，别的照原来的先后。
fn running_first(simulators: &[Simulator], platform: SimulatorPlatform) -> Vec<&Simulator> {
    let mut group: Vec<_> = simulators.iter().filter(|simulator| simulator.id.platform == platform).collect();
    group.sort_by_key(|simulator| simulator.state == SimulatorState::Shutdown);
    group
}

fn item(host: &HostId, simulator: &Simulator) -> MenuItem {
    let Simulator { id, name, system, state } = simulator.clone();
    let open = OpenSimulator { host: host.clone(), id: id.clone(), name: name.clone() };
    let item = MenuItem::label(name.clone(), Some(system.into()), Some(Box::new(open))).with_tooltip(name.clone());
    let state = match state {
        SimulatorState::Shutdown => return item,
        SimulatorState::Booting => tr("simulators.booting"),
        SimulatorState::Booted => tr("simulators.booted"),
    };
    let button = MenuButton {
        icon: POWER_ICON,
        tooltip: rust_i18n::t!("simulators.shutdown", key = crate::keybinds::secondary_text("s")).into(),
        secondary_key: Some("s"),
    };
    let shutdown = ShutDownSimulator { host: host.clone(), id, name };
    item.with_description(state).with_button(button, Box::new(shutdown))
}

impl WindowView {
    /// 标题栏右上角有模拟器按钮：当前 workspace 所在的主机装了工具，它的画面在这里又看得了。
    pub(super) fn simulators_button_shown(&self, cx: &App) -> bool {
        self.known_simulators(cx).is_some_and(|known| !known.platforms.is_empty())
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
        let job = cx.background_spawn(async move {
            let make = |req| ClientMsg::Simulator { req, simulator: id, action: SimulatorAction::Shutdown };
            hosts::link_of(&host).request(make, SHUTDOWN_TIMEOUT)
        });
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

    /// 标题栏右上角、命令按钮左边的模拟器按钮，菜单挂在它下面，开着时底色亮一些。
    pub(super) fn render_simulators_button(&self, window: &Window, cx: &mut Context<Self>) -> Toggle {
        let open = self.simulators_menu_open();
        let label = tr("simulators.title");
        Toggle::new("simulators", PHONE_ICON, label.clone())
            .pressed(open)
            .aria_expanded(open)
            .w(px(TOGGLE_WIDTH))
            .h(px(TOGGLE_HEIGHT))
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
        Simulator { id: SimulatorId { platform, id: name.into() }, name: name.into(), system: "27.3".into(), state }
    }

    #[test]
    fn running_simulators_come_first_in_their_platform() {
        use {SimulatorPlatform::*, SimulatorState::*};
        let simulators = vec![
            simulator(Ios, "iPad", Shutdown),
            simulator(Ios, "iPhone 17", Shutdown),
            simulator(Ios, "iPhone 18", Booted),
            simulator(Android, "Pixel 9", Booting),
        ];
        let names: Vec<_> = running_first(&simulators, Ios).into_iter().map(|simulator| &simulator.name).collect();
        assert_eq!(names, ["iPhone 18", "iPad", "iPhone 17"]);
        // 两组各有标题，中间一条分隔线。
        let known = HostSimulators { platforms: vec![Ios, Android], listed: Some(Ok(simulators)) };
        assert_eq!(items(&HostId::Local, &known).len(), 7);
    }
}
