//! Git 面板底部的「图表」，单独一栏：标题一行可以收起，上沿的分隔线
//! 拖动改变高度，展开时每行一个提交，左边画分支的线和点，右边是引用标签和说明首行，行尾淡色写着
//! 多久以前。点提交展开它改的文件，点文件在预览栏里看它在这个提交里的 diff；右键可以复制提交号、
//! 切到这个提交、从它新建分支，撤销 HEAD 上的提交或者撤销上游所在提交的推送。多个仓库时显示最近点过的那块的仓库（`PanelState::graph_repo`），
//! 仓库名写在标题上。
//!
//! 历史在后台读，只在图表展开着时读显示的那个仓库的；仓库的 `RepoInfo` 变了（提交、切分支、拉取、
//! 储藏之后）或者点了刷新才重读，工作区里的文件变了不重读。lane 怎么排由
//! `runode_git::graph_layout` 算好，这里只照着画。

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use crate::ui::{
    a11y::{PressDown, StaticText},
    base_name,
    file_icons::{file_icon, folder_icon},
    font_size::{self, FontSize, scaled},
    hsla,
    icons::{ARROW_DOWN_ICON, REFRESH_ICON},
    menu::{MenuHost as _, MenuItem},
    panel::side_panel_bg,
    panel::{DIVIDER_GRAB_WIDTH, added_label, removed_label, split_handle},
    theme::{ADDED, ActiveTheme as _, REMOVED, RENAMED},
    tooltip::tooltip,
};
use gpui::SharedString;
use gpui::{
    AccessibleAction, Action, AnyElement, BorderStyle, Bounds, ClipboardItem, ContentMask, Context, Div, Hsla,
    MouseButton, MouseDownEvent, PathBuilder, Pixels, PromptLevel, Role, Window, canvas, div, fill, img, point,
    prelude::*, px, quad, relative, svg, uniform_list,
};
use runode_config::WindowStyle;
use runode_git::{self as git, Commit, DiffSide, GraphRow, Half, LaneColor, RefKind};
use runode_types::color::Rgb;

use crate::config::AppConfig;
use crate::project_host::ProjectRepo;

use super::{
    GitPanel, GitPanelEvent, keep_scroll,
    list::{Diff, ROW_HEIGHT, a11y_open_diff, chevron, file_description, status_letter},
    repo_id, repo_name,
    rows::{Busy, CommitChanges, CommitNote, GRAPH_PAGE, GitRow, Graph, GraphNote},
    scrolled,
};

/// HEAD 往下那条 lane 用蓝色，和 HEAD 的标签同色；HEAD 还没推上去时，从推上去的地方往下换成紫色，
/// 远端分支的标签也描这个色。
const CURRENT_LANE: Rgb = RENAMED;
const REMOTE_LANE: Rgb = Rgb(0xB0, 0x83, 0xF0);
/// lane 轮换色里的黄，也是 Tag 标签的颜色：只用来分类别，不表示状态。
const TAG_YELLOW: Rgb = Rgb(0xD2, 0xA8, 0x3E);
/// 别的 lane 轮换的颜色：加、删用的绿、红，再加黄、青、橙，深浅底色上都看得清，不和上面两种撞色。
const LANE_COLORS: [Rgb; 5] = [ADDED, TAG_YELLOW, Rgb(0x39, 0xB8, 0xC6), REMOVED, Rgb(0xE0, 0x8A, 0x3C)];

fn lane_color(color: LaneColor) -> Rgb {
    match color {
        LaneColor::Current => CURRENT_LANE,
        LaneColor::Remote => REMOTE_LANE,
        LaneColor::Other(index) => LANE_COLORS[index % LANE_COLORS.len()],
    }
}
/// 一条 lane 的宽度。lane 多时压窄，整个图不超过 `MAX_GRAPH_WIDTH`，最窄 `MIN_LANE_WIDTH`；
/// 再多的 lane 画到图的右边界为止，截掉。
const LANE_WIDTH: f32 = 10.;
const MAX_GRAPH_WIDTH: f32 = 80.;
const MIN_LANE_WIDTH: f32 = 4.;
/// 一行最多显示几个引用标签，其余合成「+N」。
const MAX_REF_LABELS: usize = 2;
/// 引用标签最宽这么宽，再长的截断。这里到 `MORE_LABEL_WIDTH`
/// 都是基准字号下的点数，跟着界面字号等比缩放。
const MAX_LABEL_WIDTH: f32 = 90.;
/// 说明首行至少留这么宽：放不下时先不显示日期，再少显示标签。
const MIN_SUBJECT_WIDTH: f32 = 80.;
/// 行尾日期占的宽度，和「+N」占的宽度。
const DATE_WIDTH: f32 = 56.;
const MORE_LABEL_WIDTH: f32 = 22.;
/// 鼠标移到「加载更多」那一行时链接的底色变亮，用这个组名。
const GRAPH_MORE_GROUP: &str = "git-graph-more";
/// 文件比提交、块头比文件往右缩进的宽度。
const INDENT: f32 = 12.;
/// 图表展开着时没拖过的高度占面板标题以下的几成；最矮这么高。
const GRAPH_SHARE: f32 = 0.4;
const GRAPH_MIN_HEIGHT: f32 = 90.;

/// 图表里一个提交的右键菜单项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitOp {
    CopyId,
    Checkout,
    CreateBranch,
    /// 撤销 HEAD 指着的这个提交。
    UndoCommit,
    /// 把上游 `upstream`（如 `origin/main`）在远端退回这个提交的父提交。
    UndoPush {
        upstream: String,
    },
}

/// 对根目录是 `repo` 的仓库里提交号是 `id` 的提交做 `op`。
#[derive(Clone, PartialEq, Action)]
#[action(namespace = runode, no_json)]
pub struct GitCommitAction {
    pub repo: PathBuf,
    pub id: String,
    pub op: CommitOp,
}

/// 辅助工具加减一下，图表高这么多。
const GRAPH_STEP: f32 = ROW_HEIGHT * 3.;

/// 图表的标题加 `rows` 这些行画全要多高，`scale` 是界面字号的倍数。历史还在读（只有一行
/// `GraphNote::Loading`）或还没有行时没有上限：读到了再按行数收，高度不来回跳。
fn graph_content(rows: &[GitRow], scale: f32) -> f32 {
    if matches!(rows, [] | [GitRow::GraphNote(_, GraphNote::Loading)]) {
        return f32::INFINITY;
    }
    (ROW_HEIGHT + 4. + rows.len() as f32 * ROW_HEIGHT) * scale
}

/// 图有 `lanes` 条 lane 时一条 lane 画多宽，以及整个图多宽。
fn lane_geometry(lanes: usize) -> (f32, f32) {
    let lanes = lanes.max(1) as f32;
    let lane = (MAX_GRAPH_WIDTH / lanes).clamp(MIN_LANE_WIDTH, LANE_WIDTH);
    (lane, (lane * lanes).min(MAX_GRAPH_WIDTH))
}

impl GitPanel {
    /// 图表展开着、显示的仓库还没读过或者变了时，在后台读一遍。
    pub(crate) fn sync_graphs(&mut self, cx: &mut Context<Self>) {
        if self.options.graph_collapsed {
            return;
        }
        let panel = self.state();
        let Some(git) = panel.git.as_ref() else {
            return;
        };
        let Some(repo) = git.get(panel.graph_repo(git)) else {
            return;
        };
        if panel.repos.get(&repo.root).is_none_or(|state| state.graph.needs_read(&repo.info)) {
            let (repo, info) = (panel.project.repo(repo.repo()), repo.info.clone());
            self.load_history(repo, info, cx);
        }
    }

    /// 面板底部的图表：标题一行，点了收起展开；展开时下面是提交的列表，高度由标题上沿的分隔线
    /// 拖动，双击分隔线恢复默认高度。
    pub(crate) fn render_graph_pane(&self, git: &git::Repos, cx: &mut Context<Self>) -> Div {
        let panel = self.state();
        let open = !self.options.graph_collapsed;
        let fg_hsla = cx.theme().foreground;
        let repo = git.get(panel.graph_repo(git));
        let name = repo.filter(|_| panel.multi(git)).map(repo_name);
        let root = repo.map(|repo| repo.root.clone());
        let title = rust_i18n::t!("git.section.graph").into_owned();
        let header = div()
            .id("git-graph-header")
            .role(Role::Button)
            .aria_label(title.clone())
            .aria_expanded(open)
            .when_some(name.clone(), |header, name| header.aria_description(name))
            .flex_none()
            .h(scaled(ROW_HEIGHT + 4.))
            .w_full()
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .border_t_1()
            .border_color(cx.theme().border)
            .text_color(fg_hsla)
            .hover(|header| header.bg(cx.theme().surface_hover))
            .child(chevron(open, cx))
            .child(
                div()
                    .flex_none()
                    .text_size(FontSize::Small)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(FontSize::Small)
                    .text_color(cx.theme().muted_foreground)
                    .children(name),
            )
            .when_some(root.filter(|_| open), |header, root| {
                header.child(self.header_button(
                    "git-graph-refresh",
                    REFRESH_ICON,
                    Some(rust_i18n::t!("git.graph.refresh").into_owned()),
                    cx,
                    move |this, _, cx| this.refresh_graph(&root, cx),
                ))
            })
            .on_press_down(cx, |this, _, cx| {
                this.options.graph_collapsed = !this.options.graph_collapsed;
                cx.emit(GitPanelEvent::OptionsChanged);
                cx.notify();
            });
        let pane = div()
            .debug_selector(|| "git-graph-pane".into())
            .relative()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .child(header);
        if !open {
            return pane;
        }
        let list = div()
            .id("git-graph")
            .role(Role::Tree)
            .aria_label(title)
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .on_scroll(keep_scroll(scrolled(&panel.graph_scroll)))
            .child(
                uniform_list(
                    "git-graph-rows",
                    panel.graph_rows.len(),
                    cx.processor(move |this, range: Range<usize>, _, cx| this.render_graph_rows(range, cx)),
                )
                .track_scroll(&panel.graph_scroll)
                .flex_1(),
            );
        // 没拖过时不比内容高，提交少的仓库把地方让给上面的改动。
        let content = graph_content(&panel.graph_rows, font_size::scale(cx));
        let pane = match self.options.graph_height {
            Some(height) => pane.h(px(height)),
            None => pane.h(relative(GRAPH_SHARE)).when(content.is_finite(), |pane| pane.max_h(px(content))),
        };
        let pressed = |this: &mut Self, double: bool, cx: &mut Context<Self>| {
            if double {
                this.options.graph_height = None;
                cx.emit(GitPanelEvent::OptionsChanged);
            } else {
                cx.emit(GitPanelEvent::StartGraphResize);
            }
        };
        // 从画出来的高度加减：拖过的高度放不下时画的比它矮。
        let nudge = |this: &mut Self, delta: f32, _: &mut Window, cx: &mut Context<Self>| {
            let Some(shown) = this.page.bounds_for_item(1) else { return };
            let height = f32::from(shown.size.height) + delta * GRAPH_STEP;
            this.options.graph_height = Some(height.max(GRAPH_MIN_HEIGHT));
            cx.emit(GitPanelEvent::OptionsChanged);
        };
        let label = rust_i18n::t!("git.graph.resize").into_owned();
        let handle = split_handle("git-graph-divider", true, label, cx, pressed, nudge)
            .absolute()
            .left_0()
            .top(px(-DIVIDER_GRAB_WIDTH / 2.))
            .w_full()
            .h(px(DIVIDER_GRAB_WIDTH));
        // 份额取得很大，面板放不下时先缩图表。
        pane.flex_shrink(1000.).min_h(px(GRAPH_MIN_HEIGHT)).child(list).child(handle)
    }

    /// 拖动图表上沿的分隔线，上沿跟到窗口里的纵坐标 `y`。app 跟着鼠标调，调完让页重画。
    pub fn resize_graph(&mut self, y: f32) {
        let bottom = f32::from(self.page.bounds().bottom());
        self.options.graph_height = Some((bottom - y).max(GRAPH_MIN_HEIGHT));
    }

    /// 图表的列表里看得见的那些行。
    fn render_graph_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let panel = self.state();
        let Some(git) = &panel.git else {
            return Vec::new();
        };
        range
            .filter_map(|ix| panel.graph_rows.get(ix).map(|row| (ix, *row)))
            .map(|(ix, row)| self.render_git_row(ix, row, git, cx))
            .collect()
    }

    /// 在后台读 `repo` 的历史，读完换上、重排行。
    fn load_history(&mut self, repo: ProjectRepo, info: git::RepoInfo, cx: &mut Context<Self>) {
        let ws = self.ws;
        let root = repo.root.clone();
        let panel = self.state_mut();
        let graph = &mut panel.repo_mut(&root).graph;
        graph.loading = true;
        graph.stale = false;
        let limit = graph.limit();
        // 「加载更多」那一行换成「正在读取」。
        panel.relayout();
        let job = cx.background_spawn(async move { repo.history(limit) });
        cx.spawn(async move |this, cx| {
            let history = job.await;
            this.update(cx, |this, cx| {
                let Some(panel) = this.workspaces.get_mut(&ws) else {
                    return;
                };
                let graph = &mut panel.repo_mut(&root).graph;
                graph.loading = false;
                graph.read_for = Some(info);
                graph.lanes =
                    history.as_ref().map_or(0, |history| history.rows.iter().map(|row| row.width).max().unwrap_or(0));
                graph.history = Some(history.map_err(|err| crate::git_view::git_error_text(&err)));
                panel.relayout();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 根目录是 `root` 的仓库的图表下次显示时重读。
    pub(crate) fn refresh_graph(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.state_mut().repo_mut(root).graph.stale = true;
        cx.notify();
    }

    /// 刷新时所有仓库的图表都重读。
    pub(crate) fn refresh_graphs(&mut self) {
        for repo in self.state_mut().repos.values_mut() {
            repo.graph.stale = true;
        }
    }

    /// 「加载更多」：多读一页。
    /// 读的期间再点不算，免得一下子叠上好几页。
    fn load_more_commits(&mut self, root: &Path, cx: &mut Context<Self>) {
        let graph = &mut self.state_mut().repo_mut(root).graph;
        if graph.loading {
            return;
        }
        graph.limit = graph.limit() + GRAPH_PAGE;
        graph.stale = true;
        self.sync_graphs(cx);
        cx.notify();
    }

    /// 展开或收起第 `ci` 个提交；展开时在后台读它改了什么。
    fn toggle_commit(&mut self, root: &Path, ci: usize, cx: &mut Context<Self>) {
        let ws = self.ws;
        let panel = self.state_mut();
        let Some(commit) = panel.repos.get(root).and_then(|repo| repo.graph.commit(ci)).cloned() else {
            return;
        };
        let Some(repo) = panel.snapshot(root).map(git::Snapshot::repo) else {
            return;
        };
        let repo = panel.project.repo(repo);
        let load = panel.toggle_commit(root, &commit.id);
        cx.notify();
        if !load {
            return;
        }
        let root = root.to_path_buf();
        let job = cx.background_spawn(async move {
            let changes = repo.commit_changes(&commit);
            (commit.id, changes)
        });
        cx.spawn(async move |this, cx| {
            let (commit, changes) = job.await;
            this.update(cx, |this, cx| {
                let Some(panel) = this.workspaces.get_mut(&ws) else {
                    return;
                };
                let graph = &mut panel.repo_mut(&root).graph;
                // 读的时候又收起来了就不要了。
                if !graph.expanded.contains(&commit) {
                    return;
                }
                let changes = match changes {
                    Ok(files) => CommitChanges::Ready(files),
                    Err(_) => CommitChanges::Failed,
                };
                graph.changes.insert(commit, changes);
                panel.relayout();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 提交的右键菜单：复制提交号、切到这个提交、从这里新建分支、撤销提交和撤销推送。
    pub(crate) fn git_commit_action(&mut self, action: &GitCommitAction, window: &mut Window, cx: &mut Context<Self>) {
        let root = action.repo.clone();
        let id = action.id.clone();
        match &action.op {
            CommitOp::CopyId => cx.write_to_clipboard(ClipboardItem::new_string(id)),
            CommitOp::Checkout => {
                let short: String = id.chars().take(7).collect();
                let title = rust_i18n::t!("git.graph.checkout_title", id = short).into_owned();
                let detail = rust_i18n::t!("git.graph.checkout_detail").into_owned();
                let confirm = rust_i18n::t!("git.graph.checkout_confirm").into_owned();
                self.confirm_git(PromptLevel::Info, title, detail, confirm, window, cx, move |this, window, cx| {
                    this.run_git(
                        &root,
                        Busy::Checkout,
                        window,
                        cx,
                        move |repo| repo.checkout_detached(&id),
                        |_, (), _, _| {},
                    );
                });
            }
            CommitOp::CreateBranch => {
                cx.emit(GitPanelEvent::OpenBranchPicker { root, create_only: true, start: Some(id) });
            }
            CommitOp::UndoCommit => self.undo_last_commit(&root, Some(id), window, cx),
            CommitOp::UndoPush { upstream } => {
                let short: String = id.chars().take(7).collect();
                let title = rust_i18n::t!("git.graph.undo_push_title", id = short).into_owned();
                let detail = rust_i18n::t!("git.graph.undo_push_detail", upstream = upstream).into_owned();
                let confirm = rust_i18n::t!("git.graph.undo_push_confirm").into_owned();
                self.confirm_git(PromptLevel::Warning, title, detail, confirm, window, cx, move |this, window, cx| {
                    this.run_git(&root, Busy::Push, window, cx, move |repo| repo.undo_push(&id), |_, (), _, _| {});
                });
            }
        }
    }

    /// `head`：HEAD 指着这个提交；`upstream`：当前分支的上游指着这个提交时是上游的名字。
    fn open_commit_menu_at(
        &mut self,
        position: gpui::Point<Pixels>,
        root: PathBuf,
        id: String,
        head: bool,
        upstream: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let enabled = self.state().busy(&root).is_none();
        let item = |key: &str, op, enabled| {
            let action = GitCommitAction { repo: root.clone(), id: id.clone(), op };
            Some(MenuItem::new(rust_i18n::t!(key), Box::new(action), enabled, cx))
        };
        let items = vec![
            item("git.graph.copy_id", CommitOp::CopyId, true),
            None,
            item("git.graph.checkout", CommitOp::Checkout, enabled),
            item("git.graph.create_branch", CommitOp::CreateBranch, enabled),
            None,
            item("git.graph.undo_commit", CommitOp::UndoCommit, enabled && head),
            item(
                "git.graph.undo_push",
                CommitOp::UndoPush { upstream: upstream.clone().unwrap_or_default() },
                enabled && upstream.is_some(),
            ),
        ];
        let target = self.focus.clone();
        self.open_context_menu(position, items, target, cx);
    }

    /// 根目录是 `root` 的仓库的图表状态。
    fn graph(&self, root: &Path) -> Option<&Graph> {
        self.state().repos.get(root).map(|repo| &repo.graph)
    }

    /// 展开的提交下面那几行左边的线：第 `ci` 个提交往下走的 lane 接着画实线穿过去，下面的提交才
    /// 连得上。叠在行的左边，不占地方，行里的内容照旧缩进。
    fn lanes_below(&self, root: &Path, ci: usize) -> Option<impl IntoElement> {
        let graph = self.graph(root)?;
        let row = graph.history.as_ref()?.as_ref().ok()?.rows.get(ci)?;
        let (lane, width) = lane_geometry(graph.lanes);
        Some(div().absolute().left(px(8.)).top_0().h_full().child(lanes_tail(row, lane, width, false)))
    }

    /// 图表里的一个提交：左边的线和点，引用标签，说明首行，行尾多久以前。
    pub(crate) fn render_commit(&self, repo: &git::Snapshot, ci: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(graph) = self.graph(&repo.root) else {
            return div().into_any_element();
        };
        let history = graph.history.as_ref().and_then(|history| history.as_ref().ok());
        let (Some(commit), Some(row)) = (graph.commit(ci), history.and_then(|history| history.rows.get(ci))) else {
            return div().into_any_element();
        };
        let (lane, width) = lane_geometry(graph.lanes);
        let bg = side_panel_bg(cx.global::<AppConfig>().0.window_style == WindowStyle::Cards, cx);
        let dim = cx.theme().muted_foreground;
        let head = commit.refs.iter().any(|r| matches!(r.kind, RefKind::Head | RefKind::CurrentBranch));
        let when = commit.time.map(super::ago::ago);
        let mut detail = [Some(commit.author.as_str()), when.as_deref(), Some(commit.short_id())]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        if !commit.refs.is_empty() {
            let names: Vec<_> = commit.refs.iter().map(|r| r.name.as_str()).collect();
            detail.push_str(&format!("\n{}", names.join(", ")));
        }
        let tip = format!("{}\n{detail}", commit.subject);
        let expanded = graph.expanded.contains(&commit.id);
        let root = repo.root.clone();
        let id = commit.id.clone();
        let upstream = repo
            .info
            .upstream
            .clone()
            .filter(|upstream| commit.refs.iter().any(|r| r.kind == RefKind::Remote && r.name == *upstream));
        // 下面估的宽度都是基准字号下的点数，面板和图的宽度先折成同样的单位再比。
        let scale = font_size::scale(cx);
        let fit = fit_commit_row(self.state().width / scale, width / scale, commit);
        let labels = ref_labels(commit, fit.labels, cx);
        self.git_row(SharedString::from(format!("git-commit-{id}")), 0., cx)
            .role(Role::TreeItem)
            .aria_level(1)
            .aria_expanded(expanded)
            .aria_label(commit.subject.clone())
            .aria_description(detail)
            .tooltip(tooltip(tip, None))
            .child(lanes_canvas(row.clone(), lane, width, commit.parents.len() > 1, head, bg))
            .children(labels)
            .child(
                div()
                    .flex_1()
                    .min_w(px(40.))
                    .truncate()
                    .when(head, |subject| subject.font_weight(gpui::FontWeight::SEMIBOLD))
                    .child(commit.subject.clone()),
            )
            .when_some(when.filter(|_| fit.date), |row, when| {
                row.child(
                    div()
                        .flex_none()
                        .max_w(scaled(DATE_WIDTH))
                        .truncate()
                        .text_size(FontSize::Small)
                        .text_color(dim)
                        .child(when),
                )
            })
            .on_press_down(cx, {
                let root = root.clone();
                move |this, _, cx| this.toggle_commit(&root, ci, cx)
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_commit_menu_at(event.position, root.clone(), id.clone(), head, upstream.clone(), cx);
                }),
            )
            .into_any_element()
    }

    /// 展开的提交下面它改的一个文件：状态字母、文件名、所在目录和加减了多少行。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_commit_file(
        &self,
        ix: usize,
        repo: &git::Snapshot,
        ci: usize,
        fi: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(graph) = self.graph(&repo.root) else {
            return div().into_any_element();
        };
        let (Some(commit), Some(file)) = (graph.commit(ci), graph.file(ci, fi)) else {
            return div().into_any_element();
        };
        let (_, width) = lane_geometry(graph.lanes);
        let panel = &self.state();
        let depth = panel.graph_depth.get(ix).copied().unwrap_or(0) as f32;
        let tree = panel.tree;
        let name = base_name(&file.path);
        // 以树形式查看时所在目录已经在上面的行里了，不再写。
        let dir = if tree {
            String::new()
        } else {
            file.path.parent().map(|dir| dir.display().to_string()).unwrap_or_default()
        };
        let dim = cx.theme().muted_foreground;
        let side = DiffSide::Commit { id: commit.id.clone(), parent: commit.parents.first().cloned() };
        let target = Diff { root: repo.root.clone(), rel: file.path.clone(), old_rel: file.old_path.clone(), side };
        let open = target.clone();
        let row_id = format!("git-commit-file-{}-{}", commit.id, file.path.display());
        self.git_row(SharedString::from(row_id), 0., cx)
            .role(Role::TreeItem)
            .aria_level(depth as usize + 2)
            .aria_label(name.clone())
            .aria_description(file_description(file, &dir))
            .relative()
            .children(self.lanes_below(&repo.root, ci))
            .pl(px(8. + width + INDENT * (depth + 1.)))
            .when(tree, |row| row.child(div().flex_none().w(px(12.))))
            .child(img(file_icon(&name)).flex_none().size(px(14.)))
            .child(
                div()
                    .id("name")
                    .flex_initial()
                    .min_w_0()
                    .truncate()
                    .tooltip(tooltip(file.path.display().to_string(), None))
                    .child(name),
            )
            .child(div().flex_1().min_w_0().truncate().text_size(FontSize::Small).text_color(dim).child(dir))
            .when(file.added > 0, |row| row.child(added_label(file.added)))
            .when(file.removed > 0, |row| row.child(removed_label(file.removed)))
            .child(status_letter(file.status))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    // 最后点的不再是改动的文件，`InsertFilePath` 不打之前点过的那个。
                    this.clicked = None;
                    cx.emit(target.open(event.click_count));
                }),
            )
            .on_a11y_action(AccessibleAction::Click, a11y_open_diff(open, cx))
            .into_any_element()
    }

    /// 以树形式查看时展开的提交下面的一个目录，点了展开收起。
    pub(crate) fn render_commit_dir(&self, ix: usize, di: usize, ci: usize, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.state();
        let Some(dir) = panel.dirs.get(di) else {
            return div().into_any_element();
        };
        let depth = panel.graph_depth.get(ix).copied().unwrap_or(0) as f32;
        let width = self.graph(&dir.root).map_or(0., |graph| lane_geometry(graph.lanes).1);
        let last = base_name(&dir.path);
        let commit = self.graph(&dir.root).and_then(|graph| graph.commit(ci)).map(|commit| commit.id.clone());
        let row_id = format!("git-commit-dir-{}-{}", commit.unwrap_or_default(), dir.path.display());
        self.git_row(SharedString::from(row_id), 0., cx)
            .role(Role::TreeItem)
            .aria_level(depth as usize + 2)
            .aria_expanded(dir.expanded)
            .aria_label(dir.name.clone())
            .relative()
            .children(self.lanes_below(&dir.root, ci))
            .pl(px(8. + width + INDENT * (depth + 1.)))
            .child(chevron(dir.expanded, cx))
            .child(img(folder_icon(&last, dir.expanded)).flex_none().size(px(14.)))
            .child(div().flex_1().min_w_0().truncate().child(dir.name.clone()))
            .on_press_down(cx, move |this, _, cx| {
                this.state_mut().toggle_dir(di);
                cx.notify();
            })
            .into_any_element()
    }

    /// 图表里不是提交的那一行。读到了提交以后的「加载更多」和「正在读取」接在最后一个提交下面：
    /// 还往下走的 lane 画成虚线，文字和说明首行对齐；「加载更多」是带向下箭头的链接，点了多读
    /// 一页。还没有提交时的说明缩进写在开头。
    pub(crate) fn render_graph_note(
        &self,
        repo: &git::Snapshot,
        note: GraphNote,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text = match note {
            GraphNote::Loading => rust_i18n::t!("git.graph.loading"),
            GraphNote::Failed => rust_i18n::t!("git.graph.failed"),
            GraphNote::Empty => rust_i18n::t!("git.no_commits"),
            GraphNote::More => rust_i18n::t!("git.graph.more"),
        };
        let graph = self.graph(&repo.root);
        let last = graph
            .and_then(|graph| graph.history.as_ref()?.as_ref().ok()?.rows.last())
            .map(|row| (row, lane_geometry(graph.map_or(0, |graph| graph.lanes))));
        // 「加载更多」报成按钮，其余是一句说明。
        let row = self.git_row(repo_id(&format!("git-graph-note-{note:?}"), &repo.root), 0., cx).map(|row| {
            if note == GraphNote::More {
                row.role(Role::Button).aria_label(text.clone().into_owned())
            } else {
                row.aria_static_text(text.clone().into_owned())
            }
        });
        let Some((last, (lane, width))) = last else {
            return row
                .pl(px(8. + INDENT))
                .italic()
                .text_color(cx.theme().muted_foreground)
                .child(text.into_owned())
                .into_any_element();
        };
        let row = row.child(lanes_tail(last, lane, width, true));
        if note != GraphNote::More {
            return row.italic().text_color(cx.theme().muted_foreground).child(text.into_owned()).into_any_element();
        }
        let accent = hsla(RENAMED);
        let root = repo.root.clone();
        row.child(
            div()
                .flex_none()
                .h(scaled(18.))
                .px(px(6.))
                .ml(px(-6.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .gap(px(4.))
                .text_color(accent)
                .group_hover(GRAPH_MORE_GROUP, |link| link.bg(accent.opacity(0.15)))
                .child(svg().flex_none().path(ARROW_DOWN_ICON).size(px(12.)).text_color(accent))
                .child(text.into_owned()),
        )
        .group(GRAPH_MORE_GROUP)
        .cursor_pointer()
        .on_press_down(cx, move |this, _, cx| this.load_more_commits(&root, cx))
        .into_any_element()
    }

    /// 展开的提交下面不列文件时的说明。
    pub(crate) fn render_commit_note(
        &self,
        repo: &git::Snapshot,
        ci: usize,
        note: CommitNote,
        cx: &gpui::App,
    ) -> AnyElement {
        let text = match note {
            CommitNote::Loading => rust_i18n::t!("git.graph.loading_changes"),
            CommitNote::Failed => rust_i18n::t!("git.graph.changes_failed"),
            CommitNote::Empty => rust_i18n::t!("git.graph.no_files"),
        };
        let width = self.graph(&repo.root).map_or(0., |graph| lane_geometry(graph.lanes).1);
        let commit = self.graph(&repo.root).and_then(|graph| graph.commit(ci)).map(|commit| commit.id.clone());
        let row_id = format!("git-commit-note-{}", commit.unwrap_or_default());
        self.git_row(SharedString::from(row_id), 0., cx)
            .aria_static_text(text.clone().into_owned())
            .relative()
            .children(self.lanes_below(&repo.root, ci))
            .pl(px(8. + width + INDENT))
            .italic()
            .text_color(cx.theme().muted_foreground)
            .child(text.into_owned())
            .into_any_element()
    }
}

/// 一行提交里放得下什么：显示几个引用标签，显不显示日期。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fit {
    labels: usize,
    date: bool,
}

/// 估一个引用标签多宽。
fn label_width(name: &str) -> f32 {
    (name.chars().count() as f32 * 6. + 12.).min(MAX_LABEL_WIDTH)
}

/// 面板 `panel` 宽、图 `graph` 宽时这一行放得下什么：说明首行至少留 `MIN_SUBJECT_WIDTH`，不够时
/// 先不显示日期，再从后往前少显示标签（少了的合进「+N」）。面板宽度还不知道时都显示。
fn fit_commit_row(panel: f32, graph: f32, commit: &Commit) -> Fit {
    let shown = commit.refs.len().min(MAX_REF_LABELS);
    if panel <= 0. {
        return Fit { labels: shown, date: true };
    }
    // 两边留白 16，各部分之间的间隔 6。
    let room = panel - 16. - graph - 6.;
    let labels = |count: usize| {
        let more = if commit.refs.len() > count { MORE_LABEL_WIDTH + 6. } else { 0. };
        commit.refs.iter().take(count).map(|r| label_width(&r.name) + 6.).sum::<f32>() + more
    };
    if room - labels(shown) - DATE_WIDTH - 6. >= MIN_SUBJECT_WIDTH {
        return Fit { labels: shown, date: true };
    }
    let count = (0..=shown).rev().find(|&count| room - labels(count) >= MIN_SUBJECT_WIDTH).unwrap_or(0);
    Fit { labels: count, date: false }
}

/// `2 days ago` 这样的相对时间缩成 `2 days`，行尾放得下；tooltip 里是完整的。
/// 指向提交的引用的前 `shown` 个小标签：HEAD 所在的分支（或分离的 HEAD）实心突出，本地分支描边，
/// 远端分支淡一些、描 lane 推上去那段的紫色，tag 带黄色；太长的截断。其余的合成「+N」。
fn ref_labels(commit: &Commit, shown: usize, cx: &gpui::App) -> Vec<gpui::Div> {
    let fg_hsla = cx.theme().foreground;
    let mut labels: Vec<_> = commit
        .refs
        .iter()
        .take(shown)
        .map(|r| {
            let label = div()
                .flex_none()
                .max_w(scaled(MAX_LABEL_WIDTH))
                .h(scaled(16.))
                .px(px(5.))
                .rounded(px(8.))
                .flex()
                .items_center()
                .text_size(FontSize::Tiny)
                .border_1()
                .overflow_hidden();
            let label = match r.kind {
                RefKind::Head | RefKind::CurrentBranch => label
                    .bg(hsla(RENAMED))
                    .border_color(hsla(RENAMED))
                    .text_color(gpui::white())
                    .font_weight(gpui::FontWeight::SEMIBOLD),
                RefKind::Branch => label.border_color(fg_hsla.opacity(0.35)).text_color(fg_hsla),
                RefKind::Remote => {
                    label.border_color(hsla(REMOTE_LANE).opacity(0.6)).text_color(cx.theme().subtle_foreground)
                }
                RefKind::Tag => label
                    .bg(hsla(cx.theme().bg_rgb().mix(TAG_YELLOW, 0.18)))
                    .border_color(hsla(TAG_YELLOW).opacity(0.5))
                    .text_color(fg_hsla),
            };
            label.child(div().min_w_0().truncate().child(r.name.clone()))
        })
        .collect();
    if commit.refs.len() > shown {
        labels.push(
            div()
                .flex_none()
                .text_size(FontSize::Tiny)
                .text_color(cx.theme().muted_foreground)
                .child(format!("+{}", commit.refs.len() - shown)),
        );
    }
    labels
}

/// 提交 `last` 下面不是提交的那一行的线：`last` 底下还往下走的 lane 竖着穿过去。`dashed` 时画成
/// 淡色的虚线，接在最后一个提交下面表示后面还有；否则是实线，接到下面的提交。
fn lanes_tail(last: &GraphRow, lane: f32, width: f32, dashed: bool) -> impl IntoElement {
    let mut lanes: Vec<_> = last
        .lines
        .iter()
        .filter(|line| line.half == Half::Bottom)
        .map(|line| (line.to, lane_color(line.color)))
        .collect();
    lanes.sort_by_key(|&(column, _)| column);
    lanes.dedup_by_key(|&mut (column, _)| column);
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, (), window, _| {
            let left = f32::from(bounds.origin.x);
            let top = f32::from(bounds.origin.y);
            let height = f32::from(bounds.size.height);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for &(column, color) in &lanes {
                    let x = left + lane * (column as f32 + 0.5) - 0.75;
                    if !dashed {
                        let line = Bounds::new(point(px(x), px(top)), gpui::size(px(1.5), px(height)));
                        window.paint_quad(fill(line, hsla(color)));
                        continue;
                    }
                    let mut y = top;
                    while y < top + height {
                        let dash = Bounds::new(point(px(x), px(y)), gpui::size(px(1.5), px(3.)));
                        window.paint_quad(fill(dash, hsla(color).opacity(0.5)));
                        y += 5.;
                    }
                }
            });
        },
    )
    .flex_none()
    .w(px(width))
    .h_full()
}

/// 一行的线和点。线：上半段从行顶连到点的高度，下半段从点的高度连到行底，换列的用曲线连。点：
/// 合并提交是空心的，HEAD 大一圈。超出图宽的 lane 截掉，点贴在右边界上。
fn lanes_canvas(row: GraphRow, lane: f32, width: f32, merge: bool, head: bool, bg: Hsla) -> impl IntoElement {
    let color = |color: LaneColor| hsla(lane_color(color));
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, (), window, _| {
            let left = f32::from(bounds.origin.x);
            let top = f32::from(bounds.origin.y);
            let height = f32::from(bounds.size.height);
            let x = |column: usize| left + lane * (column as f32 + 0.5);
            let (mid, bottom) = (top + height / 2., top + height);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for line in &row.lines {
                    let (y0, y1) = match line.half {
                        Half::Top => (top, mid),
                        Half::Bottom => (mid, bottom),
                    };
                    let (x0, x1) = (x(line.from), x(line.to));
                    let mut path = PathBuilder::stroke(px(1.5));
                    path.move_to(point(px(x0), px(y0)));
                    if line.from == line.to {
                        path.line_to(point(px(x1), px(y1)));
                    } else {
                        let ym = (y0 + y1) / 2.;
                        path.cubic_bezier_to(point(px(x1), px(y1)), point(px(x0), px(ym)), point(px(x1), px(ym)));
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color(line.color));
                    }
                }
                let radius = if head { 4.5 } else { 3.5 };
                let cx = x(row.column).min(left + width - radius);
                let dot =
                    Bounds::new(point(px(cx - radius), px(mid - radius)), gpui::size(px(radius * 2.), px(radius * 2.)));
                let dot_color: Hsla = color(row.color);
                let fill = if merge && !head { bg } else { dot_color };
                window.paint_quad(quad(dot, px(radius), fill, px(1.5), dot_color, BorderStyle::default()));
            });
        },
    )
    .flex_none()
    .w(px(width))
    .h_full()
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc};

    use super::{super::CHANGES_MIN_HEIGHT, *};
    use crate::ui::theme::Theme;
    use gpui::{Entity, Point, Render, ScrollEvent, TestAppContext, VisualTestContext};
    use runode_git::CommitRef;

    fn commit(refs: &[&str]) -> Commit {
        Commit {
            id: "a".repeat(40),
            parents: Vec::new(),
            subject: "subject".into(),
            author: String::new(),
            time: None,
            refs: refs.iter().map(|&name| CommitRef { name: name.into(), kind: RefKind::Branch }).collect(),
        }
    }

    #[test]
    fn narrow_rows_drop_the_date_then_labels() {
        let two = commit(&["main", "origin/main"]);
        assert_eq!(fit_commit_row(320., 20., &two), Fit { labels: 2, date: true });
        // 窄了先不要日期，再少显示标签，说明首行总留着最小宽度。
        assert_eq!(fit_commit_row(250., 20., &two), Fit { labels: 2, date: false });
        assert_eq!(fit_commit_row(200., 20., &two), Fit { labels: 1, date: false });
        assert_eq!(fit_commit_row(140., 20., &two), Fit { labels: 0, date: false });
        // 很长的分支名按最大宽度算，会被截断。
        let long = commit(&[&"x".repeat(60)]);
        assert_eq!(label_width(&long.refs[0].name), MAX_LABEL_WIDTH);
        assert_eq!(fit_commit_row(0., 20., &long), Fit { labels: 1, date: true });
    }

    /// 一个 `height` 高的 Git 面板，比窗口矮：右侧那一栏里还吸附着别的东西。
    struct Column {
        panel: Entity<GitPanel>,
        height: f32,
    }

    impl Render for Column {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(280.)).h(px(self.height)).child(self.panel.clone())
        }
    }

    /// 仓库（和 `sub` 时它的一个子模块）各有 `files` 个改动的文件、图表的历史还在读时的面板。
    fn column(files: usize, sub: bool) -> (Entity<Column>, &'static mut VisualTestContext) {
        let repo = |prefix: &str, kind| {
            let unstaged = (0..files).map(|ix| git::FileDiff {
                path: format!("{ix}.txt").into(),
                old_path: None,
                status: git::FileStatus::Modified,
                added: 1,
                removed: 0,
                hunks: Vec::new(),
                binary: false,
                truncated: false,
                gitlink: false,
            });
            git::Snapshot {
                root: Path::new("/r").join(prefix),
                git_dir: Path::new("/r").join(prefix).join(".git"),
                prefix: prefix.into(),
                kind,
                staged: Vec::new(),
                unstaged: unstaged.collect(),
                statuses: Default::default(),
                ignored: Default::default(),
                head_stats: Default::default(),
                info: Default::default(),
            }
        };
        let mut repos = git::Repos::new(repo("", git::RepoKind::Main));
        repos.subs.extend(sub.then(|| repo("lib", git::RepoKind::Submodule)));
        let cx = Box::leak(Box::new(TestAppContext::single()));
        cx.update(|cx| {
            cx.set_global(AppConfig(Default::default()));
            cx.set_global(font_size::UiFontSize(font_size::BASE));
            cx.set_global(Theme::new(Rgb(0, 0, 0), Rgb(255, 255, 255), [Rgb(0, 0, 0); 16]));
        });
        cx.add_window_view(|_, cx| {
            let panel = cx.new(|cx| {
                let mut panel = GitPanel::new(cx);
                panel.set_git(0, Some(Arc::new(repos)), cx);
                panel.state_mut().repo_mut(Path::new("/r")).graph.loading = true;
                panel
            });
            Column { panel, height: 0. }
        })
    }

    /// 面板改成 `height` 高、对它做 `change`，等画完。
    fn redraw(column: &Entity<Column>, height: f32, cx: &mut VisualTestContext, change: impl FnOnce(&mut GitPanel)) {
        column.update(cx, |column, cx| {
            column.height = height;
            column.panel.update(cx, |panel, cx| {
                change(panel);
                cx.notify();
            });
            cx.notify();
        });
        cx.run_until_parked();
    }

    #[test]
    fn the_graph_shares_the_panel_with_the_changes() {
        let (column, cx) = column(30, false);
        let graph = |cx: &mut VisualTestContext| cx.debug_bounds("git-graph-pane").unwrap();
        // 没拖过时占标题以下的四成。
        redraw(&column, 830., cx, |_| {});
        assert_eq!(graph(cx).size.height, px(320.));
        // 拖着分隔线时上沿跟着鼠标，拖到底也留着下限。
        redraw(&column, 830., cx, |panel| panel.resize_graph(600.));
        assert_eq!(graph(cx).top(), px(600.));
        redraw(&column, 830., cx, |panel| panel.resize_graph(825.));
        assert_eq!(graph(cx).size.height, px(GRAPH_MIN_HEIGHT));
        // 没拖过时不比内容高：读完了、没有提交，只有一行。
        redraw(&column, 830., cx, |panel| {
            panel.options.graph_height = None;
            let state = panel.state_mut();
            let info = state.git.as_ref().unwrap().main.info.clone();
            let graph = &mut state.repo_mut(Path::new("/r")).graph;
            (graph.loading, graph.read_for, graph.history) = (false, Some(info), Some(Err("no".into())));
            state.relayout();
        });
        assert_eq!(graph(cx).size.height, px(GRAPH_MIN_HEIGHT));
    }

    #[test]
    fn the_wheel_scrolls_the_list_before_the_page() {
        let wheel = |position: Point<Pixels>, y: f32, cx: &mut VisualTestContext| {
            let delta = gpui::ScrollDelta::Pixels(point(px(0.), px(y)));
            cx.simulate_event(ScrollEvent { position, delta, ..Default::default() });
        };
        let (one, cx) = column(30, false);
        redraw(&one, 220., cx, |_| {});
        let (list, page) = one.read_with(cx, |column, cx| {
            let panel = column.panel.read(cx);
            (panel.state().scroll.0.borrow().base_handle.clone(), panel.page.clone())
        });
        wheel(list.bounds().center(), -40., cx);
        assert_eq!((list.offset().y, page.offset().y), (px(-40.), px(0.)));
        // 列表滚到头了才轮到整页。
        wheel(list.bounds().center(), -5000., cx);
        assert!(page.offset().y < px(0.));

        let (several, cx) = column(30, true);
        redraw(&several, 130., cx, |_| {});
        let (list, page) = several.read_with(cx, |column, cx| {
            let panel = column.panel.read(cx);
            (panel.state().list.clone(), panel.page.clone())
        });
        assert!(page.max_offset().y > px(0.));
        wheel(list.viewport_bounds().center(), -40., cx);
        assert_eq!((list.scroll_px_offset_for_scrollbar().y, page.offset().y), (px(-40.), px(0.)));
    }

    #[test]
    fn several_repos_give_way_after_the_graph() {
        let (column, cx) = column(30, true);
        let page = column.read_with(cx, |column, cx| column.panel.read(cx).page.clone());
        let heights = || [0, 1].map(|ix| f32::from(page.bounds_for_item(ix).unwrap().size.height));
        // 放得下时图表再高也给改动列表留够地方。
        redraw(&column, 430., cx, |panel| panel.options.graph_height = Some(900.));
        let [changes, graph] = heights();
        assert!((changes - CHANGES_MIN_HEIGHT).abs() < 1. && (graph - 280.).abs() < 1., "{changes} {graph}");
        // 不够时图表先缩到下限，改动列表再缩，整页不用滚。
        redraw(&column, 220., cx, |_| {});
        let [changes, graph] = heights();
        assert!((changes - 100.).abs() < 1. && (graph - GRAPH_MIN_HEIGHT).abs() < 1., "{changes} {graph}");
        assert_eq!(page.max_offset().y, px(0.));
    }

    #[test]
    fn the_graph_never_covers_the_commit_area() {
        for files in [0, 30] {
            let (column, cx) = column(files, false);
            // 没拖过的、拖得比面板还高的、拖得比下限还矮的。
            for saved in [None, Some(900.), Some(10.)] {
                for height in [130., 220., 400., 800.] {
                    redraw(&column, height, cx, |panel| panel.options.graph_height = saved);
                    let commit = cx.debug_bounds("git-commit-area").unwrap();
                    let graph = cx.debug_bounds("git-graph-pane").unwrap();
                    let case = format!("{files} files, {saved:?} in {height}: {commit:?} {graph:?}");
                    assert!(graph.top() >= commit.bottom(), "{case}");
                    assert!(graph.size.height >= px(GRAPH_MIN_HEIGHT), "{case}");
                    // 放得下时面板里不留空、也不超出去。
                    if height >= 400. {
                        assert_eq!(graph.bottom(), px(height), "{case}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_graph_is_not_capped_while_its_history_loads() {
        // 在读、还没有行：没有上限，读到以后高度不跳。
        assert_eq!(graph_content(&[], 1.), f32::INFINITY);
        assert_eq!(graph_content(&[GitRow::GraphNote(0, GraphNote::Loading)], 1.), f32::INFINITY);
        // 读到了：标题加各行，跟着界面字号放大。读不了、没有提交的那一行也照行数算。
        let one = ROW_HEIGHT + 4. + ROW_HEIGHT;
        assert_eq!(graph_content(&[GitRow::Commit(0, 0)], 1.), one);
        assert_eq!(graph_content(&[GitRow::GraphNote(0, GraphNote::Empty)], 1.), one);
        assert_eq!(graph_content(&[GitRow::GraphNote(0, GraphNote::Failed)], 1.), one);
        assert_eq!(
            graph_content(&[GitRow::Commit(0, 0), GitRow::GraphNote(0, GraphNote::More)], 1.5),
            (one + ROW_HEIGHT) * 1.5
        );
    }

    #[test]
    fn squeezes_many_lanes() {
        assert_eq!(lane_geometry(3), (LANE_WIDTH, 30.));
        assert_eq!(lane_geometry(16), (5., 80.));
        assert_eq!(lane_geometry(40), (MIN_LANE_WIDTH, MAX_GRAPH_WIDTH));
    }
}
