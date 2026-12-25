//! 模拟器带 `-streamOutput` 起的时候，把屏幕上的每一帧写进一块 POSIX 共享内存，屏幕不动时不写。这里一有新的就拷进自己的
//! IOSurface 交出去。

use std::{
    ffi::CString,
    io,
    ptr::{self, NonNull},
    slice,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_io_surface::{
    IOSurfaceLockOptions, IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceHeight, kIOSurfacePixelFormat,
    kIOSurfaceWidth,
};

use super::sdk::{Display, Sdk};
use crate::{Event, OnEvent, Surface};

/// 每隔这么久看一次有没有新的一帧。
const TICK: Duration = Duration::from_millis(4);
/// 画面动过以后，最快每隔这么久问一次手机有没有转向、熄屏。
const DISPLAY_CHECK: Duration = Duration::from_millis(500);
/// 这么久没有新的一帧就重新打开共享内存：画面变大时模拟器删掉旧的、另建一块。
const REOPEN: Duration = Duration::from_secs(1);

/// 在看的画面，丢掉以后不再交出新的。
pub(super) struct Video {
    picture: Arc<Picture>,
    closed: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

struct Picture {
    display: Arc<Mutex<Display>>,
    /// 最近一帧。交出去到对面用完之前都锁着，不会被下一帧盖掉。
    surface: Mutex<Option<Surface>>,
    on_event: OnEvent,
}

impl Video {
    /// 看 hdc 编号是 `serial`、端口是 `port` 的模拟器，跟着手机更新 `display`。
    pub(super) fn start(
        sdk: Sdk,
        serial: &str,
        port: u16,
        display: Arc<Mutex<Display>>,
        on_event: OnEvent,
    ) -> io::Result<Self> {
        let memory = Memory::open(port).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => io::Error::new(
                io::ErrorKind::NotFound,
                "this HarmonyOS emulator was not started by Runode, so its screen cannot be watched: \
                 shut it down, then boot it from Runode",
            ),
            _ => err,
        })?;
        let picture = Arc::new(Picture { display, surface: Mutex::default(), on_event });
        let closed = Arc::new(AtomicBool::new(false));
        let (moved, moves) = mpsc::channel();
        thread::spawn({
            let (picture, serial) = (picture.clone(), serial.to_owned());
            move || {
                while moves.recv().is_ok() {
                    match sdk.display(&serial) {
                        Ok(display) => picture.change(display),
                        Err(err) => tracing::debug!("cannot tell how the simulator's screen is: {err}"),
                    }
                }
            }
        });
        let reader = thread::spawn({
            let (picture, closed) = (picture.clone(), closed.clone());
            move || read(&picture, memory, port, &closed, &moved)
        });
        Ok(Self { picture, closed, reader: Some(reader) })
    }

    /// 把最近一帧再交一次。
    pub(super) fn refresh(&self) {
        self.picture.show();
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// 到 `closed` 为止把每个新的一帧交出去；画面动过以后从 `moved` 说一声。
fn read(picture: &Picture, mut memory: Memory, port: u16, closed: &AtomicBool, moved: &mpsc::Sender<()>) {
    let mut seen = 0;
    let (mut fresh, mut checked) = (Instant::now(), Instant::now());
    let mut unchecked = false;
    while !closed.load(Ordering::Relaxed) {
        if memory.sequence() != seen
            && let Some(sequence) = picture.take(&memory)
        {
            seen = sequence;
            fresh = Instant::now();
            unchecked = true;
            picture.show();
        } else if fresh.elapsed() >= REOPEN {
            fresh = Instant::now();
            if let Ok(reopened) = Memory::open(port) {
                memory = reopened;
            }
        }
        if unchecked && checked.elapsed() >= DISPLAY_CHECK {
            checked = Instant::now();
            unchecked = false;
            let _ = moved.send(());
        }
        thread::sleep(TICK);
    }
}

impl Picture {
    /// 把 `memory` 里的一帧拷过来，返回它的序号；它还没写完、拷到一半被下一帧盖掉了的返回空。
    fn take(&self, memory: &Memory) -> Option<u64> {
        let (sequence, (width, height)) = (memory.sequence(), memory.size()?);
        if !memory.complete() {
            return None;
        }
        let mut surface = self.surface.lock().unwrap_or_else(PoisonError::into_inner);
        let fits = surface.as_ref().is_some_and(|it| (it.0.width(), it.0.height()) == (width, height));
        if !fits {
            *surface = Some(Surface(blank(width, height)?));
        }
        let pixels = memory.pixels(width, height)?;
        fill(&surface.as_ref()?.0, |row, y| row[..width * 4].copy_from_slice(&pixels[y * width * 4..][..width * 4]));
        fence(Ordering::Acquire);
        (memory.complete() && memory.sequence() == sequence).then_some(sequence)
    }

    /// 把最近一帧交出去。
    fn show(&self) {
        let surface = self.surface.lock().unwrap_or_else(PoisonError::into_inner);
        let turn = self.display.lock().unwrap_or_else(PoisonError::into_inner).turn;
        if let Some(surface) = &*surface {
            (self.on_event)(Event::Surface { surface: surface.clone(), turn });
        }
    }

    fn change(&self, display: Display) {
        let before = std::mem::replace(&mut *self.display.lock().unwrap_or_else(PoisonError::into_inner), display);
        if !display.lit {
            // 熄了屏，模拟器写的最后一帧还是亮着时的样子。
            if let Some(surface) = &*self.surface.lock().unwrap_or_else(PoisonError::into_inner) {
                fill(&surface.0, |row, _| row.fill(0));
            }
        } else if before == display {
            return;
        }
        let (width, height) = display.size();
        if (width, height) != before.size() {
            (self.on_event)(Event::Resized { width, height });
        }
        self.show();
    }
}

/// 新建一块装得下 `width`×`height` 像素 RGBA 的 IOSurface。
fn blank(width: usize, height: usize) -> Option<CFRetained<IOSurfaceRef>> {
    let number = |value: usize| CFNumber::new_i64(value as i64);
    let format = u32::from_be_bytes(*b"RGBA") as usize;
    // SAFETY: 这几个键是框架里的常量，值照文档都是数字。
    unsafe {
        let keys = [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat];
        let values = [number(width), number(height), number(4), number(format)];
        let values = [&values[0], &values[1], &values[2], &values[3]].map(|value| -> &CFType { value });
        let properties = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
        IOSurfaceRef::new(properties.as_opaque())
    }
}

/// 用 `write` 依次写 `surface` 的每一行，给它这一行的字节和行号。
fn fill(surface: &IOSurfaceRef, write: impl Fn(&mut [u8], usize)) {
    let stride = surface.bytes_per_row();
    // SAFETY: 锁着的时候从基址起有「行高×行数」个字节可写，别处不写它；种子用不着。
    unsafe {
        surface.lock(IOSurfaceLockOptions::empty(), ptr::null_mut());
        for y in 0..surface.height() {
            let row = surface.base_address().cast::<u8>().as_ptr().add(y * stride);
            write(slice::from_raw_parts_mut(row, stride), y);
        }
        surface.unlock(IOSurfaceLockOptions::empty(), ptr::null_mut());
    }
}

/// 模拟器写画面的那块共享内存，只读。开头是 `Header`，后面是竖着的一帧 RGBA，行和行之间没有空隙。
struct Memory {
    base: NonNull<u8>,
    len: usize,
}

#[repr(C)]
struct Header {
    magic: [u8; 4],
    /// 这一帧写完了是 1。
    complete: AtomicU32,
    /// 第几帧。
    sequence: AtomicU64,
    /// Unix 时间，微秒。
    _time: AtomicU64,
    width: AtomicU32,
    height: AtomicU32,
}

/// 像素从这里起；`Header` 到它之间的用不着。
const PIXELS: usize = 0x2c;

// SAFETY: 只读的映射，在哪个线程上读、解除都行。
unsafe impl Send for Memory {}

impl Memory {
    fn open(port: u16) -> io::Result<Self> {
        let name = CString::new(format!("/emu-shm-frame-{port}"))?;
        // SAFETY: 名字以 NUL 结尾；描述符用完就关，映射由 `Drop` 解除。
        unsafe {
            let file = libc::shm_open(name.as_ptr(), libc::O_RDONLY);
            if file < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut status: libc::stat = std::mem::zeroed();
            let mapped = if libc::fstat(file, &mut status) == 0 {
                let len = status.st_size as usize;
                let base = libc::mmap(ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file, 0);
                if base == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok((base, len)) }
            } else {
                Err(io::Error::last_os_error())
            };
            libc::close(file);
            let (base, len) = mapped?;
            let base = NonNull::new(base.cast()).ok_or_else(|| io::Error::other("mapped at null"))?;
            let memory = Self { base, len };
            if len < PIXELS || memory.header().magic != *b"HMFR" {
                return Err(io::Error::other("this version of the HarmonyOS emulator gives its screen in another way"));
            }
            Ok(memory)
        }
    }

    fn header(&self) -> &Header {
        // SAFETY: 映射按页对齐，打开时核对过装得下；模拟器会改的几个字段都按原子的读。
        unsafe { self.base.cast().as_ref() }
    }

    fn sequence(&self) -> u64 {
        self.header().sequence.load(Ordering::Acquire)
    }

    fn complete(&self) -> bool {
        self.header().complete.load(Ordering::Acquire) == 1
    }

    /// 画面的宽高；还没有画面时为空。
    fn size(&self) -> Option<(usize, usize)> {
        let (width, height) = (
            self.header().width.load(Ordering::Relaxed) as usize,
            self.header().height.load(Ordering::Relaxed) as usize,
        );
        (width > 0 && height > 0).then_some((width, height))
    }

    /// 一帧 `width`×`height` 的像素；装不下时为空。
    fn pixels(&self, width: usize, height: usize) -> Option<&[u8]> {
        let len = width.checked_mul(height)?.checked_mul(4)?;
        // SAFETY: 核对过没有出映射的范围。读的时候模拟器可能正在写，读到的只当字节用，由调用方核对序号。
        (len <= self.len - PIXELS).then(|| unsafe { slice::from_raw_parts(self.base.as_ptr().add(PIXELS), len) })
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: 是 `open` 映射的那一段，借出去的都不超过 `self` 的生命期。
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.len) };
    }
}
