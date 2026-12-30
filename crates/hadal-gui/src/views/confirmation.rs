use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, div,
    prelude::FluentBuilder as _, px,
};
use hadal_core::{SplitMode, TunnelState};

use super::{HadalAppView, pill_btn, split_tunnel::mode_label};
use crate::store::{Confirmation, HadalStore};
use crate::theme::HadalTheme;

fn routing_summary(mode: SplitMode, count: usize) -> &'static str {
    match (mode, count) {
        (SplitMode::Off, _) => {
            "While connected, all apps will use the VPN. Both app lists will be saved."
        }
        (SplitMode::Bypass, 0) => {
            "The bypass list is empty. While connected, all apps will use the VPN until you add an exception."
        }
        (SplitMode::Bypass, _) => {
            "Apps on the bypass list will use your direct connection. Other apps will use the VPN while connected."
        }
        (SplitMode::OnlyVpn, 0) => {
            "The VPN list is empty. All apps will use your direct connection until you add an app to the list."
        }
        (SplitMode::OnlyVpn, _) => {
            "Only apps on the VPN list will use the tunnel. All other apps will use your direct connection."
        }
    }
}

pub(super) fn dialog(
    change: Confirmation,
    state: &HadalStore,
    theme: &HadalTheme,
    cx: &Context<HadalAppView>,
) -> impl IntoElement + use<> {
    let slip = theme.is_slipstream();
    let (title, summary, note, action) = match change {
        Confirmation::Split(target) => {
            let count = state.settings.split_tunnel.apps_for_mode(target).len();
            let (title, action) = match target {
                SplitMode::Off => ("Turn off split tunneling?".to_owned(), "Turn off"),
                mode => (format!("Switch to {}?", mode_label(mode)), "Switch mode"),
            };
            let note = if !state.daemon.status.game_only_cidrs.is_empty() {
                "Game-only routing remains active for this connection."
            } else {
                "Running apps may briefly lose their connection."
            };
            (title, routing_summary(target, count), note, action)
        }
        Confirmation::Killswitch { enable, tunnel } => {
            let (summary, note) = match (enable, tunnel) {
                (true, TunnelState::Protected) => (
                    "DNS will be locked. If the VPN disconnects, Hadal will block non-VPN traffic until you reconnect or turn the lock off.",
                    "Your VPN will stay connected.",
                ),
                (false, TunnelState::Protected) => (
                    "DNS will no longer be locked. If the VPN disconnects, apps can use your direct internet connection.",
                    "Your VPN will stay connected.",
                ),
                (true, _) => (
                    "Hadal will immediately block non-VPN traffic and lock DNS.",
                    "You can still connect to the VPN while the lock is on.",
                ),
                (false, _) => (
                    "Apps will immediately be able to use your direct internet connection. DNS will no longer be locked.",
                    "Your VPN will stay disconnected.",
                ),
            };
            let action = if enable { "Turn on" } else { "Turn off" };
            (
                format!("{action} Killswitch + DNS Lock?"),
                summary,
                note,
                action,
            )
        }
        Confirmation::DisconnectForDirect => (
            "Disconnect & turn off Killswitch?".to_owned(),
            "Killswitch + DNS Lock is currently on. Disconnecting without turning it off would block your direct internet connection.",
            "Disconnecting will turn off Killswitch so your game and apps can use your direct connection.",
            "Disconnect",
        ),
    };
    let cancel = cx.listener(|view, _: &gpui::ClickEvent, _, cx| {
        view.store.update(cx, HadalStore::cancel_confirmation);
    });
    let confirm = cx.listener(move |view, _: &gpui::ClickEvent, _, cx| {
        view.store.update(cx, |s, cx| s.confirm(change, cx));
    });
    let actions = div()
        .flex()
        .gap(px(8.))
        .child(
            div()
                .debug_selector(|| "change-cancel".into())
                .flex_1()
                .child(pill_btn(
                    theme,
                    "cancel-change",
                    "Cancel",
                    None,
                    40.,
                    theme.soft,
                    theme.ink,
                    None,
                    theme.select,
                    false,
                    cancel,
                )),
        )
        .child(
            div()
                .debug_selector(|| "change-confirm".into())
                .flex_1()
                .child(pill_btn(
                    theme,
                    "confirm-change",
                    action,
                    None,
                    40.,
                    theme.accent,
                    theme.on_accent,
                    None,
                    theme.accent_hover,
                    false,
                    confirm,
                )),
        );
    let dialog = div()
        .id("change-confirmation")
        .debug_selector(|| "change-confirmation".into())
        .relative()
        .w(px(340.))
        .flex()
        .flex_col()
        .p(px(20.))
        .gap(px(12.))
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .rounded(theme.radius(24.))
        .when(!slip, |el| el.shadow_lg())
        .when(slip, |el| el.border_t_2().border_color(theme.accent))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            if slip {
                super::slipstream::display(24.)
            } else {
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(19.))
                    .line_height(px(25.))
            }
            .child(title),
        )
        .child(
            div()
                .text_size(px(if slip { 17. } else { 14. }))
                .line_height(px(21.))
                .child(summary),
        )
        .child(
            div()
                .text_size(px(if slip { 15. } else { 13. }))
                .line_height(px(18.))
                .text_color(theme.muted)
                .child(note),
        )
        .child(actions);

    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .when(slip, |el| {
            el.child(super::slipstream::window_backdrop(theme.scrim))
        })
        .when(!slip, |el| el.bg(theme.scrim).rounded(px(21.)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, _, _, cx| {
                cx.stop_propagation();
                view.store.update(cx, HadalStore::cancel_confirmation);
            }),
        )
        .child(dialog)
}
