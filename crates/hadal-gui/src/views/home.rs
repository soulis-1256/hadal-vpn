use std::collections::HashMap;

use gpui::{
    AnimationExt, AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, SharedString, SpringAnimation, SpringConfig,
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

/// Material 3 Expressive Home view:
/// 1. Search bar + spinning refresh + spring-morphed filter chips immediately below the header
/// 2. Scrollable country & city accordion list with spring-morphed cards (zero square hover edges)
/// 3. Active connection card docked cleanly at the bottom (Matugen-harmonized, right beside tray cursor)
#[allow(clippy::too_many_lines)]
pub fn render_home_view(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    inputs: &PopoverInputs,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let state = store.read(cx);
    let daemon = &state.daemon;
    let status = &daemon.status;
    let is_protected = status.state == TunnelState::Protected;
    let is_connecting = status.state == TunnelState::Connecting;
    let is_locked = status.state == TunnelState::KillswitchLocked;
    let matugen = state.settings.matugen;
    let tunnel_busy = state.tunnel_busy;
    let killswitch = state.effective_killswitch_checked();
    let selected = state.selected_cluster().cloned();
    let total_clusters = state.clusters.len();
    let filter = state.location_filter;
    let has_query = !state.location_query.trim().is_empty();
    let groups = state.grouped_countries();
    let expanded = state.expanded_countries.clone();
    let active_cluster_id = status.cluster_id.clone();
    let selected_cluster_id = selected.as_ref().map(|c| c.id.clone());
    let connecting_cluster_id = state.connecting_cluster_id.clone();
    let syncing = state.servers_syncing;

    // Optional ping lookup from latest Gaming Boost report
    let mut ping_lookup: HashMap<String, i64> = HashMap::new();
    if let Some(ref rep) = state.gaming_report {
        for c in &rep.candidates {
            let ms = c.verified_tunnel_ms.unwrap_or(c.estimated_total_ms).round() as i64;
            ping_lookup.entry(c.cluster_id.clone()).or_insert(ms);
        }
    }

    let primary_title = if is_protected || is_connecting {
        let loc = status
            .location
            .as_deref()
            .or_else(|| selected.as_ref().and_then(|c| c.location.as_deref()));
        let ctry = status
            .country
            .as_deref()
            .or_else(|| selected.as_ref().and_then(|c| c.country.as_deref()));
        match (loc, ctry) {
            (Some(l), Some(c)) if !l.eq_ignore_ascii_case(c) => format!("{l}, {c}"),
            (Some(l), _) => l.to_string(),
            (None, Some(c)) => c.to_string(),
            (None, None) => "Connecting…".to_string(),
        }
    } else if let Some(ref sel) = selected {
        match (sel.location.as_deref(), sel.country.as_deref()) {
            (Some(l), Some(c)) if !l.eq_ignore_ascii_case(c) => format!("{l}, {c}"),
            (Some(l), _) => l.to_string(),
            (None, Some(c)) => c.to_string(),
            (None, None) => sel.id.clone(),
        }
    } else if daemon.reachable {
        "Select a location".to_string()
    } else {
        "Daemon offline".to_string()
    };

    let mut meta_parts: Vec<String> = Vec::new();
    let raw_dom = if is_protected || is_connecting {
        status.domain.as_deref()
    } else {
        None
    }
    .or_else(|| selected.as_ref().and_then(|c| c.connection_name.as_deref()));
    if let Some(dom) = raw_dom {
        meta_parts.push(
            dom.strip_suffix(".prod.surfshark.com")
                .unwrap_or(dom)
                .to_string(),
        );
    }
    if let Some(load) = selected.as_ref().and_then(|c| c.load) {
        meta_parts.push(format!("{load}% load"));
    }
    if is_protected
        && let Some(mtu) = status.mtu
    {
        meta_parts.push(format!("MTU {mtu}"));
    }
    let meta_line = if meta_parts.is_empty() {
        if daemon.reachable {
            "Pick any country above to connect".to_string()
        } else {
            "Run: sudo systemctl start hadald".to_string()
        }
    } else {
        meta_parts.join(" · ")
    };

    // Harmonize bottom dock surface with Dux Matugen (avoiding hardcoded teal clash on warm/red themes).
    let (dock_bg, dock_border, title_fg, meta_fg) = if is_locked {
        (
            theme.danger_bg,
            theme.danger.opacity(0.4),
            theme.ink,
            theme.muted,
        )
    } else if is_protected && !matugen {
        (
            theme.ok_bg,
            theme.ok.opacity(0.35),
            theme.ok_fg,
            theme.ok_fg.opacity(0.82),
        )
    } else if is_protected {
        (
            theme.panel,
            theme.ok.opacity(0.45),
            theme.ink,
            theme.muted,
        )
    } else {
        (theme.panel, theme.line.opacity(0.65), theme.ink, theme.muted)
    };

    let (cta_label, cta_icon, cta_bg, cta_hover, cta_fg) = if is_protected {
        (
            "Disconnect",
            "power",
            theme.danger,
            theme.danger_hover,
            theme.on_danger,
        )
    } else if is_locked {
        (
            "Unlock Killswitch",
            "unlock",
            theme.danger,
            theme.danger_hover,
            theme.on_danger,
        )
    } else if is_connecting || tunnel_busy {
        (
            "Connecting…",
            "sync",
            theme.link,
            theme.link,
            theme.on_accent,
        )
    } else {
        (
            "Connect",
            "shield",
            theme.accent,
            theme.accent_hover,
            theme.on_accent,
        )
    };

    let cta_disabled = (tunnel_busy || !daemon.reachable) && !is_locked;
    let st_cta = store.clone();
    let st_retry = store.clone();
    let st_refresh = store.clone();
    let st_clear = store.clone();

    // 1. Search + spinning refresh row
    let search_row = div()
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
                    wrap.child(
                        div()
                            .absolute()
                            .right(px(6.0))
                            .top(px(6.0))
                            .child(icon_btn(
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
                            )),
                    )
                }),
        )
        .child(icon_btn_spinning(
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
        ));

    // 2. Spring-morphed M3E filter chips (LightNote `note_tabs` pattern)
    let filter_chips = render_filter_chips(store, filter, total_clusters, theme);

    // 3. Scrollable Country & City list with LightNote tab-change slide/fade animation
    let mut list_body = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(7.0))
        .pb(px(10.0));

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
            let is_open = has_query || expanded.contains(&group.country);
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

    // 4. Bottom Dock: active country + status badge + full-width expressive Connect/Disconnect CTA
    let status_pill: Option<AnyElement> = if is_protected {
        Some(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded_full()
                .bg(if matugen {
                    theme.ok.opacity(0.16)
                } else {
                    theme.surface.opacity(0.55)
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .flex_none()
                .child(div().size(px(6.5)).rounded_full().bg(theme.ok))
                .child(
                    div()
                        .font_family(FONT_DISPLAY)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ok)
                        .child("Protected"),
                )
                .into_any_element(),
        )
    } else if is_connecting {
        Some(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded_full()
                .bg(theme.link_bg)
                .font_family(FONT_DISPLAY)
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.link)
                .child("Syncing")
                .into_any_element(),
        )
    } else if is_locked {
        Some(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded_full()
                .bg(theme.danger.opacity(0.2))
                .font_family(FONT_DISPLAY)
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.danger)
                .child("Locked")
                .into_any_element(),
        )
    } else {
        None
    };

    let bottom_dock = div()
        .w_full()
        .flex_none()
        .px(px(14.0))
        .pt(px(10.0))
        .pb(px(12.0))
        .rounded_b(px(21.0))
        .border_t_1()
        .border_color(theme.line.opacity(0.65))
        .bg(theme.surface)
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(20.0))
                .bg(dock_bg)
                .border_1()
                .border_color(dock_border)
                .flex()
                .flex_col()
                .gap(px(10.0))
                .when(!daemon.reachable, |card| {
                    card.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(12.0))
                            .bg(theme.warn_bg)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.warn)
                                    .child("hadald daemon offline"),
                            )
                            .child(pill_btn(
                                "home-retry-daemon",
                                "Retry",
                                None,
                                28.0,
                                theme.surface,
                                theme.ink,
                                Some(theme.line),
                                theme.soft,
                                false,
                                move |_, _, cx| {
                                    st_retry.update(cx, |s, _| s.refresh_daemon());
                                },
                            )),
                    )
                })
                .when_some(
                    daemon
                        .reachable
                        .then(|| status.last_error.clone())
                        .flatten(),
                    |card, err| {
                        card.child(
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(12.0))
                                .bg(theme.danger_bg)
                                .text_size(px(13.0))
                                .text_color(theme.danger)
                                .child(err),
                        )
                    },
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(flag_badge(
                            selected.as_ref().and_then(|c| c.country_code.as_deref()),
                            32.0,
                            22.0,
                            theme,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.5))
                                .child(
                                    div()
                                        .font_family(FONT_DISPLAY)
                                        .text_size(px(16.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(title_fg)
                                        .truncate()
                                        .child(primary_title),
                                )
                                .child(
                                    div()
                                        .font_family(FONT_MONO)
                                        .text_size(px(12.0))
                                        .text_color(meta_fg)
                                        .truncate()
                                        .child(meta_line),
                                ),
                        )
                        .when_some(status_pill, |row, pill| row.child(pill)),
                )
                .child(pill_btn(
                    "home-primary-cta",
                    cta_label,
                    Some(cta_icon),
                    42.0,
                    cta_bg,
                    cta_fg,
                    None,
                    cta_hover,
                    cta_disabled,
                    move |_, _, cx| {
                        st_cta.update(cx, |s, cx| {
                            if is_protected {
                                s.disconnect(killswitch, cx);
                            } else if is_locked {
                                s.disconnect(false, cx);
                            } else {
                                s.quick_connect(cx);
                            }
                        });
                    },
                )),
        );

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
                .map(|pane| SmoothScroll::retained(pane, &store.read(cx).scrolls.home)),
        )
        .child(bottom_dock)
        .into_any_element()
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
    let country_name = group.country.clone();
    let st_toggle = store.clone();
    let count = group.items.len();
    let meta = if group.best_load < 999 {
        format!(
            "{count} {} · {}%",
            if count == 1 { "city" } else { "cities" },
            group.best_load
        )
    } else {
        format!("{count} {}", if count == 1 { "city" } else { "cities" })
    };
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
        el.w_full()
            .px(px(12.0))
            .py(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, _, cx| {
                let name = country_name.clone();
                st_toggle.update(cx, |s, cx| s.toggle_country_expanded(&name, cx));
            })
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
                .id(SharedString::from(format!("country-card-{}", group.country)))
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
            .id(SharedString::from(format!("country-head-{}", group.country)))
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

    let host_label = cluster
        .connection_name
        .as_deref()
        .unwrap_or(&cluster.id)
        .strip_suffix(".prod.surfshark.com")
        .unwrap_or(cluster.connection_name.as_deref().unwrap_or(&cluster.id))
        .to_string();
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
    let disabled = tunnel_busy && !is_connecting;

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
