//! 把铺满窗口的容器页接到窗口上，和标题栏右上角的容器按钮：当前 workspace 所在的主机（本机或 SSH 主机）装了 docker 或
//! kubectl 时才有按钮，有容器在跑时带个绿点（`set_running`），「显示」菜单里一直有。页本身在 `containers_page`：打开时建一个 `ContainersPage`，看的是当前
//! workspace 所在的主机；切到任何一个标签或 workspace、按 Esc 就收起，收起时丢掉。日志和进容器的 shell 开在当前
//! workspace 的新标签里。

use std::{collections::HashMap, time::Duration};

use futures::{FutureExt as _, channel::oneshot, future::BoxFuture};
use gpui::{
    AnyElement, App, Context, Entity, Focusable as _, Global, PromptLevel, Subscription, Window, prelude::*, px,
};
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::{
    container::{ContainerReply, ContainerRequest, WATCH_WAIT_SECS},
    engine::EngineCommand,
    shell::Quoting,
};

use super::{
    Page, ToggleContainers, WindowView, cached_page,
    project::{TOGGLE_HEIGHT, TOGGLE_WIDTH, running_dot},
};
use crate::{
    containers_page::{Computer, ContainersEvent, ContainersPage},
    host_client::hosts::{self, HostId},
    i18n::tr,
    remote_hosts,
    ui::{a11y::PressDown as _, button::Toggle, icons::CONTAINER_ICON, tooltip::tooltip},
};

/// 查和列最多等这么久：管容器的进程没在跑时要先拉起来，引擎在别的机器上时连得慢。
const ASK_TIMEOUT: Duration = Duration::from_secs(40);
/// 启停、删除这些最多等这么久。
const ACT_TIMEOUT: Duration = Duration::from_secs(150);
/// 系统会弹窗请用户同意的事最多等这么久。
const CONSENT_TIMEOUT: Duration = Duration::from_secs(600);

/// 装了 docker 或 kubectl 的主机，和上面有没有容器在跑，整个 app 一份。
#[derive(Default)]
struct Equipped(HashMap<HostId, bool>);

impl Global for Equipped {}

/// 开着的容器页。
pub(super) struct OpenContainers {
    pub(super) view: Entity<ContainersPage>,
    _events: Subscription,
}

/// 在后台查主机 `host` 上装没装 docker 或 kubectl，变了就重画标题栏。
pub(crate) fn find_container_tools(host: HostId, cx: &mut App) {
    if matches!(host, HostId::Paired(_)) {
        return;
    }
    let job = cx.background_spawn({
        let host = host.clone();
        async move {
            // 只看几个文件在不在，不为它拉起管容器的进程。
            if host.is_local() {
                if let Some(path) = crate::container_process::tool_path(&runode_paths::Dirs::from_env()) {
                    runode_containers::set_path(path);
                }
                return Ok(runode_containers::available());
            }
            let programs = ["docker", "kubectl", "k3s"].map(String::from).to_vec();
            let found = hosts::link_of(&host).find_commands(None, programs, ASK_TIMEOUT)?;
            Ok::<_, anyhow::Error>(found.iter().any(Option::is_some))
        }
    });
    cx.spawn(async move |cx| match job.await {
        Ok(equipped) => cx.update(|cx| {
            let known = &mut cx.default_global::<Equipped>().0;
            if known.contains_key(&host) == equipped {
                return;
            }
            if equipped {
                known.insert(host, false);
            } else {
                known.remove(&host);
            }
            cx.refresh_windows();
        }),
        Err(err) => tracing::info!("cannot tell whether {host:?} has docker or kubectl: {err:#}"),
    })
    .detach();
}

/// 主机 `host` 上装了 docker 或 kubectl。
pub(super) fn equipped(host: &HostId, cx: &App) -> bool {
    cx.try_global::<Equipped>().is_some_and(|known| known.0.contains_key(host))
}

/// 记下各主机上有没有容器在跑，变了就重画标题栏。
pub(super) fn set_running<'a>(running: impl IntoIterator<Item = (&'a HostId, bool)>, cx: &mut App) {
    let known = cx.default_global::<Equipped>();
    let mut changed = false;
    for (host, running) in running {
        if let Some(known) = known.0.get_mut(host) {
            changed |= std::mem::replace(known, running) != running;
        }
    }
    if changed {
        cx.refresh_windows();
    }
}

/// 请主机 `host` 上管容器的进程办 `request`。等变化的请求一等就是 `WATCH_WAIT_SECS`，所以各开一个线程，不占着后台
/// 线程池里的。
pub(crate) fn ask(host: HostId, request: ContainerRequest) -> BoxFuture<'static, Result<ContainerReply, String>> {
    let timeout = match &request {
        ContainerRequest::Engine { command: EngineCommand::SetUpDomains | EngineCommand::Delete } => CONSENT_TIMEOUT,
        ContainerRequest::Act { .. } | ContainerRequest::Engine { .. } => ACT_TIMEOUT,
        ContainerRequest::Watch { .. } | ContainerRequest::OwnEngine { .. } => {
            ASK_TIMEOUT + Duration::from_secs(WATCH_WAIT_SECS)
        }
        _ => ASK_TIMEOUT,
    };
    let (tx, rx) = oneshot::channel();
    let job = move || {
        let answer = match hosts::link_of(&host).request(|req| ClientMsg::Containers { req, request }, timeout) {
            Ok(HostMsg::Containers { reply, .. }) => Ok(reply),
            Ok(other) => Err(format!("unexpected answer: {other:?}")),
            Err(err) => Err(format!("{err:#}")),
        };
        // 页面关掉了，没人要这个回话。
        tx.send(answer).ok();
    };
    if let Err(err) = std::thread::Builder::new().name("ask-containers".into()).spawn(job) {
        return async move { Err(err.to_string()) }.boxed();
    }
    async move { rx.await.unwrap_or_else(|_| Err("the request was dropped".into())) }.boxed()
}

impl WindowView {
    pub(super) fn containers_page(&self) -> Option<&OpenContainers> {
        match &self.page {
            Some(Page::Containers(page)) => Some(page),
            _ => None,
        }
    }

    /// 标题栏右上角有容器按钮：当前 workspace 所在的主机装了 docker 或 kubectl。
    pub(super) fn containers_button_shown(&self, cx: &App) -> bool {
        equipped(&self.workspace().host, cx)
    }

    /// 打开或收起容器页。
    pub(super) fn toggle_containers(&mut self, _: &ToggleContainers, window: &mut Window, cx: &mut Context<Self>) {
        if self.containers_page().is_some() {
            self.close_containers(window, cx);
        } else {
            self.show_containers(window, cx);
        }
    }

    /// 打开当前 workspace 所在主机的容器页，焦点给它；配对的电脑看不了，说明改用什么。
    fn show_containers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.workspace().host.clone();
        if matches!(host, HostId::Paired(_)) {
            let (title, detail) = (tr("containers.paired_title"), tr("containers.paired_detail"));
            crate::prompt::tell(window, PromptLevel::Info, &title, &detail, tr("containers.ok"), cx);
            return;
        }
        if !self.leave_pages(window, cx) {
            return;
        }
        self.drop_settings(cx);
        // 刚装好 docker 的，标题栏的按钮也跟着出来。
        find_container_tools(host.clone(), cx);
        let os = remote_hosts::system(&host, cx).unwrap_or_default().to_owned();
        let quoting = if host.is_local() {
            Quoting::of_program(&runode_terminal::pty::default_shell())
        } else {
            Quoting::of_os(&os)
        };
        let name = (!host.is_local()).then(|| remote_hosts::display_name(&host, cx));
        let computer = Computer { host, name, os, quoting };
        let view = cx.new(|cx| ContainersPage::new(computer, ask, window, cx));
        let events = cx.subscribe_in(&view, window, Self::on_containers_event);
        window.focus(&view.focus_handle(cx), cx);
        self.page = Some(Page::Containers(OpenContainers { view, _events: events }));
        cx.notify();
    }

    pub(super) fn close_containers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drop_containers() {
            window.focus(&self.focus_handle(cx), cx);
            cx.notify();
        }
    }

    /// 开着的是容器页时收起它，不动焦点；之前开着时返回真。
    pub(super) fn drop_containers(&mut self) -> bool {
        self.page.take_if(|page| matches!(page, Page::Containers(_))).is_some()
    }

    fn on_containers_event(
        &mut self,
        _: &Entity<ContainersPage>,
        event: &ContainersEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ContainersEvent::Close => self.close_containers(window, cx),
            ContainersEvent::OpenSettings => self.open_engine_settings(window, cx),
            // 自带的引擎启用后下载了 docker，标题栏的按钮跟着出来。
            ContainersEvent::EnginesChanged => find_container_tools(self.workspace().host.clone(), cx),
            ContainersEvent::OpenTerminal { command, run } => {
                let dir = self.workspace().dir.clone();
                let Some(view) = self.spawn_terminal(Some(&dir), window, cx) else { return };
                view.update(cx, |view, cx| {
                    if *run { view.run_command(command.clone(), cx) } else { view.type_command(command.clone(), cx) }
                });
                self.insert_tab(self.workspace().active + 1, view, window, cx);
            }
        }
    }

    /// 容器页开着时窗口的内容，摆法和看板一样。
    pub(super) fn render_containers_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(page) = self.containers_page().map(|page| page.view.clone()) else { return Vec::new() };
        let page = cached_page(page, window);
        self.render_page_body(page, true, window, cx)
    }

    /// 标题栏右上角、命令按钮左边的容器按钮；有容器在跑时图标右上角带个绿点，名字里也说。
    pub(super) fn render_containers_button(&self, cx: &mut Context<Self>) -> Toggle {
        let running = cx.try_global::<Equipped>().and_then(|known| known.0.get(&self.workspace().host));
        let running = running.copied().unwrap_or_default();
        let label = tr(if running { "containers.title_running" } else { "containers.title" });
        Toggle::new("containers", CONTAINER_ICON, label.clone())
            .w(px(TOGGLE_WIDTH))
            .h(px(TOGGLE_HEIGHT))
            .children(running.then(|| running_dot(cx)))
            .tooltip(tooltip(label, Some(&ToggleContainers)))
            .on_press_down(cx, |this, window, cx| this.show_containers(window, cx))
    }
}
