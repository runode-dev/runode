//! 界面这份会话画出的帧：同步输出时冻结、主题的默认颜色、跟随单元格的选区和光标颜色、光标闪烁。

mod common;

use common::{REPEAT, at, idle_session, row_text};
use runode_terminal::session::Session;
use runode_types::{
    color::{Rgb, TerminalColor},
    frame::Underline,
    settings::TermSettings,
    theme,
};

#[test]
fn synchronized_output_freezes_the_frame_until_released() {
    let mut session = idle_session();
    session.feed(b"before");
    assert_eq!(row_text(&session.frame(), 0), "before");

    session.feed(b"\x1b[?2026h\r\x1b[2Kafter");
    assert!(session.render_held());
    assert_eq!(row_text(&session.frame(), 0), "before", "held frame must not change");

    session.feed(b"\x1b[?2026l");
    assert!(!session.render_held());
    assert_eq!(row_text(&session.frame(), 0), "after");
}

/// 冻结期间改配置或换主题不能把冻住的那一帧丢成空帧，解冻后照常画新内容。
#[test]
fn config_and_theme_changes_keep_the_held_frame() {
    let mut session = idle_session();
    session.feed(b"before");
    session.feed(b"\x1b[?2026h\r\x1b[2Kafter");
    assert!(session.render_held());
    session.apply_config(&TermSettings::default());
    session.apply_theme(&TermSettings::default());
    {
        let frame = session.frame();
        assert!(frame.cols > 0 && frame.rows > 0);
        assert_eq!(row_text(&frame, 0), "before");
    }

    session.feed(b"\x1b[?2026l");
    assert_eq!(row_text(&session.frame(), 0), "after");
}

/// 只改选区颜色、没有新输出时，下一帧也要用新颜色画选区。
#[test]
fn selection_color_change_redraws_without_new_output() {
    let mut session = idle_session();
    session.feed(b"text");
    session.select_press(at(0.2, 0.5), REPEAT);
    session.select_drag(at(2.8, 0.5), false);
    let _ = session.frame();
    session.apply_config(&TermSettings {
        selection_background: Some(TerminalColor::Rgb(Rgb(4, 5, 6))),
        ..TermSettings::default()
    });
    assert_eq!(session.frame().row(0)[0].bg, Some(Rgb(4, 5, 6)));
}

#[test]
fn underline_styles_reach_the_frame() {
    let mut session = idle_session();
    session.feed(b"\x1b[4ma\x1b[4:2mb\x1b[4:3mc\x1b[4:4md\x1b[4:5me\x1b[4:0mf");
    let frame = session.frame();
    let styles: Vec<_> = frame.row(0)[..6].iter().map(|cell| cell.attrs.underline).collect();
    use Underline::{Curly, Dashed, Dotted, Double, None, Single};
    assert_eq!(styles, [Single, Double, Curly, Dotted, Dashed, None]);
}

/// 下划线单设的颜色按调色板或真彩色解出来，反色和选中时不跟着文字换；SGR 59 清掉后和文字同色。
#[test]
fn underline_colors_reach_the_frame() {
    let mut session = idle_session();
    session.feed(b"\x1b[4;58:5:1ma\x1b[58:2::1:2:3mb\x1b[7mc\x1b[59md\x1b[0me");
    session.select_press(at(0.2, 0.5), REPEAT);
    session.select_drag(at(1.8, 0.5), false);
    let frame = session.frame();
    let colors: Vec<_> = frame.row(0)[..5].iter().map(|cell| cell.underline_color).collect();
    let own = Some(Rgb(1, 2, 3));
    assert_eq!(colors, [Some(theme::ANSI[1]), own, own, None, None]);
}

#[test]
fn default_colors_come_from_the_theme() {
    let mut session = idle_session();
    session.feed(b"\x1b[32mok\x1b[0m");
    let frame = session.frame();
    assert_eq!(frame.background, theme::BACKGROUND);
    assert_eq!(frame.foreground, theme::FOREGROUND);
    assert_eq!(frame.row(0)[0].fg, theme::ANSI[2]);
    assert_eq!(frame.cursor.map(|c| c.color), Some(theme::FOREGROUND));
}

#[test]
fn selection_colors_can_follow_the_cell() {
    let mut session = idle_session();
    session.apply_config(&TermSettings {
        selection_background: Some(TerminalColor::CellForeground),
        selection_foreground: Some(TerminalColor::Rgb(Rgb(1, 2, 3))),
        ..TermSettings::default()
    });
    session.feed(b"\x1b[31mred\x1b[0m");
    session.select_press(at(0.2, 0.5), REPEAT);
    session.select_drag(at(2.8, 0.5), false);
    let cell = session.frame().row(0)[0].clone();
    assert_eq!(cell.bg, Some(theme::ANSI[1]));
    assert_eq!(cell.fg, Rgb(1, 2, 3));
}

#[test]
fn cursor_colors_can_follow_the_cell() {
    let mut session = idle_session();
    session.apply_config(&TermSettings {
        cursor_color: Some(TerminalColor::CellForeground),
        cursor_text: Some(TerminalColor::CellBackground),
        ..TermSettings::default()
    });
    // 光标退回到红色的 X 上。
    session.feed(b"\x1b[31mX\x1b[0m\x1b[D");
    let cursor = session.frame().cursor.unwrap();
    assert_eq!(cursor.color, theme::ANSI[1]);
    assert_eq!(cursor.text, theme::BACKGROUND);

    // 程序用 OSC 12 设的光标色优先于跟随单元格。
    session.feed(b"\x1b]12;#010203\x07");
    let color = session.frame().cursor.unwrap().color;
    assert_eq!(color, Rgb(1, 2, 3));
}

/// 没配置时光标不闪；程序用 DECSCUSR 或 DEC 模式 12 要闪就闪，配置显式开了闪烁时也闪。
#[test]
fn cursor_is_steady_unless_configured_or_requested() {
    let blinking = |session: &mut Session| session.frame().cursor.map(|c| c.blinking);
    let mut session = idle_session();
    session.feed(b"ok");
    assert_eq!(blinking(&mut session), Some(false));
    // DECSCUSR 1：闪烁的块状光标；2：稳定的块状光标。
    session.feed(b"\x1b[1 q");
    assert_eq!(blinking(&mut session), Some(true));
    session.feed(b"\x1b[2 q");
    assert_eq!(blinking(&mut session), Some(false));
    // DECSCUSR 0 回到默认的形状和闪烁；DEC 模式 12 单开、单关闪烁。
    session.feed(b"\x1b[0 q");
    assert_eq!(blinking(&mut session), Some(false));
    session.feed(b"\x1b[?12h");
    assert_eq!(blinking(&mut session), Some(true));
    session.feed(b"\x1b[?12l");
    assert_eq!(blinking(&mut session), Some(false));

    // 光标闪烁是主题的一部分，改的是 VT 的默认值。
    session.apply_theme(&TermSettings { cursor_blink: Some(true), ..TermSettings::default() });
    assert_eq!(blinking(&mut session), Some(true));
    session.feed(b"\x1b[2 q");
    assert_eq!(blinking(&mut session), Some(false));
    session.feed(b"\x1b[0 q");
    assert_eq!(blinking(&mut session), Some(true));
    session.apply_theme(&TermSettings::default());
    assert_eq!(blinking(&mut session), Some(false));
}
