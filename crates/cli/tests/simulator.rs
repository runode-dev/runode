//! `simulator` 对着假宿主跑：挑了哪一台、发了什么请求、打印了什么。

mod common;

use common::*;
use runode_cli::exit;
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::simulator::{
    Simulator, SimulatorAction, SimulatorButton, SimulatorElement, SimulatorId, SimulatorPlatform, SimulatorState,
};

fn simulator(platform: SimulatorPlatform, id: &str, name: &str, state: SimulatorState) -> Simulator {
    let system = match platform {
        SimulatorPlatform::Ios => "iOS 27.3",
        SimulatorPlatform::Android => "Android 16",
        SimulatorPlatform::Harmony => "HarmonyOS 7.0.0",
    };
    Simulator { id: SimulatorId { platform, id: id.into() }, name: name.into(), system: system.into(), state }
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
