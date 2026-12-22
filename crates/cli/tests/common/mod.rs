//! 假宿主：在临时 socket 上接连接，自动回 `Hello`，其余控制消息和输入按测试给的脚本回话，收到的
//! 消息和输入都记下来给测试查。

#![allow(dead_code)]

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener, UnixStream};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use runode_cli::Env;
use runode_protocol::{
    BuildId, ClientMsg, Frame, FrameKind, HostMsg, PROTOCOL_VERSION, PaneLayout, PaneRect, SessionId, SessionInfo,
    TabLayout, WindowLayout, WorkspaceLayout, read_frame, write_frame,
};
use runode_types::{
    agent::{Agent, AgentKind, AgentState},
    grid::GridSize,
    session::SessionMeta,
};
#[cfg(windows)]
pub use uds_windows::{UnixListener, UnixStream};

pub const SIZE: GridSize = GridSize { cols: 80, rows: 24, cell_width_px: 8, cell_height_px: 16 };

/// 假宿主收到的东西。
#[derive(Debug, PartialEq)]
#[allow(clippy::large_enum_variant, reason = "Windows 的路径大，`ClientMsg` 跟着大；测试里收的消息不多")]
pub enum Received {
    Control(ClientMsg),
    Input(u32, Vec<u8>),
}

pub struct FakeHost {
    pub env: Env,
    pub received: mpsc::Receiver<Received>,
    /// 临时目录，`env.dirs.home` 指向它下面的 `home`。
    pub dir: std::path::PathBuf,
}

impl FakeHost {
    /// 起一个假宿主。`script` 对每条控制消息给出要回的消息；对 `Hello` 什么都不回时由假宿主回
    /// `welcome(false)`。连上来的每条连接都由它回话，同一个测试里能跑好几条命令。
    pub fn start(name: &str, mut script: impl FnMut(&ClientMsg) -> Vec<HostMsg> + Send + 'static) -> Self {
        Self::start_with_input(name, move |received| match received {
            Received::Control(message) => script(message),
            Received::Input(..) => vec![],
        })
    }

    /// 起一个假宿主，`script` 对收到的每条控制消息和每段输入给出要回的消息；对 `Hello` 什么都不回时
    /// 由假宿主回 `welcome(false)`。
    pub fn start_with_input(name: &str, script: impl FnMut(&Received) -> Vec<HostMsg> + Send + 'static) -> Self {
        let socket = socket_path(name);
        let dir = socket.parent().unwrap().to_path_buf();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let (tx, received) = mpsc::channel();
        let script = Arc::new(Mutex::new(script));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (tx, script) = (tx.clone(), script.clone());
                thread::spawn(move || serve(stream, &tx, &script));
            }
        });
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let dirs = runode_paths::Dirs { home: Some(home), ..runode_paths::Dirs::default() };
        let env = Env { socket: Some(socket), build: "test".into(), dirs, ..Env::default() };
        Self { env, received, dir }
    }

    /// 收到过的全部东西，等连接上的消息都到了再取。
    pub fn drain(&self) -> Vec<Received> {
        let mut all = Vec::new();
        while let Ok(item) = self.received.recv_timeout(Duration::from_millis(300)) {
            all.push(item);
        }
        all
    }
}

/// 名叫 `name` 的假宿主听的 socket；路径只由名字定，宿主起来之前就能用。
pub fn socket_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("rnc-{}-{name}", std::process::id())).join("host.sock")
}

/// 一条连接从头到尾：收到的交给 `script`，它不回 `Hello` 时替它回。
fn serve(mut stream: UnixStream, tx: &mpsc::Sender<Received>, script: &Mutex<impl FnMut(&Received) -> Vec<HostMsg>>) {
    let mut writer = stream.try_clone().unwrap();
    let mut reply = |message: &HostMsg| {
        let frame = Frame::control(message).unwrap();
        write_frame(&mut writer, FrameKind::Control, 0, &frame.payload).is_ok()
    };
    while let Ok(Some(frame)) = read_frame(&mut stream) {
        let received = if frame.kind == FrameKind::Input {
            Received::Input(frame.channel, frame.payload)
        } else {
            Received::Control(frame.message().unwrap())
        };
        let mut replies = (script.lock().unwrap())(&received);
        if replies.is_empty() && matches!(received, Received::Control(ClientMsg::Hello { .. })) {
            replies.push(welcome(false));
        }
        let _ = tx.send(received);
        if !replies.iter().all(&mut reply) {
            return;
        }
    }
}

/// 回 `Hello` 的 `Welcome`；`todos` 是宿主认得看板的消息，认得时也认得这个版本看板的全部消息。
pub fn welcome(todos: bool) -> HostMsg {
    HostMsg::Welcome {
        protocol: PROTOCOL_VERSION,
        build: BuildId("test".into()),
        host_pid: 1,
        snapshot_format: 1,
        standalone: false,
        handoff: 0,
        keep_awake: false,
        todos,
        board: if todos { runode_protocol::todo::BOARD_LEVEL } else { 0 },
        shells: false,
        screen_req: false,
        desktops: 0,
        os: String::new(),
        home: None,
        paste_path: false,
    }
}

/// 跑一条命令，返回退出码、标准输出和标准错误。
pub fn run(args: &str, env: &Env) -> (i32, String, String) {
    let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = runode_cli::run(&args, env, &mut out, &mut err);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

pub fn id(n: u128) -> SessionId {
    SessionId(n)
}

pub fn meta(title: &str, agent: Option<(AgentKind, AgentState)>) -> SessionMeta {
    SessionMeta {
        title: Some(title.into()),
        agent: agent.map(|(kind, state)| Agent { kind, state }),
        cwd: Some("/tmp/project".into()),
        ..SessionMeta::default()
    }
}

pub fn session(id: SessionId, meta: SessionMeta) -> SessionInfo {
    SessionInfo { id, size: SIZE, meta, clients: 1, claimed: true, exited: false, size_owner: None }
}

/// 状态变成 `state` 的 `Meta`。
pub fn agent_now(id: SessionId, state: AgentState) -> HostMsg {
    HostMsg::Meta { id, meta: meta("agent", Some((AgentKind::Claude, state))), shell: None }
}

/// 收到过的控制消息，等连接上的消息都到了再取。
pub fn controls(fake: &FakeHost) -> Vec<ClientMsg> {
    fake.drain()
        .into_iter()
        .filter_map(|r| match r {
            Received::Control(message) => Some(message),
            Received::Input(..) => None,
        })
        .collect()
}

/// 标签里的一个分屏：序号、会话和在标签区域里的位置（0..1000）。
pub fn pane(index: u32, id: SessionId, (x, y, width, height): (u16, u16, u16, u16), focused: bool) -> PaneLayout {
    PaneLayout { index, id, rect: PaneRect { x, y, width, height }, focused, floating: false }
}

pub fn tab(index: u32, active: bool, panes: Vec<PaneLayout>) -> TabLayout {
    TabLayout { index, active, panes }
}

pub fn workspace(index: u32, active: bool, tabs: Vec<TabLayout>) -> WorkspaceLayout {
    WorkspaceLayout { index, name: None, dir: None, active, tabs }
}

pub fn window(index: u32, front: bool, workspaces: Vec<WorkspaceLayout>) -> WindowLayout {
    WindowLayout { index, front, workspaces }
}

/// 整个标签区域。
pub const WHOLE: (u16, u16, u16, u16) = (0, 0, PaneRect::EXTENT, PaneRect::EXTENT);
