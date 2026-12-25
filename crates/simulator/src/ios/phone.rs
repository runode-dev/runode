//! 接上一台开着的 iOS 模拟器：取它屏幕的 IOSurface，发触摸、按键和转屏。

use std::{
    ffi::CStr,
    io,
    ptr::{self, NonNull},
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use block2::{Block, ManualBlockEncoding, RcBlock};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, Bool, Sel},
    sel,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGSize};
use objc2_foundation::{NSError, NSString, NSUUID};
use objc2_io_surface::IOSurfaceRef;
use runode_types::{input::Key, screen::ScreenMods, simulator::SimulatorButton};

use super::framework::{Framework, Message, error_text, send};
use crate::{
    Event, OnEvent, Surface, Turn,
    input::{Device, Touch},
};

/// 输入消息的目标：触摸屏。按键也发给它，发给键盘的目标会被悄悄丢掉。
const TARGET: u32 = 0x32;
/// `SimDevice` 的 `state`：开着。
const BOOTED: u64 = 3;
/// `SimScreenProperties` 的 `screenType`：手机自己的屏幕，不是外接的和车载的。
const LCD: u64 = 0;
/// 按键按着多久。
const HOLD: Duration = Duration::from_millis(40);
/// 切一次键盘后等系统记下来，最多这么久。
const SWITCH_TIMEOUT: Duration = Duration::from_secs(4);
/// 找能打字母的键盘时最多切这么多次。
const MAX_KEYBOARDS: usize = 8;
/// 等一条输入消息送到最多这么久。
const SEND_TIMEOUT: Duration = Duration::from_secs(3);

/// HID 用途页和用途。
const KEYBOARD: u32 = 0x07;
const CONSUMER: u32 = 0x0c;
const CONSUMER_HOME: u32 = 0x40;
const CONSUMER_VOLUME_UP: u32 = 0xe9;
const CONSUMER_VOLUME_DOWN: u32 = 0xea;

/// 接上的一台模拟器，丢掉时断开。
pub(crate) struct Phone {
    udid: String,
    framework: &'static Framework,
    /// `SimDevice`。
    device: Retained<AnyObject>,
    /// `SimDeviceLegacyHIDClient`。
    hid: Retained<AnyObject>,
    /// 屏幕那个端口的 `SimScreen`。
    screen: Retained<AnyObject>,
    picture: Arc<Picture>,
    queue: DispatchRetained<DispatchQueue>,
    /// 登记着的画面回调。
    watching: Option<Retained<NSUUID>>,
}

// SAFETY: CoreSimulator 和 SimulatorKit 的这几个对象可以在任意线程上用，Xcode 自己也这样用。
unsafe impl Send for Phone {}
// SAFETY: 同上。
unsafe impl Sync for Phone {}

/// 屏幕上现在是什么。
struct Picture {
    /// 手机竖着时屏幕的像素尺寸；IOSurface 一直是这个尺寸，手机横过来时画面横躺在里面。
    pixels: (u32, u32),
    now: Mutex<Now>,
    on_event: Option<OnEvent>,
}

#[derive(Default)]
struct Now {
    surface: Option<Surface>,
    turn: Turn,
}

impl Picture {
    fn turn(&self) -> Turn {
        self.now.lock().unwrap_or_else(PoisonError::into_inner).turn
    }

    fn size(&self, turn: Turn) -> (u32, u32) {
        if turn.swaps_sides() { (self.pixels.1, self.pixels.0) } else { self.pixels }
    }

    fn event(&self, event: Event) {
        if let Some(on_event) = &self.on_event {
            on_event(event);
        }
    }

    /// 把屏幕上现在的画面交出去。
    fn show(&self) {
        let now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let (Some(surface), turn) = (now.surface.clone(), now.turn) else { return };
        drop(now);
        self.event(Event::Surface { surface, turn });
    }

    fn turned(&self, turn: Turn) {
        let before = std::mem::replace(&mut self.now.lock().unwrap_or_else(PoisonError::into_inner).turn, turn);
        if before == turn {
            return;
        }
        let (width, height) = self.size(turn);
        if (width, height) != self.size(before) {
            self.event(Event::Resized { width, height });
        }
        self.show();
    }
}

impl Phone {
    /// 接上开着的模拟器 `udid`；给了 `on_event` 时把画面交给它。
    pub(crate) fn open(udid: &str, on_event: Option<OnEvent>) -> io::Result<Self> {
        autoreleasepool(|_| {
            let framework = Framework::get()?;
            let device = framework.device(udid)?;
            if !booted(&device) {
                return Err(io::Error::new(io::ErrorKind::NotConnected, format!("{udid} is not running")));
            }
            let hid = hid_client(&device)?;
            let screen = lcd(&device).ok_or_else(|| io::Error::other("the simulator has no screen"))?;
            // SAFETY: `screenProperties` 是 `SimScreenProperties`，照它的声明读。
            let (size, turn) = unsafe {
                let properties = send!(&*screen, c"screenProperties", () -> *const AnyObject);
                (send!(properties, c"pixelSize", () -> CGSize), orientation(properties))
            };
            let picture = Arc::new(Picture {
                pixels: (size.width as u32, size.height as u32),
                now: Mutex::new(Now { surface: None, turn }),
                on_event,
            });
            let queue = DispatchQueue::new("dev.runode.simulator", None);
            let watching = picture.on_event.is_some().then(|| watch(&screen, &queue, &picture));
            Ok(Self { udid: udid.into(), framework, device, hid, screen, picture, queue, watching })
        })
    }

    /// `SimDevice`。
    pub(super) fn device(&self) -> &AnyObject {
        &self.device
    }

    /// 画面要怎样转正。
    pub(crate) fn turn(&self) -> Turn {
        self.picture.turn()
    }

    /// 发一条输入消息，等它送到。
    fn post(&self, message: Message) -> io::Result<()> {
        if message.is_null() {
            return Err(io::Error::other("SimulatorKit made no input message"));
        }
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: 回调给的错误要么为空，要么在回调期间有效。
            let result = if error.is_null() { Ok(()) } else { Err(unsafe { error_text(error, "") }) };
            let _ = tx.send(result);
        });
        // SAFETY: 照框架里的声明传参；消息交给框架释放，回调块由它自己复制。
        unsafe {
            send!(
                &*self.hid,
                c"sendWithMessage:freeWhenDone:completionQueue:completion:",
                (
                    message => Message,
                    Bool::YES => Bool,
                    &*self.queue => *const DispatchQueue,
                    &*done => *const Block<dyn Fn(*mut NSError)>
                ) -> ()
            );
        }
        match rx.recv_timeout(SEND_TIMEOUT) {
            Ok(result) => result.map_err(|err| io::Error::other(format!("the simulator took no input: {err}"))),
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "the simulator took no input")),
        }
    }

    fn usage(&self, page: u32, usage: u32, down: bool) -> io::Result<()> {
        // SAFETY: 参数照反汇编核对过，返回的消息由 `post` 交出去。
        self.post(unsafe { (self.framework.key)(TARGET, page, usage, if down { 1 } else { 2 }) })
    }

    /// 按一下 HID 用途 `usage`。
    fn tap(&self, page: u32, usage: u32) -> io::Result<()> {
        self.usage(page, usage, true)?;
        thread::sleep(HOLD);
        self.usage(page, usage, false)
    }

    /// 一个一个往后切键盘，切到按字母键直接打出字母的。
    fn use_latin_keyboard(&self) -> io::Result<()> {
        let mut now = super::keyboard(&self.udid)?;
        for _ in 0..MAX_KEYBOARDS {
            // 还没弹出过键盘时没有记录，不知道是哪个，直接打。
            if now.is_empty() || types_latin(&now) {
                return Ok(());
            }
            self.key(Key::Space, ScreenMods { ctrl: true, ..ScreenMods::default() })?;
            // 切过去一会儿以后系统才记下来。
            let deadline = Instant::now() + SWITCH_TIMEOUT;
            now = loop {
                let next = super::keyboard(&self.udid)?;
                if next != now {
                    break next;
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::other(
                        "cannot switch the simulator to an English keyboard, tap a text field first",
                    ));
                }
            };
        }
        Err(io::Error::other("the simulator has no English or emoji keyboard to type with"))
    }

    /// 让手机竖过来或者横过来。
    fn rotate(&self, landscape: bool) -> io::Result<()> {
        /// `UIDeviceOrientation` 的竖着和朝左横着。
        const PORTRAIT: u32 = 1;
        const LANDSCAPE: u32 = 3;
        let name = NSString::from_str("PurpleWorkspacePort");
        let mut error: *mut NSError = ptr::null_mut();
        // SAFETY: 照框架里的声明传参，返回模拟器里那个服务的发送端口。
        let port = unsafe {
            send!(
                &*self.device,
                c"lookup:error:",
                (&*name => *const NSString, &mut error => *mut *mut NSError) -> u32
            )
        };
        if port == 0 {
            // SAFETY: 错误要么没填，要么由自动释放池持有。
            return Err(io::Error::other(unsafe { error_text(error, "cannot rotate the simulator") }));
        }
        send_orientation(port, if landscape { LANDSCAPE } else { PORTRAIT })
    }
}

impl Device for Phone {
    fn size(&self) -> (u32, u32) {
        self.picture.size(self.turn())
    }

    fn touch(&self, touch: Touch, x: f64, y: f64) -> io::Result<()> {
        let turn = self.turn();
        let (width, height) = self.picture.size(turn);
        let ratio = |at: f64, side: u32| (at / f64::from(side.max(2) - 1)).clamp(0., 1.);
        let (x, y) = turn.undo((ratio(x, width), ratio(y, height)));
        // 是 NSEvent 的事件类型：左键按下、拖动、抬起。
        let kind = match touch {
            Touch::Down => 1,
            Touch::Up => 2,
            Touch::Move => 6,
        };
        let point = CGPoint { x, y };
        // SAFETY: 参数照反汇编核对过，返回的消息由 `post` 交出去。
        let message =
            unsafe { (self.framework.touch)(&point, ptr::null(), TARGET, kind, 0, CGSize { width: 1., height: 1. }) };
        // 拖动来得太密时框架不给消息，跳过这一下，后面的会补上位置。
        if message.is_null() && touch == Touch::Move { Ok(()) } else { self.post(message) }
    }

    fn key(&self, key: Key, mods: ScreenMods) -> io::Result<()> {
        let Some(usage) = key_usage(key) else { return Ok(()) };
        let held = [(mods.ctrl, 0xe0), (mods.shift, 0xe1), (mods.alt, 0xe2), (mods.cmd, 0xe3)];
        let held = held.into_iter().filter_map(|(held, usage)| held.then_some(usage));
        for modifier in held.clone() {
            self.usage(KEYBOARD, modifier, true)?;
        }
        let tapped = self.tap(KEYBOARD, usage);
        for modifier in held {
            self.usage(KEYBOARD, modifier, false)?;
        }
        tapped
    }

    /// 美式键盘打得出的逐键打，打之前切到不进候选的键盘；别的字经剪贴板粘贴。打完不切回原来的键盘：不知道 app 什么时候
    /// 处理完收到的按键，切早了后面的字会进候选。
    ///
    /// shortcut: iOS 27 不认这里发的粘贴是用户按的，只有在模拟器的设置里许可了「从其他 App 粘贴」的 app 才粘得上，等找到能带上
    /// 认证的输入通道时换掉。
    fn text(&self, text: &str) -> io::Result<()> {
        let Some(keys) = text.chars().map(Key::from_us_char).collect::<Option<Vec<_>>>() else {
            super::copy(&self.udid, text)?;
            return self.key(Key::V, ScreenMods { cmd: true, ..ScreenMods::default() });
        };
        self.use_latin_keyboard()?;
        keys.into_iter().try_for_each(|(key, shift)| {
            self.key(key, ScreenMods { shift, ..ScreenMods::default() })?;
            // 打得太密时，自动更正会把后面已经打进去的字一起换掉。
            thread::sleep(HOLD);
            Ok(())
        })
    }

    fn press(&self, button: SimulatorButton) -> io::Result<()> {
        match button {
            SimulatorButton::Home => self.tap(CONSUMER, CONSUMER_HOME),
            SimulatorButton::AppSwitcher => {
                self.tap(CONSUMER, CONSUMER_HOME)?;
                thread::sleep(HOLD);
                self.tap(CONSUMER, CONSUMER_HOME)
            }
            SimulatorButton::VolumeUp => self.tap(CONSUMER, CONSUMER_VOLUME_UP),
            SimulatorButton::VolumeDown => self.tap(CONSUMER, CONSUMER_VOLUME_DOWN),
            SimulatorButton::Power => {
                /// `IndigoHIDMessageForButton` 的锁屏键。
                const LOCK: u32 = 1;
                // SAFETY: 参数照反汇编核对过，返回的消息由 `post` 交出去。
                self.post(unsafe { (self.framework.button)(LOCK, 1, TARGET) })?;
                thread::sleep(HOLD);
                // SAFETY: 同上。
                self.post(unsafe { (self.framework.button)(LOCK, 2, TARGET) })
            }
            SimulatorButton::Rotate => self.rotate(!self.turn().swaps_sides()),
            SimulatorButton::Back => {
                Err(io::Error::new(io::ErrorKind::Unsupported, "iOS simulators have no Back button"))
            }
        }
    }

    fn refresh(&self) -> io::Result<()> {
        self.picture.show();
        Ok(())
    }

    fn alive(&self) -> bool {
        booted(&self.device)
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        if let Some(uuid) = &self.watching {
            // SAFETY: 照框架里的声明传参，注销 `watch` 登记的回调。
            unsafe { send!(&*self.screen, c"unregisterScreenCallbacksWithUUID:", (&**uuid => *const NSUUID) -> ()) };
            // 已经排上的回调跑完，之后不再有画面。
            self.queue.exec_sync(|| {});
        }
    }
}

fn booted(device: &AnyObject) -> bool {
    // SAFETY: `SimDevice` 的 `state` 是 NSUInteger。
    unsafe { send!(device, c"state", () -> u64) == BOOTED }
}

fn hid_client(device: &AnyObject) -> io::Result<Retained<AnyObject>> {
    let class = objc2::runtime::AnyClass::get(c"_TtC12SimulatorKit24SimDeviceLegacyHIDClient")
        .ok_or_else(|| io::Error::other("this Xcode's SimulatorKit takes no input"))?;
    let mut error: *mut NSError = ptr::null_mut();
    // SAFETY: 标准的 alloc、init，照框架里的声明传参；init 返回的对象归这里持有。
    unsafe {
        let blank = send!(ptr::from_ref(class).cast(), c"alloc", () -> *mut AnyObject);
        let client = send!(
            blank,
            c"initWithDevice:error:",
            (device => *const AnyObject, &mut error => *mut *mut NSError) -> *mut AnyObject
        );
        Retained::from_raw(client)
            .ok_or_else(|| io::Error::other(error_text(error, "cannot send input to the simulator")))
    }
}

/// 手机自己的屏幕。折叠屏有几块，用正亮着、有画面的那块。
fn lcd(device: &AnyObject) -> Option<Retained<AnyObject>> {
    // SAFETY: 照框架里的声明读；端口的描述对象先问过认不认得要用的方法。
    unsafe {
        let io = send!(device, c"io", () -> *const AnyObject);
        let ports = send!(io, c"ioPorts", () -> *const AnyObject);
        let count = send!(ports, c"count", () -> usize);
        let responds = |object: *const AnyObject, selector: Sel| {
            send!(object, c"respondsToSelector:", (selector => Sel) -> Bool).as_bool()
        };
        let screens = (0..count).filter_map(|index| {
            let port = send!(ports, c"objectAtIndex:", (index => usize) -> *const AnyObject);
            let descriptor = send!(port, c"descriptor", () -> *mut AnyObject);
            let register = sel!(registerScreenCallbacksWithUUID:callbackQueue:frameCallback:surfacesChangedCallback:propertiesChangedCallback:);
            if descriptor.is_null() || !responds(descriptor, register) {
                return None;
            }
            let properties = send!(descriptor, c"screenProperties", () -> *const AnyObject);
            (send!(properties, c"screenType", () -> u64) == LCD).then(|| Retained::retain(descriptor)).flatten()
        });
        let mut screens: Vec<_> = screens.collect();
        let lit = screens.iter().position(|screen| {
            responds(&**screen, sel!(framebufferSurface))
                && !send!(&**screen, c"framebufferSurface", () -> *const AnyObject).is_null()
        });
        (!screens.is_empty()).then(|| screens.swap_remove(lit.unwrap_or(0)))
    }
}

/// `SimScreenProperties` 的 `uiOrientation` 说的朝向要怎样转正。
///
/// # Safety
///
/// `properties` 是有效的 `SimScreenProperties`。
unsafe fn orientation(properties: *const AnyObject) -> Turn {
    // SAFETY: 由调用方保证。
    match unsafe { send!(properties, c"uiOrientation", () -> u32) } {
        2 => Turn::Half,
        3 => Turn::Right,
        4 => Turn::Left,
        _ => Turn::None,
    }
}

type Object = *mut AnyObject;

/// 参数是 `Arguments`、没有返回值的回调块带的类型签名。屏幕是远端代理，框架照签名转发回调，没带签名时抛异常。
struct Signature<Arguments>(std::marker::PhantomData<Arguments>);

// SAFETY: 没有参数、没有返回值。
unsafe impl ManualBlockEncoding for Signature<()> {
    type Arguments = ();
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v8@?0";
}

// SAFETY: 一个对象参数、没有返回值。
unsafe impl ManualBlockEncoding for Signature<(Object,)> {
    type Arguments = (Object,);
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v16@?0@8";
}

// SAFETY: 两个对象参数、没有返回值。
unsafe impl ManualBlockEncoding for Signature<(Object, Object)> {
    type Arguments = (Object, Object);
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v24@?0@8@16";
}

/// 登记画面的回调：登记完马上收到现在的画面，之后画面每动一次收到一次，在 `queue` 上。返回注销用的编号。
fn watch(screen: &AnyObject, queue: &DispatchQueue, picture: &Arc<Picture>) -> Retained<NSUUID> {
    let uuid = NSUUID::new();
    let frame = {
        let picture = picture.clone();
        RcBlock::with_encoding::<_, _, _, Signature<()>>(move || picture.show())
    };
    let surfaces = {
        let picture = picture.clone();
        RcBlock::with_encoding::<_, _, _, Signature<(Object, Object)>>(move |framebuffer: Object, _masked: Object| {
            let Some(framebuffer) = NonNull::new(framebuffer.cast::<IOSurfaceRef>()) else { return };
            // SAFETY: 回调给的是 IOSurface 对象，和 IOSurfaceRef 是同一个东西；这里多持有一份。
            let surface = Surface(unsafe { CFRetained::retain(framebuffer) });
            picture.now.lock().unwrap_or_else(PoisonError::into_inner).surface = Some(surface);
            picture.show();
        })
    };
    let properties = {
        let picture = picture.clone();
        RcBlock::with_encoding::<_, _, _, Signature<(Object,)>>(move |properties: Object| {
            // SAFETY: 回调期间属性对象有效。
            picture.turned(unsafe { orientation(properties) });
        })
    };
    // SAFETY: 照框架里的声明传参，回调块由它自己复制。
    unsafe {
        send!(
            screen,
            c"registerScreenCallbacksWithUUID:callbackQueue:frameCallback:surfacesChangedCallback:propertiesChangedCallback:",
            (
                &*uuid => *const NSUUID,
                queue => *const DispatchQueue,
                &*frame => *const Block<dyn Fn()>,
                &*surfaces => *const Block<dyn Fn(Object, Object)>,
                &*properties => *const Block<dyn Fn(Object)>
            ) -> ()
        );
    }
    uuid
}

/// 给模拟器的 `PurpleWorkspacePort` 发一条 GSEvent，说手机转成了 `UIDeviceOrientation` 的 `orientation`。
fn send_orientation(port: u32, orientation: u32) -> io::Result<()> {
    /// `mach_msg_header_t` 后面跟着 GSEvent；整条是 `SIZE` 字节，这里按 4 字节一格写。
    #[repr(C, align(8))]
    struct Event([u32; 32]);
    const SIZE: u32 = 0x6c;
    const COPY_SEND: u32 = 19;
    /// `GSEvent` 的转屏事件，发给系统的。
    const ORIENTATION_CHANGED: u32 = 50 | 0x2_0000;
    const SEND: i32 = 0x1;
    const SEND_TIMEOUT: i32 = 0x10;
    unsafe extern "C" {
        fn mach_msg(
            message: *mut Event,
            option: i32,
            send_size: u32,
            receive_limit: u32,
            receive_name: u32,
            timeout: u32,
            notify: u32,
        ) -> i32;
    }
    let mut event = Event([0; 32]);
    event.0[0] = COPY_SEND;
    event.0[1] = SIZE;
    event.0[2] = port;
    event.0[5] = 0x7b;
    event.0[0x18 / 4] = ORIENTATION_CHANGED;
    event.0[0x48 / 4] = 4;
    event.0[0x4c / 4] = orientation;
    // SAFETY: 消息的缓冲比 `SIZE` 大，端口是刚查到的发送端口；只发不收，发不出去时一秒后返回。
    let sent = unsafe { mach_msg(&mut event, SEND | SEND_TIMEOUT, SIZE, 0, 0, 1000, 0) };
    if sent == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("cannot rotate the simulator (mach error {sent:#x})")))
    }
}

/// 在键盘 `keyboard`（`en_US@sw=QWERTY;hw=Automatic` 这样的）上按字母键直接打出字母，不进候选。
fn types_latin(keyboard: &str) -> bool {
    keyboard.starts_with("en_") || keyboard.starts_with("emoji")
}

/// 键盘用途页（0x07）里的用途。
fn key_usage(key: Key) -> Option<u32> {
    Some(match key {
        Key::Unidentified => return None,
        Key::Digit0 => 0x27,
        Key::Enter => 0x28,
        Key::Escape => 0x29,
        Key::Backspace => 0x2a,
        Key::Tab => 0x2b,
        Key::Space => 0x2c,
        Key::Minus => 0x2d,
        Key::Equal => 0x2e,
        Key::BracketLeft => 0x2f,
        Key::BracketRight => 0x30,
        Key::Backslash => 0x31,
        Key::Semicolon => 0x33,
        Key::Quote => 0x34,
        Key::Backquote => 0x35,
        Key::Comma => 0x36,
        Key::Period => 0x37,
        Key::Slash => 0x38,
        Key::Insert => 0x49,
        Key::Home => 0x4a,
        Key::PageUp => 0x4b,
        Key::Delete => 0x4c,
        Key::End => 0x4d,
        Key::PageDown => 0x4e,
        Key::ArrowRight => 0x4f,
        Key::ArrowLeft => 0x50,
        Key::ArrowDown => 0x51,
        Key::ArrowUp => 0x52,
        _ => match key.unshifted_char() {
            Some(letter @ 'a'..='z') => 0x04 + (letter as u32 - 'a' as u32),
            Some(digit @ '1'..='9') => 0x1e + (digit as u32 - '1' as u32),
            _ => 0x3a + (key as u32 - Key::F1 as u32),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_hid_usages() {
        let usages = [Key::A, Key::Z, Key::Digit1, Key::Digit9, Key::Digit0, Key::F1, Key::F12].map(key_usage);
        assert_eq!(usages, [0x04, 0x1d, 0x1e, 0x26, 0x27, 0x3a, 0x45].map(Some));
        assert_eq!(key_usage(Key::Unidentified), None);
    }

    #[test]
    fn only_english_and_emoji_keyboards_type_letters_directly() {
        assert!(types_latin("en_US@sw=QWERTY;hw=Automatic"));
        assert!(types_latin("emoji@sw=Emoji"));
        assert!(!types_latin("zh_Hans-Pinyin@sw=Pinyin-Simplified;hw=Automatic"));
        assert!(!types_latin("ru_RU@sw=Russian;hw=Automatic"));
    }
}
