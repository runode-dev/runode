//! `vt` 的测试，以及 `Session::from_snapshot` 的差分测试共用的测试数据。

use std::time::{Duration, Instant};

use super::*;
use libghostty_vt::{kitty::graphics::PlacementIterator, mode::Mode};

/// 比较两份 VT 时读的全部模式。
pub(crate) const MODES: [Mode; 44] = [
    Mode::KAM,
    Mode::INSERT,
    Mode::SRM,
    Mode::LINEFEED,
    Mode::DECCKM,
    Mode::_132_COLUMN,
    Mode::SLOW_SCROLL,
    Mode::REVERSE_COLORS,
    Mode::ORIGIN,
    Mode::WRAPAROUND,
    Mode::AUTOREPEAT,
    Mode::X10_MOUSE,
    Mode::CURSOR_BLINKING,
    Mode::CURSOR_VISIBLE,
    Mode::ENABLE_MODE3,
    Mode::REVERSE_WRAP,
    Mode::ALT_SCREEN_LEGACY,
    Mode::KEYPAD_KEYS,
    Mode::BACKARROW_KEY_MODE,
    Mode::LEFT_RIGHT_MARGIN,
    Mode::NORMAL_MOUSE,
    Mode::BUTTON_MOUSE,
    Mode::ANY_MOUSE,
    Mode::FOCUS_EVENT,
    Mode::UTF8_MOUSE,
    Mode::SGR_MOUSE,
    Mode::ALT_SCROLL,
    Mode::URXVT_MOUSE,
    Mode::SGR_PIXELS_MOUSE,
    Mode::NUMLOCK_KEYPAD,
    Mode::ALT_ESC_PREFIX,
    Mode::ALT_SENDS_ESC,
    Mode::REVERSE_WRAP_EXT,
    Mode::ALT_SCREEN,
    Mode::SAVE_CURSOR,
    Mode::ALT_SCREEN_SAVE,
    Mode::BRACKETED_PASTE,
    Mode::SYNC_OUTPUT,
    Mode::GRAPHEME_CLUSTER,
    Mode::COLOR_SCHEME_REPORT,
    Mode::VISIBILITY_REPORT,
    Mode::IN_BAND_RESIZE,
    Mode::PASTE_EVENTS,
    Mode::new(1048, libghostty_vt::mode::Kind::Dec),
];

/// 测试数据用的伪随机数，固定种子，结果可重现。
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub(crate) fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// `0..n` 里的一个数；`n` 为 0 时为 0。
    pub(crate) fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }

    /// 百分之 `percent` 的机会。
    pub(crate) fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub(crate) fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

pub(crate) fn size(cols: u16, rows: u16) -> GridSize {
    GridSize { cols, rows, cell_width_px: 8, cell_height_px: 16 }
}

/// 把 `data` 切成随机长短（1 到 `max` 字节）的几段依次喂进去，像从 PTY 一次次读到的那样。
pub(crate) fn feed_chunked(terminal: &mut Terminal<'_, '_>, data: &[u8], rng: &mut Rng, max: usize) {
    let mut rest = data;
    while !rest.is_empty() {
        let n = (1 + rng.below(max)).min(rest.len());
        terminal.vt_write(&rest[..n]);
        rest = &rest[n..];
    }
}

/// 像真实程序输出的 `lines` 行：彩色文字、中文、超链接，偶尔有光标移动、清行、标题和 OSC 133
/// 语义标记；有的行比 `cols` 长，会软折行。
pub(crate) fn mixed_output(rng: &mut Rng, lines: usize, cols: usize) -> Vec<u8> {
    const WORDS: [&str; 8] = ["build", "cargo", "error[E0425]:", "warning", "ok", "src/main.rs:12:5", "-->", "|"];
    const WIDE: [&str; 4] = ["中文", "终端会话", "宽字符", "日本語"];
    let mut out = Vec::new();
    for line in 0..lines {
        if rng.chance(3) {
            out.extend_from_slice(format!("\x1b]2;title {line}\x07").as_bytes());
        }
        if rng.chance(3) {
            out.extend_from_slice(b"\x1b]133;A\x07$ \x1b]133;B\x07ls -la\r\n\x1b]133;C\x07");
        }
        let target = cols * (50 + rng.below(80)) / 100;
        let mut width = 0;
        while width < target {
            match rng.below(10) {
                0 => out.extend_from_slice(format!("\x1b[3{}m", rng.below(8)).as_bytes()),
                1 => out.extend_from_slice(format!("\x1b[38;5;{}m", rng.below(256)).as_bytes()),
                2 => out.extend_from_slice(
                    format!("\x1b[1;38;2;{};{};{}m", rng.below(256), rng.below(256), rng.below(256)).as_bytes(),
                ),
                3 => out.extend_from_slice(b"\x1b[0m"),
                4 => {
                    let word = rng.pick(&WIDE);
                    out.extend_from_slice(word.as_bytes());
                    width += word.chars().count() * 2;
                }
                5 if rng.chance(10) => {
                    out.extend_from_slice(
                        format!("\x1b]8;;https://example.com/{line}\x1b\\link\x1b]8;;\x1b\\").as_bytes(),
                    );
                    width += 4;
                }
                _ => {
                    let word = rng.pick(&WORDS);
                    out.extend_from_slice(word.as_bytes());
                    out.push(b' ');
                    width += word.len() + 1;
                }
            }
        }
        if rng.chance(2) {
            out.extend_from_slice(b"\x1b[2A\x1b[3C\x1b[K\x1b[2B");
        }
        if rng.chance(3) {
            out.extend_from_slice(b"\x1b]133;D;0\x07");
        }
        out.extend_from_slice(b"\x1b[0m\r\n");
    }
    out
}

/// 随机字节，偏向转义序列里常见的字节，好让 VT 停在各种序列的各种位置。
pub(crate) fn random_bytes(rng: &mut Rng, len: usize) -> Vec<u8> {
    const COMMON: &[u8] = b"\x1b\x1b\x1b[[]]];;;0123456789?>=<$\" PqmhlHJKrstuABCD\x07\x08\t\n\r\\P_^Xabcxyz";
    (0..len)
        .map(|_| match rng.below(10) {
            0..=5 => *rng.pick(COMMON),
            6 => 0xE4 + rng.below(3) as u8,
            7 => 0x80 + rng.below(0x40) as u8,
            _ => rng.next() as u8,
        })
        .collect()
}

/// 录下来的真实会话：隔离了 HOME 和 SHELL 的 zsh（带 OSC 133 和标题的提示符）里跑 `ls -G`、
/// 用 vim 改文件，再用 less 翻页、搜索，80 列 24 行。
pub(crate) const RECORDED_ZSH_VIM_LESS: &[u8] = include_bytes!("../../testdata/zsh-vim-less.typescript");

#[test]
fn snapshot_round_trips_the_screen() {
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write("\x1b]0;标题\x07\x1b[31mred\x1b[0m 中文\r\nsecond".as_bytes());
    let mut b = decode_snapshot(&encode_snapshot(&a).unwrap()).unwrap();
    assert_eq!(b.title().unwrap(), "标题".as_bytes());
    assert_eq!((b.cols().unwrap(), b.rows().unwrap()), (20, 4));
    assert_eq!((b.cursor_x().unwrap(), b.cursor_y().unwrap()), (6, 1));
    assert_eq!(format_replay(&a, Default::default()).unwrap(), format_replay(&b, Default::default()).unwrap());
    // 解出来的 VT 设好了共同的选项，也接着记录没写完的序列，能再编快照。
    assert_eq!(b.scrollback_max_lines().unwrap(), Some(SCROLLBACK_LINES));
    assert_eq!(b.continuation_max_bytes().unwrap(), CONTINUATION_MAX_BYTES);
    b.vt_write(b"\x1b]2;x");
    assert!(decode_snapshot(&encode_snapshot(&b).unwrap()).is_ok());
}

#[test]
fn an_unfinished_sequence_resumes_after_decoding() {
    // 停在 OSC、CSI、UTF-8 的中间：解出来接着喂剩下的字节，结果和一口气喂完一样。
    for (head, tail) in [
        (&b"\x1b]2;half"[..], &b" title\x07after"[..]),
        (b"abc\x1b[3", b"1mred"),
        (b"\x1b[?104", b"9halt"),
        (b"x\xe4\xb8", b"\xad\xe6\x96\x87"),
        (b"\x1b", b"[2J\x1b[Hcleared"),
    ] {
        let mut whole = new_terminal(size(20, 4)).unwrap();
        whole.vt_write(head);
        whole.vt_write(tail);
        let mut split = new_terminal(size(20, 4)).unwrap();
        split.vt_write(head);
        assert!(!split.is_vt_ground().unwrap());
        let mut resumed = decode_snapshot(&encode_snapshot(&split).unwrap()).unwrap();
        resumed.vt_write(tail);
        assert_eq!(
            format_replay(&resumed, Default::default()).unwrap(),
            format_replay(&whole, Default::default()).unwrap(),
            "{head:?} | {tail:?}"
        );
    }
}

#[test]
fn a_sequence_longer_than_the_limit_waits_until_it_ends() {
    let mut terminal = new_terminal(size(20, 4)).unwrap();
    terminal.vt_write(b"\x1b]6973;");
    terminal.vt_write(&vec![b'a'; CONTINUATION_MAX_BYTES]);
    assert!(matches!(encode_snapshot(&terminal), Err(SnapshotError::Unfinished)));
    // 这条序列一结束就又能编了。
    terminal.vt_write(b"\x07done");
    let decoded = decode_snapshot(&encode_snapshot(&terminal).unwrap()).unwrap();
    assert_eq!(
        format_replay(&decoded, Default::default()).unwrap(),
        format_replay(&terminal, Default::default()).unwrap()
    );
}

/// 字符串序列（SOS、PM、APC）里的 8 位 C1 字节会结束它、开始一条新序列（0x90 DCS、0x9B CSI、
/// 0x9D OSC）。停在新序列中间时照样编得出快照：续接从这个 C1 字节算起，写成等价的 7 位形式
/// （ESC 加上它减 0x40），不带前面已经结束的那条，重喂时不会再做一遍。第一份数据里 ESC 不认
/// 0xC6、跳过它，0x9F 开始 APC，0x9D 结束 APC、开始 OSC。
#[test]
fn a_c1_control_ending_a_string_still_encodes() {
    for (head, continuation, tail) in [
        (&[0x1b, 0xc6, 0x9f, b'[', b'r', 0x9d][..], &b"\x1b]"[..], &b"2;c1 title\x07after"[..]),
        (b"\x1bXab\x90$q", b"\x1bP$q", b"m\x1b\\after"),
        (b"\x1b_Gx\x9b3", b"\x1b[3", b"1mred"),
    ] {
        let mut whole = new_terminal(size(20, 4)).unwrap();
        whole.vt_write(head);
        whole.vt_write(tail);
        let mut split = new_terminal(size(20, 4)).unwrap();
        split.vt_write(head);
        assert_eq!(&*split.continuation_alloc(None).unwrap().unwrap(), continuation, "{head:?}");
        let mut resumed = decode_snapshot(&encode_snapshot(&split).unwrap()).unwrap();
        assert!(!resumed.is_vt_ground().unwrap(), "{head:?}");
        resumed.vt_write(tail);
        assert_eq!(
            format_replay(&resumed, Default::default()).unwrap(),
            format_replay(&whole, Default::default()).unwrap(),
            "{head:?}"
        );
        assert_eq!(resumed.title().unwrap(), whole.title().unwrap(), "{head:?}");
    }
}

/// 不限字节的回滚上限经快照解出来还是不限。
#[test]
fn an_unlimited_scrollback_stays_unlimited() {
    let mut terminal = new_terminal(size(20, 4)).unwrap();
    configure_common(&mut terminal, None).unwrap();
    assert_eq!(terminal.scrollback_max_bytes().unwrap(), None);
    let decoded = decode_snapshot(&encode_snapshot(&terminal).unwrap()).unwrap();
    assert_eq!(decoded.scrollback_max_bytes().unwrap(), None);
}

#[test]
fn without_tracking_only_a_grounded_terminal_encodes() {
    let mut terminal = Terminal::new(20, 4).unwrap();
    configure_common(&mut terminal, Some(DEFAULT_SCROLLBACK_LIMIT)).unwrap();
    terminal.vt_write(b"done");
    assert!(encode_snapshot(&terminal).is_ok());
    terminal.vt_write(b"\x1b[3");
    assert!(matches!(encode_snapshot(&terminal), Err(SnapshotError::Unfinished)));
    // 开始记录时已经停在序列中间，这条序列还是编不出来；它结束后就好了。
    terminal.set_continuation_max_bytes(CONTINUATION_MAX_BYTES).unwrap();
    assert!(matches!(encode_snapshot(&terminal), Err(SnapshotError::Unfinished)));
    terminal.vt_write(b"1m\x1b[3");
    assert!(encode_snapshot(&terminal).is_ok());
}

#[test]
fn damaged_snapshots_are_rejected() {
    let mut terminal = new_terminal(size(20, 4)).unwrap();
    terminal.vt_write(b"hello");
    let mut bytes = encode_snapshot(&terminal).unwrap();
    assert!(matches!(decode_snapshot(b"not a snapshot"), Err(SnapshotError::Vt(_))));
    assert!(matches!(decode_snapshot(&bytes[..bytes.len() - 1]), Err(SnapshotError::Vt(_))));
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x40;
    assert!(matches!(decode_snapshot(&bytes), Err(SnapshotError::Vt(_))));
}

/// 重放后的 VT 按同样的字节往下走。
fn replayed(terminal: &Terminal<'static, '_>) -> Terminal<'static, 'static> {
    let mut replayed = new_terminal(size(terminal.cols().unwrap(), terminal.rows().unwrap())).unwrap();
    replayed.vt_write(&format_replay(terminal, Default::default()).unwrap());
    replayed
}

#[test]
fn replay_keeps_soft_wraps_and_pending_wrap() {
    let mut a = new_terminal(size(10, 4)).unwrap();
    // 第一行软折行到第二行；第三行写满，光标停在行尾等着折行。
    a.vt_write(b"0123456789abc\r\n0123456789");
    assert!(a.is_cursor_pending_wrap().unwrap());
    let mut b = replayed(&a);
    let wrapped = |t: &Terminal<'_, '_>, y| {
        t.grid_ref(Point::Active(point::Coordinate { x: 0, y })).unwrap().row().unwrap().is_wrapped().unwrap()
    };
    assert!(wrapped(&b, 0));
    assert!(!wrapped(&b, 1));
    assert!(b.is_cursor_pending_wrap().unwrap());
    // 两边接着写，折到同一个地方。
    a.vt_write(b"X");
    b.vt_write(b"X");
    assert_eq!(screen_lines(&a, 0, 3).unwrap(), screen_lines(&b, 0, 3).unwrap());
    assert_eq!((b.cursor_x().unwrap(), b.cursor_y().unwrap()), (1, 3));
}

/// 左右边距（DECLRMM、DECSLRM）里写到右边距上、等着折行时，重放出的光标也等着，接着写的字折到
/// 下一行的左边距上，不盖掉右边距那一格。
#[test]
fn replay_keeps_pending_wrap_at_the_right_margin() {
    let mut a = new_terminal(size(10, 4)).unwrap();
    a.vt_write(b"\x1b[?69h\x1b[3;6s\x1b[1;3HABCD");
    assert!(a.is_cursor_pending_wrap().unwrap());
    let mut b = replayed(&a);
    assert!(b.is_cursor_pending_wrap().unwrap());
    a.vt_write(b"X");
    b.vt_write(b"X");
    assert_eq!(screen_lines(&a, 0, 3).unwrap(), screen_lines(&b, 0, 3).unwrap());
    assert_eq!((b.cursor_x().unwrap(), b.cursor_y().unwrap()), (3, 1));
}

#[test]
fn replay_keeps_modes_title_palette_and_keyboard() {
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b]4;1;rgb:12/34/56\x07\x1b]0;hello\x07\x1b]7;file:///tmp/x\x07\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[>5u\x1b[5 q\x1b[3;4r\x1b[1;31mred");
    let b = replayed(&a);
    for mode in [Mode::BRACKETED_PASTE, Mode::BUTTON_MOUSE, Mode::SGR_MOUSE] {
        assert!(b.mode(mode).unwrap(), "{mode:?}");
    }
    assert_eq!(b.title().unwrap(), b"hello");
    assert_eq!(b.pwd().unwrap(), b"file:///tmp/x");
    assert_eq!(b.color_palette().unwrap().0[1], a.color_palette().unwrap().0[1]);
    assert_eq!(b.kitty_keyboard_flags().unwrap(), a.kitty_keyboard_flags().unwrap());
    assert_eq!(format_replay(&b, Default::default()).unwrap(), format_replay(&a, Default::default()).unwrap());
}

/// 程序用 DECSCUSR 设的光标形状和闪烁跟着重放过去；和配置的默认形状一样时不写，重放出的 VT
/// 照旧跟着配置走。
#[test]
fn replay_keeps_the_cursor_shape_the_program_set() {
    let shape =
        |t: &Terminal<'static, '_>| RenderState::new().unwrap().update(t).unwrap().cursor_visual_style().unwrap();
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b[6 q");
    let b = replayed(&a);
    assert_eq!(shape(&b), CursorVisualStyle::Bar);
    assert!(!b.mode(Mode::CURSOR_BLINKING).unwrap());
    let bytes = format_replay(&a, settings::CursorStyle::Bar).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(" q"));
}

/// origin mode 下 CUP 从滚动区域的左上角算起，重放写的光标位置也得照这样算，不然光标会往下偏
/// 滚动区域上边距那么多行。
#[test]
fn replay_keeps_the_cursor_inside_the_region_in_origin_mode() {
    let mut a = new_terminal(size(20, 10)).unwrap();
    a.vt_write(b"\x1b[3;8r\x1b[?6h\x1b[2;5H");
    assert_eq!((a.cursor_x().unwrap(), a.cursor_y().unwrap()), (4, 3));
    let mut b = replayed(&a);
    assert!(b.mode(Mode::ORIGIN).unwrap());
    assert_eq!((b.cursor_x().unwrap(), b.cursor_y().unwrap()), (4, 3));
    // 两边接着按区域内的坐标挪光标、写字，落在同一个地方。
    a.vt_write(b"X\x1b[1;1HY");
    b.vt_write(b"X\x1b[1;1HY");
    assert_eq!(screen_lines(&a, 0, 9).unwrap(), screen_lines(&b, 0, 9).unwrap());
}

/// 屏幕上带 OSC 8 超链接的字一格格都带着链接，不只是光标当前的那个。
#[test]
fn replay_keeps_the_hyperlinks_of_cells() {
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b]8;id=a;https://x\x07link\x1b]8;;\x07 \x1b]8;;https://y\x07two\x1b]8;;\x07");
    let b = replayed(&a);
    let uri = |t: &Terminal<'_, '_>, x: u16| {
        let mut buf = [0u8; 64];
        let len = t.grid_ref(Point::Active(point::Coordinate { x, y: 0 })).unwrap().hyperlink_uri(&mut buf).unwrap();
        buf[..len].to_vec()
    };
    for t in [&a, &b] {
        assert_eq!(uri(t, 0), b"https://x");
        assert_eq!(uri(t, 3), b"https://x");
        assert_eq!(uri(t, 4), b"");
        assert_eq!(uri(t, 5), b"https://y");
    }
}

/// 一个放置的图片号、放置号、位置、格数、源区域、z 值、是否虚拟，和图片的 RGBA 像素。
type Placed = (u32, u32, Option<(i32, i32)>, [u32; 2], [u32; 4], i32, bool, Vec<u8>);

/// 屏幕上的每个放置。
fn images(t: &Terminal<'static, '_>) -> Vec<Placed> {
    let graphics = t.kitty_graphics().unwrap().expect("kitty graphics enabled");
    let mut iterator = PlacementIterator::new().unwrap();
    let mut placements = iterator.update(&graphics).unwrap();
    let mut out = Vec::new();
    while let Some(p) = placements.next() {
        let image = graphics.image(p.image_id().unwrap()).unwrap();
        let pos = p.viewport_pos(&image, t).unwrap().map(|pos| (pos.col, pos.row));
        out.push((
            p.image_id().unwrap(),
            p.placement_id().unwrap(),
            pos,
            [p.columns().unwrap(), p.rows().unwrap()],
            [p.source_x().unwrap(), p.source_y().unwrap(), p.source_width().unwrap(), p.source_height().unwrap()],
            p.z().unwrap(),
            p.is_virtual().unwrap(),
            image_rgba(&image).unwrap().into_owned(),
        ));
    }
    out.sort_by_key(|image| (image.0, image.1));
    out
}

/// 屏幕上的图片照原样放回去：RGB 的像素成了 RGBA，原点模式和光标位置不受放图片影响。
#[test]
fn replay_keeps_images_on_the_screen() {
    let mut a = new_terminal(size(20, 6)).unwrap();
    a.vt_write(b"ab\x1b_Ga=T,f=32,i=1,p=5,s=2,v=2,c=2,r=1,z=-1,q=2;/wAA/wD/AP8AAP///////w==\x1b\\");
    a.vt_write(b"\x1b_Ga=t,f=24,i=2,s=1,v=1,q=2;AAD/\x1b\\\x1b_Ga=p,U=1,i=2,c=3,r=1,q=2\x1b\\");
    a.vt_write(b"\x1b_Ga=p,U=1,i=1,p=7,c=1,r=2,x=1,y=0,w=1,h=2,q=2\x1b\\");
    a.vt_write(b"\x1b[2;5r\x1b[?6h\x1b[2;3H");
    let mut b = replayed(&a);
    assert_eq!(images(&b), images(&a));
    assert_eq!(images(&b).len(), 3);
    assert_eq!(images(&b)[0].2, Some((2, 0)));
    assert_eq!(b.mode(Mode::ORIGIN).unwrap(), a.mode(Mode::ORIGIN).unwrap());
    assert_eq!((b.cursor_x().unwrap(), b.cursor_y().unwrap()), (a.cursor_x().unwrap(), a.cursor_y().unwrap()));
    for t in [&mut a, &mut b] {
        t.vt_write(b"X");
    }
    assert_eq!(screen_lines(&a, 0, 5).unwrap(), screen_lines(&b, 0, 5).unwrap());
}

/// 上半截滚出屏幕的图片只放回露出来的下半截：放在第一行，源图裁掉滚出去的那一截。
#[test]
fn replay_keeps_the_visible_part_of_a_half_scrolled_image() {
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b_Ga=T,f=32,i=1,s=2,v=2,c=2,r=2,q=2;/wAA/wD/AP8AAP///////w==\x1b\\\r\n\r\n\r\n");
    assert_eq!(images(&a)[0].2, Some((0, -1)));
    let b = replayed(&a);
    let graphics = b.kitty_graphics().unwrap().expect("kitty graphics enabled");
    let mut iterator = PlacementIterator::new().unwrap();
    let mut placements = iterator.update(&graphics).unwrap();
    let placement = placements.next().unwrap();
    let image = graphics.image(placement.image_id().unwrap()).unwrap();
    assert_eq!(placement.viewport_pos(&image, &b).unwrap().map(|pos| (pos.col, pos.row)), Some((0, 0)));
    assert_eq!(placement.grid_size(&image, &b).unwrap().rows, 1);
    let source = placement.source_rect(&image).unwrap();
    assert_eq!((source.y, source.height), (1, 1));

    // 没给格数、按像素定大小的图片按像素裁，宽度不变：2×48 像素占三行，滚出去一行剩 32 像素。
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b_Ga=T,f=32,i=1,s=2,v=48,q=2;");
    a.vt_write(base64::encode(&[0; 2 * 48 * 4]).as_bytes());
    a.vt_write(b"\x1b\\\r\n\r\n");
    assert_eq!(images(&a)[0].2, Some((0, -1)));
    let b = replayed(&a);
    let graphics = b.kitty_graphics().unwrap().expect("kitty graphics enabled");
    let mut iterator = PlacementIterator::new().unwrap();
    let mut placements = iterator.update(&graphics).unwrap();
    let placement = placements.next().unwrap();
    let image = graphics.image(placement.image_id().unwrap()).unwrap();
    assert_eq!(placement.viewport_pos(&image, &b).unwrap().map(|pos| (pos.col, pos.row)), Some((0, 0)));
    let source = placement.source_rect(&image).unwrap();
    assert_eq!((source.y, source.width, source.height), (16, 2, 32));
    let shown = placement.pixel_size(&image, &b).unwrap();
    assert_eq!((shown.width, shown.height), (2, 32));
}

/// 像素超过预算的图片不带，放置也不放，免得接收方收到一半的图。
#[test]
fn replay_drops_images_beyond_the_budget() {
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b_Ga=T,f=32,i=1,s=2,v=2,c=2,r=1,q=2;/wAA/wD/AP8AAP///////w==\x1b\\");
    a.vt_write(b"\x1b_Ga=T,f=32,i=2,s=1,v=1,q=2;/wAA/w==\x1b\\");
    let replay = |budget| {
        let mut out = Vec::new();
        replay_images(&a, budget, &mut out).unwrap();
        let mut b = new_terminal(size(20, 4)).unwrap();
        b.vt_write(&out);
        images(&b).into_iter().map(|image| image.0).collect::<Vec<_>>()
    };
    assert_eq!(replay(20), [1, 2]);
    assert_eq!(replay(19).len(), 1);
    assert!(replay(3).is_empty());
    // RGB 的图片按转成 RGBA 以后的大小算。
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b_Ga=T,f=24,i=3,s=2,v=2,q=2;/wAAAP8AAAD/////\x1b\\");
    let replay = |budget| {
        let mut out = Vec::new();
        replay_images(&a, budget, &mut out).unwrap();
        let mut b = new_terminal(size(20, 4)).unwrap();
        b.vt_write(&out);
        images(&b).into_iter().map(|image| image.0).collect::<Vec<_>>()
    };
    assert_eq!(replay(16), [3]);
    assert!(replay(15).is_empty());
}

/// 重放丢掉的东西：快照都带着，快照用不了、只能重放时界面上会看到这些差别。
#[test]
fn replay_loses_what_the_formatter_cannot_express() {
    // 备用屏幕上只重放备用屏幕：主屏幕和回滚历史都没了，退出备用屏幕后是空的。
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"primary\r\n\x1b[?1049halt");
    let mut b = replayed(&a);
    a.vt_write(b"\x1b[?1049l");
    b.vt_write(b"\x1b[?1049l");
    assert_eq!(screen_lines(&a, 0, 0).unwrap(), ["primary"]);
    assert_eq!(screen_lines(&b, 0, 0).unwrap(), [""]);

    // DECSC 存的光标、OSC 10/11/12 改的颜色，以及 Kitty 键盘协议的栈（只带当前的标志）。
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b[2;5H\x1b7\x1b[H\x1b]11;rgb:01/02/03\x07\x1b[>1u\x1b[>3u");
    let mut b = replayed(&a);
    assert!(a.bg_color().unwrap().is_some());
    assert_eq!(b.bg_color().unwrap(), None);
    assert_eq!(b.kitty_keyboard_flags().unwrap(), a.kitty_keyboard_flags().unwrap());
    for t in [&mut a, &mut b] {
        t.vt_write(b"\x1b[<u\x1b8");
    }
    assert_ne!(b.kitty_keyboard_flags().unwrap(), a.kitty_keyboard_flags().unwrap());
    assert_eq!((a.cursor_x().unwrap(), a.cursor_y().unwrap()), (4, 1));
    assert_eq!((b.cursor_x().unwrap(), b.cursor_y().unwrap()), (0, 0));

    // 调色板 256 项全用 OSC 4 写出，在重放出的 VT 里都成了程序改过的颜色：之后换主题，
    // 这些颜色不再跟着变。
    let a = new_terminal(size(20, 4)).unwrap();
    let mut b = replayed(&a);
    let mut theme = b.default_color_palette().unwrap();
    theme.0[2] = libghostty_vt::color::Rgb { r: 1, g: 2, b: 3 };
    b.set_default_color_palette(Some(theme)).unwrap();
    assert_ne!(b.color_palette().unwrap().0[2], theme.0[2]);

    // 整个滚进回滚历史的图片：文字重放进去了，图片没有。
    let mut a = new_terminal(size(20, 4)).unwrap();
    a.vt_write(b"\x1b_Ga=T,f=32,i=1,s=2,v=2,c=2,r=2,q=2;/wAA/wD/AP8AAP///////w==\x1b\\\r\n\r\n\r\n\r\n\r\n");
    assert_eq!(images(&a).len(), 1);
    assert!(images(&replayed(&a)).is_empty());
}

/// 测快照编解码的耗时和大小，以及记录没写完的序列对喂输出速度的影响。在 release 下跑才有意义：
/// `cargo test --release -p runode-terminal vt::tests::snapshot_costs -- --ignored --nocapture`
#[test]
#[ignore = "测量耗时，手动跑"]
#[allow(clippy::print_stderr, reason = "手动跑的测量，结果直接打出来看")]
fn snapshot_costs() {
    let mut rng = Rng::new(7);

    // 回滚历史按默认上限填满时、200 列的快照，分两种输出各测一次：像日志那样只有几种颜色的，
    // 和 `mixed_output` 那样颜色很杂的。200 列时先到的是字节上限，留不到 1 万行。
    let log: Vec<u8> = (0..SCROLLBACK_LINES + 200)
        .flat_map(|i| {
            let level = ["\x1b[32mINFO\x1b[0m", "\x1b[33mWARN\x1b[0m", "\x1b[1;31mERROR\x1b[0m"][i % 3];
            let text = "request served in 12ms 中文 path=/api/v1/items ".repeat(4);
            format!("2026-10-06T12:00:00Z {level} {i:6} {text}\r\n").into_bytes()
        })
        .collect();
    for (name, output) in [("log-like", log), ("mixed", mixed_output(&mut rng, SCROLLBACK_LINES + 200, 200))] {
        let mut terminal = new_terminal(size(200, 50)).unwrap();
        terminal.vt_write(&output);
        let scrollbar = terminal.scrollbar().unwrap();
        let (encode, bytes) = timed(5, || encode_snapshot(&terminal).unwrap());
        let (decode, _) = timed(5, || decode_snapshot(&bytes).unwrap());
        let replay_bytes = format_replay(&terminal, Default::default()).unwrap();
        eprintln!(
            "snapshot {name} 200x50, {} rows in total ({} KiB fed): encode {:.1} ms, decode {:.1} ms, {} KiB; vt replay {} KiB",
            scrollbar.total,
            output.len() / 1024,
            ms(encode),
            ms(decode),
            bytes.len() / 1024,
            replay_bytes.len() / 1024,
        );
    }

    // 喂 100 MiB 混合输出，每次 4 KiB，记录没写完的序列与否。
    let chunk = {
        let mut chunk = mixed_output(&mut rng, 4000, 120);
        chunk.extend(random_bytes(&mut rng, 4096));
        chunk.extend_from_slice(b"\x1b\\\x1b[0m\x1bc");
        chunk
    };
    let rounds = (100 << 20) / chunk.len();
    for tracking in [false, true, false, true, false, true] {
        let mut terminal = new_terminal(size(120, 40)).unwrap();
        if !tracking {
            terminal.set_continuation_max_bytes(0).unwrap();
        }
        assert_eq!(terminal.continuation_max_bytes().unwrap() > 0, tracking);
        let start = Instant::now();
        for _ in 0..rounds {
            for piece in chunk.chunks(4096) {
                terminal.vt_write(piece);
            }
        }
        let elapsed = start.elapsed();
        let mib = (rounds * chunk.len()) as f64 / f64::from(1 << 20);
        eprintln!(
            "feed {mib:.0} MiB, tracking {tracking}: {:.0} ms, {:.0} MiB/s",
            ms(elapsed),
            mib / elapsed.as_secs_f64()
        );
    }
}

/// 回滚历史填满时实际留下多少行、占多少内存、快照多大。各跑一个进程才量得准 RSS：
/// `cargo test --release -p runode-terminal vt::tests::scrollback_capacity_80_cols -- --ignored --exact --nocapture`
#[cfg(unix)]
#[test]
#[ignore = "测量内存，手动跑"]
fn scrollback_capacity_80_cols() {
    scrollback_capacity(80);
}

/// 200 列时回滚历史填满留下多少行、占多少内存、快照多大。
#[cfg(unix)]
#[test]
#[ignore = "测量内存，手动跑"]
fn scrollback_capacity_200_cols() {
    scrollback_capacity(200);
}

#[cfg(unix)]
#[allow(clippy::print_stderr, reason = "手动跑的测量，结果直接打出来看")]
fn scrollback_capacity(cols: u16) {
    let max_rss = || {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: getrusage 只往传进去的结构里写。
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
        // macOS 上 ru_maxrss 的单位是字节。
        unsafe { usage.assume_init() }.ru_maxrss as f64 / f64::from(1 << 20)
    };
    let before = max_rss();
    let mut terminal = new_terminal(size(cols, 50)).unwrap();
    let fill = |terminal: &mut Terminal<'_, '_>, styled: bool| {
        for i in 0..40_000 {
            let line = if styled {
                format!(
                    "\x1b[38;5;{}m2026-10-06T12:00:00Z INFO {i:6}\x1b[0m request served in 12ms path=/api/v1/items\r\n",
                    i % 256
                )
            } else {
                format!("2026-10-06T12:00:00Z INFO {i:6} request served in 12ms path=/api/v1/items\r\n")
            };
            terminal.vt_write(line.as_bytes());
        }
    };
    fill(&mut terminal, false);
    let after = max_rss();
    let resident = terminal.memory_usage().unwrap().primary_resident_bytes as f64 / f64::from(1 << 20);
    let snapshot = encode_snapshot(&terminal).unwrap().len() as f64 / f64::from(1 << 20);
    eprintln!(
        "{cols} cols plain: {} history rows + 50 on screen, resident {resident:.1} MiB, max RSS {before:.1} -> {after:.1} MiB (+{:.1}), snapshot {snapshot:.1} MiB",
        terminal.scrollback_rows().unwrap(),
        after - before,
    );
    let mut styled = new_terminal(size(cols, 50)).unwrap();
    fill(&mut styled, true);
    let resident = styled.memory_usage().unwrap().primary_resident_bytes as f64 / f64::from(1 << 20);
    eprintln!("{cols} cols 256 styles: {} history rows, resident {resident:.1} MiB", styled.scrollback_rows().unwrap());
}

fn timed<T>(runs: u32, mut f: impl FnMut() -> T) -> (Duration, T) {
    let mut result = f();
    let start = Instant::now();
    for _ in 0..runs {
        result = f();
    }
    (start.elapsed() / runs, result)
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.
}

/// 读屏幕底部：默认一屏，末尾的空行去掉；指定行数时连回滚历史一起取。
#[test]
fn screen_tail_reads_the_bottom_of_the_screen() {
    let mut t = new_terminal(GridSize { cols: 10, rows: 3, cell_width_px: 1, cell_height_px: 1 }).unwrap();
    t.vt_write(b"one\r\ntwo\r\nthree\r\nfour");
    assert_eq!(screen_tail(&t, None).unwrap(), "two\nthree\nfour\n");
    assert_eq!(screen_tail(&t, Some(4)).unwrap(), "one\ntwo\nthree\nfour\n");
    assert_eq!(screen_tail(&t, Some(0)).unwrap(), "");
    let mut short = new_terminal(GridSize { cols: 10, rows: 3, cell_width_px: 1, cell_height_px: 1 }).unwrap();
    short.vt_write(b"hi  ");
    assert_eq!(screen_tail(&short, None).unwrap(), "hi\n");
    // 内容只占屏幕上方时，按行数取的是有字的那几行，不是活动区底下的空行。
    assert_eq!(screen_tail(&short, Some(1)).unwrap(), "hi\n");
    let mut top = new_terminal(GridSize { cols: 10, rows: 6, cell_width_px: 1, cell_height_px: 1 }).unwrap();
    top.vt_write(b"a\r\nb\r\nc");
    assert_eq!(screen_tail(&top, Some(2)).unwrap(), "b\nc\n");
    // 末尾的空行多过一屏、把有字的行挤进了回滚历史，也从那一行往上取。
    let mut blank = new_terminal(GridSize { cols: 10, rows: 3, cell_width_px: 1, cell_height_px: 1 }).unwrap();
    blank.vt_write(b"x\r\n\r\nhello");
    blank.vt_write(&b"\r\n".repeat(10));
    assert_eq!(screen_tail(&blank, Some(1)).unwrap(), "hello\n");
    assert_eq!(screen_tail(&blank, Some(3)).unwrap(), "x\n\nhello\n");
    assert_eq!(screen_tail(&blank, None).unwrap(), "");
    let empty = new_terminal(GridSize { cols: 10, rows: 3, cell_width_px: 1, cell_height_px: 1 }).unwrap();
    assert_eq!(screen_tail(&empty, Some(2)).unwrap(), "");
}

/// 读屏时 Kitty 的占位符格（连同记行列的附加符）读成空格，后面的字照常，整行是图的读成空行。
#[test]
fn screen_reads_blank_kitty_placeholders() {
    let mut t = grid(10, 3);
    t.vt_write("a\u{10EEEE}\u{0305}\u{0305}\u{10EEEE}\u{0305}\u{030D}b\u{0301}\r\n".as_bytes());
    t.vt_write("\u{10EEEE}\u{030D}\u{0305}\u{10EEEE}\r\nend".as_bytes());
    assert_eq!(screen_tail(&t, None).unwrap(), "a  b\u{0301}\n\nend\n");
    assert_eq!(blank_kitty_placeholders("x\u{10EEEE}\u{0305}\ny"), "x \ny");
}

fn grid(cols: u16, rows: u16) -> Terminal<'static, 'static> {
    new_terminal(GridSize { cols, rows, cell_width_px: 1, cell_height_px: 1 }).unwrap()
}

/// 终端软折开的行接回一行：折点上的空格留着，硬换行不接，被挤到下一行的宽字符不多出空格。
#[test]
fn screen_tail_joins_soft_wrapped_lines() {
    let mut t = grid(10, 6);
    t.vt_write(b"abcdefghi jkl\r\nxxxxxxxx(esc)\r\nend");
    assert_eq!(screen_tail(&t, None).unwrap(), "abcdefghi jkl\nxxxxxxxx(esc)\nend\n");
    let mut wide = grid(5, 3);
    wide.vt_write("abcd中文".as_bytes());
    assert_eq!(screen_tail(&wide, None).unwrap(), "abcd中文\n");
    // 识别规则看的是屏幕行，不接。
    assert_eq!(detection_text(&t).unwrap().unwrap(), "abcdefghi\njkl\nxxxxxxxx(e\nsc)\nend\n");
}

/// 按行数取到的最上面是软折下来的半截时，往上补到那条逻辑行的开头，最多补一屏高。
#[test]
fn screen_tail_extends_a_cut_line_upwards() {
    let mut t = grid(4, 2);
    t.vt_write(b"0123456789");
    assert_eq!(screen_tail(&t, Some(1)).unwrap(), "0123456789\n");
    let mut long = grid(4, 2);
    long.vt_write(&[b'a'; 20]);
    assert_eq!(screen_tail(&long, Some(1)).unwrap(), "a".repeat(12) + "\n");
    // 一屏的读法也往回滚历史里补。
    let mut tail = grid(5, 2);
    tail.vt_write(b"0123456789\r\nx");
    assert_eq!(screen_tail(&tail, None).unwrap(), "0123456789\nx\n");
}

/// 窄终端把选项末尾的 `(esc)` 折到下一行开头，读屏接回来以后选项文字是完整的。
#[test]
fn a_wrapped_option_reads_whole() {
    let mut t = grid(52, 12);
    t.vt_write(
        " Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. Yes, and don't ask again for rm commands\r\n   \
          3. No, and tell Claude what to do differently (esc)\r\n"
            .as_bytes(),
    );
    let prompt = runode_agent::prompt::parse(&screen_tail(&t, Some(24)).unwrap()).unwrap();
    assert_eq!(prompt.options[2].text, "No, and tell Claude what to do differently");
}

#[test]
fn snapshot_format_reads_the_envelope() {
    assert_eq!(snapshot_format().unwrap(), 1);
}

#[test]
fn base64_decodes_what_it_encodes_with_or_without_padding() {
    let mut rng = Rng::new(7);
    for len in 0..40 {
        let data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let encoded = base64::encode(&data);
        assert_eq!(decode_base64(encoded.as_bytes()).as_deref(), Some(&data[..]));
        let unpadded = encoded.trim_end_matches('=');
        assert_eq!(decode_base64(unpadded.as_bytes()).as_deref(), Some(&data[..]));
    }
    for bad in [&b"A"[..], b"AAAAA", b"AB=", b"A===", b"AB=C", b"AB C", b"AB-_", b"AAA=AAAA"] {
        assert_eq!(decode_base64(bad), None, "{:?}", String::from_utf8_lossy(bad));
    }
}
