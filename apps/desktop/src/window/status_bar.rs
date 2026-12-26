//! 窗口底部的状态栏。右边先是这个窗口里 agent 的两个计数：几个在等你回答（点了跳到等得最久的那个）、几个在干活
//! （点了打开 agent 列表），没有时不画；后面四块点了在上面弹出各自的浮层：
//!
//! - 防止休眠：开启、agent 在干活时、关闭三种，记在配置的 `prevent-sleep` 里，要挡时拿着一个 `system_probe::Caffeinate`；
//! - 内存和终端数：runode 自己（app、单独跑的宿主和各个终端里的进程）一共占多少内存，所有窗口里有
//!   几个终端；浮层里按 workspace 列出这个窗口里各终端的 CPU 和内存；
//! - 端口：终端里跑的程序在监听几个 TCP 端口；浮层里列出来，点了在浏览器里打开，别的程序监听的收在
//!   「外部端口」里。当前工作区在远端主机上时另列那台机器上在监听的端口，点了转到本机再打开，转着的能停掉
//!   （`host_client::hosts::forward`）。
//! - 远程主机：连过几台 SSH 主机，没有时不显示；浮层里列出各台的连接状态，能连上、断开，或者去设置页管理
//!   （`host_list`）。
//!
//! 左边最前面是当前工作区的分支（点了打开 Git 面板），不在仓库里时不画；接着是 GitHub Actions 页里固定到状态栏上的
//! 工作流（`render_pinned_workflows`）；当前工作区在 SSH 主机上时后面跟着那台主机的连接状态，连着时写出心跳测的
//! 延迟（`hosts::latency`）。分支和两个计数常显，不进 `status-bar-hidden`。
//!
//! 用户点了「检查更新…」以后，查和下载期间最左边还有一块转着圈的「正在检查更新…」。
//!
//! 数据全 app 一份（`Status`），每 `POLL_INTERVAL` 更新一次：有窗口在前台时现问进程表，在监听的端口隔
//! `PORTS_INTERVAL` 才问一次，状态栏没显示、或者上面藏起来的几块用不着的不问；都在后台时只看 agent
//! 在不在干活，好决定挡不挡休眠。标题栏的模拟器和容器按钮要的「有没有在跑的」（`set_running`）也跟着这张进程表一起看，
//! 远端主机的隔 `RUNNING_INTERVAL` 问一次。终端靠 `SessionMeta::pid`（shell 的进程号）认领它的子孙进程和这些
//! 进程监听的端口。

pub(super) mod host_list;

use crate::ui::popover::Popover;
use crate::ui::theme::ActiveTheme as _;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::{
    AccessibleAction, Action, Anchor, AnyElement, App, Context, Div, Focusable, FontWeight, Global, Hsla, MouseButton,
    MouseDownEvent, Pixels, Point, PromptLevel, Role, SharedString, Stateful, Window, WindowHandle, anchored, deferred,
    div, point, prelude::*, px, svg,
};
use runode_config::{ConfigFile, PreventSleep, StatusItem};
use runode_types::{
    agent::{AgentKind, AgentState},
    color::Rgb,
};

use super::{
    GotoAgent, PressDown, ToggleStatusBar, WindowView,
    agents::{self, Status as AgentStatus},
    cards, containers,
    files::MenuItem,
    project::SidePanel,
    remote, simulators,
};
use crate::host_client::hosts::{self, HostId};
use crate::project_host::{ProjectHost, Running};
use crate::system_probe::{self as probe, Caffeinate, Helper, POLL_INTERVAL, Port, Procs, Usage};
use crate::ui::a11y::{A11yPress, Press as _, StaticText, heading};
use crate::ui::button::{Button, ButtonSize};
use crate::ui::menu::MenuHost as _;
use crate::ui::panel::sync_icon;
use crate::{
    config::AppConfig,
    ui::icons::{
        BRANCH_ICON, CHEVRON_DOWN_ICON, CHEVRON_RIGHT_ICON, CLOSE_ICON, COFFEE_ICON, MEMORY_ICON, PLUG_ICON,
        SERVER_ICON,
    },
    ui::{
        font,
        font_size::{FontSize, scaled},
        hsla,
        status_mark::{MarkKind, status_mark},
        tooltip::tooltip,
    },
};

/// 隔多久重新问一次在监听的端口：状态栏上只是个小数字，`lsof` 又比 `ps` 慢得多；开着端口浮层时每次都问。
const PORTS_INTERVAL: Duration = Duration::from_secs(15);
/// 隔多久问一次远端主机上有没有模拟器、容器在跑。
const RUNNING_INTERVAL: Duration = Duration::from_secs(15);
pub(super) const STATUS_BAR_HEIGHT: f32 = 26.;
/// 状态栏上一块的高度、左右留白，以及块与块、块里图标和文字之间的间距。
const ITEM_HEIGHT: f32 = STATUS_BAR_HEIGHT - 4.;
const ITEM_PADDING: f32 = 8.;
const ITEM_GAP: f32 = 6.;
/// 整条左右留白。
const BAR_PADDING: f32 = 10.;
/// 分支、等你和在干活几块的图标和标记。
const MARK_SIZE: f32 = 12.;
/// 浮层离状态栏和窗口边留的距离。
const POPOVER_GAP: f32 = 6.;
/// 资源浮层里 CPU 和内存两列的宽度。
const CPU_WIDTH: f32 = 56.;
const MEMORY_WIDTH: f32 = 84.;
/// 状态栏显示着没有，看配置的 `status-bar`。
pub(super) fn shown(cx: &App) -> bool {
    cx.global::<AppConfig>().0.status_bar
}

/// 状态栏这时占的高度，藏起来时是 0。
pub(super) fn height(cx: &App) -> f32 {
    if shown(cx) { STATUS_BAR_HEIGHT } else { 0. }
}

/// 生效中的绿点。
const ACTIVE_DOT: Rgb = Rgb(0x34, 0xc7, 0x59);
/// 正在连、等着重连的黄点。
const PENDING_DOT: Rgb = Rgb(0xff, 0xb3, 0x40);

/// 状态栏右键菜单里的一项：显示或隐藏 `item`，记在配置的 `status-bar-hidden` 里。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub(super) struct ToggleStatusItem {
    item: StatusItem,
}

/// 状态栏上一块的图标和名字，右键菜单和设置页里用。
pub(crate) fn item_icon_and_title(item: StatusItem) -> (&'static str, String) {
    let (icon, key) = match item {
        StatusItem::Sleep => (COFFEE_ICON, "status.sleep_title"),
        StatusItem::Resources => (MEMORY_ICON, "status.resources_title"),
        StatusItem::Ports => (PLUG_ICON, "status.ports_title"),
        StatusItem::Hosts => (SERVER_ICON, "status.hosts_title"),
    };
    (icon, rust_i18n::t!(key).into_owned())
}

/// 状态栏上开着的浮层；端口的浮层记着「外部端口」展开没有。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusPopover {
    Sleep,
    Resources,
    Ports { external: bool },
    Hosts,
}

impl StatusPopover {
    fn same_kind(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    /// 弹出它的那一块的标题。
    fn title(self) -> String {
        let item = match self {
            Self::Sleep => StatusItem::Sleep,
            Self::Resources => StatusItem::Resources,
            Self::Ports { .. } => StatusItem::Ports,
            Self::Hosts => StatusItem::Hosts,
        };
        item_icon_and_title(item).1
    }
}

#[derive(Default)]
struct Status {
    procs: Procs,
    ports: Vec<Port>,
    /// 各窗口当前工作区所在的远端主机上在监听的端口；问不到的主机不在里面。
    remote_ports: HashMap<HostId, Vec<Port>>,
    /// 各窗口当前工作区所在的远端主机的延迟，毫秒；变了才重画状态栏。
    latencies: HashMap<HostId, u128>,
    /// 所有窗口里各个终端的 shell 的进程号。
    shells: HashSet<u32>,
    /// 宿主在 `Welcome` 里报的进程号。
    host: Option<u32>,
    terminals: usize,
    /// 有 agent 在干活。
    working: bool,
    /// 照着拿放 `caffeinate` 的模式，从配置同步过来（`sync_sleep`）。
    sleep: PreventSleep,
    caffeinate: Option<Caffeinate>,
    /// 拉不起防休眠的命令，已经记过日志。
    sleep_failed: bool,
    /// 防休眠的命令没拿到锁就退出了；不再要挡或者换了模式时清掉，再试。
    sleep_refused: bool,
}

impl Global for Status {}

impl Status {
    /// 单独一个进程跑的宿主的进程号；宿主跑在 app 里时为 `None`。不按 shell 的父进程认：升级接手后
    /// shell 的父进程（旧宿主）已经退出，父进程成了 1 号进程。
    fn host(&self) -> Option<u32> {
        self.host.filter(|&host| host != std::process::id())
    }

    /// runode 一共占的：app、宿主、各个终端的 shell 和 `Helper` 各自连同子孙进程，已经算在别的里面的
    /// 不重复算。shell 要单独算，因为升级接手后它们不在 app 或宿主的子孙里。
    fn total(&self) -> Usage {
        let roots: HashSet<u32> = std::iter::once(std::process::id())
            .chain(self.host())
            .chain(self.shells.iter().copied())
            .chain(self.procs.helpers().into_iter().map(|(_, pid)| pid))
            .collect();
        self.procs.forest(&roots)
    }

    /// 监听着端口的进程是哪个终端里的：返回那个终端的 shell 的进程号。
    fn port_owner(&self, port: &Port) -> Option<u32> {
        self.procs.owner(port.pid, |pid| self.shells.contains(&pid))
    }

    /// 本机在监听的端口分成终端里的（带着所属的 shell）和外面的，按端口号各只列一次：同一个端口号可以是几个进程
    /// 分别在不同的地址上监听，有一个在终端里就算终端的。
    fn split_ports(&self) -> (Vec<(&Port, u32)>, Vec<&Port>) {
        let mut ours: Vec<(&Port, u32)> = Vec::new();
        for port in &self.ports {
            if let Some(owner) = self.port_owner(port)
                && !ours.iter().any(|(known, _)| known.port == port.port)
            {
                ours.push((port, owner));
            }
        }
        let mut external: Vec<&Port> = Vec::new();
        for port in &self.ports {
            if !ours.iter().any(|(known, _)| known.port == port.port)
                && !external.iter().any(|known| known.port == port.port)
            {
                external.push(port);
            }
        }
        (ours, external)
    }

    /// 照现在的模式和 agent 的状态拿起或放下 `Caffeinate`。
    fn apply_sleep(&mut self) {
        match self.caffeinate.as_mut().and_then(Caffeinate::exit) {
            None => {}
            // 被外面结束了的（比如 `killall caffeinate`）放掉，下面照要不要重拉，免得一直显示生效中。
            Some(Ok(())) => self.caffeinate = None,
            // 没拿到锁：放掉，要挡的理由不变时不再重拉，免得每次轮询都拉起一个、显示生效中、再退出。
            Some(Err(err)) => {
                self.caffeinate = None;
                self.sleep_refused = true;
                self.sleep_error(&err);
            }
        }
        let want = match self.sleep {
            PreventSleep::On => true,
            PreventSleep::Agent => self.working,
            PreventSleep::Off => false,
        };
        if want && self.caffeinate.is_none() && !self.sleep_refused {
            match Caffeinate::start() {
                Ok(caffeinate) => self.caffeinate = Some(caffeinate),
                Err(err) => self.sleep_error(&err.to_string()),
            }
        } else if !want {
            self.caffeinate = None;
            self.sleep_refused = false;
        }
    }

    /// 拉不起防休眠的命令时每次轮询都会再试一遍，只把第一回记成警告。
    fn sleep_error(&mut self, err: &str) {
        if self.sleep_failed {
            tracing::debug!("cannot prevent sleep: {err}");
        } else {
            self.sleep_failed = true;
            tracing::warn!("cannot prevent sleep: {err}");
        }
    }
}

/// 开始定时更新状态栏的数据，app 启动时调一次。
pub fn watch(cx: &mut App) {
    cx.default_global::<Status>();
    sync_sleep(cx);
    cx.observe_global::<AppConfig>(sync_sleep).detach();
    cx.spawn(async move |cx| {
        let mut ports_probed: Option<Instant> = None;
        let mut running_probed: Option<Instant> = None;
        loop {
            // 状态栏没显示、上面藏起来的几块不问：内存和端口都要进程树（端口靠它认是哪个终端的），端口还要
            // `lsof`；只剩防止休眠、又没有要看的模拟器和容器时什么都不问，agent 在不在干活从各窗口里看。
            let (active, procs, ports, shells, hosts, running) = cx.update(|cx| {
                let config = &cx.global::<AppConfig>().0;
                let windows = remote::windows(cx);
                let ports = config.status_bar && !config.status_bar_hidden.contains(&StatusItem::Ports);
                let equipped = |host: &HostId| simulators::equipped(host, cx) || containers::equipped(host, cx);
                let procs = ports
                    || config.status_bar && !config.status_bar_hidden.contains(&StatusItem::Resources)
                    || equipped(&HostId::Local);
                let ports_open = windows.iter().any(|handle| {
                    handle
                        .read(cx)
                        .is_ok_and(|window| matches!(window.status_popover, Some(StatusPopover::Ports { .. })))
                });
                let ports =
                    ports && (ports_open || ports_probed.is_none_or(|probed| probed.elapsed() >= PORTS_INTERVAL));
                let remote = remote_hosts(&windows, cx);
                let running_due = running_probed.is_none_or(|probed| probed.elapsed() >= RUNNING_INTERVAL);
                let mut running = remote.clone();
                running.retain(|host| running_due && equipped(host));
                let hosts = if ports { remote } else { Vec::new() };
                let shells = terminals(&windows, cx).0;
                let procs = procs || !running.is_empty();
                (cx.active_window().is_some(), procs, ports, shells, hosts, running)
            });
            let probed = if active && procs {
                if ports {
                    ports_probed = Some(Instant::now());
                }
                if !running.is_empty() {
                    running_probed = Some(Instant::now());
                }
                Some(
                    cx.background_executor()
                        .spawn(async move {
                            // 等宿主连好要阻塞，放在后台问。
                            let host = crate::host_client::link().host_pid();
                            let roots = shells.into_iter().chain([std::process::id()]).chain(host).collect();
                            let procs = probe::processes(&roots);
                            let mut running = probe_running(running);
                            running.insert(HostId::Local, Running::here(&procs));
                            Probed {
                                procs,
                                running,
                                ports: ports.then(probe::listening_ports),
                                host,
                                remote: ports.then(|| probe_remote(hosts)),
                            }
                        })
                        .await,
                )
            } else {
                None
            };
            cx.update(|cx| tick(probed, cx));
            cx.background_executor().timer(POLL_INTERVAL).await;
        }
    })
    .detach();
}

/// 各窗口里终端的 shell 的进程号、终端数，以及有没有 agent 在干活。
fn terminals(windows: &[WindowHandle<WindowView>], cx: &App) -> (HashSet<u32>, usize, bool) {
    let (mut shells, mut terminals, mut working) = (HashSet::new(), 0, false);
    for handle in windows {
        let Ok(window) = handle.read(cx) else { continue };
        for view in window.terminal_views() {
            let view = view.read(cx);
            terminals += 1;
            shells.extend(view.local_pid());
            working |=
                view.agent().is_some_and(|agent| agent.kind != AgentKind::Other && agent.state == AgentState::Working);
        }
    }
    (shells, terminals, working)
}

/// 各窗口当前工作区所在、连着的远端主机。
fn remote_hosts(windows: &[WindowHandle<WindowView>], cx: &App) -> Vec<HostId> {
    let mut found = Vec::new();
    for handle in windows {
        let Ok(window) = handle.read(cx) else { continue };
        let host = &window.workspace().host;
        if !host.is_local() && !found.contains(host) && matches!(hosts::status_of(host), hosts::Status::Connected(_)) {
            found.push(host.clone());
        }
    }
    found
}

/// 问 `found` 这几台主机上在监听的端口；问不到的不算进来。会阻塞。
fn probe_remote(found: Vec<HostId>) -> HashMap<HostId, Vec<Port>> {
    found
        .into_iter()
        .filter_map(|host| match ProjectHost::of(&host).listening_ports() {
            // 远端的端口不分是谁的，同一个端口号只列一次。
            Ok(mut ports) => {
                let mut seen = HashSet::new();
                ports.retain(|port| seen.insert(port.port));
                Some((host, ports))
            }
            Err(err) => {
                tracing::debug!("cannot list the ports on {host:?}: {err}");
                None
            }
        })
        .collect()
}

/// 问 `found` 这几台主机上有没有模拟器、容器在跑；问不到的不算进来。会阻塞。
fn probe_running(found: Vec<HostId>) -> HashMap<HostId, Running> {
    found
        .into_iter()
        .filter_map(|host| match ProjectHost::of(&host).running() {
            Ok(running) => Some((host, running)),
            Err(err) => {
                tracing::debug!("cannot tell what runs on {host:?}: {err}");
                None
            }
        })
        .collect()
}

/// 后台问到的；这次没问端口时 `ports` 和 `remote` 为 `None`，沿用上次的。
struct Probed {
    procs: Procs,
    /// 只有问到了的主机。
    running: HashMap<HostId, Running>,
    ports: Option<Vec<Port>>,
    host: Option<u32>,
    remote: Option<HashMap<HostId, Vec<Port>>>,
}

/// 记下各主机上有没有模拟器、容器在跑，标题栏的按钮跟着变。
pub(crate) fn set_running(running: &HashMap<HostId, Running>, cx: &mut App) {
    simulators::set_running(running.iter().map(|(host, running)| (host, running.simulators)), cx);
    containers::set_running(running.iter().map(|(host, running)| (host, running.containers)), cx);
}

/// 收下问到的进程和端口，从各窗口里数终端、看 agent，再决定挡不挡休眠；状态栏上的东西变了时重画各窗口的
/// 状态栏。
fn tick(mut probed: Option<Probed>, cx: &mut App) {
    if let Some(probed) = &mut probed {
        // 问到以后又断开了的主机不算。
        let mut running = std::mem::take(&mut probed.running);
        running.retain(|host, _| host.is_local() || matches!(hosts::status_of(host), hosts::Status::Connected(_)));
        set_running(&running, cx);
    }
    let windows = remote::windows(cx);
    let (shells, terminals, working) = terminals(&windows, cx);
    let status = cx.default_global::<Status>();
    let before = (status.terminals, status.caffeinate.is_some());
    let mut changed = shells != status.shells;
    if let Some(probed) = probed {
        changed |= probed.procs != status.procs || probed.host != status.host;
        status.procs = probed.procs;
        status.host = probed.host;
        if let Some(ports) = probed.ports {
            changed |= ports != status.ports;
            status.ports = ports;
        }
        if let Some(remote) = probed.remote {
            changed |= remote != status.remote_ports;
            status.remote_ports = remote;
        }
    }
    let latencies: HashMap<HostId, u128> = remote_hosts(&windows, cx)
        .into_iter()
        .filter_map(|host| {
            let latency = hosts::latency(&host)?;
            Some((host, latency.as_millis()))
        })
        .collect();
    let status = cx.default_global::<Status>();
    changed |= latencies != status.latencies;
    status.latencies = latencies;
    status.shells = shells;
    status.terminals = terminals;
    status.working = working;
    status.apply_sleep();
    changed |= before != (status.terminals, status.caffeinate.is_some());
    if changed {
        redraw_status_bars(cx);
    }
}

/// 只叫各窗口的状态栏那一块重画（浮层也画在它里面），窗口里别的缓存的几块照搬上一帧。
pub(crate) fn redraw_status_bars(cx: &mut App) {
    for handle in remote::windows(cx) {
        let _ = handle.update(cx, |view, _, cx| {
            if let Some(slots) = &view.slots {
                slots.status_bar.update(cx, |_, cx| cx.notify());
            }
        });
    }
}

/// 把主机 `host` 上的 `port` 转到本机，在浏览器里打开；转不了时在最前面的窗口上说。
fn open_remote_port(host: HostId, port: u16, cx: &mut App) {
    let job = cx.background_spawn({
        let host = host.clone();
        async move { hosts::forward::forward(&host, port) }
    });
    cx.spawn(async move |cx| {
        let forwarded = job.await;
        cx.update(|cx| {
            match forwarded {
                Ok(local) => cx.open_url(&format!("http://localhost:{local}")),
                Err(err) => {
                    tracing::warn!("cannot forward port {port} from {host:?}: {err:#}");
                    tell_forward_failed(&err.to_string(), cx);
                }
            }
            redraw_status_bars(cx);
        });
    })
    .detach();
}

/// 停掉主机 `host` 上 `port` 到本机的转发。
fn stop_remote_port(host: HostId, port: u16, cx: &mut App) {
    let job = cx.background_spawn({
        let host = host.clone();
        async move { hosts::forward::stop(&host, port) }
    });
    cx.spawn(async move |cx| {
        let stopped = job.await;
        cx.update(|cx| {
            if let Err(err) = stopped {
                tracing::warn!("cannot stop forwarding port {port} from {host:?}: {err:#}");
                tell_forward_failed(&err.to_string(), cx);
            }
            redraw_status_bars(cx);
        });
    })
    .detach();
}

fn tell_forward_failed(detail: &str, cx: &mut App) {
    let Some(front) = remote::front_window(cx) else { return };
    let (title, ok) = (rust_i18n::t!("status.forward_failed"), rust_i18n::t!("ssh.ok"));
    front.update(cx, |_, window, cx| crate::prompt::tell(window, PromptLevel::Warning, &title, detail, ok, cx)).ok();
}

/// 改写配置文件的 `prevent-sleep`，重载的配置经 `sync_sleep` 生效。
fn set_sleep(mode: PreventSleep, cx: &mut App) {
    if let Err(err) = crate::config::set("prevent-sleep", runode_config::Named::name(mode), cx) {
        tracing::warn!("could not write prevent-sleep: {err}");
    }
}

/// 配置的 `prevent-sleep` 变了就照新的模式拿起或放下 `Caffeinate`。
fn sync_sleep(cx: &mut App) {
    let mode = cx.global::<AppConfig>().0.prevent_sleep;
    let status = cx.default_global::<Status>();
    if status.sleep == mode {
        return;
    }
    status.sleep = mode;
    status.sleep_refused = false;
    status.apply_sleep();
    redraw_status_bars(cx);
}

/// 内存写成「875.4 MB」「1.25 GB」。
fn format_bytes(bytes: u64) -> String {
    let mb = bytes as f64 / (1024. * 1024.);
    if mb < 1024. { format!("{mb:.1} MB") } else { format!("{:.2} GB", mb / 1024.) }
}

fn format_cpu(cpu: f32) -> String {
    format!("{cpu:.1}%")
}

impl WindowView {
    pub(super) fn terminal_views(&self) -> impl Iterator<Item = &gpui::Entity<crate::terminal_view::TerminalView>> {
        self.panes().map(|(_, view)| view)
    }

    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let fg_h = cx.theme().foreground;
        let host = &self.workspace().host;
        let (sleep, effective, total, terminals, ours) = match cx.try_global::<Status>() {
            Some(status) => (
                status.sleep,
                status.caffeinate.is_some(),
                status.total(),
                status.terminals,
                status.split_ports().0.len() + status.remote_ports.get(host).map_or(0, Vec::len),
            ),
            None => (PreventSleep::Off, false, Usage::default(), 0, 0),
        };
        let marks = self.workspaces.iter().flat_map(|workspace| workspace.agent_marks(cx));
        let (waiting, working) = agent_counts(marks.map(|mark| mark.status));
        // 点说的是这会儿有没有在防睡眠；关着时它总是灰的，和「关闭」两个字重复，不画。
        let dot = (sleep != PreventSleep::Off).then(|| {
            div().flex_none().size(px(6.)).rounded_full().bg(if effective {
                hsla(ACTIVE_DOT)
            } else {
                fg_h.opacity(0.3)
            })
        });
        // 状态栏上每块报成一个按钮，名字是这一块的标题，上面写的数放进说明：按钮的值辅助工具多半不念。
        let sleep_state =
            if effective { rust_i18n::t!("status.sleep_active") } else { rust_i18n::t!("status.sleep_inactive") };
        let sleep_item = self
            // 上面只写着「开启」「关闭」，不说是什么开关。
            .status_item("status-sleep", StatusPopover::Sleep, Some(rust_i18n::t!("status.sleep_title").into()), cx)
            .aria_description(format!("{} {sleep_state}", sleep_label(sleep)))
            .child(svg().flex_none().path(COFFEE_ICON).size(px(12.)).text_color(cx.theme().muted_foreground))
            .child(sleep_label(sleep))
            .children(dot);
        // 还没量到内存（刚启动、头一次采样没回来）时写一道横线，不写 0。
        let memory = if total.memory == 0 { "—".to_owned() } else { format_bytes(total.memory) };
        let terminals = rust_i18n::t!("status.terminals", count = terminals).into_owned();
        let resources_item = self
            .status_item(
                "status-resources",
                StatusPopover::Resources,
                Some(rust_i18n::t!("status.resources_tooltip").into()),
                cx,
            )
            .aria_description(format!("{terminals} {memory}"))
            .child(terminals)
            .child(memory);
        let ports = rust_i18n::t!("status.ports_count", count = ours).into_owned();
        let ports_item = self
            .status_item(
                "status-ports",
                StatusPopover::Ports { external: false },
                Some(rust_i18n::t!("status.ports_tooltip").into()),
                cx,
            )
            .aria_description(ports.clone())
            .child(ports);
        let branch_item = self.render_branch_item(cx);
        let waiting_item = (waiting > 0).then(|| self.render_waiting_item(waiting, cx));
        let working_item = (working > 0).then(|| self.render_working_item(working, cx));
        let update = crate::update::status_label(cx).map(|label| {
            div()
                .id("status-update")
                .role(Role::Status)
                .aria_label(label.clone())
                .flex_none()
                .px(px(6.))
                .flex()
                .items_center()
                .gap(px(5.))
                .child(sync_icon("status-update-spinner", true, 13., cx.theme().muted_foreground))
                .child(label)
        });
        let pinned = self.render_pinned_workflows(cx);
        let host_item = (!host.is_local()).then(|| {
            let status = hosts::status_of(host);
            let latency = cx.try_global::<Status>().and_then(|status| status.latencies.get(host).copied());
            let state = match &status {
                hosts::Status::Connected(_) => {
                    latency.map_or_else(|| rust_i18n::t!("status.host_connected").into_owned(), host_list::latency_text)
                }
                hosts::Status::Connecting(_) | hosts::Status::Waiting { .. } => {
                    rust_i18n::t!("status.host_connecting").into_owned()
                }
                hosts::Status::Idle | hosts::Status::Stopped { .. } => {
                    rust_i18n::t!("status.host_offline").into_owned()
                }
            };
            let color = host_list::dot_color(&status, fg_h);
            let name = crate::remote_hosts::display_name(host, cx);
            div()
                .id("status-host")
                .aria_static_text(format!("{name} {state}"))
                .flex_none()
                .h(px(ITEM_HEIGHT))
                .px(px(ITEM_PADDING))
                .flex()
                .items_center()
                .gap(px(ITEM_GAP))
                .tooltip(tooltip(crate::remote_hosts::status_text(&status), None))
                .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
                .child(name)
                .child(div().text_color(cx.theme().muted_foreground).child(state))
        });
        let hosts_item = (!cx.global::<AppConfig>().0.status_bar_hidden.contains(&StatusItem::Hosts))
            .then(|| self.render_hosts_item(cx));
        let hidden = &cx.global::<AppConfig>().0.status_bar_hidden;
        let shown = |item| !hidden.contains(&item);
        div()
            .id("status-bar")
            .role(Role::Toolbar)
            .aria_label(rust_i18n::t!("status.bar"))
            .flex_none()
            .w_full()
            .h(px(STATUS_BAR_HEIGHT))
            .px(px(BAR_PADDING))
            .flex()
            .items_center()
            .gap(px(ITEM_GAP))
            .text_size(FontSize::Small)
            .text_color(cx.theme().subtle_foreground)
            .when(!cards(cx), |bar| bar.border_t_1().border_color(cx.theme().border))
            // 右键选显示哪几块，或者藏起整条；几块全藏起来时这一条还在，照样能右键找回来。
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_status_menu(event.position, cx);
                }),
            )
            // 左边是分支和 GitHub Actions 页里固定的工作流，其余几块靠右。
            .children(branch_item)
            .children(pinned)
            .children(host_item)
            .child(div().flex_1())
            .children(waiting_item)
            .children(working_item)
            .children(update)
            .when(shown(StatusItem::Sleep), |bar| bar.child(sleep_item))
            .when(shown(StatusItem::Resources), |bar| bar.child(resources_item))
            .when(shown(StatusItem::Ports), |bar| bar.child(ports_item))
            .children(hosts_item.flatten())
    }

    /// 在 `position` 弹出状态栏的右键菜单，勾着的是显示着的几块。
    fn open_status_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let hidden = cx.global::<AppConfig>().0.status_bar_hidden.clone();
        let items = StatusItem::ALL
            .into_iter()
            .map(|item| {
                let (icon, title) = item_icon_and_title(item);
                Some(MenuItem::checkbox(
                    title,
                    Some(icon),
                    !hidden.contains(&item),
                    Box::new(ToggleStatusItem { item }),
                ))
            })
            .chain([None, Some(MenuItem::new(rust_i18n::t!("status.hide_bar"), Box::new(ToggleStatusBar), true, cx))])
            .collect();
        let target = self.focus_handle(cx);
        self.open_context_menu(position, items, target, cx);
    }

    /// 显示或隐藏状态栏上的一块：改写配置文件的 `status-bar-hidden`，所有窗口跟着重载的配置一起变。
    pub(super) fn toggle_status_item(&mut self, action: &ToggleStatusItem, _: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = runode_config::config_path() else { return };
        // 读不出来时 `write_values` 会再读一遍并报错，这里当作没写过。
        let written = ConfigFile::read(&path).map(|file| file.values("status-bar-hidden")).unwrap_or_default();
        let values = hidden_lines(&written, &cx.global::<AppConfig>().0.status_bar_hidden, action.item);
        if let Err(err) = crate::config::write_values(&path, "status-bar-hidden", &values, cx) {
            tracing::warn!("could not write status-bar-hidden: {err}");
        }
    }

    /// 显示或隐藏整条状态栏：改写配置文件的 `status-bar`，所有窗口跟着重载的配置一起变。
    pub(super) fn toggle_status_bar(&mut self, _: &ToggleStatusBar, _: &mut Window, cx: &mut Context<Self>) {
        let value = if shown(cx) { "false" } else { "true" };
        if let Err(err) = crate::config::set("status-bar", value, cx) {
            tracing::warn!("could not write status-bar: {err}");
        }
    }

    /// 状态栏上的一块：点了弹出 `popover`，再点一下关掉；开着时把浮层挂在它上面。
    /// 状态栏上的一块，点开 `popover`。`hint` 是悬停提示，浮层开着时不挂，免得盖在浮层上。
    fn status_item(
        &self,
        id: &'static str,
        popover: StatusPopover,
        hint: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let open = self.status_popover.filter(|open| open.same_kind(popover));
        let content = open.map(|open| match open {
            StatusPopover::Sleep => self.render_sleep_popover(cx),
            StatusPopover::Resources => self.render_resources_popover(cx),
            StatusPopover::Ports { external } => self.render_ports_popover(external, cx),
            StatusPopover::Hosts => self.render_hosts_popover(cx),
        });
        let title = popover.title();
        // 浮层的左下角对着这一块的左上角，往上让出一点；放不下时贴着窗口边挪进来。
        let content = content.map(|content| {
            div().absolute().top_0().left_0().child(
                deferred(
                    anchored()
                        .anchor(Anchor::BottomLeft)
                        .offset(point(px(0.), px(-POPOVER_GAP)))
                        .snap_to_window_with_margin(px(POPOVER_GAP))
                        .child(
                            Popover::new("status-popover")
                                .role(Role::Dialog)
                                .aria_label(title.clone())
                                .shadow_lg()
                                .child(content)
                                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                    this.status_popover = None;
                                    cx.notify();
                                })),
                        ),
                )
                .with_priority(1),
            )
        });
        let view = cx.entity().downgrade();
        bar_button(id, cx)
            .aria_label(title)
            .aria_expanded(open.is_some())
            .relative()
            .when(open.is_some(), |item| item.bg(cx.theme().mix(0.07)))
            .when_some(hint.filter(|_| open.is_none()), |item, hint| item.tooltip(tooltip(hint, None)))
            // 浮层开着时在捕获阶段就关掉、不再往下传：浮层自己的「点到外面就关」和下面再打开的都不跑。
            .capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
                if this.status_popover.is_some_and(|open| open.same_kind(popover)) {
                    cx.stop_propagation();
                    this.status_popover = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.status_popover = Some(popover);
                    cx.notify();
                }),
            )
            // 鼠标的开、关分在捕获和冒泡两段，辅助工具按下时这里一起办：开着就关，关着就开。
            .on_a11y_press(view, move |this, _, cx| {
                let open = this.status_popover.is_some_and(|open| open.same_kind(popover));
                this.status_popover = (!open).then_some(popover);
                cx.notify();
            })
            .children(content)
    }

    /// 当前工作区的分支，有没推的提交时后面写 ↑ 和个数；点了打开 Git 面板。不在仓库里、还没问到时为空。
    fn render_branch_item(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let workspace = self.workspace();
        let branch = workspace.repo.branch.clone()?;
        // 读着的 git 状态是终端所在目录的仓库，和工作区的分支对得上才用它的 ahead，对不上或没读着时用定时问到的。
        let ahead = workspace
            .project
            .git
            .as_ref()
            .filter(|git| git.main.info.branch.as_deref() == Some(branch.as_ref()))
            .map_or(workspace.repo.ahead, |git| git.main.info.ahead);
        let text = match ahead {
            0 => branch.to_string(),
            ahead => format!("{branch} ↑{ahead}"),
        };
        let show_git = rust_i18n::t!("tooltip.show_git").into_owned();
        let description = match ahead {
            0 => show_git.clone(),
            ahead => format!("{} {show_git}", rust_i18n::t!("status.branch_ahead", count = ahead)),
        };
        let icon = svg().flex_none().path(BRANCH_ICON).size(px(MARK_SIZE)).text_color(cx.theme().subtle_foreground);
        Some(
            bar_button("status-branch", cx)
                .aria_label(branch)
                .aria_description(description)
                .tooltip(tooltip(show_git, None))
                .when_some(font::mono(cx), |item, family| item.font_family(family))
                .child(icon)
                .child(text)
                .on_press(cx, |this, window, cx| this.set_panel(Some(SidePanel::Git), window, cx)),
        )
    }

    /// 这个窗口里有 `count` 个 agent 在等你回答；点了跳到等得最久的那个。
    fn render_waiting_item(&self, count: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = rust_i18n::t!("status.waiting", count = count).into_owned();
        let jump = rust_i18n::t!("status.waiting_jump").into_owned();
        bar_button("status-waiting", cx)
            .aria_label(text.clone())
            .aria_description(jump.clone())
            .tooltip(tooltip(jump, None))
            .text_color(cx.theme().warning_text)
            .child(status_mark("status-waiting-mark", MarkKind::Waiting { blink: false }, MARK_SIZE, cx))
            .child(text)
            .on_press(cx, |this, window, cx| {
                let entries = this.window_entries(window, cx);
                let oldest = entries
                    .into_iter()
                    .filter(|entry| entry.mark.status == agents::Status::Blocked)
                    .min_by_key(|entry| entry.changed_at);
                if let Some(entry) = oldest {
                    agents::reveal(entry.window, entry.pane, cx);
                }
            })
    }

    /// 这个窗口里有 `count` 个 agent 在干活；点了打开 agent 列表。
    fn render_working_item(&self, count: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = rust_i18n::t!("status.working", count = count).into_owned();
        let open_list = rust_i18n::t!("action.goto_agent").into_owned();
        bar_button("status-working", cx)
            .aria_label(text.clone())
            .aria_description(open_list.clone())
            .tooltip(tooltip(open_list, None))
            .text_color(cx.theme().info)
            .child(status_mark("status-working-mark", MarkKind::Working { spin: true }, MARK_SIZE, cx))
            .child(text)
            .on_press(cx, |this, window, cx| this.goto_agent(&GotoAgent, window, cx))
    }

    fn render_sleep_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let fg_h = cx.theme().foreground;
        let (current, effective) = cx
            .try_global::<Status>()
            .map_or((PreventSleep::Off, false), |status| (status.sleep, status.caffeinate.is_some()));
        let state =
            if effective { rust_i18n::t!("status.sleep_active") } else { rust_i18n::t!("status.sleep_inactive") };
        // 先画好标题：下面各项的闭包要借着 `cx`。
        let header = popover_header(
            None,
            rust_i18n::t!("status.sleep_title").into_owned(),
            format!("{} · {state}", sleep_label(current)),
            cx,
        );
        let options = [
            (PreventSleep::On, "status.sleep_on_detail"),
            (PreventSleep::Agent, "status.sleep_agent_detail"),
            (PreventSleep::Off, "status.sleep_off_detail"),
        ]
        .into_iter()
        .enumerate()
        .map(|(ix, (mode, detail))| {
            let selected = mode == current;
            div()
                .id(("sleep-mode", ix))
                .role(Role::RadioButton)
                .aria_label(sleep_label(mode))
                .aria_description(rust_i18n::t!(detail))
                .aria_toggled(selected.into())
                .mx(px(6.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(6.))
                .flex()
                .gap(px(8.))
                .when(selected, |row| row.bg(cx.theme().popover_selected))
                .hover(|row| row.bg(cx.theme().popover_hover))
                .child(
                    div()
                        .flex_none()
                        .w(px(8.))
                        .h(scaled(16.))
                        .flex()
                        .items_center()
                        .children(selected.then(|| div().size(px(6.)).rounded_full().bg(fg_h))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().font_weight(FontWeight::MEDIUM).child(sleep_label(mode)))
                        .child(
                            div()
                                .text_size(FontSize::Small)
                                .text_color(cx.theme().muted_foreground)
                                .child(rust_i18n::t!(detail).into_owned()),
                        ),
                )
                .on_press_down(cx, move |this, _, cx| {
                    this.status_popover = None;
                    cx.notify();
                    set_sleep(mode, cx);
                })
        });
        div()
            .w(px(300.))
            .pb(px(6.))
            .flex()
            .flex_col()
            .child(header)
            .child(div().h(px(6.)))
            .child(
                div()
                    .id("sleep-modes")
                    .role(Role::RadioGroup)
                    .aria_label(rust_i18n::t!("status.sleep_title"))
                    .flex()
                    .flex_col()
                    .children(options),
            )
            .into_any_element()
    }

    fn render_resources_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(status) = cx.try_global::<Status>() else { return div().into_any_element() };
        let procs = &status.procs;
        let total = status.total();
        // 各行没有别的标识，按画出来的先后编号。
        let next_row = std::cell::Cell::new(0_usize);
        let row = |name: SharedString, usage: Usage, indent: bool, strong: bool| {
            let n = next_row.replace(next_row.get() + 1);
            div()
                .id(("resource-row", n))
                .aria_static_text(format!("{name} · CPU {} · {}", format_cpu(usage.cpu), format_bytes(usage.memory)))
                .h(scaled(26.))
                .px(px(12.))
                .flex()
                .items_center()
                .when(strong, |row| row.font_weight(FontWeight::SEMIBOLD))
                .child(div().flex_1().min_w_0().truncate().when(indent, |name| name.pl(px(14.))).child(name))
                .child(
                    div()
                        .flex_none()
                        .w(scaled(CPU_WIDTH))
                        .text_right()
                        .text_color(cx.theme().subtle_foreground)
                        .child(format_cpu(usage.cpu)),
                )
                .child(div().flex_none().w(scaled(MEMORY_WIDTH)).text_right().child(format_bytes(usage.memory)))
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        for workspace in &self.workspaces {
            let terminals: Vec<_> = workspace
                .tabs
                .iter()
                .flat_map(|tab| tab.panes.values())
                // 只量得到这台电脑上的进程，远端主机上的终端不列，免得一排排 0。
                .filter_map(|(view, _)| {
                    let view = view.read(cx);
                    view.host().is_local().then(|| {
                        let usage = view.local_pid().map_or(Usage::default(), |pid| procs.tree(pid));
                        (SharedString::from(view.title().to_owned()), usage)
                    })
                })
                .collect();
            if terminals.is_empty() {
                continue;
            }
            let sum = terminals.iter().fold(Usage::default(), |sum, (_, usage)| sum + *usage);
            rows.push(row(workspace.name.clone(), sum, false, true).into_any_element());
            rows.extend(terminals.into_iter().map(|(title, usage)| row(title, usage, true, false).into_any_element()));
        }
        if rows.is_empty() {
            rows.push(empty_note(rust_i18n::t!("status.no_terminals").into_owned(), cx).into_any_element());
        }
        let app = std::process::id();
        let helpers = procs.helpers().into_iter().map(|(helper, pid)| {
            let key = match helper {
                Helper::Speech => "status.speech",
                Helper::Screen => "status.screen",
            };
            (rust_i18n::t!(key).into_owned(), pid)
        });
        let own: Vec<_> = std::iter::once((rust_i18n::t!("status.app").into_owned(), app))
            .chain(status.host().map(|host| (rust_i18n::t!("status.host").into_owned(), host)))
            .chain(helpers)
            .map(|(name, pid)| (SharedString::from(name), procs.one(pid)))
            .collect();
        let own_sum = own.iter().fold(Usage::default(), |sum, (_, usage)| sum + *usage);
        rows.push(div().h(px(1.)).my(px(4.)).bg(cx.theme().border).into_any_element());
        rows.push(row("Runode".into(), own_sum, false, true).into_any_element());
        rows.extend(own.into_iter().map(|(name, usage)| row(name, usage, true, false).into_any_element()));
        let columns = div()
            .h(scaled(24.))
            .px(px(12.))
            .flex()
            .items_center()
            .text_size(FontSize::Small)
            .text_color(cx.theme().muted_foreground)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().child(rust_i18n::t!("status.name").into_owned()))
            .child(div().flex_none().w(scaled(CPU_WIDTH)).text_right().child("CPU"))
            .child(
                div()
                    .flex_none()
                    .w(scaled(MEMORY_WIDTH))
                    .text_right()
                    .child(rust_i18n::t!("status.memory").into_owned()),
            );
        div()
            .w(px(400.))
            .flex()
            .flex_col()
            .child(popover_header(
                Some(MEMORY_ICON),
                rust_i18n::t!("status.resources_title").into_owned(),
                format!("{} · {}", format_cpu(total.cpu), format_bytes(total.memory)),
                cx,
            ))
            .child(columns)
            .child(div().id("resources-rows").max_h(px(420.)).py(px(4.)).overflow_y_scroll().children(rows))
            .into_any_element()
    }

    /// 端口浮层里当前工作区所在的远端主机 `host` 那一节：标题和那台机器上在监听的端口，点了转到本机再打开，
    /// 转着的写出本机的端口、能停掉。
    fn render_remote_ports(&self, host: &HostId, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let subtle = cx.theme().subtle_foreground;
        let hover_bg = cx.theme().popover_hover;
        let ports = cx.try_global::<Status>().and_then(|status| status.remote_ports.get(host).cloned());
        let forwarded = hosts::forward::forwarded(host);
        let title =
            rust_i18n::t!("status.remote_ports", host = crate::remote_hosts::display_name(host, cx)).into_owned();
        let mut rows = vec![
            heading("remote-ports", 3, title)
                .h(scaled(26.))
                .mx(px(6.))
                .px(px(8.))
                .flex()
                .items_center()
                .text_color(cx.theme().muted_foreground)
                .into_any_element(),
        ];
        let ports = ports.unwrap_or_default();
        if ports.is_empty() {
            rows.push(empty_note(rust_i18n::t!("status.no_remote_ports").into_owned(), cx).into_any_element());
        }
        for port in ports {
            let local = forwarded.iter().find(|(remote, _)| *remote == port.port).map(|&(_, local)| local);
            let to = local.map(|local| rust_i18n::t!("status.forwarded", port = local).into_owned());
            let (number, open_host) = (port.port, host.clone());
            let stop = local.map(|_| {
                let (host, stop_label) = (host.clone(), rust_i18n::t!("status.stop_forward").into_owned());
                Button::new(("stop-forward", usize::from(number)), format!("{stop_label} :{number}"))
                    .icon(CLOSE_ICON)
                    .with_size(ButtonSize::IconXs)
                    .tooltip(tooltip(stop_label, None))
                    // 按下就办、不往外传：外面的端口行按下就转发并打开。
                    .on_press_down(cx, move |_, _, cx| stop_remote_port(host.clone(), number, cx))
            });
            rows.push(
                port_row("remote-port", &port, to.as_deref(), subtle, hover_bg, move |cx| {
                    open_remote_port(open_host.clone(), number, cx)
                })
                .children(to.map(|to| div().flex_none().text_color(cx.theme().muted_foreground).child(to)))
                .children(stop)
                .into_any_element(),
            );
        }
        rows.push(div().h(px(1.)).my(px(4.)).bg(cx.theme().border).into_any_element());
        rows
    }

    fn render_ports_popover(&self, external_open: bool, cx: &mut Context<Self>) -> AnyElement {
        let subtle = cx.theme().subtle_foreground;
        let host = self.workspace().host.clone();
        let remote = if host.is_local() { Vec::new() } else { self.render_remote_ports(&host, cx) };
        let Some(status) = cx.try_global::<Status>() else { return div().into_any_element() };
        // 这个窗口里的终端在哪个 workspace；别的窗口里的终端监听的端口不写 workspace。
        let names: HashMap<u32, SharedString> = self
            .workspaces
            .iter()
            .flat_map(|workspace| {
                workspace.tabs.iter().flat_map(|tab| tab.panes.values()).map(move |(view, _)| (view, workspace))
            })
            .filter_map(|(view, workspace)| Some((view.read(cx).local_pid()?, workspace.name.clone())))
            .collect();
        let (ours, external) = status.split_ports();
        let hover_bg = cx.theme().popover_hover;
        let view = cx.entity().downgrade();
        let local_row = |id: &'static str, port: &Port, workspace: Option<SharedString>| {
            let url = format!("http://localhost:{}", port.port);
            port_row(id, port, workspace.as_deref(), subtle, hover_bg, move |cx| cx.open_url(&url)).children(
                workspace.map(|name| {
                    div().flex_none().max_w(px(120.)).truncate().text_color(cx.theme().muted_foreground).child(name)
                }),
            )
        };
        let mut body: Vec<AnyElement> = ours
            .iter()
            .map(|(port, owner)| local_row("port", port, names.get(owner).cloned()).into_any_element())
            .collect();
        if body.is_empty() {
            body.push(empty_note(rust_i18n::t!("status.no_ports").into_owned(), cx).into_any_element());
        }
        let external_header = div()
            .id("external-ports")
            .role(Role::Button)
            .aria_label(rust_i18n::t!("status.external_ports"))
            .aria_description(external.len().to_string())
            .aria_expanded(external_open)
            .h(scaled(28.))
            .mx(px(6.))
            .px(px(6.))
            .rounded(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .hover(|row| row.bg(hover_bg))
            .child(
                svg()
                    .path(if external_open { CHEVRON_DOWN_ICON } else { CHEVRON_RIGHT_ICON })
                    .size(px(12.))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().flex_1().child(rust_i18n::t!("status.external_ports").into_owned()))
            .child(div().text_color(cx.theme().muted_foreground).child(external.len().to_string()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.status_popover = Some(StatusPopover::Ports { external: !external_open });
                    cx.notify();
                }),
            )
            // `status` 借着 `cx`，用不了 `PressDown`。
            .on_a11y_press(view, move |this, _, cx| {
                this.status_popover = Some(StatusPopover::Ports { external: !external_open });
                cx.notify();
            });
        let external_rows =
            external.iter().filter(|_| external_open).map(|port| local_row("external-port", port, None));
        div()
            .w(px(340.))
            .flex()
            .flex_col()
            .child(popover_header(
                Some(PLUG_ICON),
                rust_i18n::t!("status.ports_title").into_owned(),
                rust_i18n::t!("status.ports_summary", ours = ours.len(), external = external.len()).into_owned(),
                cx,
            ))
            .child(
                div()
                    .id("ports-rows")
                    .max_h(px(420.))
                    .py(px(4.))
                    .overflow_y_scroll()
                    .children(remote)
                    .children(body)
                    .child(div().h(px(1.)).my(px(4.)).bg(cx.theme().border))
                    .child(external_header)
                    .children(external_rows),
            )
            .into_any_element()
    }
}

/// 状态栏上能点的一块：按钮的角色、大小和悬停的底色，名字和点了做什么由调用方加。
fn bar_button(id: &'static str, cx: &App) -> Stateful<Div> {
    let hover = cx.theme().mix(0.10);
    div()
        .id(id)
        .role(Role::Button)
        .flex_none()
        .h(px(ITEM_HEIGHT))
        .px(px(ITEM_PADDING))
        .rounded(px(6.))
        .flex()
        .items_center()
        .gap(px(ITEM_GAP))
        .cursor_pointer()
        .hover(move |item| item.bg(hover))
}

/// 等你回答和在干活的各有几个。
fn agent_counts(marks: impl Iterator<Item = AgentStatus>) -> (usize, usize) {
    marks.fold((0, 0), |(waiting, working), status| match status {
        AgentStatus::Blocked => (waiting + 1, working),
        AgentStatus::Working => (waiting, working + 1),
        AgentStatus::Done | AgentStatus::Idle => (waiting, working),
    })
}

fn sleep_label(mode: PreventSleep) -> String {
    let key = match mode {
        PreventSleep::On => "status.sleep_on",
        PreventSleep::Agent => "status.sleep_agent",
        PreventSleep::Off => "status.sleep_off",
    };
    rust_i18n::t!(key).into_owned()
}

/// 端口浮层里的一行：端口号和在监听它的命令，按下时 `open`。`note` 是这一行另外要说的（在哪个 workspace、转到了
/// 哪个端口），只报给辅助工具，画出来由调用方接在后面。
fn port_row(
    id: &'static str,
    port: &Port,
    note: Option<&str>,
    subtle: Hsla,
    hover_bg: Hsla,
    open: impl Fn(&mut App) + Clone + 'static,
) -> Stateful<Div> {
    let number = format!(":{}", port.port);
    let label = [Some(number.as_str()), Some(port.command.as_str()), note];
    let a11y_open = open.clone();
    div()
        .id((id, usize::from(port.port)))
        .role(Role::Link)
        .aria_label(label.into_iter().flatten().collect::<Vec<_>>().join(" · "))
        .aria_description(rust_i18n::t!("status.open_port"))
        .h(scaled(26.))
        .mx(px(6.))
        .px(px(8.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(hover_bg))
        .tooltip(tooltip(rust_i18n::t!("status.open_port"), None))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            open(cx);
        })
        .on_a11y_action(AccessibleAction::Click, move |_, _, cx| a11y_open(cx))
        .child(div().flex_none().w(scaled(52.)).font_weight(FontWeight::MEDIUM).child(number))
        .child(div().flex_1().min_w_0().truncate().text_color(subtle).child(port.command.clone()))
}

/// 浮层里没有内容时居中的一句说明。
fn empty_note(text: String, cx: &App) -> Stateful<Div> {
    div()
        .id("empty-note")
        .aria_static_text(text.clone())
        .h(scaled(40.))
        .flex()
        .items_center()
        .justify_center()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// 浮层顶上的一行：图标和标题在左，`detail` 淡淡地写在右边，下面一条分隔线。
fn popover_header(icon: Option<&'static str>, title: String, detail: String, cx: &App) -> Stateful<Div> {
    div()
        .id("popover-header")
        .role(Role::Heading)
        .aria_label(title.clone())
        .aria_description(detail.clone())
        .h(scaled(36.))
        .px(px(12.))
        .flex()
        .items_center()
        .gap(px(8.))
        .border_b_1()
        .border_color(cx.theme().border)
        .children(icon.map(|icon| svg().flex_none().path(icon).size(px(14.)).text_color(cx.theme().subtle_foreground)))
        .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(div().flex_none().text_color(cx.theme().muted_foreground).child(detail))
}

/// 显示或隐藏 `item` 之后 `status-bar-hidden` 要写回的各行：`written` 是 runode 配置文件里原来写的，`hidden`
/// 是各层叠出来的。写成一行、逗号隔开，按 `config::clear_first` 先清掉下面一层加的，不然 Ghostty 的配置里也写了的
/// 那一块取消不掉。
pub(crate) fn hidden_lines(written: &[String], hidden: &[StatusItem], item: StatusItem) -> Vec<String> {
    let current: Vec<String> = hidden.iter().map(|item| item.name().to_owned()).collect();
    let mut hidden = hidden.to_vec();
    match hidden.iter().position(|other| *other == item) {
        Some(ix) => {
            hidden.remove(ix);
        }
        None => hidden.push(item),
    }
    let values = if hidden.is_empty() {
        Vec::new()
    } else {
        vec![hidden.iter().map(|item| item.name()).collect::<Vec<_>>().join(", ")]
    };
    crate::config::clear_first(written, &current, values)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 右键菜单里取消隐藏的一块在 Ghostty 和 runode 的配置文件里都写了时，先写一行空值清掉 Ghostty 那一层的，
    /// 取消最后一块时只剩这一行空值；只是再藏一块时不清。
    #[test]
    fn toggling_an_item_clears_the_lower_layer_when_showing_it() {
        let lines = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        let (a, b) = (StatusItem::ALL[0], StatusItem::ALL[1]);
        assert_eq!(hidden_lines(&lines(&[a.name()]), &[a], a), lines(&[""]));
        assert_eq!(hidden_lines(&lines(&[a.name()]), &[a, b], a), lines(&["", b.name()]));
        assert_eq!(hidden_lines(&[], &[a], b), lines(&[&format!("{}, {}", a.name(), b.name())]));
    }

    #[test]
    fn bytes_switch_to_gigabytes() {
        assert_eq!(format_bytes(875 * 1024 * 1024 + 400 * 1024), "875.4 MB");
        assert_eq!(format_bytes(1280 * 1024 * 1024), "1.25 GB");
    }

    #[test]
    fn agent_counts_split_waiting_and_working() {
        use AgentStatus::{Blocked, Done, Idle, Working};
        assert_eq!(agent_counts([Blocked, Working, Done, Blocked, Idle, Working, Working].into_iter()), (2, 3));
        assert_eq!(agent_counts([Done, Idle].into_iter()), (0, 0));
        assert_eq!(agent_counts(std::iter::empty()), (0, 0));
    }
}
