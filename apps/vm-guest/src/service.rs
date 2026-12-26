//! 守着一个服务：退出了就再起，要它停就好好停下。

use std::{
    os::unix::process::CommandExt as _,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use runode_linux_vm::wire;

use crate::{
    boot::LOGS,
    connection::Guest,
    log::{copy_to, say},
    machine::{kill, limit_files, terminate},
};

/// 服务刚起来时能同时开着多少文件，容器跟着它。Linux 一般给这么多：有的程序按这个数逐个关文件、分内存，多了很慢。
/// 要更多的自己会提。
const FILES: libc::rlim_t = 1024;

/// 起来以后跑满这么久才算起成了，再退出时重新从最短的间隔等起。
const SETTLED: Duration = Duration::from_secs(60);

/// 一再起不来时，两次之间最多等多久。
const LONGEST_WAIT: Duration = Duration::from_secs(30);

/// 停一个服务最多等多久：dockerd 要先停掉容器，每个容器有十秒。
const STOP_LIMIT: Duration = Duration::from_secs(25);

/// 一个守着的服务。
pub struct Service {
    what: wire::Service,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    wanted: bool,
    /// 守着它的线程还在。
    kept: bool,
    pid: Option<u32>,
}

impl Service {
    pub fn new(what: wire::Service) -> Self {
        Self { what, state: Mutex::default(), changed: Condvar::new() }
    }

    /// 要它一直跑着，每次用 `command` 起。已经在守着时什么也不做。
    pub fn keep(self: &Arc<Self>, guest: &Arc<Guest>, command: impl Fn() -> Command + Send + 'static) {
        let mut state = self.lock();
        state.wanted = true;
        if std::mem::replace(&mut state.kept, true) {
            return;
        }
        let (service, guest) = (Arc::clone(self), Arc::clone(guest));
        thread::spawn(move || service.run(&guest, command));
    }

    pub fn wanted(&self) -> bool {
        self.lock().wanted
    }

    /// 请它停下，等它停好。
    pub fn stop(&self) {
        let mut state = self.lock();
        state.wanted = false;
        if let Some(pid) = state.pid {
            // k3s 收拾自己要好几秒，都是用不着的：它的库不怕半路结束，容器由别处停。
            if self.what == wire::Service::Kubernetes { kill(pid) } else { terminate(pid) }
        }
        self.changed.notify_all();
        let deadline = Instant::now() + STOP_LIMIT;
        while state.kept {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                say(format_args!("{:?} does not stop", self.what));
                return;
            };
            state = self.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn run(&self, guest: &Guest, command: impl Fn() -> Command) {
        let mut wait = Duration::from_secs(1);
        while self.wanted() {
            let started = Instant::now();
            let log = self.run_once(command());
            let state = self.lock();
            if !state.wanted {
                break;
            }
            say(format_args!("{:?} quit: {log}", self.what));
            guest.report(&wire::Report::Failed { what: self.what, log });
            if started.elapsed() > SETTLED {
                wait = Duration::from_secs(1);
            }
            drop(self.changed.wait_timeout_while(state, wait, |state| state.wanted));
            wait = (wait * 2).min(LONGEST_WAIT);
        }
        self.lock().kept = false;
        self.changed.notify_all();
    }

    /// 起一次，等它退出，返回它最后说的几行。
    fn run_once(&self, mut command: Command) -> String {
        let mut child = {
            let mut state = self.lock();
            if !state.wanted {
                return String::new();
            }
            // SAFETY: fork 之后只调了 `setrlimit`，它是异步信号安全的。
            unsafe { command.pre_exec(|| limit_files(FILES)) };
            // 两个输出接到同一根管道上，日志里的先后才对。
            let spawned = std::io::pipe().and_then(|(read, write)| {
                command.stdin(Stdio::null()).stdout(write.try_clone()?).stderr(write);
                Ok((command.spawn()?, read))
            });
            // 命令里还拿着管道的写端，不放手日志就等不到头。
            drop(command);
            match spawned {
                Ok((child, read)) => {
                    state.pid = Some(child.id());
                    (child, copy_to(self.log_file(), read))
                }
                Err(err) => return err.to_string(),
            }
        };
        let status = child.0.wait();
        self.lock().pid = None;
        let log = child.1.text();
        match status {
            Ok(status) if log.is_empty() => status.to_string(),
            _ => log,
        }
    }

    fn log_file(&self) -> PathBuf {
        PathBuf::from(LOGS).join(match self.what {
            wire::Service::Containerd => "containerd.log",
            wire::Service::Docker => "dockerd.log",
            wire::Service::Kubernetes => "k3s.log",
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
