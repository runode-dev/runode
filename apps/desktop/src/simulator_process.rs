//! `runode --simulator`：管手机模拟器的进程，由宿主所在的进程按需拉起，没有连接时自己退出。载入 Xcode 的私有框架、
//! 编码都在这里，崩了只断模拟器的画面。在 `simulator_socket_file` 上等两种连接：第一帧是
//! `ScreenClientMsg::SimulatorHello` 的看一台模拟器的画面并操作它，之后说 `runode_protocol::screen` 的话（`view`）；
//! 第一帧是 `answer` 认得的 `ClientMsg` 的问一件事，办完回一条
//! `HostMsg` 就结束（`answer`）。

use std::{
    io::{self, BufReader},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use runode_protocol::{
    ClientMsg, ErrorReason, Frame, HostMsg, read_frame_limited,
    screen::{Codec, SCREEN_VERSION, ScreenClientMsg, ScreenDisplay, ScreenHostMsg, StopCause},
    write_frame,
};
use runode_screen::AnnexB;
use runode_simulator::{Event, Session, Video};
#[cfg(target_os = "macos")]
use runode_types::simulator::SimulatorPlatform;
use runode_types::simulator::{SimulatorAction, SimulatorId};

use crate::{
    host_client::UnixStream,
    screen_process::{CONTROL_LIMIT, Outbox, VideoSink, even, listen, read_message, serve},
};

/// 连上模拟器进程，没有在跑的就拉起一个。
pub fn connect() -> io::Result<UnixStream> {
    let socket = runode_paths::Dirs::from_env()
        .simulator_socket_file()
        .ok_or_else(|| io::Error::other("no place for the simulator socket"))?;
    runode_host::connect_or_launch(&socket, || launch(&runode_paths::runode_exe()?))
}

#[cfg(not(windows))]
fn launch(exe: &Path) -> io::Result<()> {
    runode_host::launch_simulator(exe).map(drop)
}

/// 经 ssh 起在没有屏幕的会话里时起到屏幕上的会话里（`desktop_session`），模拟器才用得上显卡；交回的任务要拿到连上
/// 以后再放。
#[cfg(windows)]
fn launch(exe: &Path) -> io::Result<Option<crate::desktop_session::Scheduled>> {
    use crate::desktop_session::{Desktop, desktop, schedule};
    match desktop() {
        Desktop::Mine => schedule(exe, "--simulator").map(Some),
        _ => runode_host::launch_simulator(exe).map(|_| None),
    }
}

/// 跑模拟器进程，返回进程的退出码。
pub fn run() -> i32 {
    let dirs = runode_paths::Dirs::from_env();
    crate::logging::init_file(dirs.simulator_log_file());
    // 从程序坞打开的 app 拉起它时 PATH 里没有用户装的 adb。
    if let Some(path) = crate::process_env::user_path(None) {
        runode_simulator::set_path(path);
    }
    let (listener, socket, _lock) = match listen(&dirs, dirs.simulator_socket_file(), dirs.simulator_lock_file()) {
        Ok(listening) => listening,
        Err(err) => {
            // 多半是另一个模拟器进程已经在跑（两边同时拉起时由锁决出一个）。
            tracing::info!("the simulator process does not start: {err}");
            return 1;
        }
    };
    tracing::info!("simulator process {} listening on {}", std::process::id(), socket.display());
    serve(&listener, runode_simulator::downloading, connection);
    // 还锁着时删掉 socket 文件：放开锁以后路径可能已经归新的模拟器进程了。
    let _ = std::fs::remove_file(&socket);
    tracing::info!("simulator process {} exits", std::process::id());
    0
}

/// 服务一条连接，按第一帧分成看画面的和问一件事的。
fn connection(stream: UnixStream) -> io::Result<()> {
    let mut reader = BufReader::new(&stream);
    let Some(first) = read_frame_limited(&mut reader, CONTROL_LIMIT).map_err(io::Error::other)? else {
        return Ok(());
    };
    if let Ok(ScreenClientMsg::SimulatorHello { version, simulator, boot }) = first.message() {
        let outbox = Outbox::start(stream.try_clone()?)?;
        if version != SCREEN_VERSION {
            outbox.control(&ScreenHostMsg::Incompatible { version: SCREEN_VERSION });
            return Err(io::Error::other(format!("the client speaks screen version {version}")));
        }
        let on = if boot {
            perform(&simulator, &SimulatorAction::Boot).map(|()| true)
        } else {
            runode_simulator::wait_booted(&simulator)
        };
        // 开不了机的也关着，但要说的是为什么开不了。
        let failed = |err: &io::Error| {
            ScreenHostMsg::stopped(err.to_string(), deleted(&simulator).then_some(StopCause::Deleted))
        };
        if !on.inspect_err(|err| outbox.control(&failed(err)))? {
            outbox.control(&stopped(&simulator, "it is shut down".into()));
            return Ok(());
        }
        return view(&simulator, &mut reader, &outbox)
            .inspect_err(|err| outbox.control(&stopped(&simulator, err.to_string())));
    }
    let frame = Frame::control(&answer(first.message()?)).map_err(io::Error::other)?;
    write_frame(&mut &stream, frame.kind, frame.channel, &frame.payload).map_err(io::Error::other)
}

/// 办一件事，办完才回。
fn answer(request: ClientMsg) -> HostMsg {
    let (req, answer) = match request {
        ClientMsg::ListSimulators { req, platforms_only } => (
            Some(req),
            Ok(HostMsg::Simulators {
                req,
                platforms: runode_simulator::platforms(),
                simulators: if platforms_only { Vec::new() } else { runode_simulator::list() },
            }),
        ),
        ClientMsg::Simulator { req, simulator, action } => {
            (Some(req), perform(&simulator, &action).map(|()| HostMsg::Done { req }))
        }
        ClientMsg::ListSimulatorElements { req, simulator } => (
            Some(req),
            runode_simulator::elements(&simulator).map(|elements| HostMsg::SimulatorElements { req, elements }),
        ),
        ClientMsg::ListSimulatorSystems { req, platform, downloadable } => (
            Some(req),
            runode_simulator::systems(platform, downloadable).map(|systems| HostMsg::SimulatorSystems { req, systems }),
        ),
        ClientMsg::CreateSimulator { req, platform, name, system, model } => (
            Some(req),
            runode_simulator::create(platform, &name, &system, &model)
                .map(|simulator| HostMsg::SimulatorCreated { req, simulator }),
        ),
        ClientMsg::DownloadSimulatorSystem { req, platform, system, step } => {
            let download = runode_simulator::download(platform, &system, step);
            (Some(req), Ok(HostMsg::SimulatorDownload { req, download }))
        }
        _ => (None, Err(io::Error::other("not a simulator request"))),
    };
    answer.unwrap_or_else(|err| {
        let reason = runode_simulator::lacks_android_tools(&err).then_some(ErrorReason::NoAndroidCommandLineTools);
        HostMsg::Error { req, id: None, message: err.to_string(), reason }
    })
}

fn perform(simulator: &SimulatorId, action: &SimulatorAction) -> io::Result<()> {
    let logs = runode_paths::Dirs::from_env()
        .emulator_logs_dir()
        .ok_or_else(|| io::Error::other("no place for the emulator's log"))?;
    runode_simulator::perform(simulator, action, &logs)
}

/// 把开着的 `simulator` 的画面发给客户端，把它的输入交给模拟器，到对面断开为止。
fn view(simulator: &SimulatorId, reader: &mut impl io::Read, outbox: &Outbox) -> io::Result<()> {
    let picture = Arc::new(Picture {
        simulator: simulator.clone(),
        screen: Mutex::new(runode_simulator::screen_size(simulator)?),
        sink: Arc::new(VideoSink::new(outbox.clone())),
        annex_b: Mutex::default(),
        #[cfg(target_os = "macos")]
        feed: Mutex::default(),
    });
    outbox.control(&ScreenHostMsg::Ready {
        displays: vec![picture.display()],
        screen_capture: true,
        post_event: true,
        datagram: false,
    });
    let mut session: Option<Session> = None;
    while let Some(message) = read_message(reader)? {
        match message {
            ScreenClientMsg::Start { width, height, fps, bitrate, codecs, .. } => {
                let bitrate = bitrate.clamp(100_000, 100_000_000);
                let screen = *picture.screen.lock().unwrap_or_else(PoisonError::into_inner);
                let (width, height) = (even(width.clamp(16, screen.0)), even(height.clamp(16, screen.1)));
                let long = width.max(height);
                let whole = long >= even(screen.0.max(screen.1));
                let video = Video { max_side: if whole { 0 } else { long }, bit_rate: bitrate };
                if session.as_ref().is_some_and(|session| !session.gives(video)) {
                    session = None;
                }
                picture.start((width, height), fps.clamp(1, 120), bitrate, codecs)?;
                match &session {
                    Some(session) => session.refresh(),
                    None => {
                        let picture = picture.clone();
                        session = Some(Session::open(simulator, video, move |event| picture.show(event))?);
                    }
                }
            }
            ScreenClientMsg::Keyframe => {
                if !picture.request_keyframe()
                    && let Some(session) = &session
                {
                    session.refresh();
                }
            }
            ScreenClientMsg::Bitrate { bitrate } => picture.set_bitrate(bitrate.clamp(100_000, 100_000_000)),
            ScreenClientMsg::Input { input } => {
                if let Some(session) = &session {
                    session.input(input);
                }
            }
            ScreenClientMsg::Press { button } => {
                if let Some(session) = &session {
                    session.press(button);
                }
            }
            ScreenClientMsg::ScreenHello { .. } | ScreenClientMsg::SimulatorHello { .. } => {
                return Err(io::Error::other("a second hello"));
            }
            // 模拟器不用解锁，换不了显示模式，画面不走 UDP。
            ScreenClientMsg::Unlock { .. } | ScreenClientMsg::SetMode { .. } | ScreenClientMsg::Datagram { .. } => {}
        }
    }
    Ok(())
}

/// 因为 `reason` 看不了 `simulator` 了；它关着机、删掉了时说的是这个。
fn stopped(simulator: &SimulatorId, reason: String) -> ScreenHostMsg {
    let off = matches!(runode_simulator::is_on(simulator), Ok(false));
    let cause = off.then(|| if deleted(simulator) { StopCause::Deleted } else { StopCause::ShutDown });
    ScreenHostMsg::stopped(reason, cause)
}

/// `simulator` 已经删掉了；查不出来时不算，开着的也不算：AVD 放在别的目录里的开着时才找得到。
fn deleted(simulator: &SimulatorId) -> bool {
    matches!(runode_simulator::exists(simulator), Ok(false)) && matches!(runode_simulator::is_on(simulator), Ok(false))
}

/// 一条连接上在发的画面。
struct Picture {
    simulator: SimulatorId,
    /// 屏幕按现在的朝向有多少像素。
    screen: Mutex<(u32, u32)>,
    sink: Arc<VideoSink>,
    annex_b: Mutex<AnnexB>,
    /// 编没编过的画面的编码器；开始之前、转了向还没重新开始时为空，画面是模拟器编好的一直为空。
    #[cfg(target_os = "macos")]
    feed: Mutex<Option<runode_screen::SurfaceFeed>>,
}

impl Picture {
    fn display(&self) -> ScreenDisplay {
        let (width, height) = *self.screen.lock().unwrap_or_else(PoisonError::into_inner);
        ScreenDisplay {
            id: 0,
            width,
            height,
            pixel_width: width,
            pixel_height: height,
            modes: Vec::new(),
            changed: false,
        }
    }

    /// 按客户端要的尺寸重新开始发，从下一个关键帧起。
    fn start(&self, (width, height): (u32, u32), fps: u32, bitrate: u32, codecs: Vec<Codec>) -> io::Result<()> {
        // 旧编码器的帧都交出来以后才报开始，客户端不会把它们当成新画面的。
        #[cfg(target_os = "macos")]
        drop(self.feed.lock().unwrap_or_else(PoisonError::into_inner).take());
        self.sink.restart();
        self.sink.outbox.control(&ScreenHostMsg::Started { display: 0, width, height });
        #[cfg(target_os = "macos")]
        if self.simulator.platform != SimulatorPlatform::Android {
            let codecs = if codecs.is_empty() { vec![Codec::Hevc] } else { codecs };
            let keyframes: Arc<std::sync::OnceLock<runode_screen::Keyframes>> = Arc::default();
            let (sink, wanted) = (self.sink.clone(), keyframes.clone());
            let feed =
                runode_screen::SurfaceFeed::new((width, height), fps, bitrate, &codecs, move |event| match event {
                    runode_screen::Event::Frame(frame) => {
                        if sink.frame(&frame)
                            && let Some(keyframes) = wanted.get()
                        {
                            keyframes.request();
                        }
                    }
                    runode_screen::Event::Stopped(reason) => {
                        sink.outbox.control(&ScreenHostMsg::stopped(reason, None));
                    }
                })?;
            let _ = keyframes.set(feed.keyframes());
            *self.feed.lock().unwrap_or_else(PoisonError::into_inner) = Some(feed);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (fps, bitrate, codecs);
        Ok(())
    }

    /// 收下模拟器的一个事件，返回要不要它再给一帧能独立解码的画面。
    fn show(&self, event: Event) -> bool {
        match event {
            Event::Resized { width, height } => {
                *self.screen.lock().unwrap_or_else(PoisonError::into_inner) = (width, height);
                #[cfg(target_os = "macos")]
                drop(self.feed.lock().unwrap_or_else(PoisonError::into_inner).take());
                self.sink.outbox.control(&ScreenHostMsg::Displays { displays: vec![self.display()] });
                false
            }
            Event::H264 { data, pts_us } => {
                let frame = self.annex_b.lock().unwrap_or_else(PoisonError::into_inner).frame(&data, pts_us);
                frame.is_some_and(|frame| self.sink.frame(&frame))
            }
            #[cfg(target_os = "macos")]
            Event::Surface { surface, turn } => {
                use runode_simulator::Turn;
                let quarter_turns = match turn {
                    Turn::None => 0,
                    Turn::Right => 1,
                    Turn::Half => 2,
                    Turn::Left => 3,
                };
                if let Some(feed) = &*self.feed.lock().unwrap_or_else(PoisonError::into_inner)
                    && let Err(err) = feed.offer(&surface.0, quarter_turns)
                {
                    tracing::warn!("cannot encode the simulator's picture: {err}");
                }
                false
            }
            Event::Stopped(reason) => {
                self.sink.outbox.control(&stopped(&self.simulator, reason));
                false
            }
        }
    }

    /// 自己编画面时出一个关键帧，返回 true；画面是模拟器编好的，要它给时返回 false。
    fn request_keyframe(&self) -> bool {
        #[cfg(target_os = "macos")]
        if let Some(feed) = &*self.feed.lock().unwrap_or_else(PoisonError::into_inner) {
            feed.request_keyframe();
            return true;
        }
        false
    }

    /// 改自己编的画面的码率。模拟器编好的只能重开一路才改得了，不跟着改。
    fn set_bitrate(&self, bitrate: u32) {
        #[cfg(target_os = "macos")]
        if let Some(feed) = &*self.feed.lock().unwrap_or_else(PoisonError::into_inner)
            && let Err(err) = feed.set_bitrate(bitrate)
        {
            tracing::warn!("cannot change the bitrate: {err}");
        }
        #[cfg(not(target_os = "macos"))]
        let _ = bitrate;
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use runode_protocol::{FrameKind, read_frame, screen::decode_video};
    use runode_types::simulator::{SimulatorButton, SimulatorPlatform};

    use super::*;

    fn say(stream: &UnixStream, message: &impl serde::Serialize) {
        let frame = Frame::control(message).unwrap();
        write_frame(&mut &*stream, frame.kind, frame.channel, &frame.payload).unwrap();
    }

    /// 读到 `wanted` 认的控制消息为止，返回它。
    fn hear<T>(reader: &mut impl io::Read, wanted: impl Fn(ScreenHostMsg) -> Option<T>) -> T {
        loop {
            let frame = read_frame(reader).unwrap().unwrap();
            if frame.kind == FrameKind::Control
                && let Some(found) = wanted(frame.message().unwrap())
            {
                return found;
            }
        }
    }

    /// 环境变量里写的那台真的模拟器。
    fn simulator() -> SimulatorId {
        let simulator = std::env::var("RUNODE_TEST_SIMULATOR").unwrap();
        let (platform, id) = simulator.split_once(':').unwrap();
        let platform = match platform {
            "ios" => SimulatorPlatform::Ios,
            "android" => SimulatorPlatform::Android,
            "harmony" => SimulatorPlatform::Harmony,
            _ => panic!("no such platform: {platform}"),
        };
        SimulatorId { platform, id: id.into() }
    }

    /// 看 `simulator`，返回客户端那头和服务它的线程。
    fn look(simulator: &SimulatorId, boot: bool) -> (UnixStream, thread::JoinHandle<io::Result<()>>) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let served = thread::spawn(move || connection(theirs));
        say(&ours, &ScreenClientMsg::SimulatorHello { version: SCREEN_VERSION, simulator: simulator.clone(), boot });
        (ours, served)
    }

    fn ready(reader: &mut impl io::Read) -> (u32, u32) {
        hear(reader, |message| match message {
            ScreenHostMsg::Ready { displays, .. } => Some(size(&displays[0])),
            message => panic!("{message:?}"),
        })
    }

    fn size(display: &ScreenDisplay) -> (u32, u32) {
        (display.pixel_width, display.pixel_height)
    }

    fn start((width, height): (u32, u32)) -> ScreenClientMsg {
        ScreenClientMsg::Start {
            display: None,
            width: width / 2,
            height: height / 2,
            fps: 60,
            bitrate: 8_000_000,
            hide_cursor: true,
            codecs: vec![Codec::Hevc, Codec::H264],
        }
    }

    /// 看着的时候关了机，说的是关着；不许开机时再看也是这么说，不开机。同时来的两个开机请求只起一台，都等到开完；还没
    /// 关完就要开的，关完再开。
    #[test]
    #[ignore = "shuts down a simulator: RUNODE_TEST_SIMULATOR=ios:<udid>, android:<avd> or harmony:<name>"]
    fn tells_that_a_simulator_is_shut_down() {
        let simulator = simulator();
        let ask = |action| answer(ClientMsg::Simulator { req: 7, simulator: simulator.clone(), action });
        let shut_down = |message| match message {
            ScreenHostMsg::Stopped { reason, cause, .. } => {
                assert_eq!(cause, Some(StopCause::ShutDown), "{reason}");
                Some(())
            }
            _ => None,
        };
        let (ours, served) = look(&simulator, true);
        let mut reader = BufReader::new(&ours);
        say(&ours, &start(ready(&mut reader)));
        while read_frame(&mut reader).unwrap().unwrap().kind != FrameKind::Video {}
        thread::scope(|scope| {
            let done = scope.spawn(|| ask(SimulatorAction::Shutdown));
            hear(&mut reader, shut_down);
            assert_eq!(done.join().unwrap(), HostMsg::Done { req: 7 });
        });
        ours.shutdown(std::net::Shutdown::Write).unwrap();
        served.join().unwrap().unwrap();

        let (ours, served) = look(&simulator, false);
        hear(&mut BufReader::new(&ours), shut_down);
        served.join().unwrap().unwrap();
        assert!(!runode_simulator::is_on(&simulator).unwrap());

        thread::scope(|scope| {
            let boots = [(); 2].map(|()| scope.spawn(|| ask(SimulatorAction::Boot)));
            assert_eq!(boots.map(|boot| boot.join().unwrap()), [(); 2].map(|()| HostMsg::Done { req: 7 }));
            let done = scope.spawn(|| ask(SimulatorAction::Shutdown));
            while runode_simulator::is_on(&simulator).unwrap() {}
            assert_eq!(ask(SimulatorAction::Boot), HostMsg::Done { req: 7 });
            assert_eq!(done.join().unwrap(), HostMsg::Done { req: 7 });
        });
    }

    /// 看一台删掉了的，说的是删掉了，不管要不要开机。
    #[test]
    #[ignore = "needs the tools of a platform: RUNODE_TEST_SIMULATOR=ios:<udid>, android:<avd> or harmony:<name>"]
    fn tells_that_a_simulator_is_deleted() {
        let deleted = SimulatorId { id: "runode-no-such-device".into(), ..simulator() };
        for boot in [false, true] {
            let (ours, served) = look(&deleted, boot);
            let (reason, cause) = hear(&mut BufReader::new(&ours), |message| match message {
                ScreenHostMsg::Stopped { reason, cause, .. } => Some((reason, cause)),
                _ => None,
            });
            assert_eq!(cause, Some(StopCause::Deleted), "{reason}");
            assert_eq!(served.join().unwrap().is_err(), boot);
        }
    }

    /// 对一台真的模拟器走一遍：开机，开始后收到能独立解码的画面；转了向按新的尺寸重来，宽高对调。鸿蒙自带的 app 都不跟着
    /// 转，要先装一个 `orientation` 是 `auto_rotation` 的，在 `RUNODE_TEST_APP` 里写它的包名。
    #[test]
    #[ignore = "needs a simulator: RUNODE_TEST_SIMULATOR=ios:<udid>, android:<avd> or harmony:<name>"]
    fn shows_a_simulator_and_turns_it() {
        let simulator = simulator();
        // 主屏幕和 iPhone 上的设置不跟着转。
        let app = match simulator.platform {
            SimulatorPlatform::Ios => "com.apple.mobilecal".into(),
            SimulatorPlatform::Android => "com.android.settings".into(),
            SimulatorPlatform::Harmony => std::env::var("RUNODE_TEST_APP").unwrap(),
        };
        let (ours, served) = look(&simulator, true);
        let mut reader = BufReader::new(&ours);
        let mut screen = ready(&mut reader);
        let launch = SimulatorAction::Launch { app };
        assert_eq!(answer(ClientMsg::Simulator { req: 7, simulator, action: launch }), HostMsg::Done { req: 7 });
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(screen);
            say(&ours, &start(screen));
            hear(&mut reader, |message| matches!(message, ScreenHostMsg::Started { .. }).then_some(()));
            let frame = read_frame(&mut reader).unwrap().unwrap();
            assert_eq!(frame.kind, FrameKind::Video);
            let frame = decode_video(&frame.payload).unwrap();
            assert!(frame.keyframe && !frame.parameter_sets.is_empty());
            if seen.len() < 3 {
                // app 刚打开、刚转过向时还在动。
                thread::sleep(std::time::Duration::from_secs(1));
                say(&ours, &ScreenClientMsg::Press { button: SimulatorButton::Rotate });
                screen = hear(&mut reader, |message| match message {
                    ScreenHostMsg::Displays { displays } => Some(size(&displays[0])),
                    _ => None,
                });
            }
        }
        // 第一次的不比：手机原来就横着时，主屏幕是竖的，打开的 app 一出来就是横的。
        assert_eq!(seen[2], (seen[1].1, seen[1].0));
        ours.shutdown(std::net::Shutdown::Write).unwrap();
        served.join().unwrap().unwrap();
    }
}
