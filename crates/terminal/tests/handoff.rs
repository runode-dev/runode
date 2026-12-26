//! 把一个真 shell 的 PTY 交出去、经 socket 传过去、在另一端接上：shell 不中断，输入输出、
//! 改尺寸和前台进程照常，丢掉接手的一端会结束 shell（停着接手、还没开闸的不会），shell 退出时
//! 接手的一端能发现。宿主那份
//! 会话导出、在另一端导入后状态照旧：对外公布的状态、正在跑的命令、停在报告中间的输出流。

#![cfg(unix)]

use std::{
    cell::OnceCell,
    fs::File,
    os::{
        fd::{AsFd as _, AsRawFd as _, BorrowedFd},
        unix::{fs::OpenOptionsExt as _, net::UnixStream},
    },
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use runode_terminal::{
    fd_passing::{recv_with_fds, send_with_fds},
    host_session::{HostSession, ImportScreen, RedactorState, ReportRedactor, SessionExport},
    pty::{Pty, PtyEvent, PtyHandoff, PtySink},
};
use runode_types::{
    grid::GridSize,
    session::DriveAction,
    settings::TermSettings,
    shell::{FinishedCommand, IntegrationMode},
};

const SIZE: GridSize = GridSize { cols: 80, rows: 24, cell_width_px: 8, cell_height_px: 16 };
const TIMEOUT: Duration = Duration::from_secs(10);

/// 收一个 `Pty` 的输出。
struct Output {
    rx: mpsc::Receiver<PtyEvent>,
    text: String,
    exited: bool,
}

fn output() -> (PtySink, Output) {
    let (tx, rx) = mpsc::channel();
    (Box::new(move |event| tx.send(event).is_ok()), Output { rx, text: String::new(), exited: false })
}

impl Output {
    fn take(&mut self, event: PtyEvent) {
        match event {
            PtyEvent::Output(data) => self.text.push_str(&String::from_utf8_lossy(&data)),
            PtyEvent::Exited => self.exited = true,
        }
    }

    /// 已经收到的都收下，不等。
    fn drain(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.take(event);
        }
    }

    fn wait_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let until = Instant::now() + TIMEOUT;
        while !done(self) {
            let left = until.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(event) => self.take(event),
                Err(_) => panic!("timed out waiting for {what}; got {:?}", self.text),
            }
        }
    }

    fn wait_for(&mut self, needle: &str) {
        self.wait_until(needle, |output| output.text.contains(needle));
    }

    fn wait_exit(&mut self) {
        self.wait_until("the exit", |output| output.exited);
    }
}

/// 起一个交互式的 dash。不用 /bin/sh（macOS 上是 bash 3.2）：它在两条命令之间偶尔会把终端
/// 尺寸改回旧的，刚改完尺寸就 `stty size` 时读到的不一定是新尺寸，没有交接也一样。
fn shell() -> (Pty, Output) {
    let (sink, output) = output();
    let pty = Pty::spawn(SIZE, Some("/bin/dash"), None, IntegrationMode::Off, sink).unwrap();
    (pty, output)
}

fn alive(pid: u32) -> bool {
    // SAFETY: 信号 0 不发信号，只检查进程在不在。
    unsafe { libc::kill(libc::pid_t::try_from(pid).unwrap(), 0) == 0 }
}

fn eventually(what: &str, check: impl Fn() -> bool) {
    let until = Instant::now() + TIMEOUT;
    while !check() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn winsize(master: BorrowedFd<'_>) -> (u16, u16) {
    let mut size = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: `master` 开着；`TIOCGWINSZ` 只往传进去的结构里写。
    assert_eq!(unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGWINSZ, &raw mut size) }, 0);
    (size.ws_col, size.ws_row)
}

/// 经 socketpair 把交出来的会话传到「另一端」：master 走 `SCM_RIGHTS`，其余字段编成一行文字，
/// 没写出去的输入原样跟在后面；口令不经 socket，直接带过去。交出方自己那份描述符随后就关掉。
fn send_across(handoff: PtyHandoff) -> PtyHandoff {
    let report_token = handoff.report_token.clone();
    let (a, b) = UnixStream::pair().unwrap();
    let mut message = format!(
        "{} {} {} {} {}\n",
        handoff.pid, handoff.size.cols, handoff.size.rows, handoff.size.cell_width_px, handoff.size.cell_height_px
    )
    .into_bytes();
    message.extend_from_slice(&handoff.pending_input);
    // 消息可能比 socket 的缓冲大，另起线程发。
    let sender = thread::spawn(move || {
        send_with_fds(&a, &message, &[handoff.master.as_fd()]).unwrap();
        drop(handoff);
    });
    let (data, mut fds) = recv_with_fds(&b).unwrap();
    sender.join().unwrap();
    let newline = data.iter().position(|&b| b == b'\n').unwrap();
    let pending_input = data[newline + 1..].to_vec();
    let fields: Vec<u32> =
        std::str::from_utf8(&data[..newline]).unwrap().split(' ').map(|f| f.parse().unwrap()).collect();
    let [pid, cols, rows, cell_width_px, cell_height_px] = fields[..] else { panic!("bad fields {fields:?}") };
    let size = GridSize {
        cols: u16::try_from(cols).unwrap(),
        rows: u16::try_from(rows).unwrap(),
        cell_width_px: u16::try_from(cell_width_px).unwrap(),
        cell_height_px: u16::try_from(cell_height_px).unwrap(),
    };
    assert_eq!(fds.len(), 1);
    PtyHandoff { master: fds.remove(0), pid, size, report_token, pending_input }
}

/// 装作启动时注入了 shell 集成的报告口令。
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
/// shell 集成标出的提示符：`$ ` 是提示符，后面是用户输入。
const PROMPT: &[u8] = b"\x1b]133;A\x07$ \x1b]133;B\x07";

/// 宿主那份会话，接在一个真 dash 上，装作启动时注入了集成、口令是 `TOKEN`（dash 自己不报告，
/// 报告由测试喂进 VT）：起好 dash，交出来，带上口令再接手。
fn reporting_session() -> (HostSession, Output) {
    let (mut pty, _) = shell();
    let mut handoff = pty.release().unwrap();
    drop(pty);
    handoff.report_token = Some(TOKEN.into());
    let (sink, output) = output();
    let pty = Pty::adopt(handoff, sink).unwrap();
    (HostSession::new(SIZE, pty, None, &TermSettings::default()).unwrap(), output)
}

/// 交接时宿主那份会话的交出方一侧：叫停读线程、等它结束，导出状态，交出 PTY 经 socket 传过去，
/// 在另一端停着接手。返回导出的状态、停着的 `Pty` 和收它输出的一端。
fn hand_over(session: &mut HostSession) -> (SessionExport, Pty, Output) {
    session.stop_reading();
    eventually("the reader to finish", || session.pty_reader_finished());
    let export = session.export();
    let handoff = session.release_pty().unwrap();
    let (sink, output) = output();
    let pty = Pty::adopt_paused(send_across(handoff), sink).unwrap();
    (export, pty, output)
}

fn import(pty: Pty, screen: ImportScreen<'_>, export: SessionExport) -> HostSession {
    HostSession::import(pty, screen, export).unwrap_or_else(|err| panic!("{err}"))
}

/// 问 shell 自己的进程号。
fn shell_pid(pty: &Pty, output: &mut Output) -> u32 {
    // 回显的命令里是 `%s`，输出里才是数字。
    pty.writer.write(b"printf 'pid:%s:end\\n' $$\n");
    output.wait_until("the pid", |output| output.text.contains(":end\r"));
    let start = output.text.rfind("pid:").unwrap() + 4;
    let end = start + output.text[start..].find(":end").unwrap();
    output.text[start..end].parse().unwrap()
}

#[test]
fn a_handed_over_shell_keeps_running() {
    let (mut old, mut old_output) = shell();
    old.writer.write(b"echo before-$((1+1))\n");
    old_output.wait_for("before-2");

    // 交出前刚敲的命令：写线程写完才交出，输出由哪边读到都行，但一个字节也不能丢。
    old.writer.write(b"echo queued-$((3+4))\n");
    old.stop_reading();
    let handoff = old.release().unwrap();
    let pid = handoff.pid;
    assert_eq!(handoff.size, SIZE);
    // 交出后旧的一端不再管这个会话：改尺寸不碰 PTY，写进去的丢掉，丢掉它也不结束 shell。
    assert!(!old.foreground_is_shell());
    old.resize(GridSize { cols: 120, rows: 50, ..SIZE });
    assert_eq!(winsize(handoff.master.as_fd()), (SIZE.cols, SIZE.rows));
    old.writer.write(b"echo lost-$((4+4))\n");
    assert!(old.release().is_err(), "a pty can be handed off only once");
    drop(old);
    let (sink, mut new_output) = output();
    let new = Pty::adopt(send_across(handoff), sink).unwrap();
    assert!(new.started());

    // 交出的一方全关掉了，shell 还活着。
    thread::sleep(Duration::from_millis(200));
    assert!(alive(pid));
    old_output.drain();
    assert!(!old_output.exited, "the old side must not report an exit");
    assert!(!old_output.text.contains("lost-8"));
    new_output.wait_until("queued-7", |new| old_output.text.contains("queued-7") || new.text.contains("queued-7"));

    new.writer.write(b"echo after-$((2+3))\n");
    new_output.wait_for("after-5");

    new.resize(GridSize { cols: 100, rows: 40, ..SIZE });
    new.writer.write(b"stty size\n");
    new_output.wait_for("40 100");

    // 前台进程组照常读得到。
    eventually("the shell in the foreground", || new.foreground_is_shell());
    new.writer.write(b"sleep 30\n");
    eventually("sleep in the foreground", || !new.foreground_is_shell());
    new.writer.write(b"\x03");
    eventually("the shell back in the foreground", || new.foreground_is_shell());

    assert!(!new_output.text.contains("lost-8"));
    new.writer.write(b"exit\n");
    new_output.wait_exit();
    eventually("the shell to be gone", || !alive(pid));
}

#[test]
fn dropping_the_adopted_pty_ends_the_shell() {
    let (mut old, mut old_output) = shell();
    old.writer.write(b"echo ready\n");
    old_output.wait_for("ready");
    let handoff = old.release().unwrap();
    drop(old);
    let pid = handoff.pid;
    let (sink, mut new_output) = output();
    let new = Pty::adopt(send_across(handoff), sink).unwrap();
    // 前台跑着一个程序，它也要一起结束。
    new.writer.write(b"sleep 30\n");
    eventually("sleep in the foreground", || !new.foreground_is_shell());
    drop(new);
    new_output.wait_exit();
    eventually("the shell to be gone", || !alive(pid));
}

/// 交出之后、接手之前 shell 就退出了：接手的一端马上发现。
#[test]
fn a_shell_that_exited_before_adoption_is_noticed() {
    let (mut old, mut old_output) = shell();
    old.writer.write(b"echo ready\n");
    old_output.wait_for("ready");
    let handoff = old.release().unwrap();
    drop(old);
    let pid = handoff.pid;
    // SAFETY: 只是给测试自己起的 shell 发信号。
    unsafe { libc::kill(libc::pid_t::try_from(pid).unwrap(), libc::SIGKILL) };
    // 不等它被回收再接：PTY 里还有没读的输出时，shell 退出关终端看来要等输出被读走，没人读
    // master 时偶尔十几秒都没被回收；接手的一端读了就走得完。
    thread::sleep(Duration::from_millis(200));
    let (sink, mut new_output) = output();
    let _new = Pty::adopt(send_across(handoff), sink).unwrap();
    new_output.wait_exit();
    eventually("the shell to be gone", || !alive(pid));
}

/// 宿主那份会话按交接的顺序走一遍：叫停读线程、喂完收到的输出、编快照、交出 PTY。交出后
/// 丢掉会话不结束 shell，接手的一端照常用。
#[test]
fn a_host_session_hands_its_pty_over() {
    let (pty, mut old_output) = shell();
    let mut session = HostSession::new(SIZE, pty, None, &TermSettings::default()).unwrap();
    session.write(b"echo ready\n".to_vec());
    old_output.wait_for("ready");
    session.stop_reading();
    eventually("the reader to finish", || session.pty_reader_finished());
    old_output.drain();
    session.feed(old_output.text.as_bytes());
    let handoff = session.release_pty().unwrap();
    let pid = handoff.pid;
    assert!(session.screen_text(None).unwrap().contains("ready"));
    assert!(session.snapshot().is_ok());
    // 交出后改尺寸只改这边的 VT。
    assert!(session.resize(GridSize { cols: 120, rows: 50, ..SIZE }));
    assert_eq!(winsize(handoff.master.as_fd()), (SIZE.cols, SIZE.rows));
    drop(session);
    thread::sleep(Duration::from_millis(200));
    assert!(alive(pid));
    let (sink, mut new_output) = output();
    let new = Pty::adopt(send_across(handoff), sink).unwrap();
    new.writer.write(b"echo still-$((1+2))\n");
    new_output.wait_for("still-3");
    new.writer.write(b"exit\n");
    new_output.wait_exit();
}

/// 叫停读线程后不交了，接着读：输出还交给原来的 `PtySink`，停着的时候写的也不丢。
#[test]
fn a_host_session_resumes_reading() {
    let (pty, mut out) = shell();
    let mut session = HostSession::new(SIZE, pty, None, &TermSettings::default()).unwrap();
    session.write(b"echo ready\n".to_vec());
    out.wait_for("ready");
    session.stop_reading();
    eventually("the reader to finish", || session.pty_reader_finished());
    session.write(b"echo resumed-$((5+5))\n".to_vec());
    thread::sleep(Duration::from_millis(300));
    out.drain();
    assert!(!out.text.contains("resumed-10"), "a stopped reader must not read");
    session.resume_reading().unwrap();
    assert!(!session.pty_reader_finished());
    out.wait_for("resumed-10");
}

/// 程序不读输入、写线程写不进去时，交出不等它，没写出去的输入跟着交过去，由接手的一端先写：
/// 一个字节都不丢，也不和之后的输入交错。
#[test]
fn input_the_program_has_not_read_is_handed_over() {
    // 程序停在读管道上、不读终端，直到测试关掉 `gate`：机器再慢，它也不会先把输入读走。
    let fifo = std::env::temp_dir().join(format!("runode-handoff-{}", std::process::id()));
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let (mut old, mut old_output) = shell();
    let command = format!("stty raw -echo; cat '{}'; head -c 70000 | wc -c; stty sane\n", fifo.display());
    old.writer.write(command.as_bytes());
    // 不阻塞地打开管道来写，要等 `cat` 已经打开它来读才成功。
    let gate = OnceCell::new();
    eventually("cat to open the pipe", || {
        let opened = File::options().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo);
        opened.is_ok_and(|file| gate.set(file).is_ok())
    });
    std::fs::remove_file(&fifo).unwrap();
    old.writer.send(vec![b'x'; 70000]);
    // 让写线程写满终端的输入队列、卡住。
    thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let handoff = old.release().unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "release waited {:?}", started.elapsed());
    let pending = handoff.pending_input.len();
    assert!(pending > 0 && pending < 70000, "{pending} bytes pending");
    drop(old);
    old_output.drain();
    let (sink, mut new_output) = output();
    let new = Pty::adopt(send_across(handoff), sink).unwrap();
    drop(gate);
    new_output.wait_for("70000");
    new.writer.write(b"exit\n");
    new_output.wait_exit();
}

/// 读线程按额度限流、会卡在 `PtySink` 里时，按「叫停、一边处理收到的输出一边等读线程结束、
/// 交出」走：不死锁，交出前后收到的输出接起来一行不缺。
#[test]
fn a_throttled_reader_is_stopped_without_losing_output() {
    const LINES: u32 = 30000;
    // 读线程每交一块输出要一个额度，测试线程处理完一块才还一个。
    let credits = Arc::new((Mutex::new(1usize), Condvar::new()));
    let (tx, rx) = mpsc::channel();
    let sink: PtySink = {
        let credits = credits.clone();
        Box::new(move |event| {
            let (available, freed) = &*credits;
            let mut available = available.lock().unwrap();
            while *available == 0 {
                available = freed.wait(available).unwrap();
            }
            *available -= 1;
            tx.send(event).is_ok()
        })
    };
    let give_back = || {
        let (available, freed) = &*credits;
        *available.lock().unwrap() += 1;
        freed.notify_all();
    };
    let mut before = String::new();
    let mut take = |event: PtyEvent| {
        if let PtyEvent::Output(data) = event {
            before.push_str(&String::from_utf8_lossy(&data));
        }
    };
    let mut old = Pty::spawn(SIZE, Some("/bin/dash"), None, IntegrationMode::Off, sink).unwrap();
    old.writer.write(format!("seq 1 {LINES}; echo DONE\n").as_bytes());
    // 读到一部分输出后再叫停，这时读线程多半正等着额度。
    let mut chunks = 0;
    while chunks < 20 {
        take(rx.recv_timeout(TIMEOUT).unwrap());
        give_back();
        chunks += 1;
    }
    old.stop_reading();
    while !old.reader_finished() {
        if let Ok(event) = rx.recv_timeout(Duration::from_millis(20)) {
            take(event);
            give_back();
        }
    }
    while let Ok(event) = rx.try_recv() {
        take(event);
    }
    let handoff = old.release().unwrap();
    drop(old);
    let (sink, mut new_output) = output();
    let new = Pty::adopt(send_across(handoff), sink).unwrap();
    new_output.wait_for("\nDONE");
    let all = before + &new_output.text;
    let numbers: Vec<u32> = all
        .split('\n')
        // 敲的命令回显得比 dash 印提示符早时，第一行输出跟在提示符后面。
        .map(|line| line.trim_end_matches('\r').trim_start_matches("$ "))
        .filter(|line| !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit()))
        .map(|line| line.parse().unwrap())
        .collect();
    assert_eq!(numbers, (1..=LINES).collect::<Vec<_>>());
    new.writer.write(b"exit\n");
    new_output.wait_exit();
}

/// 接手失败时交来的东西原样还回来，描述符没关，shell 还活着，改好了可以再接。
#[test]
fn a_failed_adoption_gives_the_handoff_back() {
    let (mut old, mut old_output) = shell();
    old.writer.write(b"echo ready\n");
    old_output.wait_for("ready");
    let mut handoff = old.release().unwrap();
    drop(old);
    let pid = handoff.pid;
    handoff.pid = 0;
    let (sink, _unused) = output();
    let mut handoff = match Pty::adopt(handoff, sink) {
        Ok(_) => panic!("adopting pid 0 must fail"),
        Err(err) => err.handoff,
    };
    thread::sleep(Duration::from_millis(200));
    assert!(alive(pid));
    handoff.pid = pid;
    let (sink, mut new_output) = output();
    let new = Pty::adopt(handoff, sink).unwrap();
    new.writer.write(b"echo again-$((6+6))\n");
    new_output.wait_for("again-12");
    new.writer.write(b"exit\n");
    new_output.wait_exit();
}

/// 没交出去的 `Pty` 照常丢掉：shell 被结束，也被回收了（`kill(pid, 0)` 对还没回收的僵尸也成功，
/// 回收后才失败）。
#[test]
fn dropping_a_pty_that_was_not_handed_off_ends_and_reaps_the_shell() {
    let (pty, mut out) = shell();
    let pid = shell_pid(&pty, &mut out);
    assert!(alive(pid));
    drop(pty);
    eventually("the shell to be ended and reaped", || !alive(pid));
}

#[test]
fn an_unstarted_pty_cannot_be_released() {
    let (sink, _output) = output();
    let mut pty = Pty::open(SIZE, sink).unwrap();
    assert!(pty.reader_finished());
    assert!(pty.release().is_err());
    // 出错时什么都没动，照常可用。
    assert!(!pty.started());
}

/// 导出、交出 PTY、在另一端停着接手再导入：对外公布的状态原样，不算变化；正在跑的命令结束时
/// 带着原来的开始时刻和目录记下来；报告了还没用上的目录和命令照样用上。再导出一遍和交出时的
/// 一样。
#[test]
fn an_exported_session_is_imported_as_it_was() {
    let (mut session, _out) = reporting_session();
    session.feed(format!("\x1b]2;my title\x07\x1b]6973;{TOKEN};path=/usr/bin%3A/bin\x07").as_bytes());
    session.feed(format!("\x1b]6973;{TOKEN};aliases=ll%20gs\x07\x1b]6973;{TOKEN};cwd=/work/repo\x07").as_bytes());
    session.feed(PROMPT);
    assert!(session.take_commands().is_empty());
    session.feed(format!("make\r\n\x1b]6973;{TOKEN};command=make\x07\x1b]133;C\x07building\r\n").as_bytes());
    assert!(session.take_commands().is_empty());
    // 下一个提示符前的目录和下一条命令已经报告了，还没用上。
    session.feed(format!("\x1b]6973;{TOKEN};cwd=/next\x07").as_bytes());
    session.drive(Some("someone".into()), DriveAction::Keys, 1234);
    session.refresh_foreground();
    let snapshot = session.snapshot().unwrap();

    let (mut export, pty, _new_out) = hand_over(&mut session);
    assert_eq!(export.meta.title.as_deref(), Some("my title"));
    assert_eq!(export.meta.shell_path, Some("/usr/bin:/bin".into()));
    assert_eq!(export.meta.prompt_cwd, Some("/work/repo".into()));
    assert!(export.meta.driver.is_some());
    // 命令开始运行时这一轮提示符就过去了。
    assert!(export.started && !export.prompt_reported);
    assert_eq!(export.report_token.as_deref(), Some(TOKEN));
    assert_eq!(export.pending_shell_cwd, Some("/next".into()));
    let running = export.running.as_mut().unwrap();
    assert_eq!((running.cmd.as_str(), running.cwd.as_deref()), ("make", Some(std::path::Path::new("/work/repo"))));
    // 开始时刻换成一个认得出的，看导入后用的是不是它。
    running.ts = 1000;
    // 口令不出现在调试输出里。
    assert!(!format!("{export:?}").contains(TOKEN));

    let mut imported = import(pty, ImportScreen::Snapshot(&snapshot), export.clone());
    assert_eq!(imported.meta(), export.meta);
    assert_eq!(imported.take_meta(), None);
    assert_eq!(imported.export(), export);
    assert!(imported.screen_text(None).unwrap().contains("building"));

    imported.feed(b"done\r\n\x1b]133;D;3\x07");
    let finished = imported.take_commands();
    assert_eq!(
        finished,
        [FinishedCommand { cmd: "make".into(), cwd: Some("/work/repo".into()), exit: Some(3), ts: 1000 }]
    );
    imported.feed(PROMPT);
    imported.take_commands();
    assert_eq!(imported.prompt_cwd(), Some("/next".into()));
    // 口令也带过来了：之后的报告照样采用。
    imported.feed(format!("\x1b]6973;{TOKEN};path=/opt/bin\x07").as_bytes());
    assert_eq!(imported.meta().shell_path, Some("/opt/bin".into()));
}

/// 脚本给命令结束签名（报告过版本 2）这件事不随交接带走：接手方认得交接时正在跑的那条命令不带
/// `end` 的结束（升级前加载的旧版脚本就是这样结束的），之后脚本在下一条命令开始时又报告版本，
/// 输出里伪造的结束就又不算了。
#[test]
fn signed_ends_are_learned_again_after_a_handoff() {
    let (mut session, _out) = reporting_session();
    let start = |command: &str| {
        format!("{command}\r\n\x1b]6973;{TOKEN};version=2\x07\x1b]6973;{TOKEN};command={command}\x07\x1b]133;C\x07")
    };
    session.feed(PROMPT);
    session.feed(start("make").as_bytes());
    assert!(session.take_commands().is_empty());
    let snapshot = session.snapshot().unwrap();
    let (export, pty, _new_out) = hand_over(&mut session);
    let mut imported = import(pty, ImportScreen::Snapshot(&snapshot), export);
    imported.feed(b"\x1b]133;D;3\x07");
    let finished: Vec<_> = imported.take_commands().into_iter().map(|c| (c.cmd, c.exit)).collect();
    assert_eq!(finished, [("make".to_owned(), Some(3))]);

    imported.feed(PROMPT);
    imported.feed(start("test").as_bytes());
    imported.feed(b"\x1b]133;D;0\x07");
    assert!(imported.take_commands().is_empty());
    imported.feed(format!("\x1b]6973;{TOKEN};end=\x07\x1b]133;D;1\x07").as_bytes());
    let finished: Vec<_> = imported.take_commands().into_iter().map(|c| (c.cmd, c.exit)).collect();
    assert_eq!(finished, [("test".to_owned(), Some(1))]);
}

/// 停着接手：打开闸门之前一个字节都不从 PTY 读，交出时没写出去的输入和之后写的都不写；打开
/// 之后按先后写出去，PTY 里攒着的输出照常读到。
#[test]
fn an_adopted_pty_stays_paused_until_resumed() {
    let (mut old, mut old_output) = shell();
    old.writer.write(b"echo ready\n");
    old_output.wait_for("ready");
    old.stop_reading();
    eventually("the reader to finish", || old.reader_finished());
    // 读线程停了以后 shell 的输出攒在 PTY 里。
    old.writer.write(b"echo queued-$((3+4))\n");
    thread::sleep(Duration::from_millis(300));
    let mut handoff = old.release().unwrap();
    drop(old);
    old_output.drain();
    assert!(!old_output.text.contains("queued-7"));

    let marker = std::env::temp_dir().join(format!("runode-paused-{}-{}", std::process::id(), handoff.pid));
    let _ = std::fs::remove_file(&marker);
    handoff.pending_input = format!("touch {}\n", marker.display()).into_bytes();
    let (sink, mut new_output) = output();
    let mut new = Pty::adopt_paused(send_across(handoff), sink).unwrap();
    new.writer.write(b"echo later-$((1+1))\n");
    thread::sleep(Duration::from_millis(500));
    new_output.drain();
    assert_eq!(new_output.text, "", "a paused pty must not be read");
    assert!(!marker.exists(), "a paused pty must not be written to");

    new.resume_reading().unwrap();
    new_output.wait_for("queued-7");
    new_output.wait_for("later-2");
    // 交出时没写出去的排在最前面。
    assert!(marker.exists());
    std::fs::remove_file(&marker).unwrap();
    new.writer.write(b"exit\n");
    new_output.wait_exit();
}

/// 停着接手后不接了（交出方回滚）：交回来的输入原样都在，一个字节都没写，shell 照常能再接。
#[test]
fn a_paused_pty_is_released_untouched() {
    let (mut old, mut old_output) = shell();
    old.writer.write(b"echo ready\n");
    old_output.wait_for("ready");
    let mut handoff = old.release().unwrap();
    drop(old);
    let pid = handoff.pid;
    handoff.pending_input = b"echo never-$((1+1))\n".to_vec();
    let (sink, mut paused_output) = output();
    let mut paused = Pty::adopt_paused(send_across(handoff), sink).unwrap();
    paused.writer.write(b"echo also-$((2+2))\n");
    let mut handoff = paused.release().unwrap();
    drop(paused);
    assert_eq!(handoff.pending_input, b"echo never-$((1+1))\necho also-$((2+2))\n");
    paused_output.drain();
    assert!(!paused_output.exited && paused_output.text.is_empty());
    thread::sleep(Duration::from_millis(200));
    assert!(alive(pid));

    handoff.pending_input.clear();
    let (sink, mut new_output) = output();
    let new = Pty::adopt(handoff, sink).unwrap();
    new.writer.write(b"echo alive-$((3+3))\n");
    new_output.wait_for("alive-6");
    assert!(!new_output.text.contains("never-2") && !new_output.text.contains("also-4"));
    new.writer.write(b"exit\n");
    new_output.wait_exit();
}

/// 描述符 `fd` 已经关了，或者号码已经被别处重用、指的不是 `device` 这个设备了。
fn closed_or_reused(fd: libc::c_int, device: libc::dev_t) -> bool {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: 只往本地结构里写；描述符关了时返回 -1。
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return true;
    }
    // SAFETY: `fstat` 成功时填好了整个结构。
    unsafe { stat.assume_init() }.st_rdev != device
}

fn device_of(fd: BorrowedFd<'_>) -> libc::dev_t {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `fd` 开着，只往本地结构里写。
    assert_eq!(unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) }, 0);
    // SAFETY: 上面成功了，结构已经填好。
    unsafe { stat.assume_init() }.st_rdev
}

/// 交出方还没提交时（它的 `Pty` 照常留着，交出去的是复制的一份 master），接手方停着的 `Pty` 在
/// 一个 panic 的线程里随栈展开丢掉：shell 不被结束，前台程序也不受影响，接手方那份 master 关掉了，
/// 交出方接着读写照常。
#[test]
fn dropping_a_paused_pty_on_panic_leaves_the_shell_to_the_old_side() {
    let (mut old, mut old_output) = shell();
    let pid = shell_pid(&old, &mut old_output);
    // 前台跑着一个程序，丢掉停着的一端时它也不能收到 SIGHUP。
    old.writer.write(b"sleep 30\n");
    eventually("sleep in the foreground", || !old.foreground_is_shell());
    old.stop_reading();
    eventually("the reader to finish", || old.reader_finished());
    let handoff = PtyHandoff {
        master: old.dup_master().unwrap(),
        pid,
        size: SIZE,
        report_token: None,
        pending_input: b"echo never-$((1+1))\n".to_vec(),
    };
    let handoff = send_across(handoff);
    let raw = handoff.master.as_raw_fd();
    let device = device_of(handoff.master.as_fd());
    let (sink, mut paused_output) = output();
    let paused = Pty::adopt_paused(handoff, sink).unwrap();
    paused.writer.write(b"echo also-$((2+2))\n");
    let panicked = thread::spawn(move || {
        let _paused = paused;
        panic!("the session thread panics while the pty is paused");
    })
    .join();
    assert!(panicked.is_err());
    assert!(closed_or_reused(raw, device), "the paused pty's master must be closed");
    paused_output.drain();
    assert!(!paused_output.exited && paused_output.text.is_empty());

    // 结束接手来的 shell 时等 SIGHUP 的时限过了也还活着，前台的 sleep 也还在。
    thread::sleep(Duration::from_millis(500));
    assert!(alive(pid), "the shell must survive a paused pty being dropped");
    assert!(!old.foreground_is_shell(), "the foreground program must survive too");

    // 交出方回滚：接着读，按 Ctrl-C 结束 sleep，照常用；停着那端排着的输入一个字节都没写。
    old.resume_reading().unwrap();
    old.writer.write(b"\x03");
    eventually("the shell back in the foreground", || old.foreground_is_shell());
    old.writer.write(b"echo alive-$((3+3))\n");
    old_output.wait_for("alive-6");
    assert!(!old_output.text.contains("never-2") && !old_output.text.contains("also-4"));
    old.writer.write(b"exit\n");
    old_output.wait_exit();
}

/// 停着接手、开过闸以后丢掉时结束 shell。
#[test]
fn dropping_a_resumed_paused_pty_ends_the_shell() {
    let (mut old, mut old_output) = shell();
    old.writer.write(b"echo ready\n");
    old_output.wait_for("ready");
    let handoff = old.release().unwrap();
    drop(old);
    let pid = handoff.pid;
    let (sink, mut new_output) = output();
    let mut new = Pty::adopt_paused(send_across(handoff), sink).unwrap();
    new.resume_reading().unwrap();
    new.writer.write(b"echo open-$((5+5))\n");
    new_output.wait_for("open-10");
    drop(new);
    new_output.wait_exit();
    eventually("the shell to be gone", || !alive(pid));
}

/// 输出流停在一条报告中间时交接：原始快照的续接里带着半条报告，接着别处的抹口令状态，剩下的
/// 部分到了以后报告照样采用，转给前端的那份里没有口令和报告的内容。
#[test]
fn a_report_split_by_the_handoff_is_adopted_and_redacted() {
    let (mut session, _out) = reporting_session();
    let mut redactor = ReportRedactor::new();
    let first = format!("before\x1b]6973;{}", &TOKEN[..10]);
    session.feed(first.as_bytes());
    redactor.redact(first.as_bytes());
    let state = redactor.state();
    assert_eq!(state, RedactorState { matched: 0, inside: true });
    let snapshot = session.snapshot().unwrap();

    let (export, pty, _new_out) = hand_over(&mut session);
    let mut imported = import(pty, ImportScreen::Snapshot(&snapshot), export);
    let mut redactor = ReportRedactor::from_state(state);
    assert!(redactor.in_report());
    let rest = format!("{};path=/opt/bin\x07after", &TOKEN[10..]);
    imported.feed(rest.as_bytes());
    assert_eq!(imported.meta().shell_path, Some("/opt/bin".into()));
    assert_eq!(redactor.redact(rest.as_bytes()).as_deref(), Some(&b"\x07after"[..]));
    let screen = imported.screen_text(None).unwrap();
    assert!(screen.contains("beforeafter"), "{screen:?}");
}

/// `HostSession::from_snapshot` 建的会话同样接得上快照停着的半条报告：剩下的部分到了以后照样采用。
#[test]
fn a_report_split_by_a_snapshot_is_adopted_from_the_snapshot() {
    let (mut session, _out) = reporting_session();
    session.feed(format!("before\x1b]6973;{}", &TOKEN[..10]).as_bytes());
    let snapshot = session.snapshot().unwrap();
    let (_export, pty, _new_out) = hand_over(&mut session);
    let mut rebuilt = HostSession::from_snapshot(&snapshot, pty, &TermSettings::default()).unwrap();
    rebuilt.feed(format!("{};path=/opt/bin\x07after", &TOKEN[10..]).as_bytes());
    assert_eq!(rebuilt.meta().shell_path, Some("/opt/bin".into()));
}

/// 快照用不了、退回重放时，重放不带没写完的序列：输出流刚对上报告开头的几个字节就交接了，
/// 补喂这几个字节，剩下的报告不会当成文字画上屏幕，照样采用。
#[test]
fn a_replay_resumes_a_report_prefix() {
    let (mut session, _out) = reporting_session();
    let mut redactor = ReportRedactor::new();
    let first = b"hello\x1b]6";
    session.feed(first);
    redactor.redact(first);
    let state = redactor.state();
    assert_eq!(state, RedactorState { matched: 3, inside: false });
    assert_eq!(state.resume_bytes(), b"\x1b]6");
    let replay = session.vt_replay().unwrap();

    let (export, pty, _new_out) = hand_over(&mut session);
    let rest = format!("973;{TOKEN};path=/opt/bin\x07world");
    // 快照解不开时 `pty` 还回来，换成重放再导入。
    let pty = HostSession::import(pty, ImportScreen::Snapshot(b"not a snapshot"), export.clone())
        .err()
        .expect("a bad snapshot must not import")
        .pty;
    let mut imported = import(pty, ImportScreen::Replay { bytes: &replay, redactor: state }, export.clone());
    assert_eq!(imported.meta(), export.meta);
    imported.feed(rest.as_bytes());
    let screen = imported.screen_text(None).unwrap();
    assert!(screen.contains("helloworld") && !screen.contains("973;"), "{screen:?}");
    assert_eq!(imported.meta().shell_path, Some("/opt/bin".into()));

    // 不补喂的话，剩下的报告连着口令画上了屏幕。
    let (sink, _unused) = output();
    let unstarted = SessionExport { started: false, ..export };
    let mut bare = import(
        Pty::open(SIZE, sink).unwrap(),
        ImportScreen::Replay { bytes: &replay, redactor: RedactorState::default() },
        unstarted,
    );
    bare.feed(rest.as_bytes());
    assert!(bare.screen_text(None).unwrap().contains("973;"));
}

/// 导出的会话启动过、接手的 PTY 却没启动（或者反过来）时不导入，PTY 还回来。
#[test]
fn an_import_onto_the_wrong_pty_gives_it_back() {
    let (sink, _unused) = output();
    let session = HostSession::new(SIZE, Pty::open(SIZE, sink).unwrap(), None, &TermSettings::default()).unwrap();
    let export = SessionExport { started: true, ..session.export() };
    let snapshot = session.snapshot().unwrap();
    let (sink, _unused) = output();
    let err = HostSession::import(Pty::open(SIZE, sink).unwrap(), ImportScreen::Snapshot(&snapshot), export)
        .err()
        .expect("must not import");
    assert!(!err.pty.started());
    assert!(err.to_string().contains("started"), "{err}");
}

/// 导入后前台 agent 接着交出时的状态：从快照或重放导入都一样，马上求值也不变，界面上的指示
/// 不会闪一下。
#[test]
fn an_imported_agent_does_not_flicker() {
    for title in ["⠋ 修 bug", "✳ 修 bug"] {
        let (sink, _unused) = output();
        let mut session =
            HostSession::new(SIZE, Pty::open(SIZE, sink).unwrap(), None, &TermSettings::default()).unwrap();
        session.feed(format!("\x1b]0;{title}\x07").as_bytes());
        let agent = session.meta().agent;
        assert!(agent.is_some(), "{title}");
        let (snapshot, replay) = (session.snapshot().unwrap(), session.vt_replay().unwrap());
        let screens = [
            ("snapshot", ImportScreen::Snapshot(&snapshot)),
            ("replay", ImportScreen::Replay { bytes: &replay, redactor: RedactorState::default() }),
        ];
        for (how, screen) in screens {
            let (sink, _unused) = output();
            let mut imported = import(Pty::open(SIZE, sink).unwrap(), screen, session.export());
            assert_eq!(imported.meta().agent, agent, "{title} {how}");
            assert!(!imported.poll_agent(), "{title} {how}");
            assert_eq!(imported.meta().agent, agent, "{title} {how}");
            assert_eq!(imported.take_meta(), None, "{title} {how}");
        }
    }
}
