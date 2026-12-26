//! 鸿蒙模拟器：用 DevEco 里的 `Emulator` 开关机，`hdc` 管理和输入（`phone`），画面从模拟器写的共享内存里读（`frames`）。
//! 只管模拟器，不碰接着的真机。

mod elements;
#[cfg(target_os = "macos")]
mod frames;
mod phone;
mod sdk;
mod systems;

use std::{
    fs, io,
    path::Path,
    process::Command,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use runode_types::simulator::{
    Simulator, SimulatorAction, SimulatorElement, SimulatorId, SimulatorPlatform, SimulatorState,
};
use serde::Deserialize;

pub(crate) use phone::Phone;
use sdk::Sdk;
pub(crate) use systems::{create, download_plan, systems};

use crate::tool::{self, POLL, QUICK, shell_quoted};

/// 起了模拟器以后，最多过这么久它自己说在跑。
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// 开机最多等这么久：第一次开机要建数据分区。
const BOOT_TIMEOUT: Duration = Duration::from_secs(300);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(60);
/// 上回开机的看护进程最多等这么久，还不退就照样起新的。
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(10);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) fn available() -> bool {
    Sdk::find().is_some()
}

pub(crate) fn list() -> io::Result<Vec<Simulator>> {
    let Some(sdk) = Sdk::find() else { return Ok(Vec::new()) };
    let instances = sdk.instances()?;
    let online = if instances.iter().any(sdk::Instance::is_on) { sdk.online()? } else { Vec::new() };
    Ok(instances
        .into_iter()
        .map(|instance| {
            let state = match online.iter().find(|(_, name)| *name == instance.name) {
                Some((serial, _)) if sdk.booted(serial) => SimulatorState::Booted,
                _ if instance.is_on() => SimulatorState::Booting,
                _ => SimulatorState::Shutdown,
            };
            Simulator {
                system: instance.system().to_owned(),
                id: SimulatorId { platform: SimulatorPlatform::Harmony, id: instance.name.clone() },
                name: instance.name,
                state,
                unused: false,
            }
        })
        .collect())
}

pub(crate) fn is_on(name: &str) -> io::Result<bool> {
    Ok(found()?.instances()?.iter().any(|instance| instance.name == name && instance.is_on()))
}

pub(crate) fn exists(name: &str) -> io::Result<bool> {
    Ok(found()?.instances()?.iter().any(|instance| instance.name == name))
}

pub(crate) fn manage(name: &str, action: &SimulatorAction, logs: &Path) -> io::Result<()> {
    let sdk = found()?;
    if *action == SimulatorAction::Boot {
        return boot(&sdk, name, logs);
    }
    if *action == SimulatorAction::Shutdown {
        return shut_down(&sdk, name);
    }
    if *action == SimulatorAction::Delete {
        return systems::delete(&sdk, name);
    }
    let serial = sdk.serial(name)?;
    match action {
        SimulatorAction::Install { path } => {
            // 装不上时 hdc 照样成功退出，只在输出里说。
            let said = sdk::said(sdk.hdc(&serial).args(["install", "-r"]).arg(path), INSTALL_TIMEOUT)?;
            if said.contains("install bundle successfully") {
                Ok(())
            } else {
                Err(io::Error::other(format!("cannot install {}: {}", path.display(), said.trim())))
            }
        }
        SimulatorAction::Launch { app } => {
            let bundle = shell_quoted(app);
            let ability = main_ability(&sdk.shell(&serial, &format!("bm dump -n {bundle}"))?)
                .ok_or_else(|| io::Error::other(format!("{app} is not installed or has nothing to open")))?;
            let said = sdk.shell(&serial, &format!("aa start -b {bundle} -a {}", shell_quoted(&ability)))?;
            if said.contains("start ability successfully") {
                Ok(())
            } else {
                Err(io::Error::other(format!("cannot open {app}: {}", said.trim())))
            }
        }
        SimulatorAction::Screenshot { path } => {
            // 同时截的几张各写各的文件。
            static TAKEN: AtomicU32 = AtomicU32::new(0);
            let remote = format!("/data/local/tmp/runode-{}.png", TAKEN.fetch_add(1, Ordering::Relaxed));
            let taken = sdk.shell(&serial, &format!("snapshot_display -f {remote} -t png"))?;
            if !taken.contains("success") {
                return Err(io::Error::other(format!("cannot take a screenshot: {}", taken.trim())));
            }
            let received = sdk::said(sdk.hdc(&serial).args(["file", "recv", &remote]).arg(path), QUICK);
            sdk.shell(&serial, &format!("rm {remote}"))?;
            received.map(drop)
        }
        _ => unreachable!("handled by Controls"),
    }
}

pub(crate) fn elements(name: &str) -> io::Result<Vec<SimulatorElement>> {
    let sdk = found()?;
    // 每次写一个新文件，同时来的几个不会读到写了一半的。
    let dump = "file=$(mktemp /data/local/tmp/runode.XXXXXX) && said=$(uitest dumpLayout -p $file) && cat $file \
                || echo \"$said\"; rm -f $file";
    let said = sdk.shell(&sdk.serial(name)?, dump)?;
    elements::parse(&said).map_err(|_| io::Error::other(format!("cannot read the screen: {}", said.trim())))
}

pub(crate) fn screen_size(name: &str) -> io::Result<(u32, u32)> {
    let sdk = found()?;
    Ok(sdk.display(&sdk.serial(name)?)?.size())
}

fn found() -> io::Result<Sdk> {
    Sdk::find().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cannot find DevEco Studio"))
}

/// 起模拟器到它说自己在跑为止、叫它关机到它说自己关着为止都拿着，一次只办一台。
pub(crate) fn switching() -> MutexGuard<'static, ()> {
    static SWITCHING: Mutex<()> = Mutex::new(());
    SWITCHING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 开机中的、hdc 还连不上的也关得掉。
fn shut_down(sdk: &Sdk, name: &str) -> io::Result<()> {
    let _switching = switching();
    if !is_on(name)? {
        return Err(io::Error::new(io::ErrorKind::NotConnected, format!("{name} is not running")));
    }
    tool::run(Command::new(&sdk.emulator).args(["-stop", name]), SHUTDOWN_TIMEOUT)?;
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    while is_on(name)? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{name} is still shutting down")));
        }
        thread::sleep(POLL);
    }
    Ok(())
}

/// 开着的等它开机完成；关着的起一个，等到开机完成。
fn boot(sdk: &Sdk, name: &str, logs: &Path) -> io::Result<()> {
    let start = {
        let _switching = switching();
        let start = !is_on(name)?;
        if start {
            wait_watchdog_gone(name)?;
            let mut command = Command::new(&sdk.emulator);
            // 不带 `-streamOutput` 时没有共享内存，看不了画面。
            command.args(["-start", name, "-noWindow", "-streamOutput", "-hdcPort", &sdk::free_port()?.to_string()]);
            tool::launch(command, name, logs, START_TIMEOUT, || is_on(name)).map_err(|err| {
                // 没同意过华为的协议时它打出全文、问同不同意，没人答就退出。
                let said = fs::read(tool::log_file(logs, name)).unwrap_or_default();
                if String::from_utf8_lossy(&said).contains("Please agree to the agreement") {
                    let emulator = sdk.emulator.display();
                    io::Error::other(format!(
                        "accept Huawei's licences first: run \"{emulator}\" -license in a terminal"
                    ))
                } else {
                    err
                }
            })?;
        }
        start
    };
    if !wait_booted(name)? {
        return Err(io::Error::other(format!("{name} shut down before it finished booting")));
    }
    if start {
        // 系统默认闲上半分钟就熄屏，熄了屏点不动，也没有画面。
        sdk.shell(&sdk.serial(name)?, &format!("power-shell timeout -o {}", i32::MAX))?;
    }
    Ok(())
}

/// 等上回开机的看护进程退掉，它比模拟器多留一会儿。新起的模拟器按同一个名字找看护进程，会把开机的进度报给旧的那个，自己
/// 的看护进程一直等不到，到点就当它卡住了、把它结束。
///
/// shortcut: Windows 上没有 `ps`，不等，在 Windows 上看得了鸿蒙的画面时补上。
fn wait_watchdog_gone(name: &str) -> io::Result<()> {
    let watchdog = format!("emulator-crash-service -socket {name}_crash ");
    let deadline = Instant::now() + WATCHDOG_TIMEOUT;
    while cfg!(unix)
        && tool::text(Command::new("/bin/ps").args(["-axww", "-o", "command="]), QUICK)?.contains(&watchdog)
        && Instant::now() < deadline
    {
        thread::sleep(POLL);
    }
    Ok(())
}

/// 等开机完成；关着的、没开完就关了的返回 false。
pub(crate) fn wait_booted(name: &str) -> io::Result<bool> {
    let sdk = found()?;
    let deadline = Instant::now() + BOOT_TIMEOUT;
    while is_on(name)? {
        if sdk.serial(name).is_ok_and(|serial| sdk.booted(&serial)) {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{name} is still booting")));
        }
        thread::sleep(POLL);
    }
    Ok(false)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bundle {
    main_entry: String,
    hap_module_infos: Vec<Module>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Module {
    name: String,
    main_ability: String,
}

/// `bm dump -n` 说的 app 从桌面打开的是哪个 ability；没装这个 app、它没有界面时为空。
fn main_ability(dump: &str) -> Option<String> {
    let bundle: Bundle = serde_json::from_str(&dump[dump.find('{')?..]).ok()?;
    let entry = bundle.hap_module_infos.into_iter().find(|module| module.name == bundle.main_entry)?;
    Some(entry.main_ability).filter(|ability| !ability.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_the_ability_of_the_entry_module() {
        let dump = r#"com.example.app:
{"mainEntry": "phone", "name": "com.example.app", "hapModuleInfos": [
    {"name": "library", "mainAbility": ""}, {"name": "phone", "mainAbility": "EntryAbility", "abilityInfos": []}]}
"#;
        assert_eq!(main_ability(dump).as_deref(), Some("EntryAbility"));
        assert_eq!(main_ability("error: failed to get information and the parameters may be wrong."), None);
        let service = r#"{"mainEntry": "a", "hapModuleInfos": [{"name": "a", "mainAbility": ""}]}"#;
        assert_eq!(main_ability(service), None);
    }
}
