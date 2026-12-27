//! 容器页：这台电脑上自带的 Docker 引擎，启用停用、开 Kubernetes、限制它用多少，以及删掉它。设置存在引擎自己的目录里，
//! 经宿主改，和命令行的 `runode engine` 是同一份，所以不进配置文件。

use gpui::{App, Context, Div, PromptButton, PromptLevel, Window, div, prelude::*, px};
use runode_types::engine::{DOMAIN, EngineCommand, EnginePhase, EngineSettings, OwnEngine};

use super::{
    SettingsView,
    controls::{Press as _, row},
};
use crate::{
    dictation::format_size,
    host_client::hosts::HostId,
    i18n::tr,
    own_engine,
    ui::{
        a11y::{Disable as _, StaticText as _, static_text},
        button::{Button, ButtonSize, ButtonVariant},
        font_size::scaled,
        icons::{MINUS_ICON, PLUS_ICON},
        switch::Switch,
        theme::Theme,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EngineRow {
    State,
    Kubernetes,
    Domains,
    Cpus,
    Memory,
    Disk,
    Idle,
    Daemon,
    Delete,
}

impl EngineRow {
    fn id(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Kubernetes => "kubernetes",
            Self::Domains => "domains",
            Self::Cpus => "cpus",
            Self::Memory => "memory",
            Self::Disk => "disk",
            Self::Idle => "idle",
            Self::Daemon => "daemon",
            Self::Delete => "delete",
        }
    }

    /// 标题的翻译键。
    pub(super) fn title(self) -> String {
        format!("settings.engine.{}.title", self.id())
    }

    /// 说明的翻译键。
    pub(super) fn hint(self) -> String {
        format!("settings.engine.{}.hint", self.id())
    }

    /// 加减按钮能调到的值，从小到大；不是调数字的行为空。
    fn steps(self, engine: &OwnEngine) -> Vec<u32> {
        let up_to = |steps: &[u32], most: u32| {
            let mut steps: Vec<u32> = steps.iter().copied().filter(|step| *step < most).collect();
            steps.push(most);
            steps
        };
        match self {
            Self::Cpus => up_to(&[1, 2, 4, 6, 8, 10, 12, 16, 20, 24, 32], engine.cpus),
            Self::Memory => up_to(&[2, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256], engine.memory),
            // 装得下现在的东西，还留一些余地：文件系统自己也要占。
            Self::Disk => {
                let sizes = [32, 64, 128, 256, 512, 1024, 2048, 4096].into_iter();
                sizes.filter(|size| u64::from(*size) << 30 > engine.disk_used / 4 * 5).collect()
            }
            // 0 是一直开着，排在最久的后面。
            Self::Idle => vec![1, 5, 15, 30, 60, 0],
            _ => Vec::new(),
        }
    }

    fn value(self, settings: &mut EngineSettings) -> Option<&mut u32> {
        Some(match self {
            Self::Cpus => &mut settings.cpus,
            Self::Memory => &mut settings.memory,
            Self::Disk => &mut settings.disk,
            Self::Idle => &mut settings.idle_minutes,
            _ => return None,
        })
    }

    fn text(self, value: u32) -> String {
        match self {
            Self::Cpus => rust_i18n::t!("settings.engine.cores", count = value).into_owned(),
            Self::Idle if value == 0 => tr("settings.engine.never"),
            Self::Idle => rust_i18n::t!("settings.engine.minutes", count = value).into_owned(),
            _ => format!("{value} GB"),
        }
    }
}

/// 从 `value` 往小、往大各走一步到哪；`steps` 里没有 `value` 时走到离它最近的。0 排在最后。
fn neighbours(steps: &[u32], value: u32) -> (Option<u32>, Option<u32>) {
    let rank = |step: u32| if step == 0 { u32::MAX } else { step };
    let below = steps.iter().copied().filter(|step| rank(*step) < rank(value)).max_by_key(|step| rank(*step));
    let above = steps.iter().copied().filter(|step| rank(*step) > rank(value)).min_by_key(|step| rank(*step));
    (below, above)
}

impl SettingsView {
    fn engine<'a>(&self, cx: &'a App) -> Option<&'a OwnEngine> {
        self.engine.as_ref()?.0.read(cx).engine()
    }

    pub(super) fn engine_enabled(&self, cx: &App) -> bool {
        self.engine(cx).is_some_and(|engine| engine.enabled)
    }

    pub(super) fn render_engine(&mut self, line: EngineRow, theme: &Theme, cx: &mut Context<Self>) -> Div {
        if self.engine.is_none() {
            let watch = own_engine::watch(HostId::Local, crate::window::ask_containers, cx);
            let changed = cx.observe(&watch, |_, _, cx| cx.notify());
            self.engine = Some((watch, changed));
        }
        let title = tr(&line.title());
        let hint = Some(tr(&line.hint()).into());
        let Some(engine) = self.engine(cx).cloned() else {
            let looking = self.engine.as_ref().is_some_and(|(watch, _)| watch.read(cx).is_looking());
            let hint = tr(if looking { "settings.engine.looking" } else { "settings.engine.unsupported" });
            return row(title, Some(hint.into()), div(), None, None, theme);
        };
        match line {
            EngineRow::State => self.render_engine_state(&engine, title, theme, cx),
            EngineRow::Kubernetes => {
                let on = engine.settings.kubernetes;
                let switch = Switch::new("engine-kubernetes", title.clone(), on);
                let switch = self.unless_busy(switch, cx, move |this, _, cx| {
                    this.set_engine(move |settings| settings.kubernetes = !on, cx);
                });
                let status = &engine.status;
                let unlinked = status.kubectl_unlinked.as_ref().map(|it| own_engine::unlinked("kubectl", it));
                row(title, hint, switch, None, status.kubernetes_problem.clone().or(unlinked), theme)
            }
            EngineRow::Domains => self.render_engine_domains(&engine, title, theme, cx),
            EngineRow::Cpus | EngineRow::Memory | EngineRow::Disk | EngineRow::Idle => {
                let hint = match line {
                    EngineRow::Disk => {
                        let used = format_size(engine.disk_used);
                        Some(rust_i18n::t!(line.hint(), used = used).into_owned().into())
                    }
                    _ => hint,
                };
                let unshrunk = engine.unshrunk.filter(|_| line == EngineRow::Disk);
                let problem = unshrunk.map(|size| rust_i18n::t!("settings.engine.unshrunk", size = size).into_owned());
                row(title.clone(), hint, self.render_stepper(line, &engine, &title, theme, cx), None, problem, theme)
            }
            EngineRow::Daemon => {
                let open = Button::new("engine-daemon", tr("settings.engine.edit"))
                    .variant(ButtonVariant::Outline)
                    .aria_label(tr("settings.engine.edit_daemon"))
                    .on_press(cx, |this, _, cx| this.edit_daemon(cx));
                row(title, hint, open, None, self.errors.get(DAEMON_ERROR).cloned(), theme)
            }
            EngineRow::Delete => {
                let delete = Button::new("engine-delete", tr("settings.engine.delete_button"))
                    .variant(ButtonVariant::Outline)
                    .aria_label(title.clone());
                let delete = self.unless_busy(delete, cx, Self::delete_engine);
                row(title, hint, delete, None, None, theme)
            }
        }
    }

    /// 吩咐着一件事时灰掉，否则按下调 `press`。
    fn unless_busy<E: Styled + StatefulInteractiveElement>(
        &self,
        control: E,
        cx: &mut Context<Self>,
        press: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> E {
        let busy = self.engine.as_ref().is_some_and(|(watch, _)| watch.read(cx).doing().is_some());
        if busy { control.opacity(0.5).aria_disabled(true) } else { control.on_press(cx, press) }
    }

    fn render_engine_state(&self, engine: &OwnEngine, title: String, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let status = &engine.status;
        let hint = match (engine.enabled, status.phase, status.download) {
            (_, _, Some(download)) => {
                let (got, total) = (format_size(download.got), format_size(download.total));
                rust_i18n::t!("settings.engine.downloading", got = got, total = total).into_owned()
            }
            (false, _, _) if engine.to_download > 0 => {
                let size = format_size(engine.to_download);
                format!("{}{}", tr("settings.engine.state.hint"), rust_i18n::t!("settings.engine.size", size = size))
            }
            (false, _, _) => tr("settings.engine.state.hint"),
            (true, EnginePhase::Off, _) => tr("settings.engine.stopped"),
            (true, EnginePhase::Starting, _) => tr("settings.engine.starting"),
            (true, EnginePhase::On, _) => {
                rust_i18n::t!("settings.engine.running", count = status.containers).into_owned()
            }
            (true, EnginePhase::Stopping, _) => tr("settings.engine.stopping"),
        };
        let failure = self.engine_failure(false, cx);
        let on = engine.enabled;
        let switch = Switch::new("engine-enabled", title.clone(), on);
        let switch = self.unless_busy(switch, cx, move |this, window, cx| {
            if on {
                this.disable_engine(window, cx);
            } else {
                this.command_engine(EngineCommand::Enable { current: None }, cx);
            }
        });
        let unlinked = status.docker_unlinked.as_ref().map(|it| own_engine::unlinked("docker", it));
        row(title, Some(hint.into()), switch, None, failure.or_else(|| status.problem.clone()).or(unlinked), theme)
    }

    /// 上一件事没办成的原因：`domains` 时只要办本地域名的，否则只要别的。
    fn engine_failure(&self, domains: bool, cx: &App) -> Option<String> {
        let watch = self.engine.as_ref()?.0.read(cx);
        let of_domains = watch.failed()? == EngineCommand::SetUpDomains;
        watch.failure().filter(|_| of_domains == domains).map(str::to_owned)
    }

    /// 本地域名怎么用；还没办好时有请用户同意的按钮。
    fn render_engine_domains(&self, engine: &OwnEngine, title: String, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (hint, done) = match (engine.domains_set_up, cfg!(windows)) {
            (true, false) => ("settings.engine.domains.hint", "settings.engine.domains.trusted"),
            (true, true) => ("settings.engine.domains.hint", "settings.engine.domains.enabled"),
            (false, false) => ("settings.engine.domains.hint_trust", ""),
            (false, true) => ("settings.engine.domains.hint_enable", ""),
        };
        let hint = rust_i18n::t!(hint, domain = DOMAIN).into_owned();
        let control = if engine.domains_set_up {
            static_text("engine-domains-done", tr(done)).text_color(theme.muted_foreground).into_any_element()
        } else {
            let doing = self.engine.as_ref().and_then(|(watch, _)| watch.read(cx).doing());
            let label = own_engine::set_up_domains_label(doing);
            let button = Button::new("engine-domains", label).variant(ButtonVariant::Outline);
            let set_up = |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.command_engine(EngineCommand::SetUpDomains, cx);
            };
            self.unless_busy(button, cx, set_up).into_any_element()
        };
        row(title, Some(hint.into()), control, None, self.engine_failure(true, cx), theme)
    }

    /// 减、现在的值、加。
    fn render_stepper(
        &self,
        line: EngineRow,
        engine: &OwnEngine,
        title: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut settings = engine.settings;
        let value = line.value(&mut settings).map_or(0, |value| *value);
        let (less, more) = neighbours(&line.steps(engine), value);
        let step = |key: &'static str, icon, to: Option<u32>, cx: &mut Context<Self>| {
            let label = rust_i18n::t!(format!("settings.engine.{key}"), name = title).into_owned();
            let button = Button::new(format!("engine-{}-{key}", line.id()), label)
                .icon(icon)
                .icon_size(12.)
                .variant(ButtonVariant::Outline)
                .with_size(ButtonSize::Icon);
            match to {
                Some(to) => self.unless_busy(button, cx, move |this, _, cx| {
                    let change = move |settings: &mut EngineSettings| {
                        if let Some(value) = line.value(settings) {
                            *value = to;
                        }
                    };
                    this.set_engine(change, cx);
                }),
                None => button.disabled(true),
            }
        };
        let text = line.text(value);
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(step("less", MINUS_ICON, less, cx))
            .child(
                div()
                    .id(format!("engine-{}-value", line.id()))
                    .aria_static_text(text.clone())
                    .w(scaled(72.))
                    .text_center()
                    .text_color(theme.foreground)
                    .child(text),
            )
            .child(step("more", PLUS_ICON, more, cx))
    }

    fn command_engine(&mut self, command: EngineCommand, cx: &mut Context<Self>) {
        if let Some((watch, _)) = &self.engine {
            watch.update(cx, |watch, cx| watch.command(command, cx));
        }
    }

    fn set_engine(&mut self, change: impl FnOnce(&mut EngineSettings), cx: &mut Context<Self>) {
        if let Some((watch, _)) = &self.engine {
            watch.update(cx, |watch, cx| watch.set(change, cx));
        }
    }

    /// 用系统的编辑器打开 dockerd 的 `daemon.json`，没有就先建一个空的。
    fn edit_daemon(&mut self, cx: &mut Context<Self>) {
        match daemon_file() {
            Ok(file) => {
                self.errors.remove(DAEMON_ERROR);
                cx.open_with_system(&file);
            }
            Err(err) => drop(self.errors.insert(DAEMON_ERROR.into(), err.to_string())),
        }
        cx.notify();
    }

    /// 停用引擎，有容器在跑时先问。
    fn disable_engine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let running = self.engine(cx).map_or(0, |engine| engine.status.containers);
        if running == 0 {
            self.command_engine(EngineCommand::Disable, cx);
            return;
        }
        let detail = rust_i18n::t!("containers.own.stop_detail", count = running);
        self.confirm_engine("disable", &detail, EngineCommand::Disable, window, cx);
    }

    /// 删掉引擎和里面的所有东西，先问。
    fn delete_engine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_engine("delete", &tr("settings.engine.delete_detail"), EngineCommand::Delete, window, cx);
    }

    /// 弹框问 `key` 的那件事，答应了才吩咐 `command`。
    fn confirm_engine(
        &mut self,
        key: &str,
        detail: &str,
        command: EngineCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answers = [
            PromptButton::new(tr(&format!("settings.engine.{key}_button"))),
            PromptButton::cancel(tr("settings.engine.cancel")),
        ];
        let title = tr(&format!("settings.engine.{key}_title"));
        let answer = crate::prompt::show(window, PromptLevel::Warning, &title, Some(detail), &answers, cx);
        cx.spawn(async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update(cx, |this, cx| this.command_engine(command, cx)).ok();
            }
        })
        .detach();
    }
}

const DAEMON_ERROR: &str = "engine-daemon";

#[cfg(any(target_os = "macos", windows))]
fn daemon_file() -> std::io::Result<std::path::PathBuf> {
    crate::engine_process::daemon_file()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn daemon_file() -> std::io::Result<std::path::PathBuf> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        sync::{Arc, Mutex},
    };

    use futures::{FutureExt as _, future::BoxFuture};
    use gpui::TestAppContext;
    use runode_types::{
        container::{ContainerReply, ContainerRequest},
        engine::EngineStatus,
    };

    use super::*;
    use crate::config::AppConfig;

    /// 两个容器在跑的引擎，吩咐过它的都记着。
    static COMMANDS: Mutex<Vec<EngineCommand>> = Mutex::new(Vec::new());

    fn ask(_: HostId, request: ContainerRequest) -> BoxFuture<'static, Result<ContainerReply, String>> {
        let status = EngineStatus { phase: EnginePhase::On, containers: 2, ..EngineStatus::default() };
        let engine = OwnEngine {
            enabled: true,
            settings: EngineSettings::for_computer(10, 18),
            status,
            to_download: 0,
            disk_used: 0,
            unshrunk: None,
            domains_set_up: false,
            cpus: 10,
            memory: 18,
        };
        let reply = match request {
            ContainerRequest::OwnEngine { seen: Some(_) } => return std::future::pending().boxed(),
            ContainerRequest::OwnEngine { seen: None } => ContainerReply::OwnEngine { engine: Some(engine) },
            ContainerRequest::Engine { command: EngineCommand::SetUpDomains } => {
                return std::future::ready(Err("the user said no".to_owned())).boxed();
            }
            ContainerRequest::Engine { command } => {
                COMMANDS.lock().unwrap().push(command);
                ContainerReply::Done
            }
            other => panic!("{other:?}"),
        };
        std::future::ready(Ok(reply)).boxed()
    }

    fn open(cx: &mut TestAppContext) -> (gpui::Entity<SettingsView>, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(AppConfig(Arc::new(runode_config::Config::default())));
            let (black, white) = (runode_types::color::Rgb(0, 0, 0), runode_types::color::Rgb(255, 255, 255));
            cx.set_global(Theme::new(black, white, [black; 16]));
            cx.set_global(crate::ui::font_size::UiFontSize(12.));
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut view = SettingsView::new(|_| HashSet::new(), window, cx);
            let watch = own_engine::watch(HostId::Local, ask, cx);
            let changed = cx.observe(&watch, |_, _, cx| cx.notify());
            view.engine = Some((watch, changed));
            view
        });
        cx.run_until_parked();
        (view, cx)
    }

    /// 没办成的原因写在它自己那一行。
    #[test]
    fn a_refusal_shows_beside_the_local_domains() {
        let cx = &mut TestAppContext::single();
        let (view, cx) = open(cx);
        view.update(cx, |view, cx| view.command_engine(EngineCommand::SetUpDomains, cx));
        cx.run_until_parked();
        let shown = |domains| view.read_with(cx, |view, cx| view.engine_failure(domains, cx));
        assert_eq!((shown(true).as_deref(), shown(false)), (Some("the user said no"), None));
    }

    #[test]
    fn turning_it_off_asks_while_containers_run() {
        let cx = &mut TestAppContext::single();
        let (view, cx) = open(cx);
        for (answer, commands) in
            [("settings.engine.cancel", vec![]), ("settings.engine.disable_button", vec![EngineCommand::Disable])]
        {
            view.update_in(cx, |view, window, cx| view.disable_engine(window, cx));
            cx.run_until_parked();
            let (_, detail) = cx.pending_prompt().expect("a question");
            assert!(detail.contains('2'), "{detail}");
            cx.simulate_prompt_answer(&tr(answer));
            cx.run_until_parked();
            assert_eq!(*COMMANDS.lock().unwrap(), commands);
        }
    }

    #[test]
    fn steps_stay_within_the_computer_and_disks_hold_what_is_on_them() {
        let settings = EngineSettings { cpus: 10, memory: 8, disk: 128, idle_minutes: 5, kubernetes: false };
        let engine = OwnEngine {
            enabled: true,
            settings,
            status: EngineStatus::default(),
            to_download: 0,
            disk_used: 60 << 30,
            unshrunk: None,
            domains_set_up: false,
            cpus: 10,
            memory: 18,
        };
        assert_eq!(EngineRow::Cpus.steps(&engine), [1, 2, 4, 6, 8, 10]);
        assert_eq!(EngineRow::Memory.steps(&engine), [2, 4, 6, 8, 12, 16, 18]);
        assert_eq!(neighbours(&EngineRow::Cpus.steps(&engine), 10), (Some(8), None));
        assert_eq!(neighbours(&EngineRow::Memory.steps(&engine), 9), (Some(8), Some(12)));
        assert_eq!(neighbours(&EngineRow::Disk.steps(&engine), 256), (Some(128), Some(512)));
        assert_eq!(neighbours(&EngineRow::Disk.steps(&engine), 128), (None, Some(256)));
        // 一直开着排在最久的后面。
        assert_eq!(neighbours(&EngineRow::Idle.steps(&engine), 60), (Some(30), Some(0)));
        assert_eq!(neighbours(&EngineRow::Idle.steps(&engine), 0), (Some(60), None));
    }
}
