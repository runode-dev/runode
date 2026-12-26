//! `runode simulator`：宿主那台机器上的手机模拟器，列出、在 app 里看、新建、删除、开关机、装 app、读元素树、
//! 点按、打字和截图，都经宿主办。

use std::{
    io::{BufRead as _, IsTerminal as _, Write},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::simulator::{
    Simulator, SimulatorAction, SimulatorDownload, SimulatorDownloadStep, SimulatorModel, SimulatorPlatform,
    SimulatorState, SimulatorSystem,
};

use crate::{
    Env,
    client::{Connection, kind},
    output::{plain, table},
    spec::PLATFORMS,
};

/// 列模拟器最多等这么久：管模拟器的进程没在跑时要先拉起来。
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// 办一件事最多等这么久：第一次开机、装一个大 app 都要几分钟。
const ACTION_TIMEOUT: Duration = Duration::from_secs(360);
/// 列系统最多等这么久：要上网查好几份清单。
const SYSTEMS_TIMEOUT: Duration = Duration::from_secs(90);
/// 下载时每隔这么久问一次进度。
const DOWNLOAD_POLL: Duration = Duration::from_secs(1);

pub(crate) fn list(env: &Env, json: bool, out: &mut dyn Write) -> Result<()> {
    let connection = Connection::open(env)?;
    let (platforms, simulators) = load(&connection, Instant::now() + LIST_TIMEOUT)?;
    if json {
        serde_json::to_writer_pretty(&mut *out, &simulators)?;
        writeln!(out)?;
        return Ok(());
    }
    if platforms.is_empty() {
        writeln!(out, "No simulators here: found no Xcode, no Android SDK with its emulator, no DevEco Studio.")?;
        return Ok(());
    }
    if simulators.is_empty() {
        writeln!(out, "No simulators yet. Create one with `runode simulator create PLATFORM NAME`.")?;
        return Ok(());
    }
    let rows = simulators.iter().map(|simulator| {
        vec![
            simulator.name.clone(),
            platform_name(simulator.id.platform).into(),
            simulator.system.clone(),
            if simulator.out_of_reach { "unreachable" } else { state_name(simulator.state) }.into(),
            simulator.id.id.clone(),
        ]
    });
    table(&["NAME", "PLATFORM", "SYSTEM", "STATE", "ID"], rows, out)
}

/// 对 `device` 指的那台办 `action`，没指时是唯一开着的那台。
pub(crate) fn perform(env: &Env, device: Option<&str>, mut action: SimulatorAction) -> Result<()> {
    if let SimulatorAction::Install { path } | SimulatorAction::Screenshot { path } = &mut action {
        *path = std::path::absolute(&*path)?;
    }
    let connection = Connection::open(env)?;
    let (_, simulators) = load(&connection, Instant::now() + LIST_TIMEOUT)?;
    let simulator = match (&action, device) {
        (SimulatorAction::Delete, Some(device)) => find_exact(&simulators, device)?,
        _ => find(&simulators, device)?,
    };
    let simulator = simulator.id.clone();
    let req = connection.req();
    connection.send(&ClientMsg::Simulator { req, simulator, action })?;
    match connection.reply_by(Instant::now() + ACTION_TIMEOUT)? {
        HostMsg::Done { .. } => Ok(()),
        other => bail!("unexpected answer: {}", kind(&other)),
    }
}

/// 在 app 里打开 `device` 指的那台的画面，没指时是唯一开着的那台。
pub(crate) fn show(env: &Env, device: Option<&str>) -> Result<()> {
    let connection = Connection::open(env)?;
    let (_, simulators) = load(&connection, Instant::now() + LIST_TIMEOUT)?;
    let Simulator { id, name, .. } = find(&simulators, device)?.clone();
    let req = connection.req();
    connection.request_done(&ClientMsg::ShowSimulator { req, simulator: id, name })
}

/// 打印 `device` 指的那台屏幕上的元素，没指时是唯一开着的那台。
pub(crate) fn elements(env: &Env, device: Option<&str>, json: bool, out: &mut dyn Write) -> Result<()> {
    let connection = Connection::open(env)?;
    let (_, simulators) = load(&connection, Instant::now() + LIST_TIMEOUT)?;
    let simulator = find(&simulators, device)?.id.clone();
    let req = connection.req();
    connection.send(&ClientMsg::ListSimulatorElements { req, simulator })?;
    let elements = match connection.reply_by(Instant::now() + LIST_TIMEOUT)? {
        HostMsg::SimulatorElements { elements, .. } => elements,
        other => bail!("unexpected answer: {}", kind(&other)),
    };
    if json {
        serde_json::to_writer_pretty(&mut *out, &elements)?;
        writeln!(out)?;
        return Ok(());
    }
    for element in &elements {
        write!(out, "{:width$}{}", "", element.kind, width = 2 * element.depth as usize)?;
        // 名字和值照字符串的写法打印，换行和控制字符都转义了，一个元素总是一行。
        if !element.label.is_empty() {
            write!(out, " {:?}", element.label)?;
        }
        if !element.value.is_empty() {
            write!(out, " ={:?}", element.value)?;
        }
        if !element.id.is_empty() {
            write!(out, " #{}", plain(&element.id))?;
        }
        let middle = |from: i32, size: u32| i64::from(from) + i64::from(size / 2);
        let (x, y) = (middle(element.x, element.width), middle(element.y, element.height));
        write!(out, " {x},{y} {}x{}", element.width, element.height)?;
        if !element.enabled {
            write!(out, " disabled")?;
        }
        if element.focused {
            write!(out, " focused")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

/// 装了工具的平台和模拟器，等回话等到 `deadline` 为止。
pub(crate) fn load(connection: &Connection, deadline: Instant) -> Result<(Vec<SimulatorPlatform>, Vec<Simulator>)> {
    let req = connection.req();
    connection.send(&ClientMsg::ListSimulators { req, platforms_only: false })?;
    match connection.reply_by(deadline)? {
        HostMsg::Simulators { platforms, simulators, .. } => Ok((platforms, simulators)),
        other => bail!("unexpected answer: {}", kind(&other)),
    }
}

/// `device` 指的那台：标识或名字，不分大小写；没有正好对上的时，找标识以它开头或名字里带它的。对上几台时只有一台
/// 开着就是它。没给时是唯一开着的那台。操作不了的开着也不算。
fn find<'a>(simulators: &'a [Simulator], device: Option<&str>) -> Result<&'a Simulator> {
    let running = |simulator: &&Simulator| simulator.state != SimulatorState::Shutdown && !simulator.out_of_reach;
    let Some(device) = device else {
        let open: Vec<_> = simulators.iter().filter(running).collect();
        return match open[..] {
            [only] => Ok(only),
            [] => Err(anyhow!("no simulator is running; start one with `runode simulator boot DEVICE`")),
            _ => Err(anyhow!("several simulators are running, say which with --device:\n{}", names(&open))),
        };
    };
    let wanted = device.to_lowercase();
    let close = |simulator: &&Simulator| {
        simulator.id.id.to_lowercase().starts_with(&wanted) || simulator.name.to_lowercase().contains(&wanted)
    };
    let mut found = exact(simulators, device);
    if found.is_empty() {
        found = simulators.iter().filter(close).collect();
    }
    let open: Vec<_> = found.iter().copied().filter(running).collect();
    match (&found[..], &open[..]) {
        ([only], _) | (_, [only]) => reachable(only),
        ([], _) => Err(anyhow!("no simulator {device}; `runode simulator list` shows them")),
        _ => Err(anyhow!("{device} matches several simulators, use an id:\n{}", names(&found))),
    }
}

/// 要删的那一台：标识或名字写全了、而且只有一台对得上才算。
fn find_exact<'a>(simulators: &'a [Simulator], device: &str) -> Result<&'a Simulator> {
    match exact(simulators, device)[..] {
        [only] => reachable(only),
        [] => Err(anyhow!("no simulator is named exactly {device}; `runode simulator list` shows names and ids")),
        ref several => Err(anyhow!("{device} matches several simulators, use an id:\n{}", names(several))),
    }
}

/// `simulator`，操作不了的报错。
fn reachable(simulator: &Simulator) -> Result<&Simulator> {
    if simulator.out_of_reach {
        let reason = match simulator.id.platform {
            SimulatorPlatform::Ios => "only iPhones and iPads can be operated",
            _ => "another program opened it in a place of its own",
        };
        bail!("runode cannot reach {}: {reason}", plain(&simulator.name));
    }
    Ok(simulator)
}

/// 标识或名字正好是 `device` 的，不分大小写。
fn exact<'a>(simulators: &'a [Simulator], device: &str) -> Vec<&'a Simulator> {
    let wanted = device.to_lowercase();
    let is = |simulator: &&Simulator| [&simulator.id.id, &simulator.name].iter().any(|it| it.to_lowercase() == wanted);
    simulators.iter().filter(is).collect()
}

fn names(simulators: &[&Simulator]) -> String {
    let lines: Vec<_> = simulators
        .iter()
        .map(|simulator| format!("  {}  {} ({})", simulator.id.id, simulator.name, simulator.system))
        .collect();
    lines.join("\n")
}

fn platform_name(platform: SimulatorPlatform) -> &'static str {
    PLATFORMS.iter().find(|(_, known)| *known == platform).map_or("", |(name, _)| name)
}

pub(crate) fn systems(
    env: &Env,
    platform: SimulatorPlatform,
    all: bool,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let systems = load_systems(&Connection::open(env)?, platform, all)?;
    if json {
        serde_json::to_writer_pretty(&mut *out, &systems)?;
        writeln!(out)?;
        return Ok(());
    }
    if systems.is_empty() {
        let name = platform_name(platform);
        writeln!(out, "No systems downloaded. `runode simulator systems {name} --all` lists what can be.")?;
        return Ok(());
    }
    let rows = systems.iter().map(|system| {
        let size = system.size.map_or(String::new(), |size| format!("{:.1} GB", size as f64 / 1e9));
        let state = if system.downloaded { "downloaded" } else { "available" };
        vec![system.name.clone(), system.detail.clone(), state.into(), size, system.id.clone()]
    });
    table(&["SYSTEM", "KIND", "STATE", "SIZE", "ID"], rows, out)
}

pub(crate) fn models(
    env: &Env,
    platform: SimulatorPlatform,
    system: Option<&str>,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let systems = load_systems(&Connection::open(env)?, platform, false)?;
    let models = &pick_system(&systems, platform, system, None)?.models;
    if json {
        serde_json::to_writer_pretty(&mut *out, models)?;
        writeln!(out)?;
        return Ok(());
    }
    table(&["MODEL", "ID"], models.iter().map(|model| vec![model.name.clone(), model.id.clone()]), out)
}

/// 新建一台模拟器，打印它的标识。
pub(crate) fn create(
    env: &Env,
    platform: SimulatorPlatform,
    name: String,
    system: Option<&str>,
    model: Option<&str>,
    out: &mut dyn Write,
) -> Result<()> {
    let connection = Connection::open(env)?;
    let systems = load_systems(&connection, platform, false)?;
    let system = pick_system(&systems, platform, system, model)?;
    let model = find_model(system, model).ok_or_else(|| {
        let platform = platform_name(platform);
        anyhow!("no such model on {}; `runode simulator models {platform}` lists them", system.name)
    })?;
    let req = connection.req();
    let (system, model) = (system.id.clone(), model.id.clone());
    connection.send(&ClientMsg::CreateSimulator { req, platform, name, system, model })?;
    match connection.reply_by(Instant::now() + ACTION_TIMEOUT)? {
        HostMsg::SimulatorCreated { simulator, .. } => Ok(writeln!(out, "{}", plain(&simulator.id))?),
        other => bail!("unexpected answer: {}", kind(&other)),
    }
}

/// 下载 `platform` 的 `system`，等它下完。命令被中断了，下载照样继续。
pub(crate) fn download(env: &Env, platform: SimulatorPlatform, system: &str, out: &mut dyn Write) -> Result<()> {
    let connection = Connection::open(env)?;
    let systems = load_systems(&connection, platform, true)?;
    let named: Vec<_> = systems.iter().filter(|it| same(system, &it.id) || same(system, &it.name)).collect();
    let system = match named[..] {
        [] => bail!("no such system; `runode simulator systems {} --all` lists them", platform_name(platform)),
        [system] => system,
        _ => bail!(several(system, &named)),
    };
    if system.downloaded {
        writeln!(out, "{} is already downloaded.", system.name)?;
        return Ok(());
    }
    let ask = |step| -> Result<SimulatorDownload> {
        let req = connection.req();
        let system = system.id.clone();
        connection.send(&ClientMsg::DownloadSimulatorSystem { req, platform, system, step })?;
        match connection.reply_by(Instant::now() + LIST_TIMEOUT)? {
            HostMsg::SimulatorDownload { download, .. } => Ok(download),
            other => bail!("unexpected answer: {}", kind(&other)),
        }
    };
    let mut agreed = String::new();
    let mut state = ask(SimulatorDownloadStep::Start { agreed: agreed.clone() })?;
    let mut told = None;
    loop {
        match state {
            SimulatorDownload::Running { percent } => {
                // 每多一成说一次。
                let tenth = percent.map(|percent| percent / 10 * 10);
                if tenth.is_some() && tenth != told {
                    writeln!(out, "Downloading {}: {}%", system.name, tenth.unwrap_or_default())?;
                    out.flush()?;
                    told = tenth;
                }
                thread::sleep(DOWNLOAD_POLL);
                state = ask(SimulatorDownloadStep::Check)?;
            }
            SimulatorDownload::License { text } => {
                writeln!(out, "{}", plain_lines(&text))?;
                if !agrees(out)? {
                    bail!("not downloaded: the licence was not accepted");
                }
                agreed.push_str(&text);
                state = ask(SimulatorDownloadStep::Start { agreed: agreed.clone() })?;
            }
            SimulatorDownload::NoRoom { needed, free } => {
                let gb = |bytes: u64| bytes as f64 / 1e9;
                bail!("not enough disk space: it needs {:.1} GB, {:.1} GB are free", gb(needed), gb(free));
            }
            SimulatorDownload::Failed { reason } => bail!("cannot download {}: {reason}", system.name),
            SimulatorDownload::Idle => bail!("the download was cancelled"),
            SimulatorDownload::Done => return Ok(writeln!(out, "Downloaded {}.", system.name)?),
        }
    }
}

/// 问人同不同意刚打印的许可协议。只认终端里的人的回答，脚本和 agent 不能替他答。
fn agrees(out: &mut dyn Write) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("the licence above must be accepted by a person: run this command in a terminal");
    }
    write!(out, "Accept this licence? (y/N): ")?;
    out.flush()?;
    let mut answer = String::new();
    stdin.lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// 去掉每一行里的控制字符，换行留着。
fn plain_lines(text: &str) -> String {
    text.lines().map(plain).collect::<Vec<_>>().join("\n")
}

fn load_systems(connection: &Connection, platform: SimulatorPlatform, all: bool) -> Result<Vec<SimulatorSystem>> {
    let req = connection.req();
    connection.send(&ClientMsg::ListSimulatorSystems { req, platform, downloadable: all })?;
    match connection.reply_by(Instant::now() + SYSTEMS_TIMEOUT)? {
        HostMsg::SimulatorSystems { systems, .. } => Ok(systems),
        other => bail!("unexpected answer: {}", kind(&other)),
    }
}

/// 下载过的 `systems` 里标识或名字是 `wanted` 的那个，没给时是最新的。只有一部分有机型 `model` 时从那一部分里挑。
fn pick_system<'a>(
    systems: &'a [SimulatorSystem],
    platform: SimulatorPlatform,
    wanted: Option<&str>,
    model: Option<&str>,
) -> Result<&'a SimulatorSystem> {
    let mut found: Vec<_> = systems
        .iter()
        .filter(|it| wanted.is_none_or(|wanted| same(wanted, &it.id) || same(wanted, &it.name)))
        .collect();
    if found.iter().any(|it| find_model(it, model).is_some()) {
        found.retain(|it| find_model(it, model).is_some());
    }
    let platform = platform_name(platform);
    match (found[..].first(), wanted) {
        (Some(_), Some(wanted)) if found.len() > 1 => bail!(several(wanted, &found)),
        (Some(system), _) => Ok(system),
        (None, Some(wanted)) => {
            bail!("{wanted} is not downloaded; get it with `runode simulator download {platform} SYSTEM`")
        }
        (None, None) => bail!("no system is downloaded; `runode simulator systems {platform} --all` lists them"),
    }
}

/// `system` 上标识或名字是 `wanted` 的机型，没给时是最新的。
fn find_model<'a>(system: &'a SimulatorSystem, wanted: Option<&str>) -> Option<&'a SimulatorModel> {
    system.models.iter().find(|it| wanted.is_none_or(|wanted| same(wanted, &it.id) || same(wanted, &it.name)))
}

/// 几个系统都叫 `name` 时怎么说。
fn several(name: &str, systems: &[&SimulatorSystem]) -> String {
    let ids: Vec<_> = systems.iter().map(|system| plain(&system.id)).collect();
    format!("several systems are called {name}, use an id: {}", ids.join(", "))
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

pub(crate) fn state_name(state: SimulatorState) -> &'static str {
    match state {
        SimulatorState::Shutdown => "shutdown",
        SimulatorState::Booting => "booting",
        SimulatorState::Booted => "booted",
    }
}
