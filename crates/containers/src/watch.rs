//! 等引擎里的东西有变化。每个引擎起一个 `docker events` 或 `kubectl get --watch`，它每打印一行版本号加一；没人再问时
//! 结束它。

use std::{
    collections::HashMap,
    io::{self, BufRead as _, BufReader, Read},
    process::{Child, Stdio},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use runode_types::container::{EngineId, EngineKind, ResourceKind, WATCH_WAIT_SECS};

use crate::tool::{docker_in, kubectl_in};

/// 没人在等持续这么久就不看了：问的一方拿到回话后要在这之前接着问。
const FORGET: Duration = Duration::from_secs(5);
/// 有变化后等这么久再回，连着的一串算一次。
const SETTLE: Duration = Duration::from_millis(200);

/// 看着什么：docker 的一个事件流里各类东西都有，kubectl 一次只看一类。
type Key = (EngineId, &'static str);

static WATCHERS: Mutex<Option<HashMap<Key, Arc<Watcher>>>> = Mutex::new(None);
/// 下一个 `Watcher` 从哪个版本号数起。
static NEXT_REVISION: AtomicU64 = AtomicU64::new(0);

struct Watcher {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    revision: u64,
    /// 在等的请求数，以及最后一个等完的时间。
    waiting: usize,
    asked: Instant,
    /// 不再看着了，以及它最后说的话。
    ended: Option<String>,
}

/// 等 `engine` 里的 `resource` 有变化，返回现在的版本号。`seen` 是上回返回的，和现在的不一样时马上返回；没变化时等满
/// `WATCH_WAIT_SECS` 秒。看不了时报错。
pub fn watch(engine: &EngineId, resource: ResourceKind, seen: Option<u64>) -> io::Result<u64> {
    let watcher = watcher(engine, resource)?;
    let mut state = watcher.state.lock().unwrap_or_else(PoisonError::into_inner);
    state.waiting += 1;
    if Some(state.revision) == seen && state.ended.is_none() {
        let wait = Duration::from_secs(WATCH_WAIT_SECS);
        state = (watcher.changed)
            .wait_timeout_while(state, wait, |state| Some(state.revision) == seen && state.ended.is_none())
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        if Some(state.revision) != seen {
            drop(state);
            thread::sleep(SETTLE);
            state = watcher.state.lock().unwrap_or_else(PoisonError::into_inner);
        }
    }
    state.waiting -= 1;
    state.asked = Instant::now();
    match &state.ended {
        Some(said) => Err(io::Error::other(said.clone())),
        None => Ok(state.revision),
    }
}

/// 还看着哪个引擎。这时退出进程会把起的 docker 和 kubectl 留在后台。
pub fn watching() -> bool {
    WATCHERS.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|watchers| !watchers.is_empty())
}

/// 看着 `engine` 里 `resource` 的那一个，没有时起一个。
fn watcher(engine: &EngineId, resource: ResourceKind) -> io::Result<Arc<Watcher>> {
    let what = match resource {
        ResourceKind::Services => "services",
        // 工作负载的副本数跟着 Pod 变。
        ResourceKind::Pods | ResourceKind::Workloads => "pods",
        _ => "events",
    };
    let key = (engine.clone(), what);
    let mut watchers = WATCHERS.lock().unwrap_or_else(PoisonError::into_inner);
    let watchers = watchers.get_or_insert_default();
    if let Some(watcher) = watchers.get(&key) {
        return Ok(watcher.clone());
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let mut command = match engine.kind {
        // 从现在起的都要：连上之前这一小段里发生的也补报。
        EngineKind::Docker => {
            let mut command = docker_in(&engine.context)?;
            command.args(["events", "--since", &now.as_secs().to_string(), "--format", "{{.Action}}"]);
            command
        }
        // 先列一遍现有的再报变化，中间不漏。
        EngineKind::Kubernetes => {
            let mut command = kubectl_in(&engine.context)?;
            command.args(["get", what, "--all-namespaces", "--watch", "--output", "name"]);
            command
        }
    };
    runode_subprocess::isolate(&mut command);
    let child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // 进程重启后接着数的版本号不能和上回回过的一样。
    let start = u64::try_from(now.as_millis()).unwrap_or_default();
    let revision = NEXT_REVISION.fetch_max(start, Ordering::Relaxed).max(start) + 1;
    NEXT_REVISION.fetch_max(revision, Ordering::Relaxed);
    let watcher = Arc::new(Watcher {
        state: Mutex::new(State { revision, waiting: 0, asked: Instant::now(), ended: None }),
        changed: Condvar::new(),
    });
    watchers.insert(key.clone(), watcher.clone());
    let watching = watcher.clone();
    thread::spawn(move || {
        let said = follow(child, &watching);
        if let Some(watchers) = &mut *WATCHERS.lock().unwrap_or_else(PoisonError::into_inner) {
            watchers.remove(&key);
        }
        watching.state.lock().unwrap_or_else(PoisonError::into_inner).ended = Some(said);
        watching.changed.notify_all();
    });
    Ok(watcher)
}

/// 跟着 `child` 的输出，到它退出或者没人再问为止，返回它最后说的话。
fn follow(mut child: Child, watcher: &Arc<Watcher>) -> String {
    let errors = child.stderr.take().map(|stderr| thread::spawn(move || last_line(stderr)));
    let pid = child.id();
    let reader = child.stdout.take().map(|stdout| {
        let watcher = watcher.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                // 健康检查和 `docker exec` 每次都报好几条，不改变列出来的东西。
                if !line.starts_with("exec_") {
                    let mut state = watcher.state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed) + 1;
                    drop(state);
                    watcher.changed.notify_all();
                }
            }
        })
    });
    while reader.as_ref().is_some_and(|reader| !reader.is_finished()) {
        thread::sleep(Duration::from_millis(500));
        let state = watcher.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.waiting == 0 && state.asked.elapsed() > FORGET {
            break;
        }
    }
    runode_subprocess::kill_tree(pid);
    let _ = child.wait();
    let said = errors.and_then(|errors| errors.join().ok()).unwrap_or_default();
    if said.is_empty() { "the connection to the engine closed".into() } else { said }
}

/// 读完 `pipe`，返回最后一个不空的行。
fn last_line(pipe: impl Read) -> String {
    let lines = BufReader::new(pipe).lines().map_while(Result::ok);
    lines.filter(|line| !line.trim().is_empty()).last().unwrap_or_default()
}
