//! 远端的画面：在读连接的线程上把 HEVC 或 H.264 解成能直接画的一帧（`Picture`）。macOS 上
//! 解成 IOSurface 支持的像素缓冲，交给 GPUI 的 `surface` 元素、不拷像素；Windows 上解成 BGRA，包成
//! `RenderImage`。别的系统没有解码器，远程桌面不可用。

use std::io;

use gpui::{AnyElement, IntoElement as _};
#[cfg(any(target_os = "macos", windows))]
use gpui::{ObjectFit, Styled as _};
use runode_types::screen::{Codec, VideoFrame};

use super::input::shrunk_size;

/// 解出来、能直接画的一帧。
pub struct Picture {
    /// 远端交来的尺寸，`image` 可能缩过。
    pub width: u32,
    pub height: u32,
    /// `image` 缩成的尺寸，没缩过时为空。
    shrunk: Option<(u32, u32)>,
    #[cfg(target_os = "macos")]
    image: runode_screen::PixelBuffer,
    #[cfg(windows)]
    pub(super) image: std::sync::Arc<gpui::RenderImage>,
}

// SAFETY: 像素缓冲建好以后只读，CoreVideo 的对象可以跨线程交出去。
#[cfg(target_os = "macos")]
unsafe impl Send for Picture {}

impl Picture {
    /// 画在 `area` 个物理像素的地方正合适：该缩的缩好了，也没有缩得太小。
    pub fn suits(&self, area: (f32, f32)) -> bool {
        self.shrunk == shrunk_size((self.width, self.height), area)
    }

    /// 铺满父元素、等比缩放居中。
    pub fn render(&self) -> AnyElement {
        #[cfg(target_os = "macos")]
        {
            gpui::surface(self.image.clone()).object_fit(ObjectFit::Contain).size_full().into_any_element()
        }
        #[cfg(windows)]
        {
            use gpui::StyledImage as _;
            gpui::img(gpui::ImageSource::Render(self.image.clone()))
                .object_fit(ObjectFit::Contain)
                .size_full()
                .into_any_element()
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            gpui::div().into_any_element()
        }
    }
}

/// 这个系统能不能当远程桌面的观看端。
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

/// 这里解得了的编码，想要的排前面：同样的码率下 HEVC 清楚些。Windows 10 上 HEVC 的解码器要另装，没有时只要 H.264。
pub fn codecs() -> Vec<Codec> {
    #[cfg(any(target_os = "macos", windows))]
    {
        static CODECS: std::sync::OnceLock<Vec<Codec>> = std::sync::OnceLock::new();
        CODECS
            .get_or_init(|| {
                [Codec::Hevc, Codec::H264]
                    .into_iter()
                    .filter(|&codec| runode_screen::Decoder::supports(codec))
                    .collect()
            })
            .clone()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        vec![Codec::Hevc, Codec::H264]
    }
}

/// 一路画面的解码器，只在读连接的线程上用。
pub struct VideoDecoder {
    #[cfg(any(target_os = "macos", windows))]
    inner: runode_screen::Decoder,
    #[cfg(target_os = "macos")]
    shrinker: runode_screen::Shrinker,
}

impl VideoDecoder {
    pub fn new() -> io::Result<Self> {
        #[cfg(any(target_os = "macos", windows))]
        {
            Ok(Self {
                inner: runode_screen::Decoder::new()?,
                #[cfg(target_os = "macos")]
                shrinker: runode_screen::Shrinker::new()?,
            })
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        Err(io::Error::new(io::ErrorKind::Unsupported, "remote desktop is not available on this system"))
    }

    /// 解一帧，照要画在的 `area` 个物理像素的地方缩好；还在等关键帧或解码器还没出帧时为 `Ok(None)`，解错时报错。
    pub fn decode(&mut self, frame: &VideoFrame, area: (f32, f32)) -> io::Result<Option<Picture>> {
        #[cfg(any(target_os = "macos", windows))]
        {
            let Some(decoded) = self.inner.decode(frame)? else { return Ok(None) };
            let (width, height) = (decoded.width, decoded.height);
            let shrunk = shrunk_size((width, height), area);
            #[cfg(target_os = "macos")]
            let image = match shrunk {
                Some(size) => self.shrinker.shrink(&decoded.image, size)?,
                None => decoded.image,
            };
            #[cfg(windows)]
            let image = {
                let mut buffer = image::RgbaImage::from_raw(width, height, decoded.bgra)
                    .ok_or_else(|| io::Error::other("a decoded frame of the wrong size"))?;
                if let Some((width, height)) = shrunk {
                    buffer = image::imageops::thumbnail(&buffer, width, height);
                }
                std::sync::Arc::new(gpui::RenderImage::new([image::Frame::new(buffer)]))
            };
            Ok(Some(Picture { width, height, shrunk, image }))
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = (frame, area);
            Ok(None)
        }
    }

    /// 丢掉解到一半的状态，从下一个关键帧重新开始。
    pub fn reset(&mut self) {
        #[cfg(any(target_os = "macos", windows))]
        self.inner.reset();
    }

    /// 在等关键帧，该向远端要一个。
    pub fn needs_keyframe(&self) -> bool {
        #[cfg(any(target_os = "macos", windows))]
        {
            self.inner.needs_keyframe()
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        true
    }
}
