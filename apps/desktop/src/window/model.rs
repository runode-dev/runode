//! 窗口里的数据：workspace、标签和分屏布局，以及 `WindowView` 增删、查找、切换和关闭它们的操作。

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Instant,
};

use gpui::{
    App, Bounds, Context, Entity, EntityId, Focusable, Pixels, ScrollHandle, SharedString, Subscription, Window,
};
use runode_protocol::SessionId;
use runode_types::{
    grid::GridSize,
    pane::{Node, Rect, SplitId},
};

use super::{
    WindowView,
    persist::{self, format},
    project::{Project, SidePanel},
    sidebar::RepoBadge,
};
use crate::WorkspaceId;
use crate::{
    host_client::hosts::HostId,
    terminal_view::{PROVISIONAL_SIZE, SHOW_WAIT, TerminalEvent, TerminalView},
    ui::menu::MenuHost as _,
};

/// 标签的标识，标签挪动位置后不变。
pub(super) type TabId = u64;

pub(super) struct Tab {
    pub(super) id: TabId,
    /// 分屏布局；只有一个终端时是单个叶子。
    pub(super) root: Node<EntityId>,
    /// 这个标签里的终端，以及对它们事件的订阅。
    pub(super) panes: HashMap<EntityId, (Entity<TerminalView>, Subscription)>,
    /// 当前（切走之前最后）获得焦点的终端。
    pub(super) focused: EntityId,
    /// 当前终端放大占满整个标签，其他分屏暂时不画。
    pub(super) zoomed: bool,
    /// 卡片样式下折叠成只剩标题条的分屏；当前分屏照样展开着画。
    pub(super) collapsed: HashSet<EntityId>,
    /// 不在前台时响过铃，切过去后清掉。agent 停下来不算，那由 agent 的标记表示。
    pub(super) bell: bool,
    /// agent 干完了、用户还没看过的分屏；用户看到那个分屏时清掉。
    pub(super) done: HashSet<EntityId>,
    /// 浮在别的分屏上面的终端和它在终端区里的位置（按终端区归一化），从下到上；它们仍在 `root` 里原来的位置上。
    pub(super) floating: Vec<(EntityId, Rect)>,
    /// 浮着的终端里搬进了单独窗口的（`pane_float::popout`）。
    pub(super) popped: HashSet<EntityId>,
}

impl Tab {
    pub(super) fn focused_view(&self) -> &Entity<TerminalView> {
        &self.panes[&self.focused].0
    }
}

/// 上一帧各个终端和分屏节点在窗口里的位置，按方向切换和拖动分隔线时用。
#[derive(Default)]
pub(super) struct PaneLayout {
    pub(super) panes: HashMap<EntityId, Bounds<Pixels>>,
    pub(super) splits: HashMap<SplitId, Bounds<Pixels>>,
    /// 当前标签的终端区，浮着的终端摆在它里面。
    pub(super) area: Option<Bounds<Pixels>>,
    /// 终端区连同停靠在它旁边的预览。
    pub(super) terminals: Option<Bounds<Pixels>>,
    /// 停靠着的预览那一块，上一次停靠时画的；没停靠时不管它。
    pub(super) docked_preview: Option<Bounds<Pixels>>,
}

pub(super) fn home_dir() -> Option<PathBuf> {
    runode_paths::Dirs::from_env().home
}

/// `path` 解开符号链接后的写法，比两个目录是不是同一个用，也拿去开终端、记进工作区（`runode_host::canonicalize`）；
/// 解不开（目录没了）时照原样。
pub(super) fn canonical_dir(path: &Path) -> PathBuf {
    runode_host::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 在单独的线程上算 `dir` 的 `canonical_dir`，算好之前为空：目录在挂死的网络卷、autofs 上时会一直卡着，
/// 不能在界面线程上算，也不占后台线程池。别的主机上的目录在本机查不到，照原样。
pub(super) fn canonical_dir_later(host: &HostId, dir: &Path) -> Arc<OnceLock<PathBuf>> {
    if !host.is_local() {
        return Arc::new(OnceLock::from(dir.to_path_buf()));
    }
    let cell = Arc::new(OnceLock::new());
    let (out, dir) = (cell.clone(), dir.to_path_buf());
    // 起不了线程时一直为空，比的时候照 `dir` 原样比。
    let _ = std::thread::Builder::new().name("canonical-dir".into()).spawn(move || out.set(canonical_dir(&dir)));
    cell
}

/// 在单独的线程上看 `dir` 是不是目录、算它的 `canonical_dir`，等它算完（`fs_probe::off_thread`），
/// 界面线程上要用结果的地方 await 它。起不了线程时当作不是目录，目录照原样。
pub(super) async fn inspect_dir(dir: PathBuf) -> (bool, PathBuf) {
    let fallback = (false, dir.clone());
    crate::fs_probe::off_thread(move || (dir.is_dir(), canonical_dir(&dir)), fallback).await
}

/// 把 `paths` 分成目录和文件（各带规范化后的路径），别的不要；在单独的线程上看（`fs_probe::off_thread`）：
/// 访达里还开着已经断掉的网络卷时，拖出来的东西一看就卡住。起不了线程时当作什么都不是。
pub(super) async fn sort_paths(paths: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<(PathBuf, PathBuf)>) {
    let sort = move || {
        let (dirs, rest): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_dir());
        let files = rest.into_iter().filter(|path| path.is_file());
        (dirs, files.map(|path| (path.clone(), std::fs::canonicalize(&path).unwrap_or(path))).collect())
    };
    crate::fs_probe::off_thread(sort, Default::default()).await
}

/// `dirs`（各带一个标记）里包着 `file` 的目录的标记，一层套一层时取最里面的。
pub(super) fn innermost<'a, T>(dirs: impl Iterator<Item = (T, &'a Path)>, file: &Path) -> Option<T> {
    let around = dirs.filter(|(_, dir)| file.starts_with(dir));
    around.max_by_key(|(_, dir)| dir.components().count()).map(|(mark, _)| mark)
}

/// 组是 `key` 的一项放进列表（各项的组依次是 `keys`）时落在第几个：同一组的要挨在一起。已经有这一组时，
/// `ix` 在组里（含紧跟组尾）就照 `ix`，否则挪到离它近的组头或组尾；还没有时 `ix` 落在两组之间就照 `ix`，
/// 落在别的组中间就接在最后。
pub(super) fn group_slot<T: PartialEq + ?Sized>(keys: &[&T], key: &T, ix: usize) -> usize {
    let ix = ix.min(keys.len());
    match (keys.iter().position(|k| *k == key), keys.iter().rposition(|k| *k == key)) {
        (Some(first), Some(last)) => ix.clamp(first, last + 1),
        _ if ix == 0 || ix == keys.len() || keys[ix - 1] != keys[ix] => ix,
        _ => keys.len(),
    }
}

/// 主机是 `host`、项目是 `project` 的 workspace 放进列表（各 workspace 的主机和项目依次是 `keys`）时落在
/// 第几个：侧栏先按主机、再在主机里按项目分组，按 `group_slot` 先挪进主机的组，再挪进组里项目的那一段。
pub(super) fn workspace_slot(keys: &[(&HostId, &Path)], host: &HostId, project: &Path, ix: usize) -> usize {
    let hosts: Vec<&HostId> = keys.iter().map(|(host, _)| *host).collect();
    let ix = group_slot(&hosts, host, ix);
    let (Some(first), Some(last)) = (hosts.iter().position(|h| *h == host), hosts.iter().rposition(|h| *h == host))
    else {
        return ix;
    };
    let projects: Vec<&Path> = keys[first..=last].iter().map(|(_, project)| *project).collect();
    first + group_slot(&projects, project, ix - first)
}

/// 把 `items` 里满足 `moving` 的那一段挪到满足 `target` 的那一段旁边：原来在它前面的挪到它后面，原来在后面
/// 的挪到前面，两段里各项的先后不变。两段都要各自挨着；有一段没有或是同一段时不动，返回挪没挪。
pub(super) fn move_group<T>(items: &mut Vec<T>, moving: impl Fn(&T) -> bool, target: impl Fn(&T) -> bool) -> bool {
    let (Some(from), Some(to)) = (items.iter().position(&moving), items.iter().position(&target)) else {
        return false;
    };
    if from == to {
        return false;
    }
    let count = items[from..].iter().take_while(|item| moving(item)).count();
    let group: Vec<T> = items.drain(from..from + count).collect();
    let at = if from < to {
        items.iter().rposition(&target).map_or(items.len(), |last| last + 1)
    } else {
        items.iter().position(&target).unwrap_or(0)
    };
    items.splice(at..at, group);
    true
}

/// 新 workspace 的名字：家目录叫 `~`；在 git 仓库里取仓库根的目录名，其余取目录名。
/// 往上找仓库根时不看家目录本身，免得家目录是个管配置文件的仓库时个个都叫用户名。别的主机上的目录在本机
/// 查不到，只取目录名；那边的家目录要连着时才认得出。
pub(super) fn workspace_name(host: &HostId, dir: &Path) -> String {
    let home = if host.is_local() { home_dir() } else { host.home() };
    if home.as_deref() == Some(dir) {
        return "~".into();
    }
    if !host.is_local() {
        return crate::ui::base_name(dir);
    }
    let root =
        dir.ancestors().take_while(|d| Some(*d) != home.as_deref()).find(|d| d.join(".git").exists()).unwrap_or(dir);
    root.file_name().map_or_else(|| dir.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// 上次看 PATH 里有没有某个命令行工具时的 PATH 和结果。
pub(super) type ToolCache = std::cell::RefCell<Option<(Option<std::ffi::OsString>, bool)>>;

/// 一个项目目录，以及在其中打开的一组标签。
pub(super) struct Workspace {
    pub(super) id: WorkspaceId,
    /// 项目和终端在哪台主机上，跟着第一个终端定。
    pub(super) host: HostId,
    /// 侧栏里显示的名字，新建时按目录取，可以改。
    pub(super) name: SharedString,
    /// 项目目录：新终端取不到当前终端的目录时从这里开始。
    pub(super) dir: PathBuf,
    /// `dir` 的 `canonical_dir`，建 workspace 时由 `canonical_dir_later` 算。
    pub(super) canonical: Arc<OnceLock<PathBuf>>,
    /// 侧栏这一行上的当前分支和 GitHub 头像。
    pub(super) repo: RepoBadge,
    /// 所在仓库的共用 git 目录（`project_host::RepoSummary::common_git_dir`），侧栏按它把同一个仓库的工作树
    /// 归到一个项目下；还没问到或不在仓库里时为空。
    pub(super) common_git_dir: Option<PathBuf>,
    /// 可以没有：最后一个关掉后 workspace 留着，显示一个空的标签区，等用户新开。
    pub(super) tabs: Vec<Tab>,
    /// 当前标签；没有标签时为 0。
    pub(super) active: usize,
    /// 标签条的滚动位置，切换标签时把当前标签滚进视野。
    pub(super) tab_scroll: ScrollHandle,
    /// Git 面板和文件树显示的内容。
    pub(super) project: Project,
    /// 右侧面板显示的是文件树、Git 还是 GitHub Actions，收着时为空；每个 workspace 各记一份。
    pub(super) panel: Option<SidePanel>,
    /// 右侧面板上次显示的那一页，标题栏的开关按钮打开它。
    pub(super) last_panel: SidePanel,
    /// GitHub Actions 页里固定到状态栏上的工作流。
    pub(super) pinned_workflows: Vec<format::PinnedWorkflow>,
}

impl Workspace {
    /// 目录是 `dir`、还没有标签的 workspace；`name` 为空时按目录取名。
    pub(super) fn new(id: WorkspaceId, host: HostId, name: Option<String>, dir: PathBuf) -> Self {
        Self {
            id,
            name: name.unwrap_or_else(|| workspace_name(&host, &dir)).into(),
            canonical: canonical_dir_later(&host, &dir),
            host,
            dir,
            repo: RepoBadge::default(),
            common_git_dir: None,
            tabs: Vec::new(),
            active: 0,
            tab_scroll: ScrollHandle::new(),
            project: Project::default(),
            panel: None,
            last_panel: SidePanel::default(),
            pinned_workflows: Vec::new(),
        }
    }

    /// `dir` 解开符号链接后的写法，比两个目录是不是同一个用；后台还没算好时照 `dir` 原样。
    pub(super) fn real_dir(&self) -> &Path {
        self.canonical.get().unwrap_or(&self.dir)
    }

    /// 侧栏把它归在哪个项目下：所在仓库的共用 git 目录，不在仓库里时是自己的目录。
    pub(super) fn project_dir(&self) -> &Path {
        self.common_git_dir.as_deref().unwrap_or(&self.dir)
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// 有标签响过铃，还没切过去看。
    pub(super) fn bell(&self) -> bool {
        self.tabs.iter().any(|tab| tab.bell)
    }

    fn pane_count(&self) -> usize {
        self.tabs.iter().map(|tab| tab.panes.len()).sum()
    }

    /// 拿掉第 `ti` 个标签；拿掉的是当前标签时 `active` 指向右边那个（没有就左边），否则仍指着原来那个。
    pub(super) fn remove_tab(&mut self, ti: usize) -> Tab {
        let tab = self.tabs.remove(ti);
        if ti != self.active {
            self.active = closed_index(self.active, ti);
        } else if self.active > 0 && self.active == self.tabs.len() {
            self.active -= 1;
        }
        tab
    }

    /// 把 `tab` 放在第 `ix` 个位置，不切过去：`active` 仍指着原来那个标签。
    pub(super) fn add_tab(&mut self, ix: usize, tab: Tab) {
        if !self.tabs.is_empty() && ix <= self.active {
            self.active += 1;
        }
        self.tabs.insert(ix, tab);
    }
}

impl WindowView {
    pub(super) fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// 各个 workspace 各个标签里的分屏和它的终端。
    pub(super) fn panes(&self) -> impl Iterator<Item = (EntityId, &Entity<TerminalView>)> {
        self.workspaces
            .iter()
            .flat_map(|workspace| &workspace.tabs)
            .flat_map(|tab| &tab.panes)
            .map(|(pane, (view, _))| (*pane, view))
    }

    /// 接着会话 `id` 的分屏和它的终端。
    pub(super) fn pane_with_session(&self, id: SessionId, cx: &App) -> Option<(EntityId, &Entity<TerminalView>)> {
        self.panes().find(|(_, view)| view.read(cx).session_id() == Some(id))
    }

    pub(super) fn workspace(&self) -> &Workspace {
        &self.workspaces[self.active]
    }

    pub(super) fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.workspaces[self.active]
    }

    /// 窗口里正显示的标签；当前 workspace 里没有标签时为空。
    pub(super) fn tab(&self) -> Option<&Tab> {
        self.workspace().active_tab()
    }

    pub(super) fn tab_mut(&mut self) -> Option<&mut Tab> {
        let workspace = &mut self.workspaces[self.active];
        workspace.tabs.get_mut(workspace.active)
    }

    /// 窗口里有焦点的终端；当前 workspace 里没有标签时为空。
    pub(super) fn focused_view(&self) -> Option<&Entity<TerminalView>> {
        self.tab().map(Tab::focused_view)
    }

    /// 按某个终端的尺寸启动不显示的新终端：显示着的那个，没有时窗口里随便哪个，窗口里一个终端
    /// 都没有时用默认尺寸（新终端一显示出来就按实际尺寸改）。
    pub(super) fn reference_size(&self, cx: &App) -> GridSize {
        self.focused_view()
            .or_else(|| {
                self.workspaces
                    .iter()
                    .flat_map(|w| &w.tabs)
                    .find_map(|tab| tab.panes.values().next())
                    .map(|(view, _)| view)
            })
            .map_or(PROVISIONAL_SIZE, |view| view.read(cx).size())
    }

    pub(super) fn pane_entry(
        &mut self,
        view: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (EntityId, (Entity<TerminalView>, Subscription)) {
        let events = cx.subscribe_in(&view, window, Self::handle_terminal_event);
        (view.entity_id(), (view, events))
    }

    /// 记下刚开出来的终端从哪个目录开始，`start` 为空表示家目录。
    pub(super) fn record_spawn(&mut self, view: &Entity<TerminalView>, start: Option<&Path>) {
        self.spawned.retain(|_, (at, _)| at.elapsed() < persist::SHELL_STARTUP);
        let start = start.map(Path::to_path_buf).or_else(home_dir);
        self.spawned.insert(view.entity_id(), (Instant::now(), start));
    }

    /// 找用户自己装的命令行工具（gh）用的 PATH：从访达打开时 app 自己的 PATH 里没有
    /// brew 装的目录，用本机终端里 shell 报告的 PATH（`terminal_path`），没有时才用 app 自己的。工具在
    /// 这台机器上跑，远端终端的 PATH 不算。
    pub(super) fn shell_path(&self, cx: &App) -> Option<std::ffi::OsString> {
        self.terminal_path(Some(&HostId::Local), cx).or_else(|| std::env::var_os("PATH"))
    }

    /// 终端里 shell 报告的 PATH：先看有焦点的终端，当前 workspace 没有标签时看窗口里别的终端；给了 `host` 时
    /// 只看那台主机上的终端。没有这样的终端时为空。
    pub(super) fn terminal_path(&self, host: Option<&HostId>, cx: &App) -> Option<std::ffi::OsString> {
        self.focused_view()
            .into_iter()
            .chain(self.terminal_views())
            .map(|view| view.read(cx))
            .filter(|view| host.is_none_or(|host| view.host() == host))
            .find_map(|view| view.meta().shell_path.clone())
    }

    /// shell 报告的 PATH 里有没有叫 `program` 的命令行工具（gh）。结果记在 `cache` 里，PATH 没变
    /// 就不再找：标签每帧都问。
    pub(super) fn tool_on_path(&self, cache: &ToolCache, program: &str, cx: &App) -> bool {
        let path = self.shell_path(cx);
        let mut found = cache.borrow_mut();
        match &*found {
            Some((seen, installed)) if *seen == path => *installed,
            _ => {
                let on_path = |path: &std::ffi::OsString| {
                    let dirs: Vec<_> = std::env::split_paths(path).filter(|dir| dir.is_absolute()).collect();
                    runode_terminal::shells::find_command(&dirs, program).is_some()
                };
                let installed = path.as_ref().is_some_and(on_path);
                *found = Some((path, installed));
                installed
            }
        }
    }

    /// 在当前 workspace 的主机的 `cwd` 里启动一个终端，为空时在家目录；启动失败时记日志，返回 `None`。
    pub(super) fn spawn_terminal(
        &mut self,
        cwd: Option<&Path>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<TerminalView>> {
        let host = self.workspaces.get(self.active).map_or(HostId::Local, |workspace| workspace.host.clone());
        self.spawn_terminal_on(&host, cwd, None, window, cx)
    }

    /// 在主机 `host` 的 `cwd` 里启动默认 shell 的终端，`cwd` 不是目录时从 `fallback` 开。
    pub(super) fn spawn_terminal_on(
        &mut self,
        host: &HostId,
        cwd: Option<&Path>,
        fallback: Option<&Path>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<TerminalView>> {
        self.spawn_shell_on(host, cwd, fallback, None, window, cx)
    }

    /// 在主机 `host` 的 `cwd` 里起 `shell`（为空时宿主的默认 shell），`cwd` 不是目录时从 `fallback` 开。
    pub(super) fn spawn_shell_on(
        &mut self,
        host: &HostId,
        cwd: Option<&Path>,
        fallback: Option<&Path>,
        shell: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<TerminalView>> {
        match TerminalView::spawn(host, cwd, fallback, shell, window, cx) {
            Ok(view) => {
                self.record_spawn(&view, cwd);
                Some(view)
            }
            Err(err) => {
                tracing::error!("failed to start terminal session: {err:#}");
                None
            }
        }
    }

    /// 只有 `view` 一个终端的新标签。
    pub(super) fn single_pane_tab(
        &mut self,
        view: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Tab {
        let (id, entry) = self.pane_entry(view, window, cx);
        self.tab_holding(id, entry)
    }

    /// 只装着终端 `id` 的新标签，`entry` 是它和对它事件的订阅。
    pub(super) fn tab_holding(&mut self, id: EntityId, entry: (Entity<TerminalView>, Subscription)) -> Tab {
        // 关掉最后一个 workspace 后取消了退出、又开了终端的窗口照常存档。
        self.emptied = false;
        Tab {
            id: self.next_id(),
            root: Node::Leaf(id),
            panes: HashMap::from([(id, entry)]),
            focused: id,
            zoomed: false,
            collapsed: HashSet::new(),
            bell: false,
            done: HashSet::new(),
            floating: Vec::new(),
            popped: HashSet::new(),
        }
    }

    pub(super) fn insert_tab(
        &mut self,
        ix: usize,
        view: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.single_pane_tab(view, window, cx);
        // 没有标签的 workspace 里 `active` 是 0，调用方按「当前标签右边」给的 1 落在末尾之外。
        let tabs = &mut self.workspace_mut().tabs;
        let ix = ix.min(tabs.len());
        tabs.insert(ix, tab);
        self.activate(ix, window, cx);
    }

    /// 在第 `ix` 个位置放一个目录是 `dir` 的新 workspace，`view` 是它的第一个终端，并切过去。
    /// `name` 为空时按目录取名。
    pub(super) fn insert_workspace(
        &mut self,
        ix: usize,
        dir: PathBuf,
        name: Option<String>,
        view: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ix = self.add_workspace(ix, dir, name, view, window, cx);
        self.activate_workspace(ix, window, cx);
    }

    /// 在第 `ix` 个位置附近放一个目录是 `dir` 的新 workspace（位置按 `workspace_slot` 挪进它的那一组），
    /// `view` 是它的第一个终端，不切过去：当前的 workspace 还是原来那个。`name` 为空时按目录取名。返回放在
    /// 了第几个。
    pub(super) fn add_workspace(
        &mut self,
        ix: usize,
        dir: PathBuf,
        name: Option<String>,
        view: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let host = view.read(cx).host().clone();
        let ix = workspace_slot(&self.workspace_keys(), &host, &dir, ix);
        let tab = self.single_pane_tab(view, window, cx);
        let workspace = Workspace { tabs: vec![tab], ..Workspace::new(self.next_id(), host, name, dir) };
        self.workspaces.insert(ix, workspace);
        // 插在当前 workspace 前面时它往后挪了一位；窗口里本来没有 workspace 时调用方接着切过去。
        if self.workspaces.len() > 1 && ix <= self.active {
            self.active += 1;
        }
        ix
    }

    /// 各 workspace 所在的主机和项目（`Workspace::project_dir`），按列表的顺序。
    pub(super) fn workspace_keys(&self) -> Vec<(&HostId, &Path)> {
        self.workspaces.iter().map(|workspace| (&workspace.host, workspace.project_dir())).collect()
    }

    /// 把同一台主机、同一个项目的 workspace 排到一起，各组按第一次出现的先后、组里照原来的先后；返回原来第
    /// `active` 个排到了第几个。
    pub(super) fn group_workspaces(&mut self, active: usize) -> usize {
        let active = self.workspaces.get(active).map(|workspace| workspace.id);
        let mut hosts: Vec<HostId> = Vec::new();
        let mut projects: Vec<(HostId, PathBuf)> = Vec::new();
        for workspace in &self.workspaces {
            if !hosts.contains(&workspace.host) {
                hosts.push(workspace.host.clone());
            }
            let project = (workspace.host.clone(), workspace.project_dir().to_path_buf());
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
        self.workspaces.sort_by_key(|workspace| {
            let host = hosts.iter().position(|host| *host == workspace.host);
            let project = projects
                .iter()
                .position(|(host, dir)| *host == workspace.host && dir.as_path() == workspace.project_dir());
            (host, project)
        });
        self.workspaces.iter().position(|workspace| Some(workspace.id) == active).unwrap_or(0)
    }

    /// workspace `id` 的项目变了（问到了所在的仓库）时把它挪进那个项目的组，当前的 workspace 不变。
    pub(super) fn regroup_workspace(&mut self, id: WorkspaceId) {
        let Some(from) = self.workspaces.iter().position(|workspace| workspace.id == id) else {
            return;
        };
        let active = self.workspaces.get(self.active).map(|workspace| workspace.id);
        let workspace = self.workspaces.remove(from);
        let to = workspace_slot(&self.workspace_keys(), &workspace.host, workspace.project_dir(), from);
        self.workspaces.insert(to, workspace);
        self.active = self.workspaces.iter().position(|workspace| Some(workspace.id) == active).unwrap_or(0);
    }

    /// 把主机 `host` 上的项目 `from` 整组挪到项目 `to` 旁边（`move_group`），当前的 workspace 不变。
    pub(super) fn move_project(&mut self, host: &HostId, from: &Path, to: &Path, cx: &mut Context<Self>) {
        let active = self.workspaces.get(self.active).map(|workspace| workspace.id);
        let moved = move_group(
            &mut self.workspaces,
            |workspace| workspace.host == *host && workspace.project_dir() == from,
            |workspace| workspace.host == *host && workspace.project_dir() == to,
        );
        if moved {
            self.active = self.workspaces.iter().position(|workspace| Some(workspace.id) == active).unwrap_or(0);
            self.save(cx);
            cx.notify();
        }
    }

    /// 侧栏里收起来的项目只记还有 workspace 的。
    pub(super) fn forget_gone_projects(&mut self) {
        let workspaces = &self.workspaces;
        self.collapsed_projects.retain(|(host, dir)| {
            workspaces.iter().any(|workspace| workspace.host == *host && workspace.project_dir() == dir)
        });
    }

    /// 装着这个终端的 workspace 和标签。
    pub(super) fn locate(&self, pane: EntityId) -> Option<(usize, usize)> {
        self.workspaces.iter().enumerate().find_map(|(wi, workspace)| {
            let ti = workspace.tabs.iter().position(|tab| tab.panes.contains_key(&pane))?;
            Some((wi, ti))
        })
    }

    /// 第 `wi` 个 workspace 的第 `ti` 个标签正显示在窗口里。
    pub(super) fn is_shown(&self, wi: usize, ti: usize) -> bool {
        wi == self.active && ti == self.workspaces[wi].active
    }

    fn handle_terminal_event(
        &mut self,
        view: &Entity<TerminalView>,
        event: &TerminalEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = view.entity_id();
        let Some((wi, ti)) = self.locate(id) else {
            return;
        };
        let shown = self.is_shown(wi, ti);
        match event {
            TerminalEvent::TitleChanged => {
                if shown && self.tab().is_some_and(|tab| tab.focused == id) {
                    self.sync_window_title(window, cx);
                }
                self.forget_stale_done(id, wi, ti, cx);
                cx.notify();
            }
            // 侧栏、标签和状态栏是缓存的视图，只在窗口通知时重画，不跟着终端的输出。
            TerminalEvent::MetaChanged => {
                cx.notify();
            }
            // 存档和报给宿主的布局里按会话记分屏，开好以前记不下它。
            TerminalEvent::SessionOpened => self.save(cx),
            // 终端拿到焦点时自己露出来，在最前的文件退到后面，免得打的字进了看不见的 shell；停靠着的文件还看得见，
            // 只是不再是当前的那边。
            TerminalEvent::Focused => {
                if shown && self.preview_current(cx) {
                    self.send_preview_back(cx);
                    cx.notify();
                }
                let tab = &mut self.workspaces[wi].tabs[ti];
                // 单独窗口里的终端拿到焦点不算这个窗口的当前终端。
                if tab.focused != id && !tab.popped.contains(&id) {
                    tab.focused = id;
                    if shown {
                        self.sync_window_title(window, cx);
                    }
                    self.save(cx);
                    cx.notify();
                }
                if self.workspaces[wi].tabs[ti].popped.contains(&id) {
                    self.mark_popped_seen(id, cx);
                } else {
                    self.mark_seen(window, cx);
                }
            }
            // agent 的分屏响铃不点亮提示点：agent 停下来要人处理时已经有它自己的标记。
            TerminalEvent::Bell => {
                window.play_system_bell();
                if !shown && view.read(cx).agent().is_none() {
                    self.workspaces[wi].tabs[ti].bell = true;
                    cx.notify();
                }
            }
            TerminalEvent::Notify { title, body } => {
                if self.program_notified(id, (wi, ti), (title, body), window, cx) && !shown {
                    self.workspaces[wi].tabs[ti].bell = true;
                    cx.notify();
                }
            }
            TerminalEvent::AgentFinished => self.agent_finished(id, wi, ti, window, cx),
            TerminalEvent::AgentBlocked => self.agent_blocked(id, wi, ti, window, cx),
            TerminalEvent::ResizeWindow { rows, columns } => {
                self.resize_for_program(view, (wi, ti), (*rows, *columns), window, cx);
            }
            TerminalEvent::PasteImage(image) => self.paste_image(view.clone(), image, window, cx),
            TerminalEvent::PasteFiles(paths) => self.paste_files(view.clone(), paths, window, cx),
            TerminalEvent::PasteScreen(text) => self.paste_screen(view.clone(), text, window, cx),
            TerminalEvent::PastePath(path) => self.paste_path(view, path, window, cx),
            TerminalEvent::OpenRemotePath { path, dir } => {
                let host = view.read(cx).host().clone();
                self.open_remote_path(wi, &host, path, *dir, window, cx);
            }
            TerminalEvent::Exited => {
                super::onboarding::with_background(true, || self.close_pane_by_id(id, window, cx));
            }
        }
    }

    /// 切到当前 workspace 的第 `ix` 个标签；workspace 里没有标签时显示空的标签区。开着的配对设备页
    /// 随之收起。
    pub(super) fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(ix, true, window, cx);
    }

    /// 切到当前 workspace 的第 `ix` 个标签；`reveal_now` 为假时标签条等下一帧按新排好的位置把标签滚进来：刚切过来的 workspace
    /// 上次画出时的布局可能已经过时（开了侧栏、缩了窗口），按它算的偏移不准。
    fn show_tab(&mut self, ix: usize, reveal_now: bool, window: &mut Window, cx: &mut Context<Self>) {
        // 看板的对话框开着时只在后面换标签，不收看板、不抢焦点：标签里的程序退出、`runode open --focus`
        // 也会走到这里，收了看板写到一半的任务就没了。用户自己按键换的离开新建任务的对话框，留着它。
        let keep = self.dialog_open(cx) && !(self.acting && self.drafting(cx));
        if !keep {
            self.leave_pages(window, cx);
            // 焦点要交给终端，盖着终端的预览退到后面。
            self.send_preview_back(cx);
        }
        let count = self.titlebar_tab_count(cx);
        let workspace = self.workspace_mut();
        workspace.active = ix;
        if let Some(tab) = workspace.tabs.get_mut(ix) {
            tab.bell = false;
            if reveal_now {
                reveal_tab(&workspace.tab_scroll, ix, count);
            } else {
                workspace.tab_scroll.scroll_to_item(ix);
            }
        }
        self.start_shown(cx);
        self.sync_visibility(window, cx);
        if !keep {
            window.focus(&self.focus_handle(cx), cx);
        }
        self.sync_window_title(window, cx);
        self.mark_seen(window, cx);
        self.save(cx);
        cx.notify();
    }

    /// 启动显示中的标签里还没启动 shell 的终端（恢复布局时看不见的终端都等到这时）。
    pub(super) fn start_shown(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tab() else {
            return;
        };
        let unstarted: Vec<_> =
            tab.panes.values().map(|(view, _)| view.clone()).filter(|view| !view.read(cx).started()).collect();
        for view in unstarted {
            let start = view.read(cx).cwd();
            view.update(cx, |view, cx| view.start(cx));
            // shell 现在才开始读启动配置，存档时这段时间仍记起始目录。
            self.record_spawn(&view, start.as_deref());
        }
    }

    /// 告诉窗口里的每个终端它显示着没有：当前 workspace 当前标签里的分屏都算显示着（被放大的
    /// 分屏挡住的也算，取消放大时要马上画得出来），其余的离开显示一段时间后丢掉界面这份 VT、只看
    /// 状态。显示的标签变了、往不显示的标签里加了终端、窗口
    /// 看不看得见变了、辅助工具开了时调。窗口不出帧（`draws_frames`）时所有终端都按不显示处理。
    ///
    /// 要重新要屏幕的先一起发出去，再按同一个截止时间依次等，一次显示好几个分屏时总共最多等
    /// `SHOW_WAIT`，不是每个各等一份。
    pub(super) fn sync_visibility(&self, window: &mut Window, cx: &mut Context<Self>) {
        let deadline = Instant::now() + SHOW_WAIT;
        let window_drawn = draws_frames(window);
        let mut waiting = Vec::new();
        for (wi, workspace) in self.workspaces.iter().enumerate() {
            for (ti, tab) in workspace.tabs.iter().enumerate() {
                let selected = self.is_shown(wi, ti);
                for (id, (view, _)) in &tab.panes {
                    // 单独窗口里的终端不管这个窗口和标签显示没显示，一直画着。
                    let shown = tab.popped.contains(id)
                        || draws_screen(window_drawn, selected, || view.read(cx).holds_view_state());
                    if view.read(cx).visible() != shown
                        && view.update(cx, |view, cx| view.request_visible(shown, window, cx))
                    {
                        waiting.push(view.clone());
                    }
                }
            }
        }
        for view in waiting {
            view.update(cx, |view, cx| view.wait_for_screen(deadline, window, cx));
        }
    }

    /// 切到第 `ix` 个 workspace，显示它切走之前的那个标签。
    pub(super) fn activate_workspace(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.active == ix;
        // 先把下标指到位：关掉当前 workspace 后 `active` 可能已经越界，下面关浮层时要经 `workspace()`
        // 取焦点句柄。
        self.active = ix;
        // 分支列表可能列的是上一个 workspace 的仓库；关掉或拖动 workspace 时下标对不上，不按下标判断换没换。
        self.close_branch_picker(window, cx);
        // 各处的菜单里的项作用到当前 workspace，也要关掉。
        self.git_panel.update(cx, |page, cx| page.close_menu(window, cx));
        self.file_tree.update(cx, |tree, cx| tree.close_menu(window, cx));
        self.preview.update(cx, |preview, cx| preview.close_menu(window, cx));
        self.close_menu(window, cx);
        self.sidebar_reveal = Some(self.workspaces[ix].id);
        // 文件树切到这个 workspace 的树，搜索框换上它的搜索词。
        self.with_file_tree(cx, |_, _| {});
        self.refresh_project(cx);
        // 目录监听只跟着当前 workspace，切走期间这个 workspace 预览的文件可能变过。
        self.refresh_preview_if_changed(cx);
        self.show_tab(self.workspaces[ix].active, shown, window, cx);
        self.follow_pinned_screen(window, cx);
    }

    /// 窗口标题跟着有焦点的终端；没有终端时用 workspace 的名字。
    fn sync_window_title(&self, window: &mut Window, cx: &App) {
        match self.focused_view() {
            Some(view) => window.set_window_title(view.read(cx).title()),
            None => window.set_window_title(&self.workspace().name),
        }
    }

    /// 把当前布局交给存档，有变化时稍后写进文件。
    pub(super) fn save(&self, cx: &mut Context<Self>) {
        let snapshot = self.snapshot(cx);
        persist::update(cx.weak_entity(), snapshot, cx);
        super::layout_report::changed(cx);
    }

    /// 关掉第 `wi` 个 workspace 的第 `ti` 个标签；关掉的是它的当前标签时切到右边那个（没有
    /// 就左边）。关掉的是最后一个标签时 workspace 留着，显示空的标签区。
    pub(super) fn close_tab_at(&mut self, wi: usize, ti: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.end_sessions(Closing::Tab { workspace: wi, tab: ti }, cx);
        let workspace = &mut self.workspaces[wi];
        let was_shown = ti == workspace.active;
        let tab = workspace.remove_tab(ti);
        super::agents::dismiss_alerts(tab.panes.keys().copied(), cx);
        let active = workspace.active;
        if wi == self.active && was_shown {
            self.activate(active, window, cx);
        } else {
            // 关的不是正显示着的标签时只挪下标：再切一遍会收掉正在看的手机引导页、看板，抢走焦点，还把
            // 没看过的结果标成看过。
            self.save(cx);
            cx.notify();
        }
    }

    /// 关掉标签 `id`；里面还有程序在跑时先问一句。
    pub(super) fn close_tab_by_id(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((wi, ti)) = self.locate_tab(id) else {
            return;
        };
        let running = running_programs(self.workspaces[wi].tabs[ti].panes.values().map(|(view, _)| view), cx);
        let title = rust_i18n::t!("close.tab_title");
        self.confirm_closing(&title, None, &running, window, cx, move |this, window, cx| {
            // 问的时候标签可能已经挪了位置或者自己关掉了。
            if let Some((wi, ti)) = this.locate_tab(id) {
                this.close_tab_at(wi, ti, window, cx);
            }
        });
    }

    /// 关掉标签 `keep` 所在 workspace 里它以外的终端标签，`right_only` 时只关它右边的；里面有程序在跑时
    /// 先问一句，几个标签一起问一次。
    pub(super) fn close_tabs_beside(
        &mut self,
        keep: TabId,
        right_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((wi, ti)) = self.locate_tab(keep) else {
            return;
        };
        let tabs = &self.workspaces[wi].tabs;
        let closing: Vec<usize> = (0..tabs.len()).filter(|&ix| if right_only { ix > ti } else { ix != ti }).collect();
        if closing.is_empty() {
            return;
        }
        let running =
            running_programs(closing.iter().flat_map(|&ix| tabs[ix].panes.values().map(|(view, _)| view)), cx);
        let ids: Vec<TabId> = closing.iter().map(|&ix| tabs[ix].id).collect();
        let title = match ids.len() {
            1 => rust_i18n::t!("close.tab_title"),
            count => rust_i18n::t!("close.tabs_title", count = count),
        };
        self.confirm_closing(&title, None, &running, window, cx, move |this, window, cx| {
            // 问的时候标签可能已经挪了位置或者自己关掉了。
            for id in ids {
                if let Some((wi, ti)) = this.locate_tab(id) {
                    this.close_tab_at(wi, ti, window, cx);
                }
            }
        });
    }

    pub(super) fn locate_tab(&self, id: TabId) -> Option<(usize, usize)> {
        self.workspaces
            .iter()
            .enumerate()
            .find_map(|(wi, workspace)| Some((wi, workspace.tabs.iter().position(|tab| tab.id == id)?)))
    }

    /// 用户要关掉终端 `pane`；它前台还有程序在跑时先问一句。shell 自己退出时
    /// 不经这里，直接 `close_pane_by_id`。
    pub(super) fn confirm_close_pane(&mut self, pane: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((wi, ti)) = self.locate(pane) else {
            return;
        };
        let running = running_programs(self.workspaces[wi].tabs[ti].panes.get(&pane).map(|(view, _)| view), cx);
        let title = rust_i18n::t!("close.pane_title");
        self.confirm_closing(&title, None, &running, window, cx, move |this, window, cx| {
            this.close_pane_by_id(pane, window, cx);
        });
    }

    /// `running` 为空、`detail` 也没有时直接做 `close`；否则弹框，说明是 `detail` 加上哪些程序还在跑，
    /// 确认了再做。
    fn confirm_closing(
        &mut self,
        title: &str,
        detail: Option<&str>,
        running: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
        close: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(detail) = closing_detail(detail, running) else {
            close(self, window, cx);
            return;
        };
        let answer = crate::prompt::show(
            window,
            gpui::PromptLevel::Warning,
            title,
            Some(&detail),
            &[
                gpui::PromptButton::new(rust_i18n::t!("close.confirm")),
                gpui::PromptButton::cancel(rust_i18n::t!("close.cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| close(this, window, cx)).ok();
        })
        .detach();
    }

    /// 结束关掉 `closing` 时要结束的会话。要在把终端从窗口里拿掉之前调。
    pub(super) fn end_sessions(&self, closing: Closing<EntityId>, cx: &mut App) {
        let layout: Vec<Vec<Vec<EntityId>>> = self
            .workspaces
            .iter()
            .map(|workspace| workspace.tabs.iter().map(|tab| tab.root.leaves()).collect())
            .collect();
        let ending = sessions_to_end(&layout, closing);
        for (id, view) in self.panes() {
            if ending.contains(&id) {
                view.update(cx, |view, _| view.end());
            }
        }
    }

    /// 关掉一个终端：它的兄弟分屏顶替上来，焦点交给兄弟一侧离它最近的终端；
    /// 标签里只剩它时关掉整个标签。
    pub(super) fn close_pane_by_id(&mut self, pane: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((wi, ti)) = self.locate(pane) else {
            return;
        };
        self.end_sessions(Closing::Pane(pane), cx);
        super::agents::alert::dismiss(&super::agents::notification_tag(pane), cx);
        let shown = self.is_shown(wi, ti);
        let tab = &mut self.workspaces[wi].tabs[ti];
        tab.done.remove(&pane);
        tab.collapsed.remove(&pane);
        tab.unfloat(pane);
        let Some(next) = tab.root.remove(pane) else {
            self.close_tab_at(wi, ti, window, cx);
            return;
        };
        tab.panes.remove(&pane);
        tab.keep_one_docked();
        // 关的是别的分屏（比如后台的 shell 自己退出了）时，放大和焦点都不动。
        if tab.focused != pane {
            self.save(cx);
            cx.notify();
            return;
        }
        tab.focused = next;
        tab.keep_one_docked();
        tab.zoomed = false;
        if shown {
            self.activate(ti, window, cx);
        } else {
            self.save(cx);
            cx.notify();
        }
    }

    /// 关掉第 `ix` 个 workspace，里面的终端都随之结束；关掉的是当前 workspace 时切到下面那个
    /// （没有就上面），关的是别的时当前的照旧显示。最后一个关掉时关窗口。
    fn close_workspace_at(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.end_sessions(Closing::Workspace(ix), cx);
        // 关的是正在改名的 workspace，或者正在改名的主机组里的最后一个时，输入框跟着没了。
        let closing = &self.workspaces[ix];
        let last_on_host = self.workspaces.iter().filter(|workspace| workspace.host == closing.host).count() == 1;
        if self.renaming.as_ref().is_some_and(|renaming| match &renaming.target {
            super::RenameTarget::Workspace(id) => *id == closing.id,
            super::RenameTarget::Host(host) => last_on_host && closing.host == *host,
        }) {
            self.renaming = None;
        }
        super::agents::dismiss_alerts(self.workspaces[ix].tabs.iter().flat_map(|tab| tab.panes.keys().copied()), cx);
        if self.workspaces.len() == 1 {
            self.emptied = true;
            // 退出时可能点了取消，窗口留着：还没开会话的标签（恢复布局时看不见的）收不到会话结束，不会自己
            // 关掉，这里拿掉；开着会话的等会话结束了自己关。
            let workspace = &mut self.workspaces[ix];
            workspace.tabs.retain(|tab| tab.panes.values().any(|(view, _)| view.read(cx).session_id().is_some()));
            workspace.active = workspace.active.min(workspace.tabs.len().saturating_sub(1));
            cx.notify();
            // 是最后一个窗口时 app 跟着退出；这个 workspace 的终端已经结束，退出时不再算。
            super::quit::close_window(window.window_handle(), cx);
            return;
        }
        let id = self.workspaces.remove(ix).id;
        // 主机上的 workspace 关完了，这组就没了，不再记着它收没收起。
        let workspaces = &self.workspaces;
        self.collapsed_hosts.retain(|host| workspaces.iter().any(|workspace| workspace.host == *host));
        self.forget_gone_projects();
        self.keep_new_worktree_project(window, cx);
        self.forget_previews(id, cx);
        self.file_tree.update(cx, |tree, _| tree.forget_workspace(id));
        self.git_panel.update(cx, |panel, _| panel.forget_workspace(id));
        // 关的是别的 workspace 时只把下标挪到原来那个上：再切一遍会收掉正在看的手机引导页、看板，抢走
        // 焦点，还把没看过的结果标成看过。
        if ix != self.active {
            self.active = closed_index(self.active, ix);
            self.save(cx);
            cx.notify();
            return;
        }
        let active = if self.active == self.workspaces.len() { self.active - 1 } else { self.active };
        self.activate_workspace(active, window, cx);
    }

    /// 关掉第 `ix` 个 workspace；里面不止一个终端、还有程序在跑或者预览栏里有没存的修改时先问一句，免得误点
    /// 关掉一整个项目。确认了就放弃那些修改。
    pub(super) fn confirm_close_workspace(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = &self.workspaces[ix];
        let count = workspace.pane_count();
        let id = workspace.id;
        let title = rust_i18n::t!("workspace.close_title", name = workspace.name);
        let unsaved = self.preview.read(cx).unsaved(Some(id));
        let detail = [
            (count > 1).then(|| rust_i18n::t!("workspace.close_detail", count = count)),
            (unsaved > 0).then(|| rust_i18n::t!("close.unsaved", count = unsaved)),
        ];
        let detail = detail.into_iter().flatten().collect::<Vec<_>>().join("\n\n");
        let running =
            running_programs(workspace.tabs.iter().flat_map(|tab| tab.panes.values().map(|(view, _)| view)), cx);
        let detail = (!detail.is_empty()).then_some(detail);
        let close = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            // 问的时候 workspace 可能已经挪了位置或者自己关掉了。
            if let Some(ix) = this.workspaces.iter().position(|workspace| workspace.id == id) {
                this.preview.update(cx, |panel, cx| panel.discard_edits(Some(id), cx));
                this.close_workspace_at(ix, window, cx);
            }
        };
        if let Some(worktree) = self.closing_worktree(ix) {
            let detail = closing_detail(detail.as_deref(), &running);
            self.confirm_close_worktree(&title, detail, worktree, window, cx, close);
            return;
        }
        self.confirm_closing(&title, detail.as_deref(), &running, window, cx, close);
    }

    /// 把拖动的标签挪到第 `to` 个位置，并切到它。
    pub(super) fn move_tab(&mut self, id: TabId, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = &mut self.workspace_mut().tabs;
        let Some(from) = tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let tab = tabs.remove(from);
        let to = to.min(tabs.len());
        tabs.insert(to, tab);
        self.activate(to, window, cx);
    }

    /// 把拖动的 workspace 挪到第 `to` 个位置，并切到它。
    pub(super) fn move_workspace(&mut self, id: WorkspaceId, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.workspaces.iter().position(|workspace| workspace.id == id) else {
            return;
        };
        let workspace = self.workspaces.remove(from);
        let to = workspace_slot(&self.workspace_keys(), &workspace.host, workspace.project_dir(), to);
        self.workspaces.insert(to, workspace);
        self.activate_workspace(to, window, cx);
    }

    /// 新终端从当前终端的 shell 所在目录开始。
    pub(super) fn spawn_beside_focused(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalView>> {
        self.spawn_shell_beside_focused(None, window, cx)
    }

    /// 在当前终端的 shell 所在目录起 `shell`，为空时宿主的默认 shell。
    pub(super) fn spawn_shell_beside_focused(
        &mut self,
        shell: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalView>> {
        // 目录已经被删掉时宿主退回 workspace 的目录，再退回家目录；workspace 里没有终端时从它的目录开始。
        // 不在界面线程上看目录还在不在。
        let (host, fallback) = (self.workspace().host.clone(), self.workspace().dir.clone());
        let cwd = self.focused_view().and_then(|view| view.read(cx).cwd());
        let cwd = format::start_dir(cwd.as_deref(), &fallback);
        self.spawn_shell_on(&host, Some(&cwd), Some(&fallback), shell, window, cx)
    }
}

/// `views` 里前台还在跑的程序，同名的只列一次。
fn running_programs<'a>(views: impl IntoIterator<Item = &'a Entity<TerminalView>>, cx: &App) -> Vec<String> {
    let mut names = Vec::new();
    for view in views {
        if let Some(name) = view.read(cx).running()
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

/// 用户要关掉的东西。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Closing<T> {
    /// 一个分屏。
    Pane(T),
    /// 第 `workspace` 个 workspace 的第 `tab` 个标签。
    Tab { workspace: usize, tab: usize },
    /// 第几个 workspace。
    Workspace(usize),
    /// 整个窗口；`windows` 是关之前一共开着几个窗口。
    Window { windows: usize },
}

/// 关掉 `closing` 时要结束哪些会话（按分屏给出），`layout` 是窗口里各个 workspace 各个标签的分屏。
/// 关分屏、标签、workspace 是用户明确不要这些终端了，结束它们（连带关掉的标签、workspace 和窗口
/// 里也只有这些）；关窗口时还有别的窗口才结束这个窗口里的全部，关最后一个窗口时 app 跟着退出，
/// 会话怎么办归退出管。
pub(super) fn sessions_to_end<T: Copy + PartialEq>(layout: &[Vec<Vec<T>>], closing: Closing<T>) -> Vec<T> {
    match closing {
        Closing::Pane(pane) => {
            if layout.iter().flatten().flatten().any(|id| *id == pane) {
                vec![pane]
            } else {
                Vec::new()
            }
        }
        Closing::Tab { workspace, tab } => {
            layout.get(workspace).and_then(|tabs| tabs.get(tab)).cloned().unwrap_or_default()
        }
        Closing::Workspace(workspace) => layout.get(workspace).map(|tabs| tabs.concat()).unwrap_or_default(),
        Closing::Window { windows } if windows > 1 => layout.iter().flatten().flatten().copied().collect(),
        Closing::Window { .. } => Vec::new(),
    }
}

/// 关掉另一个（第 `closed` 个）workspace 或标签后，原来第 `active` 个的当前那个在第几个：关的在它前面时
/// 往前挪一个。
fn closed_index(active: usize, closed: usize) -> usize {
    debug_assert_ne!(active, closed);
    if closed < active { active - 1 } else { active }
}

/// 把第 `ix` 个标签滚进标签条，连同两边各一个邻居一起露出来：点挤在边上的标签，标签条把它滚到
/// 正中，一次往那边多露出几个，看得到后面还有什么。按上一帧排好的位置算；标签数对不上（刚开、刚关）
/// 时退回只露出它自己。
pub(super) fn reveal_tab(scroll: &ScrollHandle, ix: usize, tab_count: usize) {
    let item = |ix: usize| scroll.bounds_for_item(ix).map(|b| (f32::from(b.left()), f32::from(b.right())));
    let (Some(tab), true) = (item(ix), scroll.children_count() == tab_count) else {
        scroll.scroll_to_item(ix);
        return;
    };
    let view = scroll.bounds();
    let before = ix.checked_sub(1).and_then(item).unwrap_or(tab);
    let after = item(ix + 1).unwrap_or(tab);
    let offset = scroll.offset();
    let x = reveal_offset(
        f32::from(offset.x),
        (f32::from(view.left()), f32::from(view.right())),
        tab,
        (before.0, after.1),
        f32::from(scroll.max_offset().x),
    );
    scroll.set_offset(gpui::point(gpui::px(x), offset.y));
}

/// 横向滚动的偏移（向右滚为负）：`span`（标签连同邻居）已经都在 `view` 里时不动，否则把 `tab`
/// 滚到 `view` 正中，最后限制在 `[-max, 0]` 里。坐标都是没滚动时的位置。
fn reveal_offset(x: f32, view: (f32, f32), tab: (f32, f32), span: (f32, f32), max: f32) -> f32 {
    let x = if span.0 + x >= view.0 && span.1 + x <= view.1 { x } else { (view.0 + view.1 - tab.0 - tab.1) / 2. };
    x.clamp(-max.max(0.), 0.)
}

/// 窗口出不出帧。看不见（被盖住、最小化、在别的 Space 上、显示器睡了）时不出，只有 macOS 上辅助工具在读时
/// 照样出，把界面的变化报给它。
fn draws_frames(window: &Window) -> bool {
    window.is_visible() || cfg!(target_os = "macos") && window.is_a11y_active()
}

/// 终端要不要留着界面这份 VT 画屏：标签选中着（`WindowView::is_shown`），窗口也出帧。窗口不出帧时界面
/// 这份 VT 白算；只是宿主的快照停在最底下、没有选区，往回翻着或选着字的终端（`holds_view_state`）丢了它
/// 就回不到原样，照样留着。
fn draws_screen(window_drawn: bool, selected: bool, holds_view_state: impl FnOnce() -> bool) -> bool {
    selected && (window_drawn || holds_view_state())
}

/// 关闭前弹框要说的话：`detail` 加上 `running` 里还在跑的程序；两样都没有时为空，不用问。
fn closing_detail(detail: Option<&str>, running: &[String]) -> Option<String> {
    let running = (!running.is_empty()).then(|| {
        rust_i18n::t!("close.running", programs = running.join(rust_i18n::t!("close.separator").as_ref())).into_owned()
    });
    match (detail, running) {
        (None, None) => None,
        (Some(detail), Some(running)) => Some(format!("{detail}\n\n{running}")),
        (Some(detail), None) => Some(detail.to_owned()),
        (None, Some(running)) => Some(running),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: [u32; 0] = [];

    #[test]
    fn files_belong_to_the_innermost_directory_around_them() {
        let dirs = ["/p", "/p/sub", "/q", "/p/su"].map(Path::new);
        let owner = |file: &str| innermost(dirs.into_iter().enumerate(), Path::new(file));
        assert_eq!(owner("/p/sub/a.rs"), Some(1));
        assert_eq!(owner("/p/subway/a.rs"), Some(0));
        assert_eq!(owner("/r/a.rs"), None);
    }

    #[test]
    fn new_workspaces_join_their_host_group() {
        let (local, a, b) = (HostId::Local, HostId::Ssh("a".into()), HostId::Ssh("b".into()));
        let hosts = [&local, &local, &a, &a, &b];
        // 组里和紧跟组尾的位置照给的放，组外的挪到最近的组头或组尾。
        assert_eq!(group_slot(&hosts, &a, 3), 3);
        assert_eq!(group_slot(&hosts, &a, 4), 4);
        assert_eq!(group_slot(&hosts, &a, 1), 2);
        assert_eq!(group_slot(&hosts, &a, 5), 4);
        assert_eq!(group_slot(&hosts, &local, 4), 2);
        // 新主机：落在两组之间照放，落在组中间接在最后。
        let c = HostId::Ssh("c".into());
        assert_eq!(group_slot(&hosts, &c, 2), 2);
        assert_eq!(group_slot(&hosts, &c, 0), 0);
        assert_eq!(group_slot(&hosts, &c, 1), 5);
        assert_eq!(group_slot(&hosts, &c, 9), 5);
        assert_eq!(group_slot::<HostId>(&[], &c, 3), 0);
    }

    #[test]
    fn new_workspaces_join_their_project_within_the_host() {
        let (local, a) = (HostId::Local, HostId::Ssh("a".into()));
        let (app, lib) = (Path::new("/app"), Path::new("/lib"));
        let keys = [(&local, app), (&local, app), (&local, lib), (&a, app)];
        // 同一台主机上已有的项目：挪进那一段。
        assert_eq!(workspace_slot(&keys, &local, app, 0), 0);
        assert_eq!(workspace_slot(&keys, &local, app, 3), 2);
        assert_eq!(workspace_slot(&keys, &local, lib, 0), 2);
        assert_eq!(workspace_slot(&keys, &local, lib, 9), 3);
        // 主机上的新项目：落在两个项目之间照放，落在项目中间接在主机的组尾。
        let new = Path::new("/new");
        assert_eq!(workspace_slot(&keys, &local, new, 2), 2);
        assert_eq!(workspace_slot(&keys, &local, new, 1), 3);
        // 别的主机上同名的目录是另一个项目，不挪进本机的组。
        assert_eq!(workspace_slot(&keys, &a, app, 0), 3);
        assert_eq!(workspace_slot(&keys, &HostId::Ssh("b".into()), app, 2), 4);
    }

    #[test]
    fn projects_move_as_a_whole() {
        let mut items = vec!["a1", "a2", "b1", "c1", "c2"];
        let group = |name: char| move |item: &&str| item.starts_with(name);
        // 往后拖插到目标整组的后面，往前拖插到目标整组的前面。
        assert!(move_group(&mut items, group('a'), group('c')));
        assert_eq!(items, ["b1", "c1", "c2", "a1", "a2"]);
        assert!(move_group(&mut items, group('a'), group('b')));
        assert_eq!(items, ["a1", "a2", "b1", "c1", "c2"]);
        assert!(move_group(&mut items, group('c'), group('b')));
        assert_eq!(items, ["a1", "a2", "c1", "c2", "b1"]);
        assert!(!move_group(&mut items, group('c'), group('c')));
        assert!(!move_group(&mut items, group('x'), group('a')));
        assert_eq!(items, ["a1", "a2", "c1", "c2", "b1"]);
    }

    /// 目录解开符号链接的写法在别的线程上算好后交回来。
    #[cfg(unix)]
    #[test]
    fn resolves_canonical_dirs_off_thread() {
        let root = std::env::temp_dir().join(format!("rdr-canonical-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let cell = canonical_dir_later(&HostId::Local, &root.join("link"));
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while cell.get().is_none() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(cell.get(), Some(&std::fs::canonicalize(root.join("real")).unwrap()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 两个 workspace：第一个有两个标签（分屏 1、2 在同一个标签里，3 单独一个），第二个只有分屏 4。
    fn layout() -> Vec<Vec<Vec<u32>>> {
        vec![vec![vec![1, 2], vec![3]], vec![vec![4]]]
    }

    #[test]
    fn closing_a_pane_ends_only_that_pane() {
        assert_eq!(sessions_to_end(&layout(), Closing::Pane(2)), [2]);
        // 标签里只剩它时连标签、workspace 一起关，要结束的还是只有它。
        assert_eq!(sessions_to_end(&layout(), Closing::Pane(4)), [4]);
        assert_eq!(sessions_to_end(&layout(), Closing::Pane(9)), NONE);
    }

    #[test]
    fn closing_a_tab_ends_its_panes() {
        assert_eq!(sessions_to_end(&layout(), Closing::Tab { workspace: 0, tab: 0 }), [1, 2]);
        assert_eq!(sessions_to_end(&layout(), Closing::Tab { workspace: 1, tab: 0 }), [4]);
        assert_eq!(sessions_to_end(&layout(), Closing::Tab { workspace: 1, tab: 1 }), NONE);
    }

    #[test]
    fn closing_another_workspace_keeps_the_current_one() {
        // 关的在当前的前面，当前的往前挪一个；在后面时不动。
        assert_eq!(closed_index(2, 0), 1);
        assert_eq!(closed_index(1, 0), 0);
        assert_eq!(closed_index(0, 1), 0);
        assert_eq!(closed_index(1, 3), 1);
    }

    #[test]
    fn closing_a_workspace_ends_every_tab_in_it() {
        assert_eq!(sessions_to_end(&layout(), Closing::Workspace(0)), [1, 2, 3]);
        // 窗口里最后一个 workspace 关掉时窗口跟着关，它里面的会话也结束：这是用户点名要关的。
        assert_eq!(sessions_to_end(&[vec![vec![7]]], Closing::Workspace(0)), [7]);
    }

    #[test]
    fn closing_one_of_several_windows_ends_all_of_it() {
        assert_eq!(sessions_to_end(&layout(), Closing::Window { windows: 2 }), [1, 2, 3, 4]);
    }

    #[test]
    fn closing_the_last_window_leaves_it_to_quitting() {
        assert_eq!(sessions_to_end(&layout(), Closing::Window { windows: 1 }), NONE);
    }

    #[test]
    fn workspace_name_uses_the_repository_root() {
        let base = std::env::temp_dir().join(format!("runode-workspace-name-{}", std::process::id()));
        let sub = base.join("repo/crates/app");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(base.join("repo/.git")).unwrap();
        std::fs::create_dir_all(base.join("plain")).unwrap();
        assert_eq!(workspace_name(&HostId::Local, &sub), "repo");
        assert_eq!(workspace_name(&HostId::Local, &base.join("repo")), "repo");
        assert_eq!(workspace_name(&HostId::Local, &base.join("plain")), "plain");
        std::fs::remove_dir_all(&base).unwrap();
    }

    // 视口 [0, 500]，标签宽 100，第 n 个在 [100n, 100n + 100]，内容共 10 个标签。
    fn tab(n: f32) -> (f32, f32) {
        (100. * n, 100. * n + 100.)
    }

    fn reveal(x: f32, n: f32) -> f32 {
        let span = (tab((n - 1.).max(0.)).0, tab((n + 1.).min(9.)).1);
        reveal_offset(x, (0., 500.), tab(n), span, 500.)
    }

    #[test]
    fn reveal_offset_centres_tabs_at_the_edge() {
        // 点最右边露出来的第 4 个，滚到正中，一次多露出两个。
        assert_eq!(reveal(0., 4.), -200.);
        // 露着第 5 到 9 个时点最左边的第 5 个，同样滚到正中。
        assert_eq!(reveal(-500., 5.), -300.);
        // 邻居都看得到，不动。
        assert_eq!(reveal(-300., 5.), -300.);
        // 两头的标签滚不到正中，不越界。
        assert_eq!(reveal(-300., 0.), 0.);
        assert_eq!(reveal(0., 9.), -500.);
    }

    #[test]
    fn a_hidden_window_draws_only_terminals_holding_view_state() {
        // 窗口看得见：只看选中没选中。
        assert!(draws_screen(true, true, || false));
        assert!(!draws_screen(true, false, || true));
        // 窗口看不见：选中的也不画，除非界面这份 VT 上有回不来的状态；没选中的照旧不画。
        assert!(!draws_screen(false, true, || false));
        assert!(draws_screen(false, true, || true));
        assert!(!draws_screen(false, false, || true));
    }
}
