//! 把解出来的画面缩小：用 VideoToolbox 缩，每个像素都算进去，字不断笔。

use std::{io, ptr, ptr::NonNull};

use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBufferPool, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange};
use objc2_video_toolbox::VTPixelTransferSession;

use super::{PixelBuffer, surface};

/// 一路画面用一个，只在一个线程上用。
pub struct Shrinker {
    session: CFRetained<VTPixelTransferSession>,
    /// 缩好的画面用的缓冲，换了尺寸重建。
    pool: Option<((u32, u32), CFRetained<CVPixelBufferPool>)>,
}

// SAFETY: 会话和缓冲池可以在任意线程上用；`Shrinker` 只交给一个线程。
unsafe impl Send for Shrinker {}

impl Shrinker {
    pub fn new() -> io::Result<Self> {
        let mut session = ptr::null_mut();
        // SAFETY: 输出参数指向本地变量。
        let status = unsafe { VTPixelTransferSession::create(None, NonNull::from(&mut session)) };
        match NonNull::new(session) {
            // SAFETY: Create 规则，返回的会话归调用方。
            Some(session) if status == 0 => Ok(Self { session: unsafe { CFRetained::from_raw(session) }, pool: None }),
            _ => Err(io::Error::other(format!("cannot create a scaler ({status})"))),
        }
    }

    /// `image` 缩成 `size`（宽高都要是偶数）的一份，像素格式不变。
    pub fn shrink(&mut self, image: &PixelBuffer, size: (u32, u32)) -> io::Result<PixelBuffer> {
        let pool = match self.pool.take() {
            Some((pooled, pool)) if pooled == size => pool,
            _ => surface::pool(size.0, size.1, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)?,
        };
        let shrunk = surface::pooled(&self.pool.insert((size, pool)).1)?;
        // SAFETY: 两个缓冲在调用期间都有效，返回时已经缩好。
        match unsafe { self.session.transfer_image(image, &shrunk) } {
            0 => Ok(shrunk),
            status => Err(io::Error::other(format!("cannot scale a frame ({status})"))),
        }
    }
}

impl Drop for Shrinker {
    fn drop(&mut self) {
        // SAFETY: 之后不再用它。
        unsafe { self.session.invalidate() };
    }
}
