//! 这台电脑上的手机模拟器，不碰界面：列出（`list`），开关机、删除、装 app、点按、截图（`perform`），读屏幕上的界面元素
//! （`elements`），看画面并操作（`Session`），新建（`systems`、`create`），下载新建要用的系统（`download`）。
//!
//! iOS 只在 macOS 上有：管理用 `simctl`，画面和输入用 Xcode 的私有框架（`ios`）。Android 用 SDK 里的 `emulator` 和
//! `adb`，画面和输入用放进模拟器里跑的 scrcpy-server（`android`）。鸿蒙用 DevEco 里的 `Emulator` 和 `hdc`，画面从模拟器写的
//! 共享内存里读（`harmony`）。没装某一端的工具时那一端是空的，不报错。

mod android;
mod download;
mod harmony;
mod input;
#[cfg(target_os = "macos")]
mod ios;
mod tool;

use std::{
    ffi::OsString,
    io,
    path::Path,
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

use runode_types::{
    screen::ScreenInput,
    simulator::{
        Simulator, SimulatorAction, SimulatorButton, SimulatorElement, SimulatorId, SimulatorPlatform, SimulatorState,
        SimulatorSystem,
    },
};

#[cfg(target_os = "macos")]
pub use objc2_io_surface::IOSurfaceRef;

pub use download::{download, downloading};
use input::{Controls, Device};

/// 每隔这么久看一次模拟器还开着没有。
const ALIVE_CHECK: Duration = Duration::from_secs(1);

/// 要什么样的画面。iOS 和鸿蒙交出的是没编过的画面，用不着这两项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Video {
    /// 长边最多多少像素；0 是不缩。
    pub max_side: u32,
    /// 平均码率，单位 bit/s。
    pub bit_rate: u32,
}

/// 看画面时 `Session` 交出的事件。
pub enum Event {
    /// 手机转了向，正着看时屏幕是这么多像素。
    Resized { width: u32, height: u32 },
    /// 编好的一帧 H.264，Annex B 码流，正着的。
    H264 { data: Vec<u8>, pts_us: i64 },
    /// 一帧没编过的画面，要按 `turn` 转正。同一块 `surface` 会被下一帧原地盖掉。
    #[cfg(target_os = "macos")]
    Surface { surface: Surface, turn: Turn },
    /// 画面断了，不会再有：模拟器关了机，或者那边出了错。
    Stopped(String),
}

/// 模拟器正在画的那块 IOSurface。
#[cfg(target_os = "macos")]
#[derive(Clone)]
pub struct Surface(pub objc2_core_foundation::CFRetained<IOSurfaceRef>);

// SAFETY: IOSurface 可以在任意线程上读，引用计数是原子的。
#[cfg(target_os = "macos")]
unsafe impl Send for Surface {}
// SAFETY: 同上。
#[cfg(target_os = "macos")]
unsafe impl Sync for Surface {}

/// 把画面转正要转多少。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Turn {
    #[default]
    None,
    /// 逆时针转 90 度。
    Left,
    /// 顺时针转 90 度。
    Right,
    Half,
}

impl Turn {
    /// 转完以后宽高对调了。
    pub fn swaps_sides(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// 转正以后的画面上的比例 (`x`, `y`) 落在转正之前的画面的哪里。
    pub fn undo(self, (x, y): (f64, f64)) -> (f64, f64) {
        match self {
            Self::None => (x, y),
            Self::Left => (1. - y, x),
            Self::Right => (y, 1. - x),
            Self::Half => (1. - x, 1. - y),
        }
    }
}

/// 按 `path` 而不是这个进程的 PATH 找 Android SDK 和 DevEco，只有第一次给的算数。
pub fn set_path(path: OsString) {
    tool::set_search_path(path);
}

/// 这台电脑上装了工具的平台。
pub fn platforms() -> Vec<SimulatorPlatform> {
    let mut platforms = Vec::new();
    #[cfg(target_os = "macos")]
    if ios::available() {
        platforms.push(SimulatorPlatform::Ios);
    }
    if android::available() {
        platforms.push(SimulatorPlatform::Android);
    }
    if harmony::available() {
        platforms.push(SimulatorPlatform::Harmony);
    }
    platforms
}

/// 这台电脑上的模拟器，按平台排。一端列不出来时记一条警告，照样给出别的。
pub fn list() -> Vec<Simulator> {
    let listings = [
        #[cfg(target_os = "macos")]
        (SimulatorPlatform::Ios, thread::spawn(ios::list)),
        (SimulatorPlatform::Android, thread::spawn(android::list)),
        (SimulatorPlatform::Harmony, thread::spawn(harmony::list)),
    ];
    let mut simulators = Vec::new();
    let mut complete = platforms();
    for (platform, listing) in listings {
        match listing.join() {
            Ok(Ok(found)) => simulators.extend(found),
            failed => {
                complete.retain(|listed| *listed != platform);
                if let Ok(Err(err)) = failed {
                    tracing::warn!("cannot list the {} simulators: {err}", platform.system_name());
                }
            }
        }
    }
    // shortcut: Windows 上没有 `ps`，别的程序开的不列，在 Windows 上看得了鸿蒙的画面时补上。
    if cfg!(unix) {
        match tool::processes() {
            Ok(processes) => {
                let others = out_of_reach(&processes, &simulators);
                // 没装工具、没列全的平台上，剩下的不一定是别的程序开的。
                simulators.extend(others.into_iter().filter(|other| complete.contains(&other.id.platform)));
            }
            Err(err) => tracing::warn!("cannot look for simulators of other programs: {err}"),
        }
    }
    simulators
}

/// `processes`（`ps` 列出的命令行，一行一个）里开着、`listed` 里却没有的：别的程序用它自己的目录或 adb 服务开的，SDK 的
/// 工具不列。
///
/// shortcut: 和 `listed` 里的一台重名时分不出来，不另列；有人碰上时改成连实例的目录一起比
fn out_of_reach(processes: &str, listed: &[Simulator]) -> Vec<Simulator> {
    let mut found: Vec<Simulator> = Vec::new();
    for line in processes.lines() {
        // 名字里可以有连着的空格，拼回去要和原来一样。
        let Some(id) = simulator_of(&line.split(' ').collect::<Vec<_>>()) else { continue };
        // iOS 的 `simctl` 全都列得出来，只有正在删的会剩下。
        if id.platform == SimulatorPlatform::Ios || listed.iter().chain(&found).any(|known| known.id == id) {
            continue;
        }
        found.push(Simulator {
            name: id.id.clone(),
            system: id.platform.system_name().into(),
            id,
            state: SimulatorState::Booted,
            unused: false,
            out_of_reach: true,
        });
    }
    found
}

/// `ps` 列出的一个进程的命令行，按空白切开的，是一台开着的模拟器；正在开机、关机的也算。
pub fn is_simulator_process(args: &[&str]) -> bool {
    simulator_of(args).is_some()
}

/// 命令行是 `args` 的进程是哪一台开着的模拟器。
fn simulator_of(args: &[&str]) -> Option<SimulatorId> {
    // Xcode 的预览和并行测试另有自己的目录放设备，`list` 不列它们。
    if args.first() == Some(&"launchd_sim") {
        let (_, device) = args.iter().find_map(|arg| arg.split_once("/CoreSimulator/Devices/"))?;
        let udid = device.split('/').next().unwrap_or_default();
        return Some(SimulatorId { platform: SimulatorPlatform::Ios, id: udid.into() });
    }
    // 程序的路径里可能有空格，切成了几段；AVD 也能写成 `@名字`。
    let options = args.iter().position(|arg| arg.starts_with(['-', '@']))?;
    let (program, options) = args.split_at(options);
    let last = program.last()?;
    if last.contains("/emulator/qemu/") && last.contains("/qemu-system-") {
        let avd = options.iter().find_map(|option| option.strip_prefix('@')).or_else(|| {
            let name = options.iter().position(|option| *option == "-avd")? + 1;
            options.get(name).copied()
        })?;
        return Some(SimulatorId { platform: SimulatorPlatform::Android, id: avd.into() });
    }
    if last.ends_with("/Emulator") && ["-start", "-hvd"].contains(&options[0]) {
        // 实例的名字里可能有空格。
        let name: Vec<_> = options[1..].iter().copied().take_while(|word| !word.starts_with('-')).collect();
        return Some(SimulatorId { platform: SimulatorPlatform::Harmony, id: name.join(" ") });
    }
    None
}

/// 模拟器 `id` 开着机，正在开机的也算。
pub fn is_on(id: &SimulatorId) -> io::Result<bool> {
    match id.platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => ios::is_on(&id.id),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => Err(no_ios()),
        SimulatorPlatform::Android => android::is_on(&id.id),
        SimulatorPlatform::Harmony => harmony::is_on(&id.id),
    }
}

/// 模拟器 `id` 还在，没有删掉；它的系统不在了、开不了机的也算。
pub fn exists(id: &SimulatorId) -> io::Result<bool> {
    match id.platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => ios::exists(&id.id),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => Err(no_ios()),
        SimulatorPlatform::Android => android::exists(&id.id),
        SimulatorPlatform::Harmony => harmony::exists(&id.id),
    }
}

/// 等开着的模拟器 `id` 开机完成；它关着，或者没开完就关了时返回 false。
pub fn wait_booted(id: &SimulatorId) -> io::Result<bool> {
    match id.platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => ios::wait_booted(&id.id),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => Err(no_ios()),
        SimulatorPlatform::Android => android::wait_booted(&id.id),
        SimulatorPlatform::Harmony => harmony::wait_booted(&id.id),
    }
}

/// 新建 `platform` 的模拟器时能挑的系统和机型，下载过的排在前面，新的排在前面。`downloadable` 时连还没下载的一起列，
/// 查不到有哪些能下载时报错。
pub fn systems(platform: SimulatorPlatform, downloadable: bool) -> io::Result<Vec<SimulatorSystem>> {
    match platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => ios::systems(downloadable),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => Err(no_ios()),
        SimulatorPlatform::Android => android::systems(downloadable),
        SimulatorPlatform::Harmony => harmony::systems(downloadable),
    }
}

/// 新建一台叫 `name` 的模拟器，不开机。`system` 和 `model` 是 `systems` 给的标识，系统要下载过。
pub fn create(platform: SimulatorPlatform, name: &str, system: &str, model: &str) -> io::Result<SimulatorId> {
    let id = match platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => ios::create(name, system, model),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => Err(no_ios()),
        SimulatorPlatform::Android => android::create(name, system, model),
        SimulatorPlatform::Harmony => harmony::create(name, system, model),
    }?;
    Ok(SimulatorId { platform, id })
}

/// 做不成是因为没装 Android SDK 的命令行工具。
pub fn lacks_android_tools(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|err| err.is::<android::NoTools>())
}

/// 怎么下载 `platform` 的 `system`。
fn download_plan(platform: SimulatorPlatform, system: &str) -> io::Result<download::Plan> {
    match platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => Ok(ios::download_plan(system)),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => Err(no_ios()),
        SimulatorPlatform::Android => android::download_plan(system),
        SimulatorPlatform::Harmony => harmony::download_plan(system),
    }
}

/// 对模拟器 `id` 做一件事，做完才返回。Android 和鸿蒙模拟器自己的日志写在 `logs` 目录里。
pub fn perform(id: &SimulatorId, action: &SimulatorAction, logs: &Path) -> io::Result<()> {
    // 正在起、正在关的那一段 `is_on` 说它关着，等过去再看。
    let _switching = (*action == SimulatorAction::Delete).then(|| match id.platform {
        SimulatorPlatform::Ios => None,
        SimulatorPlatform::Android => Some(android::switching()),
        SimulatorPlatform::Harmony => Some(harmony::switching()),
    });
    if *action == SimulatorAction::Delete && is_on(id)? {
        return Err(io::Error::other("it is running, shut it down first"));
    }
    let controls = || Ok::<_, io::Error>(Controls::new(open(id, None, Arc::new(|_| {}))?));
    match action {
        SimulatorAction::Tap { x, y } => controls()?.tap((*x, *y)),
        SimulatorAction::Swipe { from, to, duration_ms } => {
            controls()?.swipe(*from, *to, Duration::from_millis(u64::from(*duration_ms)))
        }
        SimulatorAction::Type { text } => controls()?.text(text),
        SimulatorAction::Press { button } => controls()?.press(*button),
        _ => match id.platform {
            #[cfg(target_os = "macos")]
            SimulatorPlatform::Ios => ios::manage(&id.id, action),
            #[cfg(not(target_os = "macos"))]
            SimulatorPlatform::Ios => Err(no_ios()),
            SimulatorPlatform::Android => android::manage(&id.id, action, logs),
            SimulatorPlatform::Harmony => harmony::manage(&id.id, action, logs),
        },
    }
}

/// 开着的模拟器 `id` 上最前面的 app 或系统弹窗的元素树，先父后子。
pub fn elements(id: &SimulatorId) -> io::Result<Vec<SimulatorElement>> {
    match id.platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => ios::elements(&id.id),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => Err(no_ios()),
        SimulatorPlatform::Android => android::elements(&id.id),
        SimulatorPlatform::Harmony => harmony::elements(&id.id),
    }
}

/// 开着的模拟器 `id` 正着看时屏幕有多少像素。
pub fn screen_size(id: &SimulatorId) -> io::Result<(u32, u32)> {
    match id.platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => ios::screen_size(&id.id),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => Err(no_ios()),
        SimulatorPlatform::Android => android::screen_size(&id.id),
        SimulatorPlatform::Harmony => harmony::screen_size(&id.id),
    }
}

type OnEvent = Arc<dyn Fn(Event) + Send + Sync>;

/// 接上开着的模拟器 `id`；给了 `video` 时把画面交给 `on_event`。
fn open(id: &SimulatorId, video: Option<Video>, on_event: OnEvent) -> io::Result<Arc<dyn Device>> {
    Ok(match id.platform {
        #[cfg(target_os = "macos")]
        SimulatorPlatform::Ios => Arc::new(ios::Phone::open(&id.id, video.is_some().then_some(on_event))?),
        #[cfg(not(target_os = "macos"))]
        SimulatorPlatform::Ios => return Err(no_ios()),
        SimulatorPlatform::Android => Arc::new(android::Phone::open(&id.id, video.map(|video| (video, on_event)))?),
        SimulatorPlatform::Harmony => Arc::new(harmony::Phone::open(&id.id, video.is_some().then_some(on_event))?),
    })
}

#[cfg(not(target_os = "macos"))]
fn no_ios() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "iOS simulators only run on a Mac")
}

/// 看着一台开着的模拟器，并把键鼠交给它。丢掉时断开，模拟器照常开着。
pub struct Session {
    device: Arc<dyn Device>,
    platform: SimulatorPlatform,
    video: Video,
    commands: mpsc::Sender<Command>,
    worker: Option<JoinHandle<()>>,
}

enum Command {
    Input(ScreenInput),
    Press(SimulatorButton),
    Refresh,
    /// 收工。
    Close,
}

impl Session {
    /// 接上开着的模拟器 `id`。`on_event` 在别的线程上收到画面，第一帧能独立解码；它返回 true 是接不上后面的帧了，要再来
    /// 一帧能独立解码的。
    pub fn open(
        id: &SimulatorId,
        video: Video,
        on_event: impl Fn(Event) -> bool + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let (commands, queue) = mpsc::channel();
        let refresh = commands.clone();
        let on_event: OnEvent = Arc::new(move |event| {
            if on_event(event) {
                let _ = refresh.send(Command::Refresh);
            }
        });
        let device = open(id, Some(video), on_event.clone())?;
        let controls = Controls::new(device.clone());
        let worker = thread::spawn(move || work(controls, &queue, &on_event));
        Ok(Self { device, platform: id.platform, video, commands, worker: Some(worker) })
    }

    /// 这条会话的画面就是 `video` 要的，不用重开。
    pub fn gives(&self, video: Video) -> bool {
        self.platform != SimulatorPlatform::Android || self.video == video
    }

    /// 把键鼠输入交给模拟器，不等它做完；做不成的记进日志。
    pub fn input(&self, input: ScreenInput) {
        let _ = self.commands.send(Command::Input(input));
    }

    /// 按一下机身上的键，不等它做完；做不成的记进日志。
    pub fn press(&self, button: SimulatorButton) {
        let _ = self.commands.send(Command::Press(button));
    }

    /// 马上再交一帧能独立解码的画面，屏幕没在动也交。
    pub fn refresh(&self) {
        if let Err(err) = self.device.refresh() {
            tracing::debug!("cannot refresh the simulator's picture: {err}");
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 依次办 `queue` 里的输入，滚轮停下后抬起合成拖动的手指，收工时抬起还按着的；模拟器关了机就报 `Event::Stopped` 收工。
fn work(mut controls: Controls, queue: &mpsc::Receiver<Command>, on_event: &OnEvent) {
    let mut next = None;
    loop {
        let wait = controls.scroll_wait().unwrap_or(ALIVE_CHECK);
        let done = match next.take().map_or_else(|| queue.recv_timeout(wait), Ok) {
            // 滚得比模拟器办得快时，积下的并成一次；夹在中间的指针只看最后到了哪里。
            Ok(Command::Input(ScreenInput::Scroll { mut dx, mut dy })) => {
                let mut pointer = None;
                next = queue.try_iter().find_map(|command| match command {
                    Command::Input(ScreenInput::Scroll { dx: more_x, dy: more_y }) => {
                        dx += more_x;
                        dy += more_y;
                        None
                    }
                    Command::Input(moved @ ScreenInput::MouseMove { .. }) => {
                        pointer = Some(moved);
                        None
                    }
                    other => Some(other),
                });
                let moved = pointer.map_or(Ok(()), |moved| controls.input(&moved));
                moved.and(controls.input(&ScreenInput::Scroll { dx, dy }))
            }
            Ok(Command::Input(input)) => controls.input(&input),
            Ok(Command::Press(button)) => controls.press(button),
            Ok(Command::Refresh) => controls.refresh(),
            Ok(Command::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !controls.alive() {
                    on_event(Event::Stopped("the simulator was shut down".into()));
                    return;
                }
                controls.end_scroll()
            }
        };
        if let Err(err) = done {
            tracing::warn!("cannot control the simulator: {err}");
        }
    }
    if let Err(err) = controls.release() {
        tracing::debug!("cannot lift the finger: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Xcode 预览用的设备、别的程序用的 QEMU、只是查一下就退出的 `Emulator`、命令行里提到模拟器的 shell 都不算。
    #[test]
    fn running_simulators_are_told_from_other_processes() {
        let is_simulator = |line: &str| is_simulator_process(&line.split_whitespace().collect::<Vec<_>>());
        for line in [
            "launchd_sim /Users/me/Library/Developer/CoreSimulator/Devices/A/data/var/run/launchd_bootstrap.plist",
            "/Volumes/My Disk/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -avd Pixel_9 -no-window",
            "/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64 @Pixel_9",
            "/Applications/DevEco-Studio.app/Contents/tools/emulator/Emulator -start Mate -noWindow",
        ] {
            assert!(is_simulator(line), "{line}");
        }
        for line in [
            "",
            "launchd_sim /Users/me/Library/Developer/Xcode/UserData/Previews/Simulator Devices/A/data/var/run/launchd_bootstrap.plist",
            "/opt/homebrew/bin/qemu-system-aarch64 -machine virt",
            "/Applications/DevEco-Studio.app/Contents/tools/emulator/Emulator -list -details",
            "/bin/zsh -c pgrep /sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64",
        ] {
            assert!(!is_simulator(line), "{line}");
        }
    }

    /// 列出来的不重复列；一台有好几个进程时只列一次。
    #[test]
    fn simulators_of_other_programs_are_found_among_the_processes() {
        let processes = "\
launchd_sim /Users/me/Library/Developer/CoreSimulator/Devices/A/data/var/run/launchd_bootstrap.plist
/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -avd Pixel_9 -no-window
/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless -port 5590 -avd theirs -no-window
bash /sdk/harmony/emulator/Emulator -start Mate 90  Pro -instancePath /their/emulators -noWindow
/sdk/harmony/emulator/Emulator.app/Contents/emulator/Emulator -start Mate 90  Pro -instancePath /their/emulators -noWindow
/sdk/harmony/emulator/Emulator.app/Contents/emulator/emulator-crash-service -socket Mate 90  Pro_crash
";
        let listed = Simulator {
            id: SimulatorId { platform: SimulatorPlatform::Android, id: "Pixel_9".into() },
            name: "Pixel 9".into(),
            system: "Android 16".into(),
            state: SimulatorState::Booted,
            unused: false,
            out_of_reach: false,
        };
        let found = out_of_reach(processes, &[listed]);
        let found: Vec<_> = found.iter().map(|it| (it.name.as_str(), it.system.as_str(), it.out_of_reach)).collect();
        assert_eq!(found, [("theirs", "Android", true), ("Mate 90  Pro", "HarmonyOS", true)]);
    }

    /// 积下的滚轮中间夹着指针的挪动也并成一次，别的操作照先后办。
    #[test]
    fn piled_up_scrolling_is_done_at_once() {
        let (fake, controls) = input::tests::controls();
        let (commands, queue) = mpsc::channel();
        for dy in [-20, -30] {
            commands.send(Command::Input(ScreenInput::MouseMove { x: 0.5, y: 0.5 })).unwrap();
            commands.send(Command::Input(ScreenInput::Scroll { dx: 0, dy })).unwrap();
        }
        commands.send(Command::Press(SimulatorButton::Home)).unwrap();
        commands.send(Command::Close).unwrap();
        let on_event: OnEvent = Arc::new(|_| {});
        work(controls, &queue, &on_event);
        assert_eq!(fake.take(), ["Down 200,400", "Move 200,388", "Move 200,338", "press Home", "Up 200,338"]);
    }
}
