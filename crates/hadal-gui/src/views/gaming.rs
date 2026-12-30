use std::collections::HashMap;

use gpui::{
    Anchor, AnimationExt, AnyElement, App, Entity, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    Window, anchored, div, point, prelude::FluentBuilder as _, px, relative,
};
use hadal_core::{EndpointCandidate, GamingScanProgress, GamingScanReport, TunnelState};

use crate::store::{GamingRunMode, HadalStore};
use crate::theme::{FONT_MONO, HadalTheme};
use crate::views::motion::{ExpressiveCard, SmoothScroll, entrance};
use crate::views::{
    PopoverInputs, flag_badge, hadal_icon, m3_switch, m3_text_field, m3e_wavy_progress_bar,
    menu_chevron, pill_btn, setting_row, settings_section,
};

fn detected_server_card(
    title: String,
    ip: &str,
    port: u16,
    protocol: &str,
    theme: &HadalTheme,
) -> AnyElement {
    let slip = theme.is_slipstream();
    div()
        .w_full()
        .px(px(12.0))
        .py(px(9.5))
        .rounded(theme.radius(14.0))
        .bg(theme.select.opacity(if slip { 0.55 } else { 0.65 }))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(if slip { 15.0 } else { 13.5 }))
                .font_weight(FontWeight::BOLD)
                .text_color(theme.ink)
                .truncate()
                .child(format!("Detected · {title}")),
        )
        .child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(11.5))
                .text_color(theme.muted)
                .truncate()
                .child(format!("{ip}:{port} · {}", protocol.to_uppercase())),
        )
        .into_any_element()
}

fn determinate_progress_bar(fraction: f32, theme: &HadalTheme) -> AnyElement {
    let frac = fraction.clamp(0.04, 1.0);
    let slip = theme.is_slipstream();
    div()
        .w_full()
        .h(px(if slip { 6.0 } else { 7.0 }))
        .rounded(theme.radius(99.0))
        .bg(if slip { theme.frame } else { theme.soft })
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(frac))
                .rounded(theme.radius(99.0))
                .bg(theme.accent),
        )
        .into_any_element()
}

/// Option C: strict 2-color trackless proportional comparison card shared across Slipstream
/// and Material Expressive.
/// - Direct (No VPN) is ALWAYS the calm neutral baseline (`theme.direct_baseline()`).
/// - Best VPN / With VPN + verdict + delta badge are `theme.ok` when VPN is faster/equal
///   and `theme.danger` when VPN is slower than Direct.
#[allow(clippy::too_many_arguments)]
fn render_comparison_card(
    base_avg: Option<f64>,
    compare_ms: Option<f64>,
    compare_label: &str,
    is_connected_vpn: bool,
    direct_wins: bool,
    animate: bool,
    theme: &HadalTheme,
) -> AnyElement {
    let slip = theme.is_slipstream();
    let delta_ms = match (base_avg, compare_ms) {
        (Some(b), Some(c)) => Some(c - b),
        _ => None,
    };
    let vpn_is_worse = delta_ms.is_some_and(|d| d > 0.0) || direct_wins;
    let direct_color = theme.direct_baseline();
    let vpn_color = if vpn_is_worse {
        theme.danger
    } else {
        theme.ok
    };
    let pill_fg = if vpn_is_worse {
        theme.on_danger
    } else {
        theme.on_accent
    };

    let verdict_text = match delta_ms {
        Some(d) if d > 0.0 => {
            if slip {
                "DIRECT IS FASTER"
            } else {
                "Direct is faster"
            }
        }
        Some(_) => {
            if is_connected_vpn {
                if slip {
                    "VPN BOOST ACTIVE"
                } else {
                    "VPN Boost active"
                }
            } else if slip {
                "VPN BOOST AVAILABLE"
            } else {
                "VPN Boost available"
            }
        }
        None => {
            if slip {
                "BEST VPN ROUTE"
            } else {
                "Best VPN route"
            }
        }
    };

    let max_ms = base_avg
        .unwrap_or(0.0)
        .max(compare_ms.unwrap_or(0.0))
        .max(0.1);

    let bar_row = |idx: usize,
                   name: String,
                   ms: Option<f64>,
                   bar_color: Hsla,
                   val_color: Hsla|
     -> AnyElement {
        let frac = ms
            .map(|v| (v / max_ms).clamp(0.05, 1.0) as f32)
            .unwrap_or(0.0);
        let swatch = div()
            .size(px(8.0))
            .rounded(theme.radius(2.0))
            .bg(bar_color)
            .flex_none();

        let label_el = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(swatch)
            .child(
                div()
                    .text_size(px(if slip { 13.0 } else { 12.0 }))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.muted)
                    .truncate()
                    .child(if slip { name.to_uppercase() } else { name }),
            );

        let val_el = div()
            .font_family(FONT_MONO)
            .text_size(px(13.5))
            .font_weight(FontWeight::BOLD)
            .text_color(val_color)
            .flex_none()
            .child(
                ms.map(|v| format!("{v:.1} ms"))
                    .unwrap_or_else(|| "Unavailable".to_string()),
            );

        let bar_el = ms.map(|_| {
            let base = div()
                .h(px(10.0))
                .rounded(theme.radius(99.0))
                .bg(bar_color);
            if animate {
                base.with_animation(
                    ("boost-prop-bar", idx),
                    entrance(420),
                    move |el, t| el.w(relative(t * frac)),
                )
                .into_any_element()
            } else {
                base.w(relative(frac)).into_any_element()
            }
        });

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.5))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(label_el)
                    .child(val_el),
            )
            .children(bar_el)
            .into_any_element()
    };

    div()
        .w_full()
        .px(px(12.0))
        .py(px(11.0))
        .rounded(theme.radius(16.0))
        .bg(theme.panel)
        .when(!slip, |el| {
            el.border_1().border_color(theme.line.opacity(0.65))
        })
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
                .gap(px(8.0))
                .child(
                    if slip {
                        super::slipstream::display(16.0)
                    } else {
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::BOLD)
                    }
                    .text_color(vpn_color)
                    .child(verdict_text),
                )
                .when_some(delta_ms, |row, d| {
                    row.child(
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(theme.radius(6.0))
                            .bg(vpn_color)
                            .font_family(FONT_MONO)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(pill_fg)
                            .child(format!("{}{d:.1} ms", if d > 0.0 { "+" } else { "" })),
                    )
                }),
        )
        .child(bar_row(
            0,
            "Direct (No VPN)".to_string(),
            base_avg,
            direct_color,
            theme.ink,
        ))
        .when(compare_ms.is_some(), |card| {
            card.child(bar_row(
                1,
                compare_label.to_string(),
                compare_ms,
                vpn_color,
                vpn_color,
            ))
        })
        .into_any_element()
}

/// Gaming Boost view:
/// - Auto-detects the running game's live match server on Scan / Scan & Connect.
/// - Streams live scan stage progress and allows instant cancellation.
/// - Uses Option C's strict 2-color trackless comparison bars across both skins.
#[allow(clippy::too_many_lines)]
pub fn render_gaming_view(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    inputs: &PopoverInputs,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let state = store.read(cx);
    let active_game = state.active_game().cloned();
    let active_game_name = active_game
        .as_ref()
        .map(|g| g.name.clone())
        .unwrap_or_else(|| "Fortnite".to_string());
    let picker_open = state.game_picker_open;
    let game_only = state.settings.game_only_routing;
    let run_mode = state.gaming_run_mode;
    let is_busy = run_mode != GamingRunMode::Idle;
    let is_connecting_best = run_mode == GamingRunMode::ConnectingBest;
    let tunnel_busy = state.tunnel_busy;
    let has_fresh_report = state.has_fresh_gaming_report();
    let report = state.gaming_report.clone();
    let progress = state.gaming_progress.clone();
    let detected_preview = state.gaming_detected_preview.clone();
    let error = state.gaming_error.clone();
    let manual_open = state.gaming_manual_open;
    let daemon_status = state.daemon.status.clone();
    let demo_mode = state.demo_mode;
    let is_connected_vpn = daemon_status.state == TunnelState::Protected;
    let direct_wins =
        has_fresh_report && report.as_ref().is_some_and(GamingScanReport::direct_beats_best_vpn);

    let mut country_by_cluster: HashMap<String, String> = HashMap::new();
    for c in &state.clusters {
        if let Some(ref cc) = c.country_code {
            country_by_cluster.insert(c.id.clone(), cc.clone());
        }
    }

    let st_picker = store.clone();
    let st_game_only = store.clone();
    let st_scan = store.clone();
    let st_best = store.clone();
    let st_cancel = store.clone();
    let st_disconnect = store.clone();
    let st_manual = store.clone();
    let soft = theme.soft;

    // 1. External section header + clean 46px single-line game picker
    let game_picker = settings_section(
        "Game · Auto-detect server",
        div().w_full().child(
            inputs.game_menu_anchor.wrap(ExpressiveCard::with_radii(
                div()
                    .id("gaming-game-picker")
                    .w_full()
                    .h(px(46.0))
                    .px(px(14.0))
                    .bg(theme.panel)
                    .border_1()
                    .border_color(if picker_open {
                        theme.accent
                    } else {
                        theme.line.opacity(0.65)
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(soft))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(move |_, _, cx| {
                        st_picker.update(cx, |s, cx| {
                            s.game_picker_open = !s.game_picker_open;
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.ink)
                            .truncate()
                            .child(active_game_name.clone()),
                    )
                    .child(menu_chevron("gaming-picker-chev", picker_open, theme.muted)),
                theme.radius(16.0).into(),
                theme.radius(12.0).into(),
                theme.radius(10.0).into(),
            )),
        ),
        theme,
    );

    // 2. Game-Only Split toggle segment
    let split_card = super::switch_group(theme).child(setting_row(
        None,
        "Game-Only Split",
        "Route only match traffic through VPN",
        m3_switch(
            "gaming-game-only-sw",
            game_only,
            false,
            theme,
            move |_, _, cx| {
                st_game_only.update(cx, |s, cx| {
                    s.update_settings(|cfg| cfg.game_only_routing = !cfg.game_only_routing, cx);
                });
            },
        ),
        false,
        theme,
    ));

    // 3. Context-aware action row:
    // - Scanning: full-width Cancel Scan button (aborts daemon probe immediately).
    // - Direct faster + VPN connected: Rescan | Disconnect VPN (danger).
    // - Direct faster + disconnected: full-width Rescan (omit right button).
    // - Otherwise: Scan/Rescan | Scan & Connect / Connect Best.
    let actions = if is_busy {
        div().w_full().flex().flex_row().child(div().flex_1().child(
            pill_btn(
                theme,
                "gaming-cancel-btn",
                "Cancel Scan",
                None,
                40.0,
                theme.soft,
                theme.ink,
                None,
                theme.select,
                false,
                move |_, _, cx| {
                    st_cancel.update(cx, HadalStore::cancel_gaming_scan);
                },
            ),
        ))
    } else if direct_wins && !is_connected_vpn {
        div().w_full().flex().flex_row().child(div().flex_1().child(
            pill_btn(
                theme,
                "gaming-scan-btn",
                "Rescan",
                None,
                40.0,
                theme.soft,
                theme.ink,
                None,
                theme.select,
                tunnel_busy,
                move |_, _, cx| {
                    st_scan.update(cx, |s, cx| s.run_gaming_scan(false, cx));
                },
            ),
        ))
    } else if direct_wins && is_connected_vpn {
        div()
            .w_full()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .child(div().flex_1().child(pill_btn(
                theme,
                "gaming-scan-btn",
                "Rescan",
                None,
                40.0,
                theme.soft,
                theme.ink,
                None,
                theme.select,
                tunnel_busy,
                move |_, _, cx| {
                    st_scan.update(cx, |s, cx| s.run_gaming_scan(false, cx));
                },
            )))
            .child(div().flex_1().child(pill_btn(
                theme,
                "gaming-disconnect-btn",
                if tunnel_busy {
                    "Disconnecting…"
                } else {
                    "Disconnect VPN"
                },
                None,
                40.0,
                theme.danger,
                theme.on_danger,
                None,
                theme.danger_hover,
                tunnel_busy,
                move |_, _, cx| {
                    st_disconnect.update(cx, HadalStore::request_disconnect_for_direct);
                },
            )))
    } else {
        let scan_label = if has_fresh_report { "Rescan" } else { "Scan" };
        let best_label = if tunnel_busy {
            "Connecting…"
        } else if has_fresh_report {
            "Connect Best"
        } else {
            "Scan & Connect"
        };
        div()
            .w_full()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .child(div().flex_1().child(pill_btn(
                theme,
                "gaming-scan-btn",
                scan_label,
                None,
                40.0,
                theme.soft,
                theme.ink,
                None,
                theme.select,
                tunnel_busy,
                move |_, _, cx| {
                    st_scan.update(cx, |s, cx| s.run_gaming_scan(false, cx));
                },
            )))
            .child(div().flex_1().child(pill_btn(
                theme,
                "gaming-connect-best-btn",
                best_label,
                None,
                40.0,
                theme.accent,
                theme.on_accent,
                None,
                theme.accent_hover,
                tunnel_busy,
                move |_, _, cx| {
                    st_best.update(cx, |s, cx| {
                        if has_fresh_report {
                            s.connect_best_gaming_cached(cx);
                        } else {
                            s.run_gaming_scan(true, cx);
                        }
                    });
                },
            )))
    };

    let mut content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .pb(px(14.0))
        .child(game_picker);
    let mut split_card = Some(split_card);
    let mut actions = Some(actions);
    if !theme.is_slipstream() {
        content = content.children(split_card.take()).children(actions.take());
    }

    // 4. Live scanning progress & instant detected preview
    if is_busy {
        if let Some((label, ip, port, proto)) = detected_preview {
            content = content.child(detected_server_card(label, &ip, port, &proto, theme));
        }

        let (stage_headline, stage_sub, determinate_frac): (String, Option<String>, Option<f32>) =
            match progress {
                Some(GamingScanProgress::DetectingServer { game_name }) => (
                    format!("Detecting live {game_name} match…"),
                    None,
                    None,
                ),
                Some(GamingScanProgress::DetectedServer { label, .. }) => (
                    format!("Measuring baseline to {label}…"),
                    None,
                    None,
                ),
                Some(GamingScanProgress::ProbingRelays { cluster_count }) => (
                    if cluster_count > 0 {
                        format!("Probing {cluster_count} regional relays…")
                    } else {
                        "Probing regional relays…".to_string()
                    },
                    None,
                    None,
                ),
                Some(GamingScanProgress::SwitchingToDatacenterProbe { region_label }) => (
                    format!("Live server blocks ping — probing {region_label}…"),
                    Some("Reusing relay measurements for faster results".to_string()),
                    None,
                ),
                Some(GamingScanProgress::VerifyingRelays {
                    completed,
                    total,
                    best_location,
                    best_ms,
                }) => {
                    let frac = if total > 0 {
                        Some((completed as f32 / total as f32) * 0.9)
                    } else {
                        None
                    };
                    let sub = match (best_location, best_ms) {
                        (Some(loc), Some(ms)) => Some(format!("Best so far: {loc} · {ms:.1} ms")),
                        _ => None,
                    };
                    (
                        format!("Testing WireGuard tunnels ({completed}/{total})…"),
                        sub,
                        frac,
                    )
                }
                Some(GamingScanProgress::ConfirmingFinalists { count }) => (
                    format!("Confirming top {count} routes…"),
                    None,
                    Some(0.94),
                ),
                None => (
                    if is_connecting_best {
                        format!("Detecting live {active_game_name} match & finding fastest route…")
                    } else {
                        format!("Detecting live {active_game_name} server & probing relays…")
                    },
                    None,
                    None,
                ),
            };

        let progress_bar = match determinate_frac {
            Some(frac) => determinate_progress_bar(frac, theme),
            None if theme.is_slipstream() => super::slipstream::scan_progress(theme),
            None => m3e_wavy_progress_bar(theme),
        };

        content = content.child(
            div()
                .w_full()
                .p(px(14.0))
                .rounded(theme.radius(18.0))
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line.opacity(0.65))
                .flex()
                .flex_col()
                .gap(px(9.0))
                .child(progress_bar)
                .child(
                    div()
                        .text_center()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.ink)
                        .child(stage_headline),
                )
                .when_some(stage_sub, |card, sub| {
                    card.child(
                        div()
                            .text_center()
                            .font_family(FONT_MONO)
                            .text_size(px(11.5))
                            .text_color(theme.muted)
                            .child(sub),
                    )
                }),
        );
    } else if let Some(err_msg) = error {
        let lower_err = err_msg.to_lowercase();
        let err_heading =
            if lower_err.contains("cannot reach hadald") || lower_err.contains("hadald.sock") {
                "Daemon offline"
            } else if lower_err.contains("no active match") || lower_err.contains("join a match") {
                "Waiting for an active match"
            } else {
                "Gaming scan failed"
            };
        content = content.child(
            div()
                .w_full()
                .p(px(14.0))
                .rounded(theme.radius(18.0))
                .bg(theme.warn_bg)
                .border_1()
                .border_color(theme.warn.opacity(0.35))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.warn)
                        .child(err_heading),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(18.0))
                        .text_color(theme.ink.opacity(0.9))
                        .child(err_msg),
                ),
        );
    } else if let Some(ref rep) = report {
        // Detected live server badge (process name dropped so IP:port · UDP never clips)
        if let Some(ref det) = rep.detected_server {
            let region_lbl = rep
                .resolved_region_label
                .clone()
                .unwrap_or_else(|| format!("{}:{}", det.remote_ip, det.remote_port));
            content = content.child(detected_server_card(
                region_lbl,
                &det.remote_ip,
                det.remote_port,
                &det.protocol,
                theme,
            ));
        }

        // Displayed candidates (prefer verified WireGuard tunnel measurements when present)
        let verified: Vec<&EndpointCandidate> = rep
            .candidates
            .iter()
            .filter(|c| c.verified_tunnel_ms.is_some())
            .collect();
        let list: Vec<&EndpointCandidate> = if verified.is_empty() {
            rep.candidates.iter().collect()
        } else {
            verified
        };
        let estimates_only =
            !list.is_empty() && list.iter().all(|c| c.verified_tunnel_ms.is_none());

        let base_avg = rep.baseline_direct.as_ref().map(|b| b.avg_ms);
        let active_ip = daemon_status
            .endpoint
            .as_deref()
            .and_then(|e| e.split(':').next());
        let matches_active = |cand: &EndpointCandidate, idx: usize| -> bool {
            if !is_connected_vpn {
                return false;
            }
            if let Some(ip) = active_ip {
                return ip == cand.endpoint_ip;
            }
            daemon_status.cluster_id.as_deref() == Some(cand.cluster_id.as_str()) && idx == 0
        };

        let best_cand = list.first().copied();
        let compare_ms = best_cand
            .map(|c| c.verified_tunnel_ms.unwrap_or(c.estimated_total_ms))
            .or_else(|| rep.active_tunnel_ping.as_ref().map(|p| p.avg_ms));
        let compare_label = match best_cand {
            Some(best) => format!("Best VPN ({})", best.location),
            None => "Best VPN".to_string(),
        };

        // Option C: 2-color trackless proportional comparison card
        content = content.child(render_comparison_card(
            base_avg,
            compare_ms,
            &compare_label,
            is_connected_vpn,
            direct_wins,
            !demo_mode,
            theme,
        ));

        if estimates_only {
            content = content.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(theme.radius(10.0))
                    .bg(theme.soft)
                    .text_size(px(12.5))
                    .text_color(theme.muted)
                    .child(
                        "Showing estimated pings — live tunnel testing is unavailable right now",
                    ),
            );
        }

        content = content.children(actions.take());

        // Ranked VPN candidate cards (still clickable even when Direct wins)
        for (idx, cand) in list.into_iter().enumerate() {
            let is_conn = matches_active(cand, idx);
            let is_top_good = idx == 0 && !direct_wins;
            let has_ver = cand.verified_tunnel_ms.is_some();
            let rtt = cand.verified_tunnel_ms.unwrap_or(cand.estimated_total_ms);
            let loss = cand.verified_loss_pct.unwrap_or(0.0);
            let has_loss = loss > 0.0;
            let diff_vs_direct = base_avg.map(|b| rtt - b);
            let is_faster_than_direct = diff_vs_direct.is_some_and(|d| d <= 0.0);

            let cc = country_by_cluster
                .get(&cand.cluster_id)
                .cloned()
                .or_else(|| {
                    let prefix = cand.domain.split('-').next().unwrap_or("");
                    (prefix.len() == 2 && prefix.bytes().all(|b| b.is_ascii_alphabetic()))
                        .then(|| prefix.to_ascii_uppercase())
                });

            let ms_color = if has_loss {
                theme.warn
            } else if is_conn {
                if diff_vs_direct.is_some_and(|d| d > 0.0) {
                    theme.danger
                } else {
                    theme.ok
                }
            } else if is_top_good {
                theme.ok
            } else {
                theme.ink
            };

            let (sub_text, sub_color) = if has_loss {
                (format!("{loss:.0}% loss"), theme.warn)
            } else if is_conn {
                match diff_vs_direct {
                    Some(d) if d > 0.0 => (format!("Connected · +{d:.1} ms"), theme.danger),
                    _ => ("Connected".to_string(), theme.ok),
                }
            } else if let Some(d) = diff_vs_direct {
                (
                    format!("{}{d:.1} ms", if d > 0.0 { "+" } else { "" }),
                    if d <= 0.0 { theme.ok } else { theme.danger },
                )
            } else if !has_ver {
                ("estimated".to_string(), theme.muted)
            } else {
                (String::new(), theme.muted)
            };

            let ip_load_sub = match cand.load {
                Some(load) => format!("{} · {load}% load", cand.endpoint_ip),
                None => cand.endpoint_ip.clone(),
            };

            let cand_clone = cand.clone();
            let rep_clone = rep.clone();
            let st_cand = store.clone();
            let hover_bg = if is_conn || is_top_good {
                theme.ok.opacity(0.20)
            } else {
                theme.soft
            };
            let stripe_color = if is_conn {
                Some(if diff_vs_direct.is_some_and(|d| d > 0.0) {
                    theme.danger
                } else {
                    theme.ok
                })
            } else if is_top_good {
                Some(theme.ok)
            } else {
                None
            };

            let card = div()
                .id(("gaming-cand", idx))
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .relative()
                .when(theme.is_slipstream(), |el| {
                    el.child(super::slipstream::angled(theme.panel, stripe_color, 0.105))
                })
                .when(!theme.is_slipstream(), |el| {
                    el.bg(if is_conn && !direct_wins {
                        theme.ok.opacity(0.14)
                    } else if is_top_good {
                        theme.ok.opacity(0.12)
                    } else {
                        theme.panel
                    })
                    .border_1()
                    .border_color(if is_conn && diff_vs_direct.is_some_and(|d| d > 0.0) {
                        theme.danger.opacity(0.45)
                    } else if is_conn || is_top_good {
                        theme.ok.opacity(0.45)
                    } else {
                        theme.line.opacity(0.6)
                    })
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    let c = cand_clone.clone();
                    let r = rep_clone.clone();
                    st_cand.update(cx, |s, cx| s.connect_gaming_candidate(&c, &r, cx));
                })
                .when(theme.is_slipstream(), |el| {
                    el.child(
                        super::slipstream::display(26.)
                            .text_color(if is_top_good || (is_conn && is_faster_than_direct) {
                                theme.ok
                            } else {
                                theme.muted
                            })
                            .child((idx + 1).to_string()),
                    )
                })
                .when(!theme.is_slipstream(), |el| {
                    el.child(
                        div()
                            .w(px(26.0))
                            .h(px(24.0))
                            .rounded(theme.radius(8.0))
                            .bg(if is_top_good { theme.ok } else { theme.soft })
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(FONT_MONO)
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(if is_top_good {
                                theme.on_accent
                            } else {
                                theme.muted
                            })
                            .child(format!("#{}", idx + 1)),
                    )
                })
                .child(flag_badge(cc.as_deref(), 22.0, 15.0, theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_conn && !direct_wins {
                                    theme.ok
                                } else {
                                    theme.ink
                                })
                                .truncate()
                                .child(cand.location.clone()),
                        )
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(11.5))
                                .text_color(theme.muted)
                                .truncate()
                                .child(ip_load_sub),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap(px(1.0))
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(14.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(ms_color)
                                .child(format!("{}{rtt:.1} ms", if has_ver { "" } else { "~" })),
                        )
                        .when(!sub_text.is_empty(), |col| {
                            col.child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.0))
                                    .text_color(sub_color)
                                    .child(sub_text),
                            )
                        }),
                );

            let wrapped = div().w_full().child(if theme.is_slipstream() {
                card.into_any_element()
            } else {
                ExpressiveCard::with_radii(card, 15.0, 11.0, 9.0).into_any_element()
            });

            content = content.child(if demo_mode {
                wrapped.into_any_element()
            } else {
                wrapped
                    .with_animation(
                        ("gaming-cand-enter", idx),
                        entrance(190 + (idx.min(5) as u64) * 35),
                        |el, t| el.opacity(t).relative().top(px(6.0 * (1.0 - t))),
                    )
                    .into_any_element()
            });
        }
    } else {
        // Calm guided empty state explaining seamless auto-detect
        content = content.child(
            div()
                .w_full()
                .p(px(16.0))
                .rounded(theme.radius(18.0))
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line.opacity(0.65))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .font_family(theme.font())
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink)
                        .text_center()
                        .child(format!("Auto-detects live {active_game_name} servers")),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(18.5))
                        .text_color(theme.muted)
                        .text_center()
                        .child("Join a match and press Scan or Scan & Connect. Hadal finds your live match server and ranks the lowest-ping WireGuard routes."),
                ),
        );
    }

    content = content.children(actions).children(split_card);

    // 5. Quiet collapsible power-user manual host/IP override (rounded hover corners + smooth reveal)
    let hover_manual = theme.soft;
    content =
        content.child(
            div()
                .w_full()
                .rounded(theme.radius(16.0))
                .bg(theme.panel.opacity(0.75))
                .border_1()
                .border_color(theme.line.opacity(0.5))
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("gaming-manual-toggle")
                        .w_full()
                        .px(px(13.0))
                        .py(px(10.0))
                        .when(manual_open, |el| el.rounded_t(theme.radius(15.0)))
                        .when(!manual_open, |el| el.rounded(theme.radius(15.0)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_manual))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(move |_, _, cx| {
                            st_manual.update(cx, HadalStore::toggle_gaming_manual);
                        })
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted)
                                .child("Manual server / IP override"),
                        )
                        .child(menu_chevron("gaming-manual-chev", manual_open, theme.muted)),
                )
                .when(manual_open, |card| {
                    card.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .pb(px(12.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(m3_text_field(
                                &inputs.gaming_manual_host,
                                None,
                                36.0,
                                theme,
                                window,
                                cx,
                            ))
                            .child(div().text_size(px(12.5)).text_color(theme.muted).child(
                                "Leave blank to auto-detect your active match server on Scan.",
                            ))
                            .with_animation("gaming-manual-enter", entrance(180), |el, t| {
                                el.opacity(t).relative().top(px(-4.0 * (1.0 - t)))
                            }),
                    )
                }),
        );

    div()
        .id("gaming-view-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(14.0))
        .pt(px(12.0))
        .child(content)
        .map(|pane| SmoothScroll::retained(pane, &store.read(cx).scrolls.gaming, theme))
        .into_any_element()
}

/// Reversible animated M3E game picker dropdown rendered at popover root level (exact LightNote `dropdown_backdrop`).
pub fn render_game_picker_overlay(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    inputs: &PopoverInputs,
    open: bool,
    progress: f32,
    cx: &App,
) -> Option<AnyElement> {
    if !open && progress <= 0.0 {
        return None;
    }
    let state = store.read(cx);
    let bounds = inputs.game_menu_anchor.bounds();
    let width = f32::from(bounds.size.width).max(240.0);
    let games = state.games.clone();
    let active_id = state.settings.favorite_game.clone();
    let st_dismiss = store.clone();

    let mut list = div()
        .id("gaming-picker-list")
        .w(px(width))
        .max_h(px(260.0))
        .overflow_y_scroll()
        .p(px(6.0))
        .pr(px(14.))
        .rounded(theme.radius(12.0 + 7.0 * progress))
        .opacity(progress)
        .bg(theme.surface)
        .border_1()
        .border_color(theme.frame)
        .when(!theme.is_slipstream(), |el| el.shadow_lg())
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    for (idx, game) in games.into_iter().enumerate() {
        let is_sel = game.id.eq_ignore_ascii_case(&active_id);
        let gid = game.id.clone();
        let st_pick = store.clone();
        let hover_bg = if is_sel { theme.select } else { theme.soft };
        list = list.child(
            div()
                .id(SharedString::from(format!("game-opt-{idx}")))
                .w_full()
                .h(px(40.0))
                .flex_none()
                .px(px(12.0))
                .rounded(theme.radius(11.0))
                .when(is_sel, |el| el.bg(theme.select))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, _, cx| {
                    let id = gid.clone();
                    st_pick.update(cx, |s, cx| s.select_game(id, cx));
                })
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(if is_sel {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_sel { theme.accent } else { theme.ink })
                        .child(game.name),
                )
                .when(is_sel, |el| {
                    el.child(hadal_icon("check", 15.0, theme.accent))
                }),
        );
    }

    Some(
        div()
            .id("gaming-picker-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                st_dismiss.update(cx, |s, cx| {
                    s.game_picker_open = false;
                    cx.notify();
                });
            })
            .child(
                anchored()
                    .attach(bounds, Anchor::BottomLeft)
                    .anchor(Anchor::TopLeft)
                    .offset(point(px(0.0), px(7.0 * progress)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(SmoothScroll::compact(list, theme)),
            )
            .when(!open, |layer| {
                layer.child(div().absolute().inset_0().occlude())
            })
            .into_any_element(),
    )
}
