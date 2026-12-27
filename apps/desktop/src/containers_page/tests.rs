use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{Mutex, PoisonError},
};

use futures::{FutureExt as _, StreamExt as _, channel::mpsc};
use gpui::{TestAppContext, VisualTestContext};
use runode_types::{
    color::Rgb,
    container::{ComposeService, Container, ContainerState, ContainerStep, Volume},
    engine::{CONTEXT, EngineCommand, EnginePhase, EngineSettings, EngineStatus, OwnEngine, Site},
};

use super::*;

/// 假的引擎，一个测试一份，按主机的名字找，这台电脑的名字为空。
struct Fake {
    engines: Vec<Engine>,
    own: Option<OwnEngine>,
    resources: BTreeMap<&'static str, Resources>,
    revision: u64,
    asked: Vec<ContainerRequest>,
    /// 等着有变化的请求。
    waiting: Vec<mpsc::UnboundedSender<u64>>,
}

static FAKES: Mutex<BTreeMap<String, Fake>> = Mutex::new(BTreeMap::new());

fn with_fake<T>(host: &HostId, run: impl FnOnce(&mut Fake) -> T) -> T {
    let name = match host {
        HostId::Local => "",
        HostId::Ssh(name) => name,
        HostId::Paired(_) => panic!("{host:?}"),
    };
    let mut fakes = FAKES.lock().unwrap_or_else(PoisonError::into_inner);
    run(fakes.get_mut(name).expect("a fake engine"))
}

fn engine() -> Engine {
    let id = EngineId { kind: EngineKind::Docker, context: "default".into() };
    Engine { id, endpoint: "unix:///var/run/docker.sock".into(), current: true }
}

fn ask(host: HostId, request: ContainerRequest) -> BoxFuture<'static, Result<ContainerReply, String>> {
    with_fake(&host, |fake| {
        fake.asked.push(request.clone());
        let reply = match request {
            ContainerRequest::Engines => ContainerReply::Engines(Engines {
                docker: Some("/usr/bin/docker".into()),
                kubectl: None,
                engines: fake.engines.clone(),
            }),
            ContainerRequest::List { resource, .. } => {
                let key = if resource == ResourceKind::Containers { "containers" } else { "volumes" };
                match fake.resources.get(key) {
                    Some(resources) => ContainerReply::Resources { resources: resources.clone() },
                    None => return async { Err("no route to host".to_owned()) }.boxed(),
                }
            }
            ContainerRequest::Watch { seen, .. } if seen == Some(fake.revision) => {
                let (tx, mut rx) = mpsc::unbounded();
                fake.waiting.push(tx);
                return async move {
                    let revision = rx.next().await.ok_or("gone")?;
                    Ok(ContainerReply::Revision { revision })
                }
                .boxed();
            }
            ContainerRequest::Watch { .. } => ContainerReply::Revision { revision: fake.revision },
            ContainerRequest::OwnEngine { seen } => match &fake.own {
                Some(own) if seen.as_ref() == Some(&own.status) => return std::future::pending().boxed(),
                own => ContainerReply::OwnEngine { engine: own.clone() },
            },
            ContainerRequest::Engine { command } => {
                match (&mut fake.own, command) {
                    (Some(own), EngineCommand::Enable { .. }) => {
                        own.enabled = true;
                        own.status.phase = EnginePhase::Starting;
                    }
                    (Some(own), EngineCommand::SetUpDomains) => own.domains_set_up = true,
                    _ => {}
                }
                ContainerReply::Done
            }
            _ => ContainerReply::Done,
        };
        async move { Ok(reply) }.boxed()
    })
}

fn containers(names: &[(&str, ContainerState)]) -> Resources {
    let container = |&(name, state): &(&str, ContainerState)| Container {
        id: format!("id-{name}"),
        name: name.into(),
        image: "nginx".into(),
        state,
        status: String::new(),
        ports: Vec::new(),
        compose: None,
        pod: None,
    };
    Resources::Containers(names.iter().map(container).collect())
}

/// 引擎里的容器换成 `resources`，告诉等着的。
fn change(host: &HostId, resources: Resources) {
    with_fake(host, |fake| {
        fake.resources.insert("containers", resources);
        fake.revision += 1;
        for waiting in fake.waiting.drain(..) {
            waiting.unbounded_send(fake.revision).ok();
        }
    });
}

fn host(name: &str) -> HostId {
    let resources = BTreeMap::from([(
        "containers",
        containers(&[("web", ContainerState::Running), ("old", ContainerState::Exited)]),
    )]);
    let fake =
        Fake { engines: vec![engine()], own: None, resources, revision: 1, asked: Vec::new(), waiting: Vec::new() };
    FAKES.lock().unwrap_or_else(PoisonError::into_inner).insert(name.into(), fake);
    HostId::Ssh(name.into())
}

fn open<'a>(host: &HostId, cx: &'a mut TestAppContext) -> (Entity<ContainersPage>, &'a mut VisualTestContext) {
    let (black, white) = (Rgb(0, 0, 0), Rgb(255, 255, 255));
    cx.update(|cx| {
        cx.set_global(crate::ui::theme::Theme::new(black, white, [black; 16]));
        cx.set_global(crate::ui::font_size::UiFontSize(12.));
    });
    let computer =
        Computer { host: host.clone(), name: Some("box".into()), os: "linux".into(), quoting: Quoting::Posix };
    let (page, cx) = cx.add_window_view(|window, cx| ContainersPage::new(computer, ask, window, cx));
    cx.run_until_parked();
    (page, cx)
}

fn listed(host: &HostId) -> usize {
    with_fake(host, |fake| fake.asked.iter().filter(|it| matches!(it, ContainerRequest::List { .. })).count())
}

fn names(page: &Entity<ContainersPage>, cx: &mut VisualTestContext) -> Vec<String> {
    page.read_with(cx, |page, _| {
        page.resources().map(|all| items::items(all).iter().map(|item| item.name()).collect()).unwrap_or_default()
    })
}

#[test]
fn lists_again_only_when_something_changes() {
    let cx = &mut TestAppContext::single();
    let host = host("relist");
    let (page, cx) = open(&host, cx);
    assert_eq!(names(&page, cx), ["web", "old"]);
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert_eq!(listed(&host), 1);

    // 一连串变化只再列一遍。
    change(&host, containers(&[("web", ContainerState::Running)]));
    cx.run_until_parked();
    assert_eq!(names(&page, cx), ["web"]);
    change(&host, containers(&[("a", ContainerState::Running)]));
    cx.run_until_parked();
    change(&host, containers(&[("b", ContainerState::Running)]));
    cx.run_until_parked();
    assert_eq!(listed(&host), 2);
    cx.executor().advance_clock(RELIST);
    cx.run_until_parked();
    assert_eq!((listed(&host), names(&page, cx)), (3, vec!["b".to_owned()]));
}

#[test]
fn asks_before_deleting_and_goes_ahead_only_on_yes() {
    let cx = &mut TestAppContext::single();
    let host = host("delete");
    let (page, cx) = open(&host, cx);
    let acted = || {
        with_fake(&host, |fake| {
            fake.asked.iter().filter(|it| matches!(it, ContainerRequest::Act { .. })).cloned().collect::<Vec<_>>()
        })
    };
    page.update_in(cx, |page, window, cx| page.act_on("id-web", Act::Stop, window, cx));
    cx.run_until_parked();
    let step = |step| ContainerAction::Containers { ids: vec!["id-web".into()], step };
    let stop = ContainerRequest::Act { engine: engine().id, action: step(ContainerStep::Stop) };
    assert_eq!(acted(), std::slice::from_ref(&stop));

    page.update_in(cx, |page, window, cx| page.act_on("id-web", Act::Remove, window, cx));
    cx.run_until_parked();
    let (_, detail) = cx.pending_prompt().expect("a question");
    // 问的时候写明是哪个引擎。
    assert!(detail.contains("default"), "{detail}");
    cx.simulate_prompt_answer(&tr("containers.cancel"));
    cx.run_until_parked();
    assert_eq!(acted(), std::slice::from_ref(&stop));

    page.update_in(cx, |page, window, cx| page.act_on("id-web", Act::Remove, window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer(&tr("containers.act.remove"));
    cx.run_until_parked();
    let remove = ContainerRequest::Act { engine: engine().id, action: step(ContainerStep::Remove) };
    assert_eq!(acted(), [stop, remove]);
}

#[test]
fn a_yes_acts_on_the_engine_that_was_named_in_the_question() {
    let cx = &mut TestAppContext::single();
    let host = host("switch");
    let (page, cx) = open(&host, cx);
    page.update_in(cx, |page, window, cx| page.act_on("id-web", Act::Remove, window, cx));
    cx.run_until_parked();
    // 问着的时候，看着的换成了别的引擎。
    page.update(cx, |page, _| {
        let Some(Ok(engines)) = &mut page.engines else { panic!("no engines") };
        engines.engines[0].id.context = "production".into();
    });
    cx.simulate_prompt_answer(&tr("containers.act.remove"));
    cx.run_until_parked();
    let asked = with_fake(&host, |fake| fake.asked.clone());
    let acted = asked.iter().find_map(|it| match it {
        ContainerRequest::Act { engine, .. } => Some(engine.clone()),
        _ => None,
    });
    assert_eq!(acted, Some(engine().id));
}

#[test]
fn logs_open_in_a_terminal() {
    let cx = &mut TestAppContext::single();
    let host = host("logs");
    let (page, cx) = open(&host, cx);
    let opened = Rc::new(RefCell::new(Vec::new()));
    let _events = cx.update(|_, cx| {
        let opened = opened.clone();
        cx.subscribe(&page, move |_, event: &ContainersEvent, _| {
            if let ContainersEvent::OpenTerminal { command, run } = event {
                opened.borrow_mut().push((command.clone(), *run));
            }
        })
    });
    page.update_in(cx, |page, window, cx| page.act_on("id-web", Act::Logs, window, cx));
    cx.run_until_parked();
    let command = "docker --context default logs --follow --tail=1000 web".to_owned();
    assert_eq!(*opened.borrow(), [(command, true)]);
}

#[test]
fn a_project_named_with_keystrokes_opens_no_terminal() {
    let cx = &mut TestAppContext::single();
    let host = host("keystrokes");
    let project = "shop\u{3}echo typed\r".to_owned();
    let mut listed = containers(&[("web", ContainerState::Running)]);
    let Resources::Containers(all) = &mut listed else { panic!("not containers") };
    all[0].compose = Some(ComposeService { project: project.clone(), service: "web".into() });
    change(&host, listed);
    let (page, cx) = open(&host, cx);
    let opened = Rc::new(RefCell::new(0));
    let _events = cx.update(|_, cx| {
        let opened = opened.clone();
        cx.subscribe(&page, move |_, event: &ContainersEvent, _| {
            *opened.borrow_mut() += u32::from(matches!(event, ContainersEvent::OpenTerminal { .. }));
        })
    });
    let key = format!("project/{project}");
    page.update_in(cx, |page, window, cx| page.act_on_group(&key, Act::Logs, window, cx));
    cx.run_until_parked();
    assert_eq!(*opened.borrow(), 0);
    assert_eq!(page.read_with(cx, |page, _| page.failure.clone()), Some(tr("containers.unsafe_name")));
}

#[test]
fn selection_moves_with_the_keys_and_goes_with_the_container() {
    let cx = &mut TestAppContext::single();
    let host = host("select");
    let (page, cx) = open(&host, cx);
    let selected = |cx: &mut VisualTestContext| page.read_with(cx, |page, _| page.selected.clone());
    cx.focus(&page);
    cx.simulate_keystrokes("down");
    assert_eq!(selected(cx).as_deref(), Some("id-web"));
    cx.simulate_keystrokes("down down");
    assert_eq!(selected(cx).as_deref(), Some("id-old"));
    cx.simulate_keystrokes("escape");
    assert_eq!(selected(cx), None);

    cx.simulate_keystrokes("up");
    assert_eq!(selected(cx).as_deref(), Some("id-old"));
    change(&host, containers(&[("web", ContainerState::Running)]));
    cx.executor().advance_clock(RELIST);
    cx.run_until_parked();
    assert_eq!(selected(cx), None);
}

#[test]
fn says_why_a_list_fails_and_recovers() {
    let cx = &mut TestAppContext::single();
    let host = host("fails");
    let (page, cx) = open(&host, cx);
    page.update(cx, |page, cx| page.show_section(ResourceKind::Volumes, cx));
    cx.executor().advance_clock(RELIST);
    cx.run_until_parked();
    assert_eq!(page.read_with(cx, |page, _| page.error.clone()).as_deref(), Some("no route to host"));

    let volume = Volume { name: "html".into(), driver: "local".into(), project: None };
    with_fake(&host, |fake| fake.resources.insert("volumes", Resources::Volumes(vec![volume])));
    page.update(cx, |page, cx| page.follow(cx));
    cx.executor().advance_clock(RELIST);
    cx.run_until_parked();
    assert_eq!(names(&page, cx), ["html"]);
    assert!(page.read_with(cx, |page, _| page.error.is_none()));

    // 关了再开接着看上回那一类。
    let (page, cx) = open(&host, cx);
    assert_eq!(page.read_with(cx, |page, _| page.section), ResourceKind::Volumes);
}

fn own(enabled: bool, status: EngineStatus) -> OwnEngine {
    OwnEngine {
        enabled,
        settings: EngineSettings { cpus: 4, memory: 8, disk: 128, idle_minutes: 5, kubernetes: false },
        status,
        to_download: 74_000_000,
        disk_used: 0,
        unshrunk: None,
        domains_set_up: false,
        cpus: 8,
        memory: 16,
    }
}

/// 本地域名只在引擎所在的那台电脑上解析得到。
#[test]
fn domains_open_on_the_computer_of_the_engine_only() {
    let site = |name: &str, container: &str| Site { domain: name.into(), container: container.into() };
    let sites = vec![site("old.test", "id-old"), site("web.shop.test", "id-web-in-full"), site("web.test", "id-web")];
    let status = EngineStatus { phase: EnginePhase::On, containers: 2, sites, ..EngineStatus::default() };
    let own_docker = Engine { id: EngineId { kind: EngineKind::Docker, context: CONTEXT.into() }, ..engine() };
    let remote = host("domains");
    // 名字为空的就是这台电脑的那份。
    host("");
    for at in [&remote, &HostId::Local] {
        with_fake(at, |fake| {
            fake.engines = vec![own_docker.clone()];
            fake.own = Some(own(true, status.clone()));
        });
    }
    let domains = |page: &Entity<ContainersPage>, cx: &mut VisualTestContext| {
        page.update(cx, |page, cx| page.select(Some("id-web".into()), cx));
        cx.run_until_parked();
        page.read_with(cx, |page, cx| page.domains("id-web", cx))
    };

    let cx = &mut TestAppContext::single();
    let (page, cx) = open(&remote, cx);
    assert_eq!(domains(&page, cx), []);

    let cx = &mut TestAppContext::single();
    let (page, cx) = open(&HostId::Local, cx);
    let opens = |scheme: &str| {
        let url = |domain: &str| (domain.to_owned(), Some(format!("{scheme}://{domain}")));
        vec![url("web.shop.test"), url("web.test")]
    };
    let unresolved = || opens("http").into_iter().map(|(domain, _)| (domain, None)).collect();
    assert_eq!(domains(&page, cx), if cfg!(windows) { unresolved() } else { opens("http") });
    page.update(cx, |page, cx| assert!(page.render_set_up_domains(cx).is_some()));

    page.update(cx, |page, cx| page.own.update(cx, |own, cx| own.command(EngineCommand::SetUpDomains, cx)));
    cx.run_until_parked();
    assert_eq!(domains(&page, cx), opens("https"));
    page.update(cx, |page, cx| assert!(page.render_set_up_domains(cx).is_none()));
}

/// 没有别的引擎时介绍自带的那个；启用后马上换过去看它启动，这时还没有它的 context。
#[test]
fn enabling_the_own_engine_shows_it_starting() {
    let cx = &mut TestAppContext::single();
    let host = host("own");
    with_fake(&host, |fake| {
        fake.engines.clear();
        fake.own = Some(own(false, EngineStatus::default()));
    });
    let (page, cx) = open(&host, cx);
    assert!(page.read_with(cx, |page, _| page.engine().is_none()));
    page.update(cx, |page, cx| assert!(page.render_own(cx).is_some()));

    let command = EngineCommand::Enable { current: Some(true) };
    page.update(cx, |page, cx| page.own.update(cx, |own, cx| own.command(command, cx)));
    cx.run_until_parked();
    let shown = page.read_with(cx, |page, _| page.engine().map(|engine| engine.id.clone()));
    assert_eq!(shown, Some(EngineId { kind: EngineKind::Docker, context: CONTEXT.into() }));
    page.update(cx, |page, cx| assert!(page.render_own(cx).is_some()));
}
