//! 容器页里自带的 Docker 引擎：没启用时的介绍，下载、启动和停着时的说明，在跑时顶上的停止和设置按钮，以及开它的
//! Kubernetes。

use gpui::{Action, AnyElement, App, Context, FontWeight, Role, Toggled, Window, div, prelude::*, px, relative};
use runode_types::{
    container::{Engine, EngineId, EngineKind},
    engine::{CONTEXT, Download, EngineCommand, EnginePhase, EngineSettings, EngineStatus, OwnEngine, RefusedPort},
};

use super::{ContainersEvent, ContainersPage, sections, view::icon_button};
use crate::{
    dictation::format_size,
    i18n::tr,
    own_engine,
    ui::{
        a11y::{Press as _, StaticText as _},
        button::{Button, ButtonSize, ButtonVariant},
        checkbox::Checkbox,
        font_size::{FontSize, scaled},
        icons::{SETTINGS_ICON, STOP_ICON},
        theme::ActiveTheme as _,
        tooltip::tooltip,
    },
};

/// 引擎的菜单里选了看怎么启用自带的引擎。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub(super) struct IntroduceEngine;

/// 引擎的菜单里选了开自带的 Kubernetes。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub(super) struct EnableKubernetes;

/// 自带的引擎影响引擎列表的那几样，变了要重新找一遍引擎。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Situation {
    enabled: bool,
    phase: EnginePhase,
    /// 设置里开着 k3s。
    wants_kubernetes: bool,
    /// k3s 能连了。
    kubernetes: bool,
}

pub(super) fn own_id(kind: EngineKind) -> EngineId {
    EngineId { kind, context: CONTEXT.into() }
}

/// 界面上怎么称呼一个引擎：自带的写成名字，别的写 context。
pub(super) fn name(engine: &Engine) -> String {
    if engine.id.context == CONTEXT { tr("containers.own.name") } else { engine.id.context.clone() }
}

/// 找到的引擎 `engines` 照自带的那个的情况补齐：启用了、还没下载完时没有它的 context，也列出来，好看进度；没开的
/// 不列。
fn fit(engines: &mut Vec<Engine>, enabled: bool, wants_kubernetes: bool) {
    for (kind, wanted) in [(EngineKind::Docker, enabled), (EngineKind::Kubernetes, enabled && wants_kubernetes)] {
        let id = own_id(kind);
        let listed = engines.iter().any(|engine| engine.id == id);
        if listed && !wanted {
            engines.retain(|engine| engine.id != id);
        } else if wanted && !listed {
            engines.push(Engine { id, endpoint: String::new(), current: false });
        }
    }
}

impl ContainersPage {
    pub(super) fn own_engine<'a>(&self, cx: &'a App) -> Option<&'a OwnEngine> {
        self.own.read(cx).engine()
    }

    /// 现在看的是自带的引擎。
    pub(super) fn shows_own(&self) -> bool {
        self.engine().is_some_and(|engine| engine.id.context == CONTEXT)
    }

    /// 自带的引擎有了变化：启用了就换过去看它，它的 context 多了少了、能连了就重新找一遍引擎。
    pub(super) fn own_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(own) = self.own_engine(cx) else { return };
        let now = Situation {
            enabled: own.enabled,
            phase: own.status.phase,
            wants_kubernetes: own.settings.kubernetes,
            kubernetes: own.status.kubernetes,
        };
        let Some(before) = self.own_found.replace(now) else {
            self.fit_own(cx);
            return;
        };
        if before == now {
            return;
        }
        if before.enabled != now.enabled {
            cx.emit(ContainersEvent::EnginesChanged);
            self.introducing = false;
            if now.enabled {
                self.show_own(EngineKind::Docker, cx);
            }
        }
        self.fit_own(cx);
        self.find_engines(cx);
    }

    /// 换到自带的引擎。
    fn show_own(&mut self, kind: EngineKind, cx: &mut Context<Self>) {
        if self.section.engine() != kind {
            self.section = sections(kind)[0];
        }
        self.picked.insert(kind, own_id(kind));
        self.fit_own(cx);
        self.follow(cx);
    }

    pub(super) fn fit_own(&mut self, cx: &mut Context<Self>) {
        let own = self.own_engine(cx).map(|own| (own.enabled, own.settings.kubernetes));
        if let (Some(Ok(engines)), Some((enabled, kubernetes))) = (&mut self.engines, own) {
            fit(&mut engines.engines, enabled, kubernetes);
        }
    }

    fn command_own(&mut self, command: EngineCommand, cx: &mut Context<Self>) {
        self.own.update(cx, |own, cx| own.command(command, cx));
    }

    pub(super) fn introduce_own(&mut self, _: &IntroduceEngine, _: &mut Window, cx: &mut Context<Self>) {
        self.introducing = true;
        cx.notify();
    }

    pub(super) fn enable_kubernetes(&mut self, _: &EnableKubernetes, _: &mut Window, cx: &mut Context<Self>) {
        self.own.update(cx, |own, cx| own.set(|settings| settings.kubernetes = true, cx));
        self.show_own(EngineKind::Kubernetes, cx);
    }

    /// 停下自带的引擎，有容器在跑时先问。
    fn stop_own(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let running = self.own_engine(cx).map_or(0, |own| own.status.containers);
        if running == 0 {
            self.command_own(EngineCommand::Stop, cx);
            return;
        }
        let detail = rust_i18n::t!("containers.own.stop_detail", count = running);
        let answer = self.ask_user(&tr("containers.own.stop_title"), &detail, tr("containers.own.stop"), window, cx);
        cx.spawn(async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update(cx, |this, cx| this.command_own(EngineCommand::Stop, cx)).ok();
            }
        })
        .detach();
    }

    /// 自带的引擎占住整页时的内容：介绍、下载、启动，或者停着；它在跑、或者看的是别的引擎时为空。
    pub(super) fn render_own(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let own = self.own_engine(cx)?.clone();
        if !own.enabled {
            return (self.introducing || self.engines().is_empty()).then(|| self.render_introduction(&own, cx));
        }
        if !self.shows_own() {
            return None;
        }
        let status = &own.status;
        let kubernetes = self.section.engine() == EngineKind::Kubernetes;
        let ready = status.phase == EnginePhase::On && (status.kubernetes || !kubernetes);
        (!ready).then(|| self.render_waiting(status, kubernetes, cx))
    }

    /// 自带的引擎是什么、要下载多少，勾选和启用的按钮。
    fn render_introduction(&self, own: &OwnEngine, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let enabling = matches!(self.own.read(cx).doing(), Some(EngineCommand::Enable { .. }));
        let failure = self.own.read(cx).failure().map(str::to_owned);
        // 没有别的引擎可连时，docker 命令默认连它才用得上。
        let current = self
            .make_default
            .unwrap_or_else(|| !self.engines().iter().any(|engine| engine.id.kind == EngineKind::Docker));
        let detail = tr("containers.own.intro");
        let detail = match own.settings.idle_minutes {
            0 => detail,
            minutes => format!("{detail}{}", rust_i18n::t!("containers.own.intro_idle", minutes = minutes)),
        };
        let make_default = tr("containers.own.make_default");
        let checkbox = Checkbox::new("containers-own-default", make_default.clone(), Toggled::from(current))
            .label(make_default)
            .cursor_pointer()
            .on_press(cx, move |this, _, cx| {
                this.make_default = Some(!current);
                cx.notify();
            });
        let label = tr(if enabling { "containers.own.enabling" } else { "containers.own.enable" });
        let enable = Button::new("containers-own-enable", label)
            .variant(ButtonVariant::Default)
            .disabled(enabling)
            .when(!enabling, |button| {
                button.cursor_pointer().on_press(cx, move |this, _, cx| {
                    this.command_own(EngineCommand::Enable { current: Some(current) }, cx)
                })
            });
        let back = self.introducing.then(|| {
            Button::new("containers-own-back", tr("containers.own.not_now"))
                .variant(ButtonVariant::Ghost)
                .cursor_pointer()
                .on_press(cx, |this, _, cx| {
                    this.introducing = false;
                    cx.notify();
                })
        });
        let size = (own.to_download > 0).then(|| {
            let text = rust_i18n::t!("containers.own.download_size", size = format_size(own.to_download)).into_owned();
            div()
                .id("containers-own-size")
                .aria_static_text(text.clone())
                .text_size(FontSize::Small)
                .text_color(muted)
                .child(text)
        });
        self.render_notice("containers-own", tr("containers.own.title"), Some(detail), failure, cx)
            .child(checkbox)
            .child(div().flex().gap(px(8.)).child(enable).children(back))
            .children(size)
            .into_any_element()
    }

    /// 自带的引擎（`kubernetes` 时是它的 k3s）还不能用：停着，或者正在下载、启动、停下。
    fn render_waiting(&self, status: &EngineStatus, kubernetes: bool, cx: &mut Context<Self>) -> AnyElement {
        if let Some(download) = status.download {
            // 引擎已经在跑时，下的只会是 k3s。
            let on = status.phase == EnginePhase::On;
            let label = if on { "containers.own.downloading_kubernetes" } else { "containers.own.downloading" };
            return self.render_download(tr(label), download, cx);
        }
        let start = |id: &'static str, key: &str, cx: &mut Context<Self>| {
            let label = tr(key);
            Button::new(id, label)
                .variant(ButtonVariant::Default)
                .cursor_pointer()
                .on_press(cx, |this, _, cx| this.command_own(EngineCommand::Start, cx))
        };
        let failure = self.own.read(cx).failure().map(str::to_owned);
        let title = match status.phase {
            EnginePhase::Stopping => "containers.own.stopping",
            EnginePhase::Starting => "containers.own.starting",
            EnginePhase::On if kubernetes => match &status.kubernetes_problem {
                Some(problem) => {
                    let title = tr("containers.own.kubernetes_failed");
                    let notice = self.render_notice("containers-own", title, None, Some(problem.clone()), cx);
                    return notice.into_any_element();
                }
                None => "containers.own.kubernetes_starting",
            },
            EnginePhase::Off | EnginePhase::On => {
                let problem = status.problem.clone().or(failure);
                let failed = problem.is_some();
                let (title, detail, button) = if failed {
                    ("containers.own.failed", None, "containers.retry")
                } else {
                    ("containers.own.stopped", Some(tr("containers.own.stopped_detail")), "containers.own.start")
                };
                return self
                    .render_notice("containers-own", tr(title), detail, problem, cx)
                    .child(start("containers-own-start", button, cx))
                    .into_any_element();
            }
        };
        self.render_notice("containers-own", tr(title), None, None, cx).into_any_element()
    }

    fn render_download(&self, label: String, download: Download, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let value = format!("{} / {}", format_size(download.got), format_size(download.total));
        let used = (download.got as f32 / download.total.max(1) as f32).clamp(0., 1.);
        let bar = div()
            .id("containers-own-progress")
            .role(Role::ProgressIndicator)
            .aria_label(label.clone())
            .aria_value(value.clone())
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(1.)
            .aria_numeric_value(f64::from(used))
            .w(scaled(320.))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(12.))
                    .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(label))
                    .child(div().flex_none().text_color(theme.muted_foreground).child(value)),
            )
            .child(
                div()
                    .h(px(4.))
                    .rounded_full()
                    .bg(theme.mix(0.12))
                    .child(div().h_full().w(relative(used)).rounded_full().bg(theme.primary)),
            );
        div().size_full().flex().items_center().justify_center().p(px(24.)).child(bar).into_any_element()
    }

    /// 看着自带的引擎时，顶上的停止和设置。
    pub(super) fn render_own_controls(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let on = self.own_engine(cx).filter(|_| self.shows_own())?.status.phase == EnginePhase::On;
        let stop = on.then(|| {
            icon_button("containers-own-stop", STOP_ICON, tr("containers.own.stop"))
                .on_press(cx, |this, window, cx| this.stop_own(window, cx))
        });
        // 设置页管的是这台电脑。
        let settings = self.computer.host.is_local().then(|| {
            icon_button("containers-own-settings", SETTINGS_ICON, tr("containers.own.settings"))
                .on_press(cx, |_, _, cx| cx.emit(ContainersEvent::OpenSettings))
        });
        Some(div().flex_none().flex().gap(px(2.)).children(stop).children(settings))
    }

    /// 自带的引擎有话要说：有的端口开不了，用户的 docker 或 kubectl 找不到它，或者上一件事没办成。
    pub(super) fn own_trouble(&self, cx: &App) -> Option<String> {
        let own = self.own_engine(cx).filter(|own| own.enabled && self.shows_own())?;
        let status = &own.status;
        let unlinked = [("docker", &status.docker_unlinked), ("kubectl", &status.kubectl_unlinked)];
        let unlinked =
            unlinked.into_iter().filter_map(|(tool, reason)| Some(own_engine::unlinked(tool, reason.as_ref()?)));
        let refused = status.refused.iter().map(refusal);
        let failure = self.own.read(cx).failure().map(str::to_owned);
        let text = failure.into_iter().chain(unlinked).chain(refused).collect::<Vec<_>>().join("\n");
        (!text.is_empty() && self.dismissed.as_ref() != Some(&text)).then_some(text)
    }

    /// 完整 id 是 `id`、或者以它开头的容器的本地域名，各带点开时的网址（`domain_url`）。只在引擎所在的那台电脑上解析
    /// 得到，看的不是这台电脑自带的引擎时为空。
    pub(super) fn domains(&self, id: &str, cx: &App) -> Vec<(String, Option<String>)> {
        let own = self.own_engine(cx).filter(|_| self.computer.host.is_local() && self.shows_own());
        let sites = own.into_iter().flat_map(|own| own.status.sites.iter().map(|site| (site, own.domains_set_up)));
        sites
            .filter(|(site, _)| site.container.starts_with(id))
            .map(|(site, set_up)| (site.domain.clone(), domain_url(&site.domain, set_up)))
            .collect()
    }

    /// 请用户同意用本地域名的按钮，办好了的为空。
    pub(super) fn render_set_up_domains(&self, cx: &mut Context<Self>) -> Option<Button> {
        self.own_engine(cx).filter(|own| !own.domains_set_up)?;
        let doing = self.own.read(cx).doing();
        let label = own_engine::set_up_domains_label(doing);
        let hint = tr(if cfg!(windows) { "containers.domains.enable_hint" } else { "containers.domains.trust_hint" });
        let button = Button::new("container-domains-set-up", label)
            .variant(ButtonVariant::Outline)
            .with_size(ButtonSize::Sm)
            .disabled(doing.is_some())
            .tooltip(tooltip(hint, None));
        Some(button.when(doing.is_none(), |button| {
            button.cursor_pointer().on_press(cx, |this, _, cx| this.command_own(EngineCommand::SetUpDomains, cx))
        }))
    }

    pub(super) fn dismiss_own_trouble(&mut self, cx: &mut Context<Self>) {
        self.dismissed = self.own_trouble(cx).or(self.dismissed.take());
        self.own.update(cx, |own, cx| own.dismiss(cx));
    }

    /// 自带的引擎启用着、没开 Kubernetes。
    pub(super) fn lacks_kubernetes(&self, cx: &App) -> bool {
        self.own_engine(cx).is_some_and(|own| {
            let EngineSettings { kubernetes, .. } = own.settings;
            own.enabled && !kubernetes
        })
    }
}

/// 端口开不了，写给用户看。
fn refusal(refused: &RefusedPort) -> String {
    let RefusedPort { port, reason, domains, .. } = refused;
    let scheme = if *port == 443 { "https" } else { "http" };
    match (reason, domains) {
        // 解析域名的。
        (Some(reason), true) if *port == 53 => rust_i18n::t!("containers.own.lookup_refused", reason = reason),
        (None, true) if *port == 53 => rust_i18n::t!("containers.own.lookup_taken"),
        (Some(reason), false) => rust_i18n::t!("containers.own.port_refused", port = port, reason = reason),
        (None, false) => rust_i18n::t!("containers.own.port_taken", port = port),
        (Some(reason), true) => {
            rust_i18n::t!("containers.own.domains_refused", port = port, scheme = scheme, reason = reason)
        }
        (None, true) => rust_i18n::t!("containers.own.domains_taken", port = port, scheme = scheme),
    }
    .into_owned()
}

/// 点开本地域名 `domain` 的网址；这台电脑还解析不到它时为空。
fn domain_url(domain: &str, set_up: bool) -> Option<String> {
    match (set_up, cfg!(windows)) {
        (true, _) => Some(format!("https://{domain}")),
        (false, false) => Some(format!("http://{domain}")),
        (false, true) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_own_engine_is_listed_exactly_while_it_is_wanted() {
        let theirs = Engine {
            id: EngineId { kind: EngineKind::Docker, context: "desktop".into() },
            endpoint: "unix:///desktop.sock".into(),
            current: true,
        };
        let ids = |engines: &[Engine]| engines.iter().map(|engine| engine.id.clone()).collect::<Vec<_>>();
        let (docker, kubernetes) = (own_id(EngineKind::Docker), own_id(EngineKind::Kubernetes));

        let mut engines = vec![theirs.clone()];
        fit(&mut engines, true, false);
        assert_eq!(ids(&engines), [theirs.id.clone(), docker.clone()]);
        fit(&mut engines, true, true);
        fit(&mut engines, true, true);
        assert_eq!(ids(&engines), [theirs.id.clone(), docker.clone(), kubernetes]);
        fit(&mut engines, true, false);
        assert_eq!(ids(&engines), [theirs.id.clone(), docker]);
        fit(&mut engines, false, true);
        assert_eq!(ids(&engines), [theirs.id]);
    }

    #[test]
    fn a_port_only_domains_need_does_not_sound_like_a_broken_container() {
        let refused = |port, domains| refusal(&RefusedPort { port, udp: false, reason: None, domains });
        assert_eq!(refused(80, false), rust_i18n::t!("containers.own.port_taken", port = 80));
        assert_eq!(refused(80, true), rust_i18n::t!("containers.own.domains_taken", port = 80, scheme = "http"));
        assert_eq!(refused(443, true), rust_i18n::t!("containers.own.domains_taken", port = 443, scheme = "https"));
        assert_eq!(refused(53, true), rust_i18n::t!("containers.own.lookup_taken"));
    }
}
