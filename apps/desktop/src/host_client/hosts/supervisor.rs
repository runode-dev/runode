//! 一台远端主机的连接由一个线程（supervisor）管着。这里是 SSH 主机和配对的电脑共用的部分：连接的状态，叫它再试、
//! 断开，退避和心跳；怎么连、没连上算哪种原因，由各自的 supervisor 循环定。

use std::{
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use super::{HostError, HostId, Phase, RemoteEvent, Status, emit, holding_new_hosts};
use crate::host_client::Link;

/// 第几次重连前等多久；走完了还连不上就停下。
const RETRY_DELAYS: [Duration; 6] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
];
/// 连着时每隔这么久问一次宿主还在不在。
const HEARTBEAT: Duration = Duration::from_secs(15);
/// 心跳最多等这么久回话，等不到按断开处理。
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);

/// 一台远端主机的连接。
pub struct Supervised<E> {
    pub id: HostId,
    /// 日志里怎么称呼它。
    label: String,
    state: Mutex<State<E>>,
    changed: Condvar,
}

pub struct State<E> {
    pub status: Status,
    /// 要连着；`disconnect` 后为假，supervisor 等到再要连。
    pub wanted: bool,
    /// 不等退避，马上再试，可以问用户。
    hurry: bool,
    /// 睡醒或网络变了，不等退避马上再试，不问用户（`nudge`）。
    nudged: bool,
    /// 重连的退避走完了停在 `Status::Stopped`，网络变了可以再试。
    gave_up: bool,
    /// 被忘掉了，supervisor 不再等着要连，退出。
    pub forgotten: bool,
    /// 连着时最近一次心跳来回花的时间。
    latency: Option<Duration>,
    /// 这种主机自己记的。正在用的连接也记在这里：看 `wanted` 和记下它在同一把锁里办，`disconnect` 漏不掉刚起的。
    pub extra: E,
}

impl<E> Supervised<E> {
    pub fn new(id: HostId, label: String, extra: E) -> Self {
        let state = State {
            status: Status::Idle,
            wanted: !holding_new_hosts(),
            hurry: false,
            nudged: false,
            gave_up: false,
            forgotten: false,
            latency: None,
            extra,
        };
        Self { id, label, state: Mutex::new(state), changed: Condvar::new() }
    }

    pub fn state(&self) -> MutexGuard<'_, State<E>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn status(&self) -> Status {
        self.state().status.clone()
    }

    /// 连着时最近一次心跳到远端宿主来回花的时间；没连着、还没测过时为空。
    pub fn latency(&self) -> Option<Duration> {
        self.state().latency
    }

    pub fn set_status(&self, status: Status) {
        let mut state = self.state();
        if state.status == status {
            return;
        }
        state.status = status;
        drop(state);
        emit(RemoteEvent::Status(self.id.clone()));
    }

    /// 不等退避马上再连；停着的（要用户来办的）也再试一次，这次可以问用户。停着、没在连的当场改成在连，
    /// 调用方紧接着读到的不是上回停下的状态。
    pub fn retry_now(&self) {
        let mut state = self.state();
        state.wanted = true;
        state.hurry = true;
        let woken = !state.forgotten && matches!(state.status, Status::Stopped { .. } | Status::Idle);
        self.wake(state, woken);
    }

    /// 睡醒或网络变了：正在等着重连的、重连放弃了的不等退避马上再试，退避从头算，这次不问用户。要用户来办的、
    /// 断开了的不动。
    pub fn nudge(&self) {
        let mut state = self.state();
        let stopped = matches!(state.status, Status::Stopped { .. });
        if !state.wanted || state.forgotten || !matches!(state.status, Status::Waiting { .. }) && !state.gave_up {
            return;
        }
        state.nudged = true;
        self.wake(state, stopped);
    }

    /// 叫醒 supervisor；`show` 时当场把状态改成在连，调用方紧接着读到的不是上回停下的状态。
    fn wake(&self, mut state: MutexGuard<'_, State<E>>, show: bool) {
        if show {
            state.status = Status::Connecting(Phase::Authenticating);
        }
        self.changed.notify_all();
        drop(state);
        if show {
            emit(RemoteEvent::Status(self.id.clone()));
        }
    }

    /// 不再要连，也不再自己重连，直到 `retry_now`；`cut` 掐断正在用的连接。
    pub fn disconnect(&self, cut: impl FnOnce(&mut E)) {
        let mut state = self.state();
        state.wanted = false;
        state.hurry = false;
        state.nudged = false;
        cut(&mut state.extra);
        self.changed.notify_all();
    }

    /// 等到要连着，没要连时状态是 `Status::Idle`。交回这次能不能问用户：头一次连、用户叫再试的能，退避重连的、
    /// 睡醒或网络变了再试的不能。这台主机被忘掉了时为空，supervisor 该退出了。
    pub fn wait_wanted(&self, attempt: &mut u32) -> Option<bool> {
        if !self.state().wanted {
            self.set_status(Status::Idle);
        }
        let mut state = self.state();
        while !state.wanted {
            if state.forgotten {
                return None;
            }
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        let hurry = std::mem::take(&mut state.hurry);
        let nudged = std::mem::take(&mut state.nudged);
        let interactive = hurry || *attempt == 0 && !nudged;
        if nudged {
            *attempt = 0;
        }
        Some(interactive)
    }

    /// 要用户来办：停下，等到要再试或断开。`auth` 是认证的问题。
    pub fn stop(&self, attempt: &mut u32, error: HostError, auth: bool) {
        tracing::warn!("connecting to {} needs the user: {error:?}", self.label);
        self.set_status(Status::Stopped { error, auth });
        self.wait_for_retry();
        *attempt = 0;
    }

    /// 断了或没连上：按 `RETRY_DELAYS` 等一会儿再试，走完了停下，等到要再试或断开。
    pub fn back_off(&self, attempt: &mut u32, error: HostError) {
        let Some(&delay) = RETRY_DELAYS.get(*attempt as usize) else {
            tracing::warn!("gave up reconnecting to {} after {attempt} attempts: {error:?}", self.label);
            self.state().gave_up = true;
            self.set_status(Status::Stopped { error, auth: false });
            self.wait_for_retry();
            self.state().gave_up = false;
            *attempt = 0;
            return;
        };
        *attempt += 1;
        tracing::info!("reconnecting to {} in {delay:?} (attempt {attempt}): {error:?}", self.label);
        self.set_status(Status::Waiting { attempt: *attempt, retry_at: Instant::now() + delay, error });
        self.sleep(delay);
    }

    /// 等用户要再试（`retry_now`）、睡醒或网络变了（`nudge`），或断开（`disconnect`）。
    fn wait_for_retry(&self) {
        let mut state = self.state();
        while state.wanted && !state.hurry && !state.nudged {
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// 等 `delay`，被 `retry_now`、`nudge`、`disconnect` 叫醒时提前回来。
    fn sleep(&self, delay: Duration) {
        let deadline = Instant::now() + delay;
        let mut state = self.state();
        while state.wanted && !state.hurry && !state.nudged {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            state = self.changed.wait_timeout(state, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// 连着时一直等到断开：`gone` 说连接没了，`link` 断了，不要连了，或者心跳等不到回话。
    pub fn watch(&self, link: &Link, mut gone: impl FnMut() -> bool) {
        let mut since_beat = Instant::now();
        while !gone() && self.state().wanted && link.connected() {
            // 连上后马上测一次延迟，之后每隔 `HEARTBEAT` 一次。
            if since_beat.elapsed() >= HEARTBEAT || self.latency().is_none() {
                since_beat = Instant::now();
                if !link.flush(HEARTBEAT_TIMEOUT) {
                    tracing::warn!("{} did not answer the heartbeat", self.label);
                    break;
                }
                self.state().latency = Some(since_beat.elapsed());
            }
            thread::sleep(Duration::from_millis(250));
        }
        self.state().latency = None;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{HostError, HostId, Phase, Status, Supervised};

    /// 睡醒、网络变了只叫醒在等重连和重连放弃了的主机，要用户来办的、断开了的不动；放弃了的当场显示在连。
    #[test]
    fn nudge_wakes_only_hosts_waiting_to_reconnect() {
        let nudged = |status: Status, gave_up: bool, wanted: bool| {
            let conn = Supervised::new(HostId::Ssh("nudge".into()), "nudge".into(), ());
            {
                let mut state = conn.state();
                state.status = status;
                state.gave_up = gave_up;
                state.wanted = wanted;
            }
            conn.nudge();
            let state = conn.state();
            (state.nudged, state.status.clone())
        };
        let timed_out = || HostError::Plain("timed out".into());
        let waiting = Status::Waiting { attempt: 3, retry_at: Instant::now(), error: timed_out() };
        assert!(nudged(waiting.clone(), false, true).0);
        assert!(!nudged(waiting, false, false).0);
        let stopped = || Status::Stopped { error: timed_out(), auth: false };
        assert_eq!(nudged(stopped(), true, true), (true, Status::Connecting(Phase::Authenticating)));
        assert_eq!(nudged(stopped(), false, true), (false, stopped()));
        assert!(!nudged(Status::Idle, false, true).0);
    }
}
