use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::store::HadalStore;
use crate::theme::{FONT_MONO, HadalTheme};
use crate::views::motion::SmoothScroll;
use crate::views::{hadal_mark, pill_btn, settings_section, settings_segment};

const GPL_V3_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";

pub fn render_about_view(store: &Entity<HadalStore>, theme: &HadalTheme, cx: &App) -> AnyElement {
    let st_gpl = store.clone();

    let app_card = settings_segment(theme).child(
        div()
            .w_full()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(9.0))
                            .child(hadal_mark(28.0, theme.accent))
                            .child(
                                div()
                                    .font_family(theme.font())
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.ink)
                                    .child(format!("Hadal VPN v{}", env!("CARGO_PKG_VERSION"))),
                            ),
                    )
                    .child(
                        div()
                            .px(px(7.5))
                            .py(px(2.5))
                            .rounded(theme.radius(7.0))
                            .bg(theme.select)
                            .font_family(FONT_MONO)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.accent)
                            .child("GPL-3.0-or-later"),
                    ),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(18.5))
                    .text_color(theme.muted)
                    .child("Copyright © 2026 soulis-1256. Provided with ABSOLUTELY NO WARRANTY; you may copy, modify, and redistribute this software under the GNU GPL v3 or later."),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(18.5))
                    .text_color(theme.muted)
                    .child("Independent open-source Linux client for Surfshark accounts; not affiliated with, endorsed by, or sponsored by Surfshark B.V."),
            )
            .child(
                div().pt(px(4.0)).child(pill_btn(
                    theme,
                    "about-open-gpl",
                    "View GNU GPL-3.0 License",
                    Some("external-link"),
                    36.0,
                    theme.soft,
                    theme.ink,
                    None,
                    theme.select,
                    false,
                    move |_, _, cx| {
                        st_gpl.read(cx).open_external(GPL_V3_URL);
                    },
                )),
            ),
    );

    let notices_card = settings_segment(theme).child(
        div()
            .w_full()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(notice_item(
                "UI Framework",
                "GPUI, gpui-component, and gpui-tray (Apache-2.0 / MIT).",
                theme,
            ))
            .child(notice_item(
                "Fonts & Icons",
                "Barlow Condensed, Plus Jakarta Sans and JetBrains Mono (SIL OFL-1.1). Lucide icons (ISC) and country-flag-icons (MIT).",
                theme,
            )),
    );

    let content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .pb(px(16.0))
        .child(settings_section("Application", app_card, theme))
        .child(settings_section("Third-Party Notices", notices_card, theme));

    div()
        .id("about-view-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(14.0))
        .pt(px(12.0))
        .child(content)
        .map(|pane| SmoothScroll::retained(pane, &store.read(cx).scrolls.about, theme))
        .into_any_element()
}

fn notice_item(title: &'static str, body: &'static str, theme: &HadalTheme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.ink)
                .child(title),
        )
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(17.5))
                .text_color(theme.muted)
                .child(body),
        )
}
