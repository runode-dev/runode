//! 读屏幕上的界面元素：用 macOS 的 AccessibilityPlatformTranslation 问模拟器里的 app 要它给辅助工具的那棵树，问题和
//! 回答经 CoreSimulator 传。

use std::{
    collections::HashSet,
    ffi::{OsStr, c_void},
    io,
    os::unix::ffi::OsStrExt as _,
    path::Path,
    ptr,
    sync::{Mutex, PoisonError, mpsc},
    time::Instant,
};

use block2::{Block, RcBlock};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::{
    AnyThread as _, DefinedClass as _, Message as _, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyClass, AnyObject, NSObject},
};
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_foundation::{NSArray, NSString, NSUUID};
use runode_types::simulator::SimulatorElement;

use super::{Phone, framework};
use crate::{Turn, input::Device as _, tool::QUICK};

/// 找树里没有的元素时，最密隔这么多个点问一次。
const PROBE_STEP: f64 = 24.;
/// 一块地方大约最多问这么多次，再大就隔得远些：每次要两毫秒上下。
const MAX_PROBES: f64 = 600.;

/// 一问一答：参数是要问的，返回的是模拟器答的。
type Ask = Block<dyn Fn(*mut AnyObject) -> *mut AnyObject>;

define_class!(
    // SAFETY: 父类 NSObject 对子类没有要求；没有实现 Drop。
    #[unsafe(super(NSObject))]
    #[name = "RunodeSimulatorBridge"]
    #[ivars = RcBlock<dyn Fn(*mut AnyObject) -> *mut AnyObject>]
    /// 替 AXPTranslator 传话的（`AXPTranslationTokenDelegateHelper`）。
    struct Bridge;

    impl Bridge {
        #[unsafe(method(accessibilityTranslationDelegateBridgeCallbackWithToken:))]
        fn ask(&self, _token: *const NSString) -> *mut Ask {
            RcBlock::as_ptr(self.ivars())
        }

        #[unsafe(method(accessibilityTranslationConvertPlatformFrameToSystem:withToken:))]
        fn frame(&self, frame: CGRect, _token: *const NSString) -> CGRect {
            frame
        }

        #[unsafe(method(accessibilityTranslationRootParentWithToken:))]
        fn parent(&self, _token: *const NSString) -> *mut AnyObject {
            ptr::null_mut()
        }
    }
);

/// 模拟器答的，从回调的线程交给在等的线程。
struct Answer(Option<Retained<AnyObject>>);

// SAFETY: 答好的内容不再改，引用计数是原子的。
unsafe impl Send for Answer {}

pub(crate) fn elements(udid: &str) -> io::Result<Vec<SimulatorElement>> {
    // AXPTranslator 全进程一个，传话的也只有一个位置，一次只读一台。
    static READING: Mutex<()> = Mutex::new(());
    let _reading = READING.lock().unwrap_or_else(PoisonError::into_inner);
    autoreleasepool(|_| {
        let phone = Phone::open(udid, None)?;
        let path = "/System/Library/PrivateFrameworks/AccessibilityPlatformTranslation.framework/AccessibilityPlatformTranslation";
        framework::open(Path::new(path)).map_err(io::Error::other)?;
        let class = AnyClass::get(c"AXPTranslator").ok_or_else(|| io::Error::other("macOS has no AXPTranslator"))?;
        let deadline = Instant::now() + QUICK;
        let bridge = Bridge::alloc().set_ivars(ask(phone.device(), deadline));
        // SAFETY: 照框架里的声明传参；传话的弱引用着，读完之前都活着，读完就摘掉。
        unsafe {
            let bridge: Retained<Bridge> = msg_send![super(bridge), init];
            let translator: Retained<AnyObject> = msg_send![class, sharedInstance];
            let _: () = msg_send![&translator, setBridgeTokenDelegate: &*bridge];
            let read = read(&translator, &phone, deadline);
            let _: () = msg_send![&translator, setBridgeTokenDelegate: ptr::null::<Bridge>()];
            read
        }
    })
}

/// 把问题交给 `device`（`SimDevice`），等它答；到 `deadline` 还没答就当它答了空的。
fn ask(device: &AnyObject, deadline: Instant) -> RcBlock<dyn Fn(*mut AnyObject) -> *mut AnyObject> {
    let device = device.retain();
    let queue: DispatchRetained<DispatchQueue> = DispatchQueue::new("dev.runode.simulator.elements", None);
    RcBlock::new(move |request: *mut AnyObject| {
        let (sender, receiver) = mpsc::channel();
        let answered = RcBlock::new(move |response: *mut AnyObject| {
            // SAFETY: 回调期间对象有效，这里多持有一份。
            let _ = sender.send(Answer(unsafe { Retained::retain(response) }));
        });
        // SAFETY: 照框架里的声明传参，回调块由它自己复制。
        unsafe {
            let _: () = msg_send![
                &device,
                sendAccessibilityRequestAsync: request,
                completionQueue: &*queue,
                completionHandler: &*answered
            ];
        }
        let answer = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let answer = answer.ok().and_then(|answer| answer.0).or_else(|| {
            let class = AnyClass::get(c"AXPTranslatorResponse")?;
            // SAFETY: 没有参数的类方法，返回一个空的回答。
            unsafe { msg_send![class, emptyResponse] }
        });
        answer.map_or(ptr::null_mut(), Retained::autorelease_ptr)
    })
}

/// # Safety
///
/// `translator` 是 `AXPTranslator`，已经给它设好了传话的。
unsafe fn read(translator: &AnyObject, phone: &Phone, deadline: Instant) -> io::Result<Vec<SimulatorElement>> {
    let token = NSUUID::new().UUIDString();
    // SAFETY: 照框架里的声明传参。
    let (front, scale) = unsafe {
        let front: Option<Retained<AnyObject>> =
            msg_send![translator, frontmostApplicationWithDisplayId: 0u32, bridgeDelegateToken: &*token];
        let front = front.ok_or_else(|| io::Error::other("no app is on the screen"))?;
        let kind: Retained<AnyObject> = msg_send![phone.device(), deviceType];
        let scale: f32 = msg_send![&kind, mainScreenScale];
        (front, f64::from(scale))
    };
    let screen = Screen { scale, size: phone.size(), turn: phone.turn() };
    let mut reader = Reader { translator, token, screen, deadline, seen: HashSet::new() };
    // SAFETY: `front` 是 `AXPTranslationObject`，换出来的是 `AXPMacPlatformElement`。
    unsafe {
        let root = reader.element(&front).ok_or_else(|| io::Error::other("cannot read the app on the screen"))?;
        let mut elements = Vec::new();
        reader.walk(&root, 0, &mut elements)?;
        // 最外层是整块屏幕，它的坐标总是正着的。
        let (width, height) = reader.screen.size;
        elements[0] = SimulatorElement { x: 0, y: 0, width, height, ..elements[0].clone() };
        reader.fill(&elements)
    }
}

/// `pid` 是不是 SpringBoard，主屏幕、状态栏和系统弹窗都归它。模拟器里的进程就是这台 Mac 上的进程。
fn is_springboard(pid: i32) -> bool {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: 最多写满 `path`，返回写了多少字节。
    let len = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast::<c_void>(), path.len() as u32) };
    let path = Path::new(OsStr::from_bytes(&path[..usize::try_from(len).unwrap_or(0)]));
    path.file_name() == Some(OsStr::new("SpringBoard"))
}

/// 元素的坐标和截图里的像素互相换。
struct Screen {
    /// 一个点有几个像素。
    scale: f64,
    /// 正着看时的像素尺寸。
    size: (u32, u32),
    turn: Turn,
}

impl Screen {
    /// 正着看时和手机竖着时的像素尺寸。
    fn sides(&self) -> ((f64, f64), (f64, f64)) {
        let upright = (f64::from(self.size.0), f64::from(self.size.1));
        (upright, if self.turn.swaps_sides() { (upright.1, upright.0) } else { upright })
    }

    /// 元素的坐标在截图里的左、上、宽、高。app 给的坐标已经是正着的；`lying` 时按手机竖着时的屏幕给，SpringBoard 就这样。
    fn pixels(&self, frame: CGRect, lying: bool) -> (i32, i32, u32, u32) {
        let (left, top) = (frame.origin.x * self.scale, frame.origin.y * self.scale);
        let (right, bottom) = (left + frame.size.width * self.scale, top + frame.size.height * self.scale);
        let (mut from, mut to) = ((left, top), (right, bottom));
        if lying {
            let (upright, portrait) = self.sides();
            let back = match self.turn {
                Turn::Left => Turn::Right,
                Turn::Right => Turn::Left,
                turn => turn,
            };
            let turned = |(x, y): (f64, f64)| {
                let (x, y) = back.undo((x / portrait.0, y / portrait.1));
                (x * upright.0, y * upright.1)
            };
            let (a, b) = (turned(from), turned(to));
            from = (a.0.min(b.0), a.1.min(b.1));
            to = (a.0.max(b.0), a.1.max(b.1));
        }
        let size = |from: f64, to: f64| (to.round() - from.round()) as u32;
        (from.0.round() as i32, from.1.round() as i32, size(from.0, to.0), size(from.1, to.1))
    }

    /// 截图里的 (`x`, `y`) 是手机竖着时屏幕上的哪个点：问某一点是什么时总是这样给，不分前台是谁。
    fn point(&self, (x, y): (f64, f64)) -> CGPoint {
        let (upright, portrait) = self.sides();
        let (x, y) = self.turn.undo((x / upright.0, y / upright.1));
        CGPoint { x: x * portrait.0 / self.scale, y: y * portrait.1 / self.scale }
    }
}

struct Reader<'a> {
    /// `AXPTranslator`。
    translator: &'a AnyObject,
    /// 这一次读的编号，每个元素都要带上才问得到。
    token: Retained<NSString>,
    screen: Screen,
    deadline: Instant,
    /// 读到过的元素。
    seen: HashSet<(i32, u64)>,
}

impl Reader<'_> {
    /// # Safety
    ///
    /// `translation` 是 `AXPTranslationObject`。
    unsafe fn element(&self, translation: &AnyObject) -> Option<Retained<AnyObject>> {
        // SAFETY: 照框架里的声明传参，返回 `AXPMacPlatformElement`。
        unsafe {
            let _: () = msg_send![translation, setBridgeDelegateToken: &*self.token];
            msg_send![self.translator, macPlatformElementFromTranslation: translation]
        }
    }

    /// 把 `element` 和它下面的都放进 `elements`。
    ///
    /// # Safety
    ///
    /// `element` 是 `AXPMacPlatformElement`。
    unsafe fn walk(&mut self, element: &AnyObject, depth: u32, elements: &mut Vec<SimulatorElement>) -> io::Result<()> {
        // SAFETY: 由调用方保证；子元素也是 `AXPMacPlatformElement`。
        unsafe {
            let translation: Option<Retained<AnyObject>> = msg_send![element, translation];
            self.seen.extend(translation.map(|translation| key(&translation)));
            elements.push(self.describe(element, depth));
            let children: Option<Retained<NSArray<AnyObject>>> = msg_send![element, accessibilityChildren];
            self.in_time()?;
            for child in children.iter().flat_map(|children| children.iter()) {
                self.walk(&child, depth + 1, elements)?;
            }
        }
        Ok(())
    }

    /// # Safety
    ///
    /// `element` 是 `AXPMacPlatformElement`。
    unsafe fn describe(&self, element: &AnyObject, depth: u32) -> SimulatorElement {
        let text = |text: Option<Retained<NSString>>| text.map(|text| text.to_string()).unwrap_or_default();
        // SAFETY: 都是 `AXPMacPlatformElement` 的方法，照声明传参和读返回值。
        unsafe {
            let translation: Option<Retained<AnyObject>> = msg_send![element, translation];
            let lying = translation.is_some_and(|translation| {
                let _: () = msg_send![&translation, setBridgeDelegateToken: &*self.token];
                is_springboard(msg_send![&translation, pid])
            });
            let value: Option<Retained<AnyObject>> = msg_send![element, accessibilityValue];
            let (x, y, width, height) = self.screen.pixels(msg_send![element, accessibilityFrame], lying);
            SimulatorElement {
                depth,
                kind: text(msg_send![element, accessibilityRole]).trim_start_matches("AX").to_owned(),
                id: text(msg_send![element, accessibilityIdentifier]),
                label: text(msg_send![element, accessibilityLabel]).trim().to_owned(),
                value: text(value.and_then(|value| msg_send![&value, description])),
                x,
                y,
                width,
                height,
                enabled: msg_send![element, isAccessibilityEnabled],
                focused: msg_send![element, isAccessibilityFocused],
            }
        }
    }

    /// 补上 `elements` 里漏掉的：标签页栏、导航栏这类容器和别的进程画的网页不在树里，只能隔一段问一次那里是什么。
    /// 先问没有子元素的容器，再问整块屏幕上还空着的地方。
    ///
    /// # Safety
    ///
    /// `translator` 是 `AXPTranslator`，已经给它设好了传话的。
    unsafe fn fill(&mut self, elements: &[SimulatorElement]) -> io::Result<Vec<SimulatorElement>> {
        let mut filled = Vec::with_capacity(elements.len());
        let mut solid = Vec::new();
        for (index, element) in elements.iter().enumerate() {
            filled.push(element.clone());
            let leaf = elements.get(index + 1).is_none_or(|next| next.depth <= element.depth);
            if leaf && element.kind == "Group" {
                // SAFETY: 由调用方保证。
                let found = unsafe { self.probe(element, Vec::new())? };
                filled.extend(found.iter().cloned());
                solid.extend(found);
            } else if leaf && index > 0 {
                solid.push(element.clone());
            }
        }
        // SAFETY: 由调用方保证。
        filled.extend(unsafe { self.probe(&elements[0], solid)? });
        Ok(filled)
    }

    /// `area` 里面还没读到过的元素，`solid` 盖住的地方不问。
    ///
    /// # Safety
    ///
    /// `translator` 是 `AXPTranslator`，已经给它设好了传话的。
    unsafe fn probe(
        &mut self,
        area: &SimulatorElement,
        mut solid: Vec<SimulatorElement>,
    ) -> io::Result<Vec<SimulatorElement>> {
        let known = solid.len();
        let edges = |from: i32, size: u32, screen: u32| {
            (f64::from(from).max(0.), (f64::from(from) + f64::from(size)).min(f64::from(screen)))
        };
        let (left, right) = edges(area.x, area.width, self.screen.size.0);
        let (top, bottom) = edges(area.y, area.height, self.screen.size.1);
        let step = ((right - left) * (bottom - top) / MAX_PROBES).max(0.).sqrt().max(PROBE_STEP * self.screen.scale);
        let mut y = top + step / 2.;
        // 比一步还矮的也问一行。
        if y >= bottom {
            y = f64::midpoint(top, bottom);
        }
        while y < bottom {
            let mut x = left + step / 2.;
            while x < right {
                if let Some(here) = solid.iter().find(|element| covers(element, (x, y))) {
                    x = f64::from(here.x) + f64::from(here.width) + 1.;
                    continue;
                }
                self.in_time()?;
                // SAFETY: 由调用方保证。
                unsafe { self.ask_at((x, y), area, &mut solid)? };
                x += step;
            }
            y += step;
        }
        Ok(solid.split_off(known))
    }

    /// 截图里的 `at` 那里是还没读到过的、属于 `area` 的元素时，把它和它下面的放进 `found`。
    ///
    /// # Safety
    ///
    /// `translator` 是 `AXPTranslator`，已经给它设好了传话的。
    unsafe fn ask_at(
        &mut self,
        at: (f64, f64),
        area: &SimulatorElement,
        found: &mut Vec<SimulatorElement>,
    ) -> io::Result<()> {
        // SAFETY: 照框架里的声明传参；问到的是 `AXPTranslationObject`。
        unsafe {
            let hit: Option<Retained<AnyObject>> = msg_send![
                self.translator,
                objectAtPoint: self.screen.point(at),
                displayId: 0u32,
                bridgeDelegateToken: &*self.token
            ];
            let Some(hit) = hit.filter(|hit| !self.seen.contains(&key(hit))) else { return Ok(()) };
            let Some(element) = self.element(&hit) else { return Ok(()) };
            let depth = area.depth + 1;
            let read = self.describe(&element, depth);
            if read.kind == "Group" && read.label.is_empty() && read.id.is_empty() {
                // 只是个底板，没有可说的。
                self.seen.insert(key(&hit));
                return Ok(());
            }
            let middle = |from: i32, size: u32| f64::from(from) + f64::from(size) / 2.;
            if covers(area, (middle(read.x, read.width), middle(read.y, read.height))) {
                self.walk(&element, depth, found)?;
            }
        }
        Ok(())
    }

    fn in_time(&self) -> io::Result<()> {
        if Instant::now() < self.deadline {
            return Ok(());
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "the app on the screen takes too long to answer"))
    }
}

/// 截图里的 (`x`, `y`) 在 `element` 上。
fn covers(element: &SimulatorElement, (x, y): (f64, f64)) -> bool {
    let within = |at: f64, from: i32, size: u32| (f64::from(from)..=f64::from(from) + f64::from(size)).contains(&at);
    within(x, element.x, element.width) && within(y, element.y, element.height)
}

/// 认元素用的：它在哪个进程里，在那个进程里是第几号。
///
/// # Safety
///
/// `translation` 是 `AXPTranslationObject`。
unsafe fn key(translation: &AnyObject) -> (i32, u64) {
    // SAFETY: 两个没有参数的方法，照声明读返回值。
    unsafe { (msg_send![translation, pid], msg_send![translation, objectID]) }
}

#[cfg(test)]
mod tests {
    use objc2_core_foundation::CGSize;

    use super::*;

    /// app 自己的元素已经是正着的，只差换成像素；SpringBoard 的按手机竖着时给，横过来时要转。
    #[test]
    fn frames_become_pixels_of_the_screenshot() {
        let frame = |x, y, width, height| CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } };
        let screen = Screen { scale: 3., size: (2622, 1206), turn: Turn::Left };
        assert_eq!(screen.pixels(frame(16., -35., 370., 52.3333), false), (48, -105, 1110, 157));
        let alert = |size, turn| Screen { scale: 3., size, turn }.pixels(frame(65., 293., 48., 288.), true);
        assert_eq!(alert((1206, 2622), Turn::None), (195, 879, 144, 864));
        assert_eq!(alert((2622, 1206), Turn::Left), (879, 867, 864, 144));
        assert_eq!(alert((2622, 1206), Turn::Right), (879, 195, 864, 144));
        assert_eq!(alert((1206, 2622), Turn::Half), (867, 879, 144, 864));
    }

    /// 问某一点是什么时，点按手机竖着时给。
    #[test]
    fn points_lie_down_with_the_phone() {
        let point = |size, turn, at| {
            let CGPoint { x, y } = Screen { scale: 3., size, turn }.point(at);
            (x.round(), y.round())
        };
        assert_eq!(point((1206, 2622), Turn::None, (300., 600.)), (100., 200.));
        assert_eq!(point((2622, 1206), Turn::Left, (300., 600.)), (202., 100.));
        assert_eq!(point((2622, 1206), Turn::Right, (300., 600.)), (200., 774.));
    }
}
