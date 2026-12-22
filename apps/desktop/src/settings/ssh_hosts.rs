//! SSH 页的主机列表：连过的每台主机一行，写着连接状态，可以连接、断开、忘掉。主机是这次运行里连过的
//! （`host_client::ssh::remotes`），不进配置文件；还有工作区、终端用着的主机不能忘掉。宿主会跟着 ssh 的
//! 登录被结束的主机，行里另有一句提示和「装成登录服务」；连着的主机能清理远端用不着的 runode 构建。

use crate::ui::theme::Theme;
use gpui::{Context, Div, div, prelude::*};

use super::{
    SettingsView,
    controls::Press as _,
    host_rows::{
        ConnectionButtons, blocked, connection_buttons, dim_line, host_list, host_row, row_button, status_line,
    },
};
use crate::ui::a11y::heading;
use crate::{
    host_client::{
        hosts::{HostId, Status},
        ssh::{self, RemoteHost},
    },
    remote_hosts::{self, PruneJob, ServiceJob},
    ui::{
        button::{Button, ButtonVariant},
        font_size::FontSize,
    },
};

impl SettingsView {
    pub(super) fn render_ssh_hosts(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let add = Button::new("ssh-hosts-add", rust_i18n::t!("workspace.host_add").into_owned())
            .variant(ButtonVariant::Secondary)
            .on_press(cx, |_, _, cx| crate::window::add_remote_host(false, cx));
        let in_use = (self.hosts_in_use)(cx);
        let rows = ssh::remotes()
            .iter()
            .map(|host| {
                let used = in_use.contains(&HostId::Ssh(host.name.clone()));
                self.render_ssh_host(host, used, theme, cx).into_any_element()
            })
            .collect();
        let empty = rust_i18n::t!("settings.ssh_hosts.empty").into_owned();
        host_list(rows, "ssh-hosts-empty", empty, add, theme)
    }

    fn render_ssh_host(
        &self,
        host: &RemoteHost,
        in_use: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let name = host.name.clone();
        let id = HostId::Ssh(name.clone());
        let title = remote_hosts::display_name(&id, cx);
        // 起了显示名的主机，名字下面另写连接目标。
        let destination = remote_hosts::has_display_name(&id, cx).then(|| name.clone());
        let status = host.conn.status();
        let ConnectionButtons { remote_desktop, connect, disconnect } = connection_buttons(&id, &status, &title, cx);
        let bound = matches!(&status, Status::Connected(connected) if connected.session_bound);
        let job = remote_hosts::service_job(&name, cx);
        let prune_job = remote_hosts::prune_job(&name, cx);
        // 提示和它要不要用醒目的颜色。
        let notice = match (&job, &prune_job) {
            (Some(job), _) => {
                Some((remote_hosts::service_job_text(job), !matches!(job, ServiceJob::Done { moved: true })))
            }
            (None, Some(prune_job)) => {
                Some((remote_hosts::prune_job_text(prune_job), matches!(prune_job, PruneJob::Failed(_))))
            }
            (None, None) => bound.then(|| (rust_i18n::t!("settings.ssh_hosts.bound").into_owned(), true)),
        };
        let prune = matches!(status, Status::Connected(_)).then(|| {
            let button = row_button(&title, "settings.ssh_hosts.prune", "prune");
            if matches!(prune_job, Some(PruneJob::Running)) {
                return button.disabled(true);
            }
            let name = name.clone();
            button.on_press(cx, move |_, _, cx| remote_hosts::prune_builds(&name, cx))
        });
        let install = (bound && !matches!(job, Some(ServiceJob::Done { .. }))).then(|| {
            let button = row_button(&title, "settings.ssh_hosts.install_service", "install-service");
            if matches!(job, Some(ServiceJob::Running)) {
                return button.disabled(true);
            }
            let name = name.clone();
            button.on_press(cx, move |_, _, cx| remote_hosts::install_service(&name, false, cx))
        });
        let forget = row_button(&title, "settings.ssh_hosts.forget", "forget");
        let forget = if in_use {
            blocked(forget, rust_i18n::t!("settings.ssh_hosts.in_use").into_owned())
        } else {
            forget.on_press(cx, move |this, window, cx| this.confirm_forget(id.clone(), window, cx))
        };
        let lines = div()
            .child(heading("name", 3, title).text_size(FontSize::Medium).font_weight(gpui::FontWeight::MEDIUM))
            .children(destination.map(|destination| dim_line("destination", destination, theme)))
            .child(dim_line("status", status_line(&status, "settings.ssh_hosts.mismatch"), theme))
            .children(notice.map(|(notice, warn)| {
                dim_line("notice", notice, theme).when(warn, |line| line.text_color(theme.destructive))
            }));
        let buttons = [install, prune, remote_desktop, connect, disconnect, Some(forget)];
        host_row(format!("ssh-host:{name}"), None, lines, buttons, theme)
    }
}
