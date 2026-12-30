use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _,
    px,
};
use hadal_core::{AutoConnectMode, Skin, SplitMode};

use crate::store::{HadalStore, Route, set_auto_connect_enabled};
use crate::theme::{FONT_MONO, HadalTheme, dux_palette_available};
use crate::update::UpdateStatus;
use crate::views::motion::{ExpressiveCard, SmoothScroll};
use crate::views::{
    PopoverInputs, hadal_icon, m3_switch, m3_text_field, pill_btn, setting_row, settings_section,
    settings_segment,
};

#[derive(Clone, Copy)]
enum RowCorners {
    Top,
    Bottom,
}

fn skin_dropdown(store: &Entity<HadalStore>, theme: HadalTheme) -> AnyElement {
    use gpui_component::{
        button::{Button, ButtonVariants},
        popover::Popover,
    };

    let label = |skin| match skin {
        Skin::MaterialExpressive => "Material Expressive",
        Skin::Slipstream => "Slipstream",
    };
    let store = store.clone();
    Popover::new("skin-picker")
        .anchor(gpui::Anchor::TopRight)
        .trigger(
            Button::new("skin-trigger")
                .ghost()
                .debug_selector(|| "skin-dropdown".into())
                .rounded(theme.radius(12.))
                .bg(theme.soft)
                .text_color(theme.ink)
                .child(
                    div()
                        .text_size(px(if theme.is_slipstream() { 16. } else { 14. }))
                        .child(label(theme.skin)),
                )
                .child(hadal_icon("down", 15., theme.muted)),
        )
        .p(px(4.))
        .w(px(213.))
        .rounded(theme.radius(14.))
        .bg(theme.panel)
        .border_color(theme.line)
        .content(move |_, _, cx| {
            let mut list = div().flex().flex_col().font_family(theme.font());
            for skin in [Skin::MaterialExpressive, Skin::Slipstream] {
                let st = store.clone();
                let selected = theme.skin == skin;
                list = list.child(
                    div()
                        .id(("skin", skin as usize))
                        .aria_selected(selected)
                        .debug_selector(|| label(skin).into())
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(10.))
                        .h(px(36.))
                        .rounded(theme.radius(10.))
                        .text_size(px(if theme.is_slipstream() { 17. } else { 14. }))
                        .text_color(theme.ink)
                        .cursor_pointer()
                        .hover(move |el| el.bg(theme.soft))
                        .child(label(skin))
                        .when(selected, |el| {
                            el.child(hadal_icon("check", 16., theme.accent))
                        })
                        .on_click(cx.listener(move |popup, _, window, cx| {
                            popup.dismiss(window, cx);
                            st.update(cx, |s, cx| s.set_skin(skin, cx));
                        })),
                );
            }
            list
        })
        .into_any_element()
}

/// Material 3 Expressive Settings view modeled directly after LightNote's settings panel.
#[allow(clippy::too_many_lines)]
pub fn render_settings_view(
    store: &Entity<HadalStore>,
    theme: &HadalTheme,
    inputs: &PopoverInputs,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let state = store.read(cx);
    let is_dark = state.is_dark();
    let matugen = state.settings.matugen;
    let show_matugen = matugen || dux_palette_available();
    let check_for_updates = state.settings.check_for_updates;
    let update_status = state.update_status.clone();
    let ks_checked = state.effective_killswitch_checked();
    let ipv6_block = state.settings.ipv6_block;
    let bypass_lan = state.settings.bypass_lan;
    let auto_mtu = state.settings.auto_mtu;
    let auto_connect = state.settings.auto_connect;
    let email = state
        .user_me
        .as_ref()
        .and_then(|u| u.email.clone())
        .unwrap_or_else(|| "Authenticated session".to_string());

    let split_summary = {
        let st = &state.settings.split_tunnel;
        match st.mode {
            SplitMode::Off => "Disabled — all apps use tunnel".to_string(),
            SplitMode::Bypass => {
                let n = st.apps_for_mode(SplitMode::Bypass).len();
                format!("Bypass VPN · {n} {}", if n == 1 { "app" } else { "apps" })
            }
            SplitMode::OnlyVpn => {
                let n = st.apps_for_mode(SplitMode::OnlyVpn).len();
                format!(
                    "Route via VPN · {n} {}",
                    if n == 1 { "app" } else { "apps" }
                )
            }
        }
    };
    let gaming_summary = state
        .active_game()
        .map(|g| format!("{} · Auto-detect on Scan", g.name))
        .unwrap_or_else(|| "Optimize route ping for games".to_string());

    // 1. Appearance (LightNote sibling: Dark mode + Dux Matugen)
    let st_dark = store.clone();
    let st_matugen = store.clone();
    let dark_hint = if theme.is_slipstream() {
        Some("Slipstream only supports dark mode. Switch to Material Expressive for light mode.")
    } else {
        matugen.then_some("Managed by Dux Matugen — turn it off to switch manually")
    };
    let mut appearance = super::switch_group(theme)
        .child(setting_row(
            Some("palette"),
            "Skin",
            "",
            skin_dropdown(store, *theme),
            false,
            theme,
        ))
        .child(setting_row(
            Some(if is_dark { "moon" } else { "sun" }),
            "Dark mode",
            if theme.is_slipstream() {
                "Always on in Slipstream."
            } else if matugen {
                "Following Dux Matugen desktop theme."
            } else {
                "Use a dark color scheme."
            },
            super::switch(
                "set-dark-sw",
                is_dark,
                false,
                theme,
                dark_hint,
                move |_, _, cx| st_dark.update(cx, HadalStore::toggle_dark_mode),
            ),
            true,
            theme,
        ));
    if show_matugen {
        appearance = appearance.child(setting_row(
            Some("palette"),
            "Dux Matugen",
            "Follow your desktop colors.",
            m3_switch("set-matugen-sw", matugen, false, theme, move |_, _, cx| {
                st_matugen.update(cx, HadalStore::toggle_matugen);
            }),
            true,
            theme,
        ));
    }

    // 2. Protection & Network
    let st_ks = store.clone();
    let st_ipv6 = store.clone();
    let st_lan = store.clone();
    let st_mtu = store.clone();
    let mut protection = super::switch_group(theme)
        .child(setting_row(
            Some("shield"),
            "Killswitch + DNS Lock",
            "Block non-VPN traffic & lock DNS.",
            super::switch(
                "set-ks-sw",
                ks_checked,
                true,
                theme,
                state.home_actions_disabled().then_some("Waiting for the VPN service."),
                move |_, _, cx| st_ks.update(cx, HadalStore::request_killswitch_change),
            ),
            false,
            theme,
        ))
        .child(setting_row(
            Some("lock"),
            "Block IPv6 Traffic",
            "Prevent dual-stack leaks outside WireGuard.",
            m3_switch("set-ipv6-sw", ipv6_block, false, theme, move |_, _, cx| {
                st_ipv6.update(cx, |s, cx| {
                    s.update_settings(|cfg| cfg.ipv6_block = !cfg.ipv6_block, cx);
                });
            }),
            true,
            theme,
        ))
        .child(setting_row(
            Some("wifi"),
            "Bypass Local Network",
            "Keep LAN subnets direct outside VPN.",
            m3_switch("set-lan-sw", bypass_lan, false, theme, move |_, _, cx| {
                st_lan.update(cx, |s, cx| {
                    s.update_settings(|cfg| cfg.bypass_lan = !cfg.bypass_lan, cx);
                });
            }),
            true,
            theme,
        ))
        .child(setting_row(
            Some("server"),
            "Auto PMTU",
            "Probe upstream WAN MTU automatically.",
            m3_switch("set-mtu-sw", auto_mtu, false, theme, move |_, _, cx| {
                st_mtu.update(cx, |s, cx| {
                    s.update_settings(|cfg| cfg.auto_mtu = !cfg.auto_mtu, cx);
                });
            }),
            true,
            theme,
        ));

    if !auto_mtu {
        protection = protection.child(setting_row(
            None,
            "Manual MTU",
            "WireGuard payload cap (1280–1440).",
            div()
                .w(px(86.0))
                .flex_none()
                .child(m3_text_field(&inputs.manual_mtu, None, 34.0, theme, window, cx))
                .into_any_element(),
            true,
            theme,
        ));
    }

    // 3. Startup
    let st_auto = store.clone();
    let st_auto_gaming = store.clone();
    let auto_enabled = auto_connect != AutoConnectMode::Off;
    let auto_gaming = auto_connect == AutoConnectMode::GamingBest;
    let mut startup = super::switch_group(theme).child(setting_row(
        Some("power"),
        "Connect on Startup",
        if auto_gaming {
            "Run Gaming Boost automatically on login."
        } else {
            "Auto-connect to your last server on login."
        },
        m3_switch("set-auto-sw", auto_enabled, false, theme, move |_, _, cx| {
            st_auto.update(cx, |s, cx| {
                s.update_settings(|cfg| set_auto_connect_enabled(cfg, !auto_enabled), cx);
            });
        }),
        false,
        theme,
    ));

    if auto_enabled {
        startup = startup.child(setting_row(
            Some("gamepad-2"),
            "Use Gaming Boost",
            "Scan & connect fastest route for favorite game.",
            m3_switch("set-auto-game-sw", auto_gaming, false, theme, move |_, _, cx| {
                st_auto_gaming.update(cx, |s, cx| {
                    s.update_settings(
                        |cfg| {
                            cfg.auto_connect = if auto_gaming {
                                AutoConnectMode::LastServer
                            } else {
                                AutoConnectMode::GamingBest
                            };
                        },
                        cx,
                    );
                });
            }),
            true,
            theme,
        ));
    }

    // 4. Applications & Gaming (explicit top/bottom corner matching so hover never pokes outside!)
    let st_split = store.clone();
    let st_gaming = store.clone();
    let apps_section = settings_segment(theme)
        .child(nav_row(
            "set-open-split",
            "git-branch",
            "Split Tunneling",
            split_summary,
            false,
            RowCorners::Top,
            theme,
            move |_, _, cx| {
                st_split.update(cx, |s, cx| s.open_route(Route::SplitTunnel, cx));
            },
        ))
        .child(nav_row(
            "set-open-gaming",
            "gamepad-2",
            "Gaming Boost",
            gaming_summary,
            true,
            RowCorners::Bottom,
            theme,
            move |_, _, cx| {
                st_gaming.update(cx, |s, cx| s.open_route(Route::Gaming, cx));
            },
        ));

    // 5. Updates (GitHub Releases self-updater)
    let (update_desc, update_btn_label) = update_status.presentation();
    let update_is_avail = update_status.is_available();
    let st_update_action = store.clone();
    let st_auto_updates = store.clone();
    let update_control: AnyElement = if let Some(label) = update_btn_label {
        let is_install = matches!(
            update_status,
            UpdateStatus::Available(_) | UpdateStatus::Managed(_)
        );
        let (bg, fg, hover_bg) = if update_is_avail {
            (theme.accent, theme.on_accent, theme.accent_hover)
        } else {
            (theme.soft, theme.ink, theme.select)
        };
        div()
            .flex_none()
            .child(pill_btn(
                theme,
                "set-update-action",
                label,
                None,
                32.0,
                bg,
                fg,
                None,
                hover_bg,
                false,
                move |_, _, cx| {
                    st_update_action.update(cx, |s, cx| {
                        if is_install {
                            s.install_update(cx);
                        } else {
                            s.check_for_updates(cx);
                        }
                    });
                },
            ))
            .into_any_element()
    } else {
        div().flex_none().into_any_element()
    };
    let updates_section = super::switch_group(theme)
        .child(setting_row(
            Some("sync"),
            "App updates",
            update_desc,
            update_control,
            false,
            theme,
        ))
        .child(setting_row(
            Some("radar"),
            "Automatic checks",
            "Check GitHub for new releases on launch and daily.",
            m3_switch(
                "set-auto-updates-sw",
                check_for_updates,
                false,
                theme,
                move |_, _, cx| {
                    st_auto_updates.update(cx, HadalStore::toggle_check_for_updates);
                },
            ),
            true,
            theme,
        ));

    // 6. Account + About
    let st_signout = store.clone();
    let st_about = store.clone();
    let account = settings_segment(theme).child(
        div()
            .w_full()
            .p(px(13.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .font_family(FONT_MONO)
                    .text_size(px(13.5))
                    .text_color(theme.ink)
                    .truncate()
                    .child(email),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(div().flex_1().child(pill_btn(
                        theme,
                        "set-sign-out",
                        "Sign Out",
                        Some("log-out"),
                        36.0,
                        theme.soft,
                        theme.ink,
                        None,
                        theme.select,
                        false,
                        move |_, _, cx| {
                            st_signout.update(cx, HadalStore::sign_out);
                        },
                    )))
                    .child(div().flex_1().child(pill_btn(
                        theme,
                        "set-quit-app",
                        "Quit App",
                        Some("power"),
                        36.0,
                        theme.danger_bg,
                        theme.danger,
                        None,
                        theme.danger.opacity(0.22),
                        false,
                        |_, _, cx| {
                            cx.quit();
                        },
                    ))),
            ),
    );

    // Standalone About card uses LightNote's spring-morphed ExpressiveCard (zero square hover edges!)
    let hover = theme.soft;
    let about_seg = ExpressiveCard::with_radii(
        div()
            .id("set-open-about")
            .w_full()
            .px(px(13.0))
            .py(px(11.0))
            .bg(theme.panel)
            .border_1()
            .border_color(theme.line.opacity(0.65))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, _, cx| {
                st_about.update(cx, |s, cx| s.open_route(Route::About, cx));
            })
            .child(
                div()
                    .w(px(30.0))
                    .h(px(30.0))
                    .rounded(theme.radius(10.0))
                    .bg(theme.soft)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(hadal_icon("info", 15.0, theme.accent)),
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
                            .child("About & Licenses"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(theme.muted)
                            .truncate()
                            .child(format!("v{} · GPL-3.0-or-later", env!("CARGO_PKG_VERSION"))),
                    ),
            )
            .child(hadal_icon("right", 15.0, theme.muted)),
        theme.radius(18.0).into(),
        theme.radius(13.0).into(),
        theme.radius(10.0).into(),
    );

    let body = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .pb(px(16.0))
        .child(settings_section("Appearance", appearance, theme))
        .child(settings_section("Protection & Network", protection, theme))
        .child(settings_section("Startup", startup, theme))
        .child(settings_section("Applications & Gaming", apps_section, theme))
        .child(settings_section("Updates", updates_section, theme))
        .child(settings_section("Account", account, theme))
        .child(about_seg);

    div()
        .id("settings-view-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(14.0))
        .pt(px(12.0))
        .child(body)
        .map(|pane| SmoothScroll::retained(pane, &store.read(cx).scrolls.settings, theme))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn nav_row(
    id: &'static str,
    icon: &'static str,
    title: &'static str,
    subtitle: String,
    divider: bool,
    corners: RowCorners,
    theme: &HadalTheme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let hover = theme.soft;
    div()
        .id(id)
        .w_full()
        .px(px(13.0))
        .py(px(11.0))
        .when(matches!(corners, RowCorners::Top), |el| {
            el.rounded_t(theme.radius(17.0))
        })
        .when(matches!(corners, RowCorners::Bottom), |el| {
            el.rounded_b(theme.radius(17.0))
        })
        .when(divider, |el| {
            el.border_t_1().border_color(theme.line.opacity(0.65))
        })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(on_click)
        .child(
            div()
                .w(px(30.0))
                .h(px(30.0))
                .rounded(theme.radius(10.0))
                .bg(theme.soft)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(hadal_icon(icon, 15.0, theme.accent)),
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
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme.muted)
                        .truncate()
                        .child(subtitle),
                ),
        )
        .child(hadal_icon("right", 15.0, theme.muted))
        .into_any_element()
}
