//! 「SSH 主机」和「配对的电脑」两份列表共用的部分：列表和行的外框、行里的按钮、状态那一行的文字、忘掉主机前的
//! 确认框。

use gpui::{
    AnyElement, Context, Div, PromptButton, PromptLevel, SharedString, Stateful, Svg, Window, div, prelude::*, px,
};

use super::{SettingsView, controls::Press as _};
use crate::{
    host_client::hosts::{self, HostId, Status},
    remote_hosts,
    ui::{
        a11y::static_text,
        button::{Button, ButtonVariant},
        font_size::FontSize,
        theme::Theme,
        tooltip::tooltip,
    },
};

/// 一份列表：一台主机一行，右下角是「添加」`add`。一台都没有时写一句 `empty_text`，`add` 在它右边。
pub(super) fn host_list(
    rows: Vec<AnyElement>,
    empty_id: &'static str,
    empty_text: String,
    add: Button,
    theme: &Theme,
) -> Div {
    let list = div().flex().flex_col();
    if rows.is_empty() {
        return list.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .py(px(12.))
                .child(dim_line(empty_id, empty_text, theme))
                .child(add),
        );
    }
    list.children(rows).child(div().flex().justify_end().py(px(12.)).child(add))
}

/// 一行：`icon` 在左，中间 `lines` 是名字和下面几行小字，按钮靠右，底下一条分隔线。`id` 带着主机的标识，里面各元素的
/// id 挂在它下面，几行之间不会重。
pub(super) fn host_row(
    id: String,
    icon: Option<Svg>,
    lines: Div,
    buttons: impl IntoIterator<Item = Option<Button>>,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .py(px(12.))
        .flex()
        .items_center()
        .gap(px(16.))
        .border_b_1()
        .border_color(theme.control_border.opacity(0.6))
        .children(icon)
        .child(lines.flex_1().min_w_0().flex().flex_col().gap(px(3.)))
        .child(div().flex_none().flex().items_center().gap(px(6.)).children(buttons.into_iter().flatten()))
}

/// 名字下面的一行小字。
pub(super) fn dim_line(id: &'static str, text: String, theme: &Theme) -> Stateful<Div> {
    static_text(id, text).text_size(FontSize::Body).text_color(theme.foreground.opacity(0.55))
}

/// 行里的一个按钮：写着 `key` 的译文，报给辅助工具的名字另带上主机 `title`。
pub(super) fn row_button(title: &str, key: &str, op: &'static str) -> Button {
    let label = rust_i18n::t!(key).into_owned();
    let named = rust_i18n::t!("settings.ssh_hosts.named", action = label.as_str(), host = title);
    Button::new(op, named.into_owned()).variant(ButtonVariant::Secondary).child(label)
}

/// 连接、断开和看远程桌面的按钮，这时用不上的为空。
pub(super) struct ConnectionButtons {
    pub remote_desktop: Option<Button>,
    pub connect: Option<Button>,
    pub disconnect: Option<Button>,
}

pub(super) fn connection_buttons(
    id: &HostId,
    status: &Status,
    title: &str,
    cx: &mut Context<SettingsView>,
) -> ConnectionButtons {
    let connect = matches!(status, Status::Idle | Status::Stopped { .. } | Status::Waiting { .. }).then(|| {
        let key = if matches!(status, Status::Waiting { .. }) { "ssh.reconnect" } else { "settings.ssh_hosts.connect" };
        let id = id.clone();
        row_button(title, key, "connect").on_press(cx, move |_, _, _| hosts::retry_now(&id))
    });
    let disconnect =
        matches!(status, Status::Connecting(_) | Status::Connected(_) | Status::Waiting { .. }).then(|| {
            let id = id.clone();
            row_button(title, "settings.ssh_hosts.disconnect", "disconnect")
                .on_press(cx, move |_, _, cx| remote_hosts::disconnect(&id, cx))
        });
    let remote_desktop = (crate::screen_viewer::SUPPORTED
        && matches!(status, Status::Connected(_))
        && remote_hosts::screen_capturable(id, cx))
    .then(|| {
        let id = id.clone();
        row_button(title, "ssh.remote_desktop", "remote-desktop")
            .on_press(cx, move |_, _, cx| crate::window::show_remote_desktop(id.clone(), cx))
    });
    ConnectionButtons { remote_desktop, connect, disconnect }
}

/// 按不了的按钮，悬停时说明原因 `why`。
pub(super) fn blocked(button: Button, why: String) -> Button {
    // 悬停提示辅助工具读不到，原因另写进说明。
    button.disabled(true).aria_description(why.clone()).tooltip(tooltip(why, None))
}

impl SettingsView {
    /// 忘掉主机 `host` 前问一句。配对的电脑是解除配对：两边都忘掉对方，要到那台电脑上重新复制配对链接才能再配。
    pub(super) fn confirm_forget(&self, host: HostId, window: &mut Window, cx: &mut Context<Self>) {
        let name = remote_hosts::display_name(&host, cx);
        let (title, detail, forget) = if matches!(host, HostId::Paired(_)) {
            (
                rust_i18n::t!("paired.forget_confirm_title", host = name),
                rust_i18n::t!("paired.forget_confirm_detail", host = name),
                rust_i18n::t!("paired.forget"),
            )
        } else {
            (
                rust_i18n::t!("settings.ssh_hosts.forget_title", host = name),
                rust_i18n::t!("settings.ssh_hosts.forget_detail"),
                rust_i18n::t!("settings.ssh_hosts.forget"),
            )
        };
        let answers = [PromptButton::new(forget), PromptButton::cancel(rust_i18n::t!("machine.cancel"))];
        let answer = crate::prompt::show(window, PromptLevel::Warning, &title, Some(&detail), &answers, cx);
        // 框开着的时候设置页可能收起，别的窗口里也可能又用上了这台主机。
        let hosts_in_use = self.hosts_in_use.clone();
        cx.spawn(async move |_, cx| {
            if answer.await != Ok(0) {
                return;
            }
            cx.update(|cx| {
                if !hosts_in_use(cx).contains(&host) {
                    remote_hosts::forget(&host, cx);
                }
            });
        })
        .detach();
    }
}

/// 一台主机的连接状态；连上的那台是另一个构建时用译文 `mismatch_key`，里面带着它的构建。
pub(super) fn status_line(status: &Status, mismatch_key: &str) -> String {
    match status {
        Status::Connected(connected) if connected.mismatch => {
            rust_i18n::t!(mismatch_key, build = connected.build.as_str()).into_owned()
        }
        status => remote_hosts::status_text(status),
    }
}
