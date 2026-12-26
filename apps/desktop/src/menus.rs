//! macOS 菜单栏、快捷键，以及不属于某个终端视图的应用级动作。
//!
//! 菜单项上显示的快捷键由 GPUI 从键位绑定里反查，快捷键只在 `keybinds` 里绑，
//! 菜单和键盘自动保持一致。

use gpui::{App, Menu, MenuItem, OsAction, SystemMenuType, actions};

use crate::{
    i18n::tr,
    terminal_view::{
        ClearScreen, DecreaseFontSize, IncreaseFontSize, JumpToPrompt, PasteSelection, ReloadShell, ResetFontSize,
        SearchSelection, StartSearch,
    },
    ui::{
        actions::{Copy, Cut, Paste, Redo, SelectAll, Undo},
        input::{SearchNext, SearchPrevious},
    },
    window::{
        ArrangePanes, ClosePane, CloseTab, CloseWorkspace, EqualizePanes, FocusNextPane, FocusPreviousPane, GotoAgent,
        InstallSkill, MovePaneToNewTab, MovePaneToWindow, NewSplitDown, NewSplitRight, NewTab, NewTodo, NewWorkspace,
        NextAgent, NextTab, NextWorkspace, PreviousTab, PreviousWorkspace, RenameWorkspace, ToggleContainers,
        ToggleFiles, ToggleGit, ToggleGitHubActions, ToggleKanban, TogglePaneFloat, TogglePaneFold, TogglePaneZoom,
        ToggleRemoteDesktop, ToggleSchedules, ToggleSidebar, ToggleSimulators, ToggleStatusBar, ToggleTasks,
    },
};

actions!(
    runode,
    [
        About,
        /// 检查更新；新版本下好了时是重启以更新。
        CheckForUpdates,
        OpenSettings,
        /// 打开首次启动的引导页。
        ShowGetStarted,
        OpenConfiguration,
        ReloadConfiguration,
        Quit,
        /// 退出并结束宿主里所有的会话，包括没在窗口里显示的；只在退出会把会话留下时有用。
        QuitAndEndSessions,
        Hide,
        HideOthers,
        ShowAll,
        NewWindow,
        CloseWindow,
        CloseAllWindows,
        Minimize,
        Zoom,
        ToggleFullScreen,
    ]
);

pub fn install(cx: &mut App) {
    cx.on_action(|_: &About, cx| crate::about::show(cx));
    cx.on_action(|_: &CheckForUpdates, cx| crate::update::menu_clicked(cx));
    cx.on_action(|_: &OpenSettings, cx| crate::window::show_settings(cx));
    cx.on_action(|_: &ShowGetStarted, cx| crate::window::show_onboarding(cx));
    cx.on_action(|_: &OpenConfiguration, cx| crate::config::open(cx));
    cx.on_action(|_: &ReloadConfiguration, cx| crate::config::reload(cx));
    cx.on_action(|_: &Quit, cx| crate::window::quit(cx));
    cx.on_action(|_: &QuitAndEndSessions, cx| crate::window::quit_and_end_sessions(cx));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &NewWindow, cx| crate::window::open_window(cx, None).detach());
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(window) = crate::window::front_any_window(cx) {
            crate::window::close_window(window, cx);
        }
    });
    cx.on_action(|_: &CloseAllWindows, cx| crate::window::close_all_windows(cx));
    cx.on_action(|_: &Minimize, cx| with_front_window(cx, |w| w.minimize_window()));
    cx.on_action(|_: &Zoom, cx| with_front_window(cx, |w| crate::ui::toggle_maximize(w)));
    cx.on_action(|_: &ToggleFullScreen, cx| with_front_window(cx, |w| w.toggle_fullscreen()));

    // 装快捷键时会顺带设置菜单。
    crate::keybinds::install(cx);
}

/// 设置菜单栏。菜单项上的快捷键在这时从键位表里查，换了绑定要重新调用。宿主怎么跑也在这时
/// 读，决定有没有「退出并结束所有会话」；更新走到哪一步也是，决定「检查更新…」那一项的文字。
pub fn set_menus(cx: &mut App) {
    let mut quit = vec![MenuItem::action(tr("menu.quit"), Quit)];
    if crate::window::end_sessions_in_menu() {
        quit.push(MenuItem::action(tr("menu.quit_end_sessions"), QuitAndEndSessions));
    }
    cx.set_menus([
        // macOS 总把第一个菜单当作应用菜单，标题显示为应用名。
        Menu::new("Runode").items(
            [
                MenuItem::action(tr("menu.about"), About),
                MenuItem::action(crate::update::menu_label(cx), CheckForUpdates),
                MenuItem::separator(),
                MenuItem::action(tr("menu.settings"), OpenSettings),
                MenuItem::action(tr("menu.get_started"), ShowGetStarted),
                MenuItem::action(tr("menu.install_skill"), InstallSkill),
                MenuItem::separator(),
                MenuItem::os_submenu(tr("menu.services"), SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(tr("menu.hide"), Hide),
                MenuItem::action(tr("menu.hide_others"), HideOthers),
                MenuItem::action(tr("menu.show_all"), ShowAll),
                MenuItem::separator(),
            ]
            .into_iter()
            .chain(quit),
        ),
        Menu::new(tr("menu.file")).items([
            MenuItem::action(tr("menu.new_tab"), NewTab),
            MenuItem::action(tr("menu.new_workspace"), NewWorkspace),
            MenuItem::action(tr("menu.new_window"), NewWindow),
            MenuItem::separator(),
            MenuItem::action(tr("menu.split_right"), NewSplitRight),
            MenuItem::action(tr("menu.split_down"), NewSplitDown),
            MenuItem::action(tr("layout.menu"), ArrangePanes),
            MenuItem::separator(),
            MenuItem::action(tr("menu.close"), ClosePane),
            MenuItem::action(tr("menu.close_tab"), CloseTab),
            MenuItem::action(tr("menu.close_workspace"), CloseWorkspace),
            MenuItem::action(tr("menu.close_window"), CloseWindow),
            MenuItem::action(tr("menu.close_all_windows"), CloseAllWindows),
        ]),
        // 用 os_action 挂到系统的复制/粘贴选择器上，菜单栏的 Edit 才会被 macOS 识别，
        // 系统也会自动补上「听写」「表情与符号」等项。
        Menu::new(tr("menu.edit")).items([
            MenuItem::os_action(tr("menu.undo"), Undo, OsAction::Undo),
            MenuItem::os_action(tr("menu.redo"), Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(tr("menu.cut"), Cut, OsAction::Cut),
            MenuItem::os_action(tr("menu.copy"), Copy, OsAction::Copy),
            MenuItem::os_action(tr("menu.paste"), Paste, OsAction::Paste),
            MenuItem::action(tr("menu.paste_selection"), PasteSelection),
            MenuItem::os_action(tr("menu.select_all"), SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action(tr("menu.find"), StartSearch),
            MenuItem::action(tr("menu.find_next"), SearchNext),
            MenuItem::action(tr("menu.find_previous"), SearchPrevious),
            MenuItem::action(tr("menu.find_selection"), SearchSelection),
            MenuItem::separator(),
            MenuItem::action(tr("menu.clear_screen"), ClearScreen),
            MenuItem::action(tr("menu.reload_shell"), ReloadShell),
        ]),
        Menu::new(tr("menu.view")).items([
            MenuItem::action(tr("menu.increase_font_size"), IncreaseFontSize),
            MenuItem::action(tr("menu.decrease_font_size"), DecreaseFontSize),
            MenuItem::action(tr("menu.reset_font_size"), ResetFontSize),
            MenuItem::separator(),
            MenuItem::action(tr("menu.previous_prompt"), JumpToPrompt(-1)),
            MenuItem::action(tr("menu.next_prompt"), JumpToPrompt(1)),
            MenuItem::separator(),
            MenuItem::action(tr("menu.toggle_sidebar"), ToggleSidebar),
            MenuItem::action(tr("menu.toggle_status_bar"), ToggleStatusBar),
            MenuItem::action(tr("menu.toggle_git"), ToggleGit),
            MenuItem::action(tr("menu.toggle_files"), ToggleFiles),
            MenuItem::action(tr("menu.toggle_github_actions"), ToggleGitHubActions),
            MenuItem::action(tr("menu.toggle_tasks"), ToggleTasks),
            MenuItem::action(tr("menu.toggle_kanban"), ToggleKanban),
            MenuItem::action(tr("menu.toggle_schedules"), ToggleSchedules),
            MenuItem::action(tr("menu.new_todo"), NewTodo),
            MenuItem::action(tr("menu.toggle_remote_desktop"), ToggleRemoteDesktop),
            MenuItem::action(tr("menu.toggle_simulators"), ToggleSimulators),
            MenuItem::action(tr("menu.toggle_containers"), ToggleContainers),
            MenuItem::action(tr("menu.toggle_full_screen"), ToggleFullScreen),
        ]),
        Menu::new(tr("menu.window")).items([
            MenuItem::action(tr("menu.minimize"), Minimize),
            MenuItem::action(tr("menu.zoom"), Zoom),
            MenuItem::separator(),
            MenuItem::action(tr("menu.previous_tab"), PreviousTab),
            MenuItem::action(tr("menu.next_tab"), NextTab),
            MenuItem::separator(),
            MenuItem::action(tr("menu.previous_workspace"), PreviousWorkspace),
            MenuItem::action(tr("menu.next_workspace"), NextWorkspace),
            MenuItem::action(tr("menu.rename_workspace"), RenameWorkspace),
            MenuItem::separator(),
            MenuItem::action(tr("menu.previous_split"), FocusPreviousPane),
            MenuItem::action(tr("menu.next_split"), FocusNextPane),
            MenuItem::action(tr("menu.zoom_split"), TogglePaneZoom),
            MenuItem::action(tr("menu.fold_split"), TogglePaneFold),
            MenuItem::action(tr("menu.float_split"), TogglePaneFloat),
            MenuItem::action(tr("menu.move_split_to_window"), MovePaneToWindow),
            MenuItem::action(tr("menu.move_split_to_new_tab"), MovePaneToNewTab),
            MenuItem::action(tr("menu.equalize_splits"), EqualizePanes),
            MenuItem::separator(),
            MenuItem::action(tr("menu.goto_agent"), GotoAgent),
            MenuItem::action(tr("menu.next_agent"), NextAgent),
        ]),
    ]);
    #[cfg(target_os = "macos")]
    fix_native_menus(4);
}

/// 不让系统往显示菜单里加「进入全屏幕」：自己已经有一项，系统那项的文字和放在哪个菜单又跟着系统的语言，不跟界面
/// 语言。`NSApplication` 启动时读这个设置，要在那之前调；系统那项的快捷键 🌐F 由 `keybinds` 绑上。
#[cfg(target_os = "macos")]
pub fn drop_system_full_screen_item() {
    use objc2_foundation::{NSDictionary, NSNumber, NSUserDefaults, ns_string};

    let off = NSDictionary::from_slices(
        &[ns_string!("NSFullScreenMenuItemEverywhere")],
        &[NSNumber::new_bool(false).as_ref()],
    );
    // SAFETY: 值是系统按布尔读的 `NSNumber`。
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&off) };
}

/// 补上 GPUI 设置菜单时漏掉的两件事。`windows_menu` 是窗口菜单的位置。
#[cfg(target_os = "macos")]
fn fix_native_menus(windows_menu: isize) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(bar) = app.mainMenu() else {
        return;
    };
    // GPUI 只在菜单名恰好是 "Window" 时把它设成系统的窗口菜单（系统会往里加窗口列表），
    // 翻译过的标题它认不出来，按位置补上：应用、File、Edit、View 之后的第五个。
    if let Some(menu) = bar.itemAtIndex(windows_menu).and_then(|item| item.submenu()) {
        app.setWindowsMenu(Some(&menu));
    }
    fix_key_equivalents(&bar);
}

/// GPUI 把回车和 Tab 的键名原样当成菜单快捷键，系统只认第一个字符，⇧⌘↩ 就成了 ⇧⌘E，
/// 按 ⇧⌘E 真会触发菜单项。这里换成系统的按键字符。fn 只有系统自己的菜单项能用，
/// 全屏只绑着 🌐F 时菜单快捷键就成了单独一个 F，清掉，按键由键位表办。
#[cfg(target_os = "macos")]
fn fix_key_equivalents(menu: &objc2_app_kit::NSMenu) {
    use objc2_foundation::NSString;

    for item in menu.itemArray().iter() {
        let native = match item.keyEquivalent().to_string().as_str() {
            "enter" => Some("\r"),
            "tab" => Some("\t"),
            "f" if item.keyEquivalentModifierMask().is_empty() => Some(""),
            _ => None,
        };
        if let Some(native) = native {
            item.setKeyEquivalent(&NSString::from_str(native));
        }
        if let Some(submenu) = item.submenu() {
            fix_key_equivalents(&submenu);
        }
    }
}

/// 对最前面的窗口办 `f`。按快捷键或点菜单时 GPUI 可能正在那个窗口里派发这个动作，窗口被借走，这时
/// `update` 会失败；等这一轮派发结束再办。
fn with_front_window(cx: &mut App, f: impl FnOnce(&mut gpui::Window) + 'static) {
    cx.defer(move |cx| {
        if let Some(window) = crate::window::front_any_window(cx)
            && let Err(err) = window.update(cx, |_, window, _| f(window))
        {
            tracing::warn!("cannot reach the front window: {err:#}");
        }
    });
}
