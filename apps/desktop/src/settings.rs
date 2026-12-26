//! 设置页：配置文件里的每一项做成开关、选项、输入框或列表，改了就写回 runode 自己的配置文件
//! （`runode_config::ConfigFile`，文件里别的行原样留着），再重载配置让各个窗口跟着变。铺在终端窗口
//! 里（`window::show_settings`），盖住侧栏和终端；点右上的关闭或按 Esc 发 `Close`，回到终端。
//!
//! 显示的是合起来生效的值：Ghostty 的配置、主题和 runode 的配置文件叠在一起之后的结果。runode 的
//! 配置文件里写了的项旁边有恢复按钮，点了删掉那几行，回到 Ghostty、主题或内置的值。输入框停手
//! 一会儿、按回车或者失去焦点时写回，写之前按读配置时的规矩检查，不对就不写、在那一项下面说原因。
//!
//! 哪一页有哪些项在 `pages`，开关、选项这些控件在 `controls`，从长列表里挑一项的浮层在 `picker`，
//! 快捷键那一页在 `keybinds`，远程访问那一页的配对手机在 `pairing`、测试推送在 `test_push`，外观页的配色在 `theme`，
//! 容器页的自带引擎在 `engine`，远程主机页的 SSH 主机列表在 `ssh_hosts`、配对的电脑在 `paired_machines`。

mod autostart;
mod controls;
mod dictation;
mod engine;
mod firewall;
mod host_rows;
mod keybinds;
mod pages;
mod paired_machines;
mod pairing;
mod picker;
mod ssh_hosts;
mod test_push;
mod theme;

use crate::ui::theme::ActiveTheme as _;
use crate::ui::theme::Theme;
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, Render,
    Role, ScrollHandle, SharedString, Subscription, Task, Window, div, point, prelude::*, px, svg,
};
use runode_config::{Config, ConfigFile};

use crate::{
    config::AppConfig,
    i18n::tr,
    own_engine::EngineWatch,
    ui::icons::{CODE_ICON, SEARCH_ICON},
    ui::{
        a11y::{Hide, Press, heading},
        dialog::is_dismiss_key,
        font_size::{FontSize, scaled},
        input::{Input, InputEvent, InputState},
        page::close_button,
    },
};
use pages::{Group, Page};
use picker::Picker;
pub(crate) use picker::ThemeSlot;
pub(crate) use theme::{Look, PLAIN_DARK, PLAIN_LIGHT, ThemeChoice, preview};

/// 左边页面列表的宽度，按基准字号的点数。
const NAV_WIDTH: f32 = 220.;
/// 输入框停手这么久之后写回。
const COMMIT_DELAY: Duration = Duration::from_millis(700);

/// 问还有工作区、终端用着哪些远端主机。
type HostsInUse = Rc<dyn Fn(&App) -> HashSet<crate::host_client::hosts::HostId>>;

/// 点了关闭、按了 Esc 或关分屏的键：窗口收起设置页。
pub struct Close;

// 关分屏的键在设置页里收起设置页。
gpui::actions!(runode, [CloseSettings]);

/// 输入框里的文字改的是什么。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Commit {
    /// 只有一个值的键；空着就删掉，回到默认。
    Value(&'static str),
    /// 可以写多行的键里的第几行；空着就删掉这一行。
    Item(&'static str, usize),
    /// 调色板里的一个序号。
    Palette(u8),
}

struct Field {
    input: Entity<InputState>,
    commit: Commit,
    /// 停手一会儿再写回的计时。
    pending: Option<Task<()>>,
    /// 框里的字对应的生效的值，它变了框里跟着换；`unsaved` 时是开始打字时的那个。
    saved: String,
    /// 有还没写进去的字，框里的字留着，不跟着生效的值换。
    unsaved: bool,
    _subscriptions: [Subscription; 2],
}

pub struct SettingsView {
    focus_handle: FocusHandle,
    page: Page,
    config: Arc<Config>,
    /// runode 自己的配置文件，写回时在它上面改。
    file: ConfigFile,
    /// 各个输入框，按 `field_id`；换页时清空。
    fields: HashMap<String, Field>,
    /// 写回失败的原因，按输入框或键名。
    errors: HashMap<String, String>,
    picker: Option<Picker>,
    keybinds: keybinds::State,
    /// 读过的主题的颜色，按主题名；找不到的主题记为 `None`，不再去找。
    theme_looks: HashMap<String, Option<theme::Look>>,
    scroll: ScrollHandle,
    test_push: test_push::State,
    /// 正在后台装上或去掉的自启，按 `Kind::name`。
    autostart_jobs: HashMap<&'static str, Task<()>>,
    /// 各自启装没装，按 `Kind::name`，在后台查（`refresh_autostart`）；还没查到的不在里面。
    autostart: HashMap<&'static str, bool>,
    firewall: firewall::State,
    _observe: Subscription,
    /// 语音输入的模型下载有了进度。
    _downloads: Subscription,
    /// 还有工作区、终端用着的远端主机，由开设置页的窗口给。
    hosts_in_use: HostsInUse,
    /// 远端主机的连接状态变了。
    _hosts: Subscription,
    /// 正在改显示名的配对的电脑。
    renaming_machine: Option<paired_machines::Renaming>,
    /// 「不提醒的 agent」的筛选框，第一次画那一组时建。
    agent_filter: Option<(Entity<InputState>, Subscription)>,
    /// 「不提醒的 agent」没选上的全列出来，不只列前几个。
    agents_expanded: bool,
    /// 看着这台电脑上自带的引擎，画到那一页时才建。
    engine: Option<(Entity<EngineWatch>, Subscription)>,
    /// 左边的搜索框；有字时页面换成各页对得上的项（`render_search`）。
    search: Entity<InputState>,
    _search: Subscription,
}

impl EventEmitter<Close> for SettingsView {}

impl SettingsView {
    pub fn new(
        hosts_in_use: impl Fn(&App) -> HashSet<crate::host_client::hosts::HostId> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe_global::<AppConfig>(Self::config_changed);
        let search = cx.new(|cx| {
            InputState::new(String::new(), cx)
                .with_label(|| rust_i18n::t!("settings.search"))
                .with_placeholder(|| rust_i18n::t!("settings.search_placeholder"))
        });
        // Esc 清掉搜索，焦点还给页面，再按一次才收起设置页。
        let search_events = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Changed(_) => cx.notify(),
            InputEvent::Dismiss => {
                this.clear_search(cx);
                window.focus(&this.focus_handle, cx);
            }
            InputEvent::Next | InputEvent::Previous => {}
        });
        let focus_handle = cx.focus_handle();
        // 从别的窗口点回设置页别处时，焦点移走和窗口激活落在同一帧里，GPUI 只报页面得到焦点，不报输入框失去焦点。
        cx.on_focus_in(&focus_handle, window, |this, window, cx| this.commit_except(window.focused(cx), cx)).detach();
        let mut view = Self {
            focus_handle,
            page: Page::General,
            config: cx.global::<AppConfig>().0.clone(),
            file: read_file(),
            fields: HashMap::new(),
            errors: HashMap::new(),
            picker: None,
            keybinds: keybinds::State::default(),
            theme_looks: HashMap::new(),
            scroll: ScrollHandle::new(),
            test_push: test_push::State::default(),
            autostart_jobs: HashMap::new(),
            autostart: HashMap::new(),
            firewall: firewall::State::default(),
            _observe: observe,
            _downloads: cx.observe_global::<crate::dictation::Downloads>(|_, cx| cx.notify()),
            hosts_in_use: Rc::new(hosts_in_use),
            _hosts: cx.observe_global::<crate::remote_hosts::HostsChanged>(|_, cx| cx.notify()),
            renaming_machine: None,
            agent_filter: None,
            agents_expanded: false,
            engine: None,
            search,
            _search: search_events,
        };
        view.refresh_autostart(cx);
        view.refresh_firewall(cx);
        view
    }

    /// 配置重载了：换上新值，值变了的输入框跟着换。
    fn config_changed(&mut self, cx: &mut Context<Self>) {
        let (on, port) = (self.config.remote_access, self.config.remote_access_port);
        self.config = cx.global::<AppConfig>().0.clone();
        if (self.config.remote_access, self.config.remote_access_port) != (on, port) {
            self.refresh_firewall(cx);
        }
        self.file = read_file();
        let changed: Vec<String> = self
            .fields
            .iter()
            .filter(|(_, field)| !field.unsaved && field.saved != self.field_text(&field.commit, cx))
            .map(|(id, _)| id.clone())
            .collect();
        for id in changed {
            self.revert(&id, cx);
        }
        cx.notify();
    }

    /// 换到远程主机页的主机列表。
    pub fn show_ssh_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_page(Page::Ssh, window, cx);
    }

    /// 换到自带的引擎那一页。
    pub fn show_engine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_page(Page::Containers, window, cx);
    }

    fn select_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }
        self.commit_all(cx);
        self.page = page;
        self.fields.clear();
        self.errors.clear();
        self.engine = None;
        self.drop_picker(cx);
        self.keybinds.stop_recording();
        self.scroll.set_offset(point(px(0.), px(0.)));
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_query(String::new(), cx));
        cx.notify();
    }

    /// 输入框里该显示的文字：当前生效的值，刚写回的也算。
    fn field_text(&self, commit: &Commit, cx: &App) -> String {
        // 刚写回时 `self.config` 还没换上新的。
        let config = &cx.global::<AppConfig>().0;
        match commit {
            Commit::Value(key) => config.values(key).into_iter().next().unwrap_or_default(),
            Commit::Item(key, ix) => self.list_values(key).get(*ix).cloned().unwrap_or_default(),
            Commit::Palette(ix) => {
                config.palette.iter().rfind(|(i, _)| i == ix).map(|(_, c)| runode_config::hex(*c)).unwrap_or_default()
            }
        }
    }

    /// 可以写多行的键当前的各行：生效的值；`config-file` 读进来不留原文，看配置文件本身。
    fn list_values(&self, key: &str) -> Vec<String> {
        match key {
            "config-file" => self.file.values(key),
            _ => self.config.values(key),
        }
    }

    /// `id` 这个输入框，没有就建一个，显示 `commit` 对应的值，空着时的提示也按 `commit` 取。
    fn field(&mut self, id: &str, commit: Commit, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(field) = self.fields.get(id) {
            return field.input.clone();
        }
        let text = self.field_text(&commit, cx);
        let saved = text.clone();
        let input = cx.new(|cx| {
            let input = InputState::editing(text, 0, cx);
            let input = if pages::is_secret(id) { input.with_masked() } else { input };
            match commit {
                Commit::Value(key) => {
                    let placeholder = pages::key_placeholder(key);
                    input.with_label(move || pages::key_title(key)).with_placeholder(move || {
                        placeholder.clone().unwrap_or_else(|| rust_i18n::t!("settings.default").into())
                    })
                }
                Commit::Item(key, _) => input
                    .with_label(move || pages::key_title(key))
                    .with_placeholder(|| rust_i18n::t!("settings.config_file_placeholder")),
                Commit::Palette(ix) => input.with_label(move || format!("{} {ix}", pages::key_title("palette"))),
            }
        });
        let key = id.to_owned();
        let changed = cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Changed(_) => this.schedule_commit(&key, cx),
            InputEvent::Next | InputEvent::Previous => this.commit(&key, cx),
            InputEvent::Dismiss => {
                this.revert(&key, cx);
                window.focus(&this.focus_handle, cx);
            }
        });
        let (key, handle) = (id.to_owned(), input.focus_handle(cx));
        let blurred = cx.on_focus_out(&input.focus_handle(cx), window, move |this, _, window, cx| {
            // 切到别的窗口时光标还停在框里，不算离开：清空的一行等回来接着填。
            if window.is_window_active() || !handle.is_focused(window) {
                this.commit(&key, cx);
            }
        });
        self.fields.insert(
            id.to_owned(),
            Field {
                input: input.clone(),
                commit,
                pending: None,
                saved,
                unsaved: false,
                _subscriptions: [changed, blurred],
            },
        );
        input
    }

    fn schedule_commit(&mut self, id: &str, cx: &mut Context<Self>) {
        let key = id.to_owned();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COMMIT_DELAY).await;
            this.update(cx, |this, cx| this.commit_field(&key, false, cx)).ok();
        });
        if let Some(field) = self.fields.get_mut(id) {
            field.pending = Some(task);
            field.unsaved = true;
        }
    }

    /// 换页、收起前把还没写进去的输入框写回。
    pub fn commit_all(&mut self, cx: &mut Context<Self>) {
        self.commit_except(None, cx);
    }

    /// 框里的字没写进去或没生效的输入框都 `commit`，光标在 `focused` 里的那个除外。
    fn commit_except(&mut self, focused: Option<FocusHandle>, cx: &mut Context<Self>) {
        let left: Vec<String> = self
            .fields
            .iter()
            .filter(|(_, field)| field.unsaved || field.input.read(cx).query() != field.saved)
            .filter(|(_, field)| focused != Some(field.input.focus_handle(cx)))
            .map(|(id, _)| id.clone())
            .collect();
        for id in left {
            self.commit(&id, cx);
        }
    }

    /// 把输入框 `id` 里还没写进去的字写回配置文件，框里换成生效的值。
    fn commit(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.fields.get(id).is_some_and(|field| field.unsaved) {
            self.commit_field(id, true, cx);
        } else {
            self.revert(id, cx);
        }
    }

    /// 把输入框 `id` 里的字写回配置文件；和生效的值一样时不写。
    ///
    /// `settled` 为假时是打字停了一会儿，框里的字不动，`clamp_field` 和 `edit_row` 说先不写的等按回车、离开输入框或
    /// 换页时再写，框里那时才换成生效的值。
    fn commit_field(&mut self, id: &str, settled: bool, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get_mut(id) else {
            return;
        };
        field.pending = None;
        let (commit, saved) = (field.commit, field.saved.clone());
        let Some(text) = clamp_field(&commit, field.input.read(cx).query().trim(), settled) else {
            return;
        };
        let written = match commit {
            Commit::Item(key, ix) => {
                let values = self.list_values(key);
                match edit_row(&values, ix, &saved, &text, settled) {
                    None => return,
                    Some(edited) if edited == values => Ok(()),
                    Some(edited) => self.write(key, edited, cx),
                }
            }
            _ if text == self.field_text(&commit, cx) => Ok(()),
            Commit::Value(key) => self.write(key, self.single(key, text), cx),
            Commit::Palette(ix) => {
                let mut values = self.file.values("palette");
                values.retain(|value| palette_index(value) != Some(ix));
                if !text.is_empty() {
                    values.push(format!("{ix}={text}"));
                }
                self.write("palette", values, cx)
            }
        };
        match written {
            Err(err) => drop(self.errors.insert(id.to_owned(), err)),
            Ok(()) if settled => self.revert(id, cx),
            Ok(()) => {
                self.errors.remove(id);
                let saved = self.field_text(&commit, cx);
                if let Some(field) = self.fields.get_mut(id) {
                    field.saved = saved;
                    field.unsaved = false;
                }
            }
        }
        cx.notify();
    }

    /// 输入框 `id` 换成生效的值，里面还没写进去的字和报的错都丢掉。
    fn revert(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(commit) = self.fields.get(id).map(|field| field.commit) else {
            return;
        };
        let text = self.field_text(&commit, cx);
        if let Some(field) = self.fields.get_mut(id) {
            field.pending = None;
            field.saved.clone_from(&text);
            field.unsaved = false;
            field.input.update(cx, |input, cx| {
                if input.query() != text {
                    input.set_query(text, cx);
                }
            });
        }
        self.errors.remove(id);
        cx.notify();
    }

    /// 把 `key` 在 runode 配置文件里的值换成 `values` 并重载配置；`values` 为空就是删掉，回到
    /// Ghostty、主题或内置的值。新写的值先按读配置的规矩检查，文件里本来就有的不再查（手写错了的
    /// 那几行留着，读配置时照样跳过）。
    fn write(&mut self, key: &str, values: Vec<String>, cx: &mut Context<Self>) -> Result<(), String> {
        let old = self.file.values(key);
        for value in values.iter().filter(|value| !old.contains(value)) {
            runode_config::check_value(key, value)
                .map_err(|err| rust_i18n::t!("settings.invalid", err = config_error(&err)).into_owned())?;
        }
        self.write_unchecked(key, &values, cx)
    }

    /// 单值的项要写回的各行。值正是删掉这一项后会回到的值（Ghostty 的配置、主题或内置的值）时删掉这一项，
    /// 恢复按钮跟着消失。
    fn single(&self, key: &str, value: String) -> Vec<String> {
        if value.is_empty() || Config::load_without(self.config.dark, key).same_value(key, &value) {
            Vec::new()
        } else {
            vec![value]
        }
    }

    fn write_unchecked(&mut self, key: &str, values: &[String], cx: &mut Context<Self>) -> Result<(), String> {
        let path = runode_config::config_path().ok_or_else(|| rust_i18n::t!("settings.no_home").into_owned())?;
        self.file = crate::config::write_values(&path, key, values, cx)
            .map_err(|err| rust_i18n::t!("settings.write_failed", err = err.to_string()).into_owned())?;
        self.errors.remove(key);
        Ok(())
    }

    /// 写回，失败时把原因记在 `key` 这一项下面。
    fn write_or_report(&mut self, key: &str, values: Vec<String>, cx: &mut Context<Self>) {
        match self.write(key, values, cx) {
            Ok(()) => self.discard(key, cx),
            Err(err) => drop(self.errors.insert(key.to_owned(), err)),
        }
        cx.notify();
    }

    /// `key` 的各个输入框都换成生效的值，还没写进去的字和报的错都丢掉。
    fn discard(&mut self, key: &str, cx: &mut Context<Self>) {
        let own = |field: &Field| match field.commit {
            Commit::Value(own) | Commit::Item(own, _) => own == key,
            Commit::Palette(_) => key == "palette",
        };
        let ids: Vec<String> = self.fields.iter().filter(|(_, field)| own(field)).map(|(id, _)| id.clone()).collect();
        for id in ids {
            self.revert(&id, cx);
        }
    }

    /// 左边的页面列表：顶上是搜索框，下面按组列出各页，最下面是打开配置文件。
    fn render_nav(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let item = |id: SharedString, icon: &'static str, label: String, selected: bool| {
            let color = if selected { theme.foreground } else { theme.subtle_foreground };
            div()
                .id(id)
                .aria_label(label.clone())
                .flex_none()
                .h(scaled(30.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(7.))
                .text_size(FontSize::Medium)
                .text_color(color)
                .map(|item| {
                    if selected {
                        item.bg(theme.tab_active).font_weight(gpui::FontWeight::SEMIBOLD)
                    } else {
                        item.hover(|item| item.bg(theme.accent).text_color(theme.foreground))
                    }
                })
                .child(svg().flex_none().path(icon).size(px(15.)).text_color(color))
                .child(div().min_w_0().truncate().child(label))
        };
        let groups: Vec<_> = Group::ALL
            .into_iter()
            .map(|group| {
                let title = group.title();
                let id = SharedString::from(format!("settings-group-{}", group.id()));
                let heading = heading(id, 2, title.clone())
                    .pt(px(14.))
                    .pb(px(6.))
                    .pl(px(10.))
                    .text_size(FontSize::Body)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground);
                let pages = div()
                    .id(SharedString::from(format!("settings-pages-{}", group.id())))
                    .role(Role::TabList)
                    .aria_label(title)
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .children(group.pages().map(|page| {
                        item(page.id().into(), page.icon(), page.title(), page == self.page)
                            .role(Role::Tab)
                            .aria_selected(page == self.page)
                            .on_press(cx, move |this, window, cx| this.select_page(page, window, cx))
                    }));
                div().flex().flex_col().child(heading).child(pages)
            })
            .collect();
        let open_config = item("settings-open-config".into(), CODE_ICON, tr("menu.open_config"), false)
            .role(Role::Button)
            .on_press(cx, |_, _, cx| crate::config::open(cx));
        div()
            .flex_none()
            .w(scaled(NAV_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.mix(0.035))
            .border_r_1()
            .border_color(theme.control_border)
            .id("settings-nav")
            .child(titlebar_strip())
            .child(
                div().flex_none().px(px(10.)).pb(px(4.)).flex().child(
                    Input::new(&self.search)
                        .prefix(svg().flex_none().path(SEARCH_ICON).size(px(13.)).text_color(theme.muted_foreground))
                        .flex_1()
                        .min_w_0()
                        .h(scaled(30.))
                        .px(px(10.))
                        .gap(px(8.))
                        .rounded(px(8.))
                        .bg(theme.field)
                        .text_size(FontSize::Medium),
                ),
            )
            // 界面字号调大、窗口又矮时一列放不下，自己滚。
            .child(
                div()
                    .id("settings-nav-items")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .px(px(10.))
                    .pb(px(10.))
                    .children(groups),
            )
            .child(div().flex_none().px(px(10.)).pt(px(6.)).pb(px(14.)).flex().flex_col().child(open_config))
    }

    /// Esc：焦点在页面本身（不在输入框、挑选浮层里，也没在录快捷键）时收起。
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if is_dismiss_key(&event.keystroke) && self.focus_handle.is_focused(window) && self.picker.is_none() {
            cx.stop_propagation();
            cx.emit(Close);
        }
    }
}

/// 顶上那一条：放红绿灯，按住拖动窗口，双击缩放。
fn titlebar_strip() -> gpui::Div {
    div()
        .flex_none()
        .h(px(crate::window::TITLEBAR_HEIGHT))
        .w_full()
        .window_control_area(gpui::WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, crate::ui::drag_window)
}

/// 列表 `values` 里原来写着 `old` 的第 `ix` 行改成 `text` 之后的各行；`old` 空着是在末尾新加一行，`text` 空着是删掉
/// 这一行。列表在别处改过、这一行挪了位置时按 `old` 找到它，已经没有了就当新加的。
///
/// `settled` 为假时是打字停了一会儿，写了以后第 `ix` 行会是别的字的先不写，返回 `None`，免得接着打的字改到别的行上：
/// 清空的一行，写了下面的行就挪上来；挪了位置的一行。
fn edit_row(values: &[String], ix: usize, old: &str, text: &str, settled: bool) -> Option<Vec<String>> {
    let in_place = ix <= values.len() && values.get(ix).map_or("", String::as_str) == old;
    if !settled && (text.is_empty() || !in_place) {
        return None;
    }
    let mut values = values.to_vec();
    if text != old {
        let end = values.len();
        let at = if in_place { ix } else { values.iter().position(|value| value == old).unwrap_or(end) };
        values.splice(at..(at + 1).min(end), (!text.is_empty()).then(|| text.to_owned()));
    }
    Some(values)
}

/// `palette` 一行的序号。
fn palette_index(value: &str) -> Option<u8> {
    value.split_once('=')?.0.trim().parse().ok()
}

/// runode 的配置文件；读不出来时当作空的，写回时会再读一遍并报错。
fn read_file() -> ConfigFile {
    let Some(path) = runode_config::config_path() else {
        return ConfigFile::default();
    };
    ConfigFile::read(&path).unwrap_or_else(|err| {
        tracing::warn!("failed to read {}: {err}", path.display());
        ConfigFile::default()
    })
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = &cx.theme().clone();
        let nav = self.render_nav(theme, cx);
        let content = self.render_page(theme, window, cx);
        let picker = self.render_picker(theme, cx);
        // 挑选浮层挡住了后面的页面，开着时后面的不报给辅助工具。
        let modal = picker.is_some();
        let close = close_button(
            "settings-close",
            rust_i18n::t!("settings.close_label").into_owned(),
            rust_i18n::t!("settings.close").into_owned(),
            theme,
        )
        .on_press(cx, |_, _, cx| cx.emit(Close));
        let close = div()
            .id("settings-close-area")
            .aria_hidden(modal)
            .absolute()
            .top_0()
            .right(px(14.))
            .h(px(crate::window::TITLEBAR_HEIGHT))
            .flex()
            .items_center()
            .child(close);
        div()
            .key_context("Settings")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|_, _: &CloseSettings, _, cx| cx.emit(Close)))
            .size_full()
            .relative()
            .flex()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(FontSize::Medium)
            .child(nav.aria_hidden(modal))
            .child(
                div().flex_1().min_w_0().h_full().flex().flex_col().child(titlebar_strip()).child(
                    div()
                        .id("settings-page")
                        .aria_hidden(modal)
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .child(div().mx_auto().w_full().max_w(px(760.)).px(px(32.)).pb(px(32.)).child(content)),
                ),
            )
            .child(close)
            .children(picker)
    }
}

/// 有上下限的项（界面字号）超出范围时换成能取的边界值，别的原样。
///
/// `settled` 为假时是打字停了一会儿，超出范围的先不写，返回 `None`：打到一半的数（想打 16 先打出的 1）不会被改掉。
fn clamp_field(commit: &Commit, typed: &str, settled: bool) -> Option<String> {
    use crate::ui::font_size::{UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN};
    let text = match (commit, typed.parse::<f32>()) {
        (Commit::Value("ui-font-size"), Ok(size)) if size.is_finite() => {
            size.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX).to_string()
        }
        _ => typed.to_owned(),
    };
    (settled || text == typed).then_some(text)
}

/// 读配置时报的错是英文的（`runode_config` 只有英文），设置页的输入框会碰到的换成界面语言，别的照原文。
pub(crate) fn config_error(err: &str) -> String {
    let key = match err {
        "expected a number" => "settings.config_error.number",
        "expected a positive number" => "settings.config_error.positive",
        "expected a non-negative number of seconds" => "settings.config_error.seconds",
        "expected true or false" => "settings.config_error.bool",
        "expected a port from 1 to 65535" => "settings.config_error.port",
        "expected a number of bytes" => "settings.config_error.bytes",
        "expected a whole number of seconds" => "settings.config_error.whole_seconds",
        "expected an IP address such as 0.0.0.0" => "settings.config_error.address",
        "not a color" => "settings.config_error.color",
        "expected a color, cell-foreground or cell-background" => "settings.config_error.color_or_cell",
        _ => return err.to_owned(),
    };
    rust_i18n::t!(key).into_owned()
}

#[cfg(test)]
mod tests {
    use gpui::EntityInputHandler as _;
    use runode_types::color::Rgb;

    use super::*;

    #[test]
    fn the_ui_font_size_is_clamped_when_written() {
        let clamped = |key, typed| clamp_field(&Commit::Value(key), typed, true).unwrap();
        assert_eq!(clamped("ui-font-size", "30"), "20");
        assert_eq!(clamped("ui-font-size", "9"), "11");
        assert_eq!(clamped("ui-font-size", "13.5"), "13.5");
        assert_eq!(clamped("ui-font-size", "abc"), "abc");
        assert_eq!(clamped("font-size", "30"), "30");
    }

    /// 停手时超出范围的先不写，范围里的照写。
    #[test]
    fn an_out_of_range_size_waits_until_it_is_left() {
        let size = Commit::Value("ui-font-size");
        assert_eq!(clamp_field(&size, "1", false), None);
        assert_eq!(clamp_field(&size, "16", false).as_deref(), Some("16"));
    }

    /// 设置页上几种常见的错按读配置时报的原文换成界面语言：原文改了这里就对不上了。
    #[test]
    fn common_config_errors_are_translated() {
        for (key, value) in [
            ("preview-font-size", "abc"),
            ("cursor-style-blink-timeout", "-1"),
            ("remote-access-port", "0"),
            ("cursor-style-blink", "maybe"),
        ] {
            let err = runode_config::check_value(key, value).unwrap_err();
            assert_ne!(config_error(&err), err, "{key}={value}: {err}");
        }
    }

    #[test]
    fn palette_lines_have_an_index() {
        assert_eq!(palette_index("3=#ffffff"), Some(3));
        assert_eq!(palette_index(" 12 = red"), Some(12));
        assert_eq!(palette_index("x=#fff"), None);
    }

    /// `values` 里原来写着 `old` 的第 `ix` 行改成 `text`，以逗号隔开写出各行。
    fn edited(values: &str, ix: usize, old: &str, text: &str, settled: bool) -> Option<String> {
        let values: Vec<String> = values.split(',').map(str::to_owned).collect();
        edit_row(&values, ix, old, text, settled).map(|values| values.join(","))
    }

    #[test]
    fn a_list_row_is_changed_added_or_removed() {
        assert_eq!(edited("a,b,c", 1, "b", "y", false).as_deref(), Some("a,y,c"));
        assert_eq!(edited("a,b,c", 3, "", "d", false).as_deref(), Some("a,b,c,d"));
        assert_eq!(edited("a,b,c", 1, "b", "", true).as_deref(), Some("a,c"));
        // 打了又改回来，和末尾没填的一行，都不动列表。
        assert_eq!(edited("a,b,c", 1, "b", "b", true).as_deref(), Some("a,b,c"));
        assert_eq!(edited("a,b,c", 3, "", "", true).as_deref(), Some("a,b,c"));
        assert_eq!(edited("a,,c", 1, "", "", true).as_deref(), Some("a,,c"));
    }

    /// 清空的一行停手时不删。
    #[test]
    fn a_cleared_row_stays_until_it_is_left() {
        assert_eq!(edited("a,b,c", 1, "b", "", false), None);
    }

    /// 改到一半时列表在别处改过：离开时改的、删的仍是原来那一行，停手时先不写。
    #[test]
    fn a_row_is_found_again_after_the_list_changed() {
        assert_eq!(edited("x,a,b,c", 1, "b", "y", false), None);
        assert_eq!(edited("x,a,b,c", 1, "b", "y", true).as_deref(), Some("x,a,y,c"));
        assert_eq!(edited("x,a,b,c", 1, "b", "", true).as_deref(), Some("x,a,c"));
        assert_eq!(edited("a,b", 2, "b", "y", true).as_deref(), Some("a,y"));
        // 那一行在别处删掉了：清空的不用再删，改了的留着，加在末尾。
        assert_eq!(edited("a,c", 1, "b", "", true).as_deref(), Some("a,c"));
        assert_eq!(edited("a,c", 1, "b", "y", true).as_deref(), Some("a,c,y"));
        // 末尾新加的一行，别处也加了：不盖掉别处加的；别处删了几行：停手时也先不写。
        assert_eq!(edited("a,b,c,d", 3, "", "e", true).as_deref(), Some("a,b,c,d,e"));
        assert_eq!(edited("a,b", 3, "", "e", false), None);
        assert_eq!(edited("a,b", 3, "", "e", true).as_deref(), Some("a,b,e"));
    }

    /// 只画出这几处焦点的窗口，后一个套在前一个里：焦点画出来了，移开时才有失焦的事件。
    struct Focusables(Vec<FocusHandle>);

    impl Render for Focusables {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0.iter().rev().fold(div(), |inner, handle| div().track_focus(handle).child(inner))
        }
    }

    /// 设置页和它的 `key` 的输入框，光标在输入框里。
    ///
    /// 这里的测试不能写回，也不能让时钟走到 `COMMIT_DELAY`：写的是用户自己的配置文件。
    fn focused_field(
        key: &'static str,
    ) -> (Entity<SettingsView>, Entity<InputState>, &'static mut gpui::VisualTestContext) {
        let cx = Box::leak(Box::new(gpui::TestAppContext::single()));
        cx.update(|cx| cx.set_global(AppConfig(Arc::new(Config::default()))));
        let (root, cx) = cx.add_window_view(|_, _| Focusables(Vec::new()));
        let (view, input) = cx.update(|window, cx| {
            let view = cx.new(|cx| SettingsView::new(|_| HashSet::new(), window, cx));
            let input = view.update(cx, |view, cx| view.field(key, Commit::Value(key), window, cx));
            let handles = vec![view.focus_handle(cx), input.focus_handle(cx)];
            root.update(cx, |root, _| root.0 = handles);
            // 没激活的窗口里移动焦点，GPUI 不发失焦的事件。
            window.activate_window();
            window.focus(&input.focus_handle(cx), cx);
            (view, input)
        });
        cx.run_until_parked();
        (view, input, cx)
    }

    /// 焦点从输入框移到页面上。
    fn leave(view: &Entity<SettingsView>, cx: &mut gpui::VisualTestContext) {
        cx.update(|window, cx| window.focus(&view.focus_handle(cx), cx));
        cx.run_until_parked();
    }

    /// 配置重载成底色是 `background` 的一份。
    fn reload(background: Rgb, cx: &mut gpui::VisualTestContext) {
        cx.update(|_, cx| cx.set_global(AppConfig(Arc::new(Config { background, ..Config::default() }))));
        cx.run_until_parked();
    }

    fn type_over(input: &Entity<InputState>, text: &str, cx: &mut gpui::VisualTestContext) {
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                let all = 0..input.query().encode_utf16().count();
                input.replace_text_in_range(Some(all), text, window, cx);
            })
        });
        cx.run_until_parked();
    }

    fn text(input: &Entity<InputState>, cx: &mut gpui::VisualTestContext) -> String {
        input.read_with(cx, |input, _| input.query().to_owned())
    }

    /// 光标停在里面、没打过字的输入框跟着配置换。
    #[test]
    fn an_untouched_focused_field_follows_the_config() {
        let (_view, input, cx) = focused_field("background");
        reload(Rgb(0x12, 0x34, 0x56), cx);
        assert_eq!(text(&input, cx), "#123456");
    }

    /// 正在打的字不被配置重载冲掉；这一项恢复默认后不算在打，换成恢复后的值。
    #[test]
    fn typed_text_stays_until_the_key_is_reset() {
        let (view, input, cx) = focused_field("background");
        type_over(&input, "#abc", cx);
        reload(Rgb(0x12, 0x34, 0x56), cx);
        assert_eq!(text(&input, cx), "#abc");
        view.update(cx, |view, cx| view.discard("background", cx));
        reload(Rgb(0x65, 0x43, 0x21), cx);
        assert_eq!(text(&input, cx), "#654321");
    }

    /// 没写进去的错值和报的错一起留着，直到改对或放弃。
    #[test]
    fn a_rejected_value_stays_with_its_error() {
        let (view, input, cx) = focused_field("background");
        type_over(&input, "nope", cx);
        // 值写错了，到不了写文件那一步。
        leave(&view, cx);
        reload(Rgb(0x12, 0x34, 0x56), cx);
        assert_eq!(text(&input, cx), "nope");
        let error = view.read_with(cx, |view, _| view.errors.get("background").cloned());
        assert_eq!(error, Some(rust_i18n::t!("settings.invalid", err = config_error("not a color")).into_owned()));
    }

    /// 切到别的窗口再回来，光标一直在框里，不算离开：没打完的字不写，接着打。
    #[test]
    fn switching_windows_does_not_leave_the_field() {
        let (view, input, cx) = focused_field("background");
        type_over(&input, "nope", cx);
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        // 当作离开的话 `nope` 会报错。
        assert!(!view.read_with(cx, |view, _| view.errors.contains_key("background")));
        leave(&view, cx);
        assert!(view.read_with(cx, |view, _| view.errors.contains_key("background")));
    }

    /// 切到别的窗口，回来时直接点在设置页别处：窗口激活和焦点移走在同一帧里。
    fn come_back_elsewhere(view: &Entity<SettingsView>, cx: &mut gpui::VisualTestContext) {
        cx.deactivate_window();
        cx.update(|window, cx| {
            window.focus(&view.focus_handle(cx), cx);
            window.activate_window();
        });
        cx.run_until_parked();
    }

    #[test]
    fn coming_back_elsewhere_leaves_the_field() {
        let (view, input, cx) = focused_field("background");
        type_over(&input, "nope", cx);
        come_back_elsewhere(&view, cx);
        assert!(view.read_with(cx, |view, _| view.errors.contains_key("background")));
    }

    /// 打的字写回以后光标还停在里面，这一项又在别处改了：换成新的，离开时才不会把旧的写回去。
    #[test]
    fn a_written_field_follows_a_later_change() {
        let (view, input, cx) = focused_field("background");
        type_over(&input, "#123456", cx);
        // 已经是这个值，写回时不动文件。
        reload(Rgb(0x12, 0x34, 0x56), cx);
        view.update(cx, |view, cx| view.commit_field("background", false, cx));
        reload(Rgb(0x65, 0x43, 0x21), cx);
        assert_eq!(text(&input, cx), "#654321");
    }

    /// 恢复默认没写成时记在这一项上的错，不让没打过字的输入框停在旧值上。
    #[test]
    fn a_failed_reset_does_not_freeze_the_field() {
        let (view, input, cx) = focused_field("background");
        view.update(cx, |view, cx| view.write_or_report("background", vec!["nope".into()], cx));
        assert!(view.read_with(cx, |view, _| view.errors.contains_key("background")));
        reload(Rgb(0x12, 0x34, 0x56), cx);
        assert_eq!(text(&input, cx), "#123456");
        assert!(!view.read_with(cx, |view, _| view.errors.contains_key("background")));
    }

    /// 停手时没写成的，换页、收起时再写一次。
    #[test]
    fn text_that_failed_to_save_is_retried_on_leaving() {
        let (view, input, cx) = focused_field("background");
        type_over(&input, "nope", cx);
        view.update(cx, |view, cx| {
            view.commit_field("background", false, cx);
            view.errors.clear();
            view.commit_all(cx);
        });
        assert!(view.read_with(cx, |view, _| view.errors.contains_key("background")));
    }

    /// 停手时已经写回、生效的却是别的值（引入的配置文件盖住了它）：离开时换成生效的值，不再写一次，免得
    /// 盖掉这期间别处对文件的改动。
    #[test]
    fn leaving_a_saved_field_does_not_write_it_again() {
        for leave in [leave, come_back_elsewhere] {
            let (view, input, cx) = focused_field("background");
            let effective = text(&input, cx);
            type_over(&input, "nope", cx);
            // 当作写回过了；再写一次的话 `nope` 会报错。
            view.update(cx, |view, _| view.fields.get_mut("background").unwrap().unsaved = false);
            leave(&view, cx);
            assert_eq!(text(&input, cx), effective);
            assert!(!view.read_with(cx, |view, _| view.errors.contains_key("background")));
        }
    }

    /// 确认框开着时设置页收起了，按「忘掉」照样去办。
    #[test]
    fn forgetting_a_host_outlives_the_settings_page() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_global(AppConfig(Arc::new(Config::default()))));
        let cx = cx.add_empty_window();
        let checked = Rc::new(std::cell::Cell::new(false));
        cx.update(|window, cx| {
            let host = crate::host_client::hosts::HostId::Ssh("verify.invalid".into());
            // 忘掉前要先问主机还用没用着，报成还用着：看走没走到这一步，不真去忘。
            let (checked, used) = (checked.clone(), host.clone());
            let in_use = move |_: &App| {
                checked.set(true);
                HashSet::from([used.clone()])
            };
            let view = cx.new(|cx| SettingsView::new(in_use, window, cx));
            view.update(cx, |view, cx| view.confirm_forget(host, window, cx));
        });
        cx.run_until_parked();
        assert!(!checked.get());
        cx.simulate_prompt_answer(&tr("settings.ssh_hosts.forget"));
        cx.run_until_parked();
        assert!(checked.get());
    }
}
