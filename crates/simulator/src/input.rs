//! 键鼠和命令行的操作换成手指和按键（`Controls`），各平台只管把它们送进模拟器（`Device`）。

use std::{
    io,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use runode_types::{
    input::{Key, MouseButton},
    screen::{ScreenInput, ScreenMods},
    simulator::SimulatorButton,
};

/// 点一下时手指停多久。
const TAP: Duration = Duration::from_millis(60);
/// 划动时每隔这么久挪一次。iOS 的框架丢掉来得更密的。
const STEP: Duration = Duration::from_millis(17);
/// 滚轮停下这么久就抬起手指；停住再抬，内容不会接着滑。
const SCROLL_END: Duration = Duration::from_millis(120);
/// 滚轮的一点算屏幕短边的几分之一，约是手机上的一个点。
pub(crate) const POINTS_ACROSS: f64 = 400.;
/// 滚轮起头先多挪这么多点，过了系统认拖动的门槛，抬起时不会当成点了一下。
const SCROLL_SLOP: f64 = 12.;
/// 合成拖动的手指离屏幕边缘至少这么大比例，不碰系统的边缘手势。
pub(crate) const SCROLL_MARGIN: f64 = 0.08;

/// 手指碰到、挪动、离开屏幕。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Touch {
    Down,
    Move,
    Up,
}

/// 接上的一台模拟器。坐标是屏幕正着看时的像素，和截图里的一样。
pub(crate) trait Device: Send + Sync {
    /// 屏幕正着看时的像素尺寸。
    fn size(&self) -> (u32, u32);
    fn touch(&self, touch: Touch, x: f64, y: f64) -> io::Result<()>;
    /// 手指从 `from` 匀速划到 `to`，用时 `duration`。
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration: Duration) -> io::Result<()> {
        self.touch(Touch::Down, from.0, from.1)?;
        let steps = (duration.as_millis() / STEP.as_millis()).max(1) as u32;
        for step in 1..=steps {
            thread::sleep(duration / steps);
            let along = f64::from(step) / f64::from(steps);
            self.touch(Touch::Move, from.0 + (to.0 - from.0) * along, from.1 + (to.1 - from.1) * along)?;
        }
        self.touch(Touch::Up, to.0, to.1)
    }
    /// 指针在 `at` 时滚动，把内容往右、往下挪 `dx`、`dy` 个点。返回 false 的要合成手指拖。
    fn wheel(&self, at: (f64, f64), dx: f64, dy: f64) -> io::Result<bool> {
        let _ = (at, dx, dy);
        Ok(false)
    }
    /// 按一下再松开。
    fn key(&self, key: Key, mods: ScreenMods) -> io::Result<()>;
    /// 往输入框里打一行字，没有换行。
    fn text(&self, text: &str) -> io::Result<()>;
    fn press(&self, button: SimulatorButton) -> io::Result<()>;
    /// 马上再交一帧能独立解码的画面。
    fn refresh(&self) -> io::Result<()>;
    /// 模拟器还开着。
    fn alive(&self) -> bool;
}

/// 操作一台模拟器，记着手指和滚轮的状态。
pub(crate) struct Controls {
    device: Arc<dyn Device>,
    /// 指针在哪，像素。
    pointer: (f64, f64),
    /// 鼠标左键按着，手指贴在屏幕上。
    down: bool,
    scroll: Option<Scroll>,
}

/// 滚轮合成的拖动。
struct Scroll {
    finger: (f64, f64),
    last: Instant,
}

impl Controls {
    pub(crate) fn new(device: Arc<dyn Device>) -> Self {
        Self { device, pointer: (0., 0.), down: false, scroll: None }
    }

    pub(crate) fn alive(&self) -> bool {
        self.device.alive()
    }

    pub(crate) fn refresh(&self) -> io::Result<()> {
        self.device.refresh()
    }

    pub(crate) fn tap(&self, at: (u32, u32)) -> io::Result<()> {
        self.swipe(at, at, TAP)
    }

    /// 手指从 `from` 匀速划到 `to`，用时 `duration`；两点相同时是按住这么久。
    pub(crate) fn swipe(&self, from: (u32, u32), to: (u32, u32), duration: Duration) -> io::Result<()> {
        let pixel = |(x, y): (u32, u32)| (f64::from(x), f64::from(y));
        if from != to {
            return self.device.swipe(pixel(from), pixel(to), duration);
        }
        let (x, y) = pixel(from);
        self.device.touch(Touch::Down, x, y)?;
        thread::sleep(duration);
        self.device.touch(Touch::Up, x, y)
    }

    /// 打一段字：换行和制表符按键敲，其余的一行一行交给模拟器。
    pub(crate) fn text(&self, text: &str) -> io::Result<()> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        for part in text.split_inclusive(['\n', '\t']) {
            let line = part.trim_end_matches(['\n', '\t']);
            if !line.is_empty() {
                self.device.text(line)?;
            }
            match &part[line.len()..] {
                "\n" => self.device.key(Key::Enter, ScreenMods::default())?,
                "\t" => self.device.key(Key::Tab, ScreenMods::default())?,
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn press(&self, button: SimulatorButton) -> io::Result<()> {
        self.device.press(button)
    }

    pub(crate) fn input(&mut self, input: &ScreenInput) -> io::Result<()> {
        match input {
            ScreenInput::MouseMove { x, y } => {
                self.pointer = self.pixels(*x, *y);
                if self.down { self.device.touch(Touch::Move, self.pointer.0, self.pointer.1) } else { Ok(()) }
            }
            ScreenInput::MouseButton { button: MouseButton::Left, down, x, y, .. } => {
                self.end_scroll()?;
                self.pointer = self.pixels(*x, *y);
                self.down = *down;
                self.device.touch(if *down { Touch::Down } else { Touch::Up }, self.pointer.0, self.pointer.1)
            }
            // 手机上没有右键和中键。
            ScreenInput::MouseButton { .. } => Ok(()),
            ScreenInput::Scroll { dx, dy } => self.scroll(f64::from(*dx), f64::from(*dy)),
            ScreenInput::Key { key, mods } => self.device.key(*key, *mods),
            ScreenInput::Text { text } => self.text(text),
        }
    }

    /// 离该抬起滚轮合成的手指还有多久；没在滚时为空。
    pub(crate) fn scroll_wait(&self) -> Option<Duration> {
        self.scroll.as_ref().map(|scroll| SCROLL_END.saturating_sub(scroll.last.elapsed()))
    }

    /// 抬起滚轮合成的手指；没在滚时什么都不做。
    pub(crate) fn end_scroll(&mut self) -> io::Result<()> {
        match self.scroll.take() {
            Some(Scroll { finger: (x, y), .. }) => self.device.touch(Touch::Up, x, y),
            None => Ok(()),
        }
    }

    /// 抬起还贴着屏幕的手指。
    pub(crate) fn release(&mut self) -> io::Result<()> {
        self.end_scroll()?;
        if std::mem::take(&mut self.down) {
            self.device.touch(Touch::Up, self.pointer.0, self.pointer.1)
        } else {
            Ok(())
        }
    }

    /// 从指针那里起一次拖动，跟着滚轮挪；快到屏幕边上时抬起来，回到指针那里重新起。
    fn scroll(&mut self, dx: f64, dy: f64) -> io::Result<()> {
        if self.down || (dx, dy) == (0., 0.) || self.device.wheel(self.pointer, dx, dy)? {
            return Ok(());
        }
        let (width, height) = self.device.size();
        let (width, height) = (f64::from(width), f64::from(height));
        let inside = |(x, y): (f64, f64)| {
            let margin = SCROLL_MARGIN;
            (x.clamp(width * margin, width * (1. - margin)), y.clamp(height * margin, height * (1. - margin)))
        };
        let point = width.min(height) / POINTS_ACROSS;
        let (dx, dy) = (dx * point, dy * point);
        let from = match self.scroll.take() {
            Some(Scroll { finger, .. }) if inside((finger.0 + dx, finger.1 + dy)) == (finger.0 + dx, finger.1 + dy) => {
                finger
            }
            Some(Scroll { finger, .. }) => {
                self.device.touch(Touch::Up, finger.0, finger.1)?;
                self.start_scroll(inside(self.pointer), dx, dy, point)?
            }
            None => self.start_scroll(inside(self.pointer), dx, dy, point)?,
        };
        let finger = inside((from.0 + dx, from.1 + dy));
        self.device.touch(Touch::Move, finger.0, finger.1)?;
        self.scroll = Some(Scroll { finger, last: Instant::now() });
        Ok(())
    }

    /// 手指按在 `at`，朝滚动的方向挪过认拖动的门槛，返回挪到了哪里。
    fn start_scroll(&self, at: (f64, f64), dx: f64, dy: f64, point: f64) -> io::Result<(f64, f64)> {
        self.device.touch(Touch::Down, at.0, at.1)?;
        thread::sleep(STEP);
        let slop = SCROLL_SLOP * point / dx.hypot(dy).max(f64::MIN_POSITIVE);
        let moved = (at.0 + dx * slop, at.1 + dy * slop);
        self.device.touch(Touch::Move, moved.0, moved.1)?;
        thread::sleep(STEP);
        Ok(moved)
    }

    /// 画面上的比例换成像素。
    fn pixels(&self, x: f64, y: f64) -> (f64, f64) {
        let (width, height) = self.device.size();
        (x.clamp(0., 1.) * f64::from(width.max(1) - 1), y.clamp(0., 1.) * f64::from(height.max(1) - 1))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::*;

    /// 记下收到的操作的假模拟器，屏幕 401x801。
    #[derive(Default)]
    pub(crate) struct Fake(Mutex<Vec<String>>);

    impl Fake {
        fn push(&self, done: String) -> io::Result<()> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).push(done);
            Ok(())
        }

        pub(crate) fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    impl Device for Fake {
        fn size(&self) -> (u32, u32) {
            (401, 801)
        }

        fn touch(&self, touch: Touch, x: f64, y: f64) -> io::Result<()> {
            self.push(format!("{touch:?} {x:.0},{y:.0}"))
        }

        fn key(&self, key: Key, _: ScreenMods) -> io::Result<()> {
            self.push(format!("{key:?}"))
        }

        fn text(&self, text: &str) -> io::Result<()> {
            self.push(format!("text {text}"))
        }

        fn press(&self, button: SimulatorButton) -> io::Result<()> {
            self.push(format!("press {button:?}"))
        }

        fn refresh(&self) -> io::Result<()> {
            Ok(())
        }

        fn alive(&self) -> bool {
            true
        }
    }

    pub(crate) fn controls() -> (Arc<Fake>, Controls) {
        let fake = Arc::new(Fake::default());
        (fake.clone(), Controls::new(fake))
    }

    fn left(down: bool, x: f64, y: f64) -> ScreenInput {
        ScreenInput::MouseButton { button: MouseButton::Left, down, x, y, mods: ScreenMods::default() }
    }

    /// 没按着时挪指针不碰屏幕，按着时是拖动；右键不算手指。
    #[test]
    fn the_left_button_is_a_finger() {
        let (fake, mut controls) = controls();
        controls.input(&ScreenInput::MouseMove { x: 0.1, y: 0.1 }).unwrap();
        controls.input(&left(true, 0.5, 0.5)).unwrap();
        controls.input(&ScreenInput::MouseMove { x: 0.5, y: 0.25 }).unwrap();
        controls.input(&left(false, 1., 0.)).unwrap();
        let mods = ScreenMods::default();
        controls
            .input(&ScreenInput::MouseButton { button: MouseButton::Right, down: true, x: 0., y: 0., mods })
            .unwrap();
        assert_eq!(fake.take(), ["Down 200,400", "Move 200,200", "Up 400,0"]);
        // 收工时还按着的抬起来，已经抬起的不再抬。
        controls.release().unwrap();
        assert!(fake.take().is_empty());
        controls.input(&left(true, 0.5, 0.5)).unwrap();
        controls.release().unwrap();
        assert_eq!(fake.take(), ["Down 200,400", "Up 200,400"]);
    }

    /// 滚轮从指针那里起一次拖动，先挪过认拖动的门槛再跟着滚，停下后抬起；一上一下正好抵消的不碰屏幕。
    #[test]
    fn the_wheel_drags_from_the_pointer() {
        let (fake, mut controls) = controls();
        controls.input(&ScreenInput::MouseMove { x: 0.5, y: 0.5 }).unwrap();
        controls.input(&ScreenInput::Scroll { dx: 0, dy: 0 }).unwrap();
        assert_eq!(controls.scroll_wait(), None);
        controls.input(&ScreenInput::Scroll { dx: 0, dy: -20 }).unwrap();
        controls.input(&ScreenInput::Scroll { dx: 0, dy: -30 }).unwrap();
        assert!(controls.scroll_wait().is_some());
        controls.end_scroll().unwrap();
        assert_eq!(fake.take(), ["Down 200,400", "Move 200,388", "Move 200,368", "Move 200,338", "Up 200,338"]);
        controls.end_scroll().unwrap();
        assert!(fake.take().is_empty());
    }

    /// 手指快滑到屏幕边上时抬起来，回到指针那里重新起。
    #[test]
    fn a_long_scroll_starts_over_at_the_pointer() {
        let (fake, mut controls) = controls();
        controls.input(&ScreenInput::MouseMove { x: 0.5, y: 0.5 }).unwrap();
        controls.input(&ScreenInput::Scroll { dx: 0, dy: 300 }).unwrap();
        controls.input(&ScreenInput::Scroll { dx: 0, dy: 100 }).unwrap();
        assert_eq!(
            fake.take(),
            [
                "Down 200,400",
                "Move 200,412",
                "Move 200,713",
                "Up 200,713",
                "Down 200,400",
                "Move 200,412",
                "Move 200,512"
            ]
        );
    }

    #[test]
    fn swipes_move_evenly_and_taps_stay_put() {
        let (fake, controls) = controls();
        controls.swipe((10, 100), (10, 20), STEP * 4).unwrap();
        assert_eq!(fake.take(), ["Down 10,100", "Move 10,80", "Move 10,60", "Move 10,40", "Move 10,20", "Up 10,20"]);
        controls.tap((7, 9)).unwrap();
        assert_eq!(fake.take(), ["Down 7,9", "Up 7,9"]);
    }

    #[test]
    fn line_breaks_and_tabs_are_keys() {
        let (fake, controls) = controls();
        controls.text("你好\r\na\tb\n\n").unwrap();
        assert_eq!(fake.take(), ["text 你好", "Enter", "text a", "Tab", "text b", "Enter", "Enter"]);
    }
}
