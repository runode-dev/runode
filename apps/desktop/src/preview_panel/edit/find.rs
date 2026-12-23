//! 编辑器的查找栏：查找和替换的输入框、按钮，排在正文上面。找出匹配、标出来、翻到哪一处和替换由 `EditorState` 做；
//! 它自带的查找栏有几个按钮没有名字，不用。

use gpui::{
    App, Context, Div, Entity, Focusable as _, KeyDownEvent, Role, SharedString, Stateful, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::input::{EditorState, Replace, Search};

use super::{Editor, PreviewPanel};
use crate::ui::{
    a11y::Press as _,
    button::{Button, ButtonSize, ButtonVariant, Toggle},
    font_size::{FontSize, scaled},
    icons::{CASE_SENSITIVE_ICON, CHEVRON_LEFT_ICON, CHEVRON_RIGHT_ICON, CLOSE_ICON, REPLACE_ICON, WHOLE_WORD_ICON},
    input::{EndSearch, Input, InputEvent, InputState, SearchNext, SearchPrevious},
    theme::ActiveTheme as _,
    tooltip::tooltip,
};

/// 两行右边放按钮的那一栏的宽度，两个输入框因此一样宽。
const BUTTONS_WIDTH: f32 = 190.;

pub(super) struct Find {
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    /// 替换那一行开着。
    replacing: bool,
    _events: [Subscription; 2],
}

impl Find {
    /// 焦点在两个输入框的哪一个里。
    fn focused(&self, window: &Window, cx: &App) -> bool {
        [&self.query, &self.replacement].iter().any(|field| field.focus_handle(cx).is_focused(window))
    }
}

impl PreviewPanel {
    pub(super) fn find(&mut self, _: &Search, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(false, window, cx);
    }

    pub(super) fn find_and_replace(&mut self, _: &Replace, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(true, window, cx);
    }

    /// 打开当前标签的查找栏，焦点放进查找框、里面的字全选上，正文里选着字时换成找它；已经开着时照样重来一遍，
    /// 替换框里的字留着。焦点已经在查找栏里时，框里的词不换，要替换就开关替换那一行。
    fn open_find(&mut self, replacing: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.preview().and_then(|preview| self.shown_editor(preview)) else {
            return;
        };
        let area = editor.area.clone();
        let find = editor.find.as_ref();
        let inside = find.is_some_and(|find| find.focused(window, cx));
        if inside && replacing {
            return self.toggle_replacing(&area, window, cx);
        }
        let replacing = replacing || inside && find.is_some_and(|find| find.replacing);
        let replacement = find.map(|find| find.replacement.clone());
        let text = area.update(cx, |area, cx| {
            let selected = area.selected_text().to_string();
            // 查找框只有一行，选了几行时接着找上次的。
            let last = inside || selected.is_empty() || selected.contains('\n');
            let text = if last { area.search_session().query.clone() } else { selected };
            area.set_search_query(text.clone(), area.search_session().case_insensitive, cx);
            text
        });
        let query = cx.new(|cx| {
            let label = || rust_i18n::t!("search.placeholder");
            let end = text.len();
            InputState::editing(text, end, cx).with_label(label).with_placeholder(label)
        });
        let replacement = replacement.unwrap_or_else(|| {
            let label = || rust_i18n::t!("preview.replace_with");
            cx.new(|cx| InputState::new(String::new(), cx).with_label(label).with_placeholder(label))
        });
        let events = [&query, &replacement].map(|field| {
            let (area, searches) = (area.clone(), field == &query);
            cx.subscribe_in(field, window, move |this, _, event: &InputEvent, window, cx| {
                area.update(cx, |area, cx| match event {
                    InputEvent::Changed(text) if searches => {
                        area.set_search_query(text.clone(), area.search_session().case_insensitive, cx);
                    }
                    InputEvent::Next => _ = area.next_search_match(cx),
                    InputEvent::Previous => _ = area.previous_search_match(cx),
                    InputEvent::Changed(_) | InputEvent::Dismiss => {}
                });
                if let InputEvent::Dismiss = event {
                    this.close_find(&area, window, cx);
                }
                cx.notify();
            })
        });
        window.focus(&query.focus_handle(cx), cx);
        if let Some(editor) = self.editor_mut(&area) {
            editor.find = Some(Find { query, replacement, replacing, _events: events });
        }
        cx.notify();
    }

    /// 关掉 `area` 的查找栏，焦点还给正文。
    fn close_find(&mut self, area: &Entity<EditorState>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor_mut(area) {
            editor.find = None;
        }
        area.update(cx, |area, cx| area.close_search(cx));
        window.focus(&area.focus_handle(cx), cx);
        cx.notify();
    }

    /// 开或收起替换那一行，焦点放进接着要填的那个框。
    fn toggle_replacing(&mut self, area: &Entity<EditorState>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = self.editor_mut(area).and_then(|editor| editor.find.as_mut()) else {
            return;
        };
        find.replacing = !find.replacing;
        let field = if find.replacing { find.replacement.clone() } else { find.query.clone() };
        window.focus(&field.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn render_find(&self, editor: &Editor, find: &Find, cx: &mut Context<Self>) -> Stateful<Div> {
        let area = &editor.area;
        let session = area.read(cx).search_session();
        let (match_case, whole_word) = (!session.case_insensitive, session.is_whole_word());
        let found = !session.matcher.is_empty();
        let status = session.matcher.label();
        let status_color = if found { cx.theme().foreground } else { cx.theme().muted_foreground };
        let name = |key: &str| SharedString::from(rust_i18n::t!(key).into_owned());
        let toggle = |id: &'static str, icon, key: &str, pressed: bool| {
            Toggle::new(id, icon, name(key))
                .pressed(pressed)
                .icon_size(14.)
                .flex_none()
                .size(px(20.))
                .debug_selector(|| id.into())
                .tooltip(tooltip(name(key), None))
        };
        // 按了要改编辑器里的查找，做完重画这一栏。
        let press = |f: fn(&mut EditorState, &mut Window, &mut Context<EditorState>)| {
            let area = area.clone();
            move |_: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                area.update(cx, |area, cx| f(area, window, cx));
                cx.notify();
            }
        };
        let field = Input::new(&find.query)
            .flex_1()
            .min_w_0()
            .pr(px(4.))
            .child(toggle("find-case", CASE_SENSITIVE_ICON, "files.match_case", match_case).on_press(
                cx,
                press(|area, _, cx| {
                    let session = area.search_session();
                    let (query, insensitive) = (session.query.clone(), !session.case_insensitive);
                    area.set_search_query(query, insensitive, cx);
                }),
            ))
            .child(toggle("find-word", WHOLE_WORD_ICON, "files.whole_word", whole_word).on_press(
                cx,
                press(|area, _, cx| area.set_search_whole_word(!area.search_session().is_whole_word(), cx)),
            ));
        let step = |id: &'static str, icon, key: &str, action: &dyn gpui::Action| {
            Button::new(id, name(key))
                .icon(icon)
                .with_size(ButtonSize::IconSm)
                .debug_selector(|| id.into())
                .disabled(!found)
                .tooltip(tooltip(name(key), Some(action)))
        };
        let previous = step("find-previous", CHEVRON_LEFT_ICON, "menu.find_previous", &SearchPrevious)
            .when(found, |button| button.on_press(cx, press(|area, _, cx| _ = area.previous_search_match(cx))));
        let next = step("find-next", CHEVRON_RIGHT_ICON, "menu.find_next", &SearchNext)
            .when(found, |button| button.on_press(cx, press(|area, _, cx| _ = area.next_search_match(cx))));
        let replacing = toggle("find-replace", REPLACE_ICON, "preview.show_replace", find.replacing).on_press(cx, {
            let area = area.clone();
            move |this, window, cx| this.toggle_replacing(&area, window, cx)
        });
        let close = Button::new("find-close", name("tooltip.close_search"))
            .icon(CLOSE_ICON)
            .with_size(ButtonSize::IconSm)
            .tooltip(tooltip(name("tooltip.close_search"), Some(&EndSearch)))
            .on_press(cx, {
                let area = area.clone();
                move |this, window, cx| this.close_find(&area, window, cx)
            });
        let row = || div().flex().items_center().gap(px(6.));
        let buttons = || row().flex_none().w(scaled(BUTTONS_WIDTH)).gap(px(4.));
        let replace = |id: &'static str, key: &str| {
            Button::new(id, name(key))
                .variant(ButtonVariant::Secondary)
                .with_size(ButtonSize::Sm)
                .debug_selector(|| id.into())
                .disabled(!found)
        };
        let replace_row = find.replacing.then(|| {
            let run = |all: bool| {
                let (area, replacement) = (area.clone(), find.replacement.clone());
                move |_: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    let text = replacement.read(cx).query().to_owned();
                    area.update(cx, |area, cx| {
                        if all {
                            area.replace_all_search_matches(&text, window, cx);
                        } else {
                            area.replace_current_search_match(&text, window, cx);
                        }
                    });
                    cx.notify();
                }
            };
            row().child(Input::new(&find.replacement).flex_1().min_w_0()).child(
                buttons()
                    .child(
                        replace("find-replace-one", "preview.replace")
                            .when(found, |button| button.on_press(cx, run(false))),
                    )
                    .child(
                        replace("find-replace-all", "preview.replace_all")
                            .when(found, |button| button.on_press(cx, run(true))),
                    ),
            )
        });
        let fields = find.replacing.then(|| [find.query.clone(), find.replacement.clone()]);
        div()
            .id("find-bar")
            .key_context("FindBar")
            .role(Role::Search)
            .aria_label(name("search.placeholder"))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            .px(px(8.))
            .py(px(4.))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(FontSize::Body)
            // 在栏里按下鼠标后焦点总在两个输入框的一个里：按下的地方没有自己拿焦点时留在原来的框，原来不在栏里时给查找框。
            .on_any_mouse_down({
                let area = area.clone();
                cx.listener(move |this, _, window, cx| {
                    let find = this.editor_mut(&area).and_then(|editor| editor.find.as_ref());
                    if let Some(query) = find.filter(|find| !find.focused(window, cx)).map(|find| find.query.clone()) {
                        window.focus(&query.focus_handle(cx), cx);
                    }
                    window.prevent_default();
                })
            })
            // Tab 在两个框之间来回换。
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                if event.keystroke.key == "tab"
                    && !(modifiers.control || modifiers.alt || modifiers.platform)
                    && let Some([query, replacement]) = &fields
                {
                    let to = if query.focus_handle(cx).is_focused(window) { replacement } else { query };
                    window.focus(&to.focus_handle(cx), cx);
                    cx.stop_propagation();
                }
            })
            .child(
                row().child(field).child(
                    buttons()
                        .child(replacing)
                        .child(previous)
                        .child(next)
                        .child(
                            div()
                                .id("find-status")
                                .role(Role::Status)
                                .aria_label(status.clone())
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(status_color)
                                .child(status),
                        )
                        .child(close),
                ),
            )
            .children(replace_row)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui::{MouseButton, TestAppContext, VisualTestContext};

    use super::{super::Source, *};
    use crate::ui::theme::Theme;
    use runode_types::color::Rgb;

    /// 开着 `text` 的编辑器，焦点在正文里。
    fn editing(text: &str) -> (Entity<PreviewPanel>, Entity<EditorState>, &'static mut VisualTestContext) {
        let cx = Box::leak(Box::new(TestAppContext::single()));
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(crate::config::AppConfig(Default::default()));
            cx.set_global(Theme::new(Rgb(0, 0, 0), Rgb(255, 255, 255), [Rgb(0, 0, 0); 16]));
        });
        let (panel, cx) = cx.add_window_view(|window, cx| {
            let mut panel = PreviewPanel::new(|_| 1, window.window_handle(), cx);
            panel.set_input(super::super::super::Input { width: 600., font_size: 13., ..Default::default() });
            panel.tabs_mut().open(Path::new("/r/a.txt"), None, true);
            panel
        });
        let area = panel.update_in(cx, |panel, window, cx| {
            let source = Source { text: text.to_owned(), crlf: false, bom: false, stamp: None };
            let area = panel.install_editor(panel.ws, Path::new("/r/a.txt"), source, window, cx).unwrap();
            window.focus(&area.focus_handle(cx), cx);
            area
        });
        cx.run_until_parked();
        (panel, area, cx)
    }

    /// 查找栏里的词、第几处、替换那一行开没开；没开着时是 `None`。
    fn shown(panel: &Entity<PreviewPanel>, cx: &VisualTestContext) -> Option<(String, String, bool)> {
        panel.read_with(cx, |panel, cx| {
            let editor = panel.preview()?.editor.as_ref()?;
            let find = editor.find.as_ref()?;
            let count = editor.area.read(cx).search_session().matcher.label();
            Some((find.query.read(cx).query().to_owned(), count, find.replacing))
        })
    }

    fn bar(query: &str, count: &str, replacing: bool) -> Option<(String, String, bool)> {
        Some((query.into(), count.into(), replacing))
    }

    #[test]
    fn searches_from_the_editor_and_gives_the_focus_back() {
        let (panel, area, cx) = editing("one two\none\nthree one\n");
        cx.dispatch_action(Search);
        cx.simulate_input("one");
        assert_eq!(shown(&panel, cx), bar("one", "1/3", false));
        cx.dispatch_action(SearchNext);
        assert_eq!(shown(&panel, cx), bar("one", "2/3", false));
        cx.dispatch_action(SearchPrevious);
        cx.dispatch_action(SearchPrevious);
        assert_eq!(shown(&panel, cx), bar("one", "3/3", false));
        cx.dispatch_action(EndSearch);
        assert_eq!(shown(&panel, cx), None);
        assert!(cx.update(|window, cx| area.focus_handle(cx).is_focused(window)));
        // 再打开时接着找上次的词，全选着，打字就换掉它。
        cx.dispatch_action(Search);
        assert_eq!(shown(&panel, cx).unwrap().0, "one");
        cx.simulate_input("two");
        assert_eq!(shown(&panel, cx), bar("two", "1/1", false));
    }

    #[test]
    fn the_selection_becomes_the_query_only_from_the_editor() {
        let (panel, area, cx) = editing("one two\none\n");
        area.update(cx, |area, cx| area.set_selected_range(4..7, cx));
        cx.dispatch_action(Search);
        assert_eq!(shown(&panel, cx), bar("two", "1/1", false));
        // 焦点在查找栏里时，再按打开查找、替换的键都不换框里的词。
        cx.simulate_input("one");
        cx.dispatch_action(Replace);
        assert_eq!(shown(&panel, cx), bar("one", "1/2", true));
        cx.dispatch_action(Search);
        assert_eq!(shown(&panel, cx), bar("one", "1/2", true));
        cx.dispatch_action(Replace);
        assert_eq!(shown(&panel, cx), bar("one", "1/2", false));
    }

    /// 用鼠标点 `selector` 那个按钮的正中。
    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let at = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not shown")).center();
        cx.simulate_click(at, gpui::Modifiers::default());
        cx.run_until_parked();
    }

    #[test]
    fn clicking_a_button_keeps_the_focus_in_the_bar() {
        let (panel, area, cx) = editing("one One\nones\n");
        cx.dispatch_action(Search);
        cx.simulate_input("one");
        assert_eq!(shown(&panel, cx), bar("one", "1/3", false));
        click("find-next", cx);
        assert_eq!(shown(&panel, cx), bar("one", "2/3", false));
        cx.dispatch_action(SearchNext);
        assert_eq!(shown(&panel, cx), bar("one", "3/3", false));
        click("find-previous", cx);
        assert_eq!(shown(&panel, cx), bar("one", "2/3", false));
        click("find-case", cx);
        assert_eq!(shown(&panel, cx), bar("one", "1/2", false));
        click("find-word", cx);
        assert_eq!(shown(&panel, cx), bar("one", "1/1", false));
        cx.simulate_input("s");
        assert_eq!(shown(&panel, cx), bar("ones", "1/1", false));
        // 焦点在正文里时按右键，按完就在查找框里。
        cx.update(|window, cx| window.focus(&area.focus_handle(cx), cx));
        let at = cx.debug_bounds("find-next").unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::default());
        cx.dispatch_action(EndSearch);
        assert_eq!(shown(&panel, cx), None);
    }

    #[test]
    fn replaces_one_match_or_all_of_them() {
        let (panel, area, cx) = editing("one one one\n");
        let text = |cx: &VisualTestContext| area.read_with(cx, |area, _| area.text().to_string());
        cx.dispatch_action(Search);
        cx.simulate_input("one");
        click("find-replace", cx);
        cx.simulate_input("1");
        click("find-replace-one", cx);
        assert_eq!((text(cx).as_str(), shown(&panel, cx)), ("1 one one\n", bar("one", "1/2", true)));
        // 焦点还在替换框里，接着打字改的是替换成什么。
        cx.simulate_input("2");
        click("find-replace-all", cx);
        assert_eq!((text(cx).as_str(), shown(&panel, cx)), ("1 12 12\n", bar("one", "0/0", true)));
        assert!(panel.read_with(cx, |panel, _| panel.preview().unwrap().editor.as_ref().unwrap().dirty));
    }

    #[test]
    fn tab_moves_between_the_two_fields() {
        let (panel, _, cx) = editing("one\n");
        cx.dispatch_action(Replace);
        cx.simulate_input("one");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("1");
        cx.simulate_keystrokes("shift-tab");
        cx.simulate_input("n");
        let replacement = panel.read_with(cx, |panel, cx| {
            let find = panel.preview().unwrap().editor.as_ref().unwrap().find.as_ref().unwrap();
            find.replacement.read(cx).query().to_owned()
        });
        assert_eq!((shown(&panel, cx), replacement.as_str()), (bar("onen", "0/0", true), "1"));
    }
}
