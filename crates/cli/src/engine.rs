//! `runode engine`：宿主那台机器上自带的 Docker 引擎，看情况、启用停用、启动停止、开关 k3s，都经宿主办。

use std::{
    io::Write,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::{
    container::{ContainerReply, ContainerRequest, EngineId, EngineKind, WATCH_WAIT_SECS},
    engine::{CONTEXT, DOMAIN, EngineCommand, EnginePhase, EngineSettings, EngineStatus, OwnEngine},
};

use crate::{
    Env,
    client::{Connection, kind},
};

/// 问情况最多等这么久：管容器的进程没在跑时要先拉起来，等变化时本来就要等 `WATCH_WAIT_SECS`。
const ASK_TIMEOUT: Duration = Duration::from_secs(30 + WATCH_WAIT_SECS);
/// 办一件事最多等这么久：停下时先等每个容器自己退出。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
/// 系统会弹窗请用户同意的事最多等这么久。
const CONSENT_TIMEOUT: Duration = Duration::from_secs(600);

fn ask(connection: &Connection, request: ContainerRequest, timeout: Duration) -> Result<ContainerReply> {
    let req = connection.req();
    connection.send(&ClientMsg::Containers { req, request })?;
    match connection.reply_by(Instant::now() + timeout)? {
        HostMsg::Containers { reply, .. } => Ok(reply),
        other => bail!("unexpected answer: {}", kind(&other)),
    }
}

/// 自带的引擎怎么样了；有 `seen` 时等到和它不一样，或者等一阵没有变化。
fn load(connection: &Connection, seen: Option<EngineStatus>) -> Result<OwnEngine> {
    match ask(connection, ContainerRequest::OwnEngine { seen }, ASK_TIMEOUT)? {
        ContainerReply::OwnEngine { engine: Some(engine) } => Ok(engine),
        ContainerReply::OwnEngine { engine: None } => {
            bail!("Runode has no engine of its own for this computer; it uses the Docker installed here")
        }
        _ => bail!("unexpected answer"),
    }
}

fn command(connection: &Connection, command: EngineCommand) -> Result<()> {
    let timeout = match command {
        EngineCommand::SetUpDomains | EngineCommand::Delete => CONSENT_TIMEOUT,
        _ => COMMAND_TIMEOUT,
    };
    ask(connection, ContainerRequest::Engine { command }, timeout).map(drop)
}

pub(crate) fn status(env: &Env, json: bool, out: &mut dyn Write) -> Result<()> {
    let engine = load(&Connection::open(env)?, None)?;
    if json {
        serde_json::to_writer_pretty(&mut *out, &engine)?;
        writeln!(out)?;
        return Ok(());
    }
    if !engine.enabled {
        writeln!(out, "Off. `runode engine enable` turns it on{}.", download_note(&engine))?;
        return Ok(());
    }
    let OwnEngine { status, settings, .. } = &engine;
    let phase = match status.phase {
        EnginePhase::Off => "Stopped, starts when something connects",
        EnginePhase::Starting => "Starting",
        EnginePhase::On => "Running",
        EnginePhase::Stopping => "Stopping",
    };
    writeln!(out, "{phase}")?;
    if status.phase == EnginePhase::On {
        writeln!(out, "Containers: {}", status.containers)?;
    }
    let kubernetes = match (settings.kubernetes, status.kubernetes) {
        (false, _) => "off",
        (true, false) if status.phase == EnginePhase::On => "starting",
        (true, false) => "on",
        (true, true) => "on, ready",
    };
    writeln!(out, "Kubernetes (k3s): {kubernetes}")?;
    writeln!(out, "Docker context: {CONTEXT}")?;
    let domains = match (engine.domains_set_up, cfg!(windows)) {
        (true, _) => "on, HTTPS certificate trusted",
        (false, false) => "on, HTTPS certificate not trusted; `runode engine domains` changes that",
        (false, true) => "off; `runode engine domains` turns them on",
    };
    writeln!(out, "Local domains: {domains}")?;
    for site in &status.sites {
        // 照 `docker ps` 的写法只写 id 的前十二位。
        writeln!(out, "  {}  container {:.12}", site.domain, site.container)?;
    }
    let EngineSettings { cpus, memory, disk, idle_minutes, .. } = settings;
    let used = engine.disk_used as f64 / 1e9;
    // Windows 上核数、内存和磁盘归 WSL 统一管，设置里的不起作用。
    if cfg!(windows) {
        writeln!(out, "Disk: {used:.1} GB used")?;
    } else {
        writeln!(out, "Limits: {cpus} CPUs, {memory} GB of memory, {disk} GB of disk ({used:.1} GB used)")?;
    }
    match idle_minutes {
        0 => writeln!(out, "Stays on until stopped")?,
        minutes => writeln!(out, "Stops after {minutes} idle minutes")?,
    }
    if let Some(size) = engine.unshrunk {
        writeln!(
            out,
            "The disk could not be shrunk to {size} GB: what is in it does not fit, this computer is nearly out of space, or it was interrupted"
        )?;
    }
    for refused in &status.refused {
        let protocol = if refused.udp { "udp" } else { "tcp" };
        let reason = refused.reason.as_deref().unwrap_or("another program is using it");
        let what = match (refused.domains, refused.port) {
            (false, _) => "",
            (true, 53) => " to look up local domains, so none of them opens; published ports still work on localhost",
            (true, 443) => " for local domains over https, published ports still work",
            (true, _) => " for local domains over http, published ports still work",
        };
        writeln!(out, "Port {}/{protocol} is not open here{what}: {reason}", refused.port)?;
    }
    for (what, problem) in [
        ("Problem", &status.problem),
        ("Kubernetes problem", &status.kubernetes_problem),
        ("docker cannot find the engine", &status.docker_unlinked),
        ("kubectl cannot find k3s", &status.kubectl_unlinked),
    ] {
        if let Some(problem) = problem {
            writeln!(out, "{what}: {problem}")?;
        }
    }
    Ok(())
}

fn download_note(engine: &OwnEngine) -> String {
    match engine.to_download {
        0 => String::new(),
        bytes => format!(", after downloading {} MB", bytes.div_ceil(1_000_000)),
    }
}

pub(crate) fn enable(env: &Env, current: bool, out: &mut dyn Write) -> Result<()> {
    let connection = Connection::open(env)?;
    command(&connection, EngineCommand::Enable { current: current.then_some(true) })?;
    if let Some(reason) = wait(&connection, false, out)?.docker_unlinked {
        bail!("the engine is on, but docker cannot find it: {reason}");
    }
    // 没有别的引擎可连时，不要求也会设成默认的。
    let current = match ask(&connection, ContainerRequest::Engines, ASK_TIMEOUT)? {
        ContainerReply::Engines(engines) => {
            let docker = EngineId { kind: EngineKind::Docker, context: CONTEXT.into() };
            engines.engines.iter().any(|engine| engine.id == docker && engine.current)
        }
        _ => current,
    };
    writeln!(
        out,
        "Ready. Use it with `docker --context {CONTEXT}`{}.",
        if current { ", or just `docker`" } else { "" }
    )?;
    Ok(())
}

pub(crate) fn start(env: &Env, out: &mut dyn Write) -> Result<()> {
    let connection = Connection::open(env)?;
    enabled(&connection)?;
    command(&connection, EngineCommand::Start)?;
    wait(&connection, false, out).map(drop)
}

pub(crate) fn stop(env: &Env) -> Result<()> {
    command(&Connection::open(env)?, EngineCommand::Stop)
}

pub(crate) fn disable(env: &Env) -> Result<()> {
    command(&Connection::open(env)?, EngineCommand::Disable)
}

pub(crate) fn domains(env: &Env, out: &mut dyn Write) -> Result<()> {
    let connection = Connection::open(env)?;
    if !enabled(&connection)?.domains_set_up {
        writeln!(out, "Waiting for the user to agree on the screen of this computer")?;
        out.flush()?;
    }
    command(&connection, EngineCommand::SetUpDomains)?;
    writeln!(
        out,
        "Ready. Open a running container at https://NAME.{DOMAIN}, or a compose service at \
         https://SERVICE.PROJECT.{DOMAIN}, without publishing a port."
    )?;
    Ok(())
}

pub(crate) fn delete(env: &Env, yes: bool) -> Result<()> {
    if !yes {
        bail!("this deletes every image, container and volume in the engine; add --yes if you mean it");
    }
    command(&Connection::open(env)?, EngineCommand::Delete)
}

pub(crate) fn kubernetes(env: &Env, on: bool, out: &mut dyn Write) -> Result<()> {
    let connection = Connection::open(env)?;
    let engine = enabled(&connection)?;
    command(&connection, EngineCommand::Set { settings: EngineSettings { kubernetes: on, ..engine.settings } })?;
    if on {
        command(&connection, EngineCommand::Start)?;
        if let Some(reason) = wait(&connection, true, out)?.kubectl_unlinked {
            bail!("k3s is on, but kubectl cannot find it: {reason}");
        }
        writeln!(out, "Ready. Use it with `kubectl --context {CONTEXT}`.")?;
    }
    Ok(())
}

fn enabled(connection: &Connection) -> Result<OwnEngine> {
    let engine = load(connection, None)?;
    if !engine.enabled {
        bail!("the engine is off; `runode engine enable` turns it on{}", download_note(&engine));
    }
    Ok(engine)
}

/// 等引擎启动好，`kubernetes` 时等到 k3s 也能连，返回那时的情况；下载时每多一成说一次。
fn wait(connection: &Connection, kubernetes: bool, out: &mut dyn Write) -> Result<EngineStatus> {
    let mut told = None;
    let mut started = false;
    let mut status = load(connection, None)?.status;
    loop {
        if let Some(download) = status.download {
            let tenth = download.got * 10 / download.total.max(1) * 10;
            if told != Some(tenth) {
                writeln!(out, "Downloading: {tenth}% of {} MB", download.total.div_ceil(1_000_000))?;
                out.flush()?;
                told = Some(tenth);
            }
        }
        started |= status.phase != EnginePhase::Off;
        match status.phase {
            EnginePhase::On if !kubernetes || status.kubernetes => return Ok(status),
            EnginePhase::On if let Some(problem) = &status.kubernetes_problem => bail!("{problem}"),
            EnginePhase::Off if let Some(problem) = &status.problem => bail!("{problem}"),
            // 没看到它启动过，是刚吩咐完、还没来得及开始。
            EnginePhase::Off if started => bail!("it was stopped"),
            _ => {}
        }
        status = load(connection, Some(status))?.status;
    }
}
