//! 控制消息经帧编码往返、JSON 的样子、对缺字段和新取值的容忍，以及会话标识的写法。

use runode_protocol::{
    AttachMode, BuildId, Caps, ClientKind, ClientMsg, FinishedCommand, Frame, FrameKind, GoodbyeReason, HandoffRefusal,
    HostMsg, PaneLayout, PaneRect, Placement, SessionId, SessionInfo, ShellProfile, ShellProfileKind, ShellReport,
    TabLayout, TaskEntry, TaskSource, TaskSourceKind, WindowLayout, WorkspaceLayout,
    message::InvalidSessionId,
    push::{ApnsEnv, PushService},
    read_frame,
    todo::{Outcome, RunOutcome, Schedule, ScheduleRun, ScheduleRunRecord, Todo, TodoSpec, When},
    write_frame,
};
use runode_types::{
    agent::{Agent, AgentKind, AgentState, Conversation},
    clipboard::{ClipboardAccess, ClipboardRead, ClipboardWrite},
    container::{
        ContainerAction, ContainerReply, ContainerRequest, ContainerStep, Engine, EngineId, EngineKind, Engines,
        ResourceKind, Resources, Volume, WorkloadId, WorkloadKind,
    },
    grid::GridSize,
    session::{DriveAction, Driver, SessionMeta},
    settings::TermSettings,
    shell::{IntegrationMode, Shell, ShellNames},
    simulator::{
        Simulator, SimulatorAction, SimulatorButton, SimulatorDownload, SimulatorDownloadStep, SimulatorElement,
        SimulatorId, SimulatorModel, SimulatorPlatform, SimulatorState, SimulatorSystem,
    },
};
use serde::Serialize;

const ID: SessionId = SessionId(0x0123_4567_89ab_cdef_0011_2233_4455_6677);

fn size() -> GridSize {
    GridSize { cols: 80, rows: 24, cell_width_px: 16, cell_height_px: 32 }
}

fn meta() -> SessionMeta {
    SessionMeta {
        title: Some("修 bug".into()),
        agent: Some(Agent { kind: AgentKind::Claude, state: AgentState::Working }),
        cwd: Some("/tmp".into()),
        foreground_is_shell: false,
        foreground: Some("claude".into()),
        driver: Some(Driver { by: Some(ID.to_string()), action: DriveAction::Paste, at_ms: 1_790_000_000_123 }),
        ..SessionMeta::default()
    }
}

/// `path` 在 Unix 上按原样的字节，Windows 上的路径不是字节串，按 UTF-8 有损地解。
fn shell_report(path: &[u8]) -> ShellReport {
    #[cfg(unix)]
    let path = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(path).to_owned();
    #[cfg(not(unix))]
    let path = std::ffi::OsString::from(String::from_utf8_lossy(path).into_owned());
    ShellReport { path: Some(path), names: ShellNames { functions: vec!["runode-reload".into()] }.into() }
}

/// 一个窗口、两个工作区，当前标签里左右两个分屏。
fn layout() -> Vec<WindowLayout> {
    let pane = |index, id, x, focused| PaneLayout {
        index,
        id: SessionId(id),
        rect: PaneRect { x, y: 0, width: 500, height: PaneRect::EXTENT },
        focused,
        floating: false,
    };
    vec![WindowLayout {
        index: 1,
        front: true,
        workspaces: vec![
            WorkspaceLayout {
                index: 1,
                name: Some("runode".into()),
                dir: Some("/Users/me/dev/runode".into()),
                active: true,
                tabs: vec![
                    TabLayout { index: 1, active: false, panes: vec![pane(1, 1, 0, true)] },
                    TabLayout { index: 2, active: true, panes: vec![pane(1, 2, 0, false), pane(2, 3, 500, true)] },
                ],
            },
            WorkspaceLayout { index: 2, name: None, dir: None, active: false, tabs: Vec::new() },
        ],
    }]
}

fn tasks() -> Vec<TaskSource> {
    vec![
        TaskSource {
            kind: TaskSourceKind::Makefile,
            file: "/Users/me/dev/Makefile".into(),
            project: None,
            tasks: vec![TaskEntry {
                name: "build".into(),
                command: "make build".into(),
                description: Some("编译".into()),
            }],
            truncated: false,
        },
        TaskSource {
            kind: TaskSourceKind::PackageJson,
            file: "/Users/me/package.json".into(),
            project: None,
            tasks: vec![TaskEntry { name: "dev".into(), command: "pnpm run dev".into(), description: None }],
            truncated: true,
        },
    ]
}

fn sample_todo() -> Todo {
    Todo {
        id: "0000abcd".into(),
        number: 5,
        spec: todo_spec(),
        created: 1_760_000_000,
        started: Some(1_760_000_100),
        session: Some(ID),
        worktree_dir: Some("/Users/me/中文/.worktrees/fix".into()),
        branch: Some("runode/fix".into()),
        done_at: None,
        schedule: Some("0000cafe".into()),
        rank: 3,
        outcome: Some(Outcome::Ok),
        result: Some("fixed".into()),
        queued: true,
        after: Some("0000beef".into()),
    }
}

fn todo_spec() -> TodoSpec {
    TodoSpec {
        title: "修好登录页".into(),
        prompt: "the redirect \"loops\"\nfix it".into(),
        dir: "/Users/me/中文".into(),
        agent: "codex --full-auto".into(),
        worktree: true,
        ..TodoSpec::default()
    }
}

/// 经过帧编码、解码再读回来。
fn through_frame<T: Serialize + serde::de::DeserializeOwned>(message: &T) -> T {
    let frame = Frame::control(message).unwrap();
    let mut stream = Vec::new();
    write_frame(&mut stream, frame.kind, frame.channel, &frame.payload).unwrap();
    let read = read_frame(&mut &stream[..]).unwrap().unwrap();
    assert_eq!((read.kind, read.channel), (FrameKind::Control, 0));
    read.message().unwrap()
}

#[test]
fn client_messages_round_trip() {
    let messages = [
        ClientMsg::Hello {
            protocol: runode_protocol::PROTOCOL_VERSION,
            build: BuildId("0.1.0+abc".into()),
            client: ClientKind::Desktop,
            caps: Caps { snapshot: true, vt_replay: true, shell_report: true },
            session: None,
            device: Some("Ethan 的 MacBook".into()),
        },
        ClientMsg::Hello {
            protocol: 3,
            build: BuildId("b".into()),
            client: ClientKind::Cli,
            caps: Caps::default(),
            session: Some(ID),
            device: None,
        },
        ClientMsg::Hello {
            protocol: 4,
            build: BuildId("new".into()),
            client: ClientKind::Successor,
            caps: Caps::default(),
            session: None,
            device: None,
        },
        ClientMsg::ListSessions,
        ClientMsg::Spawn {
            req: 3,
            size: size(),
            cwd: Some("/tmp/中文".into()),
            fallback_cwd: Some("/tmp".into()),
            integration: IntegrationMode::Force(Shell::Zsh),
            start: false,
            shell: Some("/bin/zsh".into()),
            settings: Some(TermSettings { cursor_blink: Some(false), ..TermSettings::default() }),
            resume: Some(Conversation { kind: AgentKind::Claude, id: "c5539cb0-8025-413c-9be3-4f0187ac4bba".into() }),
        },
        ClientMsg::Spawn {
            req: 4,
            size: size(),
            cwd: None,
            fallback_cwd: None,
            integration: IntegrationMode::Detect,
            start: true,
            shell: None,
            settings: None,
            resume: None,
        },
        ClientMsg::Start { id: ID, integration: IntegrationMode::Off },
        ClientMsg::Attach { id: ID, size: Some(size()), mode: AttachMode::Snapshot },
        ClientMsg::Attach { id: ID, size: None, mode: AttachMode::MetaOnly },
        ClientMsg::Detach { id: ID },
        ClientMsg::Resize { id: ID, size: size() },
        ClientMsg::Focus { id: ID, focused: true },
        ClientMsg::ClearScreen { id: ID },
        ClientMsg::Kill { id: ID },
        ClientMsg::SetTheme { settings: TermSettings::default() },
        ClientMsg::SetOptions { record_history: false, clipboard: ClipboardAccess::default() },
        ClientMsg::SetOptions {
            record_history: true,
            clipboard: ClipboardAccess { write: ClipboardWrite::Deny, read: ClipboardRead::Allow },
        },
        ClientMsg::WriteClipboard { id: ID, text: "复制的 文字\n\u{1b}".into() },
        ClientMsg::ReadClipboard { id: ID, ask: true, program: Some("nvim".into()) },
        ClientMsg::ReadClipboard { id: ID, ask: false, program: None },
        ClientMsg::ReadScreen { req: None, id: ID, lines: Some(100), command: None },
        ClientMsg::ReadScreen { req: None, id: ID, lines: None, command: Some(2) },
        ClientMsg::ReadScreen { req: Some(7), id: ID, lines: Some(100), command: None },
        ClientMsg::SendKeys { req: 5, id: ID, keys: vec!["ctrl-c".into(), "down*3".into(), "f5".into()] },
        ClientMsg::Paste { req: 6, id: ID, text: "echo 中文\nls\n".into() },
        ClientMsg::PastePath { req: 6, id: ID, path: "/Users/me/Library/截图 (1).png".into() },
        ClientMsg::Layout { req: 7 },
        ClientMsg::LayoutChanged { windows: Some(layout()) },
        ClientMsg::UiReply { ui: 8, reply: Box::new(HostMsg::Layout { req: 7, windows: layout() }) },
        ClientMsg::UiReply {
            ui: 9,
            reply: Box::new(HostMsg::Error { req: Some(1), id: None, message: "no window".into(), reason: None }),
        },
        ClientMsg::Open {
            req: 10,
            placement: Placement::Down,
            near: Some(ID),
            cwd: Some("/tmp".into()),
            focus: true,
            fold: Some(true),
            from: Some(ID),
        },
        ClientMsg::Reveal { req: 11, id: ID },
        ClientMsg::OpenPaths { req: 19, paths: vec!["/Users/me/dev".into(), "/tmp/笔记.md".into()] },
        ClientMsg::MovePane { req: 17, id: ID, placement: Placement::Tab, near: None, focus: false },
        ClientMsg::SwapPanes { req: 18, a: ID, b: SessionId(3), focus: true },
        ClientMsg::ListDirs { req: 12, path: None },
        ClientMsg::ListDirs { req: 13, path: Some("/Users/me/中文".into()) },
        ClientMsg::OpenWorkspace { req: 14, dir: "/Users/me/dev".into(), focus: true, name: Some("后端".into()) },
        ClientMsg::RenameWorkspace { req: 16, window: 1, workspace: 2, name: "前端".into() },
        ClientMsg::ListTasks { req: 15, dir: "/Users/me/中文".into() },
        ClientMsg::ListShells { req: 19 },
        ClientMsg::FindCommands { req: 20, path: None, programs: vec!["claude".into(), "codex".into()] },
        ClientMsg::FindCommands {
            req: 21,
            path: Some(r"C:\Windows\System32;C:\Users\me\AppData\Roaming\npm".into()),
            programs: vec!["claude".into()],
        },
        ClientMsg::Handoff { min_format: 1, max_format: 3 },
        ClientMsg::HandoffReady,
        ClientMsg::HandoffAbort { reason: "cannot adopt the pty".into() },
        ClientMsg::HandoffDone,
        ClientMsg::Shutdown { kill_sessions: true },
        ClientMsg::PushRegister {
            req: 17,
            token: Some("80f0c8b3a4e2d1c0".into()),
            env: ApnsEnv::Development,
            bundle: "cn.barey.runode".into(),
            machine: "6F9619FF-8B86-D011-B42D-00C04FC964FF".into(),
            machine_name: "Ethan 的 MacBook Pro".into(),
            service: PushService::Apns,
        },
        ClientMsg::PushRegister {
            req: 18,
            token: None,
            env: ApnsEnv::Production,
            bundle: "cn.barey.runode".into(),
            machine: "m".into(),
            machine_name: String::new(),
            service: PushService::Apns,
        },
        ClientMsg::PushRegister {
            req: 18,
            token: Some("fGx3Q9kVTm2:APA91b_x-y".into()),
            env: ApnsEnv::Production,
            bundle: "dev.runode.mobile".into(),
            machine: "m".into(),
            machine_name: "Mac".into(),
            service: PushService::Fcm,
        },
        ClientMsg::ListTodos { req: 19 },
        ClientMsg::AddTodo { req: 20, spec: todo_spec() },
        ClientMsg::UpdateTodo { req: 21, id: "0000abcd".into(), spec: Some(todo_spec()), done: None },
        ClientMsg::UpdateTodo { req: 22, id: "0000abcd".into(), spec: None, done: Some(true) },
        ClientMsg::RemoveTodo { req: 23, id: "0000abcd".into() },
        ClientMsg::StartTodo { req: 24, id: "0000abcd".into() },
        ClientMsg::ResumeTodo { req: 30, id: "#5".into() },
        ClientMsg::GetTodo { req: 28, id: "#5".into() },
        ClientMsg::ListDoneTodos { req: 29, schedule: Some("0000cafe".into()), offset: 100 },
        ClientMsg::ListScheduleRuns { req: 35, schedule: "0000cafe".into(), offset: 100 },
        ClientMsg::MoveTodo { req: 25, id: "0000abcd".into(), before: Some("0000beef".into()) },
        ClientMsg::MoveTodo { req: 26, id: "0000abcd".into(), before: None },
        ClientMsg::AddSchedule {
            req: 27,
            spec: todo_spec(),
            when: When::Daily { hour: 9, minute: 30, days: 62 },
            run: None,
            run_timeout: None,
        },
        ClientMsg::AddSchedule {
            req: 27,
            spec: todo_spec(),
            when: When::Every { minutes: 5 },
            run: Some("gh pr list --json number\n| jq length".into()),
            run_timeout: Some(10),
        },
        ClientMsg::UpdateSchedule {
            req: 28,
            id: "0000cafe".into(),
            spec: None,
            when: Some(When::Every { minutes: 15 }),
            run: None,
            run_timeout: None,
        },
        ClientMsg::UpdateSchedule {
            req: 28,
            id: "0000cafe".into(),
            spec: None,
            when: None,
            run: Some(String::new()),
            run_timeout: Some(0),
        },
        ClientMsg::RemoveSchedule { req: 29, id: "0000cafe".into() },
        ClientMsg::ReportTodo { req: 30, id: "#5".into(), outcome: Outcome::Silent, result: "nothing new".into() },
        ClientMsg::QueueTodo { req: 31, id: "#6".into(), queued: true, after: Some("#5".into()) },
        ClientMsg::PauseSchedule { req: 32, id: "0000cafe".into(), paused: true },
        ClientMsg::SetMaxRunning { req: 33, max_running: 2 },
        ClientMsg::FireSchedule { req: 34, id: "0000cafe".into() },
    ];
    for message in messages {
        assert_eq!(through_frame(&message), message);
    }
}

#[test]
fn host_messages_round_trip() {
    let messages = [
        HostMsg::Welcome {
            protocol: 1,
            build: BuildId("b".into()),
            host_pid: 42,
            snapshot_format: 1,
            standalone: false,
            handoff: 0,
            keep_awake: false,
            todos: false,
            board: 0,
            shells: false,
            screen_req: false,
            desktops: 0,
            os: String::new(),
            home: None,
            paste_path: false,
        },
        HostMsg::Welcome {
            protocol: 4,
            build: BuildId("b".into()),
            host_pid: 7,
            snapshot_format: 1,
            standalone: true,
            handoff: 1,
            keep_awake: true,
            todos: false,
            board: 2,
            shells: true,
            screen_req: false,
            desktops: 0,
            os: "linux".into(),
            home: Some("/home/me".into()),
            paste_path: true,
        },
        HostMsg::Incompatible { protocol: 2, build: BuildId("b".into()), reason: "too new".into() },
        HostMsg::SessionList {
            sessions: vec![
                SessionInfo {
                    id: ID,
                    size: size(),
                    meta: meta(),
                    clients: 0,
                    claimed: false,
                    exited: false,
                    size_owner: None,
                },
                SessionInfo {
                    id: SessionId(2),
                    size: size(),
                    meta: SessionMeta::default(),
                    clients: 2,
                    claimed: true,
                    exited: true,
                    size_owner: Some("iPad".into()),
                },
            ],
        },
        HostMsg::Spawned { req: 3, id: ID },
        HostMsg::Attached {
            id: ID,
            channel: 1,
            size: size(),
            mode: AttachMode::VtReplay,
            meta: meta(),
            settings: None,
            shell: None,
        },
        HostMsg::Attached {
            id: ID,
            channel: 2,
            size: size(),
            mode: AttachMode::Snapshot,
            meta: SessionMeta::default(),
            settings: Some(TermSettings::default()),
            shell: Some(shell_report(b"/usr/bin:/bin")),
        },
        HostMsg::SnapshotEnd { id: ID },
        HostMsg::Resized { id: ID, size: size() },
        HostMsg::ThemeApplied {
            id: ID,
            settings: TermSettings { scrollback_limit: 4 << 20, ..TermSettings::default() },
        },
        HostMsg::Meta { id: ID, meta: SessionMeta::default(), shell: None },
        // PATH 不是合法的 UTF-8 时也原样带过去。
        HostMsg::Meta { id: ID, meta: meta(), shell: Some(shell_report(b"/opt/\xff/bin")) },
        HostMsg::CommandFinished {
            id: ID,
            command: FinishedCommand { cmd: "ls -la".into(), cwd: Some("/".into()), exit: Some(0), ts: 1_790_000_000 },
        },
        HostMsg::Resync { id: ID, reason: "client fell behind".into() },
        HostMsg::Exited { id: ID, status: None },
        HostMsg::Exited { id: ID, status: Some(130) },
        HostMsg::Bell { id: ID },
        HostMsg::ResizeWindow { id: ID, rows: 0, columns: 120 },
        HostMsg::ScreenText { req: None, id: ID, text: "$ ls\n".into(), truncated: false },
        HostMsg::ScreenText { req: None, id: ID, text: "tail\n".into(), truncated: true },
        HostMsg::ScreenText { req: Some(7), id: ID, text: "$ ls\n".into(), truncated: false },
        HostMsg::Layout { req: 7, windows: layout() },
        HostMsg::Layout { req: 8, windows: Vec::new() },
        HostMsg::UiRequest { ui: 1, request: Box::new(ClientMsg::Layout { req: 7 }) },
        HostMsg::UiRequest {
            ui: 2,
            request: Box::new(ClientMsg::Open {
                req: 3,
                placement: Placement::Tab,
                near: None,
                cwd: None,
                focus: false,
                fold: None,
                from: None,
            }),
        },
        HostMsg::UiRequest { ui: 3, request: Box::new(ClientMsg::WriteClipboard { id: ID, text: "x".into() }) },
        HostMsg::UiRequest {
            ui: 4,
            request: Box::new(ClientMsg::ReadClipboard { id: ID, ask: true, program: Some("vim".into()) }),
        },
        HostMsg::ClipboardText { id: ID, text: Some("剪贴板".into()) },
        HostMsg::ClipboardText { id: ID, text: None },
        HostMsg::Opened { req: 3, id: ID },
        HostMsg::Done { req: 4 },
        HostMsg::Dirs { req: 5, path: "/Users/me".into(), dirs: vec!["dev".into(), "文档".into()], truncated: false },
        HostMsg::Dirs { req: 6, path: "/".into(), dirs: Vec::new(), truncated: true },
        HostMsg::Tasks { req: 7, dir: "/Users/me/dev".into(), sources: tasks() },
        HostMsg::Tasks { req: 8, dir: "/".into(), sources: Vec::new() },
        HostMsg::Shells {
            req: 9,
            shells: vec![
                ShellProfile {
                    kind: ShellProfileKind::WindowsPowerShell,
                    program: "powershell.exe".into(),
                    default: true,
                },
                ShellProfile {
                    kind: ShellProfileKind::GitBash,
                    program: r"C:\Program Files\Git\bin\bash.exe".into(),
                    default: false,
                },
            ],
        },
        HostMsg::Shells { req: 10, shells: Vec::new() },
        HostMsg::Commands { req: 11, found: vec![Some("claude.cmd".into()), None] },
        HostMsg::Error { req: Some(3), id: None, message: "no such directory".into(), reason: None },
        HostMsg::Goodbye { reason: GoodbyeReason::Handoff },
        HostMsg::Goodbye { reason: GoodbyeReason::Error { message: "boom".into() } },
        HostMsg::HandoffRefused { reason: HandoffRefusal::DesktopConnected },
        HostMsg::HandoffRefused { reason: HandoffRefusal::Busy },
        HostMsg::HandoffRefused { reason: HandoffRefusal::NotStandalone },
        HostMsg::HandoffRefused { reason: HandoffRefusal::UnsupportedFormat { writes: 2 } },
        HostMsg::HandoffBegin { format: 1, sessions: 12 },
        HostMsg::SizeOwner { id: ID, mine: true, owner: Some("Ethan 的 MacBook".into()) },
        HostMsg::SizeOwner { id: ID, mine: false, owner: None },
        HostMsg::Todos {
            req: 19,
            todos: vec![sample_todo()],
            schedules: vec![Schedule {
                id: "0000cafe".into(),
                spec: todo_spec(),
                when: When::Cron { expr: "30 9 * * 1-5".into() },
                last_fired: 1_760_000_000,
                next_fire: Some(1_760_003_600),
                paused: true,
                run: Some("./check.sh".into()),
                run_timeout: Some(3),
                last_run: Some(ScheduleRun { at: 1_760_000_030, outcome: RunOutcome::Fired, output: "2 new".into() }),
                running: true,
            }],
            max_running: 2,
        },
        HostMsg::Todo { req: 28, todo: sample_todo() },
        HostMsg::DoneTodos { req: 29, todos: vec![sample_todo()], more: true },
        HostMsg::ScheduleRuns { req: 35, runs: schedule_run_records(), more: true },
        HostMsg::ScheduleRuns { req: 35, runs: Vec::new(), more: false },
        HostMsg::TodoAdded { req: 20, id: "0000abcd".into() },
        HostMsg::TodosChanged,
    ];
    for message in messages {
        assert_eq!(through_frame(&message), message);
    }
}

/// 改任务时没给的部分缺省，旧宿主的 `Welcome` 没有 `todos`、`shells`。
#[test]
fn todo_messages_fill_in_defaults() {
    let update: ClientMsg = serde_json::from_str(r#"{"type":"update_todo","req":1,"id":"0000abcd"}"#).unwrap();
    assert_eq!(update, ClientMsg::UpdateTodo { req: 1, id: "0000abcd".into(), spec: None, done: None });
    let moved: ClientMsg = serde_json::from_str(r#"{"type":"move_todo","req":2,"id":"0000abcd"}"#).unwrap();
    assert_eq!(moved, ClientMsg::MoveTodo { req: 2, id: "0000abcd".into(), before: None });
    let welcome: HostMsg =
        serde_json::from_str(r#"{"type":"welcome","protocol":4,"build":"b","host_pid":9,"snapshot_format":1}"#)
            .unwrap();
    assert!(matches!(welcome, HostMsg::Welcome { todos: false, shells: false, .. }));
    let changed: HostMsg = serde_json::from_str(r#"{"type":"todos_changed"}"#).unwrap();
    assert_eq!(changed, HostMsg::TodosChanged);
}

/// 定时不带先跑的命令时，消息和定时写出来和没有这几个字段时一样，旧宿主、旧前端照样读；读不懂的结果为
/// `Unknown`。
#[test]
fn schedule_commands_stay_off_the_wire_when_absent() {
    let json = serde_json::to_string(&ClientMsg::AddSchedule {
        req: 1,
        spec: todo_spec(),
        when: When::Every { minutes: 5 },
        run: None,
        run_timeout: None,
    })
    .unwrap();
    assert!(!json.contains("\"run"), "{json}");
    let json = serde_json::to_string(&ClientMsg::UpdateSchedule {
        req: 2,
        id: "0000cafe".into(),
        spec: None,
        when: None,
        run: None,
        run_timeout: None,
    })
    .unwrap();
    assert_eq!(json, r#"{"type":"update_schedule","req":2,"id":"0000cafe","spec":null,"when":null}"#);
    let update: ClientMsg = serde_json::from_str(r#"{"type":"update_schedule","req":2,"id":"0000cafe"}"#).unwrap();
    assert_eq!(
        update,
        ClientMsg::UpdateSchedule {
            req: 2,
            id: "0000cafe".into(),
            spec: None,
            when: None,
            run: None,
            run_timeout: None
        }
    );

    let schedule = Schedule {
        id: "0000cafe".into(),
        spec: todo_spec(),
        when: When::Every { minutes: 5 },
        last_fired: 1,
        next_fire: None,
        paused: false,
        run: None,
        run_timeout: None,
        last_run: None,
        running: false,
    };
    let json = serde_json::to_string(&schedule).unwrap();
    assert!(!json.contains("\"run"), "{json}");
    let run: ScheduleRun = serde_json::from_str(r#"{"at":5,"outcome":"later"}"#).unwrap();
    assert_eq!(run, ScheduleRun { at: 5, outcome: RunOutcome::Unknown, output: String::new() });
}

/// 检查记录：一条开了任务、带任务和编号，一条让路跳过、不带任务。
fn schedule_run_records() -> Vec<ScheduleRunRecord> {
    vec![
        ScheduleRunRecord {
            id: 7,
            run: ScheduleRun { at: 1_760_000_030, outcome: RunOutcome::Fired, output: "2 new".into() },
            todo: Some("0000abcd".into()),
            number: Some(5),
        },
        ScheduleRunRecord {
            id: 6,
            run: ScheduleRun { at: 1_759_996_400, outcome: RunOutcome::Skipped, output: String::new() },
            todo: None,
            number: None,
        },
    ]
}

/// 检查记录的字段和 `ScheduleRun` 摊在同一层，没有任务时不写 `todo`、`number`。
#[test]
fn schedule_run_records_are_flat_and_skip_missing_todos() {
    let [fired, skipped] = <[ScheduleRunRecord; 2]>::try_from(schedule_run_records()).unwrap();
    let fired = serde_json::to_value(&fired).unwrap();
    assert_eq!(
        fired,
        serde_json::json!({"id":7,"at":1_760_000_030,"outcome":"fired","output":"2 new","todo":"0000abcd","number":5})
    );
    let skipped = serde_json::to_value(&skipped).unwrap();
    let keys: Vec<&str> = skipped.as_object().unwrap().keys().map(String::as_str).collect();
    assert!(!keys.contains(&"todo") && !keys.contains(&"number"), "{skipped}");
    assert_eq!(skipped["outcome"], "skipped");
}

#[test]
fn the_wire_format_is_readable_json() {
    let json = serde_json::to_string(&ClientMsg::Attach { id: ID, size: None, mode: AttachMode::MetaOnly }).unwrap();
    assert_eq!(json, r#"{"type":"attach","id":"0123456789abcdef0011223344556677","size":null,"mode":"meta_only"}"#);
    let json = serde_json::to_string(&HostMsg::Goodbye { reason: GoodbyeReason::Shutdown }).unwrap();
    assert_eq!(json, r#"{"type":"goodbye","reason":{"kind":"shutdown"}}"#);
}

/// 拆出来的 PATH 写成字符串，不是 `OsString` 那串数字。
#[test]
fn shell_report_wire_format() {
    let json = serde_json::to_value(HostMsg::Meta {
        id: ID,
        meta: SessionMeta::default(),
        shell: Some(shell_report(b"/bin")),
    })
    .unwrap();
    assert_eq!(json["shell"]["path"], "/bin");
    assert_eq!(json["shell"]["names"]["functions"][0], "runode-reload");
    // `meta` 里不写这两项。
    assert!(json["meta"].get("shell_path").is_none() && json["meta"].get("shell_names").is_none());
}

/// `Meta` 里没拆的旧写法照样读，不带 `shell`；照 `OsString` 的写法（`{"Unix": [字节]}`）写的 PATH 也读得了。
#[cfg(unix)]
#[test]
fn shell_report_reads_os_string_paths() {
    let old: HostMsg = serde_json::from_str(
        r#"{"type":"meta","id":"0123456789abcdef0011223344556677",
            "meta":{"shell_path":{"Unix":[47,98,105,110]},"shell_names":{"functions":["f"]}}}"#,
    )
    .unwrap();
    let HostMsg::Meta { meta, shell: None, .. } = old else { panic!("not a meta without shell: {old:?}") };
    assert_eq!(meta.shell_path, Some("/bin".into()));
    let report: ShellReport = serde_json::from_str(r#"{"path":{"Unix":[47,255]}}"#).unwrap();
    assert_eq!(report, ShellReport { path: shell_report(b"/\xff").path, names: Default::default() });
}

#[test]
fn shell_report_moves_in_and_out_of_meta() {
    let mut meta =
        SessionMeta { shell_path: shell_report(b"/bin").path, shell_names: shell_report(b"").names, ..meta() };
    let full = meta.clone();
    let report = ShellReport::take(&mut meta);
    assert_eq!(report, shell_report(b"/bin"));
    assert_eq!(meta, SessionMeta { shell_path: None, shell_names: Default::default(), ..full.clone() });
    report.fill(&mut meta);
    assert_eq!(meta, full);
}

#[test]
fn missing_and_unknown_fields_are_tolerated() {
    let hello: ClientMsg =
        serde_json::from_str(r#"{"type":"hello","protocol":1,"build":"x","client":"cli","future":true}"#).unwrap();
    assert_eq!(
        hello,
        ClientMsg::Hello {
            protocol: 1,
            build: BuildId("x".into()),
            client: ClientKind::Cli,
            caps: Caps::default(),
            session: None,
            device: None,
        }
    );
    // `Spawn` 里多出来的 `env` 忽略。
    let spawn: ClientMsg = serde_json::from_str(&format!(
        r#"{{"type":"spawn","req":1,"size":{},"cwd":null,"integration":"detect","env":[]}}"#,
        serde_json::to_string(&size()).unwrap()
    ))
    .unwrap();
    assert!(matches!(spawn, ClientMsg::Spawn { req: 1, .. }));
    // 不带布局的 `LayoutChanged`。
    let changed: ClientMsg = serde_json::from_str(r#"{"type":"layout_changed"}"#).unwrap();
    assert_eq!(changed, ClientMsg::LayoutChanged { windows: None });
    // 必填字段缺了读不了。
    assert!(serde_json::from_str::<ClientMsg>(r#"{"type":"detach"}"#).is_err());
}

#[test]
fn newer_kinds_and_messages_read_as_unknown() {
    // 新的前端种类：旧宿主照样读得懂 Hello，能按协议版本回 Incompatible。
    let hello: ClientMsg =
        serde_json::from_str(r#"{"type":"hello","protocol":9,"build":"x","client":"watch"}"#).unwrap();
    assert!(matches!(hello, ClientMsg::Hello { protocol: 9, client: ClientKind::Unknown, .. }));
    // 新的消息种类，带不带字段都一样。
    assert_eq!(serde_json::from_str::<ClientMsg>(r#"{"type":"teleport","to":"mars"}"#).unwrap(), ClientMsg::Unknown);
    assert_eq!(serde_json::from_str::<HostMsg>(r#"{"type":"confetti"}"#).unwrap(), HostMsg::Unknown);
    // 其他枚举的新取值读不了。
    assert!(
        serde_json::from_str::<ClientMsg>(&format!(r#"{{"type":"attach","id":"{ID}","size":null,"mode":"hologram"}}"#))
            .is_err()
    );
}

#[test]
fn session_ids_are_32_hex_digits() {
    assert_eq!(ID.to_string(), "0123456789abcdef0011223344556677");
    assert_eq!(SessionId(1).to_string(), "00000000000000000000000000000001");
    assert_eq!("0123456789ABCDEF0011223344556677".parse(), Ok(ID));
    for bad in [
        "",
        "123",
        "+123456789abcdef0011223344556677",
        "0123456789abcdef00112233445566778",
        "0123456789abcdef001122334455667g",
    ] {
        assert_eq!(bad.parse::<SessionId>(), Err(InvalidSessionId), "{bad:?}");
    }
    assert!(serde_json::from_str::<SessionId>(r#""xyz""#).is_err());
}

#[cfg(unix)]
#[test]
fn random_session_ids_differ() {
    let a = SessionId::random().unwrap();
    let b = SessionId::random().unwrap();
    assert_ne!(a, b);
    assert_eq!(a.to_string().parse(), Ok(a));
}

/// `Open` 只写必填的字段时，其余按默认：放在最前面的窗口当前的分屏旁边，沿用它的目录，不切过去。
#[test]
fn open_fills_in_defaults() {
    let open: ClientMsg = serde_json::from_str(r#"{"type":"open","req":4,"placement":"right"}"#).unwrap();
    assert_eq!(
        open,
        ClientMsg::Open {
            req: 4,
            placement: Placement::Right,
            near: None,
            cwd: None,
            focus: false,
            fold: None,
            from: None
        }
    );
    let opened = HostMsg::Opened { req: 4, id: SessionId(7) };
    assert_eq!(serde_json::from_str::<HostMsg>(&serde_json::to_string(&opened).unwrap()).unwrap(), opened);
}

/// 这些字段缺了时的读法：`Spawn` 当场启动、用用户的 shell；`ReadScreen` 读屏幕而不是命令输出；
/// `Attached`、`ScreenText`、`SessionInfo` 缺的按空、假读。
#[test]
fn version_3_fields_have_old_defaults() {
    let spawn: ClientMsg = serde_json::from_str(&format!(
        r#"{{"type":"spawn","req":1,"size":{},"cwd":null,"integration":"detect"}}"#,
        serde_json::to_string(&size()).unwrap()
    ))
    .unwrap();
    assert_eq!(
        spawn,
        ClientMsg::Spawn {
            req: 1,
            size: size(),
            cwd: None,
            fallback_cwd: None,
            integration: IntegrationMode::Detect,
            start: true,
            shell: None,
            settings: None,
            resume: None,
        }
    );
    let read: ClientMsg = serde_json::from_str(&format!(r#"{{"type":"read_screen","id":"{ID}","lines":3}}"#)).unwrap();
    assert_eq!(read, ClientMsg::ReadScreen { req: None, id: ID, lines: Some(3), command: None });
    let text: HostMsg = serde_json::from_str(&format!(r#"{{"type":"screen_text","id":"{ID}","text":"x"}}"#)).unwrap();
    assert_eq!(text, HostMsg::ScreenText { req: None, id: ID, text: "x".into(), truncated: false });
    for json in [
        serde_json::to_string(&read).unwrap(),
        serde_json::to_string(&text).unwrap(),
        serde_json::to_string(&HostMsg::Welcome {
            protocol: 3,
            build: BuildId("x".into()),
            host_pid: 9,
            snapshot_format: 1,
            standalone: false,
            handoff: 0,
            keep_awake: false,
            todos: false,
            board: 0,
            shells: false,
            screen_req: false,
            desktops: 0,
            os: String::new(),
            home: None,
            paste_path: false,
        })
        .unwrap(),
    ] {
        assert!(!json.contains("req"), "{json}");
    }
    let attached: HostMsg = serde_json::from_str(&format!(
        r#"{{"type":"attached","id":"{ID}","channel":1,"size":{},"mode":"meta_only","meta":{{}}}}"#,
        serde_json::to_string(&size()).unwrap()
    ))
    .unwrap();
    assert!(matches!(attached, HostMsg::Attached { settings: None, mode: AttachMode::MetaOnly, .. }));
    let info: SessionInfo = serde_json::from_str(&format!(
        r#"{{"id":"{ID}","size":{},"meta":{{}}}}"#,
        serde_json::to_string(&size()).unwrap()
    ))
    .unwrap();
    assert_eq!((info.clients, info.claimed, info.exited), (0, false, false));
}

/// `Welcome` 没有 `standalone` 时读成跑在 app 里。
#[test]
fn welcome_without_standalone_reads_as_in_app() {
    let welcome: HostMsg =
        serde_json::from_str(r#"{"type":"welcome","protocol":3,"build":"x","host_pid":9,"snapshot_format":1}"#)
            .unwrap();
    assert!(matches!(welcome, HostMsg::Welcome { standalone: false, host_pid: 9, .. }));
}

/// 旧宿主的 `Welcome` 没有 `paste_path`，读成不认得 `PastePath`；为假时不写出这个字段。
#[test]
fn welcome_without_paste_path_reads_as_unsupported() {
    let welcome: HostMsg =
        serde_json::from_str(r#"{"type":"welcome","protocol":4,"build":"x","host_pid":9,"snapshot_format":1}"#)
            .unwrap();
    assert!(matches!(welcome, HostMsg::Welcome { paste_path: false, .. }));
    assert!(!serde_json::to_string(&welcome).unwrap().contains("paste_path"));
    let welcome: HostMsg = serde_json::from_str(
        r#"{"type":"welcome","protocol":4,"build":"x","host_pid":9,"snapshot_format":1,"paste_path":true}"#,
    )
    .unwrap();
    assert!(matches!(welcome, HostMsg::Welcome { paste_path: true, .. }));
}

/// 粘贴路径的消息带着请求编号、会话和路径。
#[test]
fn paste_path_carries_the_path() {
    let json = serde_json::to_value(ClientMsg::PastePath { req: 3, id: ID, path: "/tmp/a b.png".into() }).unwrap();
    assert_eq!(json["type"], "paste_path");
    assert_eq!(json["req"], 3);
    assert_eq!(json["id"], ID.to_string());
    assert_eq!(json["path"], "/tmp/a b.png");
}

/// `Welcome` 报了系统和家目录时照写，没报时这两个字段不出现；读不带它们的 `Welcome` 时系统为空、家目录为 `None`。
#[test]
fn welcome_reports_the_system_and_home_only_when_known() {
    let welcome = |os: &str, home: Option<&str>| HostMsg::Welcome {
        protocol: 4,
        build: BuildId("b".into()),
        host_pid: 9,
        snapshot_format: 1,
        standalone: true,
        handoff: 1,
        keep_awake: true,
        todos: true,
        board: 0,
        shells: true,
        screen_req: false,
        desktops: 0,
        os: os.into(),
        home: home.map(Into::into),
        paste_path: false,
    };
    let json = serde_json::to_value(welcome("windows", Some(r"C:\Users\me"))).unwrap();
    assert_eq!((json["os"].as_str(), json["home"].as_str()), (Some("windows"), Some(r"C:\Users\me")));
    let json = serde_json::to_value(welcome("", None)).unwrap();
    assert!(json.get("os").is_none() && json.get("home").is_none(), "{json}");
    let old: HostMsg = serde_json::from_str(
        r#"{"type":"welcome","protocol":4,"build":"b","host_pid":9,"snapshot_format":1,"standalone":true,"handoff":1,"keep_awake":true,"todos":true,"shells":true}"#,
    )
    .unwrap();
    assert_eq!(old, welcome("", None));
}

/// 家目录不是合法 UTF-8 时 `Welcome` 照样发得出去，那几个字节换成 U+FFFD。
#[cfg(unix)]
#[test]
fn welcome_with_a_non_utf8_home_still_serializes() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    let welcome = HostMsg::Welcome {
        protocol: 4,
        build: BuildId("b".into()),
        host_pid: 9,
        snapshot_format: 1,
        standalone: true,
        handoff: 1,
        keep_awake: true,
        todos: true,
        board: 0,
        shells: true,
        screen_req: false,
        desktops: 0,
        os: "linux".into(),
        home: Some(OsStr::from_bytes(b"/home/\xff").into()),
        paste_path: false,
    };
    let json = serde_json::to_value(welcome).unwrap();
    assert_eq!(json["home"].as_str(), Some("/home/\u{fffd}"));
}

/// 转给界面的请求和界面的回话里套着另一种消息，JSON 里就是嵌着的一条消息。
#[test]
fn ui_requests_nest_the_original_message() {
    let json =
        serde_json::to_string(&HostMsg::UiRequest { ui: 4, request: Box::new(ClientMsg::Layout { req: 9 }) }).unwrap();
    assert_eq!(json, r#"{"type":"ui_request","ui":4,"request":{"type":"layout","req":9}}"#);
    let json = serde_json::to_string(&ClientMsg::UiReply { ui: 4, reply: Box::new(HostMsg::Done { req: 9 }) }).unwrap();
    assert_eq!(json, r#"{"type":"ui_reply","ui":4,"reply":{"type":"done","req":9}}"#);
    // 界面不认识的请求读成 `Unknown`，照样能回话。
    let request: HostMsg =
        serde_json::from_str(r#"{"type":"ui_request","ui":1,"request":{"type":"teleport"}}"#).unwrap();
    assert_eq!(request, HostMsg::UiRequest { ui: 1, request: Box::new(ClientMsg::Unknown) });
}

/// 布局的 JSON 样子：分屏的位置按标签区域 0..1000 归一化，缺的标记按假读。
#[test]
fn layouts_read_with_defaults() {
    let window: WindowLayout = serde_json::from_str(&format!(
        r#"{{"index":2,"workspaces":[{{"index":1,"tabs":[{{"index":1,"panes":[
            {{"index":1,"id":"{ID}","rect":{{"x":0,"y":0,"width":1000,"height":1000}}}}]}}]}}]}}"#
    ))
    .unwrap();
    assert_eq!(
        window,
        WindowLayout {
            index: 2,
            front: false,
            workspaces: vec![WorkspaceLayout {
                index: 1,
                name: None,
                dir: None,
                active: false,
                tabs: vec![TabLayout {
                    index: 1,
                    active: false,
                    panes: vec![PaneLayout {
                        index: 1,
                        id: ID,
                        rect: PaneRect { x: 0, y: 0, width: PaneRect::EXTENT, height: PaneRect::EXTENT },
                        focused: false,
                        floating: false,
                    }],
                }],
            }],
        }
    );
}

/// 这些字段缺了时的读法：前端没报设备名，宿主不会交接，会话没有 owner。
#[test]
fn version_4_fields_have_old_defaults() {
    let hello: ClientMsg =
        serde_json::from_str(r#"{"type":"hello","protocol":3,"build":"x","client":"desktop"}"#).unwrap();
    assert!(matches!(hello, ClientMsg::Hello { device: None, client: ClientKind::Desktop, .. }));
    let welcome: HostMsg = serde_json::from_str(
        r#"{"type":"welcome","protocol":3,"build":"x","host_pid":9,"snapshot_format":1,"standalone":true}"#,
    )
    .unwrap();
    assert!(matches!(welcome, HostMsg::Welcome { handoff: 0, standalone: true, .. }));
    let info: SessionInfo = serde_json::from_str(&format!(
        r#"{{"id":"{ID}","size":{},"meta":{{}},"clients":2}}"#,
        serde_json::to_string(&size()).unwrap()
    ))
    .unwrap();
    assert_eq!((info.clients, info.size_owner), (2, None));
    let owner: HostMsg = serde_json::from_str(&format!(r#"{{"type":"size_owner","id":"{ID}","mine":false}}"#)).unwrap();
    assert_eq!(owner, HostMsg::SizeOwner { id: ID, mine: false, owner: None });
}

/// 不带字段的 `Handoff` 读成格式范围 0..=0，哪个格式都不在里面；`HandoffAbort` 缺了原因读成空的。
#[test]
fn bare_handoff_reads_as_an_empty_range() {
    let handoff: ClientMsg = serde_json::from_str(r#"{"type":"handoff"}"#).unwrap();
    assert_eq!(handoff, ClientMsg::Handoff { min_format: 0, max_format: 0 });
    let abort: ClientMsg = serde_json::from_str(r#"{"type":"handoff_abort"}"#).unwrap();
    assert_eq!(abort, ClientMsg::HandoffAbort { reason: String::new() });
}

/// 交接相关的写法：前端种类 `successor`，拒绝的原因和 `Goodbye` 一样用 `kind` 区分，新宿主不认识
/// 的原因读成 `Unknown`，不至于整条读不了。
#[test]
fn handoff_wire_format() {
    let json = serde_json::to_string(&ClientKind::Successor).unwrap();
    assert_eq!(json, r#""successor""#);
    let json = serde_json::to_string(&ClientMsg::Handoff { min_format: 1, max_format: 2 }).unwrap();
    assert_eq!(json, r#"{"type":"handoff","min_format":1,"max_format":2}"#);
    let json =
        serde_json::to_string(&HostMsg::HandoffRefused { reason: HandoffRefusal::UnsupportedFormat { writes: 3 } })
            .unwrap();
    assert_eq!(json, r#"{"type":"handoff_refused","reason":{"kind":"unsupported_format","writes":3}}"#);
    let refused: HostMsg =
        serde_json::from_str(r#"{"type":"handoff_refused","reason":{"kind":"disk_full","free":0}}"#).unwrap();
    assert_eq!(refused, HostMsg::HandoffRefused { reason: HandoffRefusal::Unknown });
}

/// 读写剪贴板的消息的 JSON 样子，以及旧的一方读到它们时的读法：旧的界面把宿主转来的读写请求读成
/// `Unknown`，照样能回 `Error`；旧的桌面发的 `SetOptions` 没有 `clipboard`，按默认的规矩（照写、
/// 读前先问）读；回话里缺了文字读成没读到。
#[test]
fn clipboard_messages_and_their_old_readings() {
    let json = serde_json::to_string(&ClientMsg::ReadClipboard { id: ID, ask: true, program: None }).unwrap();
    assert_eq!(json, format!(r#"{{"type":"read_clipboard","id":"{ID}","ask":true,"program":null}}"#));
    let json = serde_json::to_string(&ClientMsg::SetOptions {
        record_history: true,
        clipboard: ClipboardAccess { write: ClipboardWrite::Deny, read: ClipboardRead::Ask },
    })
    .unwrap();
    assert_eq!(json, r#"{"type":"set_options","record_history":true,"clipboard":{"write":"deny","read":"ask"}}"#);

    let options: ClientMsg = serde_json::from_str(r#"{"type":"set_options","record_history":false}"#).unwrap();
    assert_eq!(options, ClientMsg::SetOptions { record_history: false, clipboard: ClipboardAccess::default() });
    assert_eq!(ClipboardAccess::default(), ClipboardAccess { write: ClipboardWrite::Allow, read: ClipboardRead::Ask });
    let partial: ClientMsg =
        serde_json::from_str(r#"{"type":"set_options","record_history":true,"clipboard":{"read":"deny"}}"#).unwrap();
    assert_eq!(
        partial,
        ClientMsg::SetOptions {
            record_history: true,
            clipboard: ClipboardAccess { write: ClipboardWrite::Allow, read: ClipboardRead::Deny },
        }
    );
    let text: HostMsg = serde_json::from_str(&format!(r#"{{"type":"clipboard_text","id":"{ID}"}}"#)).unwrap();
    assert_eq!(text, HostMsg::ClipboardText { id: ID, text: None });
    let read: ClientMsg =
        serde_json::from_str(&format!(r#"{{"type":"read_clipboard","id":"{ID}","ask":false}}"#)).unwrap();
    assert_eq!(read, ClientMsg::ReadClipboard { id: ID, ask: false, program: None });

    // 旧的界面（以及旧的宿主）不认识这几种消息：整条读成 `Unknown`，不至于读不了。
    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum OldClientMsg {
        Layout {
            req: u32,
        },
        LayoutChanged,
        #[serde(other)]
        Unknown,
    }
    for message in [
        ClientMsg::WriteClipboard { id: ID, text: "x".into() },
        ClientMsg::ReadClipboard { id: ID, ask: true, program: Some("vim".into()) },
    ] {
        let old: OldClientMsg = serde_json::from_str(&serde_json::to_string(&message).unwrap()).unwrap();
        assert_eq!(old, OldClientMsg::Unknown);
    }
    let old: OldClientMsg = serde_json::from_str(r#"{"type":"layout","req":2}"#).unwrap();
    assert_eq!(old, OldClientMsg::Layout { req: 2 });
    // 旧的宿主读带着布局的 `LayoutChanged`：不认识的字段不管。
    let changed = ClientMsg::LayoutChanged { windows: Some(layout()) };
    let old: OldClientMsg = serde_json::from_str(&serde_json::to_string(&changed).unwrap()).unwrap();
    assert_eq!(old, OldClientMsg::LayoutChanged);
}

/// 剪贴板的文字在线上是普通的字符串，`Debug` 只写长度：带着它的消息（包括套在 `UiRequest`、`UiReply`
/// 里的）记进日志时不会带出剪贴板的内容。
#[test]
fn clipboard_text_stays_out_of_debug_output() {
    let write = ClientMsg::WriteClipboard { id: ID, text: "secret-password".into() };
    assert_eq!(
        serde_json::to_string(&write).unwrap(),
        format!(r#"{{"type":"write_clipboard","id":"{ID}","text":"secret-password"}}"#)
    );
    let answer = HostMsg::ClipboardText { id: ID, text: Some("secret-password".into()) };
    let nested = [
        format!("{write:?}"),
        format!("{answer:?}"),
        format!("{:?}", HostMsg::UiRequest { ui: 1, request: Box::new(write) }),
        format!("{:?}", ClientMsg::UiReply { ui: 1, reply: Box::new(answer) }),
    ];
    for text in nested {
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains("<15 bytes>"), "{text}");
    }
}

/// 手机浏览目录、新建工作区的消息的 JSON 样子（手机端按这个写），以及缺了可缺省的字段时的读法。
#[test]
fn directory_and_workspace_messages() {
    let list = ClientMsg::ListDirs { req: 5, path: None };
    assert_eq!(serde_json::to_string(&list).unwrap(), r#"{"type":"list_dirs","req":5,"path":null}"#);
    assert_eq!(serde_json::from_str::<ClientMsg>(r#"{"type":"list_dirs","req":5}"#).unwrap(), list);
    let list = ClientMsg::ListDirs { req: 6, path: Some("/Users/me/dev".into()) };
    let json = serde_json::to_string(&list).unwrap();
    assert_eq!(json, r#"{"type":"list_dirs","req":6,"path":"/Users/me/dev"}"#);
    assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), list);

    let dirs = HostMsg::Dirs {
        req: 5,
        path: "/Users/me".into(),
        dirs: vec!["dev".into(), "Documents".into()],
        truncated: false,
    };
    let json = serde_json::to_string(&dirs).unwrap();
    assert_eq!(json, r#"{"type":"dirs","req":5,"path":"/Users/me","dirs":["dev","Documents"],"truncated":false}"#);
    assert_eq!(serde_json::from_str::<HostMsg>(&json).unwrap(), dirs);
    let short: HostMsg =
        serde_json::from_str(r#"{"type":"dirs","req":5,"path":"/Users/me","dirs":["dev","Documents"]}"#).unwrap();
    assert_eq!(short, dirs);

    let open = ClientMsg::OpenWorkspace { req: 8, dir: "/Users/me/dev".into(), focus: false, name: None };
    let json = serde_json::to_string(&open).unwrap();
    assert_eq!(json, r#"{"type":"open_workspace","req":8,"dir":"/Users/me/dev","focus":false,"name":null}"#);
    assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), open);
    assert_eq!(
        serde_json::from_str::<ClientMsg>(r#"{"type":"open_workspace","req":8,"dir":"/Users/me/dev"}"#).unwrap(),
        open
    );
    // 转给界面时原样套在 `UiRequest` 里。
    let json = serde_json::to_string(&HostMsg::UiRequest { ui: 2, request: Box::new(open) }).unwrap();
    assert_eq!(
        json,
        r#"{"type":"ui_request","ui":2,"request":{"type":"open_workspace","req":8,"dir":"/Users/me/dev","focus":false,"name":null}}"#
    );
}

/// 浮着的分屏带 `floating`，别的不写这一项；旧的界面不给时读成不浮动。
#[test]
fn floating_panes_are_marked() {
    let rect = PaneRect { x: 200, y: 150, width: 600, height: 650 };
    let pane = PaneLayout { index: 2, id: ID, rect, focused: true, floating: true };
    let json = serde_json::to_string(&pane).unwrap();
    assert_eq!(
        json,
        format!(
            r#"{{"index":2,"id":"{ID}","rect":{{"x":200,"y":150,"width":600,"height":650}},"focused":true,"floating":true}}"#
        )
    );
    assert_eq!(serde_json::from_str::<PaneLayout>(&json).unwrap(), pane);
    let docked = PaneLayout { floating: false, ..pane };
    let json = serde_json::to_string(&docked).unwrap();
    assert!(!json.contains("floating"), "{json}");
    assert_eq!(serde_json::from_str::<PaneLayout>(&json).unwrap(), docked);
}

/// 布局里的工作区带着目录；旧的界面不给时读成空的。
#[test]
fn workspace_layouts_carry_their_directory() {
    let workspace = WorkspaceLayout {
        index: 1,
        name: Some("runode".into()),
        dir: Some("/Users/me/dev/runode".into()),
        active: true,
        tabs: Vec::new(),
    };
    let json = serde_json::to_string(&workspace).unwrap();
    assert_eq!(json, r#"{"index":1,"name":"runode","dir":"/Users/me/dev/runode","active":true,"tabs":[]}"#);
    assert_eq!(serde_json::from_str::<WorkspaceLayout>(&json).unwrap(), workspace);
    let old: WorkspaceLayout = serde_json::from_str(r#"{"index":1,"name":"runode","active":true,"tabs":[]}"#).unwrap();
    assert_eq!(old, WorkspaceLayout { dir: None, ..workspace });

    // 整个窗口的样子：工作区的目录在名字后面。
    let window = &layout()[0];
    let json = serde_json::to_string(window).unwrap();
    let pane = |index, id: u32, x, focused| {
        format!(
            r#"{{"index":{index},"id":"{}","rect":{{"x":{x},"y":0,"width":500,"height":1000}},"focused":{focused}}}"#,
            SessionId(id.into())
        )
    };
    let expected = format!(
        concat!(
            r#"{{"index":1,"front":true,"workspaces":["#,
            r#"{{"index":1,"name":"runode","dir":"/Users/me/dev/runode","active":true,"tabs":["#,
            r#"{{"index":1,"active":false,"panes":[{}]}},"#,
            r#"{{"index":2,"active":true,"panes":[{},{}]}}]}},"#,
            r#"{{"index":2,"name":null,"dir":null,"active":false,"tabs":[]}}]}}"#,
        ),
        pane(1, 1, 0, true),
        pane(1, 2, 0, false),
        pane(2, 3, 500, true),
    );
    assert_eq!(json, expected);
    assert_eq!(&serde_json::from_str::<WindowLayout>(&json).unwrap(), window);
}

/// 列命令的消息的 JSON 样子（手机端按这个写），缺了可缺省的字段、不认识的来源种类时的读法。
#[test]
fn task_messages() {
    let list = ClientMsg::ListTasks { req: 5, dir: "/Users/me/dev".into() };
    let json = serde_json::to_string(&list).unwrap();
    assert_eq!(json, r#"{"type":"list_tasks","req":5,"dir":"/Users/me/dev"}"#);
    assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), list);

    let tasks = HostMsg::Tasks {
        req: 5,
        dir: "/Users/me/dev".into(),
        sources: vec![TaskSource {
            kind: TaskSourceKind::PackageJson,
            file: "/Users/me/dev/package.json".into(),
            project: None,
            tasks: vec![TaskEntry {
                name: "dev".into(),
                command: "npm run dev".into(),
                description: Some("vite".into()),
            }],
            truncated: false,
        }],
    };
    let json = serde_json::to_string(&tasks).unwrap();
    assert_eq!(
        json,
        r#"{"type":"tasks","req":5,"dir":"/Users/me/dev","sources":[{"kind":"package_json","file":"/Users/me/dev/package.json","tasks":[{"name":"dev","command":"npm run dev","description":"vite"}],"truncated":false}]}"#
    );
    assert_eq!(serde_json::from_str::<HostMsg>(&json).unwrap(), tasks);
    let short: HostMsg = serde_json::from_str(
        r#"{"type":"tasks","req":5,"dir":"/","sources":[{"kind":"justfile","file":"/justfile","tasks":[{"name":"a","command":"just a"}]}]}"#,
    )
    .unwrap();
    let HostMsg::Tasks { sources, .. } = short else { panic!("expected tasks") };
    assert_eq!(sources[0].kind, TaskSourceKind::Unknown);
    assert_eq!(sources[0].tasks[0].description, None);
    assert!(!sources[0].truncated);
}

/// 容器的消息的 JSON 样子：问什么按 `ask` 分，做什么按 `action` 分，都平铺在 `request` 里。
#[test]
fn container_messages() {
    fn round_trip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(message: &T, json: &str) {
        assert_eq!(serde_json::to_string(message).unwrap(), json);
        assert_eq!(&serde_json::from_str::<T>(json).unwrap(), message);
    }
    let docker = EngineId { kind: EngineKind::Docker, context: "default".into() };
    let ask = |request| ClientMsg::Containers { req: 1, request };
    round_trip(&ask(ContainerRequest::Engines), r#"{"type":"containers","req":1,"request":{"ask":"engines"}}"#);
    round_trip(
        &ask(ContainerRequest::Watch { engine: docker.clone(), resource: ResourceKind::Images, seen: Some(7) }),
        r#"{"type":"containers","req":1,"request":{"ask":"watch","engine":{"kind":"docker","context":"default"},"resource":"images","seen":7}}"#,
    );
    let stop = ContainerAction::Containers { ids: vec!["a1".into()], step: ContainerStep::Stop };
    round_trip(
        &ask(ContainerRequest::Act { engine: docker.clone(), action: stop }),
        r#"{"type":"containers","req":1,"request":{"ask":"act","engine":{"kind":"docker","context":"default"},"action":"containers","ids":["a1"],"step":"stop"}}"#,
    );
    let workload = WorkloadId { kind: WorkloadKind::Deployment, namespace: "demo".into(), name: "web".into() };
    round_trip(
        &ContainerAction::ScaleWorkload { workload, replicas: 3 },
        r#"{"action":"scale_workload","type":"deployment","namespace":"demo","name":"web","replicas":3}"#,
    );
    let reply = |reply| HostMsg::Containers { req: 1, reply };
    let engine = Engine { id: docker, endpoint: "unix:///var/run/docker.sock".into(), current: true };
    let engines = Engines { docker: Some("/usr/bin/docker".into()), kubectl: None, engines: vec![engine] };
    round_trip(
        &reply(ContainerReply::Engines(engines)),
        r#"{"type":"containers","req":1,"reply":{"answer":"engines","docker":"/usr/bin/docker","engines":[{"kind":"docker","context":"default","endpoint":"unix:///var/run/docker.sock","current":true}]}}"#,
    );
    let volume = Volume { name: "html".into(), driver: "local".into(), project: None };
    round_trip(
        &reply(ContainerReply::Resources { resources: Resources::Volumes(vec![volume]) }),
        r#"{"type":"containers","req":1,"reply":{"answer":"resources","resources":{"kind":"volumes","items":[{"name":"html","driver":"local"}]}}}"#,
    );
}

/// 模拟器的消息的 JSON 样子：哪一台平铺在 `Simulator` 里，要做的事按 `action` 分。
#[test]
fn simulator_messages() {
    fn round_trip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(message: &T, json: &str) {
        assert_eq!(serde_json::to_string(message).unwrap(), json);
        assert_eq!(&serde_json::from_str::<T>(json).unwrap(), message);
    }
    let pixel = SimulatorId { platform: SimulatorPlatform::Android, id: "Pixel_9".into() };
    round_trip(&ClientMsg::ListSimulators { req: 1, platforms_only: false }, r#"{"type":"list_simulators","req":1}"#);
    round_trip(
        &ClientMsg::ListSimulators { req: 1, platforms_only: true },
        r#"{"type":"list_simulators","req":1,"platforms_only":true}"#,
    );
    round_trip(
        &ClientMsg::Simulator { req: 2, simulator: pixel.clone(), action: SimulatorAction::Boot },
        r#"{"type":"simulator","req":2,"simulator":{"platform":"android","id":"Pixel_9"},"action":{"action":"boot"}}"#,
    );
    let swipe = SimulatorAction::Swipe { from: (1, 2), to: (3, 4), duration_ms: 300 };
    round_trip(&swipe, r#"{"action":"swipe","from":[1,2],"to":[3,4],"duration_ms":300}"#);
    round_trip(
        &SimulatorAction::Press { button: SimulatorButton::AppSwitcher },
        r#"{"action":"press","button":"app_switcher"}"#,
    );
    round_trip(
        &ClientMsg::ShowSimulator { req: 3, simulator: pixel.clone(), name: "Pixel 9".into() },
        r#"{"type":"show_simulator","req":3,"simulator":{"platform":"android","id":"Pixel_9"},"name":"Pixel 9"}"#,
    );
    round_trip(
        &ClientMsg::ListSimulatorElements { req: 4, simulator: pixel.clone() },
        r#"{"type":"list_simulator_elements","req":4,"simulator":{"platform":"android","id":"Pixel_9"}}"#,
    );
    round_trip(
        &HostMsg::SimulatorElements {
            req: 4,
            elements: vec![SimulatorElement {
                depth: 1,
                kind: "Button".into(),
                id: "ok".into(),
                label: "OK".into(),
                value: String::new(),
                x: -3,
                y: 20,
                width: 100,
                height: 40,
                enabled: true,
                focused: false,
            }],
        },
        r#"{"type":"simulator_elements","req":4,"elements":[{"depth":1,"kind":"Button","id":"ok","label":"OK","value":"","x":-3,"y":20,"width":100,"height":40,"enabled":true,"focused":false}]}"#,
    );
    round_trip(
        &HostMsg::Simulators {
            req: 1,
            platforms: vec![SimulatorPlatform::Ios, SimulatorPlatform::Android],
            simulators: vec![Simulator {
                id: pixel,
                name: "Pixel 9".into(),
                system: "Android 16".into(),
                state: SimulatorState::Booted,
                unused: false,
                out_of_reach: false,
            }],
        },
        r#"{"type":"simulators","req":1,"platforms":["ios","android"],"simulators":[{"platform":"android","id":"Pixel_9","name":"Pixel 9","system":"Android 16","state":"booted"}]}"#,
    );
}

/// 新建模拟器、下载系统的消息的 JSON 样子。
#[test]
fn simulator_creation_messages() {
    fn round_trip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(message: &T, json: &str) {
        assert_eq!(serde_json::to_string(message).unwrap(), json);
        assert_eq!(&serde_json::from_str::<T>(json).unwrap(), message);
    }
    let platform = SimulatorPlatform::Ios;
    round_trip(
        &ClientMsg::ListSimulatorSystems { req: 1, platform, downloadable: true },
        r#"{"type":"list_simulator_systems","req":1,"platform":"ios","downloadable":true}"#,
    );
    let system = SimulatorSystem {
        id: "27.3".into(),
        name: "iOS 27.3".into(),
        detail: String::new(),
        downloaded: false,
        size: Some(9),
        models: vec![SimulatorModel { id: "t.iPhone".into(), name: "iPhone".into() }],
    };
    round_trip(
        &HostMsg::SimulatorSystems { req: 1, systems: vec![system] },
        r#"{"type":"simulator_systems","req":1,"systems":[{"id":"27.3","name":"iOS 27.3","downloaded":false,"size":9,"models":[{"id":"t.iPhone","name":"iPhone"}]}]}"#,
    );
    let step = SimulatorDownloadStep::Start { agreed: "Terms".into() };
    round_trip(
        &ClientMsg::DownloadSimulatorSystem { req: 2, platform, system: "27.3".into(), step },
        r#"{"type":"download_simulator_system","req":2,"platform":"ios","system":"27.3","step":{"step":"start","agreed":"Terms"}}"#,
    );
    round_trip(
        &HostMsg::SimulatorDownload { req: 2, download: SimulatorDownload::Running { percent: Some(3) } },
        r#"{"type":"simulator_download","req":2,"download":{"state":"running","percent":3}}"#,
    );
    round_trip(
        &ClientMsg::CreateSimulator {
            req: 3,
            platform,
            name: "Mine".into(),
            system: "27.3".into(),
            model: "t.iPhone".into(),
        },
        r#"{"type":"create_simulator","req":3,"platform":"ios","name":"Mine","system":"27.3","model":"t.iPhone"}"#,
    );
    let simulator = SimulatorId { platform, id: "A-1".into() };
    round_trip(
        &HostMsg::SimulatorCreated { req: 3, simulator },
        r#"{"type":"simulator_created","req":3,"simulator":{"platform":"ios","id":"A-1"}}"#,
    );
}

/// 编好的回话里只认最外层的 `req`：转给界面的请求里套着的不算。
#[test]
fn the_req_of_an_encoded_reply() {
    let req_in = |message: &HostMsg| HostMsg::req_in(&Frame::control(message).unwrap().payload);
    assert_eq!(req_in(&HostMsg::Spawned { req: 3, id: ID }), Some(3));
    assert_eq!(req_in(&HostMsg::Error { req: None, id: Some(ID), message: "gone".into(), reason: None }), None);
    assert_eq!(req_in(&HostMsg::Bell { id: ID }), None);
    assert_eq!(req_in(&HostMsg::ScreenText { req: Some(7), id: ID, text: "x".into(), truncated: false }), Some(7));
    assert_eq!(req_in(&HostMsg::ScreenText { req: None, id: ID, text: "x".into(), truncated: false }), None);
    let ui = HostMsg::UiRequest { ui: 1, request: Box::new(ClientMsg::ListTodos { req: 9 }) };
    assert_eq!(req_in(&ui), None);
}

/// 新宿主报了旧前端不认识的 shell 种类时，整条回话照样读得出来，那一项是 `Other`。
#[test]
fn unknown_shell_kinds_read_as_other() {
    let json = r#"{"type":"shells","req":3,"shells":[{"kind":"nushell","program":"nu.exe"},{"kind":"cmd","program":"cmd.exe"}]}"#;
    let HostMsg::Shells { shells, .. } = serde_json::from_str(json).unwrap() else { panic!("expected shells") };
    let kinds: Vec<_> = shells.iter().map(|shell| shell.kind).collect();
    assert_eq!(kinds, [ShellProfileKind::Other, ShellProfileKind::Cmd]);
}
