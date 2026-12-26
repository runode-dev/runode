//! 容器页：一台电脑上的 Docker 和 Kubernetes 里有什么、在不在跑，能启停、删除、看日志、进去开 shell、在浏览器里打开
//! 端口。左边挑哪一类，中间是列表，选中一样右边是它的详情；引擎从左上角挑。
//!
//! 数据都从那台电脑的宿主问来（`Ask`）：先列一遍，再一直等着有变化（`ContainerRequest::Watch`），变了重列；页一关就不
//! 再等。选中一个在跑的容器时才量它占多少资源。怎么分组、怎么说在 `items`，画在 `view`，自带的引擎在 `own`。要窗口
//! 办的事经 `ContainersEvent` 交出去。

mod items;
mod own;
mod view;

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use futures::future::BoxFuture;
use gpui::{
    Action, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Global, PromptButton, PromptLevel,
    ScrollHandle, ScrollStrategy, SharedString, Subscription, Task, UniformListScrollHandle, Window, prelude::*,
};
use items::{Act, Address, Item};
use runode_containers::terminal::Commands;
use runode_types::{
    container::{
        ContainerAction, ContainerDetails, ContainerReply, ContainerRequest, ContainerState, ContainerStats, Engine,
        EngineId, EngineKind, Engines, ResourceKind, Resources,
    },
    shell::Quoting,
};

use crate::{
    host_client::hosts::{self, HostId},
    i18n::tr,
    own_engine::{self, Ask, EngineWatch},
    ui::{
        input::{InputEvent, InputState},
        menu::{Menu, MenuHost},
    },
};

/// 问不到时过这么久再问。
const RETRY: Duration = Duration::from_secs(5);
/// 两次列之间至少隔这么久：变化一个接一个时不一直列。
const RELIST: Duration = Duration::from_secs(1);
/// 选中的容器隔这么久量一次占多少资源。
const MEASURE: Duration = Duration::from_secs(3);

/// 看哪台电脑上的容器。
pub struct Computer {
    pub host: HostId,
    /// 界面上怎么称呼它；这台电脑为空。
    pub name: Option<String>,
    /// `std::env::consts::OS` 的写法，不知道时为空串。
    pub os: String,
    /// 在它上面新开的终端里怎么写引号。
    pub quoting: Quoting,
}

/// 要窗口办的事。
pub enum ContainersEvent {
    Close,
    /// 打开自带的引擎的设置。
    OpenSettings,
    /// 自带的引擎启用、停用了。
    EnginesChanged,
    /// 在这台电脑上开一个终端打进 `command`；`run` 为假时不回车，由用户看过再跑。
    OpenTerminal {
        command: String,
        run: bool,
    },
}

/// 各台电脑上回看的是哪一类、挑的哪些引擎，整个 app 一份：页关了再开接着看。
#[derive(Default)]
struct Remembered(HashMap<HostId, (ResourceKind, HashMap<EngineKind, EngineId>)>);

impl Global for Remembered {}

/// 左上角的菜单里挑了一个引擎。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
struct PickEngine {
    kind: EngineKind,
    context: String,
}

pub struct ContainersPage {
    focus: FocusHandle,
    ask: Ask,
    computer: Computer,
    /// 有哪些引擎；还没问到时为空，问不到时是原因。
    engines: Option<Result<Engines, String>>,
    finding: Option<Task<()>>,
    own: Entity<EngineWatch>,
    /// 上回按自带的引擎的什么情况找的引擎。
    own_found: Option<own::Situation>,
    /// 已经有别的引擎，在看怎么启用自带的那个。
    introducing: bool,
    /// 用户看过、关掉了的 `own_trouble`。
    dismissed: Option<String>,
    /// 启用时让 docker 命令默认连它，没点过时为空。
    make_default: Option<bool>,
    /// 各类引擎里挑的那个，没挑过、挑的没了时用头一个。
    picked: HashMap<EngineKind, EngineId>,
    section: ResourceKind,
    /// 列过的，换回来时先给上回的。
    lists: HashMap<(EngineId, ResourceKind), Resources>,
    /// 现在这一类列不出来的原因。
    error: Option<String>,
    /// 等着现在这一类有变化。
    following: Option<Task<()>>,
    listing: Option<Task<()>>,
    /// 正在列的时候又有变化，列完再列一遍。
    stale: bool,
    /// 选中的那一样（`Item::id`）。
    selected: Option<String>,
    details: Option<(String, ContainerDetails)>,
    inspecting: Option<Task<()>>,
    stats: Option<ContainerStats>,
    measuring: Option<Task<()>>,
    /// 正在做的事，按 `Item::id` 记。
    doing: HashMap<String, Act>,
    /// 没办成的事，给用户看的话。
    failure: Option<String>,
    /// 收起、展开和平时不一样的组（`Place::key`）。
    toggled: HashSet<String>,
    hovered: Option<String>,
    show_values: bool,
    search: Entity<InputState>,
    list_scroll: UniformListScrollHandle,
    detail_scroll: ScrollHandle,
    menu: Option<Menu>,
    /// 引擎选择框的下沿离窗口顶多远，菜单挂在那里。
    select_bottom: Rc<Cell<f32>>,
    /// 上一帧画了多宽，按它决定各栏露不露。
    width: Rc<Cell<f32>>,
    _search_events: [Subscription; 2],
    _own_events: Subscription,
}

impl EventEmitter<ContainersEvent> for ContainersPage {}

impl Focusable for ContainersPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MenuHost for ContainersPage {
    fn menu_slot(&mut self) -> &mut Option<Menu> {
        &mut self.menu
    }

    fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }

    fn menu_label(&self) -> SharedString {
        tr("containers.engine").into()
    }
}

impl ContainersPage {
    pub fn new(computer: Computer, ask: Ask, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(String::new(), cx)
                .with_placeholder(|| tr("containers.search"))
                .with_label(|| tr("containers.search"))
        });
        let events = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Next => this.move_selection(true, cx),
            InputEvent::Previous => this.move_selection(false, cx),
            InputEvent::Dismiss => {
                this.search.update(cx, |search, cx| search.set_query(String::new(), cx));
                window.focus(&this.focus, cx);
            }
            _ => {}
        });
        let typed = cx.observe(&search, |_, _, cx| cx.notify());
        let remembered = cx.try_global::<Remembered>().and_then(|all| all.0.get(&computer.host).cloned());
        let (section, picked) = remembered.unwrap_or((ResourceKind::Containers, HashMap::new()));
        let own = own_engine::watch(computer.host.clone(), ask, cx);
        let own_events = cx.observe(&own, |this, _, cx| this.own_changed(cx));
        let mut this = Self {
            focus: cx.focus_handle(),
            ask,
            computer,
            engines: None,
            finding: None,
            own,
            own_found: None,
            introducing: false,
            dismissed: None,
            make_default: None,
            picked,
            section,
            lists: HashMap::new(),
            error: None,
            following: None,
            listing: None,
            stale: false,
            selected: None,
            details: None,
            inspecting: None,
            stats: None,
            measuring: None,
            doing: HashMap::new(),
            failure: None,
            toggled: HashSet::new(),
            hovered: None,
            show_values: false,
            search,
            list_scroll: UniformListScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            menu: None,
            select_bottom: Rc::default(),
            width: Rc::default(),
            _search_events: [events, typed],
            _own_events: own_events,
        };
        this.find_engines(cx);
        this
    }

    fn ask(&self, request: ContainerRequest) -> BoxFuture<'static, Result<ContainerReply, String>> {
        (self.ask)(self.computer.host.clone(), request)
    }

    /// 问有哪些引擎，问不到时隔一会儿再问（远端断着的多半会自己连回来），问到了接着列现在这一类。
    fn find_engines(&mut self, cx: &mut Context<Self>) {
        if self.engines().is_empty() {
            self.engines = None;
        }
        self.finding = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(asked) = this.update(cx, |this, _| this.ask(ContainerRequest::Engines)) else { return };
                let engines = match asked.await {
                    Ok(ContainerReply::Engines(engines)) => Ok(engines),
                    Ok(other) => Err(format!("unexpected answer: {other:?}")),
                    Err(reason) => Err(reason),
                };
                let found = engines.is_ok();
                let updated = this.update(cx, |this, cx| {
                    let before = this.engine().map(|engine| engine.id.clone());
                    this.engines = Some(engines);
                    this.fit_own(cx);
                    cx.notify();
                    let same = before.is_some() && before.as_ref() == this.engine().map(|engine| &engine.id);
                    if found && (!same || this.shows_own()) {
                        // 上回看的那类引擎没有了，换到有的那类。
                        if this.engine().is_none()
                            && let Some(other) = this.engines().first().map(|engine| engine.id.kind)
                        {
                            this.section = sections(other)[0];
                        }
                        this.follow(cx);
                    }
                });
                if found || updated.is_err() {
                    return;
                }
                cx.background_executor().timer(RETRY).await;
            }
        }));
        cx.notify();
    }

    fn engines(&self) -> &[Engine] {
        match &self.engines {
            Some(Ok(engines)) => &engines.engines,
            _ => &[],
        }
    }

    /// 现在看的引擎。
    fn engine(&self) -> Option<&Engine> {
        let kind = self.section.engine();
        let mut of_kind = self.engines().iter().filter(|engine| engine.id.kind == kind);
        let picked = self.picked.get(&kind);
        of_kind.clone().find(|engine| Some(&engine.id) == picked).or_else(|| of_kind.next())
    }

    fn engine_id(&self) -> Option<EngineId> {
        self.engine().map(|engine| engine.id.clone())
    }

    /// 现在这一类列出来的，还没列到时为空。
    fn resources(&self) -> Option<&Resources> {
        self.lists.get(&(self.engine()?.id.clone(), self.section))
    }

    fn item(&self, id: &str) -> Option<Item<'_>> {
        items::find(self.resources()?, id)
    }

    fn query<'a>(&self, cx: &'a App) -> &'a str {
        self.search.read(cx).query()
    }

    fn show_section(&mut self, section: ResourceKind, cx: &mut Context<Self>) {
        self.introducing = false;
        cx.notify();
        if self.section != section {
            self.section = section;
            self.follow(cx);
        }
    }

    fn pick_engine(&mut self, pick: &PickEngine, _: &mut Window, cx: &mut Context<Self>) {
        let PickEngine { kind, context } = pick.clone();
        if self.section.engine() != kind {
            self.section = sections(kind)[0];
        }
        self.picked.insert(kind, EngineId { kind, context });
        self.introducing = false;
        self.follow(cx);
    }

    /// 从头跟着现在这个引擎的这一类：列一遍，之后有变化就重列。
    fn follow(&mut self, cx: &mut Context<Self>) {
        let host = self.computer.host.clone();
        cx.default_global::<Remembered>().0.insert(host, (self.section, self.picked.clone()));
        self.select(None, cx);
        (self.error, self.listing, self.stale, self.hovered) = (None, None, false, None);
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
        let Some(engine) = self.engine().map(|engine| engine.id.clone()) else {
            self.following = None;
            return;
        };
        let resource = self.section;
        self.following = Some(cx.spawn(async move |this, cx| {
            let mut seen = None;
            loop {
                let request = ContainerRequest::Watch { engine: engine.clone(), resource, seen };
                let Ok(asked) = this.update(cx, |this, _| this.ask(request)) else { return };
                let revision = match asked.await {
                    Ok(ContainerReply::Revision { revision }) => Some(revision),
                    // 看不了时照样列一遍：列不出来的原因说得更清楚，列得出来也比什么都没有强。
                    _ => None,
                };
                if (revision.is_none() || revision != seen) && this.update(cx, |this, cx| this.list(cx)).is_err() {
                    return;
                }
                seen = revision;
                if revision.is_none() {
                    cx.background_executor().timer(RETRY).await;
                }
            }
        }));
    }

    /// 重列现在这一类；正在列时记着，列完再列一遍。
    fn list(&mut self, cx: &mut Context<Self>) {
        if self.listing.is_some() {
            self.stale = true;
            return;
        }
        let Some(engine) = self.engine().map(|engine| engine.id.clone()) else { return };
        let resource = self.section;
        let asked = self.ask(ContainerRequest::List { engine: engine.clone(), resource });
        self.listing = Some(cx.spawn(async move |this, cx| {
            let listed = match asked.await {
                Ok(ContainerReply::Resources { resources }) => Ok(resources),
                Ok(other) => Err(format!("unexpected answer: {other:?}")),
                Err(reason) => Err(reason),
            };
            let updated = this.update(cx, |this, cx| {
                match listed {
                    Ok(resources) => {
                        this.error = None;
                        this.lists.insert((engine, resource), resources);
                    }
                    Err(reason) => {
                        this.error = Some(reason);
                        this.lists.remove(&(engine, resource));
                    }
                }
                this.follow_selected(cx);
                cx.notify();
            });
            if updated.is_err() {
                return;
            }
            cx.background_executor().timer(RELIST).await;
            this.update(cx, |this, cx| {
                this.listing = None;
                if std::mem::take(&mut this.stale) {
                    this.list(cx);
                }
            })
            .ok();
        }));
    }

    /// 选中 `id` 那一样，为空时不选。
    fn select(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.selected == id {
            return;
        }
        self.selected = id;
        (self.details, self.stats, self.show_values) = (None, None, false);
        self.detail_scroll.set_offset(Default::default());
        self.follow_selected(cx);
        cx.notify();
    }

    /// 选中的没了就不选；还在的容器重问一遍详情，在跑的隔一会儿量一次占多少资源。
    fn follow_selected(&mut self, cx: &mut Context<Self>) {
        let container = match self.selected.as_deref().map(|id| self.item(id)) {
            Some(Some(Item::Container(it))) => Some((it.id.clone(), it.state == ContainerState::Running)),
            Some(None) => {
                self.selected = None;
                None
            }
            _ => None,
        };
        let (Some((id, running)), Some(engine)) = (container, self.engine().map(|engine| engine.id.clone())) else {
            (self.inspecting, self.measuring) = (None, None);
            return;
        };
        let asked = self.ask(ContainerRequest::Inspect { engine: engine.clone(), id: id.clone() });
        self.inspecting = Some(cx.spawn({
            let id = id.clone();
            async move |this, cx| {
                // 问不到多半是刚好删掉了，列表马上会跟着变。
                if let Ok(ContainerReply::Details { details }) = asked.await {
                    this.update(cx, |this, cx| {
                        this.details = Some((id, details));
                        cx.notify();
                    })
                    .ok();
                }
            }
        }));
        if !running {
            (self.measuring, self.stats) = (None, None);
        } else if self.measuring.is_none() {
            self.measuring = Some(cx.spawn(async move |this, cx| {
                loop {
                    let request = ContainerRequest::Stats { engine: engine.clone() };
                    let Ok(asked) = this.update(cx, |this, _| this.ask(request)) else { return };
                    if let Ok(ContainerReply::Stats { stats }) = asked.await {
                        let found = stats.into_iter().find(|stats| stats.id == id);
                        let updated = this.update(cx, |this, cx| {
                            if this.stats != found {
                                this.stats = found;
                                cx.notify();
                            }
                        });
                        if updated.is_err() {
                            return;
                        }
                    }
                    cx.background_executor().timer(MEASURE).await;
                }
            }));
        }
    }

    /// 选中列表里下一样（`down`）或上一样，收着的组里的跳过。
    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let lines = self.lines(cx);
        let ids: Vec<(usize, &str)> = (lines.iter().enumerate())
            .filter_map(|(ix, line)| match line {
                view::Line::Item(row) => Some((ix, row.id.as_str())),
                view::Line::Group { .. } => None,
            })
            .collect();
        let at = ids.iter().position(|(_, id)| Some(*id) == self.selected.as_deref());
        let next = match at {
            Some(at) if down => (at + 1).min(ids.len() - 1),
            Some(at) => at.saturating_sub(1),
            None if down => 0,
            None => ids.len().saturating_sub(1),
        };
        if let Some(&(line, id)) = ids.get(next) {
            self.list_scroll.scroll_to_item(line, ScrollStrategy::Nearest);
            self.select(Some(id.to_owned()), cx);
        }
    }

    fn toggle_group(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.toggled.remove(key) {
            self.toggled.insert(key.to_owned());
        }
        cx.notify();
    }

    /// 对 `id` 那一样做 `act`：看日志、开 shell 的开终端，别的交给引擎，要问的先问。
    fn act_on(&mut self, id: &str, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.item(id) else { return };
        if self.doing.contains_key(id) || item.blocked(act).is_some() {
            return;
        }
        if let Some(command) = self.terminal_command(item, act) {
            self.run_in_terminal(command, cx);
            return;
        }
        let Some(action) = item.action(act) else { return };
        let Some(engine) = self.engine_id() else { return };
        let warning = item.warning(act);
        let job = Job { engine, ids: vec![id.to_owned()], name: item.name(), act, action };
        self.confirm(job, warning, window, cx);
    }

    /// 对 `key`（`Place::key`）那个 compose 项目的几个容器一起做 `act`。
    fn act_on_group(&mut self, key: &str, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        // 筛选着时也对整个项目做，不只对筛出来的那几个。
        let Some(resources) = self.resources() else { return };
        let groups = items::groups(resources, "");
        let Some(group) = groups.iter().find(|group| group.place.key() == key) else { return };
        let title = group.place.title();
        if act == Act::Logs
            && let Some(commands) = self.commands()
        {
            self.run_in_terminal(commands.project_logs(&title), cx);
            return;
        }
        let Some(action) = group.action(act) else { return };
        let Some(engine) = self.engine_id() else { return };
        let ids: Vec<String> = group.items.iter().map(|item| item.id()).collect();
        let warning =
            (act == Act::Remove).then(|| rust_i18n::t!("containers.warn.project", count = ids.len()).into_owned());
        self.confirm(Job { engine, ids, name: title, act, action }, warning, window, cx);
    }

    /// 终端里跑的命令，写给现在这个引擎。
    fn commands(&self) -> Option<Commands<'_>> {
        let Some(Ok(engines)) = &self.engines else { return None };
        Some(Commands::new(engines, &self.engine()?.id, self.computer.quoting))
    }

    /// 在终端里做 `act` 要跑的命令，不在终端里做的为空；里面那层照 `Commands`。
    fn terminal_command(&self, item: Item, act: Act) -> Option<Option<String>> {
        let commands = self.commands()?;
        Some(match (item, act) {
            (Item::Container(it), Act::Logs) => commands.container_logs(it),
            (Item::Container(it), Act::Shell) => commands.container_shell(it),
            (Item::Pod(it), Act::Logs) => commands.pod_logs(it),
            (Item::Pod(it), Act::Shell) => commands.pod_shell(it),
            _ => return None,
        })
    }

    /// 请窗口开一个终端跑 `command`；打不进终端（`Commands`）的说一声。
    fn run_in_terminal(&mut self, command: Option<String>, cx: &mut Context<Self>) {
        match command {
            Some(command) => cx.emit(ContainersEvent::OpenTerminal { command, run: true }),
            None => {
                self.failure = Some(tr("containers.unsafe_name"));
                cx.notify();
            }
        }
    }

    /// 有 `warning` 时先问，答应了再做；框里写明是哪个引擎，免得把生产环境的删了。
    fn confirm(&mut self, job: Job, warning: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(warning) = warning else {
            self.perform(job, cx);
            return;
        };
        let title = rust_i18n::t!("containers.confirm_title", act = job.act.label(), name = job.name.as_str());
        let answer = self.ask_user(&title, &warning, job.act.label(), window, cx);
        cx.spawn(async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update(cx, |this, cx| this.perform(job, cx)).ok();
            }
        })
        .detach();
    }

    /// 弹框问 `title`，`detail` 后面写明是哪个引擎；答第 0 个是答应。
    fn ask_user(
        &self,
        title: &str,
        detail: &str,
        yes: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> futures::channel::oneshot::Receiver<usize> {
        let engine = self.engine().map(own::name).unwrap_or_default();
        let detail = format!("{detail}\n\n{}", rust_i18n::t!("containers.on_engine", engine = engine));
        let answers = [PromptButton::new(yes), PromptButton::cancel(tr("containers.cancel"))];
        crate::prompt::show(window, PromptLevel::Warning, title, Some(&detail), &answers, cx)
    }

    /// 请引擎做 `job`，没办成时说原因。
    fn perform(&mut self, job: Job, cx: &mut Context<Self>) {
        let Job { engine, ids, name, act, action } = job;
        self.failure = None;
        self.doing.extend(ids.iter().map(|id| (id.clone(), act)));
        let asked = self.ask(ContainerRequest::Act { engine, action });
        cx.spawn(async move |this, cx| {
            let done = asked.await;
            this.update(cx, |this, cx| {
                for id in &ids {
                    this.doing.remove(id);
                }
                if let Err(reason) = done {
                    let text = rust_i18n::t!("containers.act_failed", act = act.label(), name = name, reason = reason);
                    this.failure = Some(text.into_owned());
                }
                this.list(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// 把工作负载 `id` 改成 `replicas` 个副本，改成 0 个先问。
    fn scale(&mut self, id: &str, replicas: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Item::Workload(workload)) = self.item(id) else { return };
        let (name, action) =
            (workload.id.name.clone(), ContainerAction::ScaleWorkload { workload: workload.id.clone(), replicas });
        let Some(engine) = self.engine_id() else { return };
        let answer = (replicas == 0).then(|| {
            let title = rust_i18n::t!("containers.scale_zero_title", name = name.as_str());
            self.ask_user(&title, &tr("containers.scale_zero_detail"), tr("containers.scale_zero"), window, cx)
        });
        cx.spawn(async move |this, cx| {
            if let Some(answer) = answer
                && answer.await.ok() != Some(0)
            {
                return;
            }
            let asked = this.update(cx, |this, _| this.ask(ContainerRequest::Act { engine, action }));
            let Ok(asked) = asked else { return };
            let done = asked.await;
            this.update(cx, |this, cx| {
                if let Err(reason) = done {
                    let text = rust_i18n::t!("containers.scale_failed", name = name, reason = reason);
                    this.failure = Some(text.into_owned());
                }
                this.list(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 删掉没有标签、也没有容器在用的镜像，先问。
    fn prune_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(engine) = self.engine_id() else { return };
        let title = tr("containers.prune_title");
        let answer = self.ask_user(&title, &tr("containers.prune_detail"), tr("containers.prune"), window, cx);
        cx.spawn(async move |this, cx| {
            if answer.await.ok() == Some(0) {
                let name = tr("containers.unused_images");
                let action = ContainerAction::PruneImages;
                let job = Job { engine, ids: Vec::new(), name, act: Act::Remove, action };
                this.update(cx, |this, cx| this.perform(job, cx)).ok();
            }
        })
        .detach();
    }

    /// 在浏览器里打开端口；开在远端电脑自己身上的先转到本机。
    fn open_port(&mut self, address: Address, cx: &mut Context<Self>) {
        if address.host.is_some() {
            cx.open_url(&address.url(address.port));
            return;
        }
        let (host, port) = (self.computer.host.clone(), address.port);
        let forwarded = cx.background_spawn(async move { hosts::forward::forward(&host, port) });
        cx.spawn(async move |this, cx| {
            let forwarded = forwarded.await;
            this.update(cx, |this, cx| match forwarded {
                Ok(local) => cx.open_url(&address.url(local)),
                Err(err) => {
                    let reason = format!("{err:#}");
                    let text = rust_i18n::t!("containers.port_failed", port = address.port, reason = reason);
                    this.failure = Some(text.into_owned());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// 请窗口开一个终端打好 `command`，不回车。
    fn install(command: &'static str, cx: &mut Context<Self>) {
        cx.emit(ContainersEvent::OpenTerminal { command: command.into(), run: false });
    }
}

/// 请引擎办的一件事。
struct Job {
    /// 问的时候写着的那个引擎，答的时候看着的可能已经是别的了。
    engine: EngineId,
    /// 办的时候写着正在做的那几样（`Item::id`）。
    ids: Vec<String>,
    /// 给用户看的名字。
    name: String,
    act: Act,
    action: ContainerAction,
}

/// `kind` 那类引擎里有哪几类东西。
fn sections(kind: EngineKind) -> &'static [ResourceKind] {
    match kind {
        EngineKind::Docker => &ResourceKind::DOCKER,
        EngineKind::Kubernetes => &ResourceKind::KUBERNETES,
    }
}

#[cfg(test)]
mod tests;
