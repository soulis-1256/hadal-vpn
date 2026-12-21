use std::sync::Arc;
use std::time::Duration;

use gpui::{App, Global, MenuItem, actions};
use gpui_tray::{Icon, Tray};
use hadal_core::{DaemonStatus, TunnelState};
use tokio::sync::mpsc::UnboundedSender;

use crate::backend::{BoxFuture, TrayUpdater, WindowPresenter};
use crate::notifications::SniWatcherChecker;
use crate::state::AppController;
use crate::store::AsyncUiEvent;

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

/// Abyssal Precision tray badge colors (preserved across v0.4 -> v0.5).
pub const BADGE_BODY_RGB: (u8, u8, u8) = (12, 16, 22);
pub const BADGE_RIM_RGB: (u8, u8, u8) = (42, 56, 74);
pub const BADGE_MARK_RGB: (u8, u8, u8) = (241, 245, 249);

#[must_use]
pub fn badge_dot_rgb(state: TunnelState) -> (u8, u8, u8) {
    match state {
        TunnelState::Protected => (16, 209, 144),
        TunnelState::Connecting => (34, 211, 238),
        TunnelState::KillswitchLocked => (244, 63, 94),
        TunnelState::Disconnected => (100, 116, 139),
    }
}

/// Pure-Rust RGBA tray badge image buffer.
#[derive(Debug, Clone)]
pub struct TrayBadge {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
}

impl TrayBadge {
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    #[must_use]
    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }
}

/// Render a sharp 64×64 orbital Hadal status badge icon into RGBA memory.
#[must_use]
pub fn render_tray_badge(state: TunnelState) -> TrayBadge {
    const SIZE: usize = 64;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let (dot_r, dot_g, dot_b) = badge_dot_rgb(state);

    let center = (SIZE as f32 - 1.0) * 0.5;
    let radius = 29.0_f32;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let nx = (x as f32 - center) / radius;
            let ny = (y as f32 - center) / radius;
            let idx = (y * SIZE + x) * 4;

            let squircle = nx.abs().powf(3.6) + ny.abs().powf(3.6);
            if squircle > 1.0 {
                continue;
            }

            let (mut r, mut g, mut b) = if squircle > 0.86 {
                BADGE_RIM_RGB
            } else {
                BADGE_BODY_RGB
            };

            // Crisp open orbital crescent + depth core mark
            let mdx = nx + 0.04;
            let mdy = ny + 0.04;
            let mdist = (mdx * mdx + mdy * mdy).sqrt();
            let in_core = mdist <= 0.14;
            let in_ring = (0.31..=0.47).contains(&mdist) && !(mdx > 0.08 && mdy > 0.08);
            if in_core || in_ring {
                (r, g, b) = BADGE_MARK_RGB;
            }

            // High-visibility bottom-right status beacon dot
            let bdx = nx - 0.52;
            let bdy = ny - 0.52;
            let bdist = (bdx * bdx + bdy * bdy).sqrt();
            if bdist <= 0.34 {
                if bdist <= 0.24 {
                    (r, g, b) = (dot_r, dot_g, dot_b);
                } else {
                    (r, g, b) = BADGE_BODY_RGB;
                }
            }

            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = 255;
        }
    }
    TrayBadge {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    }
}

pub fn render_tray_icon(state: TunnelState) -> gpui_tray::Result<Icon> {
    let badge = render_tray_badge(state);
    let w = badge.width();
    let h = badge.height();
    Icon::from_rgba(badge.into_rgba(), w, h).build()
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
}

impl std::fmt::Debug for TrayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrayHandle")
            .field("last_state", &self.last_state)
            .finish_non_exhaustive()
    }
}

impl Global for TrayHandle {}

/// Builds and registers the native Linux `StatusNotifierItem` / `DBusMenu` tray icon.
pub fn install_tray(
    initial_state: TunnelState,
    cx: &mut App,
    menu_builder: impl Fn(&mut App) -> Vec<MenuItem> + 'static,
) -> bool {
    let icon = match render_tray_icon(initial_state) {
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
            });
            true
        }
        Err(err) => {
            tracing::warn!("native system tray unavailable yet ({err})");
            false
        }
    }
}

/// Updates the native tray icon badge and refreshes its context menu from the latest status.
pub fn sync_tray_status(st: &DaemonStatus, cx: &mut App) {
    if !cx.has_global::<TrayHandle>() {
        return;
    }
    let state = st.state;
    let (tray, state_changed) = {
        let handle = cx.global_mut::<TrayHandle>();
        let changed = handle.last_state != state;
        handle.last_state = state;
        (handle.tray.clone(), changed)
    };
    cx.defer(move |cx| {
        if state_changed
            && let Ok(icon) = render_tray_icon(state)
        {
            let _ = tray.set_icon(icon, cx);
        }
        let _ = tray.refresh_menu(cx);
    });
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

    #[test]
    fn tray_badge_uses_abyssal_precision_palette() {
        let img = render_tray_badge(TunnelState::Protected);
        assert_eq!(img.width(), 64);
        assert_eq!(img.height(), 64);

        let rgba = img.rgba();
        let dot_px = (46 * 64 + 46) * 4;
        assert_eq!(
            (
                rgba[dot_px],
                rgba[dot_px + 1],
                rgba[dot_px + 2],
                rgba[dot_px + 3]
            ),
            (16, 209, 144, 255)
        );
        let body_px = (46 * 64 + 18) * 4;
        assert_eq!(
            (rgba[body_px], rgba[body_px + 1], rgba[body_px + 2]),
            BADGE_BODY_RGB
        );

        assert_eq!(badge_dot_rgb(TunnelState::Connecting), (34, 211, 238));
        assert_eq!(badge_dot_rgb(TunnelState::KillswitchLocked), (244, 63, 94));
        assert_eq!(badge_dot_rgb(TunnelState::Disconnected), (100, 116, 139));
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
