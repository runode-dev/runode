//! `simulator` 对着假宿主跑：挑了哪一台、发了什么请求、打印了什么。

mod common;

use common::*;
use runode_cli::exit;
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::simulator::{
    Simulator, SimulatorAction, SimulatorButton, SimulatorDownload, SimulatorDownloadStep, SimulatorElement,
    SimulatorId, SimulatorModel, SimulatorPlatform, SimulatorState, SimulatorSystem,
};

fn simulator(platform: SimulatorPlatform, id: &str, name: &str, state: SimulatorState) -> Simulator {
    let system = match platform {
        SimulatorPlatform::Ios => "iOS 27.3",
        SimulatorPlatform::Android => "Android 16",
        SimulatorPlatform::Harmony => "HarmonyOS 7.0.0",
    };
    let id = SimulatorId { platform, id: id.into() };
    Simulator { id, name: name.into(), system: system.into(), state, unused: false, out_of_reach: false }
}

fn element(depth: u32, kind: &str, label: &str) -> SimulatorElement {
    SimulatorElement {
        depth,
        kind: kind.into(),
        id: String::new(),
        label: label.into(),
        value: String::new(),
        x: 0,
        y: 0,
        width: 1206,
        height: 2622,
        enabled: true,
        focused: false,
    }
}

/// 有这几台模拟器的假宿主，要办的事都办成；屏幕上是一个 app，里面有一个输入框和一个滚到屏幕外面的按钮。
fn host(name: &str, simulators: Vec<Simulator>) -> FakeHost {
    FakeHost::start(name, move |message| match message {
        ClientMsg::ListSimulators { req, .. } => vec![HostMsg::Simulators {
            req: *req,
            platforms: vec![SimulatorPlatform::Ios, SimulatorPlatform::Android, SimulatorPlatform::Harmony],
            simulators: simulators.clone(),
        }],
        ClientMsg::Simulator { req, .. } | ClientMsg::ShowSimulator { req, .. } => vec![HostMsg::Done { req: *req }],
        ClientMsg::ListSimulatorElements { req, .. } => vec![HostMsg::SimulatorElements {
            req: *req,
            elements: vec![
                element(0, "Application", "Shop"),
                SimulatorElement {
                    id: "name".into(),
                    value: "a \"b\"\nc".into(),
                    x: 100,
                    y: 200,
                    width: 301,
                    height: 40,
                    focused: true,
                    ..element(1, "TextField", "")
                },
                SimulatorElement {
                    x: 48,
                    y: -105,
                    width: 100,
                    height: 20,
                    enabled: false,
                    ..element(2, "Button", "Buy")
                },
            ],
        }],
        _ => vec![],
    })
}

fn phones() -> Vec<Simulator> {
    vec![
        simulator(SimulatorPlatform::Ios, "18EDA48A", "iPhone 18 Pro", SimulatorState::Booted),
        simulator(SimulatorPlatform::Ios, "91559FF1", "iPhone 18 Pro Max", SimulatorState::Shutdown),
        simulator(SimulatorPlatform::Android, "Pixel_9", "Pixel 9", SimulatorState::Shutdown),
        simulator(SimulatorPlatform::Harmony, "Mate 90 Pro", "Mate 90 Pro", SimulatorState::Shutdown),
    ]
}

/// 发出去的、`ListSimulators` 之外的那条模拟器请求。
fn asked(fake: &FakeHost) -> Option<ClientMsg> {
    fake.drain().into_iter().find_map(|received| match received {
        Received::Control(
            message @ (ClientMsg::Simulator { .. }
            | ClientMsg::ShowSimulator { .. }
            | ClientMsg::ListSimulatorElements { .. }),
        ) => Some(message),
        _ => None,
    })
}

#[test]
fn lists_the_simulators() {
    let fake = host("sim-list", phones());
    let (code, out, err) = run("simulator list", &fake.env);
    assert_eq!(code, exit::OK, "{err}");
    let expected = "\
NAME               PLATFORM  SYSTEM           STATE     ID
iPhone 18 Pro      ios       iOS 27.3         booted    18EDA48A
iPhone 18 Pro Max  ios       iOS 27.3         shutdown  91559FF1
Pixel 9            android   Android 16       shutdown  Pixel_9
Mate 90 Pro        harmony   HarmonyOS 7.0.0  shutdown  Mate 90 Pro
";
    assert_eq!(out, expected);
    let (_, out, _) = run("simulator list --json", &fake.env);
    let listed: Vec<Simulator> = serde_json::from_str(&out).unwrap();
    assert_eq!(listed, phones());
}

#[test]
fn acts_on_the_running_one_unless_told_which() {
    let fake = host("sim-act", phones());
    let sent = |line: &str| {
        let (code, _, err) = run(line, &fake.env);
        assert_eq!(code, exit::OK, "{line}: {err}");
        match asked(&fake) {
            Some(ClientMsg::Simulator { simulator, action, .. }) => (simulator.id, action),
            other => panic!("{line}: {other:?}"),
        }
    };
    assert_eq!(sent("simulator tap 10 20"), ("18EDA48A".into(), SimulatorAction::Tap { x: 10, y: 20 }));
    assert_eq!(
        sent("simulator swipe 1 2 3 4 --duration 50"),
        ("18EDA48A".into(), SimulatorAction::Swipe { from: (1, 2), to: (3, 4), duration_ms: 50 })
    );
    assert_eq!(
        sent("simulator press volume-up --device pixel"),
        ("Pixel_9".into(), SimulatorAction::Press { button: SimulatorButton::VolumeUp })
    );
    assert_eq!(
        sent("simulator type hello world"),
        ("18EDA48A".into(), SimulatorAction::Type { text: "hello world".into() })
    );
    // 名字正好对上的优先于名字里带它的。
    assert_eq!(run("simulator boot missing", &fake.env).0, exit::FAILED);
    assert_eq!(sent("simulator boot 9155"), ("91559FF1".into(), SimulatorAction::Boot));
    assert_eq!(sent("simulator shutdown"), ("18EDA48A".into(), SimulatorAction::Shutdown));
    assert_eq!(sent("simulator delete pixel_9"), ("Pixel_9".into(), SimulatorAction::Delete));
    // 模拟器在宿主那边截图、装 app，相对的路径它不认得。
    let here = std::env::current_dir().unwrap();
    assert_eq!(sent("simulator screenshot shot.png").1, SimulatorAction::Screenshot { path: here.join("shot.png") });
}

/// 界面没列过模拟器，标题要写的名字一起交给它。
#[test]
fn show_tells_the_app_the_name() {
    let fake = host("sim-show", phones());
    let (code, _, err) = run("simulator show pixel", &fake.env);
    assert_eq!(code, exit::OK, "{err}");
    match asked(&fake) {
        Some(ClientMsg::ShowSimulator { simulator, name, .. }) => {
            assert_eq!((simulator.id.as_str(), name.as_str()), ("Pixel_9", "Pixel 9"));
        }
        other => panic!("{other:?}"),
    }
}

/// 只写了名字的一部分、几台重名时都不删；一台开着也不替用户挑它。
#[test]
fn deletes_only_the_one_named_in_full() {
    let mut simulators = phones();
    simulators.push(simulator(SimulatorPlatform::Ios, "T1", "Twin", SimulatorState::Booted));
    simulators.push(simulator(SimulatorPlatform::Ios, "T2", "Twin", SimulatorState::Shutdown));
    let fake = host("sim-delete", simulators);
    for (device, said) in
        [("pixel", "named exactly pixel"), ("9155", "named exactly 9155"), ("twin", "matches several")]
    {
        let (code, _, err) = run(&format!("simulator delete {device}"), &fake.env);
        assert_eq!(code, exit::FAILED, "{device}");
        assert!(err.contains(said), "{device}: {err}");
        assert!(asked(&fake).is_none(), "{device}");
    }
}

#[test]
fn says_which_ones_it_could_be() {
    let mut both = phones();
    both[2].state = SimulatorState::Booting;
    let fake = host("sim-ambiguous", both);
    let (code, _, err) = run("simulator tap 1 2", &fake.env);
    assert_eq!(code, exit::FAILED);
    assert!(err.contains("--device") && err.contains("18EDA48A") && err.contains("Pixel_9"), "{err}");
    let fake = host("sim-none", vec![simulator(SimulatorPlatform::Ios, "A", "iPhone", SimulatorState::Shutdown)]);
    let (code, _, err) = run("simulator elements", &fake.env);
    assert_eq!(code, exit::FAILED);
    assert!(err.contains("runode simulator boot"), "{err}");
}

/// 别的程序打开的列得出来，但不算开着的那台，指名也不操作它。
#[test]
fn leaves_the_ones_of_other_programs_alone() {
    let theirs = simulator(SimulatorPlatform::Harmony, "theirs", "theirs", SimulatorState::Booted);
    let mut simulators = phones();
    simulators.push(Simulator { out_of_reach: true, ..theirs });
    let fake = host("sim-theirs", simulators);
    let (_, out, _) = run("simulator list", &fake.env);
    assert!(out.lines().any(|line| line.starts_with("theirs ") && line.contains(" unreachable ")), "{out}");
    assert_eq!(run("simulator tap 1 2", &fake.env).0, exit::OK);
    assert!(matches!(asked(&fake), Some(ClientMsg::Simulator { simulator, .. }) if simulator.id == "18EDA48A"));
    for command in ["shutdown", "delete"] {
        let (code, _, err) = run(&format!("simulator {command} theirs"), &fake.env);
        assert_eq!(code, exit::FAILED, "{command}");
        assert!(err.contains("another program") && asked(&fake).is_none(), "{command}: {err}");
    }
    let mut offered = Vec::new();
    let words = ["simulator", "shutdown", ""].map(str::to_owned);
    assert_eq!(runode_cli::complete(&words, words.len() - 1, &fake.env, &mut offered), exit::OK);
    let offered = String::from_utf8(offered).unwrap();
    assert!(offered.contains("Pixel_9") && !offered.contains("theirs"), "{offered}");
}

/// 能建 iOS 27.3 和 27.2、能下载 26.4 的假宿主；下载依次说 `download` 里的几句。
fn catalog(name: &str, download: Vec<SimulatorDownload>) -> FakeHost {
    let system = |version: &str, size: Option<u64>| SimulatorSystem {
        id: version.into(),
        name: format!("iOS {version}"),
        detail: String::new(),
        downloaded: size.is_none(),
        size,
        models: ["iPhone 18 Pro", "iPhone 17"]
            .map(|name| SimulatorModel { id: format!("t.{}", name.replace(' ', "-")), name: name.into() })
            .into(),
    };
    let mut download = download.into_iter();
    FakeHost::start(name, move |message| match message {
        ClientMsg::ListSimulatorSystems { req, downloadable, .. } => {
            let mut systems = vec![system("27.3", None), system("27.2", None)];
            systems.extend(downloadable.then(|| system("26.4", Some(8_460_000_000))));
            vec![HostMsg::SimulatorSystems { req: *req, systems }]
        }
        ClientMsg::CreateSimulator { req, platform, .. } => vec![HostMsg::SimulatorCreated {
            req: *req,
            simulator: SimulatorId { platform: *platform, id: "NEW-1".into() },
        }],
        ClientMsg::DownloadSimulatorSystem { req, .. } => {
            vec![HostMsg::SimulatorDownload { req: *req, download: download.next().unwrap() }]
        }
        _ => vec![],
    })
}

/// 没说系统和机型时都用最新的；说了的按名字或标识认，不分大小写。
#[test]
fn creates_a_simulator() {
    let fake = catalog("sim-create", Vec::new());
    let sent = |line: &str| {
        let (code, out, err) = run(line, &fake.env);
        assert_eq!((code, out.as_str()), (exit::OK, "NEW-1\n"), "{line}: {err}");
        fake.drain().into_iter().find_map(|received| match received {
            Received::Control(ClientMsg::CreateSimulator { name, system, model, .. }) => Some((name, system, model)),
            _ => None,
        })
    };
    let expected = |name: &str, system: &str, model: &str| Some((name.into(), system.into(), model.into()));
    assert_eq!(sent("simulator create ios Mine"), expected("Mine", "27.3", "t.iPhone-18-Pro"));
    assert_eq!(
        sent("simulator create ios Mine --system 27.2 --model t.iphone-17"),
        expected("Mine", "27.2", "t.iPhone-17")
    );
    let (code, _, err) = run("simulator create ios Mine --system 26.4", &fake.env);
    assert_eq!(code, exit::FAILED);
    assert!(err.contains("runode simulator download ios"), "{err}");
    let (code, _, err) = run("simulator create ios Mine --model Pixel", &fake.env);
    assert_eq!(code, exit::FAILED);
    assert!(err.contains("runode simulator models ios"), "{err}");
}

/// 几个系统同名时不替用户挑，列出标识；说了机型的从有这种机型的里面挑。
#[test]
fn asks_which_of_the_systems_with_the_same_name() {
    let system = |kind: &str, model: &str| SimulatorSystem {
        id: format!("{kind}/7"),
        name: "HarmonyOS-7".into(),
        detail: kind.into(),
        downloaded: true,
        size: None,
        models: vec![SimulatorModel { id: model.into(), name: model.into() }],
    };
    let fake = FakeHost::start("sim-same-name", move |message| match message {
        ClientMsg::ListSimulatorSystems { req, .. } => {
            vec![HostMsg::SimulatorSystems { req: *req, systems: vec![system("phone", "Mate"), system("fold", "X8")] }]
        }
        ClientMsg::CreateSimulator { req, platform, system, .. } => vec![HostMsg::SimulatorCreated {
            req: *req,
            simulator: SimulatorId { platform: *platform, id: system.clone() },
        }],
        _ => vec![],
    });
    for line in ["simulator create harmony Mine --system HarmonyOS-7", "simulator download harmony HarmonyOS-7"] {
        let (code, _, err) = run(line, &fake.env);
        assert_eq!(code, exit::FAILED, "{line}");
        assert!(err.contains("phone/7, fold/7"), "{line}: {err}");
    }
    for (line, picked) in [
        ("simulator create harmony Mine", "phone/7\n"),
        ("simulator create harmony Mine --model X8", "fold/7\n"),
        ("simulator create harmony Mine --system HarmonyOS-7 --model X8", "fold/7\n"),
    ] {
        let (code, out, err) = run(line, &fake.env);
        assert_eq!((code, out.as_str()), (exit::OK, picked), "{line}: {err}");
    }
}

#[test]
fn lists_the_systems() {
    let fake = catalog("sim-systems", Vec::new());
    let (code, out, err) = run("simulator systems ios --all", &fake.env);
    assert_eq!(code, exit::OK, "{err}");
    assert!(out.contains("iOS 26.4") && out.contains("available") && out.contains("8.5 GB"), "{out}");
    assert!(!run("simulator systems ios", &fake.env).1.contains("26.4"));
}

/// 协议打印出来，但不在终端里时不替用户同意。
#[test]
fn does_not_accept_a_licence_for_the_user() {
    let license = SimulatorDownload::License { text: "Terms A".into() };
    let fake = catalog("sim-licence", vec![SimulatorDownload::Running { percent: Some(12) }, license]);
    let (code, out, err) = run("simulator download ios 26.4", &fake.env);
    assert_eq!(code, exit::FAILED);
    assert!(out.contains("10%") && out.contains("Terms A") && err.contains("by a person"), "{out}{err}");
    let agreed = fake.drain().into_iter().any(|received| {
        let Received::Control(ClientMsg::DownloadSimulatorSystem { step, .. }) = received else { return false };
        matches!(step, SimulatorDownloadStep::Start { agreed } if !agreed.is_empty())
    });
    assert!(!agreed);
}

/// 每个元素一行，中点就是要点的地方；`--json` 给出全部。
#[test]
fn prints_the_elements_as_a_tree() {
    let fake = host("sim-elements", phones());
    let (code, out, err) = run("simulator elements", &fake.env);
    assert_eq!(code, exit::OK, "{err}");
    let expected = r#"Application "Shop" 603,1311 1206x2622
  TextField ="a \"b\"\nc" #name 250,220 301x40 focused
    Button "Buy" 98,-95 100x20 disabled
"#;
    assert_eq!(out, expected);
    let (_, out, _) = run("simulator elements --json", &fake.env);
    let read: Vec<SimulatorElement> = serde_json::from_str(&out).unwrap();
    assert_eq!((read.len(), read[2].depth, read[2].y), (3, 2, -105));
}

#[test]
fn wrong_arguments_are_named() {
    let fake = host("sim-usage", phones());
    for (line, said) in [
        ("simulator", "simulator needs list"),
        ("simulator boot", "needs a DEVICE"),
        ("simulator delete", "needs a DEVICE"),
        ("simulator create ios", "needs a NAME"),
        ("simulator create", "needs a PLATFORM: ios, android or harmony"),
        ("simulator systems windows", "takes ios, android or harmony, not windows"),
        ("simulator tap 1", "needs X and Y"),
        ("simulator tap 1 -2", "unknown option"),
        ("simulator tap 1 b", "takes pixels, not b"),
        ("simulator press menu", "volume-down or rotate, not menu"),
        ("simulator swipe 1 2 3 4 --duration 0", "from 1 to"),
        ("simulator tap 1 2 --json", "does not take --json"),
        ("simulator boot --device 9155", "takes the DEVICE itself"),
    ] {
        let (code, _, err) = run(line, &fake.env);
        assert_eq!(code, exit::USAGE, "{line}: {err}");
        assert!(err.contains(said), "{line}: {err}");
    }
}
