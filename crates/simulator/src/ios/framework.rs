//! 运行时载入 CoreSimulator 和 SimulatorKit。它们是 Xcode 的私有框架，没有头文件，这里只列用到的函数和方法。发消息
//! 一律用 `send!`，不核对方法签名：有的对象是远端代理，查不到签名。

use std::{
    ffi::{CStr, CString, c_void},
    io,
    mem::transmute,
    os::unix::ffi::OsStrExt as _,
    path::Path,
    ptr,
    sync::OnceLock,
};

use objc2::{
    rc::Retained,
    runtime::{AnyClass, AnyObject},
};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSDictionary, NSError, NSString, NSUUID};

/// 发给模拟器的输入消息，由框架分配，交出去以后由它释放。
pub(super) type Message = *mut c_void;

/// 造触摸消息：点在屏幕上的比例、第二根手指、目标、事件类型、边缘、比例的分母。
type MakeTouch = unsafe extern "C" fn(*const CGPoint, *const CGPoint, u32, u64, u64, CGSize) -> Message;
/// 造 HID 按键消息：目标、用途页、用途、按下还是松开。
type MakeKey = unsafe extern "C" fn(u32, u32, u32, u32) -> Message;
/// 造机身按键消息：哪个键、按下还是松开、目标。
type MakeButton = unsafe extern "C" fn(u32, u32, u32) -> Message;

/// 载入好的框架。
pub(super) struct Framework {
    pub(super) touch: MakeTouch,
    pub(super) key: MakeKey,
    pub(super) button: MakeButton,
    /// `SimServiceContext`。
    context: Retained<AnyObject>,
}

// SAFETY: 函数指针和 `SimServiceContext` 都可以在任意线程上用，Xcode 自己也这样用。
unsafe impl Send for Framework {}
// SAFETY: 同上。
unsafe impl Sync for Framework {}

/// 发一条 Objective-C 消息，`send!(对象, 方法名, (参数: 类型, …) -> 返回类型)`。
macro_rules! send {
    ($object:expr, $selector:expr, ($($arg:expr => $kind:ty),*) -> $ret:ty) => {{
        let send: unsafe extern "C-unwind" fn(*const ::objc2::runtime::AnyObject, ::objc2::runtime::Sel $(, $kind)*) -> $ret =
            ::std::mem::transmute::<unsafe extern "C-unwind" fn(), _>(::objc2::ffi::objc_msgSend);
        send($object, ::objc2::runtime::Sel::register($selector) $(, $arg)*)
    }};
}
pub(super) use send;

impl Framework {
    /// 载入过就用载入好的，载入失败过也不再试。
    pub(super) fn get() -> io::Result<&'static Self> {
        static LOADED: OnceLock<Result<Framework, String>> = OnceLock::new();
        LOADED.get_or_init(Self::load).as_ref().map_err(|err| io::Error::other(err.clone()))
    }

    fn load() -> Result<Self, String> {
        let developer = super::developer_dir().ok_or("Xcode is not installed")?;
        open(Path::new("/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator"))?;
        // 各版 Xcode 放的位置不一样。
        let kit = ["../SharedFrameworks", "Library/PrivateFrameworks"]
            .into_iter()
            .map(|dir| developer.join(dir).join("SimulatorKit.framework/SimulatorKit"))
            .find(|path| path.is_file())
            .ok_or("this Xcode has no SimulatorKit")?;
        let kit = open(&kit)?;
        let class = AnyClass::get(c"SimServiceContext").ok_or("CoreSimulator has no SimServiceContext")?;
        let developer = NSString::from_str(&developer.to_string_lossy());
        let mut error: *mut NSError = ptr::null_mut();
        // SAFETY: 类方法照框架里的声明传参，返回的对象由自动释放池持有，这里多持有一份；三个函数的参数照反汇编核对过。
        unsafe {
            let context = send!(
                ptr::from_ref(class).cast(),
                c"sharedServiceContextForDeveloperDir:error:",
                (&*developer => *const NSString, &mut error => *mut *mut NSError) -> *mut AnyObject
            );
            Ok(Self {
                touch: transmute::<*mut c_void, MakeTouch>(symbol(kit, c"IndigoHIDMessageForMouseNSEvent")?),
                key: transmute::<*mut c_void, MakeKey>(symbol(kit, c"IndigoHIDMessageForHIDArbitrary")?),
                button: transmute::<*mut c_void, MakeButton>(symbol(kit, c"IndigoHIDMessageForButton")?),
                context: Retained::retain(context).ok_or_else(|| error_text(error, "CoreSimulator is not running"))?,
            })
        }
    }

    /// 编号是 `udid` 的模拟器（`SimDevice`）。
    pub(super) fn device(&self, udid: &str) -> io::Result<Retained<AnyObject>> {
        let uuid = NSUUID::from_string(&NSString::from_str(udid))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{udid} is not a simulator")))?;
        let mut error: *mut NSError = ptr::null_mut();
        // SAFETY: 照框架里的声明传参；返回的对象由自动释放池持有，用完之前池不会清，要留下的多持有一份。
        unsafe {
            let set = send!(
                &*self.context,
                c"defaultDeviceSetWithError:",
                (&mut error => *mut *mut NSError) -> *mut AnyObject
            );
            if set.is_null() {
                return Err(io::Error::other(error_text(error, "cannot list the simulators")));
            }
            let devices = send!(set, c"devicesByUDID", () -> *const NSDictionary<NSUUID, AnyObject>);
            devices
                .as_ref()
                .and_then(|devices| devices.objectForKey(&uuid))
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no simulator {udid}")))
        }
    }
}

/// 框架给的错误 `error` 说的话，没给时用 `fallback`。
///
/// # Safety
///
/// `error` 要么为空，要么指着有效的错误。
pub(super) unsafe fn error_text(error: *const NSError, fallback: &str) -> String {
    // SAFETY: 由调用方保证。
    unsafe { error.as_ref() }.map_or_else(|| fallback.to_owned(), |error| error.localizedDescription().to_string())
}

pub(super) fn open(path: &Path) -> Result<*mut c_void, String> {
    let name = CString::new(path.as_os_str().as_bytes()).map_err(|err| err.to_string())?;
    // SAFETY: 路径以 NUL 结尾；载入的是 Apple 签名的框架，一直不卸载。
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW) };
    if handle.is_null() { Err(format!("cannot load {}: {}", path.display(), dl_error())) } else { Ok(handle) }
}

fn symbol(handle: *mut c_void, name: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: `handle` 是 `open` 打开的，名字以 NUL 结尾。
    let found = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if found.is_null() { Err(format!("SimulatorKit has no {}", name.to_string_lossy())) } else { Ok(found) }
}

fn dl_error() -> String {
    // SAFETY: dlerror 返回空或者以 NUL 结尾的文字，马上复制出来。
    unsafe {
        let error = libc::dlerror();
        if error.is_null() { String::new() } else { CStr::from_ptr(error).to_string_lossy().into_owned() }
    }
}
