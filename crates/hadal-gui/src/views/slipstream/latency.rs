//! Compact Home header. The probe itself is shared across skins.
use super::{HadalStore, HadalTheme, resolve_header_ip};
use crate::views::{latency, tooltip};
use gpui::{
    App, Div, Entity, FontWeight, InteractiveElement, ParentElement, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder as _, px,
};

pub(super) fn header(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let ping = latency::live(store, window, cx);
    let state = store.read(cx);
    let status = &state.daemon.status;
    let ip = resolve_header_ip(status, state.user_location.as_ref());
    let mut details = ip.clone();
    if let Some(domain) = &status.domain {
        details.push_str(&format!(" · {domain}"));
    }
    if let Some(mtu) = status.mtu {
        details.push_str(&format!(" · MTU {mtu}"));
    }
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(6.))
        .text_color(theme.muted)
        .text_size(px(15.))
        .child(
            div()
                .id("connection-details")
                .truncate()
                .tooltip(tooltip::hint(theme, details))
                .child(ip),
        )
        .when_some(ping, |el, ms| {
            el.child(
                div()
                    .id("home-live-ping")
                    .debug_selector(|| "home-live-ping".into())
                    .tooltip(tooltip::hint(theme, format!("Ping to {}", latency::HOST)))
                    .flex_none()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.accent)
                    .child(format!("· {ms:.0} ms")),
            )
        })
}
