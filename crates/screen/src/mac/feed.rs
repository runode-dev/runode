//! 把一张张画面交给 `Encoder`：在自己的队列上编，只编最新的一张，画面静止时按要求重编最近一张，停下以后补清楚
//! （`Refiner`）。有的机器（Intel 的 Mac）交一帧给编码器要等几十毫秒，编不过来时中间的帧丢掉，帧率降下来，不让画面
//! 越排越久。

use std::{
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dispatch2::{DispatchQueue, DispatchRetained, DispatchTime};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMClock, CMTime};
use objc2_core_video::CVImageBuffer;

use super::encoder::Encoder;
use crate::refine::{REPEAT_DELAY, Refiner};

/// 编码器和它的队列，丢掉以后不再出帧。
pub(crate) struct Feed {
    latest: Arc<Latest>,
    /// 编码的队列，就是 `Latest::queue`。
    queue: DispatchRetained<DispatchQueue>,
}

impl Feed {
    /// 第一帧是带参数集的关键帧。
    pub(crate) fn new(encoder: Encoder) -> Self {
        encoder.request_keyframe();
        let queue = DispatchQueue::new("dev.runode.screen.encode", None);
        let latest = Arc::new(Latest {
            encoder,
            last: Mutex::new(None),
            stopped: AtomicBool::new(false),
            refiner: Mutex::new(Refiner::default()),
            refine_scheduled: AtomicBool::new(false),
            queue: queue.clone(),
            pending: Mutex::new(None),
            draining: AtomicBool::new(false),
        });
        Self { latest, queue }
    }

    /// 交画面用的一头。
    pub(crate) fn latest(&self) -> &Arc<Latest> {
        &self.latest
    }

    pub(crate) fn encoder(&self) -> &Encoder {
        &self.latest.encoder
    }

    /// 出一帧带参数集的关键帧，画面静止时也出，重编最近一张。
    pub(crate) fn request_keyframe(&self) {
        self.latest.request_keyframe(&self.queue);
    }

    pub(crate) fn keyframes(&self) -> Keyframes {
        Keyframes { latest: Arc::downgrade(&self.latest), queue: self.queue.clone() }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        // `request_keyframe` 排着的重编不再做，正在做的等它做完，编码器里还没交出的帧也等它交出，
        // 丢掉以后才不再出帧。
        self.latest.stopped.store(true, Ordering::Relaxed);
        self.queue.exec_sync(|| {});
        self.latest.encoder.complete();
    }
}

/// 要关键帧用的句柄，编码回调里也能用：编码器最后一份要是在编码回调里丢掉，就在回调里等它交完帧，
/// 等不到，所以回调只持有弱引用，到编码的队列上才升成强引用。
#[derive(Clone)]
pub struct Keyframes {
    latest: Weak<Latest>,
    queue: DispatchRetained<DispatchQueue>,
}

impl Keyframes {
    /// 出一帧带参数集的关键帧，画面静止时也出；编码已经停了时什么都不做。
    pub fn request(&self) {
        let (latest, queue) = (self.latest.clone(), self.queue.clone());
        self.queue.exec_async(move || {
            if let Some(latest) = latest.upgrade() {
                latest.request_keyframe(&queue);
            }
        });
    }
}

/// 编码器和最近交给它的画面、时间戳；画面只在编码的队列（`queue`）上编。
pub(crate) struct Latest {
    encoder: Encoder,
    last: Mutex<Option<(CFRetained<CVImageBuffer>, CMTime)>>,
    stopped: AtomicBool,
    refiner: Mutex<Refiner>,
    /// 排着一次 `refine`，同时只排一次。
    refine_scheduled: AtomicBool,
    queue: DispatchRetained<DispatchQueue>,
    /// 交来了、还没编的最新一张；编码器忙时新来的顶掉它。
    pending: Mutex<Option<(CFRetained<CVImageBuffer>, CMTime)>>,
    /// 编码的队列上排着或正在跑 `drain`。
    draining: AtomicBool,
}

// SAFETY: CVPixelBuffer 可以在任意线程上读，这里只在锁里碰它；`Encoder` 本身是 Send + Sync。
unsafe impl Send for Latest {}
// SAFETY: CVPixelBuffer 可以在几个线程上同时读，这里只在锁里碰它；`Encoder` 本身是 Send + Sync。
unsafe impl Sync for Latest {}

impl Latest {
    /// 硬要一帧关键帧，过 `REPEAT_DELAY` 还没出时重编最近一张。
    fn request_keyframe(self: &Arc<Self>, queue: &DispatchQueue) {
        self.encoder.request_keyframe();
        let latest = self.clone();
        let when = DispatchTime::try_from(REPEAT_DELAY).unwrap_or(DispatchTime::NOW);
        let _ = queue.after(when, move || crate::callback::in_callback("keyframe repeat", || latest.encode_again()));
    }

    /// 来了一张新画面：记成最新的一张，编码的队列闲着时叫它来编。交出来以后不能再改它。
    pub(crate) fn offer(self: &Arc<Self>, image: CFRetained<CVImageBuffer>, pts: CMTime) {
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some((image, pts));
        if !self.draining.swap(true, Ordering::AcqRel) {
            let latest = self.clone();
            self.queue.exec_async(move || latest.drain());
        }
    }

    /// 在编码的队列上把最新的一张编掉。编完排到队尾再看有没有新的，不在这里接着编：编码器忙时一张要编
    /// 几十毫秒，画面一直在动就一直有新的，排在队列上的要关键帧（`Keyframes::request`）、补清楚要等到画面停下。
    fn drain(self: &Arc<Self>) {
        let next = self.pending.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some((image, pts)) = next {
            if !self.stopped.load(Ordering::Relaxed) {
                crate::callback::in_callback("screen encode", || self.encode(image, pts));
            }
            let latest = self.clone();
            self.queue.exec_async(move || latest.drain());
            return;
        }
        self.draining.store(false, Ordering::Release);
        // 放下标志之前刚到的那张没人叫来编，这里接着编；别人已经又叫了就交给它。
        let more = self.pending.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        if more && !self.draining.swap(true, Ordering::AcqRel) {
            let latest = self.clone();
            self.queue.exec_async(move || latest.drain());
        }
    }

    /// 编一张新画面，停下以后补清楚。
    fn encode(self: &Arc<Self>, image: CFRetained<CVImageBuffer>, pts: CMTime) {
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            let pts = match &*last {
                // SAFETY: 时间戳的算术。
                Some((_, previous)) => unsafe { pts.maximum(after(*previous)) },
                None => pts,
            };
            self.encoder.boost(false);
            self.encoder.encode(&image, pts);
            *last = Some((image, pts));
        }
        self.refine_after_change();
    }

    /// 画面静止时没有新的一张来，要的关键帧还没出时把最近一张再编一次。
    fn encode_again(self: &Arc<Self>) {
        if self.stopped.load(Ordering::Relaxed) || !self.encoder.keyframe_requested() {
            return;
        }
        // 要关键帧多半是观看端丢了帧、网络不好，不按补清楚时放大的码率编。
        self.encoder.boost(false);
        self.encode_last();
        // 这一帧按原来的码率编，补清楚的画面又糊了，和新画面一样停下以后重新补。
        self.refine_after_change();
    }

    /// 把最近一张再编一次，时间戳是现在：观看端按时间戳和到达的时刻估网络排队，重编的帧不能显得晚到了。
    fn encode_last(&self) {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((image, pts)) = &mut *last {
            // SAFETY: 时间戳的算术。
            *pts = unsafe { now().maximum(after(*pts)) };
            self.encoder.encode(image, *pts);
        }
    }

    /// 画面变了：重新算停下多久以后补清楚，要补就排上。
    fn refine_after_change(self: &Arc<Self>) {
        let now = Instant::now();
        let wait = {
            let mut refiner = self.refiner.lock().unwrap_or_else(PoisonError::into_inner);
            refiner.changed(now);
            refiner.wait(now)
        };
        if let Some(wait) = wait {
            self.schedule_refine(wait);
        }
    }

    /// 过 `wait` 在编码的队列上看要不要补一帧；已经排着一次时不再排，到时它自己按最新的情况再排。
    fn schedule_refine(self: &Arc<Self>, wait: Duration) {
        if self.refine_scheduled.swap(true, Ordering::Relaxed) {
            return;
        }
        let latest = self.clone();
        let when = DispatchTime::try_from(wait).unwrap_or(DispatchTime::NOW);
        let _ = self.queue.after(when, move || {
            latest.refine_scheduled.store(false, Ordering::Relaxed);
            crate::callback::in_callback("screen refine", || latest.refine());
        });
    }

    /// 到了该补的时候按放大的码率把最近一张再编一次，再排下一次。
    fn refine(self: &Arc<Self>) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        let mut refiner = self.refiner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(wait) = refiner.wait(now) else { return };
        if wait.is_zero() {
            self.encoder.boost(true);
            self.encode_last();
            refiner.refined(now);
        }
        match refiner.wait(now) {
            Some(wait) => {
                drop(refiner);
                self.schedule_refine(wait);
            }
            // 补够了，回到原来的码率。
            None => self.encoder.boost(false),
        }
    }
}

/// 主机时钟的现在，ScreenCaptureKit 的时间戳也按它。
pub(crate) fn now() -> CMTime {
    // SAFETY: 读主机时钟。
    unsafe { CMClock::host_time_clock().time() }
}

/// `pts` 之后一毫秒：编码器要时间戳一直往后走，重编的画面排在上一帧之后。
fn after(pts: CMTime) -> CMTime {
    // SAFETY: 时间戳的算术。
    unsafe { pts.add(CMTime::new(1, 1000)) }
}
