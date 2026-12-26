//! 指针下的链接：程序用 OSC 8 标的超链接、文字里的网址，以及按 shell 当前目录解析、软换行或程序自己硬换行折开的路径。

mod common;

use std::path::Path;

use common::{at, idle_session};
use runode_terminal::session::{Link, LinkSpan, LinkTarget, Session};
use runode_types::{grid::GridPoint, session::SessionMeta};

/// 指针下能打开的链接：排出候选，再查路径在不在。
fn link_at(session: &Session, at: GridPoint) -> Option<Link> {
    session.links_at(at, None)?.resolve()
}

#[test]
fn an_osc8_hyperlink_covers_the_cells_it_marks() {
    let mut session = idle_session();
    session.feed(b"go \x1b]8;;https://example.com/x\x1b\\here\x1b]8;;\x1b\\ now");
    let link = link_at(&session, at(4.5, 0.5)).unwrap();
    assert_eq!(link.target, LinkTarget::Url("https://example.com/x".into()));
    assert_eq!(link.spans, [LinkSpan { y: 0, x: 3..7 }]);
    assert_eq!(link_at(&session, at(1.5, 0.5)), None);
}

#[test]
fn a_url_in_the_text_is_a_link() {
    let mut session = idle_session();
    session.feed(b"at http://a.io/b.");
    // 网址不用查文件系统，当场就有结果。
    assert!(!session.links_at(at(8.5, 0.5), None).unwrap().checks_paths());
    let link = link_at(&session, at(8.5, 0.5)).unwrap();
    assert_eq!(link.target, LinkTarget::Url("http://a.io/b".into()));
    assert_eq!(link.spans, [LinkSpan { y: 0, x: 3..16 }]);
}

/// 会话 20 列宽，路径从第一行折到第二行；指针点在哪一行都认得出整条，相对路径按 shell 当前目录解析。
#[test]
fn a_wrapped_relative_path_resolves_against_the_cwd() {
    let mut session = idle_session();
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    session.apply_meta(SessionMeta {
        foreground_is_shell: true,
        cwd: Some(crate_dir.into()),
        ..SessionMeta::default()
    });
    session.feed(b"Edited tests/link.rs:12 ok");
    let expected = LinkTarget::Path(crate_dir.join("tests/link.rs"));
    for pointer in [at(10.5, 0.5), at(1.5, 1.5)] {
        let link = link_at(&session, pointer).unwrap();
        assert_eq!(link.target, expected);
        assert_eq!(link.spans, [LinkSpan { y: 0, x: 7..20 }, LinkSpan { y: 1, x: 0..3 }]);
    }
    // 不存在的路径不算链接：候选照样给出，留给调用方去查，查过才知道不算。
    session.feed(b"\r\nsrc/nope.rs");
    let candidates = session.links_at(at(3.5, 2.5), None).unwrap();
    assert!(candidates.checks_paths());
    assert_eq!(candidates.resolve(), None);
}

/// Claude Code 自己折行：第一行写满 20 列后硬换行，第二行缩进两格接着写。点在哪一行都认得出整条路径，
/// 缩进不算在链接里；本来就到行尾为止的路径不会被下一行接长。
#[test]
fn a_path_hard_wrapped_with_an_indent_is_joined() {
    let mut session = idle_session();
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    session.apply_meta(SessionMeta {
        foreground_is_shell: true,
        cwd: Some(crate_dir.into()),
        ..SessionMeta::default()
    });
    session.feed(b"* Read(tests/common/\r\n  mod.rs)");
    let expected = LinkTarget::Path(crate_dir.join("tests/common/mod.rs"));
    for pointer in [at(10.5, 0.5), at(3.5, 1.5)] {
        let link = link_at(&session, pointer).unwrap();
        assert_eq!(link.target, expected);
        assert_eq!(link.spans, [LinkSpan { y: 0, x: 7..20 }, LinkSpan { y: 1, x: 2..8 }]);
    }
    assert_eq!(link_at(&session, at(0.5, 1.5)), None);
    session.feed(b"\x1b[H\x1b[2J   see tests/link.rs\r\n  then");
    let link = link_at(&session, at(10.5, 0.5)).unwrap();
    assert_eq!(link.target, LinkTarget::Path(crate_dir.join("tests/link.rs")));
    assert_eq!(link.spans, [LinkSpan { y: 0, x: 7..20 }]);
}

/// 路径在中文处硬换行，折开的几截照样接成一条：宽字符正好写满最后一列，或者只剩一列、放不下它而空着，
/// 中间也可以隔着整整一行。
#[test]
fn a_path_hard_wrapped_at_a_wide_character_is_joined() {
    let wrapped = [
        ("* ~/Downloads/2.3-对\r\n  比/a.md：", "Downloads/2.3-对比/a.md", vec![(0, 2..20), (1, 2..9)]),
        ("* ~/Downloads/2.3.0\r\n  对比/a.md：", "Downloads/2.3.0对比/a.md", vec![(0, 2..19), (1, 2..11)]),
        (
            "* ~/一二三四五六七八\r\n  一二三四五六七八九\r\n  十/a.md",
            "一二三四五六七八一二三四五六七八九十/a.md",
            vec![(0, 2..20), (1, 2..20), (2, 2..9)],
        ),
    ];
    for (text, path, spans) in wrapped {
        let mut session = idle_session();
        session.feed(text.as_bytes());
        let expected = Path::new("/home/far").join(path);
        let spans: Vec<LinkSpan> = spans.into_iter().map(|(y, x)| LinkSpan { y, x }).collect();
        for span in &spans {
            let pointer = at(f32::from(span.x.start) + 0.5, f32::from(span.y) + 0.5);
            let candidates = session.links_at(pointer, Some(Path::new("/home/far"))).unwrap();
            let link = candidates.resolve_with(|path| path == expected).unwrap();
            assert_eq!(link.spans, spans, "{text}");
        }
    }
}

/// 路径正好写满一行，下一行缩进后是别的字：打开的是这条路径，不是它存在的上级目录。
#[test]
fn a_full_width_path_does_not_fall_back_to_its_parent() {
    let mut session = idle_session();
    session.feed("* ~/文档/abcdefgh.md\r\n  - next".as_bytes());
    let home = Path::new("/home/far");
    let exists = [home.to_path_buf(), home.join("文档"), home.join("文档/abcdefgh.md")];
    for x in [2.5, 5.5, 12.5] {
        let candidates = session.links_at(at(x, 0.5), Some(home)).unwrap();
        let link = candidates.resolve_with(|path| exists.iter().any(|known| known == path)).unwrap();
        assert_eq!(link.target, LinkTarget::Path(home.join("文档/abcdefgh.md")));
        assert_eq!(link.spans, [LinkSpan { y: 0, x: 2..20 }]);
    }
}

/// 网址写满一行，下一行缩进后是中文：中文不算进网址。
#[test]
fn a_full_width_url_is_not_joined_with_wide_characters() {
    let mut session = idle_session();
    session.feed("https://example.org/\r\n  对比/a".as_bytes());
    let link = link_at(&session, at(5.5, 0.5)).unwrap();
    assert_eq!(link.target, LinkTarget::Url("https://example.org/".into()));
    assert_eq!(link.spans, [LinkSpan { y: 0, x: 0..20 }]);
}

/// 网址正好写满 20 列，下一行顶格是别的输出：不接上，网址还是原来那个。
#[test]
fn a_full_width_url_is_not_joined_with_the_next_line() {
    let mut session = idle_session();
    session.feed(b"https://example.org/\r\nnext output");
    let link = link_at(&session, at(5.5, 0.5)).unwrap();
    assert_eq!(link.target, LinkTarget::Url("https://example.org/".into()));
    assert_eq!(link.spans, [LinkSpan { y: 0, x: 0..20 }]);
    assert_eq!(link_at(&session, at(1.5, 1.5)), None);
}

/// 别的机器上的 shell：`~/` 按调用方给的家目录展开，在不在由调用方判断，不查这台机器的文件系统。
#[test]
fn a_home_path_on_another_machine_resolves_with_the_given_check() {
    let mut session = idle_session();
    session.feed(b"see ~/proj/a.rs:3");
    let candidates = session.links_at(at(6.5, 0.5), Some(Path::new("/home/far"))).unwrap();
    let expected = Path::new("/home/far/proj/a.rs");
    assert_eq!(candidates.paths(), [expected]);
    assert_eq!(candidates.clone().resolve_with(|_| false), None);
    let link = candidates.resolve_with(|path| path == expected).unwrap();
    assert_eq!(link.target, LinkTarget::Path(expected.into()));
    assert_eq!(link.spans, [LinkSpan { y: 0, x: 4..17 }]);
}
