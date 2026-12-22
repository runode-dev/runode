//! 远程主机页里「配对的电脑」一节：配对过的每台电脑一行（`paired::machines`），写着连接状态，可以改显示名、
//! 连接、断开、看远程桌面、解除配对。还有工作区、终端用着的电脑不能解除。

use crate::ui::theme::Theme;
use gpui::{
    AppContext as _, Context, Div, Entity, Focusable as _, PromptButton, PromptLevel, Role, Subscription, Window, div,
    prelude::*, px, svg,
};
use runode_remote::client::PairedMachine;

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
        hosts::{self, HostId, Status},
        paired,
    },
    remote_hosts,
    ui::{
        button::{Button, ButtonVariant},
        font_size::FontSize,
        icons::MONITOR_ICON,
        input::{Input, InputEvent, InputState},
    },
};

/// 正在改显示名的那台电脑：它的标识和输入框。
pub(super) struct Renaming {
    id: String,
    field: Entity<InputState>,
    _events: Subscription,
}

impl SettingsView {
    pub(super) fn render_paired_machines(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let add = Button::new("paired-machines-add", rust_i18n::t!("paired.settings_add").into_owned())
            .variant(ButtonVariant::Secondary)
            .on_press(cx, |_, _, cx| crate::window::add_remote_host(true, cx));
        let in_use = (self.hosts_in_use)(cx);
        let rows = paired::machines()
            .iter()
            .map(|machine| {
                let used = in_use.contains(&HostId::Paired(machine.id.clone()));
                self.render_paired_machine(machine, used, theme, cx).into_any_element()
            })
            .collect();
        let empty = rust_i18n::t!("paired.settings_empty").into_owned();
        host_list(rows, "paired-machines-empty", empty, add, theme)
    }

    fn render_paired_machine(
        &self,
        machine: &PairedMachine,
        in_use: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let id = HostId::Paired(machine.id.clone());
        let title = remote_hosts::display_name(&id, cx);
        // 起了显示名的电脑，名字下面另写那台电脑报的主机名。
        let host_name = remote_hosts::has_display_name(&id, cx).then(|| machine.host_name.clone());
        let status = hosts::status_of(&id);
        // 连上的那台装的是另一个版本时说明文件和 Git 用不了。
        let text = status_line(&status, "paired.build_mismatch");
        let renaming = self.renaming_machine.as_ref().filter(|renaming| renaming.id == machine.id);
        let rename = renaming.is_none().then(|| {
            let machine = machine.id.clone();
            row_button(&title, "paired.rename", "rename")
                .on_press(cx, move |this, window, cx| this.start_machine_rename(machine.clone(), window, cx))
        });
        let ConnectionButtons { remote_desktop, connect, disconnect } = connection_buttons(&id, &status, &title, cx);
        let forget = row_button(&title, "paired.forget", "forget");
        let forget = if in_use {
            blocked(forget, rust_i18n::t!("paired.in_use").into_owned())
        } else {
            forget.on_press(cx, move |_, window, cx| confirm_forget(id.clone(), window, cx))
        };
        let name = match renaming {
            Some(renaming) => Input::new(&renaming.field).w(px(240.)).into_any_element(),
            None => heading("name", 3, title)
                .text_size(FontSize::Medium)
                .font_weight(gpui::FontWeight::MEDIUM)
                .into_any_element(),
        };
        let icon = svg().flex_none().path(MONITOR_ICON).size(px(16.)).text_color(theme.foreground.opacity(0.6));
        let lines =
            div().child(name).children(host_name.map(|host_name| dim_line("host-name", host_name, theme))).child(
                div()
                    .id("status")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .text_size(FontSize::Body)
                    .text_color(if matches!(status, Status::Stopped { .. }) {
                        theme.destructive
                    } else {
                        theme.foreground.opacity(0.55)
                    })
                    .child(text),
            );
        let buttons = [remote_desktop, rename, connect, disconnect, Some(forget)];
        host_row(format!("paired-machine:{}", machine.id), Some(icon), lines, buttons, theme)
    }

    /// 把电脑 `id` 的名字换成输入框，现在的显示名全选；回车改名，Esc 不改。
    fn start_machine_rename(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let host = HostId::Paired(id.clone());
        let text = remote_hosts::display_name(&host, cx);
        let select = text.len();
        let field = cx.new(|cx| {
            InputState::editing(text, select, cx).with_label(rust_i18n::t!("workspace.edit_host_name").into_owned())
        });
        let events = cx.subscribe_in(&field, window, move |this, field, event: &InputEvent, window, cx| match event {
            InputEvent::Next => {
                let name = field.read(cx).query().to_owned();
                remote_hosts::set_display_name(&host, &name, cx);
                this.finish_machine_rename(window, cx);
            }
            InputEvent::Dismiss => this.finish_machine_rename(window, cx),
            InputEvent::Changed(_) | InputEvent::Previous => {}
        });
        window.focus(&field.focus_handle(cx), cx);
        self.renaming_machine = Some(Renaming { id, field, _events: events });
        cx.notify();
    }

    fn finish_machine_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming_machine.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }
}

/// 解除配对前问一句：解除后两边都忘掉对方，要到那台电脑上重新复制配对链接才能再配。
fn confirm_forget(host: HostId, window: &mut Window, cx: &mut Context<SettingsView>) {
    let name = remote_hosts::display_name(&host, cx);
    let title = rust_i18n::t!("paired.forget_confirm_title", host = name);
    let detail = rust_i18n::t!("paired.forget_confirm_detail", host = name);
    let answers =
        [PromptButton::new(rust_i18n::t!("paired.forget")), PromptButton::cancel(rust_i18n::t!("machine.cancel"))];
    let answer = crate::prompt::show(window, PromptLevel::Warning, &title, Some(&detail), &answers, cx);
    cx.spawn(async move |_, cx| {
        if answer.await == Ok(0) {
            cx.update(|cx| remote_hosts::forget(&host, cx));
        }
    })
    .detach();
}
