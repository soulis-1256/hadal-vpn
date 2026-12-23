use std::collections::HashMap;

use gpui::{
    AnimationExt, AnyElement, App, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, SpringAnimation, SpringConfig,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use hadal_core::{DesktopAppEntry, SplitAppStatus, SplitMode};

use crate::store::{Confirmation, HadalStore, Route, apps_for_split_mode};
use crate::theme::HadalTheme;
use crate::views::motion::{SmoothScroll, entrance};
use crate::views::{
    HadalAppView, PopoverInputs, icon_btn, icon_btn_spinning, m3_switch, m3_text_field, pill_btn,
    setting_row, settings_section,
};

/// Material 3 Expressive Split Tunneling view.
#[allow(clippy::too_many_lines)]
pub fn render_split_tunnel_view(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    cx: &Context<HadalAppView>,
) -> AnyElement {
    let state = store.read(cx);
    let mode = state.settings.split_tunnel.mode;
    let configured = apps_for_split_mode(&state.settings.split_tunnel, mode).to_vec();
    let live_list = match mode {
        SplitMode::Bypass => state.split_statuses_bypass.clone(),
        SplitMode::OnlyVpn => state.split_statuses_only_vpn.clone(),
        SplitMode::Off => Vec::new(),
    };
    let by_name: HashMap<String, SplitAppStatus> =
        live_list.into_iter().map(|s| (s.name.clone(), s)).collect();

    let entries: Vec<SplitAppStatus> = configured
        .into_iter()
        .map(|name| {
            by_name.get(&name).cloned().unwrap_or(SplitAppStatus {
                display_name: name.clone(),
                name,
                running: false,
                in_split_slice: false,
                slice: None,
                pids: Vec::new(),
            })
        })
        .collect();

    let mode_chips = render_split_mode_chips(mode, theme, cx);

    let content = div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .py(px(12.))
        .gap(px(12.))
        .child(
            div()
                .debug_selector(|| "split-policy".into())
                .px(px(14.))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .pl(px(6.))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted)
                        .child("Policy Mode"),
                )
                .child(mode_chips),
        );

    let mode_body: AnyElement = if mode == SplitMode::Off {
        div()
            .mx(px(14.))
            .p(px(16.0))
            .rounded(theme.radius(18.0))
            .bg(theme.panel)
            .text_center()
            .text_size(px(13.5))
            .text_color(theme.muted)
            .child("All applications route through the active WireGuard tunnel.")
            .into_any_element()
    } else {
        let heading = if mode == SplitMode::Bypass {
            format!("Apps bypassing VPN ({})", entries.len())
        } else {
            format!("Apps routed via VPN ({})", entries.len())
        };

        let list_widget: AnyElement = if entries.is_empty() {
            div()
                .w_full()
                .p(px(16.0))
                .rounded(theme.radius(18.0))
                .bg(theme.panel)
                .text_center()
                .text_size(px(13.5))
                .text_color(theme.muted)
                .child("No applications assigned to this policy yet.")
                .into_any_element()
        } else {
            let mut seg = super::switch_group(theme);
            for (idx, app) in entries.into_iter().enumerate() {
                let dot_color = if app.in_split_slice {
                    theme.ok
                } else if app.running {
                    theme.warn
                } else {
                    theme.muted.opacity(0.5)
                };
                let status_label = if app.in_split_slice {
                    let n = app.pids.len();
                    let p = if n == 1 { "PID" } else { "PIDs" };
                    if mode == SplitMode::OnlyVpn {
                        format!("Routed via VPN ({n} {p})")
                    } else {
                        format!("Bypassing VPN ({n} {p})")
                    }
                } else if app.running {
                    "Running outside split slice".to_string()
                } else {
                    "Not running".to_string()
                };

                let st_launch = store.clone();
                let st_remove = store.clone();
                let launch_cmd = app.name.clone();
                let remove_name = app.name.clone();

                seg = seg.child(
                    div()
                        .w_full()
                        .px(px(13.0))
                        .py(px(8.0))
                        .relative()
                        .when(theme.is_slipstream(), |el| {
                            el.child(super::slipstream::angled(theme.panel, None, 0.105))
                        })
                        .when(idx > 0 && !theme.is_slipstream(), |el| {
                            el.border_t_1().border_color(theme.line.opacity(0.65))
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .size(px(8.0))
                                .rounded(theme.radius(4.0))
                                .bg(dot_color)
                                .flex_none(),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.5))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.ink)
                                        .truncate()
                                        .child(app.display_name),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(theme.muted)
                                        .truncate()
                                        .child(status_label),
                                ),
                        )
                        .when(!app.running, |row| {
                            row.child(pill_btn(
                                theme,
                                SharedString::from(format!("split-launch-{idx}")),
                                "Launch",
                                None,
                                28.0,
                                theme.soft,
                                theme.ink,
                                None,
                                theme.select,
                                false,
                                move |_, _, cx| {
                                    let cmd = launch_cmd.clone();
                                    st_launch.update(cx, |s, cx| s.launch_split_app(cmd, cx));
                                },
                            ))
                        })
                        .child(icon_btn(
                            theme,
                            SharedString::from(format!("split-remove-{idx}")),
                            "close",
                            30.0,
                            14.0,
                            theme.muted,
                            Some(theme.soft),
                            theme.danger_bg,
                            move |_, _, cx| {
                                let name = remove_name.clone();
                                st_remove.update(cx, |s, cx| {
                                    s.set_split_app_enabled(mode, name, false, Vec::new(), cx);
                                });
                            },
                        )),
                );
            }
            seg.into_any_element()
        };

        let st_add = store.clone();
        let apps = div()
            .id("split-apps-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(14.))
            .child(list_widget);
        div()
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex_none()
                    .pl(px(20.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted)
                    .child(heading),
            )
            .child(SmoothScroll::retained(apps, &state.scrolls.split_tunnel, theme))
            .child(
                div()
                    .debug_selector(|| "split-add".into())
                    .px(px(14.))
                    .flex_none()
                    .mt(px(6.))
                    .child(pill_btn(
                        theme,
                        "split-open-add",
                        "Add Application",
                        Some("plus"),
                        40.,
                        theme.accent,
                        theme.on_accent,
                        None,
                        theme.accent_hover,
                        false,
                        move |_, _, cx| {
                            st_add.update(cx, |s, cx| s.open_route(Route::AddApp, cx));
                        },
                    )),
            )
            .into_any_element()
    };

    content
        .child(
            div()
                .w_full()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(mode_body)
                .with_animation(
                    ("split-mode-body", mode as usize),
                    entrance(190),
                    |el, t| el.opacity(t).relative().top(px(6.0 * (1.0 - t))),
                ),
        )
        .into_any_element()
}

pub(super) fn mode_label(mode: SplitMode) -> &'static str {
    match mode {
        SplitMode::Off => "Off",
        SplitMode::Bypass => "Bypass VPN",
        SplitMode::OnlyVpn => "Route via VPN",
    }
}

fn render_split_mode_chips(
    active: SplitMode,
    theme: &HadalTheme,
    cx: &Context<HadalAppView>,
) -> impl IntoElement + use<> {
    let square = theme.is_slipstream();
    let (rest, hover, accent, muted, on_accent) = (
        theme.panel,
        theme.soft,
        if square { theme.ink } else { theme.accent },
        theme.muted,
        if square {
            theme.surface
        } else {
            theme.on_accent
        },
    );
    let mut row = div().w_full().flex().flex_row().items_center().gap(px(6.0));
    for (idx, target) in [SplitMode::Off, SplitMode::Bypass, SplitMode::OnlyVpn]
        .into_iter()
        .enumerate()
    {
        let label = mode_label(target);
        let selected = target == active;
        row = row.child(
            div()
                .id(("split-mode-chip", idx))
                .debug_selector(|| label.to_owned())
                .aria_selected(selected)
                .flex_1()
                .h(px(36.0))
                .px(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .when(!selected, |chip| {
                    chip.cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.store.update(cx, |s, cx| {
                                s.confirmation = Some(Confirmation::Split(target));
                                cx.notify();
                            });
                        }))
                })
                .with_spring(
                    ("split-chip-shape", idx),
                    SpringAnimation::new(SpringConfig::new(1024.0, 64.0, 1.0)).to(selected),
                    move |chip, phase| {
                        let fg = phase.interpolate(muted, on_accent);
                        chip.rounded(px(if square { 0.0 } else { 17.0 - 6.0 * phase.0 }))
                            .bg(phase.interpolate(rest, accent))
                            .text_color(fg)
                            .child(label)
                    },
                ),
        );
    }
    row
}

/// Add Application view for discovering running & installed desktop apps or adding a custom binary.
#[allow(clippy::too_many_lines)]
pub fn render_add_app_view(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    inputs: &PopoverInputs,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let state = store.read(cx);
    let target_mode = if state.settings.split_tunnel.mode == SplitMode::OnlyVpn {
        SplitMode::OnlyVpn
    } else {
        SplitMode::Bypass
    };
    let selected_apps = apps_for_split_mode(&state.settings.split_tunnel, target_mode).to_vec();
    let q_raw = state.add_app_query.trim().to_string();
    let q_low = q_raw.to_lowercase();
    let loading = state.discovering_apps;

    let filtered: Vec<DesktopAppEntry> = state
        .discovered_apps
        .iter()
        .filter(|a| {
            q_low.is_empty()
                || a.name.to_lowercase().contains(&q_low)
                || a.id.to_lowercase().contains(&q_low)
                || a.bin.to_lowercase().contains(&q_low)
        })
        .cloned()
        .collect();

    let running: Vec<DesktopAppEntry> = filtered.iter().filter(|a| a.running).cloned().collect();
    let installed: Vec<DesktopAppEntry> = filtered.iter().filter(|a| !a.running).cloned().collect();

    let custom_candidate = if !q_raw.is_empty() {
        let already_listed = state
            .discovered_apps
            .iter()
            .any(|a| a.id.eq_ignore_ascii_case(&q_raw) || a.bin.eq_ignore_ascii_case(&q_raw));
        let already_selected = selected_apps.iter().any(|x| x.eq_ignore_ascii_case(&q_raw));
        (!already_listed && !already_selected).then_some(q_raw.clone())
    } else {
        None
    };

    let st_rescan = store.clone();
    let st_clear = store.clone();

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
                    &inputs.add_app_search,
                    Some("search"),
                    36.0,
                    theme,
                    window,
                    cx,
                ))
                .when(!q_raw.is_empty(), |wrap| {
                    wrap.child(
                        div()
                            .absolute()
                            .right(px(6.0))
                            .top(px(6.0))
                            .child(icon_btn(
                                theme,
                                "add-app-clear",
                                "close",
                                24.0,
                                13.0,
                                theme.muted,
                                None,
                                theme.soft,
                                move |_, _, cx| {
                                    st_clear.update(cx, |s, cx| {
                                        s.set_add_app_query(String::new(), cx);
                                    });
                                },
                            )),
                    )
                }),
        )
        .child(icon_btn_spinning(
            theme,
            "add-app-rescan",
            "sync",
            36.0,
            15.0,
            if loading { theme.accent } else { theme.ink },
            Some(theme.panel),
            theme.soft,
            loading,
            move |_, _, cx| {
                st_rescan.update(cx, HadalStore::discover_split_apps);
            },
        ));

    let mut list = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .pb(px(16.0));

    if let Some(cmd) = custom_candidate {
        let cmd_add = cmd.clone();
        let st_custom = store.clone();
        list = list.child(pill_btn(
            theme,
            "add-custom-cmd",
            format!("Add custom command \"{cmd}\""),
            Some("plus"),
            38.0,
            theme.accent,
            theme.on_accent,
            None,
            theme.accent_hover,
            false,
            move |_, _, cx| {
                let c = cmd_add.clone();
                st_custom.update(cx, |s, cx| {
                    s.set_split_app_enabled(target_mode, c, true, Vec::new(), cx);
                    s.add_app_query.clear();
                    s.pop_route(cx);
                });
            },
        ));
    }

    if loading && state.discovered_apps.is_empty() {
        list = list.child(
            div()
                .w_full()
                .p(px(16.0))
                .rounded(theme.radius(18.0))
                .bg(theme.panel)
                .text_center()
                .text_size(px(13.5))
                .text_color(theme.muted)
                .child("Scanning desktop applications…"),
        );
    } else if filtered.is_empty() && q_raw.is_empty() {
        list = list.child(
            div()
                .w_full()
                .p(px(16.0))
                .rounded(theme.radius(18.0))
                .bg(theme.panel)
                .text_center()
                .text_size(px(13.5))
                .text_color(theme.muted)
                .child("No desktop applications found"),
        );
    }

    if !running.is_empty() {
        let mut seg = super::switch_group(theme);
        for (idx, app) in running.into_iter().enumerate() {
            let checked = selected_apps.contains(&app.id) || selected_apps.contains(&app.bin);
            let id = app.id.clone();
            let bin = app.bin.clone();
            let st_t = store.clone();
            seg = seg.child(setting_row(
                None,
                app.name,
                format!("{} · active process", app.bin),
                m3_switch(
                    SharedString::from(format!("add-run-{idx}")),
                    checked,
                    false,
                    theme,
                    move |_, _, cx| {
                        let i = id.clone();
                        let b = bin.clone();
                        st_t.update(cx, |s, cx| {
                            s.set_split_app_enabled(target_mode, i, !checked, vec![b], cx);
                        });
                    },
                ),
                idx > 0,
                theme,
            ));
        }
        list = list.child(settings_section("Running Now", seg, theme));
    }

    if !installed.is_empty() {
        let mut seg = super::switch_group(theme);
        for (idx, app) in installed.into_iter().enumerate() {
            let checked = selected_apps.contains(&app.id) || selected_apps.contains(&app.bin);
            let id = app.id.clone();
            let bin = app.bin.clone();
            let st_t = store.clone();
            seg = seg.child(setting_row(
                None,
                app.name,
                app.bin,
                m3_switch(
                    SharedString::from(format!("add-inst-{idx}")),
                    checked,
                    false,
                    theme,
                    move |_, _, cx| {
                        let i = id.clone();
                        let b = bin.clone();
                        st_t.update(cx, |s, cx| {
                            s.set_split_app_enabled(target_mode, i, !checked, vec![b], cx);
                        });
                    },
                ),
                idx > 0,
                theme,
            ));
        }
        list = list.child(settings_section("Installed Applications", seg, theme));
    }

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .px(px(14.0))
                .pt(px(12.0))
                .pb(px(10.0))
                .flex_none()
                .child(search_row),
        )
        .child(
            div()
                .id("add-app-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(14.0))
                .child(list)
                .map(|pane| SmoothScroll::retained(pane, &store.read(cx).scrolls.add_app, theme)),
        )
        .into_any_element()
}
