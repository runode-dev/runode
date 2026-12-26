//! 一个窗口：左侧列出 workspace 的侧栏，顶部的标签栏，标签里的分屏，以及右侧可以打开的
//! 预览栏、Git 面板和文件树。workspace 对应一个项目目录，各有一组标签；窗口的布局随改随存，下次启动时
//! 恢复。
//!
//! 这里是窗口的根视图 `WindowView`、窗口绑定的动作，以及把各部分拼起来的渲染；其余按职责分在
//! 子模块里，各模块开头有自己的说明。
//!
//! 窗口有两种样子，按配置的 `WindowStyle` 画：卡片样式（`render_cards_body`）和经典样式
//! （`render_classic_body`）。

mod actions;
mod agent_picker;
pub(crate) mod agents;
mod arrange;
mod askpass;
mod background;
mod clipboard;
mod containers;
mod drag_out;
mod files;
mod float_frame;
mod git_panel;
mod github_actions;
mod hosts;
mod kanban;
mod layout_report;
mod mobile_page;
mod model;
mod more_menu;
mod new_tab;
mod new_workspace;
mod new_worktree;
mod onboarding;
mod open;
mod pane_float;
mod pane_move;
mod panes;
mod persist;
mod preview;
mod project;
mod quit;
mod remote;
mod remove_worktree;
mod resize_request;
mod review;
mod screen_viewer;
mod settings_page;
mod sidebar;
mod simulators;
mod slot;
pub(crate) mod status_bar;
mod tasks;
mod titlebar;

use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc, time::Instant};

use futures::future::Shared;
use gpui::{
    Action, AnyElement, App, Context, Div, Empty, Entity, EntityId, ExternalPaths, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, Pixels, Point, Render, Role, ScrollHandle, SharedString, Stateful, StyleRefinement,
    Subscription, Task, Window, WindowBounds, WindowControlArea, actions, div, prelude::*, px,
};
use runode_config::WindowStyle;
use runode_types::{
    color::Rgb,
    pane::{Axis, Direction, SplitId},
};

pub(crate) use agents::{alert::test as test_notification, reveal_notified};
pub use arrange::ArrangePanes;
pub use background::refresh as watch_background;
pub(crate) use containers::{ask as ask_containers, find_container_tools};
#[cfg(target_os = "macos")]
pub(crate) use drag_out::ns_window;
pub(crate) use mobile_page::show_pairing;
pub use mobile_page::watch_devices;
#[cfg(target_os = "macos")]
pub(crate) use open::base_options;
pub(crate) use open::{open_window, open_window_with};
pub use pane_float::{MovePaneToWindow, TogglePaneFloat};
pub use pane_move::{MovePaneToNewTab, SwapPane};
pub use persist::saved_window_options;
#[cfg(windows)]
pub use quit::host_outlives_quit;
pub use quit::{
    close_all_windows, close_window, end_sessions_in_menu, quit, quit_and_end_sessions, quit_to_update, should_close,
    terminal_windows,
};
pub(crate) use remote::{front_any_window, front_window, windows};
pub use remote::{serve, serve_requests};
// 文件树的动作在 `file_tree`，这里转出去给快捷键表用。
pub use crate::file_tree::{
    CollapseSelectedFile, CopyPath, CopyRelativePath, DeleteFile, ExpandSelectedFile, OpenSelectedFile, RenameFile,
    RevealInFinder, SelectFirstFile, SelectLastFile, SelectNextFile, SelectPreviousFile,
};
pub use kanban::watch_todos;
pub(crate) use new_workspace::add_remote_host;
pub(crate) use onboarding::show_onboarding;
pub(crate) use screen_viewer::show_remote_desktop;
pub(crate) use settings_page::show_settings;
pub(crate) use simulators::{find_simulator_tools, set_running as set_simulators_running};
pub use status_bar::watch as watch_status;
pub(crate) use status_bar::{
    hidden_lines as status_bar_hidden_lines, item_icon_and_title as status_item_icon_and_title,
};
pub use tasks::{RunTaskKey, TaskKeys};
pub use titlebar::titlebar_options;

use crate::host_client::hosts::HostId;
use crate::ui::a11y::{A11yPress as _, Hide, PressDown};
// 关标签、关分屏和放大分屏这几个动作在 `runode_ui::actions`，焦点在预览栏里时由预览栏接住；
// 标题栏的高度、拖动窗口和标签的关闭按钮也在 `runode_ui`。
use crate::WorkspaceId;
use crate::file_tree::FileTree;
use crate::git_panel::GitPanel;
use crate::github_actions::ActionsPanel;
use crate::preview_panel::PreviewPanel;
pub use crate::ui::actions::{ClosePane, CloseTab, TogglePaneZoom};
pub(crate) use crate::ui::panel::TITLEBAR_HEIGHT;
use crate::ui::{
    dialog::is_dismiss_key,
    drag_window, inline_edit,
    menu::{Menu, MenuAnchors, MenuHost},
    panel::{DIVIDER_GRAB_WIDTH, PANE_HEADER_HEIGHT},
    tabs::TAB_CLOSE_SIZE,
    theme::{ActiveTheme as _, Theme, ansi_colors},
};
use crate::{config::AppConfig, prespawn::Prespawned, terminal_view::TerminalView, ui::font_size::FontSize};
use model::{PaneLayout, Workspace, home_dir};
use persist::format::SavedWindow;
use slot::Slot;
use titlebar::titled;

actions!(
    runode,
    [
        NewTab,
        /// 关掉当前 workspace 里当前标签以外的终端标签。
        CloseOtherTabs,
        /// 关掉当前标签右边的终端标签。
        CloseTabsToRight,
        NextTab,
        PreviousTab,
        SelectLastTab,
        NewSplitRight,
        NewSplitDown,
        FocusNextPane,
        FocusPreviousPane,
        EqualizePanes,
        /// 卡片样式下把当前分屏收到终端区底部，只剩标题条；已经折叠过的展开。
        TogglePaneFold,
        /// 填名字、选目录，在里面新建 workspace；已经有这个目录的 workspace 时切过去（填了名字就改成它）。
        NewWorkspace,
        /// 关掉当前 workspace，里面的终端都随之结束。
        CloseWorkspace,
        RenameWorkspace,
        NextWorkspace,
        PreviousWorkspace,
        SelectLastWorkspace,
        ToggleSidebar,
        /// 显示或隐藏窗口底部的状态栏，记在配置的 `status-bar` 里。
        ToggleStatusBar,
        /// 显示或隐藏右侧的 Git 面板。
        ToggleGit,
        /// 显示或隐藏右侧的文件树。
        ToggleFiles,
        /// 显示或隐藏右侧的 GitHub Actions 页。
        ToggleGitHubActions,
        /// 打开或关掉标题栏上的命令菜单。
        ToggleTasks,
        /// 打开或关掉列出所有窗口里 agent 的浮层。
        GotoAgent,
        /// 跳到下一个要处理的 agent：先等回答的，再干完了没看的。
        NextAgent,
        /// 打开或收起铺满窗口的看板。
        ToggleKanban,
        /// 打开或收起看板的定时页。
        ToggleSchedules,
        /// 打开看板和新建任务的对话框。
        NewTodo,
        /// 打开或收起当前 workspace 所在 SSH 主机的远程桌面。
        ToggleRemoteDesktop,
        /// 打开或关掉标题栏上的模拟器菜单。
        ToggleSimulators,
        /// 打开或收起当前 workspace 所在主机的容器页。
        ToggleContainers,
        /// 开一个终端，用 `npx skills` 把教 agent 用 runode 的 skill 装到全局。
        InstallSkill
    ]
);

/// 窗口的下拉菜单（`WindowView::menu`）挂在哪个按钮下面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dropdown {
    /// 标题栏右上角的命令按钮。
    Tasks,
    /// 标题栏右上角的模拟器按钮。
    Simulators,
    /// 新建标签按钮。
    NewTab,
    /// 没有菜单栏的系统上标题栏右上角的「更多」按钮。
    More,
    /// 新建工作区对话框里的主机按钮。
    WorkspaceHost,
}

/// 切换到第几个 workspace（从 0 数）。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct SelectWorkspace(pub usize);

/// 弹出系统的文件选择框，选一张图片当这个 workspace 所在项目的图标。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct ChangeProjectIcon(pub WorkspaceId);

/// 删掉这个 workspace 所在项目换过的图标，回到默认的。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct ResetProjectIcon(pub WorkspaceId);

/// 切换到标题栏里的第几个标签（从 0 数）：终端标签在前，文件标签接在后面。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct SelectTab(pub usize);

/// 用新建标签菜单里第几个 shell（从 0 数）开新标签；主机没列出可挑的 shell 时第一个是默认 shell。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct NewShellTab(pub usize);

/// 用新建标签菜单里第几家 agent（从 0 数）开新标签。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct NewAgentTab(pub usize);

/// 焦点移到这个方向上相邻的分屏。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct FocusPane(pub Direction);

/// 把离当前分屏最近的分隔线往这个方向挪。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct ResizePane(pub Direction);

/// 红绿灯按钮的直径。
const TRAFFIC_LIGHT_SIZE: f32 = 14.;
/// 红绿灯按钮的位置，竖直方向在标题栏里居中，和标签文字对齐；以及标题栏左侧给它们留出的宽度。
const TRAFFIC_LIGHTS_ORIGIN: (f32, f32) = (14., (TITLEBAR_HEIGHT - TRAFFIC_LIGHT_SIZE) / 2.);
const TRAFFIC_LIGHTS_WIDTH: f32 = 84.;
/// 标签栏最右边新建标签按钮的宽度，连同它右边弹出菜单的箭头。
const NEW_TAB_BUTTON_WIDTH: f32 = 64.;
/// 新建标签按钮右边弹出菜单的箭头的宽度。
const NEW_TAB_MENU_BUTTON_WIDTH: f32 = 24.;
/// 标签最窄的宽度；标签多到挤不下时标签条改为横向滚动。
const TAB_MIN_WIDTH: f32 = 64.;
/// 标签最宽的宽度；标签少时不再拉宽，靠左排开，后面紧跟新建标签按钮。
const TAB_MAX_WIDTH: f32 = 200.;
/// 状态标记（`titlebar::agent_mark`）的边长：标签、分屏标题条和看板卡片上的用 `AGENT_MARK_SIZE`，侧栏、
/// agent 列表和后台会话这类列表行里的用 `AGENT_MARK_SIZE_SMALL`。
const AGENT_MARK_SIZE: f32 = 14.;
const AGENT_MARK_SIZE_SMALL: f32 = 13.;

/// 装上存档（`persist::install`）和系统发起的退出的收尾（`quit::install`）。要在打开窗口之前调用。
pub fn install(cx: &mut App) {
    persist::install(cx);
    quit::install(cx);
}

/// 卡片之间、卡片到窗口边的间距。
const CARD_GAP: f32 = 8.;
/// 卡片样式下标题栏里标签条的高度，也是标签胶囊的高度。
const TAB_TRACK_HEIGHT: f32 = 28.;
/// 卡片样式下标签之间的空隙。
const TAB_GAP: f32 = 4.;

/// 窗口用卡片样式。
/// 按配色 `fg`、`bg` 和配置的调色板换上全 app 共用的主题 token（`Theme`），返回换上的：同一次绘制里接着画的
/// 缓存的视图、悬停提示和拖动预览读到的就是这个窗口的。每个窗口画的时候一开头调，单独的终端窗口、远程桌面
/// 窗口也一样，不然它们读到的是最后画的那个窗口的颜色。
pub(crate) fn install_theme(fg: Rgb, bg: Rgb, cx: &mut App) -> Theme {
    let theme = Theme::new(fg, bg, ansi_colors(&cx.global::<AppConfig>().0.palette));
    if *cx.theme() != theme {
        cx.set_global(theme.clone());
    }
    theme
}

fn cards(cx: &App) -> bool {
    cx.global::<AppConfig>().0.window_style == WindowStyle::Cards
}

/// 辅助工具加减一下，侧栏、右侧面板宽这么多。
const DIVIDER_STEP: f32 = 24.;
/// 辅助工具加减一下，分屏和吸附着的远程桌面的比例变这么多。
const RATIO_STEP: f32 = 0.05;

/// 正在用鼠标拖动的分隔线。
#[derive(Clone, Copy)]
enum Divider {
    /// 分屏之间的分隔线。
    Split(SplitId, Axis),
    /// 侧栏右边的分隔线，拖动改变侧栏宽度。
    Sidebar,
    /// 右侧面板左边的分隔线，拖动改变它的宽度。
    Panel,
    /// Git 面板底部图表上沿的分隔线，拖动改变图表的高度。
    GitGraph,
    /// GitHub Actions 页第几段上沿的分隔线，拖动改变上面那段的高度。
    GitHubActions(usize),
    /// 吸附在右侧面板上的这台远程桌面挨着面板的分隔线，拖动改变它的高度。
    SnappedScreen(EntityId),
    /// 停靠的预览和终端之间的分隔线，沿 `Axis` 拖动改变预览的大小。
    Preview(Axis),
}

/// 侧栏里正在改名的 workspace 或主机组，以及改名用的输入框。
struct Renaming {
    target: RenameTarget,
    edit: inline_edit::InlineEdit,
}

#[derive(Clone, PartialEq, Eq)]
enum RenameTarget {
    Workspace(WorkspaceId),
    /// 远端主机，改的是它的显示名（`remote_hosts::set_display_name`）。
    Host(HostId),
}

/// 窗口的根视图。
pub struct WindowView {
    /// 至少有一个；最后一个关掉时窗口跟着关。
    workspaces: Vec<Workspace>,
    active: usize,
    /// 用户手动收起或展开过侧栏时是那个选择；没动过时多于一个 workspace 才显示。
    sidebar_shown: Option<bool>,
    /// 用户拖动过侧栏宽度时是那个宽度；没拖过时用默认宽度。
    sidebar_width: Option<f32>,
    /// 侧栏里 workspace 列表的滚动位置。
    sidebar_scroll: ScrollHandle,
    /// 下次画侧栏时要滚进视野的那一行。
    sidebar_reveal: Option<WorkspaceId>,
    /// 侧栏按主机分组时收起来的组，按收起的先后。
    collapsed_hosts: Vec<HostId>,
    /// 侧栏里收起来的项目：主机和项目目录（`Workspace::project_dir`），按收起的先后。
    collapsed_projects: Vec<(HostId, PathBuf)>,
    /// 这次运行里找过仓库图标的项目（主机和 `Workspace::project_dir`）和找到的图标（`project_icon::repo_icon`），
    /// 正在找的图标为空。
    repo_icons: Vec<(HostId, PathBuf, Option<PathBuf>)>,
    /// 右侧面板拖动过宽度时是那个宽度，没拖过时用默认宽度；显示哪一页每个 workspace 各记一份（`Workspace::panel`）。
    panel_width: Option<f32>,
    /// 右侧面板的 Git 页：各 workspace 的面板都在它里面，显示设置和图表的高度也是。
    git_panel: Entity<GitPanel>,
    _git_panel_events: Subscription,
    /// 开着的分支列表。
    branch_picker: Option<git_panel::BranchPicker>,
    /// 右侧面板的 GitHub Actions 页。
    github_actions: Entity<ActionsPanel>,
    /// 上次看 PATH 里有没有 gh 时的 PATH 和结果，标签要不要显示靠它，PATH 没变就不再找。
    actions_found: model::ToolCache,
    /// 在终端里填 secret、variable 值的那几个终端，按终端记着订阅，gh 跑完时让页重读对应的列表。
    actions_watches: HashMap<EntityId, Subscription>,
    _actions_events: Subscription,
    /// 预览栏：各 workspace 的预览标签都在它里面，自动换行和 Markdown 显示源码的开关也是。
    preview: Entity<PreviewPanel>,
    _preview_events: Subscription,
    /// 预览栏通知时文件标签（`PreviewPanel::file_tabs`）变了就重画标题栏：文件标签画在标题栏里。
    _preview_watch: Subscription,
    /// 右侧面板的文件树：各 workspace 的树都在它里面，显示哪些文件和搜索的选项也是。
    file_tree: Entity<FileTree>,
    _file_tree_events: Subscription,
    /// 窗口开着的菜单：状态栏、标题栏命令按钮这些的右键菜单和按钮下面的菜单，同一时刻只开一个。
    /// 预览栏、文件树和 Git 面板的菜单存在它们自己身上。
    menu: Option<Menu>,
    /// 开着的下拉菜单挂在哪个按钮下面。
    dropdown: Dropdown,
    /// 新建标签菜单里列的 agent 和它们所在的主机，上次打开菜单时请那台主机的宿主找到的。
    installed_agents: Option<(HostId, Vec<new_tab::Installed>)>,
    /// 新建标签菜单里列的 shell 和它们所在的主机，上次打开菜单时问那台主机的宿主得来的。
    shells: Option<(HostId, Vec<runode_protocol::ShellProfile>)>,
    renaming: Option<Renaming>,
    /// 新建 workspace 的对话框。
    new_workspace: Option<new_workspace::NewWorkspaceDialog>,
    /// 新建工作树的对话框。
    new_worktree: Option<new_worktree::NewWorktreeDialog>,
    /// ssh 要问用户的，排着队。
    asks: askpass::Asks,
    /// 询问弹出来之前焦点在哪。
    focus_under_ask: Option<FocusHandle>,
    /// 添加命令的对话框。
    add_task: Option<tasks::AddTaskDialog>,
    /// 新建模拟器的对话框。
    new_simulator: Option<simulators::NewSimulatorDialog>,
    /// Git 面板里 AI 写提交说明的对话框。
    commit_message_dialog: Option<git_panel::CommitMessageDialog>,
    /// 开着的整页，同一时刻至多一个。
    page: Option<Page>,
    /// 开着的远程桌面：占满内容区的那台和看板一样盖住标签和分屏，浮动的浮在上面。
    screen_viewers: screen_viewer::ScreenViewers,
    /// 收起来的写到一半的新建任务对话框，下回新建任务时接着写。
    todo_draft: Option<Entity<crate::kanban::TodoDialog>>,
    /// 正在办用户按的窗口动作（`act`）：这时换标签算用户要离开新建任务的对话框。
    acting: bool,
    /// 当前 workspace 里没有标签时窗口的焦点，快捷键（新开标签等）照常派发得到。
    empty_focus: FocusHandle,
    /// 开着的 agent 列表。
    agent_picker: Option<agent_picker::AgentPicker>,
    /// 开着的排列分屏浮层。
    arrange_picker: Option<arrange::ArrangePicker>,
    /// 底部状态栏上开着的浮层。
    status_popover: Option<status_bar::StatusPopover>,
    /// 显示着驱动标记时，到最早的那个该消失的时候（`now_ms` 的毫秒数）重画的计时器。
    driver_redraw: Option<(u64, Task<()>)>,
    /// 最近一次把路径打进终端（`insert_paths`）的任务：下一次等它打完再打，先后不乱。
    inserting: Option<Shared<Task<()>>>,
    /// workspace、标签和分屏节点的标识都从这里取。
    next_id: u64,
    layout: Rc<RefCell<PaneLayout>>,
    dragging_divider: Option<Divider>,
    /// 正在拖的浮动终端。
    float_drag: Option<pane_float::FloatDrag>,
    /// 拖着分屏经过的分屏和落点在它的哪一块，画落点提示用。
    pane_drop: Option<(EntityId, pane_move::DropZone)>,
    /// 拖着文件标签经过终端区时落在哪一块；后一项为真时落在停靠着的预览上，按预览那一块算。
    file_tab_drop: Option<(pane_move::DropZone, bool)>,
    /// 窗口的位置和大小，以及所在屏幕的 UUID，存布局用：窗口关掉以后就问不到了。
    bounds: WindowBounds,
    display: Option<String>,
    /// 刚开出来的终端，开出来的时刻和起始目录：shell 启动时加载插件会临时切到别的目录，
    /// 这段时间里读到的目录不可信，存档时记起始目录。
    spawned: HashMap<EntityId, (Instant, Option<PathBuf>)>,
    /// 所有 workspace 都关掉了，窗口因此关闭；这样的窗口不留存档。
    emptied: bool,
    _bounds_watch: Subscription,
    _display_watch: Subscription,
    /// 窗口切到前台时重读右侧面板的内容。
    _activation_watch: Subscription,
    /// 窗口看不看得见（被盖住、最小化、在别的 Space 上、显示器睡了）变了时重新告诉终端显示着没有。
    _visibility_watch: Subscription,
    /// 上一帧辅助工具在读（`Window::is_a11y_active`）。
    a11y: bool,
    /// 配置重载后重画，文件树的字号等跟着变。
    _config_watch: Subscription,
    project_watcher: project::Watcher,
    /// 包成缓存视图的几块界面。第一次画窗口时才建：建 `WindowView` 时它还没有实体。
    slots: Option<Slots>,
    /// 缓存的几块上次是按哪个主题画的。
    slot_theme: Option<Theme>,
}

/// 窗口里包成缓存视图的几块，终端有输出时照搬上一帧。
#[derive(Clone)]
struct Slots {
    sidebar: Entity<Slot>,
    titlebar: Entity<Slot>,
    panel: Entity<Slot>,
    status_bar: Entity<Slot>,
}

impl Slots {
    /// 叫每一块都重画。按字段拆开，加了新的一块时这里编不过，不会漏掉。
    fn notify_all(self, cx: &mut App) {
        let Self { sidebar, titlebar, panel, status_bar } = self;
        for slot in [sidebar, titlebar, panel, status_bar] {
            slot.update(cx, |_, cx| cx.notify());
        }
    }
}

impl WindowView {
    fn empty(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let remember_bounds = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.bounds = window.window_bounds();
            this.display = Self::display_uuid(window, cx);
            this.save(cx);
        };
        let bounds_watch = cx.observe_window_bounds(window, remember_bounds);
        // 窗口移到别的屏幕上时，macOS 先报移动、后报换屏，GPUI 到换屏时才改窗口所在的屏幕：
        // 移动时读到的还是原来那块，换屏后要再记一次。
        let display_watch = cx.observe_window_display(window, remember_bounds);
        let activation_watch = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                // 系统的「减少动态效果」可能在 app 不在前台时改了，切回窗口时重读。
                crate::motion::sync(cx);
                this.refresh_project(cx);
                this.refresh_preview_if_changed(cx);
                // 切回这个窗口就算看到了当前分屏。
                this.mark_seen(window, cx);
                // 报给宿主的布局里标着最前面的窗口（`WindowLayout::front`）。
                layout_report::changed(cx);
            }
        });
        let visibility_watch = cx.observe_window_visibility(window, |this, _, window, cx| {
            this.sync_visibility(window, cx);
            // 窗口先成了前台、后才看得见（切 Space、显示器醒来）时，成前台那会儿 `mark_seen` 因为看不见
            // 没算数，到这时才算看到了当前分屏。
            this.mark_seen(window, cx);
        });
        let project_watcher = project::Watcher::new(window, cx);
        let config_watch = cx.observe_global::<AppConfig>(|this, cx| {
            // 界面跟着 `ui-font-size` 缩放，Git 面板有多个仓库时的列表和 Review 页的列表记着量过的行高，要重新量。
            this.git_panel.read(cx).remeasure();
            if let Some(page) = this.review_page() {
                page.view.read(cx).remeasure();
            }
            // 字号、语言、卡片样式变了，自己缓存的视图也要重画。
            for id in this.cached_views() {
                App::notify(cx, id);
            }
            cx.notify();
        });
        persist::track(cx);
        // 窗口关掉后它的分屏都没了，发过的通知点了也跳不过去，一并收回。
        cx.on_release(|view, cx| {
            agents::dismiss_alerts(view.panes().map(|(pane, _)| pane).collect::<Vec<_>>(), cx);
            view.drop_settings(cx);
        })
        .detach();
        let github_actions = cx.new(|_| ActionsPanel::default());
        let actions_events = cx.subscribe_in(&github_actions, window, Self::on_github_actions_event);
        let preview = cx.new(|cx| PreviewPanel::new(runode_terminal::cell_width, window.window_handle(), cx));
        let preview_events = cx.subscribe_in(&preview, window, Self::on_preview_event);
        let mut seen_file_tabs = None;
        let preview_watch = cx.observe(&preview, move |this, preview, cx| {
            let file_tabs = Some(preview.read(cx).file_tabs(this.workspace().id));
            if file_tabs != seen_file_tabs {
                seen_file_tabs = file_tabs;
                let titlebar = this.slots(cx).titlebar;
                titlebar.update(cx, |_, cx| cx.notify());
            }
        });
        let file_tree = cx.new(FileTree::new);
        let file_tree_events = cx.subscribe_in(&file_tree, window, Self::on_file_tree_event);
        let git_panel = cx.new(GitPanel::new);
        let git_panel_events = cx.subscribe_in(&git_panel, window, Self::on_git_panel_event);
        Self {
            workspaces: Vec::new(),
            active: 0,
            sidebar_shown: None,
            sidebar_width: None,
            sidebar_scroll: ScrollHandle::new(),
            sidebar_reveal: None,
            collapsed_hosts: Vec::new(),
            collapsed_projects: Vec::new(),
            repo_icons: Vec::new(),
            panel_width: None,
            git_panel,
            _git_panel_events: git_panel_events,
            branch_picker: None,
            github_actions,
            actions_found: Default::default(),
            actions_watches: HashMap::new(),
            _actions_events: actions_events,
            preview,
            _preview_events: preview_events,
            _preview_watch: preview_watch,
            file_tree,
            _file_tree_events: file_tree_events,
            menu: None,
            dropdown: Dropdown::Tasks,
            installed_agents: None,
            shells: None,
            renaming: None,
            new_workspace: None,
            new_worktree: None,
            asks: Default::default(),
            focus_under_ask: None,
            add_task: None,
            new_simulator: None,
            commit_message_dialog: None,
            page: None,
            screen_viewers: screen_viewer::ScreenViewers::default(),
            todo_draft: None,
            acting: false,
            empty_focus: cx.focus_handle(),
            agent_picker: None,
            arrange_picker: None,
            status_popover: None,
            driver_redraw: None,
            inserting: None,
            next_id: 0,
            layout: Rc::default(),
            dragging_divider: None,
            float_drag: None,
            pane_drop: None,
            file_tab_drop: None,
            bounds: window.window_bounds(),
            display: Self::display_uuid(window, cx),
            spawned: HashMap::new(),
            emptied: false,
            _bounds_watch: bounds_watch,
            _display_watch: display_watch,
            _activation_watch: activation_watch,
            _visibility_watch: visibility_watch,
            a11y: false,
            _config_watch: config_watch,
            project_watcher,
            slots: None,
            slot_theme: None,
        }
    }

    fn display_uuid(window: &Window, cx: &App) -> Option<String> {
        Some(window.display(cx)?.uuid().ok()?.to_string())
    }

    /// 新窗口：一个 workspace，里面一个终端。`shell` 是启动时在家目录提前拉起的 shell，
    /// 没有时现启动一个。
    pub fn new(shell: Option<Prespawned>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(window, cx);
        this.push_default_workspace(shell, window, cx);
        this
    }

    /// 按存档恢复的窗口；一个 workspace 都没恢复出来时和新窗口一样。
    pub fn restore(saved: SavedWindow, shell: Option<Prespawned>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(window, cx);
        let shell = this.restore_workspaces(saved, shell, window, cx);
        if this.workspaces.is_empty() {
            this.push_default_workspace(shell, window, cx);
        }
        this
    }

    /// 在家目录开一个终端，放进新的 workspace。终端开不起来（比如连不上宿主）时放一个没有标签的
    /// workspace，和关掉最后一个标签时一样等用户新开，不让整个 app 崩掉。
    fn push_default_workspace(&mut self, shell: Option<Prespawned>, window: &mut Window, cx: &mut Context<Self>) {
        let started = match shell {
            Some(shell) => TerminalView::adopt(shell, window, cx),
            None => TerminalView::spawn(&HostId::Local, None, None, None, window, cx),
        };
        let ix = self.workspaces.len();
        match started {
            Ok(view) => {
                self.record_spawn(&view, None);
                let dir = view.read(cx).cwd().or_else(home_dir).unwrap_or_else(|| PathBuf::from("/"));
                self.insert_workspace(ix, dir, None, view, window, cx);
            }
            Err(err) => {
                tracing::error!("failed to start terminal session: {err:#}");
                let dir = home_dir().unwrap_or_else(|| PathBuf::from("/"));
                let id = self.next_id();
                self.workspaces.push(Workspace::new(id, HostId::Local, None, dir));
                self.activate_workspace(ix, window, cx);
            }
        }
    }
}

impl WindowView {
    /// 窗口跟着走的前景色和背景色：有焦点的终端当前的配色，没有终端时按配置。
    /// 只给 `follow_colors` 换主题用，别处画的时候从主题（`cx.theme()`）读。
    fn colors(&self, cx: &mut App) -> (Rgb, Rgb) {
        match self.focused_view() {
            Some(view) => view.update(cx, |view, _| view.colors()),
            None => {
                let config = &cx.global::<AppConfig>().0;
                (config.foreground, config.background)
            }
        }
    }

    /// Git 面板和预览栏里代码用的字体，跟着终端；没有终端时取配置里的第一个。
    fn font_family(&self, cx: &App) -> SharedString {
        match self.focused_view() {
            Some(view) => view.read(cx).font_family(),
            None => sidebar::mono_font(cx),
        }
    }

    fn slots(&mut self, cx: &mut Context<Self>) -> Slots {
        if self.slots.is_none() {
            self.slots = Some(Slots {
                sidebar: Slot::new(Self::render_sidebar_slot, cx),
                titlebar: Slot::new(Self::render_titlebar_slot, cx),
                panel: Slot::new(Self::render_panel_slot, cx),
                status_bar: Slot::new(Self::render_status_bar_slot, cx),
            });
        }
        self.slots.clone().unwrap()
    }

    /// 按窗口的配色 `fg`、`bg` 换上主题（`install_theme`）。
    ///
    /// 窗口的配色跟着有焦点的终端当前的配色走，程序用 OSC 10/11 改了默认色、配置改了调色板时没有谁
    /// 通知缓存的几块（连同 `cached_views`），它们会停在旧颜色上：主题一变就叫它们重画。这时正在画窗口，
    /// 画的时候发的通知不会再要一帧，所以等这一帧画完再通知。
    fn follow_colors(&mut self, fg: Rgb, bg: Rgb, window: &Window, cx: &mut Context<Self>) {
        let theme = install_theme(fg, bg, cx);
        if self.slot_theme.as_ref() == Some(&theme) {
            return;
        }
        titlebar::match_appearance(window, &theme);
        self.slot_theme = Some(theme);
        if let Some(slots) = self.slots.clone() {
            cx.defer(move |cx| slots.notify_all(cx));
        }
        let views = self.cached_views();
        cx.defer(move |cx| {
            for id in views {
                cx.notify(id);
            }
        });
    }

    /// 自己缓存、不跟着窗口重画的整页和浮层视图（`Slot` 之外）：配色或界面配置变了要逐个叫它们重画。
    fn cached_views(&self) -> Vec<EntityId> {
        let page = match &self.page {
            Some(Page::Kanban(board)) => Some(board.view.entity_id()),
            Some(Page::Mobile(page)) => Some(page.view.entity_id()),
            Some(Page::Containers(page)) => Some(page.view.entity_id()),
            Some(Page::Review(page)) => Some(page.view.entity_id()),
            Some(Page::Onboarding(page)) => Some(page.view.entity_id()),
            Some(Page::Settings(_)) | None => None,
        };
        let screens = self.screen_viewers.views().map(Entity::entity_id);
        page.into_iter().chain(screens).chain([self.preview.entity_id()]).collect()
    }

    fn render_sidebar_slot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.render_sidebar(window, cx).into_any_element()
    }

    fn render_titlebar_slot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if cards(cx) { self.render_cards_titlebar(window, cx) } else { self.render_classic_titlebar(window, cx) }
    }

    fn render_panel_slot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let width = self.right_panel_widths(f32::from(window.viewport_size().width)).panel;
        self.render_side_panel(width, window, cx).unwrap_or_else(|| Empty.into_any_element())
    }

    fn render_status_bar_slot(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.render_status_bar(cx).into_any_element()
    }
}

/// 缓存的视图按给出的样式排版、不量里面的内容，所以这里给的尺寸要和这一块原本的一样。
fn column_slot(slot: &Entity<Slot>, width: f32, window: &Window, cx: &App) -> AnyElement {
    cached_slot(slot, StyleRefinement::default().flex_none().w(px(width)).h_full(), window, cx)
}

fn row_slot(slot: &Entity<Slot>, height: f32, window: &Window, cx: &App) -> AnyElement {
    cached_slot(slot, StyleRefinement::default().flex_none().w_full().h(px(height)), window, cx)
}

/// 按 `style` 在父元素里占地方，后面紧跟着画这一块的转圈（`Slot::spinners`）。
///
/// shortcut: Windows 上一律不缓存，GPUI 照搬上一帧时不重放拖窗口的区域（`window_control_area`），
/// 标题栏和侧栏就拖不动窗口；GPUI 重放它以后去掉
fn cached_slot(slot: &Entity<Slot>, style: StyleRefinement, window: &Window, cx: &App) -> AnyElement {
    let mut wrapper = div();
    wrapper.style().refine(&style);
    let content = if cfg!(windows) { slot.clone().into_any_element() } else { cached_page(slot.clone(), window) };
    wrapper.child(content).child(slot.read(cx).spinners.overlay()).into_any_element()
}

/// 自己写满宽高的视图（整页、`Slot`、分屏里的终端）。缓存：窗口跟着终端输出几乎每帧都重画，这个视图只在
/// 自己的状态变了时重画。辅助工具开着时不缓存：照搬上一帧时跳过 prepaint，报给辅助工具的节点就丢了。
fn cached_page<V: Render>(view: Entity<V>, window: &Window) -> AnyElement {
    if window.is_a11y_active() {
        view.into_any_element()
    } else {
        view.cached(StyleRefinement::default().size_full()).into_any_element()
    }
}

/// 经典样式下标题栏画不画、两头给红绿灯和面板开关让出多宽，画主体和画标题栏时都要。
struct ClassicTitlebar {
    fullscreen: bool,
    show_tabs: bool,
    shown: bool,
    left_inset: f32,
    right_column: bool,
    right_inset: f32,
}

impl MenuHost for WindowView {
    fn menu_slot(&mut self) -> &mut Option<Menu> {
        &mut self.menu
    }

    fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }

    fn menu_label(&self) -> SharedString {
        let key = match self.dropdown {
            _ if self.new_worktree.is_some() => "worktree.title",
            _ if self.commit_message_dialog.is_some() => "git.ai_message.title",
            _ if !self.dropdown_open() => "a11y.context_menu",
            Dropdown::Tasks => "tooltip.tasks",
            Dropdown::Simulators => "simulators.title",
            Dropdown::NewTab => "menu.new_tab",
            Dropdown::More => "tooltip.more",
            Dropdown::WorkspaceHost => "workspace.host",
        };
        rust_i18n::t!(key).into_owned().into()
    }
}

impl WindowView {
    /// 挂在按钮 `under` 下面的菜单开着。
    fn dropdown_shown(&self, under: Dropdown) -> bool {
        self.dropdown == under && self.dropdown_open()
    }

    /// 在按钮 `under` 下面弹出菜单，记下挂在哪个按钮下面，按钮据此画成开着的样子、把菜单画在自己下面。
    fn show_dropdown(
        &mut self,
        under: Dropdown,
        items: Vec<Option<crate::ui::menu::MenuItem>>,
        target: FocusHandle,
        select_after: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.open_dropdown(items, target, select_after, cx);
        self.dropdown = under;
    }

    /// `title` 那一行、那个标签的右键菜单给辅助工具开的按钮，`open` 在给它的位置弹出菜单。AccessKit 不把系统的
    /// 「显示菜单」动作交给界面，右键又只有鼠标按得到，所以另摆一个节点。不画东西，也不接鼠标；只占父元素
    /// 最底下一条，辅助工具按位置查时查到的仍是父元素。
    fn context_menu_button(
        title: &str,
        cx: &mut Context<Self>,
        open: impl Fn(&mut Self, Point<Pixels>, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let anchor = MenuAnchors::default();
        div()
            .id("context-menu")
            .role(Role::Button)
            .aria_label(crate::i18n::action_for(&rust_i18n::t!("a11y.show_menu"), title))
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .h(px(1.))
            .child(anchor.track("row"))
            .on_a11y_press(cx.entity().downgrade(), move |this, window, cx| {
                open(this, anchor.below("row", window), window, cx);
            })
    }
}

/// 盖在终端区上的整页，同一时刻至多开着一个；换成别的页之前先按各自的规矩收起（`drop_settings`、
/// `leave_mobile`、`leave_todo_page`）。占满内容区的远程桌面另由 `ScreenViewers` 记着。
enum Page {
    /// 设置页，盖住整个窗口。
    Settings(settings_page::SettingsPage),
    /// 配对设备页，盖住标签和分屏。
    Mobile(mobile_page::OpenMobile),
    /// 看板，盖住标签和分屏；新建、编辑任务和定时的对话框也在它身上。
    Kanban(kanban::OpenKanban),
    /// 容器页，盖住标签和分屏。
    Containers(containers::OpenContainers),
    /// 看改动并提交的页，只盖住终端区，标题栏和右侧面板照旧。
    Review(review::OpenReview),
    /// 首次启动的引导页，盖住标签和分屏。
    Onboarding(onboarding::OpenOnboarding),
}

impl WindowView {
    fn settings_page(&self) -> Option<&settings_page::SettingsPage> {
        match &self.page {
            Some(Page::Settings(page)) => Some(page),
            _ => None,
        }
    }

    fn mobile_page(&self) -> Option<&mobile_page::OpenMobile> {
        match &self.page {
            Some(Page::Mobile(page)) => Some(page),
            _ => None,
        }
    }

    fn kanban_page(&self) -> Option<&kanban::OpenKanban> {
        match &self.page {
            Some(Page::Kanban(board)) => Some(board),
            _ => None,
        }
    }

    fn review_page(&self) -> Option<&review::OpenReview> {
        match &self.page {
            Some(Page::Review(page)) => Some(page),
            _ => None,
        }
    }

    fn onboarding_page(&self) -> Option<&onboarding::OpenOnboarding> {
        match &self.page {
            Some(Page::Onboarding(page)) => Some(page),
            _ => None,
        }
    }

    /// 收起盖着终端区的看板、容器页、配对设备页、Review 页、引导页和占满内容区的远程桌面，露出标签和分屏（设置页不动）：
    /// 看板写到一半的新建任务先收起来留着，配对设备页改了的电脑名先写回；看板开着别的对话框、不让走时什么都不收，
    /// 返回假。引导页收起并记成走完，后台转来的事（`onboarding::in_background`）里不收：标签里的程序退出、
    /// `runode open --focus` 这些也走到这里，不能替用户关掉引导页。
    fn leave_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.leave_todo_page(window, cx) {
            return false;
        }
        self.leave_mobile(cx);
        if !onboarding::in_background() {
            self.leave_onboarding(cx);
        }
        self.drop_kanban();
        self.drop_containers();
        self.drop_review();
        self.leave_screen_page(window, cx);
        true
    }

    /// 开着的是看板时收起它，不动焦点；之前开着时返回真。
    fn drop_kanban(&mut self) -> bool {
        self.page.take_if(|page| matches!(page, Page::Kanban(_))).is_some()
    }
}

impl Focusable for WindowView {
    /// 开着设置页、配对设备页、看板、容器页、Review 页、引导页时是它，文件在最前（盖着终端区，或停靠着、是当前的那边）时是预览；否则是有焦点的终端，当前
    /// workspace 里没有终端时是窗口自己的。
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.page {
            Some(Page::Settings(page)) => return page.view.focus_handle(cx),
            Some(Page::Mobile(page)) => return page.view.focus_handle(cx),
            Some(Page::Kanban(board)) => return board.view.focus_handle(cx),
            Some(Page::Containers(page)) => return page.view.focus_handle(cx),
            Some(Page::Review(page)) => return page.view.focus_handle(cx),
            Some(Page::Onboarding(page)) => return page.view.focus_handle(cx),
            None => {}
        }
        if let Some(focus) = self.docked_screen_focus(cx) {
            return focus;
        }
        if self.preview_current(cx) {
            return self.preview.read(cx).focus_handle(cx);
        }
        match self.focused_view() {
            Some(view) => view.focus_handle(cx),
            None => self.empty_focus.clone(),
        }
    }
}

impl Render for WindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 界面的字号和跟着字号变的长度都按 rem 写（`ui::font_size`），rem 就是配置的界面字号。
        window.set_rem_size(crate::ui::font_size::rem_size(cx));
        self.focus_menu(window, cx);
        // 看不见的窗口里终端留不留屏幕，要看辅助工具开没开。
        let a11y = window.is_a11y_active();
        if self.a11y != a11y {
            self.a11y = a11y;
            cx.defer_in(window, |this, window, cx| this.sync_visibility(window, cx));
        }
        // 拖动一结束 GPUI 就重画窗口；放在别处或取消时没人清的落点在这里清掉。
        if !cx.has_active_drag() {
            self.pane_drop = None;
            self.file_tab_drop = None;
        }
        let (fg, bg) = self.colors(cx);
        self.follow_colors(fg, bg, window, cx);
        self.begin_screen_frame();
        // 主题刚按这个窗口的配色换上，下面都从它读。
        let theme = cx.theme().clone();
        let framed = if cards(cx) { theme.frame } else { theme.background };
        let (base, body) = if let Some(page) = self.settings_page() {
            (theme.background, vec![page.view.clone().into_any_element()])
        } else if self.mobile_page().is_some() {
            (framed, self.render_mobile_body(window, cx))
        } else if self.onboarding_page().is_some() {
            (framed, self.render_onboarding_body(window, cx))
        } else if self.kanban_page().is_some() {
            (framed, self.render_todo_body(window, cx))
        } else if self.containers_page().is_some() {
            (framed, self.render_containers_body(window, cx))
        } else if self.screen_docked() {
            (if cards(cx) { theme.frame } else { theme.background }, self.render_screen_body(window, cx))
        } else if cards(cx) {
            (theme.frame, self.render_cards_body(window, cx))
        } else {
            (theme.background, self.render_classic_body(window, cx))
        };
        let window_controls = titlebar::window_controls(window, cx);
        let resize_edges = titlebar::resize_edges(window);
        let drag = self.dragging_divider.map(|divider| self.render_divider_drag(divider, cx));
        let menu = self.render_context_menu(window, cx);
        let agent_picker = self.render_agent_picker(window, cx);
        let arrange_picker = self.render_arrange_picker(cx);
        let branch_picker = self.render_branch_picker(cx);
        let new_workspace = self.render_new_workspace(window, cx);
        let new_worktree = self.render_new_worktree(cx);
        let ask = self.render_ask(cx);
        let add_task = self.render_add_task(cx);
        let commit_message_dialog = self.render_commit_message_dialog(cx);
        let todo_dialog = self.todo_dialog(cx);
        let asking = ask.is_some();
        let status_bar = (self.settings_page().is_none() && self.onboarding_page().is_none() && status_bar::shown(cx))
            .then(|| row_slot(&self.slots(cx).status_bar, status_bar::STATUS_BAR_HEIGHT, window, cx));
        // 这几个浮层挡住了后面的界面，开着时后面的不报给辅助工具。
        let modal = agent_picker.is_some()
            || arrange_picker.is_some()
            || branch_picker.is_some()
            || new_workspace.is_some()
            || new_worktree.is_some()
            || ask.is_some()
            || add_task.is_some()
            || self.new_simulator.is_some()
            || commit_message_dialog.is_some()
            || todo_dialog.is_some();
        let floating_screens = self.render_floating_screens(window, cx);
        let floating_screens = (!floating_screens.is_empty()).then(|| {
            div()
                .id("screen-float-layer")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .aria_hidden(modal)
                .children(floating_screens)
        });
        let screen_drag = self.render_screen_drag(cx);
        let float_drag = self.render_float_drag(cx);
        // 状态栏的浮层不拿焦点，挡住后面的对话框一开就收起，免得叠在对话框上面。状态栏是缓存的视图，等这一帧
        // 画完再通知。
        if modal && self.status_popover.take().is_some() {
            let this = cx.entity().downgrade();
            cx.defer(move |cx| {
                this.update(cx, |_, cx| cx.notify()).ok();
            });
        }
        crate::ui::font::apply(div(), cx)
            .id("window")
            .key_context("Window")
            // 状态栏的浮层开着时 Esc 关掉它，不再传给焦点所在的终端。
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.status_popover.is_some() && is_dismiss_key(&event.keystroke) {
                    this.status_popover = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_action(Self::act(cx, Self::new_tab))
            .on_action(Self::act(cx, Self::new_agent_tab))
            .on_action(Self::act(cx, Self::new_shell_tab))
            .on_action(Self::act(cx, Self::close_tab))
            .on_action(Self::act(cx, Self::close_other_tabs))
            .on_action(Self::act(cx, Self::close_tabs_to_right))
            .on_action(Self::act(cx, Self::next_tab))
            .on_action(Self::act(cx, Self::previous_tab))
            .on_action(Self::act(cx, Self::select_tab))
            .on_action(Self::act(cx, Self::select_last_tab))
            .on_action(Self::act(cx, Self::new_split_right))
            .on_action(Self::act(cx, Self::new_split_down))
            // 设置页、看板、容器页、配对设备页、Review 页、引导页开着时关分屏的动作（菜单里的「关闭」）只收起它，不关它盖着的分屏；
            // 看板的对话框开着时不理；`modal_dialog_open` 时也不理，免得关掉对话框底下的页或分屏。
            .on_action(cx.listener(|this, action, window, cx| match &this.page {
                _ if this.modal_dialog_open() => {}
                Some(Page::Settings(_)) => this.close_settings(window, cx),
                Some(Page::Kanban(_)) => {
                    if this.leave_todo_page(window, cx) {
                        this.close_kanban(window, cx);
                    }
                }
                Some(Page::Mobile(_)) => this.close_mobile(window, cx),
                Some(Page::Containers(_)) => this.close_containers(window, cx),
                Some(Page::Review(_)) => this.close_review(window, cx),
                Some(Page::Onboarding(_)) => this.close_onboarding(window, cx),
                None => {
                    if !this.close_screen_for_pane(window, cx) {
                        this.close_pane(action, window, cx);
                    }
                }
            }))
            .on_action(Self::act(cx, Self::focus_next_pane))
            .on_action(Self::act(cx, Self::focus_previous_pane))
            .on_action(Self::act(cx, Self::focus_pane))
            .on_action(Self::act(cx, Self::resize_pane))
            .on_action(Self::act(cx, Self::equalize_panes))
            .on_action(Self::act(cx, Self::toggle_pane_zoom))
            .on_action(Self::act(cx, Self::toggle_pane_fold))
            .on_action(Self::act(cx, Self::toggle_pane_float))
            .on_action(Self::act(cx, Self::move_pane_to_window))
            .on_action(Self::act(cx, Self::swap_pane))
            .on_action(Self::act(cx, Self::move_pane_to_new_tab))
            .on_action(Self::act(cx, Self::new_workspace))
            .on_action(Self::act(cx, Self::close_workspace))
            .on_action(Self::act(cx, Self::rename_workspace))
            .on_action(Self::act(cx, Self::change_project_icon))
            .on_action(Self::act(cx, Self::reset_project_icon))
            .on_action(Self::act(cx, Self::next_workspace))
            .on_action(Self::act(cx, Self::previous_workspace))
            .on_action(Self::act(cx, Self::select_workspace))
            .on_action(Self::act(cx, Self::select_last_workspace))
            .on_action(Self::act(cx, Self::toggle_sidebar))
            .on_action(Self::act(cx, Self::toggle_git))
            .on_action(Self::act(cx, Self::toggle_status_item))
            .on_action(Self::act(cx, Self::run_task))
            .on_action(Self::act(cx, Self::install_skill))
            // 这里没绑时要交给别的绑定，不经 `act`：它在对话框开着时把键吞掉。
            .on_action(cx.listener(Self::run_task_key))
            .on_action(Self::act(cx, Self::add_task))
            .on_action(Self::act(cx, Self::toggle_tasks))
            .on_action(Self::act(cx, Self::toggle_task_group))
            .on_action(Self::act(cx, Self::delete_task))
            .on_action(Self::act(cx, Self::edit_task))
            .on_action(Self::act(cx, Self::bind_task))
            .on_action(Self::act(cx, Self::toggle_status_bar))
            // 侧栏按着切换 workspace 的修饰键或 ⌘ 时才显示快捷键提示，按下、松开都要重画。挂在根上：修饰键的事件
            // 只沿焦点所在的路径传，侧栏不在这条路上。
            .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
            .on_action(Self::act(cx, Self::toggle_files))
            .on_action(Self::act(cx, Self::toggle_github_actions))
            .on_action(Self::act(cx, Self::goto_agent))
            .on_action(Self::act(cx, Self::next_agent))
            // 不经 `act`：看板的对话框开着时由它们自己不理。
            .on_action(cx.listener(Self::toggle_kanban))
            .on_action(Self::act(cx, Self::toggle_remote_desktop))
            .on_action(Self::act(cx, Self::toggle_simulators))
            .on_action(Self::act(cx, Self::open_simulator))
            .on_action(Self::act(cx, Self::shut_down_simulator))
            .on_action(Self::act(cx, Self::delete_simulator))
            .on_action(Self::act(cx, Self::new_simulator))
            .on_action(Self::act(cx, Self::toggle_containers))
            .on_action(cx.listener(Self::toggle_schedules))
            .on_action(Self::act(cx, Self::new_todo))
            .on_action(Self::act(cx, Self::arrange_panes))
            // 写提交说明对话框里 agent 菜单的项派发到窗口的焦点上。
            .on_action(cx.listener(Self::select_commit_agent))
            // 终端和新建对话框没接住的拖放落到这里：侧栏收着时拖到标题栏、空 workspace 上也能开。
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, window, cx| {
                this.open_paths(dropped.paths().to_vec(), false, window, cx);
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(base)
            .child(
                div()
                    .id("window-content")
                    .aria_hidden(modal)
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(div().relative().flex_1().min_h_0().flex().children(body))
                    .children(status_bar),
            )
            .children(floating_screens)
            .children(screen_drag)
            .children(float_drag)
            .children(window_controls)
            .children(resize_edges)
            .children(drag)
            .children(menu)
            .children(agent_picker)
            .children(arrange_picker)
            .children(branch_picker)
            // 询问框叠在别的对话框上时（新建工作区连主机要口令），下面的对话框不报给辅助工具。
            .children(new_workspace.map(|dialog| dialog.aria_hidden(asking)))
            .children(new_worktree.map(|dialog| dialog.aria_hidden(asking)))
            .children(add_task.map(|dialog| dialog.aria_hidden(asking)))
            .children(commit_message_dialog.map(|dialog| dialog.aria_hidden(asking)))
            .children(todo_dialog)
            .children(self.new_simulator.as_ref().map(|dialog| {
                div().id("new-simulator").absolute().inset_0().aria_hidden(asking).child(dialog.view.clone())
            }))
            .children(ask)
    }
}

/// 终端区的各个分屏；被在最前的文件预览盖住（`covered`）时不报给辅助工具，不然辅助工具照样读得到、按得到
/// 底下的终端。
fn covered_panes(panes: AnyElement, covered: bool) -> Stateful<Div> {
    div().id("panes").size_full().aria_hidden(covered).child(panes)
}

/// 系统交来打开的一批批文件和文件夹（「打开方式」、拖到程序坞图标上）在最前面的窗口里打开。
pub fn serve_open_paths(mut batches: futures::channel::mpsc::UnboundedReceiver<Vec<PathBuf>>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(paths) = futures::StreamExt::next(&mut batches).await {
            cx.update(|cx| {
                if !open_in_front(paths, cx) {
                    tracing::warn!("no window to open the files handed over by the system in");
                }
            });
        }
    })
    .detach();
}

/// 把最前面的窗口提到前面，在里面打开本机的 `paths`；没有窗口时为假。
fn open_in_front(paths: Vec<PathBuf>, cx: &mut App) -> bool {
    front_window(cx).is_some_and(|handle| {
        handle
            .update(cx, |view, window, cx| {
                window.activate_window();
                view.open_paths(paths, true, window, cx);
            })
            .is_ok()
    })
}

impl WindowView {
    /// 打开本机的 `paths`：文件夹各开一个 workspace，已经开着的就切过去；文件在当前 workspace 的预览栏里开成
    /// 固定标签，`to_owner` 时先切到目录包着它的本机 workspace。当前 workspace 不在本机时文件不开。
    fn open_paths(&mut self, paths: Vec<PathBuf>, to_owner: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.leave_todo_page(window, cx) {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let (dirs, files) = model::sort_paths(paths).await;
            this.update_in(cx, |this, window, cx| {
                if (dirs.is_empty() && files.is_empty()) || this.dialog_open(cx) {
                    return;
                }
                this.close_settings(window, cx);
                for dir in dirs {
                    this.open_workspace(dir, None, window, cx);
                }
                for (path, real) in files {
                    let local = this.workspaces.iter().enumerate().filter(|(_, workspace)| workspace.host.is_local());
                    let owner = to_owner
                        .then(|| model::innermost(local.map(|(ix, workspace)| (ix, workspace.real_dir())), &real))
                        .flatten();
                    if let Some(ix) = owner
                        && ix != this.active
                    {
                        this.activate_workspace(ix, window, cx);
                    }
                    if this.workspace().host.is_local() {
                        this.open_preview(&path, true, cx);
                        // 焦点落到刚切过来的终端上，预览会退到它后面。
                        window.focus(&this.preview.focus_handle(cx), cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// 经典样式下标题栏画不画、两头让出多宽。
    fn classic_titlebar(&self, window: &Window, cx: &App) -> ClassicTitlebar {
        let fullscreen = window.is_fullscreen();
        // 有文件标签时总要画标签条，文件标签只在这里显示。
        let show_tabs =
            self.workspace().tabs.len() > 1 || self.preview.read(cx).file_tab_count(self.workspace().id) > 0;
        // 标题栏透明后内容铺到红绿灯下面，顶部这条要能拖动窗口、双击缩放。红绿灯和侧栏开关
        // 落在侧栏上时标题栏不用让位；全屏又只有一个标签时不留这一条，侧栏也收着时开关没有地方放，不画。
        let shown = !fullscreen || show_tabs;
        let left_inset = if self.sidebar_visible() { 0. } else { sidebar::sidebar_toggle_inset(fullscreen) };
        // 右侧面板的开关按钮：右侧面板收着时落在标题栏右端，标题栏给它让位；打开着时落在
        // 面板顶上。全屏又只有一个标签、右侧面板也收着时没有地方放，不画。
        let right_column = self.workspace().panel.is_some();
        let right_inset = if shown && !right_column {
            self.panel_toggles_inset(cx) + titlebar::window_controls_width(window)
        } else {
            0.
        };
        ClassicTitlebar { fullscreen, show_tabs, shown, left_inset, right_column, right_inset }
    }

    /// 经典样式：终端铺满窗口，侧栏、标题栏和右侧面板之间一条细线；只有一个标签时标题栏只写标题。
    fn render_classic_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let slots = self.slots(cx);
        let ClassicTitlebar { fullscreen, shown: titlebar_shown, right_column, show_tabs, .. } =
            self.classic_titlebar(window, cx);
        // 只剩一个标签时不画新建标签按钮，挂在它下面的菜单也关掉，不然菜单看不见却还拿着焦点。
        if !show_tabs && self.new_tab_menu_open() {
            cx.defer_in(window, |this, window, cx| this.close_menu(window, cx));
        }
        let panes = self.render_panes(window, cx);
        let sidebar = self.sidebar_visible().then(|| column_slot(&slots.sidebar, self.sidebar_width(), window, cx));
        let sidebar_toggle = (titlebar_shown || sidebar.is_some()).then(|| self.render_sidebar_toggle(fullscreen, cx));
        let sidebar_width = if sidebar.is_some() { self.sidebar_width() } else { 0. };
        let sidebar_handle = sidebar.is_some().then(|| self.render_sidebar_handle(cx));
        let widths = self.right_panel_widths(f32::from(window.viewport_size().width));
        let area_width = f32::from(window.viewport_size().width) - sidebar_width - widths.panel;
        let area = self.render_terminal_area(panes, area_width, 1., window, cx);
        let panel =
            self.workspace().panel.is_some().then(|| self.render_right_column(&slots.panel, widths.panel, window, cx));
        let right_handle =
            self.workspace().panel.is_some().then(|| self.render_right_handle(Divider::Panel, widths.panel, cx));
        let panel_toggles = (titlebar_shown || right_column).then(|| {
            self.render_panel_toggles(window, cx)
                .absolute()
                .top_0()
                .h(px(TITLEBAR_HEIGHT))
                .right(px(project::TOGGLE_MARGIN + titlebar::window_controls_width(window)))
        });
        let titlebar = titlebar_shown.then(|| row_slot(&slots.titlebar, TITLEBAR_HEIGHT, window, cx));
        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .children(titlebar)
            .child(div().relative().flex_1().min_h_0().child(area));
        let mut body: Vec<AnyElement> = Vec::new();
        body.extend(sidebar);
        body.push(main.into_any_element());
        body.extend(panel);
        body.extend(sidebar_handle.map(IntoElement::into_any_element));
        body.extend(right_handle.map(IntoElement::into_any_element));
        body.extend(sidebar_toggle.map(IntoElement::into_any_element));
        body.extend(panel_toggles.map(IntoElement::into_any_element));
        body
    }

    /// 标题栏的根元素：空白处能拖动窗口，文件标签（没落在别的文件标签上）拖回来时停靠着的预览改回盖住终端区。
    fn titlebar_shell(cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("titlebar")
            .w_full()
            .h(px(TITLEBAR_HEIGHT))
            .flex_none()
            .flex()
            .text_size(FontSize::Body)
            .on_mouse_down(MouseButton::Left, drag_window)
            .on_drop(cx.listener(|this, dragged: &titlebar::DraggedFileTab, window, cx| {
                this.undock_preview(dragged.ix, window, cx);
            }))
    }

    /// 经典样式的标题栏：多个标签时是标签条和新建标签按钮，只有一个时居中写标题。
    fn render_classic_titlebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ClassicTitlebar { show_tabs, left_inset, right_inset, .. } = self.classic_titlebar(window, cx);
        let tab_count = self.titlebar_tab_count(cx);
        let sidebar_width = if self.sidebar_visible() { self.sidebar_width() } else { 0. };
        let widths = self.right_panel_widths(f32::from(window.viewport_size().width));
        let tabs: Vec<_> = if show_tabs {
            // 标签平分标题栏除去两头的宽度，限制在 `TAB_MIN_WIDTH` 到 `TAB_MAX_WIDTH` 之间，
            // 挤不下就让标签条滚动；拖动时的预览也照这个宽度画。
            let tab_width = ((window.viewport_size().width
                - px(sidebar_width + left_inset + NEW_TAB_BUTTON_WIDTH + right_inset + widths.total()))
                / tab_count as f32)
                .clamp(px(TAB_MIN_WIDTH), px(TAB_MAX_WIDTH));
            // 标签条只占标签本身的宽度，新建标签按钮紧跟在后面，剩下的空白留给拖动窗口。
            let strip = div()
                .id("tabs")
                .role(Role::TabList)
                .flex_initial()
                .min_w_0()
                .h_full()
                .flex()
                .overflow_x_scroll()
                .track_scroll(&self.workspace().tab_scroll)
                .children(self.render_tabs(tab_width, false, cx));
            let inset = div()
                .id("panel-toggles-inset")
                .flex_none()
                .w(px(right_inset))
                .h_full()
                .when(right_inset > 0., |inset| inset.border_l_1().border_color(cx.theme().border));
            let spacer = div().id("tabs-spacer").flex_1().h_full().window_control_area(WindowControlArea::Drag);
            vec![
                strip.into_any_element(),
                self.render_new_tab_button(window, cx).into_any_element(),
                spacer.into_any_element(),
                inset.into_any_element(),
            ]
        } else {
            // 只有一个标签时标题居中画在侧栏和右侧面板之间；两头让出的宽度取大的那个，
            // 没有侧栏和右侧面板时标题在整个窗口里居中。没有标签时标题是 workspace 的名字。
            let title = match self.focused_view() {
                Some(view) => SharedString::from(view.read(cx).title().to_owned()),
                None => self.workspace().name.clone(),
            };
            let mark = self.tab().and_then(|tab| tab.mark(cx));
            let inset = left_inset.max(right_inset);
            vec![
                div()
                    .id("window-title")
                    .role(Role::Heading)
                    .aria_label(title.clone())
                    .when_some(mark, |el, mark| el.aria_description(mark.describe()))
                    .window_control_area(WindowControlArea::Drag)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pl(px(inset - left_inset))
                    .pr(px(inset))
                    .flex()
                    .text_color(cx.theme().muted_foreground)
                    .child(titled(title, mark, "window-agent", false, cx).flex_1())
                    .into_any_element(),
            ]
        };
        Self::titlebar_shell(cx)
            // 给红绿灯和侧栏开关让出的位置；后面跟着标签时右边画一条分隔线，和新建标签按钮
            // 左边那条对称。
            .child(
                div()
                    .window_control_area(WindowControlArea::Drag)
                    .flex_none()
                    .w(px(left_inset))
                    .h_full()
                    .when(show_tabs && left_inset > 0., |inset| inset.border_r_1().border_color(cx.theme().border)),
            )
            .children(tabs)
            .into_any_element()
    }

    /// 卡片样式：窗口底色是比终端深一档的外框，分屏和右侧面板各是一张圆角卡片，卡片之间和卡片
    /// 到窗口边留出 `CARD_GAP`。标题栏横跨侧栏以外的整个宽度：左边是这台机器，中间是胶囊样式的
    /// 标签（只有一个标签时也画），右边是新建标签和右侧面板的开关。
    fn render_cards_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let slots = self.slots(cx);
        let fullscreen = window.is_fullscreen();
        let viewport = f32::from(window.viewport_size().width);
        let panes = self.render_panes(window, cx);
        let sidebar = self.sidebar_visible().then(|| column_slot(&slots.sidebar, self.sidebar_width(), window, cx));
        let sidebar_toggle = self.render_sidebar_toggle(fullscreen, cx);
        let sidebar_width = if sidebar.is_some() { self.sidebar_width() } else { 0. };
        let sidebar_handle = sidebar.is_some().then(|| self.render_sidebar_handle(cx));
        let widths = self.right_panel_widths(viewport);
        // 终端区的宽度：除去侧栏、两边的空隙和右侧面板。
        let panel = if self.workspace().panel.is_some() { widths.panel + CARD_GAP } else { 0. };
        let area =
            self.render_terminal_area(panes, viewport - sidebar_width - 2. * CARD_GAP - panel, CARD_GAP, window, cx);
        let panel =
            self.workspace().panel.is_some().then(|| self.render_right_column(&slots.panel, widths.panel, window, cx));
        let right_handle = self.workspace().panel.is_some().then(|| {
            let right = self.right_divider_offset(widths, true);
            self.render_right_handle(Divider::Panel, right, cx)
        });
        let titlebar = row_slot(&slots.titlebar, TITLEBAR_HEIGHT, window, cx);
        let content = div()
            .flex_1()
            .min_h_0()
            .flex()
            .gap(px(CARD_GAP))
            .pl(px(CARD_GAP))
            .pr(px(CARD_GAP))
            // 状态栏的文字上下本就留着空，再垫 `CARD_GAP` 会让卡片和状态栏离得比状态栏到窗口底边远。
            .when(!status_bar::shown(cx), |content| content.pb(px(CARD_GAP)))
            .child(div().relative().flex_1().min_w_0().h_full().child(area))
            .children(panel);
        let main = div().flex_1().min_w_0().h_full().flex().flex_col().child(titlebar).child(content);
        let mut body: Vec<AnyElement> = Vec::new();
        body.extend(sidebar);
        body.push(main.into_any_element());
        body.extend(sidebar_handle.map(IntoElement::into_any_element));
        body.extend(right_handle.map(IntoElement::into_any_element));
        body.push(sidebar_toggle.into_any_element());
        body
    }

    /// 卡片样式的标题栏：左边给侧栏开关让位，中间是胶囊样式的标签条，右边是新建标签和右侧面板的开关。
    fn render_cards_titlebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let viewport = f32::from(window.viewport_size().width);
        let tab_count = self.titlebar_tab_count(cx);
        let sidebar_visible = self.sidebar_visible();
        let left_inset = if sidebar_visible { CARD_GAP } else { sidebar::sidebar_toggle_inset(window.is_fullscreen()) };
        let sidebar_width = if sidebar_visible { self.sidebar_width() } else { 0. };
        // 标签平分标题栏除去两头的宽度（右侧面板在标题栏下面，不占它的宽度），连同标签间的空隙一起
        // 扣掉，限制在 `TAB_MIN_WIDTH` 到 `TAB_MAX_WIDTH` 之间，挤不下就让标签条滚动；拖动时的预览也照
        // 这个宽度画。
        let fixed = sidebar_width
            + left_inset
            + NEW_TAB_BUTTON_WIDTH
            + self.panel_toggles_inset(cx)
            + titlebar::window_controls_width(window);
        let tab_count_f = tab_count.max(1) as f32;
        let tab_width =
            px(((viewport - fixed - TAB_GAP * (tab_count_f - 1.)) / tab_count_f).clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH));
        let workspace = self.workspace().id;
        let drop_bg = cx.theme().ring.opacity(0.12);
        let strip = div()
            .id("tabs")
            .role(Role::TabList)
            .flex_initial()
            .min_w_0()
            .h(px(TAB_TRACK_HEIGHT))
            .gap(px(TAB_GAP))
            .flex()
            .items_center()
            .overflow_x_scroll()
            .track_scroll(&self.workspace().tab_scroll)
            .children(self.render_tabs(tab_width, true, cx));
        Self::titlebar_shell(cx)
            .items_center()
            .pr(px(CARD_GAP + titlebar::window_controls_width(window)))
            // 拖来的分屏放到标签以外的地方：成为排在最后的新标签。
            .drag_over::<pane_move::DraggedPane>(move |style, _, _, _| style.bg(drop_bg))
            .on_drop(cx.listener(move |this, dragged: &pane_move::DraggedPane, window, cx| {
                this.drop_pane_as_tab(dragged.pane, workspace, window, cx);
            }))
            .child(div().flex_none().w(px(left_inset)).h_full().window_control_area(WindowControlArea::Drag))
            .when(tab_count > 0, |titlebar| titlebar.child(strip))
            .child(self.render_new_tab_button_card(window, cx))
            // 标签条只占标签本身的宽度，新建标签按钮紧跟在后面，剩下的空白留给拖动窗口。
            .child(div().flex_1().h_full().window_control_area(WindowControlArea::Drag))
            .child(self.render_panel_toggles(window, cx))
            .into_any_element()
    }
}
