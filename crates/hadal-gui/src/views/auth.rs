use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Styled, div, prelude::FluentBuilder as _, px,
};
use hadal_core::TunnelState;

use crate::store::HadalStore;
use crate::theme::{FONT_MONO, HadalTheme};
use crate::views::{hadal_mark, icon_btn, pill_btn};
use crate::windows::WindowController;

/// Material 3 Expressive Quick Pair authentication screen (single-step browser login code).
pub fn render_auth_view(store: &Entity<HadalStore>, theme: &HadalTheme, cx: &App) -> AnyElement {
    let state = store.read(cx);
    let pair_code = state.pair_code.clone();
    let busy = state.pair_busy;
    let copied = state.pair_copied_at.is_some();
    let error = state.pair_error.clone();
    let ks_locked =
        state.daemon.reachable && state.daemon.status.state == TunnelState::KillswitchLocked;
    let unlock_busy = state.tunnel_busy;

    let st_new = store.clone();
    let st_web = store.clone();
    let st_copy = store.clone();
    let st_unlock = store.clone();

    let header = div()
        .w_full()
        .h(px(58.0))
        .pl(px(16.0))
        .pr(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.start_window_move();
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(hadal_mark(26.0, theme.accent))
                .child(
                    div()
                        .font_family(theme.font())
                        .text_size(px(19.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.ink)
                        .child("Hadal"),
                ),
        )
        .child(icon_btn(
            theme,
            "auth-min-btn",
            "minus",
            34.0,
            16.0,
            theme.muted,
            Some(theme.panel),
            theme.soft,
            |_, window, cx| {
                if cx.has_global::<WindowController>() {
                    WindowController::close_current(window, cx);
                }
            },
        ));

    let code_box = div()
        .w_full()
        .p(px(16.0))
        .rounded(theme.radius(18.0))
        .bg(theme.surface)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted)
                        .child("LOGIN CODE"),
                )
                .child(pill_btn(
                    theme,
                    "auth-refresh-code",
                    if busy { "Wait…" } else { "New" },
                    Some("sync"),
                    28.0,
                    theme.soft,
                    theme.ink,
                    None,
                    theme.select,
                    busy,
                    move |_, _, cx| {
                        st_new.update(cx, HadalStore::start_pair_flow);
                    },
                )),
        )
        .child(
            div()
                .w_full()
                .py(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .font_family(FONT_MONO)
                .text_size(px(32.0))
                .font_weight(FontWeight::BOLD)
                .text_color(theme.ink)
                .child(pair_code.clone().unwrap_or_else(|| "------".to_string())),
        )
        .child(
            div()
                .w_full()
                .text_center()
                .text_size(px(13.0))
                .text_color(theme.muted)
                .child("Open My Account → Enter login code"),
        );

    let card = div()
        .w_full()
        .p(px(16.0))
        .rounded(theme.radius(22.0))
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line.opacity(0.65))
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .font_family(theme.font())
                        .text_size(px(18.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.ink)
                        .child("Sign in to Surfshark"),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(theme.muted)
                        .child("Pair this Linux device from your browser with a one-time code."),
                ),
        )
        .child(code_box)
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(div().flex_1().child(pill_btn(
                    theme,
                    "auth-open-web",
                    "Open Web",
                    Some("external-link"),
                    40.0,
                    theme.soft,
                    theme.ink,
                    None,
                    theme.select,
                    false,
                    move |_, _, cx| {
                        st_web.read(cx).open_external("https://my.surfshark.com");
                    },
                )))
                .child(div().flex_1().child(pill_btn(
                    theme,
                    "auth-copy-code",
                    if copied { "Copied!" } else { "Copy Code" },
                    Some(if copied { "check" } else { "copy" }),
                    40.0,
                    theme.accent,
                    theme.on_accent,
                    None,
                    theme.accent_hover,
                    pair_code.is_none(),
                    move |_, _, cx| {
                        st_copy.update(cx, HadalStore::copy_pair_code);
                    },
                ))),
        );

    div()
        .flex_1()
        .w_full()
        .flex()
        .flex_col()
        .child(header)
        .child(
            div()
                .flex_1()
                .px(px(16.0))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(12.0))
                .when_some(error, |el, msg| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(13.0))
                            .py(px(10.0))
                            .rounded(theme.radius(14.0))
                            .bg(theme.danger_bg)
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.danger)
                            .child(msg),
                    )
                })
                .child(card)
                .when(ks_locked, |el| {
                    el.child(
                        div()
                            .w_full()
                            .p(px(13.0))
                            .rounded(theme.radius(16.0))
                            .bg(theme.danger_bg)
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.danger)
                                            .child("Killswitch locked"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(theme.ink.opacity(0.85))
                                            .child("Web sign-in is blocked on this device until unlocked."),
                                    ),
                            )
                            .child(pill_btn(
                                theme,
                                "auth-unlock-ks",
                                if unlock_busy {
                                    "Unlocking…"
                                } else {
                                    "Unlock Killswitch"
                                },
                                Some("unlock"),
                                36.0,
                                theme.danger,
                                theme.on_danger,
                                None,
                                theme.danger_hover,
                                unlock_busy,
                                move |_, _, cx| {
                                    st_unlock.update(cx, |s, cx| s.disconnect(false, cx));
                                },
                            )),
                    )
                }),
        )
        .child(
            div()
                .w_full()
                .py(px(12.0))
                .text_center()
                .text_size(px(12.0))
                .text_color(theme.muted)
                .child("Unofficial client · Not affiliated with Surfshark B.V."),
        )
        .into_any_element()
}
