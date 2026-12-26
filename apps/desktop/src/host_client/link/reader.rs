//! 读线程（`host-link-reader`）：读宿主发来的帧，按会话分发成 `LinkEvent`。输出帧按通道找到会话，
//! 快照帧拼好到 `SnapshotEnd` 作为一份 `Screen` 交出去，带 `req` 的回话和读屏的回话交给等着的调用方，
//! `UiRequest` 交给界面；连接断开或者宿主说 `Goodbye` 时退出。每帧都带着读线程自己那条连接的代数，
//! 连接已经换过时丢掉：换上新连接后旧连接上已经读进来的帧不能按新连接的通道、请求号和会话处理。

use std::{io::BufReader, sync::mpsc};

use runode_protocol::{AttachMode, ClientMsg, FrameKind, GoodbyeReason, HostMsg, SessionId, read_frame};

use super::{Attached, Inner, LinkEvent, READ_BUFFER, Screen, State, UiTicket, UnixStream};

/// 读线程：读到连接断开（或者宿主说 `Goodbye`）为止。
pub(super) fn read_loop(inner: &Inner, generation: u64, stream: UnixStream) {
    let mut reader = BufReader::with_capacity(READ_BUFFER, stream);
    loop {
        let frame = match read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => return,
            Err(err) => {
                tracing::debug!("the host connection broke: {err}");
                return;
            }
        };
        match frame.kind {
            FrameKind::Output => output(inner, generation, frame.channel, frame.payload),
            FrameKind::Snapshot => snapshot(inner, generation, frame.channel, &frame.payload),
            FrameKind::Control => match frame.message::<HostMsg>() {
                Ok(HostMsg::Goodbye { reason }) => {
                    tracing::info!("the host said goodbye: {reason:?}");
                    if reason == GoodbyeReason::Shutdown {
                        inner.ended_all(generation);
                    }
                    return;
                }
                Ok(message) => dispatch(inner, generation, message),
                Err(err) => tracing::debug!("unreadable message from the host: {err}"),
            },
            FrameKind::Input | FrameKind::Video | FrameKind::Audio | FrameKind::Media => {
                tracing::debug!("the host sent a {:?} frame", frame.kind)
            }
        }
    }
}

/// 第 `generation` 条连接上的一块输出：交给这个通道的会话；通道不认识（旧的订阅、已经不看了）或者
/// 连接已经换过时丢掉。
pub(super) fn output(inner: &Inner, generation: u64, channel: u32, data: Vec<u8>) {
    let mut state = inner.state();
    if state.generation != generation {
        return;
    }
    let Some(&id) = state.channels.get(&channel) else { return };
    let alive = match state.sessions.get_mut(&id) {
        Some(route) if route.attaching == 0 && route.assembling.is_none() => route.deliver_output(id, data),
        _ => true,
    };
    if !alive {
        drop_route(&mut state, id);
    }
}

pub(super) fn snapshot(inner: &Inner, generation: u64, channel: u32, data: &[u8]) {
    let mut state = inner.state();
    if state.generation != generation {
        return;
    }
    let Some(&id) = state.channels.get(&channel) else { return };
    if let Some(route) = state.sessions.get_mut(&id)
        && let Some((_, assembled)) = &mut route.assembling
    {
        assembled.extend_from_slice(data);
    }
}

/// 忘掉这个会话的登记，之后它的帧丢掉：收的一方不要了时在这里（视图丢掉时自己发 `Detach` 或
/// `Kill`，这里不发），发了 `Detach`、`Kill` 时在 `Link::forget`。
pub(super) fn drop_route(state: &mut State, id: SessionId) {
    if let Some(route) = state.sessions.remove(&id)
        && let Some(channel) = route.channel
    {
        state.channels.remove(&channel);
    }
}

/// 第 `generation` 条连接上的一条控制消息：回话交给等着的调用方，会话的消息交给那个会话；连接已经
/// 换过时丢掉。
pub(super) fn dispatch(inner: &Inner, generation: u64, mut message: HostMsg) {
    if inner.windows_paths.load(std::sync::atomic::Ordering::Relaxed) {
        slash_paths(&mut message);
    }
    let mut state = inner.state();
    if state.generation != generation {
        tracing::debug!("dropped a message from an earlier host connection: {message:?}");
        return;
    }
    match message {
        HostMsg::Spawned { req, id } => match state.replies.remove(&req) {
            Some(reply) => {
                let _ = reply.send(HostMsg::Spawned { req, id });
            }
            None => {
                // 等的一方已经超时走了，没人要这个会话。
                drop(state);
                tracing::debug!("ending session {id}, spawned after its caller gave up");
                let _ = inner.control_on(generation, &ClientMsg::Kill { id });
            }
        },
        message @ (HostMsg::Tasks { req, .. }
        | HostMsg::Shells { req, .. }
        | HostMsg::Simulators { req, .. }
        | HostMsg::Containers { req, .. }
        | HostMsg::SimulatorSystems { req, .. }
        | HostMsg::SimulatorCreated { req, .. }
        | HostMsg::SimulatorDownload { req, .. }
        | HostMsg::Commands { req, .. }
        | HostMsg::Dirs { req, .. }
        | HostMsg::Layout { req, .. }
        | HostMsg::Todos { req, .. }
        | HostMsg::DoneTodos { req, .. }
        | HostMsg::ScheduleRuns { req, .. }
        | HostMsg::Todo { req, .. }
        | HostMsg::TodoAdded { req, .. }
        | HostMsg::Done { req }
        | HostMsg::Opened { req, .. }) => {
            if let Some(reply) = state.replies.remove(&req) {
                let _ = reply.send(message);
            }
        }
        HostMsg::TodosChanged => {
            drop(state);
            let _ = inner.todos.unbounded_send(());
        }
        HostMsg::SessionList { sessions } => {
            // 等的一方超时走了，它的位置还排在队里：跳过这些，交给下一个还在等的。回话按先后
            // 到，交出去的可能是前一个请求的，那也只早一点。
            let mut sessions = sessions;
            while let Some(reply) = state.lists.pop_front() {
                match reply.send(sessions) {
                    Ok(()) => break,
                    Err(mpsc::SendError(back)) => sessions = back,
                }
            }
        }
        HostMsg::UiRequest { ui, request } => {
            let ticket = UiTicket::new(ui, generation);
            drop(state);
            if inner.ui.unbounded_send((ticket, *request)).is_err() {
                let reply =
                    HostMsg::Error { req: None, id: None, message: "the runode app is quitting".into(), reason: None };
                let _ = inner.control_on(generation, &ClientMsg::UiReply { ui, reply: Box::new(reply) });
            }
        }
        HostMsg::Attached { id, channel, size, mode, mut meta, settings, shell } => {
            let Some(route) = state.sessions.get_mut(&id) else {
                // 等着的时候不看了（`Detach`、`Kill` 已经跟在 `Attach` 后面发出去了）。
                return;
            };
            route.attaching = route.attaching.saturating_sub(1);
            if route.attaching > 0 {
                // 之前那个 `Attach` 的，新的还在后面。
                return;
            }
            route.channel = Some(channel);
            route.shell = shell;
            if let Some(report) = &route.shell {
                report.fill(&mut meta);
            }
            let queued = std::mem::take(&mut route.queued);
            let attached = Attached { id, channel, size, mode, meta, settings };
            let alive = if mode == AttachMode::MetaOnly {
                route.deliver(LinkEvent::Screen(Screen { attached, data: Vec::new() })) && route.settle()
            } else {
                route.assembling = Some((attached, Vec::new()));
                true
            };
            state.channels.insert(channel, id);
            if !alive {
                drop_route(&mut state, id);
                return;
            }
            // 拿着 `state` 写：别的线程要等这里写完才看得到通道，之后的输入排在攒着的后面。
            for data in queued {
                if inner.write_input(channel, &data).is_err() {
                    break;
                }
            }
        }
        HostMsg::SnapshotEnd { id } => {
            let Some(route) = state.sessions.get_mut(&id) else { return };
            if let Some((attached, data)) = route.assembling.take()
                && !(route.deliver(LinkEvent::Screen(Screen { attached, data })) && route.settle())
            {
                drop_route(&mut state, id);
            }
        }
        HostMsg::Error { req: Some(req), id, message, reason } if state.replies.contains_key(&req) => {
            if let Some(reply) = state.replies.remove(&req) {
                let _ = reply.send(HostMsg::Error { req: Some(req), id, message, reason });
            }
        }
        message @ HostMsg::ScreenText { req: Some(req), .. } => match state.replies.remove(&req) {
            Some(reply) => {
                let _ = reply.send(message);
            }
            None => tracing::debug!("dropped a screen read answered after its caller gave up: {message:?}"),
        },
        // 宿主回 `Attach` 的错误不带 `req`，这边发的带 `req` 的请求都登记在 `replies` 里：没登记的只能是调用方
        // 已经不等了的回话，不能当成哪个会话出了错。
        HostMsg::Error { req: Some(req), message, .. } => {
            tracing::debug!("dropped an error for request {req} after its caller gave up: {message}");
        }
        HostMsg::ScreenText { req: None, id, text, .. } if state.screen_reads.contains_key(&id) => {
            answer_screen_read(&mut state, id, Ok(text));
        }
        HostMsg::Error { req: None, id: Some(id), message, reason } => {
            // 连接着这个会话时的错误先算连接的：它不交出去，视图就一直卡在连接中；读屏没拿到回话只是等到超时。
            // 登记着的读屏都已经不等了时，错误照常交给看这个会话的视图。
            if state.screen_reads.contains_key(&id)
                && !state.sessions.get(&id).is_some_and(|route| route.attaching > 0)
                && answer_screen_read(&mut state, id, Err(crate::host_client::error_text(&message, reason.as_ref())))
            {
                return;
            }
            let Some(route) = state.sessions.get_mut(&id) else {
                tracing::debug!("error from the host about session {id}: {message}");
                return;
            };
            // 正连着时的错误当成这次没连成（多半是会话已经没了）。
            if route.attaching > 0 {
                route.attaching -= 1;
                if let Some(first) = route.first_screen.take() {
                    let _ = first.send(Err(message));
                    return;
                }
            }
            if !(route.deliver(LinkEvent::Msg(HostMsg::Error { req: None, id: Some(id), message, reason }))
                && route.settle())
            {
                drop_route(&mut state, id);
            }
        }
        HostMsg::Error { message, .. } => tracing::warn!("the host reported an error: {message}"),
        mut message => {
            let Some(id) = session_of(&message) else {
                tracing::debug!("ignored a message from the host: {message:?}");
                return;
            };
            let alive = match state.sessions.get_mut(&id) {
                Some(route) if route.attaching == 0 => {
                    route.complete_meta(&mut message);
                    route.deliver(LinkEvent::Msg(message))
                }
                // 正连着时旧订阅的消息用不上：新的屏幕和 `Attached` 带着最新的状态。只有会话结束了
                // 要留着：新的订阅可能连不上（会话已经没了），视图只能靠它知道。
                Some(route) if matches!(message, HostMsg::Exited { .. }) => {
                    route.exited = Some(message);
                    true
                }
                _ => true,
            };
            if !alive {
                drop_route(&mut state, id);
            }
        }
    }
}

/// 宿主回读屏不带 `req` 时，把会话 `id` 的一次读屏回话交给最早登记、还在等的调用方；已经不等了的（超时走了）
/// 跳过，回话交给下一个。返回交出去了没有：登记的都已经不等了时为假。
///
/// shortcut: 超时那次读屏晚到的回话会交给下一次读屏，拿到的是旧屏幕；连着的宿主都报 `screen_req` 后去掉这条路。
fn answer_screen_read(state: &mut State, id: SessionId, mut answer: Result<String, String>) -> bool {
    let Some(waiting) = state.screen_reads.get_mut(&id) else { return false };
    let mut delivered = false;
    while let Some(reader) = waiting.pop_front() {
        match reader.send(answer) {
            Ok(()) => {
                delivered = true;
                break;
            }
            Err(mpsc::SendError(back)) => answer = back,
        }
    }
    if waiting.is_empty() {
        state.screen_reads.remove(&id);
    }
    delivered
}

/// 消息里的会话目录和转来的界面请求里的目录，`\` 换成 `/`（`Link::set_windows_paths`）。
fn slash_paths(message: &mut HostMsg) {
    fn slash(path: &mut std::path::PathBuf) {
        if path.as_os_str().as_encoded_bytes().contains(&b'\\') {
            *path = path.to_string_lossy().replace('\\', "/").into();
        }
    }
    let slash_meta = |meta: &mut runode_types::session::SessionMeta| {
        [&mut meta.cwd, &mut meta.prompt_cwd].into_iter().flatten().for_each(slash);
    };
    match message {
        HostMsg::Attached { meta, .. } | HostMsg::Meta { meta, .. } => slash_meta(meta),
        HostMsg::SessionList { sessions } => sessions.iter_mut().for_each(|session| slash_meta(&mut session.meta)),
        HostMsg::UiRequest { request, .. } => match request.as_mut() {
            ClientMsg::OpenWorkspace { dir, .. } => slash(dir),
            ClientMsg::Open { cwd: Some(cwd), .. } => slash(cwd),
            _ => {}
        },
        _ => {}
    }
}

/// 属于某个会话、要交给它的消息是哪个会话的。
fn session_of(message: &HostMsg) -> Option<SessionId> {
    match message {
        HostMsg::Resized { id, .. }
        | HostMsg::ThemeApplied { id, .. }
        | HostMsg::Meta { id, .. }
        | HostMsg::CommandFinished { id, .. }
        | HostMsg::Resync { id, .. }
        | HostMsg::Exited { id, .. }
        | HostMsg::Bell { id }
        | HostMsg::Notify { id, .. }
        | HostMsg::ResizeWindow { id, .. }
        | HostMsg::ScreenText { id, .. }
        | HostMsg::SizeOwner { id, .. } => Some(*id),
        _ => None,
    }
}
