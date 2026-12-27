//! `engine` 对着假宿主跑：发了什么请求、等到什么时候、打印了什么。

mod common;

use common::*;
use runode_cli::exit;
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::{
    container::{ContainerReply, ContainerRequest, Engine, EngineId, EngineKind, Engines},
    engine::{
        CONTEXT, DOMAIN, Download, EngineCommand, EnginePhase, EngineSettings, EngineStatus, OwnEngine, RefusedPort,
        Site,
    },
};

const SETTINGS: EngineSettings = EngineSettings { cpus: 8, memory: 8, disk: 128, idle_minutes: 5, kubernetes: false };

fn status(phase: EnginePhase) -> EngineStatus {
    EngineStatus { phase, ..EngineStatus::default() }
}

fn engine(enabled: bool, status: EngineStatus) -> OwnEngine {
    OwnEngine {
        enabled,
        settings: SETTINGS,
        status,
        to_download: 0,
        disk_used: 1_500_000_000,
        unshrunk: None,
        domains_set_up: false,
        cpus: 10,
        memory: 16,
    }
}

/// 自带的引擎依次是 `engines` 里那样，问完了一直是最后一个；吩咐的事都办成。docker 默认连的是它。
fn host(name: &str, mut engines: Vec<OwnEngine>) -> FakeHost {
    FakeHost::start(name, move |message| {
        let ClientMsg::Containers { req, request } = message else { return vec![] };
        let reply = match request {
            ContainerRequest::OwnEngine { .. } => {
                let now = if engines.len() > 1 { engines.remove(0) } else { engines[0].clone() };
                ContainerReply::OwnEngine { engine: Some(now) }
            }
            ContainerRequest::Engines => ContainerReply::Engines(Engines {
                docker: Some("docker".into()),
                kubectl: None,
                engines: vec![Engine {
                    id: EngineId { kind: EngineKind::Docker, context: CONTEXT.into() },
                    endpoint: "unix:///engine.sock".into(),
                    current: true,
                }],
            }),
            _ => ContainerReply::Done,
        };
        vec![HostMsg::Containers { req: *req, reply }]
    })
}

fn commands(fake: &FakeHost) -> Vec<EngineCommand> {
    (controls(fake).into_iter())
        .filter_map(|message| match message {
            ClientMsg::Containers { request: ContainerRequest::Engine { command }, .. } => Some(command),
            _ => None,
        })
        .collect()
}

#[test]
fn status_tells_the_limits_and_what_went_wrong() {
    let refused = |port, domains| RefusedPort { port, udp: false, reason: None, domains };
    let refused = vec![refused(8080, false), refused(80, true)];
    let sites = vec![Site { domain: format!("web.{DOMAIN}"), container: "0123456789ab".repeat(5) }];
    let running = EngineStatus { containers: 2, refused, sites, ..status(EnginePhase::On) };
    let fake = host("engine-status", vec![OwnEngine { unshrunk: Some(32), ..engine(true, running) }]);
    let (code, out, err) = run("engine status", &fake.env);
    assert_eq!((code, err.as_str()), (exit::OK, ""));
    for line in [
        "Running",
        "Containers: 2",
        if cfg!(windows) { "Disk: 1.5 GB used" } else { "128 GB of disk (1.5 GB used)" },
        "Port 8080/tcp is not open here: another program is using it",
        "Port 80/tcp is not open here for local domains over http, published ports still work: another program",
        "`runode engine domains`",
        &format!("  web.{DOMAIN}  container 0123456789ab\n"),
        "The disk could not be shrunk to 32 GB",
    ] {
        assert!(out.contains(line), "{line}: {out}");
    }
    let (_, out, _) = run("engine status --json", &fake.env);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((&json["enabled"], &json["status"]["containers"]), (&true.into(), &2.into()));
}

#[test]
fn enable_waits_until_the_engine_is_ready() {
    let download = Some(Download { got: 34_000_000, total: 68_000_000 });
    let fake = host(
        "engine-enable",
        vec![
            engine(true, EngineStatus { download, ..status(EnginePhase::Starting) }),
            engine(true, status(EnginePhase::Starting)),
            engine(true, status(EnginePhase::On)),
        ],
    );
    let (code, out, err) = run("engine enable", &fake.env);
    assert_eq!((code, err.as_str()), (exit::OK, ""));
    assert_eq!(
        out,
        format!("Downloading: 50% of 68 MB\nReady. Use it with `docker --context {CONTEXT}`, or just `docker`.\n")
    );
    // 没说设不设成默认的，由引擎看有没有别的可连。
    assert_eq!(commands(&fake), [EngineCommand::Enable { current: None }]);

    let (code, ..) = run("engine enable --default", &fake.env);
    assert_eq!((code, commands(&fake)), (exit::OK, vec![EngineCommand::Enable { current: Some(true) }]));
}

#[test]
fn a_failed_start_says_why() {
    let problem = Some("no space left".to_owned());
    let fake = host(
        "engine-fails",
        vec![
            engine(true, status(EnginePhase::Starting)),
            engine(true, EngineStatus { problem, ..status(EnginePhase::Off) }),
        ],
    );
    let (code, _, err) = run("engine enable", &fake.env);
    assert_ne!(code, exit::OK);
    assert!(err.contains("no space left"), "{err}");
}

#[test]
fn an_engine_that_docker_cannot_find_is_not_ready() {
    let docker_unlinked = Some("there is already a docker context".to_owned());
    // k3s 的原因另说。
    let kubernetes_problem = Some("k3s quit".to_owned());
    let on = EngineStatus { docker_unlinked, kubernetes_problem, ..status(EnginePhase::On) };
    let fake = host("engine-unlinked", vec![engine(true, on)]);
    let (code, out, err) = run("engine enable", &fake.env);
    assert_ne!(code, exit::OK);
    assert!(!out.contains("Ready") && err.contains("already a docker context"), "{out}{err}");
    assert!(!err.contains("k3s"), "{err}");
    // 只启动的不管这个，`engine status` 里看得到。
    assert_eq!(run("engine start", &fake.env).0, exit::OK);
}

#[test]
fn k3s_changes_only_that_setting_and_needs_the_engine_on() {
    let ready = EngineStatus { kubernetes: true, ..status(EnginePhase::On) };
    let fake = host("engine-k3s", vec![engine(true, ready)]);
    let (code, ..) = run("engine k3s on", &fake.env);
    let settings = EngineSettings { kubernetes: true, ..SETTINGS };
    assert_eq!((code, commands(&fake)), (exit::OK, vec![EngineCommand::Set { settings }, EngineCommand::Start]));

    let fake = host("engine-k3s-off", vec![engine(false, status(EnginePhase::Off))]);
    let (code, _, err) = run("engine k3s on", &fake.env);
    assert_ne!(code, exit::OK);
    assert!(err.contains("runode engine enable"), "{err}");
    assert_eq!(commands(&fake), []);
}

#[test]
fn domains_waits_for_the_user_and_tells_how_to_use_them() {
    let on = engine(true, status(EnginePhase::On));
    let fake = host("engine-domains", vec![on.clone(), OwnEngine { domains_set_up: true, ..on }]);
    let (code, out, err) = run("engine domains", &fake.env);
    assert_eq!((code, err.as_str()), (exit::OK, ""));
    assert!(out.contains("agree on the screen"), "{out}");
    assert!(out.contains(&format!("https://NAME.{DOMAIN}")), "{out}");
    assert_eq!(commands(&fake), [EngineCommand::SetUpDomains]);
    // 同意过的不再说要等用户。
    let (code, out, _) = run("engine domains", &fake.env);
    assert_eq!((code, out.contains("agree on the screen")), (exit::OK, false), "{out}");
    let (_, out, _) = run("engine status", &fake.env);
    assert!(out.contains("Local domains: on, HTTPS certificate trusted\n"), "{out}");

    let fake = host("engine-domains-off", vec![engine(false, status(EnginePhase::Off))]);
    let (code, _, err) = run("engine domains", &fake.env);
    assert_ne!(code, exit::OK);
    assert!(err.contains("runode engine enable"), "{err}");
    assert_eq!(commands(&fake), []);
}

#[test]
fn delete_needs_yes() {
    let fake = host("engine-delete", vec![engine(true, status(EnginePhase::Off))]);
    let (code, _, err) = run("engine delete", &fake.env);
    assert_ne!(code, exit::OK);
    assert!(err.contains("--yes"), "{err}");
    assert_eq!(commands(&fake), []);
    let (code, ..) = run("engine delete --yes", &fake.env);
    assert_eq!((code, commands(&fake)), (exit::OK, vec![EngineCommand::Delete]));
}
