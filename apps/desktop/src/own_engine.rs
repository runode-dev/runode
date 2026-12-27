//! 看着和吩咐一台电脑上自带的 Docker 引擎，容器页和设置页各开一份。
//!
//! 开着时一直等它有变化（`ContainerRequest::OwnEngine`），变了就通知；丢掉就不再等。

use std::time::Duration;

use futures::future::BoxFuture;
use gpui::{AppContext as _, AsyncApp, Context, Task, WeakEntity};
use runode_types::{
    container::{ContainerReply, ContainerRequest},
    engine::{EngineCommand, EngineSettings, EngineStatus, OwnEngine},
};

use crate::{host_client::hosts::HostId, i18n::tr};

/// 问不到时过这么久再问。
const RETRY: Duration = Duration::from_secs(5);

/// 向 `HostId` 那台电脑上管容器的进程问一件事，问不到时是原因。
pub type Ask = fn(HostId, ContainerRequest) -> BoxFuture<'static, Result<ContainerReply, String>>;

pub struct EngineWatch {
    host: HostId,
    ask: Ask,
    engine: Option<OwnEngine>,
    /// 问过一次了，没问到的也算。
    asked: bool,
    /// 正在吩咐的那件事，回话了就清掉。
    doing: Option<EngineCommand>,
    /// 没办成的上一件事和原因。
    failure: Option<(EngineCommand, String)>,
    _following: Task<()>,
}

impl EngineWatch {
    pub fn new(host: HostId, ask: Ask, cx: &mut Context<Self>) -> Self {
        let following = cx.spawn(Self::follow);
        Self { host, ask, engine: None, asked: false, doing: None, failure: None, _following: following }
    }

    /// 自带的引擎；还没问到，或者那台电脑上不能用时为空。
    pub fn engine(&self) -> Option<&OwnEngine> {
        self.engine.as_ref()
    }

    /// 还不知道那台电脑上能不能用自带的引擎。
    pub fn is_looking(&self) -> bool {
        !self.asked
    }

    pub fn doing(&self) -> Option<EngineCommand> {
        self.doing
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_ref().map(|(_, reason)| reason.as_str())
    }

    /// 没办成的上一件事是什么。
    pub fn failed(&self) -> Option<EngineCommand> {
        self.failure.as_ref().map(|(command, _)| *command)
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.failure = None;
        cx.notify();
    }

    /// 吩咐一件事；上一件还没回话时不办。
    pub fn command(&mut self, command: EngineCommand, cx: &mut Context<Self>) {
        if self.doing.is_some() {
            return;
        }
        (self.doing, self.failure) = (Some(command), None);
        let asked = (self.ask)(self.host.clone(), ContainerRequest::Engine { command });
        cx.spawn(async move |this, cx| {
            let failure = asked.await.err().map(|reason| (command, reason));
            // 启用没启用、设置和占的磁盘不算变化，等不来，办完重问一遍。
            let engine = Self::look(&this, None, cx).await;
            this.update(cx, |this, cx| {
                (this.doing, this.failure) = (None, failure);
                if let Some(Ok(engine)) = engine {
                    this.engine = engine;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// 用 `change` 改设置，先按改了的画。
    pub fn set(&mut self, change: impl FnOnce(&mut EngineSettings), cx: &mut Context<Self>) {
        if self.doing.is_some() {
            return;
        }
        let Some(engine) = &mut self.engine else { return };
        change(&mut engine.settings);
        let command = EngineCommand::Set { settings: engine.settings };
        self.command(command, cx);
    }

    async fn look(
        this: &WeakEntity<Self>,
        seen: Option<EngineStatus>,
        cx: &mut AsyncApp,
    ) -> Option<Result<Option<OwnEngine>, String>> {
        let request = ContainerRequest::OwnEngine { seen };
        let asked = this.update(cx, |this, _| (this.ask)(this.host.clone(), request)).ok()?;
        Some(match asked.await {
            Ok(ContainerReply::OwnEngine { engine }) => Ok(engine),
            Ok(other) => Err(format!("unexpected answer: {other:?}")),
            Err(reason) => Err(reason),
        })
    }

    async fn follow(this: WeakEntity<Self>, cx: &mut AsyncApp) {
        let mut seen = None;
        loop {
            let answer = Self::look(&this, seen.clone(), cx).await;
            let asked = this.update(cx, |this, cx| {
                if !std::mem::replace(&mut this.asked, true) {
                    cx.notify();
                }
            });
            if asked.is_err() {
                return;
            }
            match answer {
                Some(Ok(Some(engine))) => {
                    seen = Some(engine.status.clone());
                    let updated = this.update(cx, |this, cx| {
                        // 正在吩咐时问到的设置可能是改之前的，等那件事办完了再重问。
                        let settings = this.engine.as_ref().filter(|_| this.doing.is_some()).map(|it| it.settings);
                        let engine = OwnEngine { settings: settings.unwrap_or(engine.settings), ..engine };
                        if this.engine.as_ref() != Some(&engine) {
                            this.engine = Some(engine);
                            cx.notify();
                        }
                    });
                    if updated.is_err() {
                        return;
                    }
                }
                Some(Err(_)) => cx.background_executor().timer(RETRY).await,
                // 页关了，或者那台电脑上不能用。
                Some(Ok(None)) | None => return,
            }
        }
    }
}

/// 用户的 `tool`（docker 或 kubectl）找不到引擎，写给用户看。
pub fn unlinked(tool: &str, reason: &str) -> String {
    rust_i18n::t!("containers.own.unlinked", tool = tool, reason = reason).into_owned()
}

/// 办 `EngineCommand::SetUpDomains` 的按钮上写什么，`doing` 是正在吩咐的那件事。
pub fn set_up_domains_label(doing: Option<EngineCommand>) -> String {
    tr(match doing {
        Some(EngineCommand::SetUpDomains) => "containers.domains.waiting",
        _ if cfg!(windows) => "containers.domains.enable",
        _ => "containers.domains.trust",
    })
}

/// 建一份看着主机 `host` 的。
pub fn watch<V: 'static>(host: HostId, ask: Ask, cx: &mut Context<V>) -> gpui::Entity<EngineWatch> {
    cx.new(|cx| EngineWatch::new(host, ask, cx))
}
