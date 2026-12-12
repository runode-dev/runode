use std::sync::atomic::AtomicBool;

use gpui::{Image, RenderImage, point};
use runode_types::color::Rgb;

use super::*;

/// 测试里一个字占几格：ASCII 一格，别的（这里只有汉字）两格，和终端里一样。
pub(super) fn cell_width(ch: char) -> u8 {
    if ch.is_ascii() { 1 } else { 2 }
}

fn doc(text: &str) -> Doc {
    Doc::new(
        runode_preview::parse_markdown(text, &AtomicBool::new(false)).unwrap(),
        Path::new("/repo"),
        cell_width,
        |_| None,
    )
}

/// 各行的套层，只看引用的提示种类和列表项的记号。
fn nests(doc: &Doc) -> Vec<Vec<String>> {
    doc.rows
        .iter()
        .map(|row| {
            row.nest
                .iter()
                .map(|level| match level {
                    Nest::Quote { alert, .. } => format!("quote {alert:?}"),
                    Nest::Item { marker, .. } => format!("item {marker:?}"),
                })
                .collect()
        })
        .collect()
}

#[test]
fn nested_lists_flatten_with_markers_on_first_rows() {
    let doc = doc("- a\n\n  more\n  - b\n- c\n\n1. x\n");
    assert_eq!(
        nests(&doc),
        vec![
            vec!["item Some(Bullet)"],
            vec!["item None"],
            vec!["item None", "item Some(Bullet)"],
            vec!["item Some(Bullet)"],
            vec!["item Some(Number(1))"],
        ]
    );
    // 松散列表里的段落之间、相邻的项之间都空 1em；挨着的另一个列表不算同一个列表。
    assert_eq!(gap(&doc.rows, 0), 0.);
    assert_eq!(gap(&doc.rows, 1), 1.);
    assert_eq!(gap(&doc.rows, 3), 1.);
    assert_eq!(gap(&doc.rows, 4), 1.);
}

#[test]
fn tight_lists_keep_items_close_and_sublists_flush() {
    let doc = doc("intro\n- a\n  - b\n- c\n\n# Title\n\n---\n\nend\n");
    // 段落到列表 1em，子列表紧贴上一级，相邻项 0.25em，标题上面 1.5em，分割线上下 1.5em。
    assert_eq!((1..doc.rows.len()).map(|ix| gap(&doc.rows, ix)).collect::<Vec<_>>(), [1., 0., 0.25, 1.5, 1.5, 1.5]);
}

#[test]
fn list_inside_item_shows_both_markers_on_one_row() {
    let doc = doc("- - [x] deep\n- \n");
    assert_eq!(nests(&doc), vec![vec!["item Some(Bullet)", "item Some(Task(true))"], vec!["item Some(Bullet)"]]);
    // 空的列表项也有一行。
    assert!(matches!(&doc.rows[1].leaf, Leaf::Paragraph(rich) if rich.text.is_empty()));
}

#[test]
fn quotes_keep_their_bar_across_rows_and_alerts_get_a_title() {
    let doc = doc("intro\n\n> a\n>\n> - b\n\n> [!WARNING]\n> careful\n\nafter\n");
    assert_eq!(
        nests(&doc),
        vec![
            vec![],
            vec!["quote None"],
            vec!["quote None", "item Some(Bullet)"],
            vec!["quote Some(Warning)"],
            vec!["quote Some(Warning)"],
            vec![],
        ]
    );
    assert!(!continues(doc.rows.first(), &doc.rows[1], 0), "引用的第一行上面留空");
    assert!(continues(doc.rows.get(1), &doc.rows[2], 0), "引用里的后几行竖线接着画");
    assert!(!continues(doc.rows.get(2), &doc.rows[3], 0), "挨着的另一段引用另画竖线");
    assert!(matches!(&doc.rows[3].leaf, Leaf::AlertTitle(Alert::Warning, title) if !title.is_empty()));
    assert_eq!(gap(&doc.rows, 4), 0.5);
}

#[test]
fn ordered_markers_change_style_by_depth() {
    assert_eq!(marker_text(Marker::Number(3), 1), "3.");
    assert_eq!(marker_text(Marker::Number(4), 2), "iv.");
    assert_eq!(marker_text(Marker::Number(1994), 2), "mcmxciv.");
    assert_eq!(marker_text(Marker::Number(2), 3), "b.");
    assert_eq!(marker_text(Marker::Number(28), 4), "ab.");
    assert_eq!(marker_text(Marker::Task(false), 1), "[ ]");
}

#[test]
fn headings_and_footnotes_become_anchors() {
    let doc = doc("# Intro\n\ntext[^n]\n\n## Intro\n\n[^n]: the note\n");
    assert_eq!(doc.anchor("intro"), Some(0));
    assert_eq!(doc.anchor("intro-1"), Some(2));
    assert_eq!(doc.anchor("Intro"), Some(0), "不分大小写也能对上");
    assert_eq!(doc.anchor("fnref-n"), Some(1));
    // 脚注前面是一条细线，定义在它下面，带编号。
    assert!(matches!(doc.rows[3].leaf, Leaf::Rule) && doc.rows[3].footnote);
    assert_eq!(doc.anchor("fn-n"), Some(4));
    assert_eq!(nests(&doc)[4], ["item Some(Number(1))"]);
    let Leaf::Paragraph(rich) = &doc.rows[4].leaf else { panic!() };
    assert_eq!(rich.text.as_ref(), "the note ↩");
    assert_eq!(doc.link_at((4, 0), 9), Some((0, "#fnref-n")));
}

#[test]
fn rich_text_records_styles_and_merges_links() {
    let doc = doc("a **b** [c `d`](x.md) e");
    let Leaf::Paragraph(rich) = &doc.rows[0].leaf else { panic!() };
    assert_eq!(rich.text.as_ref(), "a b c d e");
    let bold = InlineStyle { bold: true, ..InlineStyle::default() };
    let code = InlineStyle { code: true, ..InlineStyle::default() };
    assert_eq!(rich.runs, vec![(2..3, bold, false), (4..6, InlineStyle::default(), true), (6..7, code, true)]);
    assert_eq!(rich.links, vec![(4..7, "x.md".into())]);
    let colors = Colors::new(&Theme::new(Rgb(0xEE, 0xEE, 0xEE), Rgb(0x11, 0x11, 0x11), runode_types::theme::ANSI));
    let highlights = rich_highlights(rich, colors, None);
    assert_eq!(highlights[0].1.font_weight, Some(FontWeight::SEMIBOLD));
    assert_eq!(highlights[1].1.color, Some(colors.link));
    assert!(highlights[1].1.underline.is_none(), "链接平时没有下划线");
    // 鼠标在链接上时整个链接带下划线。
    let hovered = rich_highlights(rich, colors, Some(0));
    assert!(hovered[1].1.underline.is_some() && hovered[2].1.underline.is_some());
    assert_eq!(doc.link_at((0, 0), 5), Some((0, "x.md")));
    assert_eq!(doc.link_at((0, 0), 1), None);
}

#[test]
fn code_blocks_expand_tabs_and_shift_spans() {
    let doc = doc("```rust\nfn a() {}\n\t// x\n```\n");
    let Leaf::Code { text, spans, source } = &doc.rows[0].leaf else { panic!() };
    assert_eq!(text.as_ref(), "fn a() {}\n    // x");
    assert_eq!(source.as_ref(), "fn a() {}\n\t// x");
    // 第二行的注释在展开后的位置上。
    assert!(spans.iter().any(|span| span.range == (14..18)));
}

#[test]
fn tables_and_images_become_rows() {
    let doc = Doc::new(
        runode_preview::parse_markdown(
            "| a | b |\n|---|--:|\n| 1 | 2 |\n\n![logo](a.png)\n![](https://x/y.png)\n",
            &AtomicBool::new(false),
        )
        .unwrap(),
        Path::new("/repo"),
        cell_width,
        |path| (path == Path::new("/repo/a.png")).then(|| Picture::Svg(Arc::new(RenderImage::new(Vec::new())))),
    );
    let Leaf::Table { aligns, head, rows, .. } = &doc.rows[0].leaf else { panic!() };
    assert_eq!(aligns, &[Align::Left, Align::Right]);
    assert_eq!(head[1].text.as_ref(), "b");
    assert_eq!(rows[0][0].text.as_ref(), "1");
    assert_eq!(doc.rows[0].leaf.texts(), ["a", "b", "1", "2"]);
    let Leaf::Images(images) = &doc.rows[1].leaf else { panic!() };
    assert!(matches!(&images[0], RowImage { alt, picture: Some(_), remote: false, .. } if alt == "logo"));
    // 网络图片不经本地读图，等后台下载；没有替代文字时显示地址。
    assert!(matches!(&images[1], RowImage { alt, picture: None, remote: true, .. } if alt == "https://x/y.png"));
    assert_eq!(doc.remote_urls(), ["https://x/y.png"]);
}

fn bitmap(byte: u8) -> Picture {
    Picture::Bitmap(Arc::new(Image::from_bytes(gpui::ImageFormat::Png, vec![byte])), 1)
}

/// 同一个本地图片文件不管写成什么样的地址只读一次，不同的文件最多读 `MAX_LOCAL_IMAGES` 个。
#[test]
fn local_images_are_read_once_per_file_and_capped() {
    let reads = Cell::new(0);
    let read = |_: &Path| {
        reads.set(reads.get() + 1);
        Some(bitmap(1))
    };
    let parse = |text: &str| runode_preview::parse_markdown(text, &AtomicBool::new(false)).unwrap();
    let doc =
        Doc::new(parse("![a](x.png)\n\n![b](./x.png)\n\n![c](sub/../x.png)\n"), Path::new("/repo"), cell_width, read);
    assert_eq!(reads.get(), 1);
    assert_eq!(doc.pictures().count(), 3);

    reads.set(0);
    let many: String = (0..MAX_LOCAL_IMAGES + 10).map(|ix| format!("![{ix}](img{ix}.png)\n\n")).collect();
    let doc = Doc::new(parse(&many), Path::new("/repo"), cell_width, read);
    assert_eq!(reads.get(), MAX_LOCAL_IMAGES);
    let rows: Vec<bool> = doc.images().map(|image| image.picture.is_some()).collect();
    assert!(rows[..MAX_LOCAL_IMAGES].iter().all(|&shown| shown));
    assert!(rows[MAX_LOCAL_IMAGES..].iter().all(|&shown| !shown), "超出的只显示替代文字");
}

#[test]
fn remote_images_are_deduplicated_and_capped() {
    let mut text = String::from("![](https://x/a.png)\n\n![](https://x/a.png)\n\n");
    text.extend((0..MAX_REMOTE_IMAGES + 10).map(|ix| format!("![](https://x/{ix}.png)\n\n")));
    let urls = doc(&text).remote_urls();
    assert_eq!(urls.len(), MAX_REMOTE_IMAGES);
    assert_eq!(urls[0], "https://x/a.png");
    assert_eq!(urls[1], "https://x/0.png");
}

/// 换上新文档时只放掉新文档不再用到的图：同样字节的位图留着。
#[test]
fn reloads_release_only_pictures_the_new_doc_drops() {
    let parse = |text: &str| runode_preview::parse_markdown(text, &AtomicBool::new(false)).unwrap();
    let pictures = |path: &Path| match path.file_name()?.to_str()? {
        "keep.png" => Some(bitmap(1)),
        "gone.png" => Some(bitmap(2)),
        _ => None,
    };
    let old = Doc::new(parse("![](keep.png)\n\n![](gone.png)\n"), Path::new("/repo"), cell_width, pictures);
    let new = Doc::new(parse("text\n\n![](keep.png)\n"), Path::new("/repo"), cell_width, pictures);
    let unused: Vec<_> = old.unused_pictures(&new).into_iter().map(Picture::key).collect();
    assert!(unused == [bitmap(2).key()], "只放掉 gone.png");
}

/// 换上新文档时下好的网络图片只留新文档还用的。
#[test]
fn reloads_keep_only_remote_pictures_the_new_doc_uses() {
    let mut view = View::new();
    for url in ["https://x/keep.png", "https://x/gone.png"] {
        view.remote.insert(url.to_owned(), Some(bitmap(1)));
    }
    view.replace_doc(None, &doc("![](https://x/keep.png)\n"), 14.);
    assert_eq!(view.remote.keys().collect::<Vec<_>>(), ["https://x/keep.png"]);
}

/// 一篇文档换上的网络图片合起来不超过 `MAX_REMOTE_IMAGE_BYTES`，超出的那张当成下不了。
#[test]
fn remote_pictures_are_capped_per_document() {
    let big = |byte: u8| Picture::Bitmap(Arc::new(Image::from_bytes(gpui::ImageFormat::Png, vec![byte])), 300 << 20);
    let mut view = View::new();
    view.set_remote("https://x/a.png".into(), Some(big(1)));
    view.set_remote("https://x/b.png".into(), Some(big(2)));
    assert!(matches!(view.remote.get("https://x/a.png"), Some(Some(_))));
    assert!(matches!(view.remote.get("https://x/b.png"), Some(None)), "超出的不要");
    // 同一个地址重下换上时不和自己的旧图一起算。
    view.set_remote("https://x/a.png".into(), Some(big(3)));
    assert!(matches!(view.remote.get("https://x/a.png"), Some(Some(_))));
}

/// 撑列宽的格子按终端里占几格挑：汉字算两格，表头也算一行。
#[test]
fn widest_cells_count_wide_characters() {
    let rich = |text: &str| Rich { text: text.to_owned().into(), ..Rich::default() };
    let head = [rich("names"), rich("n")];
    let rows = [vec![rich("abc"), rich("123")], vec![rich("中文"), rich("4")], vec![rich("x")]];
    assert_eq!(widest_cells(2, &head, &rows, cell_width), [0, 1]);
    assert_eq!(widest_cells(2, &[rich("ab"), rich("1")], &rows, cell_width), [2, 1]);
}

/// 行键按内容取：上面多出一块时下面各行的键不变，同样内容的行各有各的键。
#[test]
fn row_keys_follow_content() {
    let keys = |doc: &Doc| doc.rows.iter().map(|row| row.key).collect::<Vec<_>>();
    let body = "# Title\n\nsame\n\n```\ncode\n```\n\n| a |\n|---|\n| b |\n\n---\n\nsame\n";
    let before = keys(&doc(body));
    let after = keys(&doc(&format!("inserted\n\n{body}")));
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after[1..], before[..]);
    // 两段 `same` 各有各的键。
    assert_eq!(before.len(), 6);
    assert_ne!(before[1], before[5]);
    assert_eq!(before.iter().collect::<HashSet<_>>().len(), before.len());
}

/// 链接的键按地址和文字取，同一个链接出现两次时各有各的键。
#[test]
fn link_keys_follow_url_and_text() {
    let paragraph = |text: &str| match &doc(text).rows[0].leaf {
        Leaf::Paragraph(rich) => link_keys(rich),
        _ => panic!("not a paragraph"),
    };
    let keys = paragraph("[a](x) [b](y) [a](x)");
    assert_eq!(keys.len(), 3);
    assert_eq!(keys.iter().collect::<HashSet<_>>().len(), 3);
    assert_eq!(paragraph("[c](z) [a](x) [b](y) [a](x)")[1..], keys[..]);
}

/// 表格只画露出来（连同上下多画的 `OVERDRAW`）的表体行：表头 30 高、表体每行 20 高、1000 行，列表 600 高。
#[test]
fn shown_rows_cover_the_viewport() {
    let shown =
        |item_ix, offset: f32| shown_rows(ListOffset { item_ix, offset_in_item: px(offset) }, 600., 5, 30., 20., 1000);
    // 滚到表格里：上面多画 400，下面露出的 600 再多画 400。
    assert_eq!(shown(5, 1030.), 30..101);
    // 表格从视口里或视口下面开始：从第一行画到视口加多画的那段。
    assert_eq!(shown(3, 0.), 0..49);
    // 表格整个在视口上面：只画底下多画的那段。
    assert_eq!(shown(7, 0.), 980..1000);
    // 刚滚进表格、空表格都不越界。
    assert_eq!(shown(5, 0.), 0..49);
    assert_eq!(shown_rows(ListOffset { item_ix: 5, offset_in_item: px(0.) }, 600., 5, 30., 20., 0), 0..0);
}

/// 双击选好词以后，按着时手动了一下，选中的还是整个词；单击照常拖选。
#[test]
fn double_clicked_words_survive_a_shaky_hand() {
    let mut cx = gpui::TestAppContext::single();
    cx.update(|cx| cx.set_global(Theme::new(Rgb(0, 0, 0), Rgb(255, 255, 255), [Rgb(0, 0, 0); 16])));
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut panel = PreviewPanel::new(cell_width, window.window_handle(), cx);
        panel.set_input(crate::preview_panel::Input { width: 600., ..Default::default() });
        let doc = doc("hello world\n");
        let tabs = panel.tabs_mut();
        tabs.open(Path::new("/repo/a.md"), None, true);
        tabs.tabs[0].markdown_view.replace_doc(None, &doc, 13.);
        tabs.tabs[0].content = Some(Loaded::Text {
            lines: Default::default(),
            truncated: false,
            highlights: None,
            widest: 0,
            wrap: Default::default(),
            markdown: Some(Arc::new(doc)),
        });
        panel
    });
    cx.run_until_parked();
    let selected = |cx: &gpui::VisualTestContext| {
        panel.read_with(cx, |panel, _| panel.markdown_selected_text(panel.preview().unwrap()))
    };
    let at = |cx: &gpui::VisualTestContext, offset| {
        panel.read_with(cx, |panel, _| {
            let texts = panel.preview().unwrap().markdown_view.texts.borrow();
            (0..150 * 600)
                .map(|ix| point(px((ix % 600) as f32), px((ix / 600) as f32)))
                .find(|&point| text::exact_hit(&texts, point) == Some(((0, 0), offset)))
                .unwrap()
        })
    };
    let (word, start) = (at(cx, 8), at(cx, 2));
    let (left, none) = (MouseButton::Left, gpui::Modifiers::default());
    let press =
        |click_count| MouseDownEvent { position: word, modifiers: none, button: left, click_count, first_mouse: false };
    cx.simulate_event(press(2));
    cx.simulate_mouse_move(word + point(px(1.), px(0.)), left, none);
    assert_eq!(selected(cx).as_deref(), Some("world"));
    cx.simulate_mouse_up(word, left, none);
    assert_eq!(selected(cx).as_deref(), Some("world"));
    cx.simulate_event(press(1));
    cx.simulate_mouse_move(start, left, none);
    cx.simulate_mouse_up(start, left, none);
    assert_eq!(selected(cx).as_deref(), Some("llo wo"));
}
