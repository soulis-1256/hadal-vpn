pub mod about;
pub mod auth;
mod autoscroll;
mod confirmation;
pub mod gaming;
pub mod home;
mod latency;
pub mod motion;
pub mod settings;
mod slipstream;
pub mod split_tunnel;
mod tooltip;

use std::cell::Cell;
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, Bounds, ClickEvent, Context, Div,
    ElementId, Entity, FocusHandle, Focusable, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, LineCap, LineJoin, MouseButton, ObjectFit, ParentElement, PathBuilder,
    PathStyle, Pixels, Render, SharedString, SpringAnimation, SpringConfig,
    StatefulInteractiveElement, StrokeOptions, Styled, StyledImage, Subscription, Transformation,
    Window, canvas, div, img, point, prelude::FluentBuilder as _, px, radians, svg,
};
use gpui_component::input::{Input, InputEvent, InputState};
use hadal_core::{DaemonStatus, TunnelState, UserLocation};

use crate::assets::{flag_svg_bytes, normalize_flag_code};
use crate::store::{HadalStore, Route};
use crate::theme::{FONT_DISPLAY, FONT_MONO, HadalTheme};
use crate::windows::WindowController;

/// Tracks a trigger button's screen bounds for anchored M3E dropdown menus (from LightNote).
#[derive(Clone, Default)]
pub struct MenuAnchor(Rc<Cell<Bounds<Pixels>>>);

impl MenuAnchor {
    pub fn wrap(&self, button: impl IntoElement) -> AnyElement {
        let target = self.0.clone();
        div()
            .flex_none()
            .w_full()
            .child(button)
            .on_children_prepainted(move |children, _, _| {
                if let Some(bounds) = children.first() {
                    target.set(*bounds);
                }
            })
            .into_any_element()
    }

    #[must_use]
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.0.get()
    }
}

/// Shared UI inputs owned by the live popover window.
pub struct PopoverInputs {
    pub location_search: Entity<InputState>,
    pub gaming_manual_host: Entity<InputState>,
    pub add_app_search: Entity<InputState>,
    pub manual_mtu: Entity<InputState>,
    pub game_menu_anchor: MenuAnchor,
}

/// Root GPUI popover view rendering Auth, Home, Gaming, Settings, Split Tunnel, Add App, and About.
pub struct HadalAppView {
    store: Entity<HadalStore>,
    focus_handle: FocusHandle,
    inputs: PopoverInputs,
    game_picker_motion: motion::Transition,
    middle_scroll: Option<autoscroll::MiddleScroll>,
    input_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    synced_location_query: String,
    synced_manual_host: String,
    synced_add_app_query: String,
    synced_mtu: Option<u16>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for HadalAppView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl HadalAppView {
    pub fn new(store: Entity<HadalStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (init_loc_q, init_host, init_add_q, init_mtu) = {
            let s = store.read(cx);
            (
                s.location_query.clone(),
                s.gaming_manual_host.clone(),
                s.add_app_query.clone(),
                s.settings.manual_mtu,
            )
        };

        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let location_search = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Search country or city…");
            if !init_loc_q.is_empty() {
                st.set_value(init_loc_q.clone(), window, cx);
            }
            st
        });
        let gaming_manual_host = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("e.g. 18.197.42.10 or host");
            if !init_host.is_empty() {
                st.set_value(init_host.clone(), window, cx);
            }
            st
        });
        let add_app_search = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Search apps or command…");
            if !init_add_q.is_empty() {
                st.set_value(init_add_q.clone(), window, cx);
            }
            st
        });
        let manual_mtu = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("1420");
            st.set_value(init_mtu.unwrap_or(1420).to_string(), window, cx);
            st
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.stop_middle_scroll(cx);
            }
        }));
        subscriptions.push(cx.observe(&store, |_this, _, cx| {
            cx.notify();
        }));

        let st_loc = store.clone();
        subscriptions.push(cx.subscribe_in(
            &location_search,
            window,
            move |this, entity, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let val = entity.read(cx).value().to_string();
                    this.synced_location_query.clone_from(&val);
                    st_loc.update(cx, |s, cx| s.set_location_query(val, cx));
                }
            },
        ));

        let st_host = store.clone();
        subscriptions.push(cx.subscribe_in(
            &gaming_manual_host,
            window,
            move |this, entity, ev: &InputEvent, _window, cx| match ev {
                InputEvent::Change => {
                    let val = entity.read(cx).value().to_string();
                    this.synced_manual_host.clone_from(&val);
                    st_host.update(cx, |s, cx| s.set_gaming_manual_host(val, cx));
                }
                InputEvent::PressEnter { .. } => {
                    st_host.update(cx, |s, cx| s.run_gaming_scan(false, cx));
                }
                _ => {}
            },
        ));

        let st_add = store.clone();
        subscriptions.push(cx.subscribe_in(
            &add_app_search,
            window,
            move |this, entity, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let val = entity.read(cx).value().to_string();
                    this.synced_add_app_query.clone_from(&val);
                    st_add.update(cx, |s, cx| s.set_add_app_query(val, cx));
                }
            },
        ));

        let st_mtu = store.clone();
        subscriptions.push(cx.subscribe_in(
            &manual_mtu,
            window,
            move |this, entity, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    let raw = entity.read(cx).value().trim().to_string();
                    let parsed = raw
                        .parse::<u16>()
                        .unwrap_or(1420)
                        .clamp(1280, 1440);
                    this.synced_mtu = Some(parsed);
                    entity.update(cx, |st, cx| st.set_value(parsed.to_string(), window, cx));
                    st_mtu.update(cx, |s, cx| {
                        if s.settings.manual_mtu != Some(parsed) {
                            s.update_settings(|cfg| cfg.manual_mtu = Some(parsed), cx);
                        }
                    });
                }
            },
        ));

        Self {
            store,
            focus_handle,
            inputs: PopoverInputs {
                location_search,
                gaming_manual_host,
                add_app_search,
                manual_mtu,
                game_menu_anchor: MenuAnchor::default(),
            },
            game_picker_motion: motion::Transition::default(),
            middle_scroll: None,
            input_bounds: Rc::default(),
            synced_location_query: init_loc_q,
            synced_manual_host: init_host,
            synced_add_app_query: init_add_q,
            synced_mtu: init_mtu,
            _subscriptions: subscriptions,
        }
    }

    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (loc_q, manual_host, add_q, mtu) = {
            let s = self.store.read(cx);
            (
                s.location_query.clone(),
                s.gaming_manual_host.clone(),
                s.add_app_query.clone(),
                s.settings.manual_mtu,
            )
        };
        if loc_q != self.synced_location_query {
            self.synced_location_query.clone_from(&loc_q);
            self.inputs
                .location_search
                .update(cx, |st, cx| st.set_value(loc_q, window, cx));
        }
        if manual_host != self.synced_manual_host {
            self.synced_manual_host.clone_from(&manual_host);
            self.inputs
                .gaming_manual_host
                .update(cx, |st, cx| st.set_value(manual_host, window, cx));
        }
        if add_q != self.synced_add_app_query {
            self.synced_add_app_query.clone_from(&add_q);
            self.inputs
                .add_app_search
                .update(cx, |st, cx| st.set_value(add_q, window, cx));
        }
        if mtu != self.synced_mtu {
            self.synced_mtu = mtu;
            let text = mtu.unwrap_or(1420).to_string();
            self.inputs
                .manual_mtu
                .update(cx, |st, cx| st.set_value(text, window, cx));
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.default_prevented() {
            return;
        }
        if event.keystroke.key.as_str() == "escape" {
            if self.middle_scroll.is_some() {
                self.stop_middle_scroll(cx);
                cx.stop_propagation();
                return;
            }
            if self.store.read(cx).confirmation.is_some() {
                self.store.update(cx, HadalStore::cancel_confirmation);
                cx.stop_propagation();
                return;
            }
            let should_close = self.store.update(cx, |s, cx| {
                if s.game_picker_open {
                    s.game_picker_open = false;
                    cx.notify();
                    return false;
                }
                if s.pop_route(cx) {
                    return false;
                }
                if !s.location_query.is_empty() {
                    s.location_query.clear();
                    cx.notify();
                    return false;
                }
                true
            });
            if should_close && cx.has_global::<WindowController>() {
                WindowController::close_current(window, cx);
            }
            cx.stop_propagation();
        }
    }

    fn render_top_bar(&self, theme: &HadalTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ping = (self.store.read(cx).current_route() == Route::Home)
            .then(|| latency::live(&self.store, window, cx))
            .flatten();
        let state = self.store.read(cx);
        let route = state.current_route();
        let daemon = &state.daemon;
        let is_locked = daemon.status.state == TunnelState::KillswitchLocked;
        let (dot_col, pill_bg, pill_fg) = theme.tunnel_signal(daemon.reachable, daemon.status.state);

        let ip_label = resolve_header_ip(&daemon.status, state.user_location.as_ref());

        let tag_label: Option<&'static str> = if !daemon.reachable {
            Some("OFFLINE")
        } else {
            match daemon.status.state {
                TunnelState::Protected => None,
                TunnelState::Connecting => Some("SYNC"),
                TunnelState::KillswitchLocked => Some("LOCKED"),
                TunnelState::Disconnected => Some("ISP"),
            }
        };

        let left_slot: AnyElement = if route == Route::Home {
            let mark_color = if is_locked {
                theme.danger
            } else {
                theme.accent
            };
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .child(hadal_mark(28.0, mark_color))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .font_family(FONT_DISPLAY)
                                .text_size(px(19.5))
                                .line_height(px(22.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.ink)
                                .child("Hadal"),
                        )
                        .child(
                            div()
                                .mt(px(2.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.5))
                                .child(
                                    div()
                                        .size(px(7.0))
                                        .rounded_full()
                                        .bg(dot_col)
                                        .flex_none(),
                                )
                                .child(
                                    div()
                                        .font_family(FONT_MONO)
                                        .text_size(px(12.0))
                                        .line_height(px(15.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted)
                                        .truncate()
                                        .child(ip_label),
                                )
                                .when_some(ping, |el, ms| {
                                    let path = if daemon.status.state == TunnelState::Protected {
                                        "VPN"
                                    } else {
                                        "Direct"
                                    };
                                    el.child(
                                        div()
                                            .id("home-live-ping")
                                            .debug_selector(|| "home-live-ping".into())
                                            .tooltip(tooltip::hint(theme, format!("{path} ping to {}", latency::HOST)))
                                            .flex_none()
                                            .font_family(FONT_MONO)
                                            .text_size(px(12.0))
                                            .line_height(px(15.0))
                                            .text_color(theme.muted)
                                            .child(format!("· {ms:.0} ms")),
                                    )
                                })
                                .when_some(tag_label, |el, tag| {
                                    el.child(
                                        div()
                                            .px(px(5.5))
                                            .py(px(1.5))
                                            .rounded(px(5.0))
                                            .bg(pill_bg)
                                            .font_family(FONT_MONO)
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pill_fg)
                                            .child(tag),
                                    )
                                }),
                        ),
                )
                .into_any_element()
        } else {
            let title = match route {
                Route::Home => "Hadal",
                Route::Gaming => "Gaming Boost",
                Route::Settings => "Settings",
                Route::SplitTunnel => "Split Tunneling",
                Route::AddApp => "Add Application",
                Route::About => "About & Licenses",
            };
            let st_back = self.store.clone();
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .child(icon_btn(
                    theme,
                    "top-back-btn",
                    "left",
                    32.0,
                    16.0,
                    theme.ink,
                    Some(theme.panel),
                    theme.soft,
                    move |_, _, cx| {
                        st_back.update(cx, |s, cx| {
                            s.pop_route(cx);
                        });
                    },
                ))
                .child(
                    div()
                        .font_family(FONT_DISPLAY)
                        .text_size(px(19.0))
                        .line_height(px(23.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.ink)
                        .truncate()
                        .child(title),
                )
                .into_any_element()
        };

        let st_gaming = self.store.clone();
        let st_settings = self.store.clone();
        let on_gaming = route == Route::Gaming;
        let on_settings = matches!(
            route,
            Route::Settings | Route::SplitTunnel | Route::AddApp | Route::About
        );
        let update_available = state.update_available();

        div()
            .w_full()
            .h(px(58.0))
            .pl(px(14.0))
            .pr(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .flex_none()
            .on_mouse_down(MouseButton::Left, |_, window, _| {
                window.start_window_move();
            })
            .child(left_slot)
            .when(route == Route::Home, |bar| {
                bar.child(icon_btn(
                    theme,
                    "top-gaming-btn",
                    "gamepad-2",
                    34.0,
                    16.0,
                    if on_gaming { theme.on_accent } else { theme.accent },
                    Some(if on_gaming { theme.accent } else { theme.panel }),
                    theme.soft,
                    move |_, _, cx| {
                        st_gaming.update(cx, |s, cx| s.open_route(Route::Gaming, cx));
                    },
                ))
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .child(icon_btn(
                            theme,
                            "top-settings-btn",
                            "settings",
                            34.0,
                            16.0,
                            if on_settings { theme.on_accent } else { theme.ink },
                            Some(if on_settings { theme.accent } else { theme.panel }),
                            theme.soft,
                            move |_, _, cx| {
                                st_settings.update(cx, |s, cx| s.open_route(Route::Settings, cx));
                            },
                        ))
                        .when(update_available && !on_settings, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .top(px(2.0))
                                    .right(px(2.0))
                                    .size(px(8.0))
                                    .rounded_full()
                                    .bg(theme.accent)
                                    .border_1()
                                    .border_color(theme.surface),
                            )
                        }),
                )
            })
            .child(icon_btn(
                theme,
                "top-minimize-btn",
                "minus",
                34.0,
                16.0,
                theme.muted,
                Some(theme.panel),
                theme.soft,
                move |_, window, cx| {
                    if cx.has_global::<WindowController>() {
                        WindowController::close_current(window, cx);
                    }
                },
            ))
            .into_any_element()
    }
}

impl Render for HadalAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_inputs(window, cx);

        let (theme, logged_in, route, toast) = {
            let s = self.store.read(cx);
            (s.theme(), s.logged_in, s.current_route(), s.toast.clone())
        };

        let confirmation = self.store.read(cx).confirmation;
        if confirmation.is_some()
            || self.middle_scroll.as_ref().is_some_and(|s| {
                logged_in != Some(true) || !s.valid(route)
            })
        {
            self.middle_scroll = None;
        }
        if confirmation.is_some() && !self.focus_handle.is_focused(window) {
            self.focus_handle.focus(window, cx);
        }
        let input_bounds = self.input_bounds.clone();
        let root_shell = div()
            .on_children_prepainted(move |children, window, _| {
                // The first child covers the popover, excluding any client frame.
                let bounds = children.first().copied().filter(|_| theme.is_slipstream());
                if input_bounds.replace(bounds) != bounds {
                    let region = bounds.map(slipstream::input_region);
                    window.set_input_region(region.as_deref());
                }
            })
            .id("hadal-popover-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .when(theme.is_slipstream() && logged_in != Some(true), |root| {
                root.child(slipstream::window_backdrop(theme.surface))
            })
            .when(!theme.is_slipstream(), |root| {
                root.rounded(theme.radius(22.0))
                    .bg(theme.surface)
                    .border_1()
                    .border_color(theme.frame)
            })
            .overflow_hidden()
            .font_family(theme.font())
            .text_size(px(14.0))
            .text_color(theme.ink)
            .flex()
            .flex_col()
            .relative();

        let body: AnyElement = match logged_in {
            None => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .child(hadal_mark(48.0, theme.accent))
                .child(
                    div()
                        .font_family(theme.font())
                        .text_size(px(20.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.ink)
                        .child("Hadal VPN"),
                )
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(12.5))
                        .text_color(theme.muted)
                        .child("Connecting to daemon…"),
                )
                .into_any_element(),
            Some(false) => auth::render_auth_view(&self.store, &theme, cx),
            Some(true) => {
                let content = match route {
                    Route::Home if theme.is_slipstream() => {
                        slipstream::home(&self.store, &theme, &self.inputs, window, cx)
                    }
                    Route::Home => {
                        home::render_home_view(&self.store, &theme, &self.inputs, window, cx)
                    }
                    Route::Gaming => {
                        gaming::render_gaming_view(&self.store, &theme, &self.inputs, window, cx)
                    }
                    Route::Settings => settings::render_settings_view(
                        &self.store,
                        &theme,
                        &self.inputs,
                        window,
                        cx,
                    ),
                    Route::SplitTunnel => {
                        split_tunnel::render_split_tunnel_view(&self.store, &theme, cx)
                    }
                    Route::AddApp => split_tunnel::render_add_app_view(
                        &self.store,
                        &theme,
                        &self.inputs,
                        window,
                        cx,
                    ),
                    Route::About => about::render_about_view(&self.store, &theme, cx),
                };

                if theme.is_slipstream() {
                    slipstream::shell(&self.store, &theme, route, content, window, cx)
                } else {
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .flex_col()
                        .child(self.render_top_bar(&theme, window, cx))
                        .child(motion::reveal(("route", route as usize), content))
                        .into_any_element()
                }
            }
        };

        let game_dropdown = if logged_in == Some(true) && route == Route::Gaming {
            let picker_open = self.store.read(cx).game_picker_open;
            let raw_t = self.game_picker_motion.advance(
                picker_open,
                if picker_open { 200 } else { 130 },
                window,
                cx,
            );
            let progress = gpui::ease_in_out(raw_t);
            gaming::render_game_picker_overlay(
                &self.store,
                &theme,
                &self.inputs,
                picker_open,
                progress,
                cx,
            )
        } else {
            self.game_picker_motion = motion::Transition::default();
            None
        };

        root_shell
            .child(body)
            .when_some(game_dropdown, |el, overlay| el.child(overlay))
            .when_some(toast, |el, notice| {
                let st_dismiss = self.store.clone();
                // Keep Home actions reachable even during connection errors.
                let above_list = route == Route::Home && !theme.is_slipstream();
                let (bg, fg) = if notice.is_error {
                    (theme.danger_bg, theme.danger)
                } else {
                    (theme.ink, theme.surface)
                };
                el.child(
                    div()
                        .absolute()
                        .left(px(14.0))
                        .right(px(14.0))
                        .child(
                            div()
                                .id("hadal-toast")
                                .w_full()
                                .px(px(13.0))
                                .py(px(9.0))
                                .rounded(theme.radius(14.0))
                                .bg(bg)
                                .border_1()
                                .border_color(if notice.is_error {
                                    theme.danger.opacity(0.35)
                                } else {
                                    theme.line.opacity(0.4)
                                })
                                .when(!theme.is_slipstream(), |el| el.shadow_md())
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(notice.message),
                                )
                                .child(icon_btn(
                                    &theme,
                                    "toast-close",
                                    "close",
                                    24.0,
                                    13.0,
                                    fg,
                                    None,
                                    theme.hover,
                                    move |_, _, cx| {
                                        st_dismiss.update(cx, HadalStore::dismiss_toast);
                                    },
                                )),
                        )
                        .with_animation("hadal-toast-enter", motion::entrance(210), move |el, t| {
                            let inset = px(12.0 - 10.0 * (1.0 - t));
                            if above_list {
                                el.opacity(t).top(px(58.) + inset)
                            } else {
                                el.opacity(t).bottom(inset)
                            }
                        }),
                )
            })
            .when_some(self.middle_scroll.as_ref(), |el, scroll| {
                el.child(scroll.overlay(&theme, cx))
            })
            .when_some(confirmation, |el, change| {
                el.child(confirmation::dialog(change, self.store.read(cx), &theme, cx))
            })
    }
}

// ── Shared Material 3 Expressive Primitives (inspired by LightNote) ─────────────────────────

pub fn hadal_icon(name: &'static str, size_px: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size_px))
        .flex_none()
        .text_color(color)
}

/// Continuously rotating icon for active sync / refresh states.
pub fn spinning_icon(
    id: impl Into<ElementId>,
    name: &'static str,
    size_px: f32,
    color: Hsla,
    spinning: bool,
) -> AnyElement {
    let icon = svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size_px))
        .flex_none()
        .text_color(color);
    if spinning {
        icon.with_animation(
            id,
            Animation::new(Duration::from_millis(850)).repeat(),
            |el, t| el.with_transformation(Transformation::rotate(radians(TAU * t))),
        )
        .into_any_element()
    } else {
        icon.into_any_element()
    }
}

pub fn hadal_mark(size_px: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path("icons/hadal-mark.svg")
        .size(px(size_px))
        .flex_none()
        .text_color(color)
}

/// Full-color 3×2 country flag rendered through `gpui::img()` (`resvg`) with crisp fallback.
pub fn flag_badge(code: Option<&str>, width_px: f32, height_px: f32, theme: &HadalTheme) -> AnyElement {
    if let Some(norm) = normalize_flag_code(code)
        && flag_svg_bytes(&norm).is_some()
    {
        return div()
            .w(px(width_px))
            .h(px(height_px))
            .rounded(theme.radius(4.5))
            .overflow_hidden()
            .flex_none()
            .bg(theme.soft)
            .child(
                img(SharedString::from(format!("flags/{norm}.svg")))
                    .w(px(width_px))
                    .h(px(height_px))
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }

    div()
        .w(px(width_px))
        .h(px(height_px))
        .rounded(theme.radius(4.5))
        .bg(theme.soft)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(hadal_icon("globe", (height_px * 0.72).max(11.0), theme.muted))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn icon_btn(
    theme: &HadalTheme,
    id: impl Into<ElementId>,
    icon: &'static str,
    btn_size: f32,
    icon_size: f32,
    fg: Hsla,
    bg: Option<Hsla>,
    hover_bg: Hsla,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    icon_btn_spinning(theme, id, icon, btn_size, icon_size, fg, bg, hover_bg, false, on_click)
}

#[allow(clippy::too_many_arguments)]
pub fn icon_btn_spinning(
    theme: &HadalTheme,
    id: impl Into<ElementId>,
    icon: &'static str,
    btn_size: f32,
    icon_size: f32,
    fg: Hsla,
    bg: Option<Hsla>,
    hover_bg: Hsla,
    spinning: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let id = id.into();
    let spin_id = (id.clone(), "spin");
    let hint = match icon {
        "gamepad-2" => Some("Gaming Boost"),
        "settings" => Some("Settings"),
        "minus" => Some("Hide window"),
        "left" => Some("Go back"),
        "sync" => Some("Refresh"),
        _ => None,
    };
    let btn = div()
        .id(id)
        .when_some(hint, |el, text| el.tooltip(tooltip::hint(theme, text)))
        .w(px(btn_size))
        .h(px(btn_size))
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(on_click);
    let glyph = spinning_icon(spin_id, icon, icon_size, fg, spinning);
    if theme.is_slipstream() {
        let minimize = icon == "minus";
        let bg = bg.or_else(|| minimize.then_some(theme.panel));
        return btn
            .relative()
            .group("slipstream-icon")
            .when_some(bg, |el, color| el.child(slipstream::angled(color, None, 0.14)))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(0.)
                    .group_hover("slipstream-icon", |s| s.opacity(1.))
                    .child(slipstream::angled(hover_bg, None, 0.14)),
            )
            .active(|s| s.top(px(1.0)))
            .child(if minimize {
                div().w(px(12.0)).h(px(3.0)).bg(theme.ink).into_any_element()
            } else {
                glyph.into_any_element()
            })
            .into_any_element();
    }
    let btn = btn
        .when_some(bg, |el, c| el.bg(c))
        .hover(move |s| s.bg(hover_bg))
        .child(glyph);
    motion::ExpressiveButton::circle(btn, btn_size).into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn pill_btn(
    theme: &HadalTheme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<&'static str>,
    height: f32,
    bg: Hsla,
    fg: Hsla,
    border: Option<Hsla>,
    hover_bg: Hsla,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    pill_btn_with_icon_color(
        theme, id, label, icon, fg, height, bg, fg, border, hover_bg, disabled, on_click,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn pill_btn_with_icon_color(
    theme: &HadalTheme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<&'static str>,
    icon_color: Hsla,
    height: f32,
    bg: Hsla,
    fg: Hsla,
    border: Option<Hsla>,
    hover_bg: Hsla,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    if theme.is_slipstream() {
        return slipstream::button(id, label, height, bg, fg, hover_bg, disabled, on_click);
    }
    let base = div()
        .id(id)
        .h(px(height))
        .px(px(14.0))
        .bg(bg)
        .when_some(border, |el, b| el.border_1().border_color(b))
        .text_color(fg)
        .font_family(FONT_DISPLAY)
        .text_size(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .when_some(icon, |el, ico| el.child(hadal_icon(ico, 15.0, icon_color)))
        .child(label.into());

    if disabled {
        return base
            .rounded_full()
            .opacity(0.5)
            .into_any_element();
    }

    let interactive = base
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(on_click);
    motion::ExpressiveButton::pill(interactive, height).into_any_element()
}

/// Spring-morphed rotating chevron (lifted from LightNote).
pub fn menu_chevron(id: impl Into<ElementId>, open: bool, color: Hsla) -> impl IntoElement {
    svg()
        .path("icons/down.svg")
        .size(px(15.0))
        .flex_none()
        .text_color(color)
        .with_spring(
            id,
            SpringAnimation::new(SpringConfig::new(1024.0, 64.0, 1.0)).to(open),
            |icon, phase| icon.with_transformation(Transformation::rotate(radians(std::f32::consts::PI * phase.0))),
        )
}

/// Material 3 Expressive spring toggle switch (exact LightNote `orbit_switch` pattern).
pub fn m3_switch(
    id: impl Into<ElementId>,
    is_on: bool,
    danger_tone: bool,
    theme: &HadalTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    switch(id, is_on, danger_tone, theme, None, on_click)
}

fn switch(
    id: impl Into<ElementId>,
    is_on: bool,
    danger_tone: bool,
    theme: &HadalTheme,
    disabled_hint: Option<&'static str>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let square = theme.is_slipstream();
    let (soft, muted) = (theme.soft, theme.muted);
    let (active_bg, active_fg) = if danger_tone {
        (theme.danger, theme.on_danger)
    } else {
        (theme.accent, theme.on_accent)
    };
    let id = id.into();
    div()
        .id(id.clone())
        .debug_selector(|| id.to_string())
        .group("m3-switch")
        .w(px(46.0))
        .h(px(if square { 24.0 } else { 28.0 }))
        .rounded(theme.radius(14.0))
        .border_2()
        .flex()
        .items_center()
        .flex_none()
        .when_some(disabled_hint, |el, hint| {
            el.opacity(0.45).tooltip(tooltip::hint(theme, hint))
        })
        .when(disabled_hint.is_none(), |el| {
            el.cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(on_click)
        })
        .with_spring(
            id,
            SpringAnimation::new(if square {
                SpringConfig::new(560.0, 30.0, 1.0)
            } else {
                SpringConfig::new(1024.0, 64.0, 1.0)
            })
            .to(is_on),
            move |track, phase| {
                if square {
                    return track
                        .bg(phase.interpolate(muted.opacity(0.35), active_bg))
                        .border_color(phase.interpolate(muted.opacity(0.35), active_bg))
                        .child(
                            div()
                                .relative()
                                .left(px(1.0 + 22.0 * phase.0))
                                .size(px(18.0))
                                .bg(gpui::white()),
                        );
                }
                let center = px(12.0 + 18.0 * phase.0);
                let radius = px(7.0 + 3.5 * phase.0);
                track
                    .bg(phase.interpolate(soft, active_bg))
                    .border_color(phase.interpolate(muted, active_bg))
                    .child(
                        div()
                            .id("thumb")
                            .relative()
                            .left(center - radius)
                            .size(radius * 2.0)
                            .rounded_full()
                            .bg(phase.interpolate(muted, active_fg))
                            .when(disabled_hint.is_none(), |el| {
                                el.group_hover("m3-switch", move |s| {
                                    s.left(center - radius - px(1.0))
                                        .size(radius * 2.0 + px(2.0))
                                })
                                .group_active("m3-switch", move |s| {
                                    s.left(center - px(12.0)).size(px(24.0))
                                })
                            }),
                    )
            },
        )
        .into_any_element()
}

/// Material 3 Expressive rounded text field (matching LightNote's `orbit_text_field`).
pub fn m3_text_field(
    input: &Entity<InputState>,
    leading_icon: Option<&'static str>,
    height: f32,
    theme: &HadalTheme,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    div()
        .w_full()
        .h(px(height))
        .px(px(12.0))
        .rounded(theme.radius(14.0))
        .bg(theme.panel)
        .border_1()
        .border_color(if focused { theme.accent } else { theme.line })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .when_some(leading_icon, |el, ico| {
            el.child(hadal_icon(
                ico,
                15.0,
                if focused { theme.accent } else { theme.muted },
            ))
        })
        .child(
            div().flex_1().min_w_0().child(
                Input::new(input)
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false)
                    .cleanable(false)
                    .px_0()
                    .py_0()
                    .text_size(px(if theme.is_slipstream() { 16. } else { 14. }))
                    .text_color(theme.ink),
            ),
        )
        .into_any_element()
}

/// Material 3 Expressive grouped settings section (label + rounded tonal surface).
pub fn settings_section(label: &'static str, body: Div, theme: &HadalTheme) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .pl(px(6.0))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted)
                .child(label),
        )
        .child(body)
}

pub fn settings_segment(theme: &HadalTheme) -> Div {
    div()
        .w_full()
        .rounded(theme.radius(18.0))
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line.opacity(0.65))
        .overflow_hidden()
        .flex()
        .flex_col()
}

fn switch_group(theme: &HadalTheme) -> Div {
    if theme.is_slipstream() {
        div().w_full().flex().flex_col().gap(px(6.))
    } else {
        settings_segment(theme)
    }
}

pub fn setting_row(
    icon: Option<&'static str>,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    control: AnyElement,
    divider: bool,
    theme: &HadalTheme,
) -> Div {
    let description = description.into();
    div()
        .w_full()
        .px(px(13.0))
        .py(px(11.0))
        .relative()
        .when(theme.is_slipstream(), |el| {
            el.child(slipstream::angled(theme.panel, None, 0.105))
        })
        .when(divider && !theme.is_slipstream(), |el| {
            el.border_t_1().border_color(theme.line.opacity(0.65))
        })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .when_some(icon.filter(|_| !theme.is_slipstream()), |el, ico| {
            el.child(
                div()
                    .w(px(30.0))
                    .h(px(30.0))
                    .rounded(theme.radius(10.0))
                    .bg(theme.soft)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(hadal_icon(ico, 15.0, theme.accent)),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.5))
                .child(
                    div()
                        .text_size(px(if theme.is_slipstream() { 17.0 } else { 14.5 }))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink)
                        .truncate()
                        .child(title.into()),
                )
                .when(!description.is_empty(), |row| {
                    row.child(
                        div()
                            .text_size(px(if theme.is_slipstream() { 14.0 } else { 12.5 }))
                            .line_height(px(16.5))
                            .text_color(theme.muted)
                            .child(description),
                    )
                }),
        )
        .child(control)
}

/// Material 3 Expressive two-wave indeterminate progress indicator (lifted directly from LightNote).
pub fn m3e_wavy_progress_bar(theme: &HadalTheme) -> AnyElement {
    let accent = theme.accent;
    let track = theme.soft;
    div()
        .w_full()
        .h(px(12.0))
        .with_animation(
            "hadal-m3e-wavy-scan",
            Animation::new(Duration::from_millis(1800)).repeat(),
            move |el, progress| {
                el.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), window, _| {
                            paint_m3e_wavy_progress(bounds, progress, accent, track, window);
                        },
                    )
                    .size_full(),
                )
            },
        )
        .into_any_element()
}

fn m3_ease_standard(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn paint_m3e_wavy_progress(
    bounds: Bounds<Pixels>,
    progress: f32,
    accent: Hsla,
    track: Hsla,
    window: &mut Window,
) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 12.0 || h < 6.0 {
        return;
    }

    let stroke_w = 3.4_f32;
    let inset = stroke_w * 0.5 + 1.0;
    let left = f32::from(bounds.origin.x) + inset;
    let usable_w = (w - inset * 2.0).max(1.0);
    let mid_y = f32::from(bounds.origin.y) + h * 0.5;
    let gap = 6.0_f32;
    let wavelength = 24.0_f32;
    let amplitude = (h * 0.5 - stroke_w * 0.5 - 1.0).clamp(2.0, 3.4);
    let phase = progress * TAU * 3.0;

    let make_pb = || {
        PathBuilder::stroke(px(stroke_w)).with_style(PathStyle::Stroke(StrokeOptions {
            line_width: stroke_w,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        }))
    };

    let first_head = m3_ease_standard(progress / 0.62);
    let first_tail = m3_ease_standard((progress - 0.18) / 0.58);
    let second_head = m3_ease_standard((progress - 0.54) / 0.44);
    let second_tail = m3_ease_standard((progress - 0.70) / 0.30);

    let mut active_ranges: Vec<(f32, f32)> = Vec::with_capacity(2);
    if first_head - first_tail > 0.02 {
        active_ranges.push((left + first_tail * usable_w, left + first_head * usable_w));
    }
    if second_head - second_tail > 0.02 {
        active_ranges.push((left + second_tail * usable_w, left + second_head * usable_w));
    }
    active_ranges.sort_by(|a, b| a.0.total_cmp(&b.0));

    let right = left + usable_w;
    let mut cursor = left;
    for &(seg_start, seg_end) in &active_ranges {
        let track_end = (seg_start - gap).min(right);
        if track_end - cursor > 2.0 {
            let mut pb = make_pb();
            pb.move_to(point(px(cursor), px(mid_y)));
            pb.line_to(point(px(track_end), px(mid_y)));
            if let Ok(path) = pb.build() {
                window.paint_path(path, track);
            }
        }
        cursor = (seg_end + gap).max(cursor);
    }
    if right - cursor > 2.0 {
        let mut pb = make_pb();
        pb.move_to(point(px(cursor), px(mid_y)));
        pb.line_to(point(px(right), px(mid_y)));
        if let Ok(path) = pb.build() {
            window.paint_path(path, track);
        }
    }

    for (seg_start, seg_end) in active_ranges {
        let seg_len = seg_end - seg_start;
        if seg_len < 2.0 {
            continue;
        }
        let steps = ((seg_len / 2.2).ceil() as usize).clamp(8, 220);
        let mut pb = make_pb();
        for i in 0..=steps {
            let frac = i as f32 / steps as f32;
            let x = seg_start + frac * seg_len;
            let edge_fade = (frac.min(1.0 - frac) * 6.0).clamp(0.0, 1.0);
            let y = mid_y + amplitude * edge_fade * (((x - left) / wavelength) * TAU - phase).sin();
            if i == 0 {
                pb.move_to(point(px(x), px(y)));
            } else {
                pb.line_to(point(px(x), px(y)));
            }
        }
        if let Ok(path) = pb.build() {
            window.paint_path(path, accent);
        }
    }
}

fn extract_endpoint_ip(endpoint: Option<&str>) -> Option<&str> {
    let ep = endpoint?.trim();
    if ep.is_empty() {
        return None;
    }
    if let Some(rest) = ep.strip_prefix('[') {
        return rest.split(']').next().filter(|s| !s.is_empty());
    }
    if let Some((host, port)) = ep.rsplit_once(':')
        && port.chars().all(|c| c.is_ascii_digit())
        && !host.is_empty()
    {
        return Some(host);
    }
    Some(ep)
}

fn resolve_header_ip(status: &DaemonStatus, user_location: Option<&UserLocation>) -> String {
    match status.state {
        TunnelState::Protected => user_location
            .filter(|l| l.secured && !l.ip.trim().is_empty())
            .map(|l| l.ip.clone())
            .or_else(|| extract_endpoint_ip(status.endpoint.as_deref()).map(ToString::to_string))
            .unwrap_or_else(|| "Secured".to_string()),
        TunnelState::KillswitchLocked => "0.0.0.0".to_string(),
        TunnelState::Connecting | TunnelState::Disconnected => user_location
            .filter(|l| !l.secured && !l.ip.trim().is_empty())
            .map(|l| l.ip.clone())
            .unwrap_or_else(|| "Locating…".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(ip: &str, secured: bool) -> UserLocation {
        UserLocation {
            ip: ip.to_string(),
            country: None,
            country_code: None,
            city: None,
            region: None,
            isp: None,
            secured,
        }
    }

    #[test]
    fn protected_header_ip_prefers_secured_public_ip_over_tunnel_address() {
        let mut status = DaemonStatus {
            state: TunnelState::Protected,
            address: Some("10.14.0.2/16".to_string()),
            endpoint: Some("138.199.19.164:51820".to_string()),
            ..DaemonStatus::default()
        };
        assert_eq!(
            resolve_header_ip(&status, Some(&loc("185.220.10.5", true))),
            "185.220.10.5"
        );
        // Unsecured / split-tunnel / stale WAN location falls back to public server endpoint IP, never 10.14.0.2.
        assert_eq!(
            resolve_header_ip(&status, Some(&loc("84.112.1.2", false))),
            "138.199.19.164"
        );
        assert_eq!(resolve_header_ip(&status, None), "138.199.19.164");

        status.endpoint = None;
        assert_eq!(resolve_header_ip(&status, None), "Secured");
    }

    #[test]
    fn disconnected_and_locked_header_ip_behave_cleanly() {
        let mut status = DaemonStatus::default();
        assert_eq!(
            resolve_header_ip(&status, Some(&loc("84.112.1.2", false))),
            "84.112.1.2"
        );
        // Stale VPN IP is never shown as ISP IP after disconnect.
        assert_eq!(
            resolve_header_ip(&status, Some(&loc("185.220.10.5", true))),
            "Locating…"
        );

        status.state = TunnelState::KillswitchLocked;
        assert_eq!(
            resolve_header_ip(&status, Some(&loc("84.112.1.2", false))),
            "0.0.0.0"
        );
    }
}
