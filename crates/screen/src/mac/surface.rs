//! 把别处画在 IOSurface 上的画面编成视频：先用 CoreImage 在显卡上转正、缩放，拷进自己的缓冲，再交给 `Feed` 编。
//! 拷一份是因为同一块 IOSurface 会被下一帧原地盖掉，编码器读到一半时画面就撕开了。

use std::{io, ptr, ptr::NonNull, sync::Arc};

use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::AnyObject,
};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGAffineTransform, CGPoint, CGRect,
};
use objc2_core_image::{CIContext, CIImage, kCIContextWorkingColorSpace};
use objc2_core_video::{
    CVAttachmentMode, CVPixelBuffer, CVPixelBufferPool, kCVImageBufferColorPrimaries_ITU_R_709_2,
    kCVImageBufferColorPrimariesKey, kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferTransferFunctionKey,
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVImageBufferYCbCrMatrixKey, kCVPixelBufferHeightKey,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelBufferWidthKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSDictionary, NSNull};
use objc2_io_surface::IOSurfaceRef;

use super::{
    encoder::{Encoder, Sink},
    feed::{self, Feed, Keyframes},
};
use crate::{Codec, Event};

/// 编着的画面，丢掉以后不再出帧。
pub struct SurfaceFeed {
    feed: Feed,
    context: Retained<CIContext>,
    pool: CFRetained<CVPixelBufferPool>,
    width: u32,
    height: u32,
}

// SAFETY: CIContext 和 CVPixelBufferPool 可以在任意线程上用；`Feed` 本身是 Send + Sync。
unsafe impl Send for SurfaceFeed {}
// SAFETY: CIContext 和 CVPixelBufferPool 可以在几个线程上同时用；`Feed` 本身是 Send + Sync。
unsafe impl Sync for SurfaceFeed {}

impl SurfaceFeed {
    /// 编成 `width`×`height`（都要是偶数）、平均码率 `bitrate` bit/s 的视频，编码按 `codecs` 的先后挑。`on_event` 在
    /// VideoToolbox 的线程上收到编好的帧，第一帧是带参数集的关键帧。
    pub fn new(
        (width, height): (u32, u32),
        fps: u32,
        bitrate: u32,
        codecs: &[Codec],
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let sink: Arc<Sink> = Arc::new(on_event);
        let pool = pool(width, height, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)?;
        // SAFETY: 选项的值照文档是 NSNull：不做色彩管理，画面是什么颜色编出来就是什么颜色。
        let context = unsafe {
            let options =
                NSDictionary::<_, AnyObject>::from_slices(&[kCIContextWorkingColorSpace], &[&**NSNull::null()]);
            CIContext::contextWithOptions(Some(&options))
        };
        let feed = Feed::new(Encoder::new(width, height, fps, bitrate, codecs, sink)?);
        Ok(Self { feed, context, pool, width, height })
    }

    /// 编一张新画面：先顺时针转 `quarter_turns` 个 90 度，再拉成编的尺寸。返回时已经拷好，`surface` 可以再改。
    pub fn offer(&self, surface: &IOSurfaceRef, quarter_turns: u8) -> io::Result<()> {
        let buffer = pooled(&self.pool)?;
        describe_colors(&buffer);
        // SAFETY: 都是 CoreImage 的普通调用；画好了才返回。
        autoreleasepool(|_| unsafe {
            let image = CIImage::imageWithIOSurface(surface);
            let image = image.imageByApplyingOrientation(exif_orientation(quarter_turns));
            let extent = image.extent();
            let scale = (
                f64::from(self.width) / extent.size.width.max(1.),
                f64::from(self.height) / extent.size.height.max(1.),
            );
            let fit = CGAffineTransform {
                a: scale.0,
                b: 0.,
                c: 0.,
                d: scale.1,
                tx: -extent.origin.x * scale.0,
                ty: -extent.origin.y * scale.1,
            };
            let image = image.imageByApplyingTransform_highQualityDownsample(fit, true);
            let bounds = CGRect {
                origin: CGPoint { x: 0., y: 0. },
                size: objc2_core_foundation::CGSize { width: f64::from(self.width), height: f64::from(self.height) },
            };
            self.context.render_toCVPixelBuffer_bounds_colorSpace(&image, &buffer, bounds, None);
        });
        self.feed.latest().offer(buffer, feed::now());
        Ok(())
    }

    /// 出一帧带参数集的关键帧，画面静止时也出，重编最近一张。
    pub fn request_keyframe(&self) {
        self.feed.request_keyframe();
    }

    /// 在 `on_event` 里要关键帧用的句柄。
    pub fn keyframes(&self) -> Keyframes {
        self.feed.keyframes()
    }

    /// 改平均码率，单位 bit/s。
    pub fn set_bitrate(&self, bitrate: u32) -> io::Result<()> {
        self.feed.encoder().set_bitrate(bitrate)
    }

    /// 编码器选中的编码。
    pub fn codec(&self) -> Codec {
        self.feed.encoder().codec()
    }
}

/// 顺时针转 `quarter_turns` 个 90 度对应的 EXIF 方向。
fn exif_orientation(quarter_turns: u8) -> i32 {
    [1, 6, 3, 8][usize::from(quarter_turns % 4)]
}

/// 显卡和编码器直接用的缓冲的池子，像素格式是 `format`。
pub(super) fn pool(width: u32, height: u32, format: u32) -> io::Result<CFRetained<CVPixelBufferPool>> {
    // 池子收 32 位的数，格式的四个字符码不超出它。
    let number = |value: u32| CFNumber::new_i32(value as i32);
    let (format, width, height) = (number(format), number(width), number(height));
    let surface = CFDictionary::<CFString, CFType>::empty();
    // SAFETY: 读 CoreVideo 导出的常量。
    let keys = unsafe {
        [
            kCVPixelBufferPixelFormatTypeKey,
            kCVPixelBufferWidthKey,
            kCVPixelBufferHeightKey,
            kCVPixelBufferIOSurfacePropertiesKey,
            kCVPixelBufferMetalCompatibilityKey,
        ]
    };
    let attributes = CFDictionary::<CFString, CFType>::from_slices(
        &keys,
        &[&*format, &*width, &*height, surface.as_opaque(), CFBoolean::new(true)],
    );
    let mut pool = ptr::null_mut();
    // SAFETY: 属性的值是各个键要的类型；输出参数指向本地变量。
    let status =
        unsafe { CVPixelBufferPool::create(None, None, Some(attributes.as_opaque()), NonNull::from(&mut pool)) };
    match NonNull::new(pool) {
        // SAFETY: Create 规则，返回的池子归调用方。
        Some(pool) if status == 0 => Ok(unsafe { CFRetained::from_raw(pool) }),
        _ => Err(io::Error::other(format!("cannot allocate the frames ({status})"))),
    }
}

/// 从池子里取一个缓冲。
pub(super) fn pooled(pool: &CVPixelBufferPool) -> io::Result<CFRetained<CVPixelBuffer>> {
    let mut buffer = ptr::null_mut();
    // SAFETY: 输出参数指向本地变量。
    let status = unsafe { CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut buffer)) };
    match NonNull::new(buffer) {
        // SAFETY: Create 规则，返回的缓冲归调用方。
        Some(buffer) if status == 0 => Ok(unsafe { CFRetained::from_raw(buffer) }),
        _ => Err(io::Error::other(format!("cannot allocate a frame ({status})"))),
    }
}

/// 标明缓冲里是 BT.709 的颜色：CoreImage 照它换成 YCbCr，编码器照它写进码流，观看端照它换回来。
fn describe_colors(buffer: &CVPixelBuffer) {
    // SAFETY: 键和值都是 CoreVideo 导出的常量。
    unsafe {
        for (key, value) in [
            (kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
            (kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2),
            (kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2),
        ] {
            buffer.set_attachment(key, value, CVAttachmentMode::ShouldPropagate);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    use objc2_core_video::{
        CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress,
        CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    };
    use objc2_io_surface::{
        IOSurfaceLockOptions, kIOSurfaceBytesPerElement, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
    };

    use super::*;
    use crate::Decoder;

    const WIDTH: usize = 320;
    const HEIGHT: usize = 640;

    /// 左上、右上、左下、右下各是一种颜色（BGRA）的画面。
    fn quadrants(colors: [[u8; 4]; 4]) -> CFRetained<IOSurfaceRef> {
        let number = |value: usize| CFNumber::new_i32(value as i32);
        let (width, height, element) = (number(WIDTH), number(HEIGHT), number(4));
        let format = number(u32::from_be_bytes(*b"BGRA") as usize);
        // SAFETY: 键是 IOSurface 导出的常量，值是它们要的数。锁住期间按行宽写它自己的内存。
        unsafe {
            let keys = [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat];
            let properties =
                CFDictionary::<CFString, CFType>::from_slices(&keys, &[&*width, &*height, &*element, &*format]);
            let surface = IOSurfaceRef::new(properties.as_opaque()).unwrap();
            assert_eq!(surface.lock(IOSurfaceLockOptions::empty(), ptr::null_mut()), 0);
            let (base, stride) = (surface.base_address().cast::<u8>(), surface.bytes_per_row());
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let color = colors[usize::from(y >= HEIGHT / 2) * 2 + usize::from(x >= WIDTH / 2)];
                    base.as_ptr().add(y * stride + x * 4).cast::<[u8; 4]>().write(color);
                }
            }
            surface.unlock(IOSurfaceLockOptions::empty(), ptr::null_mut());
            surface
        }
    }

    /// 解出的全范围 NV12 画面四个角的颜色，按 BT.709 换回 RGB。
    fn corners(image: &CVPixelBuffer, width: usize, height: usize) -> [[f64; 3]; 4] {
        let (left, right, top, bottom) = (width / 4, width * 3 / 4, height / 4, height * 3 / 4);
        // SAFETY: 只读锁住期间按每个平面的行宽读它自己的内存。
        unsafe {
            assert_eq!(CVPixelBufferLockBaseAddress(image, CVPixelBufferLockFlags::ReadOnly), 0);
            let at = |plane: usize, x: usize, y: usize| {
                let stride = CVPixelBufferGetBytesPerRowOfPlane(image, plane);
                f64::from(*CVPixelBufferGetBaseAddressOfPlane(image, plane).cast::<u8>().add(y * stride + x))
            };
            let colors = [(left, top), (right, top), (left, bottom), (right, bottom)].map(|(x, y)| {
                let (luma, cb, cr) = (at(0, x, y), at(1, x / 2 * 2, y / 2) - 128., at(1, x / 2 * 2 + 1, y / 2) - 128.);
                [luma + 1.5748 * cr, luma - 0.1873 * cb - 0.4681 * cr, luma + 1.8556 * cb]
            });
            CVPixelBufferUnlockBaseAddress(image, CVPixelBufferLockFlags::ReadOnly);
            colors
        }
    }

    /// 编出的画面转正了、颜色没变，缩到要的尺寸；同一块 IOSurface 改了以后编的是新的。
    #[test]
    #[ignore = "needs a hardware encoder"]
    fn turns_and_keeps_the_colors() {
        const RED: [u8; 4] = [0x20, 0x20, 0xe0, 0xff];
        const GREEN: [u8; 4] = [0x20, 0xc0, 0x20, 0xff];
        const BLUE: [u8; 4] = [0xe0, 0x20, 0x20, 0xff];
        const GRAY: [u8; 4] = [0x80, 0x80, 0x80, 0xff];
        let surface = quadrants([RED, GREEN, BLUE, GRAY]);
        for (turns, (width, height), expected) in [
            (0, (320, 640), [RED, GREEN, BLUE, GRAY]),
            (1, (640, 320), [BLUE, RED, GRAY, GREEN]),
            (2, (160, 320), [GRAY, BLUE, GREEN, RED]),
            (3, (320, 160), [GREEN, GRAY, RED, BLUE]),
        ] {
            let (tx, rx) = mpsc::channel();
            let feed = SurfaceFeed::new((width, height), 60, 20_000_000, &[Codec::Hevc], move |event| {
                let _ = tx.send(event);
            })
            .unwrap();
            feed.offer(&surface, turns).unwrap();
            let mut decoder = Decoder::new().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let decoded = loop {
                let event = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
                if let Event::Frame(frame) = event
                    && let Some(decoded) = decoder.decode(&frame).unwrap()
                {
                    break decoded;
                }
            };
            assert_eq!((decoded.width, decoded.height), (width, height));
            for (found, [blue, green, red, _]) in
                corners(&decoded.image, width as usize, height as usize).iter().zip(expected)
            {
                let wanted = [red, green, blue].map(f64::from);
                assert!(
                    found.iter().zip(wanted).all(|(found, wanted)| (found - wanted).abs() < 12.),
                    "{turns} turns: {found:?} instead of {wanted:?}"
                );
            }
        }
    }
}
