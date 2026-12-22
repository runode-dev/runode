//! 看板的数据：宿主手里的任务和定时（`ClientMsg::ListTodos`），和任务会话现在的状态，全 app 一份；记录页翻的
//! 完成了的任务各个看板自己问（`Kanban::reload_history`）。
//!
//! 和宿主说话经 app 在启动时交进来的 `Host`（`watch`）。启动时问一次宿主，这一问也让宿主之后在看板变了时
//! 说一声（app 交进来的通知），说了就重问；换了一条连接也重问。卡片在哪一列要看任务会话里 agent 的状态，
//! 所以每次连同宿主里的会话一起问，全留着（记录页上完成已久的任务也要看会话还在不在），不轮询；不 attach，
//! 免得宿主把它们算成有界面连着。
//! 数据变了才重画开着的看板，各窗口只在各列的数（`tally`）变了时重画；刚开始的任务过宽限期时列会变、
//! 数据却不变，所以排一个定时器等到那时（`wait_for_grace`）。
//! 请求都在后台线程上等宿主回话。

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use anyhow::{Result, anyhow};
use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui::{App, Global, Task, WeakEntity};
use runode_protocol::{
    ClientMsg, HostMsg, SessionId, SessionInfo,
    todo::{Column, START_GRACE, Schedule, Todo, column},
};

use runode_types::agent::AgentState;

use crate::{
    agent_prompts::{self, Access},
    host_client::hosts::HostId,
    kanban::Kanban,
};

#[derive(Clone, Default, PartialEq)]
pub(crate) struct TodoData {
    /// 按先后（`Todo::rank`）排好的任务，完成了的只有近期的。
    pub(crate) todos: Vec<Todo>,
    /// 按建的先后排好的定时。
    pub(crate) schedules: Vec<Schedule>,
    /// 宿主里的会话现在的样子，任务按标识来查；不在里面的会话已经没了。
    pub(crate) sessions: HashMap<SessionId, SessionInfo>,
    /// 问不到看板的说明；请求没办成的原因由调用方弹提示条说。
    pub(crate) error: Option<String>,
}

/// 全 app 的那一份看板数据，换新时整个换掉。
#[derive(Default)]
struct Shared(Rc<TodoData>);

impl Global for Shared {}

/// 全 app 的看板数据；还没问到时是空的。
pub(crate) fn data(cx: &App) -> &TodoData {
    static EMPTY: std::sync::OnceLock<TodoData> = std::sync::OnceLock::new();
    cx.try_global::<Shared>().map_or_else(|| EMPTY.get_or_init(TodoData::default), |shared| &shared.0)
}

/// 全 app 的看板数据，不借着 `cx`：读它的同时还要改 `cx` 时用。
pub(crate) fn shared(cx: &App) -> Rc<TodoData> {
    cx.try_global::<Shared>().map(|shared| shared.0.clone()).unwrap_or_default()
}

/// 任务用到的会话。侧栏的后台会话一组不列它们，它们在看板上。
pub fn todo_sessions(cx: &App) -> HashSet<SessionId> {
    data(cx).todos.iter().filter_map(|todo| todo.session).collect()
}

/// 看板上的任务按列各有几张，侧栏的导航上显示。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// 需要你那一列。
    pub needs_you: usize,
    /// 待办那一列。
    pub todo: usize,
    /// 进行中那一列，加上会话里 agent 还在干活的完成了的任务。
    pub running: usize,
}

impl Global for Tally {}

/// 上一次算出的各列的数（`count_tally`）；还没问到看板时都是零。
pub fn tally(cx: &App) -> Tally {
    cx.try_global::<Tally>().copied().unwrap_or_default()
}

/// `data` 里的任务在 Unix 时间 `now` 时各列的数。完成了的任务的会话里 agent 还在干活时也算在跑：标成完成后
/// agent 可能接着干，侧栏上要看得出还有 agent 在跑。
fn tally_of(data: &TodoData, now: u64) -> Tally {
    let mut tally = Tally::default();
    for todo in &data.todos {
        let session = todo.session.and_then(|id| data.sessions.get(&id));
        match column(todo, session, now) {
            Column::NeedsYou => tally.needs_you += 1,
            Column::Todo => tally.todo += 1,
            Column::InProgress => tally.running += 1,
            Column::Done => {
                let working = session.filter(|info| !info.exited).and_then(|info| info.meta.agent);
                if working.is_some_and(|agent| agent.state == AgentState::Working) {
                    tally.running += 1;
                }
            }
        }
    }
    tally
}

/// 按现在的数据和时间重算各列的数，变了就重画各窗口。
fn count_tally(cx: &mut App) {
    let tally = tally_of(data(cx), crate::kanban::when::unix_now());
    if std::mem::replace(cx.default_global::<Tally>(), tally) != tally {
        cx.refresh_windows();
    }
}

/// 看板经它和宿主说话，app 启动时经 `watch` 交进来。`ask`、`list_sessions` 会等宿主回话，只在后台线程上调。
#[derive(Clone, Copy)]
pub struct Host {
    /// 发一条看板的请求（拿到请求编号造出消息），等宿主回话；宿主不认得看板时是给人看的原因。
    pub ask: fn(Step) -> Result<HostMsg>,
    /// 宿主里现在的会话。
    pub list_sessions: fn() -> Result<Vec<SessionInfo>>,
    /// 现在连着的宿主认得的看板级别（`runode_protocol::todo::BOARD_LEVEL`），没连着时为空。
    pub board: fn() -> Option<u32>,
    /// 读任务会话屏幕上从最后一个有字的行往上多少行，认 agent 的提问。
    pub read_screen: fn(SessionId, u32) -> Result<String>,
    /// 给任务会话按键，回答 agent 的提问。
    pub send_keys: fn(SessionId, Vec<String>) -> Result<()>,
}

impl Global for Host {}

impl Host {
    /// app 交进来的那个；还没交时什么都问不到。
    fn get(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or(Self {
            ask: |_| Err(anyhow!("no terminal host")),
            list_sessions: || Err(anyhow!("no terminal host")),
            board: || None,
            read_screen: |_, _| Err(anyhow!("no terminal host")),
            send_keys: |_, _| Err(anyhow!("no terminal host")),
        })
    }
}

/// 读任务会话屏幕的办法（`Host::read_screen`），只在后台线程上调。
pub(crate) fn read_screen(cx: &App) -> fn(SessionId, u32) -> Result<String> {
    Host::get(cx).read_screen
}

/// 连着的宿主认得的看板级别不到 `level`：发这一级的消息、带这一级的字段前先看它。没连着时为假，请求自己会
/// 报连不上，不说成宿主太旧。
pub(crate) fn host_below(cx: &App, level: u32) -> bool {
    (Host::get(cx).board)().is_some_and(|board| board < level)
}

/// 问到任务却没问到会话时，隔多久补问一次。
const SESSIONS_RETRY: Duration = Duration::from_secs(2);

/// 在后台跟着看板：记下和宿主说话的 `host`，现在问一次，`changed`（宿主说看板变了、换了一条连接）来了
/// 就重问。几次问一个接一个，不重叠，免得慢回来的旧答案盖掉新的。
pub fn watch(host: Host, changed: Option<UnboundedReceiver<()>>, cx: &mut App) {
    cx.set_global(host);
    cx.spawn(async move |cx| {
        let mut changed = changed;
        let mut retried = false;
        loop {
            let refreshed = cx.update(refresh_todos);
            // 任务问到了、会话没问到：刚开始的任务找不到会话，算进了需要你。宿主不会为此再说变了，过一会儿
            // 补问一次；只补一次，宿主一直答不上来时不变成轮询。
            if refreshed.await && !std::mem::replace(&mut retried, true) {
                cx.background_executor().timer(SESSIONS_RETRY).await;
                continue;
            }
            retried = false;
            let Some(changed) = changed.as_mut() else { return };
            if changed.next().await.is_none() {
                return;
            }
            // 一下子变了好几次时只问一次。
            while changed.try_recv().is_ok() {}
        }
    })
    .detach();
}

/// 各窗口开过的看板，收起后就升不回来了。
#[derive(Default)]
struct Boards(Vec<WeakEntity<Kanban>>);

impl Global for Boards {}

/// 记下新开的看板，数据变了时重画它。
pub(crate) fn register(board: WeakEntity<Kanban>, cx: &mut App) {
    let boards = &mut cx.default_global::<Boards>().0;
    boards.retain(|board| board.upgrade().is_some());
    boards.push(board);
}

/// 重画各窗口开着的看板；任务变了（`changed`）时开着记录页的重翻记录。
fn notify_boards(changed: bool, cx: &mut App) {
    let boards: Vec<_> = cx.default_global::<Boards>().0.iter().filter_map(WeakEntity::upgrade).collect();
    for board in boards {
        board.update(cx, |board, cx| {
            if changed {
                board.reload_history(cx);
            }
            cx.notify();
        });
    }
}

/// 现问一次任务和定时，连同任务会话的状态一起问。变了就重画看板。任务问到了、会话没问到时返回真。
fn refresh_todos(cx: &mut App) -> Task<bool> {
    let host = Host::get(cx);
    cx.spawn(async move |cx| {
        let (answer, live) = cx
            .background_executor()
            .spawn(async move {
                let answer = (host.ask)(Box::new(|req| ClientMsg::ListTodos { req }));
                let live = (host.list_sessions)().ok();
                (answer, live)
            })
            .await;
        cx.update(|cx| {
            let mut data = data(cx).clone();
            let mut missed = false;
            let mut fresh = false;
            match answer {
                Ok(HostMsg::Todos { todos, schedules, .. }) => {
                    missed = live.is_none();
                    if let Some(live) = live {
                        data.sessions = live.into_iter().map(|info| (info.id, info)).collect();
                        fresh = true;
                    }
                    data.todos = todos;
                    data.schedules = schedules;
                    data.error = None;
                }
                answer => data.error = Some(why_not(answer)),
            }
            put(data, cx);
            if fresh {
                watch_prompts(cx);
            }
            missed
        })
    })
}

/// 看板上一次跟着的任务会话。
#[derive(Default)]
struct Followed(HashSet<SessionId>);

impl Global for Followed {}

/// 任务会话里的 agent 在等回答的读它屏幕上的提问，别的（包括会话已经没了的）忘掉。任务删掉或移走后它的会话
/// 也忘掉。会话都在本机的宿主里。
fn watch_prompts(cx: &mut App) {
    let host = Host::get(cx);
    let access =
        Access::new(move |id, lines| (host.read_screen)(id, lines), move |id, keys| (host.send_keys)(id, keys));
    let data = data(cx);
    let sessions: Vec<_> = data
        .todos
        .iter()
        .filter_map(|todo| todo.session)
        .map(|id| {
            let meta = data.sessions.get(&id).map(|info| &info.meta);
            let blocked = meta.and_then(|meta| meta.agent).is_some_and(|agent| agent.state == AgentState::Blocked);
            (id, blocked, meta.and_then(|meta| meta.agent_since_ms))
        })
        .collect();
    let followed: HashSet<SessionId> = sessions.iter().map(|(id, ..)| *id).collect();
    let gone: Vec<SessionId> =
        cx.try_global::<Followed>().map(|before| before.0.difference(&followed).copied().collect()).unwrap_or_default();
    cx.set_global(Followed(followed));
    for id in gone {
        agent_prompts::ended(&(HostId::Local, id), cx);
    }
    for (id, blocked, since) in sessions {
        agent_prompts::watch((HostId::Local, id), access.clone(), blocked, since, cx);
    }
}

/// 在后台发一条看板的请求，等宿主回话；办成了的等宿主说变了再重问。
pub(crate) fn ask(cx: &mut App, step: Step) -> Task<Result<HostMsg>> {
    let host = Host::get(cx);
    cx.background_executor().spawn(async move { (host.ask)(step) })
}

/// 请求没办成的原因：出错了，或者宿主回的不是要的那种。
pub(crate) fn why_not(answer: Result<HostMsg>) -> String {
    match answer {
        Ok(other) => format!("unexpected answer from the host: {other:?}"),
        Err(err) => format!("{err:#}"),
    }
}

/// 一条看板的请求：拿到请求编号造出消息。
pub type Step = Box<dyn FnOnce(u32) -> ClientMsg + Send>;

/// 在后台依次发几条看板的请求，前一条没办成就不发后面的；办成了的等宿主说变了再重问。
/// 等到的是没办成的原因。
pub(crate) fn send(cx: &mut App, steps: Vec<Step>) -> Task<Result<(), String>> {
    let host = Host::get(cx);
    cx.background_executor().spawn(async move {
        for step in steps {
            (host.ask)(step).map_err(|err| format!("{err:#}"))?;
        }
        Ok(())
    })
}

/// 换上新的数据；和原来的不一样时重画看板、重排宽限期的定时器，再重算各列的数。
fn put(new: TodoData, cx: &mut App) {
    let old = std::mem::replace(&mut cx.default_global::<Shared>().0, Rc::new(new));
    let new = data(cx);
    if *old != *new {
        // 会话的状态一变数据就不同，只在任务本身变了时重翻记录，不然 agent 一动记录页就跳回第一页。
        notify_boards(old.todos != new.todos, cx);
        wait_for_grace(cx);
    }
    count_tally(cx);
}

/// 等下一张任务过宽限期的定时器，换上新的时旧的丢掉、不再响。
#[derive(Default)]
struct GraceTimer(Option<Task<()>>);

impl Global for GraceTimer {}

/// 刚开始的任务过了宽限期（`START_GRACE`）时列可能变（干完了的从进行中落进需要你），会话的样子却没变，
/// 宿主不会说：等到最早过期的那张，到时重画看板、重算各列的数，再等下一张。
fn wait_for_grace(cx: &mut App) {
    let now = crate::kanban::when::unix_now();
    let next = grace_ends(&data(cx).todos).filter(|&end| end > now).min();
    let timer = next.map(|end| {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(end - now)).await;
            cx.update(|cx| {
                notify_boards(false, cx);
                count_tally(cx);
                wait_for_grace(cx);
            });
        })
    });
    cx.default_global::<GraceTimer>().0 = timer;
}

/// 没做完的任务过宽限期的 Unix 时间。
fn grace_ends(todos: &[Todo]) -> impl Iterator<Item = u64> + '_ {
    todos
        .iter()
        .filter(|todo| todo.done_at.is_none())
        .filter_map(|todo| todo.started.map(|at| at.saturating_add(START_GRACE)))
}

#[cfg(test)]
mod tests {
    use runode_protocol::todo::TodoSpec;

    use super::*;

    fn todo(started: Option<u64>, done_at: Option<u64>) -> Todo {
        Todo {
            id: "1".into(),
            number: 1,
            spec: TodoSpec {
                title: "t".into(),
                prompt: String::new(),
                dir: "/tmp".into(),
                agent: "claude".into(),
                worktree: false,
                ..Default::default()
            },
            created: 0,
            started,
            session: Some(SessionId(1)),
            worktree_dir: None,
            branch: None,
            done_at,
            schedule: None,
            rank: 0,
            outcome: None,
            result: None,
            queued: false,
            after: None,
        }
    }

    /// 没开始的、做完了的任务不等宽限期。
    #[test]
    fn grace_ends_only_for_started_open_todos() {
        let todos = [todo(Some(1_000), None), todo(None, None), todo(Some(2_000), Some(2_001))];
        assert_eq!(grace_ends(&todos).collect::<Vec<_>>(), [1_000 + START_GRACE]);
    }

    fn session(agent: Option<AgentState>, exited: bool) -> SessionInfo {
        use runode_types::agent::{Agent, AgentKind};
        SessionInfo {
            id: SessionId(1),
            size: runode_types::grid::GridSize { cols: 80, rows: 24, cell_width_px: 8, cell_height_px: 16 },
            meta: runode_types::session::SessionMeta {
                agent: agent.map(|state| Agent { kind: AgentKind::Claude, state }),
                ..Default::default()
            },
            clients: 0,
            claimed: false,
            exited,
            size_owner: None,
        }
    }

    /// 没开始的算待办，宽限期里的算在跑，会话没了的算需要你，做完了的不算。
    #[test]
    fn tallies_open_todos_by_column() {
        let now = 10_000;
        let data = TodoData {
            todos: vec![todo(None, None), todo(None, None), todo(Some(now - 1), None), todo(Some(now - 1), Some(now))],
            sessions: HashMap::from([(SessionId(1), session(None, false))]),
            ..TodoData::default()
        };
        assert_eq!(tally_of(&data, now), Tally { needs_you: 0, todo: 2, running: 1 });
        let gone = TodoData { sessions: HashMap::new(), ..data };
        assert_eq!(tally_of(&gone, now), Tally { needs_you: 1, todo: 2, running: 0 });
    }

    /// 完成了的任务的会话里 agent 还在干活时算在跑，空闲或者会话退出了不算。
    #[test]
    fn done_todos_with_a_working_agent_count_as_running() {
        let now = 10_000;
        let data = |state, exited| TodoData {
            todos: vec![todo(Some(1), Some(2))],
            sessions: HashMap::from([(SessionId(1), session(Some(state), exited))]),
            ..TodoData::default()
        };
        assert_eq!(tally_of(&data(AgentState::Working, false), now).running, 1);
        assert_eq!(tally_of(&data(AgentState::Idle, false), now).running, 0);
        assert_eq!(tally_of(&data(AgentState::Working, true), now).running, 0);
    }
}
