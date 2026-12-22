//! 写成文字的组合键：解析、写回去、连按几下，以及写错时的说明。

use runode_types::input::{Key, KeyChord, MAX_KEY_REPEAT, MAX_KEYS, Mods, parse_key_list, parse_keys};

fn chord(s: &str) -> KeyChord {
    s.parse().unwrap_or_else(|err| panic!("{s}: {err}"))
}

#[test]
fn chords_round_trip() {
    for written in [
        "a",
        "z",
        "0",
        "9",
        "-",
        "=",
        "[",
        "]",
        "\\",
        ";",
        "'",
        ",",
        ".",
        "/",
        "`",
        "esc",
        "tab",
        "enter",
        "backspace",
        "delete",
        "insert",
        "space",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "pageup",
        "pagedown",
        "f1",
        "f12",
        "ctrl-c",
        "alt-b",
        "shift-tab",
        "ctrl-alt-shift-x",
        "ctrl--",
        "alt-.",
    ] {
        assert_eq!(chord(written).to_string(), written);
    }
}

#[test]
fn modifiers_and_names_ignore_case_and_order() {
    let ctrl_c = KeyChord { key: Key::C, mods: Mods { ctrl: true, ..Mods::default() } };
    assert_eq!(chord("ctrl-c"), ctrl_c);
    assert_eq!(chord("CTRL-C"), ctrl_c);
    assert_eq!(chord("shift-ctrl-Up"), chord("ctrl-shift-up"));
    assert_eq!(chord("shift-ctrl-up").to_string(), "ctrl-shift-up");
    assert_eq!(chord("escape"), chord("esc"));
    assert_eq!(chord("return").key, Key::Enter);
    assert_eq!(chord("-").key, Key::Minus);
}

#[test]
fn mistakes_are_explained() {
    for bad in ["", "ctrl-", "ctrl-ctrl-c", "?", "ctrl-?", "f13", "hyper-x", "cmd-c", "ab"] {
        let err = bad.parse::<KeyChord>().expect_err(bad);
        assert!(!err.is_empty(), "{bad}");
    }
    assert!("ctrl-ctrl-c".parse::<KeyChord>().unwrap_err().contains("twice"));
    assert!("f13".parse::<KeyChord>().unwrap_err().contains("unknown key"));
}

#[test]
fn a_count_repeats_the_chord() {
    assert_eq!(parse_keys("down*3").unwrap(), vec![chord("down"); 3]);
    assert_eq!(parse_keys("ctrl-c").unwrap(), vec![chord("ctrl-c")]);
    assert_eq!(parse_keys(&format!("up*{MAX_KEY_REPEAT}")).unwrap().len(), MAX_KEY_REPEAT as usize);
    for bad in ["down*0", "down*", "down*x", "down*-1", &format!("up*{}", MAX_KEY_REPEAT + 1), "nope*2", "*3"] {
        assert!(parse_keys(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_key_list_is_capped_in_total() {
    assert_eq!(parse_key_list(&["down*2", "enter"]).unwrap(), [chord("down"), chord("down"), chord("enter")]);
    let full = vec![format!("a*{MAX_KEY_REPEAT}"); MAX_KEYS / MAX_KEY_REPEAT as usize];
    assert_eq!(parse_key_list(&full).unwrap().len(), MAX_KEYS);
    let over = [full, vec!["a".to_owned()]].concat();
    assert!(parse_key_list(&over).is_err());
    assert!(parse_key_list(&["a", "nope"]).is_err());
}

#[test]
fn keys_know_the_characters_they_type() {
    assert_eq!(Key::A.unshifted_char(), Some('a'));
    assert_eq!(Key::A.shifted_char(), Some('A'));
    assert_eq!(Key::Digit1.shifted_char(), Some('!'));
    assert_eq!(Key::Space.unshifted_char(), Some(' '));
    assert_eq!(Key::ArrowUp.unshifted_char(), None);
    assert_eq!(Key::Enter.shifted_char(), None);
}

#[test]
fn characters_map_back_to_the_us_key_that_types_them() {
    for (c, stroke) in [
        ('a', (Key::A, false)),
        ('Z', (Key::Z, true)),
        ('0', (Key::Digit0, false)),
        (')', (Key::Digit0, true)),
        ('`', (Key::Backquote, false)),
        ('~', (Key::Backquote, true)),
        (' ', (Key::Space, false)),
    ] {
        assert_eq!(Key::from_us_char(c), Some(stroke), "{c:?}");
    }
    for c in ['é', '你', '\n', '\t'] {
        assert_eq!(Key::from_us_char(c), None, "{c:?}");
    }
}
