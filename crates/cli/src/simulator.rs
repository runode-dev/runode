//! `runode simulator`：宿主那台机器上的手机模拟器，列出、在 app 里看、开关机、装 app、读元素树、
//! 点按、打字和截图，都经宿主办。

use std::{
    io::Write,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};
use runode_protocol::{ClientMsg, HostMsg};
use runode_types::simulator::{Simulator, SimulatorAction, SimulatorPlatform, SimulatorState};

use crate::{
    Env,
    client::{Connection, kind},
    output::{plain, table},
};

/// 列模拟器最多等这么久：管模拟器的进程没在跑时要先拉起来。
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// 办一件事最多等这么久：第一次开机、装一个大 app 都要几分钟。
const ACTION_TIMEOUT: Duration = Duration::from_secs(360);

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
        writeln!(out, "No simulators yet. Make one in Xcode, Android Studio or DevEco Studio.")?;
        return Ok(());
    }
    let rows = simulators.iter().map(|simulator| {
        vec![
            simulator.name.clone(),
            platform_name(simulator.id.platform).into(),
            simulator.system.clone(),
            state_name(simulator.state).into(),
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
    let simulator = find(&simulators, device)?.id.clone();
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
/// 开着就是它。没给时是唯一开着的那台。
fn find<'a>(simulators: &'a [Simulator], device: Option<&str>) -> Result<&'a Simulator> {
    let running = |simulator: &&Simulator| simulator.state != SimulatorState::Shutdown;
    let Some(device) = device else {
        let open: Vec<_> = simulators.iter().filter(running).collect();
        return match open[..] {
            [only] => Ok(only),
            [] => Err(anyhow!("no simulator is running; start one with `runode simulator boot DEVICE`")),
            _ => Err(anyhow!("several simulators are running, say which with --device:\n{}", names(&open))),
        };
    };
    let wanted = device.to_lowercase();
    let exact =
        |simulator: &&Simulator| simulator.id.id.to_lowercase() == wanted || simulator.name.to_lowercase() == wanted;
    let close = |simulator: &&Simulator| {
        simulator.id.id.to_lowercase().starts_with(&wanted) || simulator.name.to_lowercase().contains(&wanted)
    };
    let mut found: Vec<_> = simulators.iter().filter(exact).collect();
    if found.is_empty() {
        found = simulators.iter().filter(close).collect();
    }
    let open: Vec<_> = found.iter().copied().filter(running).collect();
    match (&found[..], &open[..]) {
        ([only], _) | (_, [only]) => Ok(only),
        ([], _) => Err(anyhow!("no simulator {device}; `runode simulator list` shows them")),
        _ => Err(anyhow!("{device} matches several simulators, use an id:\n{}", names(&found))),
    }
}

fn names(simulators: &[&Simulator]) -> String {
    let lines: Vec<_> = simulators
        .iter()
        .map(|simulator| format!("  {}  {} ({})", simulator.id.id, simulator.name, simulator.system))
        .collect();
    lines.join("\n")
}

fn platform_name(platform: SimulatorPlatform) -> &'static str {
    match platform {
        SimulatorPlatform::Ios => "ios",
        SimulatorPlatform::Android => "android",
        SimulatorPlatform::Harmony => "harmony",
    }
}

pub(crate) fn state_name(state: SimulatorState) -> &'static str {
    match state {
        SimulatorState::Shutdown => "shutdown",
        SimulatorState::Booting => "booting",
        SimulatorState::Booted => "booted",
    }
}
