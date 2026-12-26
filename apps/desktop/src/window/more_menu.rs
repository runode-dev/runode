//! 没有菜单栏的系统（Windows、Linux）上标题栏右上角的「更多」按钮：按下弹出菜单，放 macOS 只在菜单栏的
//! 应用菜单和文件菜单里才有入口的几条命令（新窗口、设置、入门引导、配置文件、装 skill、检查更新、关于、退出），
//! 以及侧栏收起时就没了入口的看板、定时和新建任务，没装 docker 时标题栏上没有按钮的容器页。

use gpui::{Action, App, Context, Focusable as _, Window, prelude::*, px};

use super::{
    Dropdown, InstallSkill, NewTodo, TITLEBAR_HEIGHT, ToggleContainers, ToggleKanban, ToggleSchedules, WindowView,
    project::{TOGGLE_HEIGHT, TOGGLE_WIDTH},
};
use crate::{
    i18n::tr,
    menus::{
        About, CheckForUpdates, NewWindow, OpenConfiguration, OpenSettings, Quit, QuitAndEndSessions,
        ReloadConfiguration, ShowGetStarted,
    },
    ui::{
        button::Toggle,
        icons::MORE_ICON,
        menu::{MenuHost as _, MenuItem, MenuTrigger as _},
        tooltip::tooltip,
    },
};

/// 这个系统上标题栏有没有「更多」按钮：macOS 的这些命令在菜单栏里。
pub(super) const SHOWN: bool = !cfg!(target_os = "macos");

/// 菜单的各项。「退出并结束所有会话」和「检查更新」那一项的字跟菜单栏一样，打开菜单时才定。
fn items(cx: &App) -> Vec<Option<MenuItem>> {
    let item = |label: String, action: Box<dyn Action>| Some(MenuItem::new(label, action, true, cx));
    let mut items = vec![
        item(tr("menu.new_window"), Box::new(NewWindow)),
        None,
        item(tr("menu.new_todo"), Box::new(NewTodo)),
        item(tr("menu.toggle_kanban"), Box::new(ToggleKanban)),
        item(tr("menu.toggle_schedules"), Box::new(ToggleSchedules)),
        item(tr("menu.toggle_containers"), Box::new(ToggleContainers)),
        None,
        item(tr("menu.settings"), Box::new(OpenSettings)),
        item(tr("menu.get_started"), Box::new(ShowGetStarted)),
        item(tr("menu.open_config"), Box::new(OpenConfiguration)),
        item(tr("menu.reload_config"), Box::new(ReloadConfiguration)),
        item(tr("menu.install_skill"), Box::new(InstallSkill)),
        None,
        item(crate::update::menu_label(cx), Box::new(CheckForUpdates)),
        item(tr("menu.about"), Box::new(About)),
        None,
        item(tr("menu.quit"), Box::new(Quit)),
    ];
    if crate::window::end_sessions_in_menu() {
        items.push(item(tr("menu.quit_end_sessions"), Box::new(QuitAndEndSessions)));
    }
    items
}

impl WindowView {
    /// 开着的下拉菜单是「更多」按钮的。
    fn more_menu_open(&self) -> bool {
        self.dropdown_shown(Dropdown::More)
    }

    /// 在「更多」按钮下面弹出菜单；从辅助工具按下时选中第一项。
    fn open_more_menu(&mut self, select_first: bool, cx: &mut Context<Self>) {
        let items = items(cx);
        let target = self.focus_handle(cx);
        // `show_dropdown` 选中给的那一项之后能选的第一项，从最后一项往后绕回第一项。
        let select_after = select_first.then(|| items.len() - 1);
        self.show_dropdown(Dropdown::More, items, target, select_after, cx);
    }

    /// 标题栏右上角、命令按钮左边的「更多」按钮，菜单挂在它下面，开着时底色亮一些。
    pub(super) fn render_more_button(&self, window: &Window, cx: &mut Context<Self>) -> Toggle {
        let open = self.more_menu_open();
        let label = tr("tooltip.more");
        Toggle::new("more", MORE_ICON, label.clone())
            .pressed(open)
            .aria_expanded(open)
            .w(px(TOGGLE_WIDTH))
            .h(px(TOGGLE_HEIGHT))
            // 菜单开着时不挂提示：按下就开，鼠标停在按钮上，提示到点会盖在菜单上面。
            .when(!open, |button| button.tooltip(tooltip(label, None)))
            .opens_menu(cx, Self::more_menu_open, |this, a11y, _, cx| this.open_more_menu(a11y, cx))
            .when(open, |button| button.children(self.render_dropdown_menu(TITLEBAR_HEIGHT, window, cx)))
    }
}
