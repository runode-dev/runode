//! Android 模拟器：列出 AVD，用 SDK 里的 `emulator` 开机、`adb` 管理，画面和输入经 scrcpy-server（`scrcpy`）。
//! 只管模拟器，不碰接着的真机。

mod elements;
mod scrcpy;
mod sdk;
mod systems;

use std::{
    fs, io,
    path::Path,
    process::Command,
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use runode_types::simulator::{
    Simulator, SimulatorAction, SimulatorElement, SimulatorId, SimulatorPlatform, SimulatorState,
};

pub(crate) use scrcpy::Phone;
use sdk::Sdk;
pub(crate) use systems::{NoTools, create, download_plan, systems};

use crate::tool::{self, POLL, QUICK, shell_quoted};

/// 起了模拟器以后，adb 最多过这么久认出它。
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// 开机最多等这么久：第一次开机要建数据分区。
const BOOT_TIMEOUT: Duration = Duration::from_secs(300);
/// 关机最多等这么久：默认要把内存存成快照。
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(60);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) fn available() -> bool {
    Sdk::find().is_some()
}

pub(crate) fn list() -> io::Result<Vec<Simulator>> {
    let Some(sdk) = Sdk::find() else { return Ok(Vec::new()) };
    let running = sdk.running()?;
    let mut avds = sdk::avds();
    // AVD 放在别的目录里的，开着时照样能看、能操作，只是读不到它的配置。
    for emulator in &running {
        let name = &emulator.avd;
        if avds.iter().all(|avd| avd.name != *name) {
            let system = SimulatorPlatform::Android.system_name().into();
            avds.push(sdk::Avd { name: name.clone(), display_name: name.replace('_', " "), system });
        }
    }
    Ok(avds
        .into_iter()
        .map(|avd| {
            let state = match running.iter().find(|emulator| emulator.avd == avd.name) {
                Some(emulator) if emulator.booted(&sdk) => SimulatorState::Booted,
                Some(_) => SimulatorState::Booting,
                None => SimulatorState::Shutdown,
            };
            Simulator {
                id: SimulatorId { platform: SimulatorPlatform::Android, id: avd.name },
                name: avd.display_name,
                system: avd.system,
                state,
                unused: false,
                out_of_reach: false,
            }
        })
        .collect())
}

pub(crate) fn is_on(avd: &str) -> io::Result<bool> {
    Ok(found()?.running()?.iter().any(|emulator| emulator.avd == avd))
}

pub(crate) fn exists(avd: &str) -> io::Result<bool> {
    let home = sdk::avd_home().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cannot find the AVDs"))?;
    // 放 AVD 的盘没挂上时读不了目录，不能当成删掉了。
    fs::read_dir(&home)?;
    home.join(format!("{avd}.ini")).try_exists()
}

pub(crate) fn manage(avd: &str, action: &SimulatorAction, logs: &Path) -> io::Result<()> {
    let sdk = found()?;
    if *action == SimulatorAction::Boot {
        return boot(&sdk, avd, logs);
    }
    if *action == SimulatorAction::Delete {
        return systems::delete(&sdk, avd);
    }
    let _switching = (*action == SimulatorAction::Shutdown).then(switching);
    let serial = sdk.serial(avd)?;
    match action {
        SimulatorAction::Shutdown => {
            let attached = || Ok::<_, io::Error>(sdk.attached()?.iter().any(|(attached, _)| *attached == serial));
            // 手机重启 adbd 的那一会儿 adb 里没有它，等它回来再关，不然看不出它关没关完。
            let deadline = Instant::now() + QUICK;
            while !attached()? && Instant::now() < deadline {
                thread::sleep(POLL);
            }
            tool::run(sdk.console(&serial).arg("kill"), QUICK)?;
            let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
            while attached()? {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{avd} is still shutting down")));
                }
                thread::sleep(POLL);
            }
            Ok(())
        }
        SimulatorAction::Install { path } => {
            tool::run(sdk.adb(&serial).args(["install", "-r", "-t"]).arg(path), INSTALL_TIMEOUT).map(drop)
        }
        SimulatorAction::Launch { app } => {
            // 打不开时 am 照样成功退出，只在输出里说。
            let said = tool::text(sdk.adb(&serial).args(["shell", "am", "start", &shell_quoted(app)]), QUICK)?;
            match said.lines().find(|line| line.starts_with("Error")) {
                Some(error) => Err(io::Error::other(format!("cannot open {app}: {error}"))),
                None => Ok(()),
            }
        }
        SimulatorAction::Screenshot { path } => {
            fs::write(path, tool::run(sdk.adb(&serial).args(["exec-out", "screencap", "-p"]), QUICK)?)
        }
        _ => unreachable!("handled by Controls"),
    }
}

/// 屏幕一直在动时 uiautomator 等不到它停下来，会失败。
pub(crate) fn elements(avd: &str) -> io::Result<Vec<SimulatorElement>> {
    let sdk = found()?;
    let mut dump = sdk.adb(&sdk.serial(avd)?);
    let said = tool::text(dump.args(["exec-out", "uiautomator", "dump", "--compressed", "/dev/tty"]), QUICK)?;
    // 做不成时它照样成功退出，只在输出里说。
    if !said.contains("<hierarchy") {
        return Err(io::Error::other(format!("cannot read the screen: {}", said.trim())));
    }
    Ok(elements::parse(&said))
}

pub(crate) fn screen_size(avd: &str) -> io::Result<(u32, u32)> {
    let sdk = found()?;
    sdk.screen_size(&sdk.serial(avd)?)
}

fn found() -> io::Result<Sdk> {
    Sdk::find().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cannot find the Android SDK"))
}

/// 起模拟器到 adb 认得出它为止、叫它关机到 adb 里没有它为止都拿着，一次只办一台。这两段里 `is_on` 都说它关着。
pub(crate) fn switching() -> MutexGuard<'static, ()> {
    static SWITCHING: Mutex<()> = Mutex::new(());
    SWITCHING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 开着的等它开机完成；关着的起一个，等到开机完成。
fn boot(sdk: &Sdk, avd: &str, logs: &Path) -> io::Result<()> {
    {
        let _switching = switching();
        if !is_on(avd)? {
            start(sdk, avd, logs)?;
        }
    }
    if wait_booted(avd)? {
        Ok(())
    } else {
        Err(io::Error::other(format!("{avd} shut down before it finished booting")))
    }
}

/// 不带窗口起模拟器，等到 adb 认得出它，认不出的结束掉。
fn start(sdk: &Sdk, avd: &str, logs: &Path) -> io::Result<()> {
    let mut command = Command::new(&sdk.emulator);
    command.args(["-avd", avd, "-no-window", "-no-audio", "-no-boot-anim"]);
    // 不带窗口时默认用软件渲染，帧率只有一半；Linux 上不一定有能用的显卡，留给它自己挑。
    #[cfg(any(target_os = "macos", windows))]
    command.args(["-gpu", "host"]);
    tool::launch(command, avd, logs, START_TIMEOUT, || is_on(avd))
}

/// 等开机完成；关着的、没开完就关了的返回 false。
pub(crate) fn wait_booted(avd: &str) -> io::Result<bool> {
    let sdk = found()?;
    let deadline = Instant::now() + BOOT_TIMEOUT;
    loop {
        match sdk.running()?.iter().find(|emulator| emulator.avd == avd) {
            None => return Ok(false),
            Some(emulator) if emulator.booted(&sdk) => return Ok(true),
            Some(_) if Instant::now() >= deadline => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{avd} is still booting")));
            }
            Some(_) => thread::sleep(POLL),
        }
    }
}
