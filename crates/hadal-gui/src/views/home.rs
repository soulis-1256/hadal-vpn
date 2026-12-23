use std::collections::HashMap;

use gpui::{
    AnimationExt, AnyElement, App, Entity, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Rgba, SharedString, SpringAnimation, SpringConfig,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use hadal_core::{Cluster, TunnelState};

use crate::store::{CountryGroup, HadalStore, NodeFilter, is_static_cluster};
use crate::theme::{FONT_DISPLAY, FONT_MONO, HadalTheme};
use crate::views::motion::{ExpressiveCard, SmoothScroll, entrance};
use crate::views::{
    PopoverInputs, flag_badge, hadal_icon, icon_btn, icon_btn_spinning, m3_text_field,
    menu_chevron, pill_btn,
};

fn mix_hsla(base: Hsla, top: Hsla, weight: f32) -> Hsla {
    Rgba::from(base).blend(Rgba::from(top).alpha(weight)).into()
}

/// The two skins share the target, live status and actions. Only placement and
/// surface styling differ. A locked tunnel can connect without first unlocking.
pub(super) fn connection_controls(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    cx: &App,
) -> impl IntoElement + use<> {
    let state = store.read(cx);
    let status = &state.daemon.status;
    let slip = theme.is_slipstream();
    let offline = !state.daemon.reachable;
    div()
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .when(!slip, |el| el.px(px(12.)).pt(px(10.)).pb(px(12.)))
        .gap(px(if slip { 9. } else { 3. }))
        .when_some(status.last_error.clone().filter(|_| !offline), |el, err| {
            el.child(
                div()
                    .id("daemon-error")
                    .text_color(theme.danger)
                    .bg(theme.danger_bg)
                    .pl(px(10.))
                    .pr(px(14.))
                    .py(px(5.))
                    .rounded(theme.radius(10.))
                    .text_size(px(13.))
                    .max_h(px(48.))
                    .overflow_y_scroll()
                    .child(err)
                    .map(|pane| SmoothScroll::compact(pane, theme)),
            )
        })
        .child(connection_details(store, theme, cx))
        .child(action_row(store, theme, cx))
}

fn connection_details(store: &Entity<HadalStore>, theme: &HadalTheme, cx: &App) -> gpui::Div {
    let state = store.read(cx);
    let status = &state.daemon.status;
    let slip = theme.is_slipstream();
    let protected = status.state == TunnelState::Protected;
    let locked = status.state == TunnelState::KillswitchLocked;
    let connecting =
        status.state == TunnelState::Connecting || state.connecting_cluster_id.is_some();
    let offline = !state.daemon.reachable;
    let selected = state
        .connecting_cluster_id
        .as_ref()
        .and_then(|id| state.clusters.iter().find(|c| &c.id == id))
        .or_else(|| state.selected_cluster());
    let live = (protected || connecting) && state.connecting_cluster_id.is_none();
    let city = status
        .location
        .as_deref()
        .filter(|_| live)
        .or_else(|| selected?.location.as_deref());
    let country = status
        .country
        .as_deref()
        .filter(|_| live)
        .or_else(|| selected?.country.as_deref());
    let title = match (city, country) {
        (Some(l), Some(c)) if !l.eq_ignore_ascii_case(c) => format!("{l}, {c}"),
        (Some(l), _) => l.to_owned(),
        (_, Some(c)) => c.to_owned(),
        _ => selected.map_or_else(|| "Select a location".into(), |c| c.id.clone()),
    };
    let mut parts = Vec::new();
    if let Some(host) = status
        .domain
        .as_deref()
        .filter(|_| live)
        .or_else(|| selected?.connection_name.as_deref())
    {
        parts.push(short_host(host).to_owned());
    }
    if let Some(load) = selected.and_then(|c| c.load) {
        parts.push(format!("{load}% load"));
    }
    if let Some(mtu) = status.mtu.filter(|_| protected && live) {
        parts.push(format!("MTU {mtu}"));
    }
    let meta = if offline {
        "Daemon offline".into()
    } else if locked {
        "Non-VPN traffic blocked".into()
    } else if parts.is_empty() {
        "Choose a server to connect".into()
    } else {
        parts.join(" · ")
    };
    let retry = store.clone();
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(if slip { 8. } else { 10. }))
        .when(!slip, |el| {
            el.px(px(14.))
                .py(px(11.))
                .rounded_t(px(23.))
                .rounded_b(px(6.))
                .bg(mix_hsla(theme.soft, theme.accent, 0.035))
        })
        .child(flag_badge(
            selected.and_then(|c| c.country_code.as_deref()),
            32.,
            22.,
            theme,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(if slip { 4. } else { 3. }))
                .child(
                    if slip {
                        super::slipstream::display(22.)
                    } else {
                        div()
                            .font_family(FONT_DISPLAY)
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(16.))
                            .line_height(px(20.))
                    }
                    .truncate()
                    .child(title),
                )
                .child(
                    div()
                        .when(!slip, |el| el.font_family(FONT_MONO))
                        .text_size(px(if slip { 14. } else { 12. }))
                        .line_height(px(16.))
                        .text_color(if locked || offline {
                            theme.danger
                        } else {
                            theme.muted
                        })
                        .truncate()
                        .child(meta),
                ),
        )
        .when(offline, |el| {
            el.child(pill_btn(
                theme,
                "home-retry-daemon",
                "Retry",
                None,
                28.,
                theme.surface,
                theme.ink,
                Some(theme.line),
                theme.soft,
                false,
                move |_, _, cx| {
                    retry.update(cx, |s, _| s.refresh_daemon());
                },
            ))
        })
}

fn action_row(store: &Entity<HadalStore>, theme: &HadalTheme, cx: &App) -> gpui::Div {
    let state = store.read(cx);
    let status = &state.daemon.status;
    let slip = theme.is_slipstream();
    let protected = status.state == TunnelState::Protected;
    let connecting =
        status.state == TunnelState::Connecting || state.connecting_cluster_id.is_some();
    let enabled = state.effective_killswitch_checked();
    let disabled = state.home_actions_disabled();
    let label = if connecting {
        "Connecting…"
    } else if state.tunnel_busy {
        "Disconnecting…"
    } else if protected {
        "Disconnect"
    } else {
        "Connect"
    };
    let (main_bg, main_fg, main_hover) = if protected && !slip {
        (
            mix_hsla(theme.soft, theme.accent, 0.17),
            mix_hsla(theme.ink, theme.accent, 0.42),
            mix_hsla(theme.soft, theme.accent, 0.26),
        )
    } else {
        (theme.accent, theme.on_accent, theme.accent_hover)
    };
    let (lock_bg, lock_fg) = if enabled {
        (theme.select, if slip { theme.accent } else { theme.ink })
    } else {
        (theme.panel, theme.muted)
    };
    let action = |id: &'static str, bg, fg, hover| {
        div()
            .id(id)
            .debug_selector(|| id.to_owned())
            .relative()
            .h(px(if slip { 42. } else { 44. }))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .text_color(fg)
            .font_weight(FontWeight::BOLD)
            .when(!slip, |el| {
                el.bg(bg)
                    .rounded(px(6.))
                    .when(!disabled, |el| el.hover(move |s| s.bg(hover)))
            })
            .when(slip, |el| {
                el.group("home-action")
                    .child(super::slipstream::angled(bg, None, 0.12))
                    .when(!disabled, |el| {
                        el.child(
                            div()
                                .absolute()
                                .inset_0()
                                .opacity(0.)
                                .group_hover("home-action", |s| s.opacity(1.))
                                .child(super::slipstream::angled(hover, None, 0.12)),
                        )
                    })
            })
            .when(disabled, |el| el.opacity(0.65))
            .when(!disabled, |el| el.cursor_pointer())
    };
    let st = store.clone();
    let main = action("home-primary-cta", main_bg, main_fg, main_hover)
        .flex_1()
        .aria_label(label)
        .when(!slip, |el| {
            el.rounded_bl(px(23.)).child(hadal_icon(
                if protected { "power-off" } else { "power" },
                17.,
                main_fg,
            ))
        })
        .child(
            if slip {
                super::slipstream::display(21.)
            } else {
                div().text_size(px(14.))
            }
            .child(label),
        )
        .when(!disabled, |el| {
            el.on_click(move |_, _, cx| {
                st.update(cx, |s, cx| {
                    if protected {
                        s.disconnect(s.effective_killswitch_checked(), cx);
                    } else {
                        s.quick_connect(cx);
                    }
                });
            })
        });
    let st = store.clone();
    let hint = if enabled {
        "Killswitch + DNS Lock is on. Disconnecting keeps non-VPN traffic blocked."
    } else {
        "Killswitch + DNS Lock is off. Enable to block non-VPN traffic and lock DNS."
    };
    let lock = action(
        "home-killswitch",
        lock_bg,
        lock_fg,
        mix_hsla(lock_bg, lock_fg, 0.12),
    )
    .w(gpui::relative(0.30))
    .flex_none()
    .aria_label("Killswitch + DNS Lock")
    .aria_selected(enabled)
    .tooltip(super::tooltip::hint(theme, hint))
    .when(!slip, |el| el.rounded_br(px(23.)))
    .child(hadal_icon(
        if enabled { "lock" } else { "unlock" },
        14.,
        lock_fg,
    ))
    .child(
        div()
            .text_size(px(if slip { 16. } else { 13. }))
            .child("Killswitch"),
    )
    .when(!disabled, |el| {
        el.on_click(move |_, _, cx| {
            st.update(cx, HadalStore::request_killswitch_change);
        })
    });
    div().w_full().flex().gap(px(3.)).child(main).child(lock)
}

pub(super) fn short_host(host: &str) -> &str {
    host.strip_suffix(".prod.surfshark.com").unwrap_or(host)
}

pub fn render_home_view(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    inputs: &PopoverInputs,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let state = store.read(cx);
    let status = &state.daemon.status;
    let tunnel_busy = state.home_actions_disabled();
    let selected = state.selected_cluster();
    let total_clusters = state.clusters.len();
    let filter = state.location_filter;
    let groups = state.grouped_countries();
    let active_cluster_id = status
        .cluster_id
        .clone()
        .filter(|_| status.state == TunnelState::Protected);
    let selected_cluster_id = selected.as_ref().map(|c| c.id.clone());
    let connecting_cluster_id = state.connecting_cluster_id.clone();

    // Optional ping lookup from latest Gaming Boost report
    let mut ping_lookup: HashMap<String, i64> = HashMap::new();
    if let Some(ref rep) = state.gaming_report {
        for c in &rep.candidates {
            let ms = c.verified_tunnel_ms.unwrap_or(c.estimated_total_ms).round() as i64;
            ping_lookup.entry(c.cluster_id.clone()).or_insert(ms);
        }
    }

    let search_row = search(store, theme, inputs, window, cx);

    // 2. Spring-morphed M3E filter chips (LightNote `note_tabs` pattern)
    let filter_chips = render_filter_chips(store, filter, total_clusters, theme);

    // 3. Scrollable Country & City list with LightNote tab-change slide/fade animation
    let mut list_body = div().w_full().flex().flex_col().gap(px(7.0)).pb(px(10.0));

    if groups.is_empty() {
        list_body = list_body.child(
            div()
                .w_full()
                .p(px(20.0))
                .rounded(px(18.0))
                .bg(theme.panel)
                .text_center()
                .text_size(px(14.0))
                .text_color(theme.muted)
                .child(if total_clusters == 0 {
                    "Loading locations…"
                } else {
                    "No matching locations"
                }),
        );
    } else {
        for group in groups {
            let is_open = state.country_is_open(&group.country);
            list_body = list_body.child(render_country_group(
                store,
                group,
                is_open,
                active_cluster_id.as_deref(),
                selected_cluster_id.as_deref(),
                connecting_cluster_id.as_deref(),
                tunnel_busy,
                &ping_lookup,
                theme,
            ));
        }
    }

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .px(px(14.0))
                .pt(px(12.0))
                .pb(px(9.0))
                .flex()
                .flex_col()
                .gap(px(9.0))
                .flex_none()
                .child(search_row)
                .child(filter_chips),
        )
        .child(
            div()
                .id("home-countries-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(14.0))
                .child(list_body.with_animation(
                    ("loc-filter-list", filter as usize),
                    entrance(190),
                    |el, t| el.relative().top(px(6.0 * (1.0 - t))).opacity(t),
                ))
                .map(|pane| SmoothScroll::retained(pane, &store.read(cx).scrolls.home, theme)),
        )
        .child(connection_controls(store, theme, cx))
        .into_any_element()
}

pub(super) fn search(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    inputs: &PopoverInputs,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let state = store.read(cx);
    let syncing = state.servers_syncing;
    let has_query = !state.location_query.trim().is_empty();
    let st_refresh = store.clone();
    let st_clear = store.clone();

    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .relative()
                .child(m3_text_field(
                    &inputs.location_search,
                    Some("search"),
                    36.0,
                    theme,
                    window,
                    cx,
                ))
                .when(has_query, |wrap| {
                    wrap.child(div().absolute().right(px(6.0)).top(px(6.0)).child(icon_btn(
                        theme,
                        "loc-clear-search",
                        "close",
                        24.0,
                        13.0,
                        theme.muted,
                        None,
                        theme.soft,
                        move |_, _, cx| {
                            st_clear.update(cx, |s, cx| {
                                s.set_location_query(String::new(), cx);
                            });
                        },
                    )))
                }),
        )
        .child(icon_btn_spinning(
            theme,
            "home-refresh-servers",
            "sync",
            36.0,
            15.0,
            if syncing { theme.accent } else { theme.ink },
            Some(theme.panel),
            theme.soft,
            syncing,
            move |_, _, cx| {
                st_refresh.update(cx, HadalStore::refresh_servers);
            },
        ))
}

fn render_filter_chips(
    store: &Entity<HadalStore>,
    active: NodeFilter,
    total_count: usize,
    theme: &HadalTheme,
) -> impl IntoElement {
    let (rest, hover, accent, muted, on_accent) = (
        theme.panel,
        theme.soft,
        theme.accent,
        theme.muted,
        theme.on_accent,
    );
    let mut row = div().w_full().flex().flex_row().items_center().gap(px(6.0));
    let tabs = [
        (NodeFilter::All, format!("All ({total_count})")),
        (NodeFilter::LowLoad, "Low Load".to_string()),
        (NodeFilter::StaticIp, "Static IP".to_string()),
    ];
    for (idx, (target, label)) in tabs.into_iter().enumerate() {
        let st = store.clone();
        let selected = target == active;
        row = row.child(
            div()
                .id(("loc-filter-chip", idx))
                .h(px(34.0))
                .px(px(12.0))
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .when(!selected, |chip| chip.hover(move |s| s.bg(hover)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| s.set_location_filter(target, cx));
                })
                .with_spring(
                    ("loc-chip-shape", idx),
                    SpringAnimation::new(SpringConfig::new(1024.0, 64.0, 1.0)).to(selected),
                    move |chip, phase| {
                        let fg = phase.interpolate(muted, on_accent);
                        chip.rounded(px(16.0 - 6.0 * phase.0))
                            .bg(phase.interpolate(rest, accent))
                            .text_color(fg)
                            .child(
                                div()
                                    .w(px(17.0 * phase.0))
                                    .overflow_hidden()
                                    .opacity(phase.0)
                                    .child(hadal_icon("check", 13.5, fg)),
                            )
                            .child(label.clone())
                    },
                ),
        );
    }
    row
}

fn country_summary(group: &CountryGroup) -> String {
    let count = group.items.len();
    if group.best_load < 999 {
        format!(
            "{count} {} · {}%",
            if count == 1 { "city" } else { "cities" },
            group.best_load
        )
    } else {
        format!("{count} {}", if count == 1 { "city" } else { "cities" })
    }
}

pub(super) fn country_toggle(
    row: gpui::Stateful<gpui::Div>,
    store: &Entity<HadalStore>,
    country: &str,
    open: bool,
) -> gpui::Stateful<gpui::Div> {
    let store = store.clone();
    let country = country.to_owned();
    row.debug_selector(|| format!("country-{country}"))
        .aria_expanded(open)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, _, cx| {
            store.update(cx, |s, cx| s.toggle_country_expanded(&country, cx));
        })
}

#[allow(clippy::too_many_arguments)]
fn render_country_group(
    store: &Entity<HadalStore>,
    group: CountryGroup,
    is_open: bool,
    active_cluster_id: Option<&str>,
    selected_cluster_id: Option<&str>,
    connecting_cluster_id: Option<&str>,
    tunnel_busy: bool,
    ping_lookup: &HashMap<String, i64>,
    theme: &HadalTheme,
) -> AnyElement {
    let meta = country_summary(&group);
    let has_active = group
        .items
        .iter()
        .any(|c| active_cluster_id == Some(c.id.as_str()));

    let hover_bg = theme.soft;
    let border_col = if has_active {
        theme.ok.opacity(0.45)
    } else {
        theme.line.opacity(0.6)
    };

    let head_inner = |el: gpui::Stateful<gpui::Div>| {
        country_toggle(el, store, &group.country, is_open)
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .hover(move |s| s.bg(hover_bg))
            .child(flag_badge(Some(&group.country_code), 24.0, 16.0, theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(14.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if has_active { theme.ok } else { theme.ink })
                    .truncate()
                    .child(group.country.clone()),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted)
                    .child(meta),
            )
            .child(menu_chevron(
                SharedString::from(format!("country-chev-{}", group.country)),
                is_open,
                theme.muted,
            ))
    };

    // Closed country rows use LightNote's spring-morphed ExpressiveCard directly (zero square corners!)
    if !is_open {
        let closed = head_inner(
            div()
                .id(SharedString::from(format!(
                    "country-card-{}",
                    group.country
                )))
                .bg(theme.panel)
                .border_1()
                .border_color(border_col),
        );
        return ExpressiveCard::with_radii(closed, 16.0, 11.5, 9.5).into_any_element();
    }

    // Expanded country card: header explicitly matches the card's top corner radius (16px)
    // and cities slide/fade smoothly into view.
    let head = head_inner(
        div()
            .id(SharedString::from(format!(
                "country-head-{}",
                group.country
            )))
            .rounded_t(px(15.0)),
    );

    let mut cities = div()
        .w_full()
        .border_t_1()
        .border_color(theme.line.opacity(0.55))
        .p(px(5.0))
        .flex()
        .flex_col()
        .gap(px(3.0));

    for cluster in group.items {
        cities = cities.child(render_city_row(
            store,
            cluster,
            active_cluster_id,
            selected_cluster_id,
            connecting_cluster_id,
            tunnel_busy,
            ping_lookup,
            theme,
        ));
    }

    div()
        .w_full()
        .rounded(px(16.0))
        .bg(theme.panel)
        .border_1()
        .border_color(border_col)
        .flex()
        .flex_col()
        .child(head)
        .child(cities.with_animation(
            SharedString::from(format!("country-cities-{}", group.country)),
            entrance(190),
            |el, t| el.opacity(t).relative().top(px(-4.0 * (1.0 - t))),
        ))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_city_row(
    store: &Entity<HadalStore>,
    cluster: Cluster,
    active_cluster_id: Option<&str>,
    selected_cluster_id: Option<&str>,
    connecting_cluster_id: Option<&str>,
    tunnel_busy: bool,
    ping_lookup: &HashMap<String, i64>,
    theme: &HadalTheme,
) -> AnyElement {
    let is_active = active_cluster_id == Some(cluster.id.as_str());
    let is_selected = !is_active && selected_cluster_id == Some(cluster.id.as_str());
    let is_connecting = connecting_cluster_id == Some(cluster.id.as_str());
    let is_static = is_static_cluster(&cluster);
    let ping = ping_lookup.get(&cluster.id).copied();

    let host_label =
        short_host(cluster.connection_name.as_deref().unwrap_or(&cluster.id)).to_owned();
    let sub_line = if let Some(load) = cluster.load
        && (is_active || is_connecting || ping.is_some())
    {
        format!("{host_label} · {load}% load")
    } else {
        host_label
    };

    let (right_text, right_color) = if is_active {
        ("Connected".to_string(), theme.ok)
    } else if is_connecting {
        ("Connecting…".to_string(), theme.link)
    } else if let Some(ms) = ping {
        (format!("{ms} ms"), theme.accent)
    } else if let Some(load) = cluster.load {
        (format!("{load}%"), theme.muted)
    } else {
        ("Connect".to_string(), theme.muted)
    };

    let row_bg = if is_active {
        theme.ok.opacity(0.14)
    } else if is_selected {
        theme.select.opacity(0.65)
    } else {
        theme.surface.opacity(0.0)
    };
    let hover_bg = if is_active {
        theme.ok.opacity(0.20)
    } else {
        theme.soft
    };
    let cid = cluster.id.clone();
    let st_conn = store.clone();
    let disabled = tunnel_busy;

    let base = div()
        .id(SharedString::from(format!("city-row-{}", cluster.id)))
        .w_full()
        .px(px(10.0))
        .py(px(8.0))
        .bg(row_bg)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_active { theme.ok } else { theme.ink })
                                .truncate()
                                .child(cluster.location.unwrap_or(cluster.id)),
                        )
                        .when(is_static, |el| {
                            el.child(
                                div()
                                    .px(px(5.5))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(theme.select)
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.accent)
                                    .child("STATIC"),
                            )
                        }),
                )
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(12.0))
                        .text_color(theme.muted)
                        .truncate()
                        .child(sub_line),
                ),
        )
        .child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(right_color)
                .child(right_text),
        );

    if disabled {
        return base.rounded(px(11.0)).opacity(0.6).into_any_element();
    }

    ExpressiveCard::with_radii(
        base.cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, _, cx| {
                let id = cid.clone();
                st_conn.update(cx, |s, cx| {
                    s.connect_cluster(id, None, None, Vec::new(), false, cx);
                });
            }),
        11.0,
        8.5,
        7.0,
    )
    .into_any_element()
}
