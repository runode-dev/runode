//! 用 ScreenCaptureKit 采集一块屏幕，交给 `Feed` 编。屏幕没变时 ScreenCaptureKit 不出带画面的帧，静止时几乎不占
//! 带宽。

use std::{
    io,
    sync::{Arc, mpsc},
    time::Duration,
};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::{
    AllocAnyThread as _, DefinedClass as _, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamErrorCode, SCStreamErrorDomain, SCStreamOutput, SCStreamOutputType,
};

use super::{
    awake::KeepAwake,
    encoder::{Encoder, Sink},
    feed::{Feed, Keyframes, Latest},
};
use crate::{Codec, Event, Options};

/// 等 ScreenCaptureKit 的完成回调最多这么久。
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(10);
/// `SCStreamConfiguration::queueDepth` 不该超过的帧数，ScreenCaptureKit 的文档这样要求。
const MAX_QUEUE_DEPTH: isize = 8;

/// 开着的采集，丢掉时停下。
pub struct Capture {
    stream: Retained<SCStream>,
    feed: Feed,
    _output: Retained<Output>,
    /// ScreenCaptureKit 在它上面交帧。
    _capture_queue: DispatchRetained<DispatchQueue>,
    _awake: KeepAwake,
}

// SAFETY: SCStream 的方法可以在任意线程上调用；`Feed` 本身是 Send + Sync，其余字段只为持有。
unsafe impl Send for Capture {}
// SAFETY: SCStream 的方法可以在几个线程上同时调用；`Feed` 本身是 Sync，其余字段只为持有。
unsafe impl Sync for Capture {}

impl Capture {
    /// 开始采集，`on_event` 在 ScreenCaptureKit 和 VideoToolbox 的线程上收到编好的帧和停下的原因。
    /// 第一帧是带参数集的关键帧。没有屏幕录制的授权、屏幕不存在时返回错误。
    pub fn start(options: &Options, on_event: impl Fn(Event) + Send + Sync + 'static) -> io::Result<Self> {
        let sink: Arc<Sink> = Arc::new(on_event);
        let awake = KeepAwake::acquire();
        let display = display(options.display)?;
        let encoder =
            Encoder::new(options.width, options.height, options.fps, options.bitrate, &options.codecs, sink.clone())?;
        let feed = Feed::new(encoder);
        let capture_queue = DispatchQueue::new("dev.runode.screen", None);
        let output = Output::new(Ivars { latest: feed.latest().clone(), sink });
        // SAFETY: 以下都是 ScreenCaptureKit 的普通调用，对象都由 Retained 持有到 `Capture` 丢掉。
        unsafe {
            let filter =
                SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &NSArray::new());
            let config = SCStreamConfiguration::new();
            config.setWidth(options.width as usize);
            config.setHeight(options.height as usize);
            config.setMinimumFrameInterval(CMTime::new(1, options.fps.max(1) as i32));
            config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            config.setShowsCursor(options.cursor);
            // `Feed` 一直留着一张，多要一张免得 ScreenCaptureKit 没有空的缓冲可写，但不过它的上限。
            config.setQueueDepth((config.queueDepth() + 1).min(MAX_QUEUE_DEPTH));
            let delegate = ProtocolObject::<dyn SCStreamDelegate>::from_ref(&*output);
            let stream =
                SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &config, Some(delegate));
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&capture_queue),
                )
                .map_err(|error| io::Error::other(error.localizedDescription().to_string()))?;
            let (tx, rx) = mpsc::channel();
            let done = RcBlock::new(move |error: *mut NSError| {
                crate::callback::in_callback("capture start", || {
                    let _ = tx.send(error_text(error));
                });
            });
            stream.startCaptureWithCompletionHandler(Some(&done));
            wait(&rx, "start the screen capture")?;
            Ok(Self { stream, feed, _output: output, _capture_queue: capture_queue, _awake: awake })
        }
    }

    /// 出一帧带参数集的关键帧：手机丢了帧、刚连上要从头解时用。屏幕静止时也出，重编最近一张画面。
    pub fn request_keyframe(&self) {
        self.feed.request_keyframe();
    }

    /// 在 `on_event` 里要关键帧用的句柄，不让采集活下去。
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

impl Drop for Capture {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |error: *mut NSError| {
            crate::callback::in_callback("capture stop", || {
                let _ = tx.send(error_text(error));
            });
        });
        // SAFETY: 停下这条流；等它停好，丢掉以后 `on_event` 不再收到帧。
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&done)) };
        if let Err(err) = wait(&rx, "stop the screen capture") {
            tracing::warn!("{err}");
        }
    }
}

fn error_text(error: *mut NSError) -> Result<(), String> {
    // SAFETY: 回调给的错误要么为空，要么在回调期间有效。
    match unsafe { error.as_ref() } {
        Some(error) => Err(format!("{} ({})", error.localizedDescription(), error.code())),
        None => Ok(()),
    }
}

/// ScreenCaptureKit 的错误 `error` 是不是用户没授权屏幕录制（`SCStreamErrorCode::UserDeclined`）。
fn user_declined(error: *mut NSError) -> bool {
    // SAFETY: 回调给的错误要么为空，要么在回调期间有效；错误域是系统的常量字符串。
    unsafe { error.as_ref() }.is_some_and(|error| {
        error.code() == SCStreamErrorCode::UserDeclined.0 && *error.domain() == *unsafe { SCStreamErrorDomain }
    })
}

fn wait(rx: &mpsc::Receiver<Result<(), String>>, what: &str) -> io::Result<()> {
    match rx.recv_timeout(CALLBACK_TIMEOUT) {
        Ok(result) => result.map_err(|err| io::Error::other(format!("cannot {what}: {err}"))),
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, format!("cannot {what}: no answer"))),
    }
}

/// 按 `CGDirectDisplayID` 找 ScreenCaptureKit 的屏幕；问它时系统核对屏幕录制的授权。列不出时只有 ScreenCaptureKit
/// 说是用户没授权、或者这个进程确实没有屏幕录制的授权，才归成 `StopCause::NoScreenCapture`，别的原因照原话报。
fn display(id: u32) -> io::Result<Retained<SCDisplay>> {
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        crate::callback::in_callback("display list", || {
            // SAFETY: 回调给的内容要么为空，要么有效，这里多持有一份。
            let content = unsafe { Retained::retain(content) };
            let _ = tx.send(content.ok_or_else(|| (error_text(error).err().unwrap_or_default(), user_declined(error))));
        });
    });
    // 只列屏上的窗口：列全部窗口要几百毫秒，这里只要屏幕。
    // SAFETY: ScreenCaptureKit 自己复制回调块。
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &handler,
        )
    };
    let content = rx
        .recv_timeout(CALLBACK_TIMEOUT)
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "cannot list the displays: no answer"))?
        .map_err(|(err, declined)| {
            let message = format!("cannot list the displays: {err}");
            if declined || !super::permissions().screen_capture {
                crate::caused_error(crate::StopCause::NoScreenCapture, io::ErrorKind::PermissionDenied, message)
            } else {
                io::Error::other(message)
            }
        })?;
    // SAFETY: 读列表里的屏幕。
    let displays = unsafe { content.displays() };
    (0..displays.count())
        .map(|index| displays.objectAtIndex(index))
        // SAFETY: 读屏幕的编号。
        .find(|display| unsafe { display.displayID() } == id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no display {id}")))
}

struct Ivars {
    latest: Arc<Latest>,
    sink: Arc<Sink>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = Ivars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            crate::callback::in_callback("screen frame", || {
                // SAFETY: 回调期间样本有效；屏幕没变时样本不带画面，跳过。
                unsafe {
                    if let Some(image) = sample.image_buffer() {
                        self.ivars().latest.offer(image, sample.presentation_time_stamp());
                    }
                }
            });
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            crate::callback::in_callback("capture stopped", || {
                (self.ivars().sink)(Event::Stopped(format!("{} ({})", error.localizedDescription(), error.code())));
            });
        }
    }
);

impl Output {
    fn new(ivars: Ivars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        // SAFETY: NSObject 的 init。
        unsafe { msg_send![super(this), init] }
    }
}
