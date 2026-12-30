use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::{
    App, AppContext, Bounds, Entity, Global, Pixels, Point, Size, Styled, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowHandle, WindowKind,
    WindowOptions, px, size,
};
use gpui_component::Root;

use crate::hyprland::{
    POPOVER_APP_ID, POPOVER_H, POPOVER_W, compute_tray_placement, install_popover_rule,
    is_hyprland, snap_popover_window_async,
};
use crate::store::HadalStore;
use crate::views::HadalAppView;

pub const POPOVER_WIDTH: f32 = POPOVER_W as f32;
pub const POPOVER_HEIGHT: f32 = POPOVER_H as f32;

fn popover_size() -> Size<Pixels> {
    size(px(POPOVER_WIDTH), px(POPOVER_HEIGHT))
}

/// Let the active skin paint the entire silhouette, including transparent corners.
pub fn popover_root(
    view: Entity<HadalAppView>,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<Root>,
) -> Root {
    // Some compositors send resize events even for non-resizable surfaces.
    let hyprland = is_hyprland();
    let mut _correction = None;
    cx.observe_window_bounds(window, move |_, window, cx| {
        if window.viewport_size() != popover_size() {
            window.resize(popover_size());
            if hyprland {
                // Debounce drag events and cancel pending work on close.
                let delay = cx
                    .background_executor()
                    .timer(std::time::Duration::from_millis(40));
                _correction = Some(cx.background_executor().spawn(async move {
                    delay.await;
                    crate::hyprland::restore_popover_size();
                }));
            }
        }
    })
    .detach();
    Root::new(view, window, cx).bg(gpui::transparent_black())
}

/// Global single-window controller for Hadal VPN's native GPUI tray popover.
pub struct WindowController {
    pub store: Entity<HadalStore>,
    active_window: Option<WindowHandle<Root>>,
    transition_seq: u64,
    remembered_tray_pos: Option<(i32, i32)>,
}

impl std::fmt::Debug for WindowController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowController")
            .field("has_window", &self.active_window.is_some())
            .field("transition_seq", &self.transition_seq)
            .finish_non_exhaustive()
    }
}

impl Global for WindowController {}

impl WindowController {
    pub fn init(store: Entity<HadalStore>, cx: &mut App) {
        cx.set_global(Self {
            store,
            active_window: None,
            transition_seq: 0,
            remembered_tray_pos: None,
        });
    }

    /// Closes the currently executing popover window immediately from inside a click/key handler.
    pub fn close_current(window: &mut gpui::Window, cx: &mut App) {
        window.remove_window();
        if cx.has_global::<Self>() {
            let ctrl = cx.global_mut::<Self>();
            ctrl.transition_seq = ctrl.transition_seq.wrapping_add(1);
            ctrl.active_window = None;
            ctrl.store.clone().update(cx, HadalStore::cancel_confirmation);
        }
    }

    fn has_open_window(cx: &App) -> bool {
        let ctrl = cx.global::<Self>();
        ctrl.active_window.is_some() && !cx.windows().is_empty()
    }

    pub fn toggle(from_tray: bool, cx: &mut App) {
        if Self::has_open_window(cx) {
            Self::hide(cx);
        } else {
            Self::show(from_tray, cx);
        }
    }

    pub fn hide(cx: &mut App) {
        if cx.has_global::<Self>() {
            let ctrl = cx.global_mut::<Self>();
            ctrl.transition_seq = ctrl.transition_seq.wrapping_add(1);
            ctrl.active_window = None;
            ctrl.store.clone().update(cx, HadalStore::cancel_confirmation);
        }
        cx.defer(|cx| {
            for handle in cx.windows() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    }

    pub fn show(from_tray: bool, cx: &mut App) {
        if let Some(handle) = cx.global::<Self>().active_window {
            let ok = handle
                .update(cx, |_, window, _| {
                    window.activate_window();
                })
                .is_ok();
            if ok {
                cx.activate(true);
                return;
            }
            cx.global_mut::<Self>().active_window = None;
        }

        let (store, my_seq, remembered_tray) = {
            let ctrl = cx.global_mut::<Self>();
            ctrl.transition_seq = ctrl.transition_seq.wrapping_add(1);
            ctrl.active_window = None;
            (
                ctrl.store.clone(),
                ctrl.transition_seq,
                ctrl.remembered_tray_pos,
            )
        };
        let tokio = store.read(cx).tokio.clone();

        // Capture exact tray click coordinates synchronously before yielding so fast pointer
        // motion right after clicking the tray icon never drifts placement (exact LightNote flow).
        let initial_placement = if is_hyprland() {
            let placement = compute_tray_placement(remembered_tray, from_tray);
            if let Some(p) = placement
                && let Some(click) = p.tray_click_pos
            {
                cx.global_mut::<Self>().remembered_tray_pos = Some(click);
            }
            placement
        } else {
            None
        };

        cx.spawn(async move |cx| {
            let should_continue = cx.update(|cx| {
                for handle in cx.windows() {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                cx.global::<Self>().transition_seq == my_seq
            });
            if !should_continue {
                return;
            }

            // On Hyprland, install Lua rules with the exact tray-anchored coordinates BEFORE map.
            let hypr_popover_pos = if is_hyprland() {
                if let Some(p) = initial_placement {
                    install_popover_rule(Some(p.pos));
                    Some(p.pos)
                } else {
                    install_popover_rule(None);
                    None
                }
            } else {
                None
            };

            let opts = cx.update(|cx| popover_window_options(cx));
            let store_primary = store.clone();
            let first = cx
                .open_window(opts, move |window, cx| {
                    register_close_hook(window, cx);
                    let view = cx.new(|cx| HadalAppView::new(store_primary, window, cx));
                    cx.new(|cx| popover_root(view, window, cx))
                })
                .await;

            let opened = match first {
                Ok(handle) => Ok(handle),
                Err(err) => {
                    tracing::debug!("primary popover surface unavailable ({err}); using fallback");
                    let fallback = cx.update(|cx| popover_fallback_options(cx));
                    cx.open_window(fallback, move |window, cx| {
                        register_close_hook(window, cx);
                        let view = cx.new(|cx| HadalAppView::new(store, window, cx));
                        cx.new(|cx| popover_root(view, window, cx))
                    })
                    .await
                }
            };

            match opened {
                Ok(handle) => {
                    let committed = cx.update(|cx| {
                        let ctrl = cx.global_mut::<Self>();
                        if ctrl.transition_seq != my_seq {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                            return false;
                        }
                        ctrl.active_window = Some(handle);
                        cx.activate(true);
                        true
                    });
                    if committed
                        && is_hyprland()
                        && let Some(pos) = hypr_popover_pos
                    {
                        snap_popover_window_async(pos, &tokio);
                    }
                }
                Err(err) => {
                    tracing::error!("failed to open Hadal popover window: {err}");
                }
            }
        })
        .detach();
    }
}

fn register_close_hook(window: &mut gpui::Window, cx: &App) {
    window.on_window_should_close(cx, |window, cx| {
        if cx.has_global::<WindowController>() {
            let ctrl = cx.global_mut::<WindowController>();
            if ctrl
                .active_window
                .is_some_and(|h| h.window_id() == window.window_handle().window_id())
            {
                ctrl.active_window = None;
                ctrl.store.clone().update(cx, HadalStore::cancel_confirmation);
            }
        }
        true
    });
}

fn use_normal_window() -> bool {
    is_hyprland()
        || std::env::var_os("HADAL_NORMAL_WINDOW")
            .is_some_and(|v| v == "1" || v == "true")
}

fn popover_window_options(cx: &App) -> WindowOptions {
    let _ = cx;
    if use_normal_window() {
        return WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                Point::default(),
                popover_size(),
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Hadal VPN".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_movable: true,
            is_resizable: false,
            window_min_size: Some(popover_size()),
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some(POPOVER_APP_ID.to_owned()),
            // Compositor suppresses decorations via window rules. Skip GPUI’s client frame.
            window_decorations: Some(WindowDecorations::Server),
            ..WindowOptions::default()
        };
    }

    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Point::default(),
            popover_size(),
        ))),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: POPOVER_APP_ID.to_owned(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::RIGHT,
            exclusive_zone: None,
            exclusive_edge: None,
            margin: Some((px(12.0), px(12.0), px(0.0), px(12.0))),
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
        }),
        is_movable: false,
        is_resizable: false,
        window_min_size: Some(popover_size()),
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some(POPOVER_APP_ID.to_owned()),
        window_decorations: Some(WindowDecorations::Client),
        ..WindowOptions::default()
    }
}

fn popover_fallback_options(cx: &App) -> WindowOptions {
    let win_size = popover_size();
    let bounds = compute_fallback_tray_bounds(win_size, cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        window_min_size: Some(popover_size()),
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some(POPOVER_APP_ID.to_owned()),
        window_decorations: Some(WindowDecorations::Client),
        ..WindowOptions::default()
    }
}

fn compute_fallback_tray_bounds(win_size: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    if let Some(display) = cx.primary_display() {
        let full = display.bounds();
        let vis = display.visible_bounds();
        let gap = px(12.0);
        let right_x = (vis.right() - win_size.width - gap).max(vis.left() + gap);
        let left_x = vis.left() + gap;
        let top_y = vis.top() + gap;
        let bottom_y = (vis.bottom() - win_size.height - gap).max(vis.top() + gap);

        let top_bar = vis.top() > full.top() && vis.bottom() == full.bottom();
        let left_bar = vis.left() > full.left() && vis.right() == full.right();

        let (x, y) = if top_bar {
            (right_x, top_y)
        } else if left_bar {
            (left_x, bottom_y)
        } else {
            (right_x, bottom_y)
        };
        Bounds::new(Point::new(x, y), win_size)
    } else {
        Bounds::new(Point::new(px(40.0), px(40.0)), win_size)
    }
}
