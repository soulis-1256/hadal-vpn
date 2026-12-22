use std::sync::Arc;
use std::time::Duration;

use gpui::{App, Global, Hsla, Image, ImageFormat, MenuItem, Rgba, actions};
use gpui_tray::{Icon, Tray};
use hadal_core::{DaemonStatus, TunnelState};
use tokio::sync::mpsc::UnboundedSender;

use crate::assets::HADAL_SQUID_PATHS;
use crate::backend::{BoxFuture, TrayUpdater, WindowPresenter};
use crate::notifications::SniWatcherChecker;
use crate::state::AppController;
use crate::store::AsyncUiEvent;
use crate::theme::HadalTheme;

actions!(
    hadal_tray,
    [
        TrayToggle,
        TrayQuickConnect,
        TrayGamingConnect,
        TrayDisconnect,
        TrayQuit,
    ]
);

/// Resolved color and opacity for the live-tinted Hadal squid tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayIconStyle {
    pub color_rgb: (u8, u8, u8),
    pub opacity_pct: u8,
}

fn hsla_to_rgb_u8(color: Hsla) -> (u8, u8, u8) {
    let rgba: Rgba = color.into();
    (
        (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// Maps the current [`TunnelState`] and active [`HadalTheme`] (Dark, Light, or live Dux / Matugen)
/// to the tray squid tint and opacity:
/// - `Protected`: full theme accent color (`100%` opacity)
/// - `Connecting`: theme accent color (`72%` opacity)
/// - `KillswitchLocked`: theme danger / Matugen error color (`100%` opacity)
/// - `Disconnected`: theme foreground ink (`40%` opacity)
#[must_use]
pub fn tray_icon_style(state: TunnelState, theme: &HadalTheme) -> TrayIconStyle {
    match state {
        TunnelState::Protected => TrayIconStyle {
            color_rgb: hsla_to_rgb_u8(theme.accent),
            opacity_pct: 100,
        },
        TunnelState::Connecting => TrayIconStyle {
            color_rgb: hsla_to_rgb_u8(theme.accent),
            opacity_pct: 72,
        },
        TunnelState::KillswitchLocked => TrayIconStyle {
            color_rgb: hsla_to_rgb_u8(theme.danger),
            opacity_pct: 100,
        },
        TunnelState::Disconnected => TrayIconStyle {
            color_rgb: hsla_to_rgb_u8(theme.ink),
            opacity_pct: 40,
        },
    }
}

/// Builds a 32×32 SVG document for the Hadal squid tinted to [`tray_icon_style`].
/// GPUI rasterizes SVGs at `SMOOTH_SVG_SCALE_FACTOR` (2×), producing a crisp 64×64 SNI pixmap.
#[must_use]
pub fn render_tray_squid_svg(state: TunnelState, theme: &HadalTheme) -> String {
    let style = tray_icon_style(state, theme);
    let (r, g, b) = style.color_rgb;
    let opacity = f32::from(style.opacity_pct) / 100.0;
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32" fill="#{r:02x}{g:02x}{b:02x}" fill-opacity="{opacity:.2}">{HADAL_SQUID_PATHS}</svg>"##
    )
}

/// Rasterizes the live-themed Hadal squid SVG via GPUI's native `resvg` pipeline into a tray [`Icon`].
pub fn render_tray_icon(
    state: TunnelState,
    theme: &HadalTheme,
    cx: &App,
) -> gpui_tray::Result<Icon> {
    let svg_bytes = render_tray_squid_svg(state, theme).into_bytes();
    let image = Image::from_bytes(ImageFormat::Svg, svg_bytes);
    Icon::from_gpui(&image, cx).build()
}

#[must_use]
pub fn format_tray_label(st: &DaemonStatus) -> String {
    match st.state {
        TunnelState::Protected => {
            let place = st
                .location
                .as_deref()
                .or(st.country.as_deref())
                .unwrap_or("Protected");
            format!("Protected · {place}")
        }
        TunnelState::Connecting => "Connecting tunnel…".to_string(),
        TunnelState::KillswitchLocked => "Killswitch Locked".to_string(),
        TunnelState::Disconnected => "Disconnected".to_string(),
    }
}

/// Global owner keeping the native `gpui-tray` icon alive for the process lifetime.
pub struct TrayHandle {
    tray: Tray,
    last_state: TunnelState,
    last_style: TrayIconStyle,
}

impl std::fmt::Debug for TrayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrayHandle")
            .field("last_state", &self.last_state)
            .field("last_style", &self.last_style)
            .finish_non_exhaustive()
    }
}

impl Global for TrayHandle {}

/// Builds and registers the native Linux `StatusNotifierItem` / `DBusMenu` tray icon.
pub fn install_tray(
    initial_state: TunnelState,
    initial_theme: &HadalTheme,
    cx: &mut App,
    menu_builder: impl Fn(&mut App) -> Vec<MenuItem> + 'static,
) -> bool {
    let style = tray_icon_style(initial_state, initial_theme);
    let icon = match render_tray_icon(initial_state, initial_theme, cx) {
        Ok(icon) => icon,
        Err(err) => {
            tracing::warn!("failed to rasterize Hadal tray icon: {err}");
            return false;
        }
    };

    match Tray::builder()
        .icon(icon)
        .title("Hadal VPN")
        .tooltip("Hadal VPN")
        .on_activate(TrayToggle)
        .menu(menu_builder)
        .build(cx)
    {
        Ok(tray) => {
            cx.set_global(TrayHandle {
                tray,
                last_state: initial_state,
                last_style: style,
            });
            true
        }
        Err(err) => {
            tracing::warn!("native system tray unavailable yet ({err})");
            false
        }
    }
}

fn sync_tray_appearance(
    state: TunnelState,
    theme: &HadalTheme,
    refresh_menu: bool,
    cx: &mut App,
) {
    if !cx.has_global::<TrayHandle>() {
        return;
    }
    let next_style = tray_icon_style(state, theme);
    let (tray, style_changed, state_changed) = {
        let handle = cx.global_mut::<TrayHandle>();
        let style_changed = handle.last_style != next_style;
        let state_changed = handle.last_state != state;
        handle.last_style = next_style;
        handle.last_state = state;
        (handle.tray.clone(), style_changed, state_changed)
    };
    if !style_changed && !refresh_menu && !state_changed {
        return;
    }
    let theme = *theme;
    cx.defer(move |cx| {
        if style_changed
            && let Ok(icon) = render_tray_icon(state, &theme, cx)
        {
            let _ = tray.set_icon(icon, cx);
        }
        if refresh_menu || state_changed {
            let _ = tray.refresh_menu(cx);
        }
    });
}

/// Updates the native tray squid icon and refreshes its context menu from the latest status.
pub fn sync_tray_status(st: &DaemonStatus, theme: &HadalTheme, cx: &mut App) {
    sync_tray_appearance(st.state, theme, true, cx);
}

/// Re-tints the native tray squid icon immediately when Dux / Matugen or Dark/Light theme changes.
pub fn sync_tray_theme(state: TunnelState, theme: &HadalTheme, cx: &mut App) {
    sync_tray_appearance(state, theme, false, cx);
}

/// `TrayUpdater` implementation forwarding daemon status updates to GPUI's main event loop.
pub struct GpuiTrayUpdater {
    tx: UnboundedSender<AsyncUiEvent>,
}

impl GpuiTrayUpdater {
    pub fn new(tx: UnboundedSender<AsyncUiEvent>) -> Self {
        Self { tx }
    }
}

impl TrayUpdater for GpuiTrayUpdater {
    fn update_status<'a>(&'a self, status: &'a DaemonStatus) -> BoxFuture<'a, ()> {
        let st = status.clone();
        Box::pin(async move {
            let _ = self.tx.send(AsyncUiEvent::TraySyncStatus(st));
        })
    }
}

/// Wait for `org.kde.StatusNotifierWatcher` during boot races and request tray registration
/// on the GPUI foreground loop once the desktop bar is up.
pub fn spawn_deferred_tray_registration(
    tokio: &tokio::runtime::Handle,
    tx: UnboundedSender<AsyncUiEvent>,
    checker: Arc<dyn SniWatcherChecker>,
) {
    tokio.spawn(async move {
        let _ = checker.wait_for_watcher(Duration::from_secs(30)).await;
        for _ in 0..20 {
            if tx.send(AsyncUiEvent::TryInstallDeferredTray).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
    });
}

/// Dispatch a tray menu action against the DI `AppController` and `WindowPresenter`.
pub async fn handle_tray_menu_action(
    id: &str,
    controller: &AppController,
    presenter: &dyn WindowPresenter,
) {
    match id {
        "toggle" => presenter.toggle_main_window(None),
        "quit" => presenter.exit_app(),
        "disconnect" => {
            let env = controller.fetch_envelope().await;
            let keep_killswitch = if env.reachable
                && env.status.state == TunnelState::KillswitchLocked
            {
                false
            } else {
                controller.get_settings().killswitch
            };
            let _ = controller.disconnect_tunnel(keep_killswitch).await;
        }
        "quick_connect" => {
            let _ = controller.quick_connect().await;
        }
        "gaming_connect" => {
            let _ = controller.gaming_quick_connect().await;
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::parse_dux_palette_bytes;

    fn rasterize_svg_rgba(svg: &str) -> (u32, u32, Vec<u8>) {
        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        let image = Image::from_bytes(ImageFormat::Svg, svg.as_bytes().to_vec());
        let rendered = image
            .to_image_data(renderer)
            .expect("squid SVG should rasterize via GPUI resvg");
        let size = rendered.size(0);
        let mut rgba = rendered
            .as_bytes(0)
            .expect("rendered frame bytes")
            .to_vec();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        (size.width.into(), size.height.into(), rgba)
    }

    #[test]
    fn tray_squid_rasterizes_cleanly_and_follows_matugen_palette() {
        let sample_dux = br##"{
            "mode": "dark",
            "colors": {
                "dark": {
                    "surface": "#1c1212",
                    "surface_container": "#291c1c",
                    "surface_container_high": "#332323",
                    "primary_container": "#5a1414",
                    "on_surface": "#f4e9e7",
                    "on_surface_variant": "#c9b3af",
                    "outline_variant": "#534341",
                    "primary": "#f44336",
                    "on_primary": "#1c1212",
                    "error": "#ff6b86",
                    "error_container": "#46202b",
                    "on_error": "#25060d"
                }
            }
        }"##;
        let (_, theme) = parse_dux_palette_bytes(sample_dux).expect("valid matugen palette");

        // Protected: full Matugen primary (#f44336) at 100% opacity, mirrored mantle + cutout eyes.
        let (w, h, rgba) = rasterize_svg_rgba(&render_tray_squid_svg(TunnelState::Protected, &theme));
        assert_eq!((w, h), (64, 64));
        // Top-left corner outside squid stays transparent.
        assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
        // Center mantle (x=32, y=18 in 64x64) is solid Matugen primary red.
        let mantle = ((18 * 64 + 32) * 4) as usize;
        assert_eq!(&rgba[mantle..mantle + 4], &[0xf4, 0x43, 0x36, 255]);
        // Left eye cutout (x=25, y=35 -> viewBox 12.5, 17.5) must be transparent (`evenodd`).
        let left_eye = ((35 * 64 + 25) * 4) as usize;
        assert_eq!(rgba[left_eye + 3], 0);
        // Mirrored right eye cutout (x=39, y=35 -> viewBox 19.5, 17.5) must also be transparent.
        let right_eye = ((35 * 64 + 39) * 4) as usize;
        assert_eq!(rgba[right_eye + 3], 0);

        // Disconnected: theme foreground ink (#f4e9e7) at ~40% opacity (allow ±2 from 8-bit premul roundtrip).
        let (_, _, disc) =
            rasterize_svg_rgba(&render_tray_squid_svg(TunnelState::Disconnected, &theme));
        assert!(disc[mantle].abs_diff(0xf4) <= 2, "r={}", disc[mantle]);
        assert!(disc[mantle + 1].abs_diff(0xe9) <= 2, "g={}", disc[mantle + 1]);
        assert!(disc[mantle + 2].abs_diff(0xe7) <= 2, "b={}", disc[mantle + 2]);
        assert!((98..=106).contains(&disc[mantle + 3]), "alpha={}", disc[mantle + 3]);

        // KillswitchLocked: Matugen error color (#ff6b86) at 100% opacity.
        let style_locked = tray_icon_style(TunnelState::KillswitchLocked, &theme);
        assert_eq!(style_locked.color_rgb, (0xff, 0x6b, 0x86));
        assert_eq!(style_locked.opacity_pct, 100);
    }

    #[test]
    fn formats_tray_labels_for_all_states() {
        let mut st = DaemonStatus::default();
        assert_eq!(format_tray_label(&st), "Disconnected");
        st.state = TunnelState::Connecting;
        assert_eq!(format_tray_label(&st), "Connecting tunnel…");
        st.state = TunnelState::KillswitchLocked;
        assert_eq!(format_tray_label(&st), "Killswitch Locked");
        st.state = TunnelState::Protected;
        st.location = Some("Frankfurt".into());
        assert_eq!(format_tray_label(&st), "Protected · Frankfurt");
    }
}
