//! 接上一台 Android 模拟器：把 scrcpy-server 放进去跑，经 adb 转发的端口收它编的 H.264、给它发触摸和按键。
//! scrcpy 两端的协议不承诺稳定，这里只认 `VERSION` 这一版，换版本时照新版的源码核对。

use std::{
    fs,
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use runode_types::{input::Key, screen::ScreenMods, simulator::SimulatorButton};

use super::{found, sdk::Sdk};
use crate::{
    Event, OnEvent, Video,
    input::{Device, Touch},
    tool::{self, QUICK},
};

const VERSION: &str = "5.2";
const SERVER: &[u8] = include_bytes!("../../assets/scrcpy-server/scrcpy-server-v5.2");
/// 放在模拟器里的位置，带着版本号，换了版本就另放一份。
const SERVER_PATH: &str = "/data/local/tmp/runode-scrcpy-server-5.2.jar";
/// scrcpy-server 起来最多等这么久。
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// 断开前等 scrcpy-server 办完控制消息，最多这么久。
const FINISH_TIMEOUT: Duration = Duration::from_secs(5);
/// 一条 `INJECT_TEXT` 最多带这么多字节。
const MAX_TEXT: usize = 300;

/// 控制消息的种类。
const INJECT_KEYCODE: u8 = 0;
const INJECT_TEXT: u8 = 1;
const INJECT_TOUCH: u8 = 2;
const SET_CLIPBOARD: u8 = 9;
const RESET_VIDEO: u8 = 17;

/// Android 的 `KeyEvent` 的键码。
mod keycode {
    pub(super) const HOME: u32 = 3;
    pub(super) const BACK: u32 = 4;
    pub(super) const VOLUME_UP: u32 = 24;
    pub(super) const VOLUME_DOWN: u32 = 25;
    pub(super) const POWER: u32 = 26;
    pub(super) const APP_SWITCH: u32 = 187;
}

/// 接上的一台模拟器。丢掉时断开，里面的 scrcpy-server 跟着退出。
pub(crate) struct Phone {
    sdk: Sdk,
    serial: String,
    control: Mutex<TcpStream>,
    screen: Arc<Screen>,
    video: Option<(TcpStream, JoinHandle<()>)>,
    server: Child,
}

/// 屏幕正着看时的像素尺寸，和正在传的画面的尺寸（没在传时是 0）。
#[derive(Default)]
struct Screen {
    width: AtomicU32,
    height: AtomicU32,
    video_width: AtomicU32,
    video_height: AtomicU32,
    closed: AtomicBool,
}

impl Screen {
    fn size(&self) -> (u32, u32) {
        (self.width.load(Ordering::Relaxed), self.height.load(Ordering::Relaxed))
    }

    /// 画面换成了 `width`×`height`；横竖变了时屏幕的宽高对调，返回对调后的。
    fn video_resized(&self, width: u32, height: u32) -> Option<(u32, u32)> {
        self.video_width.store(width, Ordering::Relaxed);
        self.video_height.store(height, Ordering::Relaxed);
        let (screen_width, screen_height) = self.size();
        ((width > height) != (screen_width > screen_height) && screen_width != screen_height).then(|| {
            self.width.store(screen_height, Ordering::Relaxed);
            self.height.store(screen_width, Ordering::Relaxed);
            (screen_height, screen_width)
        })
    }
}

impl Phone {
    /// 接上开着的 `avd`；给了 `video` 时按它要画面，交给一起给的回调。
    pub(crate) fn open(avd: &str, video: Option<(Video, OnEvent)>) -> io::Result<Self> {
        let sdk = found()?;
        let serial = sdk.serial(avd)?;
        let (width, height) = sdk.screen_size(&serial)?;
        push_server(&sdk, &serial)?;
        // 同时接着几条时各用各的名字，只取 31 位：scrcpy 按有符号数读。
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let scid = (now.subsec_nanos() ^ std::process::id().rotate_left(16))
            .wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed))
            & 0x7fff_ffff;
        let port = tool::text(
            sdk.adb(&serial).args(["forward", "tcp:0", &format!("localabstract:scrcpy_{scid:08x}")]),
            QUICK,
        )?;
        let port: u16 = port.trim().parse().map_err(|_| io::Error::other("adb gave no port to connect to"))?;
        let mut server = start_server(&sdk, &serial, scid, video.as_ref().map(|(video, _)| *video))?;
        let connected = connect(port, &mut server, video.is_some());
        let _ = tool::run(sdk.adb(&serial).args(["forward", "--remove", &format!("tcp:{port}")]), QUICK);
        let (video_stream, control) = match connected {
            Ok(connected) => connected,
            Err(err) => {
                stop(&mut server);
                return Err(err);
            }
        };
        let screen = Arc::new(Screen { width: width.into(), height: height.into(), ..Screen::default() });
        let video = match (video, video_stream) {
            (Some((_, on_event)), Some(stream)) => {
                let (mut reading, screen) = (stream.try_clone()?, screen.clone());
                let reader = thread::spawn(move || {
                    let ended = read_video(&mut reading, &screen, &*on_event);
                    if !screen.closed.load(Ordering::Relaxed) {
                        on_event(Event::Stopped(ended.map_or_else(|err| err.to_string(), |()| "it was closed".into())));
                    }
                });
                Some((stream, reader))
            }
            _ => None,
        };
        Ok(Self { sdk, serial, control: Mutex::new(control), screen, video, server })
    }

    fn send(&self, message: &[u8]) -> io::Result<()> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner).write_all(message)
    }

    fn keycode(&self, code: u32, meta: u32) -> io::Result<()> {
        self.send(&key_message(code, meta))
    }
}

impl Device for Phone {
    fn size(&self) -> (u32, u32) {
        self.screen.size()
    }

    fn touch(&self, touch: Touch, x: f64, y: f64) -> io::Result<()> {
        // 在传画面时按画面的尺寸说位置，没在传时说的就是屏幕上的像素。
        let screen = self.size();
        let video = match self.screen.video_width.load(Ordering::Relaxed) {
            0 => screen,
            width => (width, self.screen.video_height.load(Ordering::Relaxed)),
        };
        let scaled = |at: f64, from: u32, to: u32| (at * f64::from(to) / f64::from(from.max(1))) as i32;
        self.send(&touch_message(touch, (scaled(x, screen.0, video.0), scaled(y, screen.1, video.1)), video))
    }

    fn key(&self, key: Key, mods: ScreenMods) -> io::Result<()> {
        match key_code(key) {
            Some(code) => self.keycode(code, meta_state(mods)),
            None => Ok(()),
        }
    }

    /// 手机的虚拟键盘打得出的直接打，别的字放进剪贴板再粘贴。
    fn text(&self, text: &str) -> io::Result<()> {
        if !text.is_ascii() {
            return self.send(&paste_message(text));
        }
        text.as_bytes().chunks(MAX_TEXT).try_for_each(|part| self.send(&text_message(part)))
    }

    fn press(&self, button: SimulatorButton) -> io::Result<()> {
        let code = match button {
            SimulatorButton::Home => keycode::HOME,
            SimulatorButton::Back => keycode::BACK,
            SimulatorButton::AppSwitcher => keycode::APP_SWITCH,
            SimulatorButton::Power => keycode::POWER,
            SimulatorButton::VolumeUp => keycode::VOLUME_UP,
            SimulatorButton::VolumeDown => keycode::VOLUME_DOWN,
            // 重力朝向一侧就是横过来，朝下就是竖着。
            SimulatorButton::Rotate => {
                let (width, height) = self.sdk.screen_size(&self.serial)?;
                let gravity = if width > height { "0:9.81:0" } else { "9.81:0:0" };
                let args = ["emu", "sensor", "set", "acceleration", gravity];
                return tool::run(self.sdk.adb(&self.serial).args(args), QUICK).map(drop);
            }
        };
        self.keycode(code, 0)
    }

    fn refresh(&self) -> io::Result<()> {
        self.send(&[RESET_VIDEO])
    }

    /// 关了机时画面那条连接会断，由读它的线程报。
    fn alive(&self) -> bool {
        true
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.screen.closed.store(true, Ordering::Relaxed);
        let control = self.control.get_mut().unwrap_or_else(PoisonError::into_inner);
        let _ = control.shutdown(Shutdown::Write);
        // scrcpy-server 办完收到的控制消息（逐个打进去的字、抬起手指）自己退出，结束得早了没办的就丢了。
        let deadline = Instant::now() + FINISH_TIMEOUT;
        while matches!(self.server.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                stop(&mut self.server);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if let Some((stream, reader)) = self.video.take() {
            let _ = stream.shutdown(Shutdown::Both);
            let _ = reader.join();
        }
    }
}

fn stop(server: &mut Child) {
    runode_subprocess::kill_tree(server.id());
    let _ = server.wait();
}

/// 模拟器里还没有这一版 scrcpy-server 时放进去。写好再改名，别的连接正用着的那份不会被改到一半。
fn push_server(sdk: &Sdk, serial: &str) -> io::Result<()> {
    let size = tool::text(sdk.adb(serial).args(["shell", "stat", "-c", "%s", SERVER_PATH]), QUICK);
    if size.is_ok_and(|size| size.trim() == SERVER.len().to_string()) {
        return Ok(());
    }
    // 几条连接同时放时各写各的。
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let unique = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let local = std::env::temp_dir().join(format!("runode-scrcpy-server-{unique}"));
    let temporary = format!("{SERVER_PATH}.{unique}");
    let pushed = fs::write(&local, SERVER)
        .and_then(|()| tool::run(sdk.adb(serial).arg("push").arg(&local).arg(&temporary), QUICK))
        .and_then(|_| tool::run(sdk.adb(serial).args(["shell", "mv", &temporary, SERVER_PATH]), QUICK));
    let _ = fs::remove_file(&local);
    pushed.map(drop)
}

fn start_server(sdk: &Sdk, serial: &str, scid: u32, video: Option<Video>) -> io::Result<Child> {
    let mut args = vec![
        "shell".to_owned(),
        format!("CLASSPATH={SERVER_PATH}"),
        "app_process".into(),
        "/".into(),
        "com.genymobile.scrcpy.Server".into(),
        VERSION.into(),
        format!("scid={scid:08x}"),
        "tunnel_forward=true".into(),
        "audio=false".into(),
        "cleanup=false".into(),
        "clipboard_autosync=false".into(),
        "send_device_meta=false".into(),
        "log_level=warn".into(),
    ];
    match video {
        Some(video) => args.extend([
            "max_fps=60".into(),
            format!("max_size={}", video.max_side),
            format!("video_bit_rate={}", video.bit_rate),
        ]),
        None => args.push("video=false".into()),
    }
    let mut command: Command = sdk.adb(serial);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    runode_subprocess::isolate(&mut command);
    command.spawn()
}

/// 连上画面（要画面时）和控制两条连接。adb 的端口一直连得上，scrcpy-server 还没起来时马上被断开，要重试；起来
/// 以后它在头一条连接上先发一个字节。
fn connect(port: u16, server: &mut Child, video: bool) -> io::Result<(Option<TcpStream>, TcpStream)> {
    let deadline = Instant::now() + START_TIMEOUT;
    let first = loop {
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        if stream.read_exact(&mut [0]).is_ok() {
            stream.set_read_timeout(None)?;
            break stream;
        }
        if let Some(status) = server.try_wait()? {
            return Err(io::Error::other(format!("scrcpy-server quit ({status})")));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "scrcpy-server did not start"));
        }
        thread::sleep(Duration::from_millis(50));
    };
    let (video, control) = if video { (Some(first), TcpStream::connect(("127.0.0.1", port))?) } else { (None, first) };
    control.set_nodelay(true)?;
    Ok((video, control))
}

/// 读画面那条连接，直到它断开。
fn read_video(stream: &mut impl Read, screen: &Screen, on_event: &dyn Fn(Event)) -> io::Result<()> {
    let mut codec = [0; 4];
    stream.read_exact(&mut codec)?;
    if codec != *b"h264" {
        return Err(io::Error::other("scrcpy-server gave no H.264"));
    }
    // 参数集单独来，和它后面的那一帧拼在一起交出去。
    let mut config = Vec::new();
    loop {
        match read_packet(stream)? {
            Packet::Session { width, height } => {
                if let Some((width, height)) = screen.video_resized(width, height) {
                    on_event(Event::Resized { width, height });
                }
            }
            Packet::Config(data) => config = data,
            Packet::Frame { pts_us, data } => {
                let mut whole = std::mem::take(&mut config);
                whole.extend(data);
                on_event(Event::H264 { data: whole, pts_us });
            }
        }
    }
}

/// 画面那条连接上的一个包。
#[derive(Debug, PartialEq, Eq)]
enum Packet {
    /// 之后的画面是这个尺寸。
    Session {
        width: u32,
        height: u32,
    },
    /// 参数集。
    Config(Vec<u8>),
    Frame {
        pts_us: i64,
        data: Vec<u8>,
    },
}

/// 头都是 12 字节：最高位是 1 的是 `Session`，后 8 字节是宽高；别的是 8 字节的标志和时间戳、4 字节的长度，后面跟着
/// 数据。
fn read_packet(stream: &mut impl Read) -> io::Result<Packet> {
    const SESSION: u64 = 1 << 63;
    const CONFIG: u64 = 1 << 62;
    const KEYFRAME: u64 = 1 << 61;
    /// 一帧不会这么大，读到了是对不上包头。
    const MAX_FRAME: u32 = 64 << 20;
    let mut head = [0; 12];
    stream.read_exact(&mut head)?;
    let word = |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let flags = u64::from(word(0)) << 32 | u64::from(word(4));
    if flags & SESSION != 0 {
        return Ok(Packet::Session { width: word(4), height: word(8) });
    }
    let len = word(8);
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "scrcpy-server sent a frame that is too large"));
    }
    let mut data = vec![0; len as usize];
    stream.read_exact(&mut data)?;
    if flags & CONFIG != 0 {
        return Ok(Packet::Config(data));
    }
    Ok(Packet::Frame { pts_us: (flags & (KEYFRAME - 1)) as i64, data })
}

fn touch_message(touch: Touch, (x, y): (i32, i32), (width, height): (u32, u32)) -> Vec<u8> {
    /// 不是鼠标，是一根手指。
    const FINGER: i64 = -2;
    let (action, pressure) = match touch {
        Touch::Down => (0, u16::MAX),
        Touch::Up => (1, 0),
        Touch::Move => (2, u16::MAX),
    };
    let mut out = vec![INJECT_TOUCH, action];
    out.extend(FINGER.to_be_bytes());
    out.extend(x.to_be_bytes());
    out.extend(y.to_be_bytes());
    out.extend((width as u16).to_be_bytes());
    out.extend((height as u16).to_be_bytes());
    out.extend(pressure.to_be_bytes());
    // 按下的是哪个键、按着哪些键，手指都没有。
    out.extend([0; 8]);
    out
}

/// 按下再松开。
fn key_message(code: u32, meta: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    for action in [0, 1] {
        out.extend([INJECT_KEYCODE, action]);
        out.extend(code.to_be_bytes());
        // 不是按住连发的。
        out.extend([0; 4]);
        out.extend(meta.to_be_bytes());
    }
    out
}

fn text_message(text: &[u8]) -> Vec<u8> {
    let mut out = vec![INJECT_TEXT];
    out.extend((text.len() as u32).to_be_bytes());
    out.extend(text);
    out
}

/// 放进剪贴板，再粘贴到输入框里。
fn paste_message(text: &str) -> Vec<u8> {
    let mut out = vec![SET_CLIPBOARD];
    // 序号 0 是不要回执。
    out.extend([0; 8]);
    out.push(1);
    out.extend((text.len() as u32).to_be_bytes());
    out.extend(text.as_bytes());
    out
}

/// `KeyEvent` 的修饰键。Command 当 Ctrl：Mac 上的 Command 加 C、V 在手机里是 Ctrl 加 C、V。
fn meta_state(mods: ScreenMods) -> u32 {
    const SHIFT: u32 = 0x41;
    const ALT: u32 = 0x12;
    const CTRL: u32 = 0x3000;
    [(mods.shift, SHIFT), (mods.alt, ALT), (mods.ctrl || mods.cmd, CTRL)]
        .into_iter()
        .filter_map(|(held, bits)| held.then_some(bits))
        .fold(0, |all, bits| all | bits)
}

/// `KeyEvent` 的键码。
fn key_code(key: Key) -> Option<u32> {
    Some(match key {
        Key::Unidentified => return None,
        Key::Minus => 69,
        Key::Equal => 70,
        Key::BracketLeft => 71,
        Key::BracketRight => 72,
        Key::Backslash => 73,
        Key::Semicolon => 74,
        Key::Quote => 75,
        Key::Comma => 55,
        Key::Period => 56,
        Key::Slash => 76,
        Key::Backquote => 68,
        Key::Space => 62,
        Key::Enter => 66,
        Key::Tab => 61,
        Key::Backspace => 67,
        Key::Escape => 111,
        Key::Delete => 112,
        Key::Insert => 124,
        Key::Home => 122,
        Key::End => 123,
        Key::PageUp => 92,
        Key::PageDown => 93,
        Key::ArrowUp => 19,
        Key::ArrowDown => 20,
        Key::ArrowLeft => 21,
        Key::ArrowRight => 22,
        _ => match key.unshifted_char() {
            Some(letter @ 'a'..='z') => 29 + (letter as u32 - 'a' as u32),
            Some(digit @ '0'..='9') => 7 + (digit as u32 - '0' as u32),
            _ => 131 + (key as u32 - Key::F1 as u32),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// 触摸消息一共 32 字节，`scrcpy-server` 按这个长度读。
    #[test]
    fn touches_are_laid_out_as_scrcpy_reads_them() {
        assert_eq!(
            hex(&touch_message(Touch::Down, (100, 200), (1080, 2400))),
            "0200fffffffffffffffe00000064000000c804380960ffff0000000000000000"
        );
        let up = touch_message(Touch::Up, (0, 0), (1080, 2400));
        assert_eq!((up.len(), up[1], &up[22..24]), (32, 1, &[0, 0][..]));
    }

    #[test]
    fn keys_go_down_and_up() {
        assert_eq!(
            hex(&key_message(keycode::BACK, 0)),
            "0000000000040000000000000000".to_owned() + "0001000000040000000000000000"
        );
    }

    #[test]
    fn text_is_typed_or_pasted() {
        assert_eq!(hex(&text_message(b"hi")), "01000000026869");
        assert_eq!(hex(&paste_message("好")), "0900000000000000000100000003e5a5bd");
    }

    #[test]
    fn keys_map_to_android_key_codes() {
        let codes = [Key::A, Key::Z, Key::Digit0, Key::Digit9, Key::F1, Key::F12, Key::Enter].map(key_code);
        assert_eq!(codes, [29, 54, 7, 16, 131, 142, 66].map(Some));
        assert_eq!(key_code(Key::Unidentified), None);
        assert_eq!(meta_state(ScreenMods { cmd: true, shift: true, ..ScreenMods::default() }), 0x3041);
    }

    /// 参数集拼在后一帧前面交出去；画面横竖变了时屏幕的宽高对调，只是缩了尺寸时不算转向。
    #[test]
    fn reads_the_video_stream() {
        let mut stream = b"h264".to_vec();
        let session = |width: u32, height: u32| {
            [&0x8000_0000_u32.to_be_bytes()[..], &width.to_be_bytes(), &height.to_be_bytes()].concat()
        };
        let packet =
            |flags: u64, data: &[u8]| [&flags.to_be_bytes()[..], &(data.len() as u32).to_be_bytes(), data].concat();
        stream.extend(session(540, 1200));
        stream.extend(packet(1 << 62, b"sets"));
        stream.extend(packet(1 << 61 | 7, b"key"));
        stream.extend(packet(8, b"delta"));
        stream.extend(session(1200, 540));
        let screen = Screen { width: 1080.into(), height: 2400.into(), ..Screen::default() };
        let events = Mutex::new(Vec::new());
        let ended = read_video(&mut &stream[..], &screen, &|event| {
            events.lock().unwrap().push(match event {
                Event::Resized { width, height } => format!("{width}x{height}"),
                Event::H264 { data, pts_us } => format!("{pts_us} {}", String::from_utf8(data).unwrap()),
                _ => unreachable!(),
            });
        });
        assert_eq!(ended.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(events.into_inner().unwrap(), ["7 setskey", "8 delta", "2400x1080"]);
        assert_eq!(screen.size(), (2400, 1080));
    }
}
