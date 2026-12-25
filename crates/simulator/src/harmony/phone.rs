//! 接上一台开着的鸿蒙模拟器。触摸、按键都是在模拟器里跑一次 `uinput`，每次约 0.1 秒。

use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use runode_types::{input::Key, screen::ScreenMods, simulator::SimulatorButton};

use super::sdk::{self, Display, Sdk};
use crate::{
    OnEvent,
    input::{Device, POINTS_ACROSS, SCROLL_MARGIN, Touch},
    tool::{self, QUICK, shell_quoted},
};

/// 手指挪过短边的这么大比例才算拖动，不到的是点。
const SLOP: f64 = 0.02;
/// 模拟器收到按下以后，过这么久才挪开的是拿起来拖，不是滑动。
const LONG_PRESS: Duration = Duration::from_millis(400);
/// 滑动重做时最多用这么久。
const SWIPE: Duration = Duration::from_millis(600);
/// 滚轮滚一个点（短边的 1/`POINTS_ACROSS`）是 `uinput` 的多少单位：它的 15 是一格，一格滚 40vp。
const WHEEL: f64 = 0.35;
/// `uinput` 的滚轮只有竖的。横着滚攒够这么多点划一次。
const SIDEWAYS: f64 = 40.;
/// 横着划一次用这么久，停一下再抬，内容不会接着滑。
const SIDEWAYS_SWIPE: Duration = Duration::from_millis(150);

/// 接上的一台模拟器，丢掉时断开。
pub(crate) struct Phone {
    sdk: Sdk,
    name: String,
    serial: String,
    /// 本机的 hdc 端口，模拟器开着时一直听着它。
    port: u16,
    display: Arc<Mutex<Display>>,
    press: Mutex<Option<Press>>,
    /// 滚轮横着、竖着还没滚出去的零头：横的是点，竖的是 `uinput` 的单位。
    scrolled: Mutex<(f64, f64)>,
    #[cfg(target_os = "macos")]
    video: Option<super::frames::Video>,
}

/// 按着的手指。
struct Press {
    at: (f64, f64),
    /// 要按下的时候，和模拟器收到了的时候。
    since: (Instant, Instant),
    /// 挪开过，之前按住了多久；还没挪开时为空。
    held: Option<Duration>,
}

impl Phone {
    /// 接上开着的 `name`；给了 `on_event` 时把画面交给它。
    pub(crate) fn open(name: &str, on_event: Option<OnEvent>) -> io::Result<Self> {
        let sdk = super::found()?;
        let serial = sdk.serial(name)?;
        let port = serial.rsplit(':').next().and_then(|port| port.parse().ok());
        let port = port.ok_or_else(|| io::Error::other(format!("{serial} has no port")))?;
        let display = Arc::new(Mutex::new(sdk.display(&serial)?));
        // shortcut: Windows 上不知道模拟器把画面写在哪，看不了，等能在 Windows 上实测时补。
        #[cfg(not(target_os = "macos"))]
        if on_event.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the screen of a HarmonyOS emulator can only be watched on a Mac",
            ));
        }
        #[cfg(target_os = "macos")]
        let video = on_event
            .map(|on_event| super::frames::Video::start(sdk.clone(), &serial, port, display.clone(), on_event))
            .transpose()?;
        Ok(Self {
            sdk,
            name: name.into(),
            serial,
            port,
            display,
            press: Mutex::default(),
            scrolled: Mutex::default(),
            #[cfg(target_os = "macos")]
            video,
        })
    }

    fn uinput(&self, args: &str) -> io::Result<()> {
        let said = self.sdk.shell(&self.serial, &format!("uinput {args}"))?;
        if said.contains("invalid") {
            return Err(io::Error::other(format!("the simulator took no input (uinput {args}): {}", said.trim())));
        }
        Ok(())
    }

    /// 按着 `mods` 按一下 `code`。
    fn tap(&self, mods: &[u32], code: u32) -> io::Result<()> {
        let down = mods.iter().map(|held| format!(" -d {held}"));
        let up = mods.iter().map(|held| format!(" -u {held}"));
        self.uinput(&format!("-K{} -d {code} -u {code}{}", down.collect::<String>(), up.collect::<String>()))
    }
}

/// `uinput` 不能让按着的手指挪动，只能一次做完一整个滑动。所以按下、抬起照发，挪动先记着，抬起时从按下的地方重做一遍。
impl Device for Phone {
    fn size(&self) -> (u32, u32) {
        self.display.lock().unwrap_or_else(PoisonError::into_inner).size()
    }

    fn touch(&self, touch: Touch, x: f64, y: f64) -> io::Result<()> {
        let mut press = self.press.lock().unwrap_or_else(PoisonError::into_inner);
        match touch {
            Touch::Down => {
                let asked = Instant::now();
                self.uinput(&format!("-T -d {x:.0} {y:.0}"))?;
                *press = Some(Press { at: (x, y), since: (asked, Instant::now()), held: None });
                Ok(())
            }
            Touch::Move => {
                let (width, height) = self.size();
                if let Some(Press { at, since, held: held @ None }) = &mut *press
                    && (x - at.0).hypot(y - at.1) > SLOP * f64::from(width.min(height))
                {
                    *held = Some(since.1.elapsed());
                }
                Ok(())
            }
            Touch::Up => {
                let Some(Press { at, since, held }) = press.take() else { return Ok(()) };
                let line = format!("{:.0} {:.0} {x:.0} {y:.0}", at.0, at.1);
                let took = since.0.elapsed();
                match held {
                    None => self.uinput(&format!("-T -u {x:.0} {y:.0}")),
                    // 先按 600 毫秒，再用 700 毫秒拖过去。
                    Some(held) if held >= LONG_PRESS => self.uinput(&format!("-T -g {line} 600 1300")),
                    // 比原来划得快的，停一下再抬，内容不会接着滑。
                    Some(_) if took > SWIPE => self.uinput(&format!("-T -m {line} -k 100 {}", SWIPE.as_millis())),
                    Some(_) => self.uinput(&format!("-T -m {line} {}", took.as_millis().max(1))),
                }
            }
        }
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration: Duration) -> io::Result<()> {
        self.uinput(&format!("-T -m {:.0} {:.0} {:.0} {:.0} {}", from.0, from.1, to.0, to.1, duration.as_millis()))
    }

    fn wheel(&self, (x, y): (f64, f64), dx: f64, dy: f64) -> io::Result<bool> {
        let mut scrolled = self.scrolled.lock().unwrap_or_else(PoisonError::into_inner);
        let (sideways, units) = &mut *scrolled;
        if dx.abs() <= dy.abs() {
            *units -= dy * WHEEL;
            let whole = units.trunc();
            *units -= whole;
            if whole != 0. {
                *sideways = 0.;
                self.uinput(&format!("-M -m {x:.0} {y:.0} -s {whole:.0}"))?;
            }
            return Ok(true);
        }
        *sideways += dx;
        if sideways.abs() >= SIDEWAYS {
            *units = 0.;
            let (width, height) = self.size();
            let size = (f64::from(width), f64::from(height));
            let travel = std::mem::take(sideways) * size.0.min(size.1) / POINTS_ACROSS;
            let (from, to, y) = across((x, y), travel, size);
            self.uinput(&format!("-T -m {from:.0} {y:.0} {to:.0} {y:.0} -k 100 {}", SIDEWAYS_SWIPE.as_millis()))?;
        }
        Ok(true)
    }

    fn key(&self, key: Key, mods: ScreenMods) -> io::Result<()> {
        let Some(code) = key_code(key) else { return Ok(()) };
        let mods = [(mods.ctrl, 2072), (mods.shift, 2047), (mods.alt, 2045), (mods.cmd, 2076)];
        let held: Vec<u32> = mods.into_iter().filter_map(|(held, code)| held.then_some(code)).collect();
        self.tap(&held, code)
    }

    fn text(&self, text: &str) -> io::Result<()> {
        let said = self.sdk.shell(&self.serial, &format!("uitest uiInput text {}", shell_quoted(text)))?;
        if said.contains("No Error") {
            Ok(())
        } else {
            Err(io::Error::other(format!("cannot type into the simulator: {}", said.trim())))
        }
    }

    fn press(&self, button: SimulatorButton) -> io::Result<()> {
        match button {
            SimulatorButton::Home => self.tap(&[], 1),
            SimulatorButton::Back => self.tap(&[], 2),
            SimulatorButton::VolumeUp => self.tap(&[], 16),
            SimulatorButton::VolumeDown => self.tap(&[], 17),
            // 没有对应的键，从底边往上划，停住再抬。
            SimulatorButton::AppSwitcher => {
                let (width, height) = self.size();
                let (x, bottom, middle) = (width / 2, height.saturating_sub(2), height * 3 / 5);
                self.uinput(&format!("-T -m {x} {bottom} {x} {middle} -k 500 300"))
            }
            SimulatorButton::Power => self.tap(&[], 18),
            SimulatorButton::Rotate => {
                let args = ["-instance", &self.name, "-rotation", "left"];
                tool::run(std::process::Command::new(&self.sdk.emulator).args(args), QUICK).map(drop)
            }
        }
    }

    fn refresh(&self) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        if let Some(video) = &self.video {
            video.refresh();
        }
        Ok(())
    }

    fn alive(&self) -> bool {
        !sdk::is_free(self.port)
    }
}

/// 从 `at` 起横着划 `travel` 像素时，起点和终点的横坐标、整段的纵坐标。离屏幕边缘太近时整段挪开，不缩短，免得划成了点一下。
fn across((x, y): (f64, f64), travel: f64, (width, height): (f64, f64)) -> (f64, f64, f64) {
    let (left, right) = (width * SCROLL_MARGIN, width * (1. - SCROLL_MARGIN));
    let travel = travel.clamp(left - right, right - left);
    let from = x.clamp(left - travel.min(0.), right - travel.max(0.));
    (from, from + travel, y.clamp(height * SCROLL_MARGIN, height * (1. - SCROLL_MARGIN)))
}

/// 鸿蒙的 `KeyCode`。
fn key_code(key: Key) -> Option<u32> {
    Some(match key {
        Key::Unidentified => return None,
        Key::ArrowUp => 2012,
        Key::ArrowDown => 2013,
        Key::ArrowLeft => 2014,
        Key::ArrowRight => 2015,
        Key::Comma => 2043,
        Key::Period => 2044,
        Key::Tab => 2049,
        Key::Space => 2050,
        Key::Enter => 2054,
        Key::Backspace => 2055,
        Key::Backquote => 2056,
        Key::Minus => 2057,
        Key::Equal => 2058,
        Key::BracketLeft => 2059,
        Key::BracketRight => 2060,
        Key::Backslash => 2061,
        Key::Semicolon => 2062,
        Key::Quote => 2063,
        Key::Slash => 2064,
        Key::PageUp => 2068,
        Key::PageDown => 2069,
        Key::Escape => 2070,
        Key::Delete => 2071,
        Key::Home => 2081,
        Key::End => 2082,
        Key::Insert => 2083,
        _ => match key.unshifted_char() {
            Some(letter @ 'a'..='z') => 2017 + (letter as u32 - 'a' as u32),
            Some(digit @ '0'..='9') => 2000 + (digit as u32 - '0' as u32),
            _ => 2090 + (key as u32 - Key::F1 as u32),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sideways_swipes_keep_their_length_near_the_edges() {
        let size = (1000., 2000.);
        assert_eq!(across((500., 1000.), 100., size), (500., 600., 1000.));
        assert_eq!(across((990., 1990.), 100., size), (820., 920., 1840.));
        assert_eq!(across((5., 5.), -100., size), (180., 80., 160.));
        assert_eq!(across((500., 1000.), 5000., size), (80., 920., 1000.));
    }

    #[test]
    fn keys_map_to_harmony_key_codes() {
        let codes = [Key::A, Key::Z, Key::Digit0, Key::Digit9, Key::F1, Key::F12, Key::Enter].map(key_code);
        assert_eq!(codes, [2017, 2042, 2000, 2009, 2090, 2101, 2054].map(Some));
        assert_eq!(key_code(Key::Unidentified), None);
    }
}
