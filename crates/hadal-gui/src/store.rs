use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{App, ClipboardItem, Context, Entity, ScrollHandle};
use hadal_core::auth::{AuthResponse, RemoteCodeResponse, UserMe};
use hadal_core::{
    AppSettings, AutoConnectMode, Cluster, DaemonStatus, DesktopAppEntry, EndpointCandidate,
    GameProfile, GamingScanProgress, GamingScanReport, ScanControl, Skin, SplitAppStatus,
    SplitMode, SplitTunnelConfig, TunnelState, UserLocation, builtin_games,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::backend::StatusEmitter;
use crate::state::{AppController, DaemonEnvelope};
use crate::theme::{HadalTheme, apply_palette, dux_palette};
use crate::tray::{sync_tray_status, sync_tray_theme};
use crate::update::{self, InstallError, Update, UpdateStatus};

/// Retained scroll handle plus reset generation so forward navigation (`open_route`)
/// starts at the top while back navigation (`pop_route`) restores the parent's scroll.
#[derive(Clone, Default)]
pub struct RetainedScroll {
    pub handle: ScrollHandle,
    pub epoch: usize,
}

impl RetainedScroll {
    pub fn reset(&mut self) {
        self.handle = ScrollHandle::new();
        self.epoch = self.epoch.wrapping_add(1);
    }
}

/// Per-route scroll handles retained across back navigation and tray hide/reopen cycles.
#[derive(Clone, Default)]
pub struct RouteScrolls {
    pub home: RetainedScroll,
    pub gaming: RetainedScroll,
    pub settings: RetainedScroll,
    pub split_tunnel: RetainedScroll,
    pub add_app: RetainedScroll,
    pub about: RetainedScroll,
}

impl RouteScrolls {
    pub fn reset(&mut self, route: Route) {
        match route {
            Route::Home => self.home.reset(),
            Route::Gaming => self.gaming.reset(),
            Route::Settings => self.settings.reset(),
            Route::SplitTunnel => self.split_tunnel.reset(),
            Route::AddApp => self.add_app.reset(),
            Route::About => self.about.reset(),
        }
    }

    pub fn slot(&self, route: Route) -> &RetainedScroll {
        match route {
            Route::Home => &self.home,
            Route::Gaming => &self.gaming,
            Route::Settings => &self.settings,
            Route::SplitTunnel => &self.split_tunnel,
            Route::AddApp => &self.add_app,
            Route::About => &self.about,
        }
    }
}

/// Primary navigation destinations inside the single Hadal popover window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Home,
    Gaming,
    Settings,
    SplitTunnel,
    AddApp,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Confirmation {
    Split(SplitMode),
    Killswitch { enable: bool, tunnel: TunnelState },
    DisconnectForDirect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeFilter {
    All,
    LowLoad,
    StaticIp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamingRunMode {
    Idle,
    Scanning,
    ConnectingBest,
}

#[derive(Debug, Clone)]
pub struct ToastNotice {
    pub message: String,
    pub is_error: bool,
    pub shown_at: Instant,
    pub duration: Duration,
}

#[derive(Debug, Clone)]
pub struct CountryGroup {
    pub country: String,
    pub country_code: String,
    pub items: Vec<Cluster>,
    pub best_load: u32,
}

/// Async events forwarded from Tokio background tasks onto GPUI's foreground main loop.
#[derive(Debug)]
pub enum AsyncUiEvent {
    DaemonStatus(DaemonEnvelope),
    AuthChecked {
        logged_in: bool,
        settings: AppSettings,
        games: Vec<GameProfile>,
    },
    Bootstrapped {
        clusters: Option<Vec<Cluster>>,
        user_me: Option<UserMe>,
        location: Option<UserLocation>,
        location_seq: u64,
    },
    ServersRefreshed(Result<Vec<Cluster>, String>),
    UserLocationLoaded {
        seq: u64,
        location: UserLocation,
    },
    PairCodeReady {
        seq: u64,
        res: Result<RemoteCodeResponse, String>,
    },
    PairAuthenticated {
        seq: u64,
    },
    PairError {
        seq: u64,
        message: String,
    },
    TunnelDone {
        res: Result<DaemonStatus, String>,
        pop_to_home: bool,
        last_cluster_id: Option<String>,
    },
    DisconnectDone {
        res: Result<DaemonStatus, String>,
        keep_killswitch: bool,
    },
    KillswitchDone {
        seq: u64,
        prev: AppSettings,
        res: Result<DaemonStatus, String>,
    },
    SettingsSaved(Result<AppSettings, String>),
    GamingScanProgress {
        seq: u64,
        progress: GamingScanProgress,
    },
    GamingScanDone {
        seq: u64,
        connect_best: bool,
        scan_key: (String, Option<String>),
        res: Result<(GamingScanReport, bool), String>,
    },
    UpdateCheckDone {
        seq: u64,
        status: UpdateStatus,
    },
    UpdateAuthorizing {
        seq: u64,
    },
    UpdateInstallDone {
        seq: u64,
        update: Update,
        res: Result<PathBuf, InstallError>,
    },
    SplitStatusesLoaded {
        mode: SplitMode,
        statuses: Vec<SplitAppStatus>,
    },
    DesktopAppsDiscovered(Vec<DesktopAppEntry>),
    SplitAppLaunched {
        mode: SplitMode,
        res: Result<u32, String>,
    },
    SignedOut,
    TraySyncStatus(DaemonStatus),
    TryInstallDeferredTray,
}

/// `StatusEmitter` forwarding `AppController` daemon updates onto GPUI's main loop.
pub struct GpuiStatusEmitter {
    tx: UnboundedSender<AsyncUiEvent>,
}

impl GpuiStatusEmitter {
    pub fn new(tx: UnboundedSender<AsyncUiEvent>) -> Self {
        Self { tx }
    }
}

impl StatusEmitter for GpuiStatusEmitter {
    fn emit_daemon_status(&self, env: &DaemonEnvelope) {
        let _ = self.tx.send(AsyncUiEvent::DaemonStatus(env.clone()));
    }
}

pub fn is_static_cluster(cluster: &Cluster) -> bool {
    cluster
        .cluster_type
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("static"))
        || cluster.tags.iter().any(|t| t.eq_ignore_ascii_case("static"))
}

pub fn apps_for_split_mode(st: &SplitTunnelConfig, mode: SplitMode) -> &[String] {
    st.apps_for_mode(mode)
}

/// Canonical cache key identifying which `(game_id, optional_manual_host)` a `GamingScanReport`
/// belongs to so `Connect Best` reuses matching results immediately without re-scanning.
#[must_use]
pub fn normalize_gaming_scan_key(
    game_id: &str,
    manual_open: bool,
    manual_host: &str,
) -> (String, Option<String>) {
    let manual = if manual_open {
        let trimmed = manual_host.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    } else {
        None
    };
    (game_id.trim().to_ascii_lowercase(), manual)
}

/// Resolve the effective UI state of the Killswitch switch:
/// - While an optimistic toggle IPC is in flight, display the pending target immediately.
/// - When the daemon is reachable and active (`Protected`, `Connecting`, or `KillswitchLocked`),
///   prefer the daemon's live firewall state so toggles and external CLI updates never stick.
/// - When `Disconnected` or daemon-offline, reflect the saved preference in `settings.killswitch`.
#[must_use]
pub fn resolve_killswitch_checked(
    pending: Option<bool>,
    daemon_reachable: bool,
    daemon_state: TunnelState,
    daemon_killswitch: bool,
    settings_killswitch: bool,
) -> bool {
    if let Some(val) = pending {
        return val;
    }
    if daemon_reachable && daemon_state != TunnelState::Disconnected {
        daemon_killswitch
    } else {
        settings_killswitch
    }
}

/// Single source of truth for the entire Hadal GPUI application.
pub struct HadalStore {
    pub controller: Arc<AppController>,
    pub tokio: tokio::runtime::Handle,
    pub tx: UnboundedSender<AsyncUiEvent>,

    // Auth & pairing
    pub logged_in: Option<bool>,
    pub pair_code: Option<String>,
    pub pair_busy: bool,
    pub pair_error: Option<String>,
    pub pair_copied_at: Option<Instant>,
    pair_flow_seq: u64,

    // Navigation & overlays
    pub route_stack: Vec<Route>,
    pub game_picker_open: bool,
    pub scrolls: RouteScrolls,

    // Core VPN state
    pub daemon: DaemonEnvelope,
    pub settings: AppSettings,
    pub clusters: Vec<Cluster>,
    pub games: Vec<GameProfile>,
    pub user_location: Option<UserLocation>,
    location_req_seq: u64,
    pub user_me: Option<UserMe>,

    // Theme & live Matugen (Dux Shell) sync
    pub palette: Option<(bool, HadalTheme)>,

    // Home location list
    pub location_query: String,
    pub location_filter: NodeFilter,
    pub expanded_countries: HashSet<String>,
    pub servers_syncing: bool,

    // Tunnel operation state
    pub tunnel_busy: bool,
    pub connecting_cluster_id: Option<String>,
    pub(crate) confirmation: Option<Confirmation>,
    pub killswitch_pending: Option<(u64, bool)>,
    killswitch_req_seq: u64,

    // Gaming Boost (auto-detect live server on Scan)
    pub gaming_run_mode: GamingRunMode,
    pub gaming_scan_seq: u64,
    gaming_cancel: Option<Arc<AtomicBool>>,
    pub gaming_progress: Option<GamingScanProgress>,
    pub gaming_detected_preview: Option<(String, String, u16, String)>,
    pub gaming_report: Option<GamingScanReport>,
    pub gaming_report_key: Option<(String, Option<String>)>,
    pub gaming_error: Option<String>,
    pub gaming_manual_open: bool,
    pub gaming_manual_host: String,

    // Updates
    pub update_status: UpdateStatus,
    pub last_update_check: Option<Instant>,
    update_req_seq: u64,

    // Split tunneling
    pub split_statuses_bypass: Vec<SplitAppStatus>,
    pub split_statuses_only_vpn: Vec<SplitAppStatus>,
    pub discovered_apps: Vec<DesktopAppEntry>,
    pub discovering_apps: bool,
    pub add_app_query: String,

    // Deterministic screenshot/demo hooks
    pub demo_mode: bool,
    pub demo_live_ping_ms: Option<f32>,

    // Feedback toast
    pub toast: Option<ToastNotice>,
}

impl HadalStore {
    pub fn new(
        controller: Arc<AppController>,
        tokio: tokio::runtime::Handle,
        tx: UnboundedSender<AsyncUiEvent>,
    ) -> Self {
        let settings = controller.get_settings();
        let palette = if settings.matugen {
            dux_palette(settings.skin)
        } else {
            None
        };
        let games = builtin_games();
        Self {
            controller,
            tokio,
            tx,
            logged_in: None,
            pair_code: None,
            pair_busy: false,
            pair_error: None,
            pair_copied_at: None,
            pair_flow_seq: 0,
            route_stack: vec![Route::Home],
            game_picker_open: false,
            scrolls: RouteScrolls::default(),
            daemon: DaemonEnvelope {
                reachable: false,
                status: DaemonStatus::default(),
                error: None,
            },
            settings,
            clusters: Vec::new(),
            games,
            user_location: None,
            location_req_seq: 0,
            user_me: None,
            palette,
            location_query: String::new(),
            location_filter: NodeFilter::All,
            expanded_countries: HashSet::new(),
            servers_syncing: false,
            tunnel_busy: false,
            connecting_cluster_id: None,
            confirmation: None,
            killswitch_pending: None,
            killswitch_req_seq: 0,
            gaming_run_mode: GamingRunMode::Idle,
            gaming_scan_seq: 0,
            gaming_cancel: None,
            gaming_progress: None,
            gaming_detected_preview: None,
            gaming_report: None,
            gaming_report_key: None,
            gaming_error: None,
            gaming_manual_open: false,
            gaming_manual_host: String::new(),
            update_status: UpdateStatus::Idle,
            last_update_check: None,
            update_req_seq: 0,
            split_statuses_bypass: Vec::new(),
            split_statuses_only_vpn: Vec::new(),
            discovered_apps: Vec::new(),
            discovering_apps: false,
            add_app_query: String::new(),
            demo_mode: false,
            demo_live_ping_ms: None,
            toast: None,
        }
    }

    #[must_use]
    pub fn is_dark(&self) -> bool {
        self.theme().dark
    }

    #[must_use]
    pub fn theme(&self) -> HadalTheme {
        if self.settings.matugen
            && let Some((_, theme)) = self.palette
            && theme.skin == self.settings.skin
        {
            return theme;
        }
        match self.settings.skin {
            Skin::MaterialExpressive => HadalTheme::resolve(self.settings.dark_mode),
            Skin::Slipstream => HadalTheme::slipstream(),
        }
    }

    #[must_use]
    pub fn current_route(&self) -> Route {
        self.route_stack.last().copied().unwrap_or(Route::Home)
    }

    pub fn open_route(&mut self, route: Route, cx: &mut Context<Self>) {
        self.game_picker_open = false;
        if self.current_route() == route {
            return;
        }
        // Forward navigation always starts the destination screen at the top,
        // while keeping parent routes on the stack untouched for Back restoration.
        self.confirmation = None;
        self.scrolls.reset(route);
        self.route_stack.push(route);
        match route {
            Route::Settings | Route::SplitTunnel => self.refresh_split_statuses(None),
            Route::AddApp => self.discover_split_apps(cx),
            _ => {}
        }
        cx.notify();
    }

    pub fn pop_route(&mut self, cx: &mut Context<Self>) -> bool {
        self.game_picker_open = false;
        if self.route_stack.len() > 1 {
            self.confirmation = None;
            if let Some(popped) = self.route_stack.pop() {
                self.scrolls.reset(popped);
            }
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn pop_to_home(&mut self, cx: &mut Context<Self>) {
        self.game_picker_open = false;
        self.confirmation = None;
        while self.route_stack.len() > 1 {
            if let Some(popped) = self.route_stack.pop() {
                self.scrolls.reset(popped);
            }
        }
        if self.route_stack.is_empty() {
            self.route_stack.push(Route::Home);
        }
        cx.notify();
    }

    pub fn show_toast(&mut self, message: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        self.toast = Some(ToastNotice {
            message: message.into(),
            is_error,
            shown_at: Instant::now(),
            duration: Duration::from_millis(if is_error { 4200 } else { 2600 }),
        });
        cx.notify();
    }

    pub fn dismiss_toast(&mut self, cx: &mut Context<Self>) {
        if self.toast.take().is_some() {
            cx.notify();
        }
    }

    /// Initial asynchronous startup bootstrap (auth check + daemon status + servers).
    pub fn bootstrap_initial(&mut self) {
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let logged_in = ctrl.is_logged_in().await;
            let settings = ctrl.get_settings();
            let games = builtin_games();
            let env = ctrl.get_daemon_status().await;
            let _ = tx.send(AsyncUiEvent::DaemonStatus(env));
            let _ = tx.send(AsyncUiEvent::AuthChecked {
                logged_in,
                settings,
                games,
            });
        });
    }

    pub fn bootstrap_authed_data(&mut self) {
        self.location_req_seq = self.location_req_seq.wrapping_add(1);
        let location_seq = self.location_req_seq;
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let (clusters, user_me, location, env) = tokio::join!(
                ctrl.resolve_clusters(false),
                ctrl.get_user_me(),
                ctrl.get_user_location(),
                ctrl.get_daemon_status(),
            );
            let _ = tx.send(AsyncUiEvent::DaemonStatus(env));
            let _ = tx.send(AsyncUiEvent::Bootstrapped {
                clusters: clusters.ok(),
                user_me: user_me.ok(),
                location: location.ok(),
                location_seq,
            });
        });
        self.refresh_split_statuses(None);
    }

    pub fn refresh_daemon(&mut self) {
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let env = ctrl.get_daemon_status().await;
            let _ = tx.send(AsyncUiEvent::DaemonStatus(env));
        });
    }

    pub fn refresh_location(&mut self) {
        self.location_req_seq = self.location_req_seq.wrapping_add(1);
        let seq = self.location_req_seq;
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            if let Ok(location) = ctrl.get_user_location().await {
                let _ = tx.send(AsyncUiEvent::UserLocationLoaded { seq, location });
            }
        });
    }

    pub fn refresh_servers(&mut self, cx: &mut Context<Self>) {
        if self.servers_syncing {
            return;
        }
        self.servers_syncing = true;
        cx.notify();
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let res = ctrl.resolve_clusters(true).await;
            let _ = tx.send(AsyncUiEvent::ServersRefreshed(res));
        });
    }

    // ── Theme & Matugen (Dux Shell) Sync ────────────────────────────────────────────────────

    pub fn set_skin(&mut self, skin: Skin, cx: &mut Context<Self>) {
        if self.settings.skin == skin {
            return;
        }
        let mut next = self.settings.clone();
        next.skin = skin;
        if let Err(err) = self.controller.save_local_settings(&next) {
            self.show_toast(err, true, cx);
            return;
        }
        self.settings = next;
        self.palette = self.settings.matugen.then(|| dux_palette(skin)).flatten();
        self.scrolls.reset(Route::Home);
        self.scrolls.reset(Route::Settings);
        let theme = self.theme();
        apply_palette(theme.dark, &theme, cx);
        sync_tray_theme(self.daemon.status.state, &theme, cx);
        cx.notify();
    }

    pub fn toggle_dark_mode(&mut self, cx: &mut Context<Self>) {
        if self.settings.matugen || self.settings.skin == Skin::Slipstream {
            return;
        }
        self.settings.dark_mode = !self.settings.dark_mode;
        let _ = self.controller.save_local_settings(&self.settings);
        let theme = self.theme();
        apply_palette(self.is_dark(), &theme, cx);
        sync_tray_theme(self.daemon.status.state, &theme, cx);
        cx.notify();
    }

    pub fn toggle_matugen(&mut self, cx: &mut Context<Self>) {
        self.settings.matugen = !self.settings.matugen;
        self.palette = if self.settings.matugen {
            dux_palette(self.settings.skin)
        } else {
            None
        };
        if self.settings.matugen && self.palette.is_none() {
            self.show_toast("Dux palette not found (~/.cache/dms/dms-colors.json)", true, cx);
        }
        let _ = self.controller.save_local_settings(&self.settings);
        let theme = self.theme();
        apply_palette(self.is_dark(), &theme, cx);
        sync_tray_theme(self.daemon.status.state, &theme, cx);
        cx.notify();
    }

    /// Periodic 1s UI ticker handling live Dux Matugen reloads, daily update checks, toast expiry, and copy feedback.
    pub fn tick_1s(&mut self, cx: &mut Context<Self>) {
        if self.demo_mode {
            return;
        }
        let mut changed = false;

        if self.settings.matugen
            && let Some(next_pal) = dux_palette(self.settings.skin)
            && self.palette != Some(next_pal)
        {
            self.palette = Some(next_pal);
            apply_palette(next_pal.0, &next_pal.1, cx);
            sync_tray_theme(self.daemon.status.state, &next_pal.1, cx);
            changed = true;
        }

        if let Some(toast) = &self.toast
            && toast.shown_at.elapsed() >= toast.duration
        {
            self.toast = None;
            changed = true;
        }

        if let Some(copied_at) = self.pair_copied_at
            && copied_at.elapsed() >= Duration::from_millis(1800)
        {
            self.pair_copied_at = None;
            changed = true;
        }

        if self.settings.check_for_updates
            && !self.update_status.is_busy()
            && self
                .last_update_check
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(24 * 60 * 60))
        {
            self.check_for_updates(cx);
            changed = true;
        }

        if changed {
            cx.notify();
        }
    }

    // ── Self-Updater ────────────────────────────────────────────────────────────────────────

    #[must_use]
    pub fn update_available(&self) -> bool {
        self.update_status.is_available()
    }

    pub fn toggle_check_for_updates(&mut self, cx: &mut Context<Self>) {
        self.settings.check_for_updates = !self.settings.check_for_updates;
        let _ = self.controller.save_local_settings(&self.settings);
        if self.settings.check_for_updates && self.last_update_check.is_none() {
            self.check_for_updates(cx);
        }
        cx.notify();
    }

    pub fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if self.demo_mode || self.update_status.is_busy() {
            return;
        }
        self.update_req_seq = self.update_req_seq.wrapping_add(1);
        let seq = self.update_req_seq;
        self.update_status = UpdateStatus::Checking;
        self.last_update_check = Some(Instant::now());
        cx.notify();

        let tx = self.tx.clone();
        self.tokio.spawn_blocking(move || {
            let status = UpdateStatus::check();
            let _ = tx.send(AsyncUiEvent::UpdateCheckDone { seq, status });
        });
    }

    pub fn install_update(&mut self, cx: &mut Context<Self>) {
        if self.demo_mode {
            return;
        }
        let upd = match &self.update_status {
            UpdateStatus::Managed(_) => {
                self.open_external(update::RELEASES_URL);
                return;
            }
            UpdateStatus::Available(u) => u.clone(),
            _ => return,
        };

        // Preserve any active VPN connection so the restarted `hadal-gui` reconnects seamlessly.
        if self.daemon.status.state == TunnelState::Protected
            && let Some(cid) = self.daemon.status.cluster_id.clone()
        {
            update::save_pending_reconnect(
                cid,
                self.daemon.status.endpoint.clone(),
                self.daemon.status.mtu,
                self.daemon.status.game_only_cidrs.clone(),
            );
        } else {
            update::clear_pending_reconnect();
        }

        self.update_req_seq = self.update_req_seq.wrapping_add(1);
        let seq = self.update_req_seq;
        self.update_status = UpdateStatus::Downloading;
        cx.notify();

        let tx = self.tx.clone();
        self.tokio.spawn_blocking(move || {
            let tx_auth = tx.clone();
            let res = update::install_via_pkexec(&upd, move || {
                let _ = tx_auth.send(AsyncUiEvent::UpdateAuthorizing { seq });
            });
            let _ = tx.send(AsyncUiEvent::UpdateInstallDone {
                seq,
                update: upd,
                res,
            });
        });
    }

    // ── Auth Quick Pair Flow ────────────────────────────────────────────────────────────────

    pub fn start_pair_flow(&mut self, cx: &mut Context<Self>) {
        self.pair_flow_seq = self.pair_flow_seq.wrapping_add(1);
        let seq = self.pair_flow_seq;
        self.pair_busy = true;
        self.pair_error = None;
        self.pair_copied_at = None;
        cx.notify();

        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let res = ctrl.create_remote_login().await;
            let poll_target = res
                .as_ref()
                .ok()
                .map(|r| (r.hash.clone(), r.expires_at));
            let _ = tx.send(AsyncUiEvent::PairCodeReady { seq, res });

            let Some((hash, expires_at)) = poll_target else {
                return;
            };

            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if let Some(exp) = expires_at {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    if now > exp {
                        let _ = tx.send(AsyncUiEvent::PairError {
                            seq,
                            message: "Pairing code expired. Request a new code.".to_string(),
                        });
                        break;
                    }
                }
                match ctrl.poll_remote_login(&hash).await {
                    Ok(AuthResponse { token: Some(_), .. }) => {
                        let _ = tx.send(AsyncUiEvent::PairAuthenticated { seq });
                        break;
                    }
                    Ok(_) => {}
                    Err(msg) => {
                        let lower = msg.to_lowercase();
                        if lower.contains("expired")
                            || lower.contains("410")
                            || lower.contains("unauthorized")
                            || lower.contains("forbidden")
                            || lower.contains("invalid")
                        {
                            let _ = tx.send(AsyncUiEvent::PairError { seq, message: msg });
                            break;
                        }
                    }
                }
            }
        });
    }

    pub fn copy_pair_code(&mut self, cx: &mut Context<Self>) {
        if let Some(code) = self.pair_code.clone() {
            cx.write_to_clipboard(ClipboardItem::new_string(code));
            self.pair_copied_at = Some(Instant::now());
            cx.notify();
        }
    }

    pub fn open_external(&self, url: &str) {
        let _ = Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let _ = ctrl.logout().await;
            let _ = tx.send(AsyncUiEvent::SignedOut);
        });
        cx.notify();
    }

    // ── Locations & Tunnel Controls ─────────────────────────────────────────────────────────

    #[must_use]
    pub fn selected_cluster(&self) -> Option<&Cluster> {
        if self.clusters.is_empty() {
            return None;
        }
        if let Some(active_id) = self.daemon.status.cluster_id.as_deref()
            && let Some(c) = self.clusters.iter().find(|c| c.id == active_id)
        {
            return Some(c);
        }
        if let Some(last_id) = self.settings.last_cluster_id.as_deref()
            && let Some(c) = self.clusters.iter().find(|c| c.id == last_id)
        {
            return Some(c);
        }
        self.clusters
            .iter()
            .min_by_key(|c| c.load.unwrap_or(999))
            .or_else(|| self.clusters.first())
    }

    #[must_use]
    pub fn grouped_countries(&self) -> Vec<CountryGroup> {
        let q = self.location_query.trim().to_lowercase();
        let mut by_country: HashMap<String, CountryGroup> = HashMap::new();

        for cluster in &self.clusters {
            if self.location_filter == NodeFilter::StaticIp && !is_static_cluster(cluster) {
                continue;
            }
            let country = cluster
                .country
                .clone()
                .or_else(|| cluster.country_code.clone())
                .unwrap_or_else(|| "Unknown".to_string());
            let country_code = cluster
                .country_code
                .clone()
                .unwrap_or_else(|| "--".to_string());

            if !q.is_empty() {
                let loc = cluster.location.as_deref().unwrap_or("");
                let domain = cluster.connection_name.as_deref().unwrap_or("");
                let hay = format!("{country} {loc} {country_code} {domain}").to_lowercase();
                if !hay.contains(&q) {
                    continue;
                }
            }

            let load = cluster.load.unwrap_or(999);
            let entry = by_country.entry(country.clone()).or_insert_with(|| CountryGroup {
                country,
                country_code,
                items: Vec::new(),
                best_load: load,
            });
            entry.best_load = entry.best_load.min(load);
            entry.items.push(cluster.clone());
        }

        let mut groups: Vec<CountryGroup> = by_country.into_values().collect();
        if self.location_filter == NodeFilter::LowLoad {
            groups.sort_by(|a, b| a.best_load.cmp(&b.best_load).then_with(|| a.country.cmp(&b.country)));
            for g in &mut groups {
                g.items.sort_by_key(|c| c.load.unwrap_or(999));
            }
        } else {
            groups.sort_by(|a, b| a.country.cmp(&b.country));
            for g in &mut groups {
                g.items.sort_by(|a, b| {
                    a.location
                        .as_deref()
                        .unwrap_or(&a.id)
                        .cmp(b.location.as_deref().unwrap_or(&b.id))
                });
            }
        }
        groups
    }

    pub fn set_location_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.location_query != query {
            self.location_query = query;
            self.scrolls.reset(Route::Home);
            cx.notify();
        }
    }

    pub fn set_location_filter(&mut self, filter: NodeFilter, cx: &mut Context<Self>) {
        if self.location_filter != filter {
            self.location_filter = filter;
            self.scrolls.reset(Route::Home);
            cx.notify();
        }
    }

    #[must_use]
    pub fn country_is_open(&self, country: &str) -> bool {
        !self.location_query.trim().is_empty() || self.expanded_countries.contains(country)
    }

    pub fn toggle_country_expanded(&mut self, country: &str, cx: &mut Context<Self>) {
        if !self.location_query.trim().is_empty() {
            return;
        }
        if !self.expanded_countries.remove(country) {
            self.expanded_countries.insert(country.to_string());
        }
        cx.notify();
    }

    pub fn connect_cluster(
        &mut self,
        cluster_id: String,
        endpoint_override: Option<String>,
        mtu_override: Option<u16>,
        game_only_cidrs: Vec<String>,
        pop_to_home: bool,
        cx: &mut Context<Self>,
    ) {
        if self.tunnel_busy {
            return;
        }
        self.tunnel_busy = true;
        self.connecting_cluster_id = Some(cluster_id.clone());
        self.toast = None;
        cx.notify();

        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let res = ctrl
                .connect_cluster(
                    &cluster_id,
                    endpoint_override.as_deref(),
                    mtu_override,
                    game_only_cidrs,
                )
                .await;
            let _ = tx.send(AsyncUiEvent::TunnelDone {
                res,
                pop_to_home,
                last_cluster_id: Some(cluster_id),
            });
        });
    }

    /// Serialize Home tunnel and lock requests so a disconnect cannot race a
    /// change to the blocking policy.
    pub(crate) fn home_actions_disabled(&self) -> bool {
        !self.daemon.reachable
            || self.tunnel_busy
            || self.killswitch_pending.is_some()
            || self.daemon.status.state == TunnelState::Connecting
    }

    pub fn quick_connect(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_cluster().map(|c| c.id.clone()) else {
            self.show_toast("Server list empty — refresh servers first.", true, cx);
            return;
        };
        self.connect_cluster(id, None, None, Vec::new(), false, cx);
    }

    pub fn disconnect(&mut self, keep_killswitch: bool, cx: &mut Context<Self>) {
        if self.tunnel_busy || self.killswitch_pending.is_some() || !self.daemon.reachable {
            return;
        }
        self.tunnel_busy = true;
        self.toast = None;
        cx.notify();

        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let res = ctrl.disconnect_tunnel(keep_killswitch).await;
            let _ = tx.send(AsyncUiEvent::DisconnectDone {
                res,
                keep_killswitch,
            });
        });
    }

    #[must_use]
    pub fn effective_killswitch_checked(&self) -> bool {
        resolve_killswitch_checked(
            self.killswitch_pending.map(|(_, val)| val),
            self.daemon.reachable,
            self.daemon.status.state,
            self.daemon.status.killswitch,
            self.settings.killswitch,
        )
    }

    fn killswitch_change(&self) -> Option<Confirmation> {
        (!self.home_actions_disabled()).then(|| Confirmation::Killswitch {
            enable: !self.effective_killswitch_checked(),
            tunnel: self.daemon.status.state,
        })
    }

    pub fn request_killswitch_change(&mut self, cx: &mut Context<Self>) {
        if let Some(change) = self.killswitch_change() {
            self.game_picker_open = false;
            self.confirmation = Some(change);
            cx.notify();
        }
    }

    pub(crate) fn cancel_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.confirmation.take().is_some() {
            cx.notify();
        }
    }

    pub fn request_disconnect_for_direct(&mut self, cx: &mut Context<Self>) {
        if self.home_actions_disabled() {
            return;
        }
        if self.effective_killswitch_checked() {
            self.game_picker_open = false;
            self.confirmation = Some(Confirmation::DisconnectForDirect);
            cx.notify();
        } else {
            self.disconnect(false, cx);
        }
    }

    pub(crate) fn confirm(&mut self, change: Confirmation, cx: &mut Context<Self>) {
        if self.confirmation != Some(change) {
            return;
        }
        self.cancel_confirmation(cx);
        match change {
            Confirmation::Split(mode) => self.set_split_mode(mode, cx),
            Confirmation::Killswitch { enable, .. } if self.killswitch_change() == Some(change) => {
                self.toggle_killswitch(enable, cx);
            }
            Confirmation::Killswitch { .. } => {}
            Confirmation::DisconnectForDirect => self.disconnect(false, cx),
        }
    }

    fn toggle_killswitch(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let prev = self.settings.clone();
        self.killswitch_req_seq = self.killswitch_req_seq.wrapping_add(1);
        let seq = self.killswitch_req_seq;
        self.killswitch_pending = Some((seq, enabled));
        self.settings.killswitch = enabled;
        cx.notify();

        let ipv6 = prev.ipv6_block;
        let lan = prev.bypass_lan;
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let res = ctrl.set_killswitch(enabled, ipv6, lan).await;
            let _ = tx.send(AsyncUiEvent::KillswitchDone { seq, prev, res });
        });
    }

    // A daemon reply can arrive after the user has changed local preferences.
    fn restore_network_settings(&mut self, mut settings: AppSettings) {
        settings.skin = self.settings.skin;
        settings.dark_mode = self.settings.dark_mode;
        settings.matugen = self.settings.matugen;
        settings.check_for_updates = self.settings.check_for_updates;
        self.settings = settings;
    }

    pub fn update_settings(&mut self, mutate: impl FnOnce(&mut AppSettings), cx: &mut Context<Self>) {
        mutate(&mut self.settings);
        let next = self.settings.clone();
        cx.notify();

        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let res = ctrl.save_settings_and_sync(next).await;
            let _ = tx.send(AsyncUiEvent::SettingsSaved(res));
        });
    }

    // ── Gaming Boost (Seamless Live Auto-Detection) ─────────────────────────────────────────

    #[must_use]
    pub fn active_game(&self) -> Option<&GameProfile> {
        self.games
            .iter()
            .find(|g| g.id.eq_ignore_ascii_case(&self.settings.favorite_game))
            .or_else(|| self.games.first())
    }

    pub fn select_game(&mut self, game_id: String, cx: &mut Context<Self>) {
        self.game_picker_open = false;
        self.gaming_error = None;
        self.update_settings(
            |s| {
                s.favorite_game = game_id;
                s.favorite_game_region = "auto".to_string();
            },
            cx,
        );
    }

    pub fn set_gaming_manual_host(&mut self, host: String, cx: &mut Context<Self>) {
        if self.gaming_manual_host != host {
            self.gaming_manual_host = host;
            cx.notify();
        }
    }

    pub fn toggle_gaming_manual(&mut self, cx: &mut Context<Self>) {
        self.gaming_manual_open = !self.gaming_manual_open;
        if !self.gaming_manual_open {
            self.gaming_manual_host.clear();
        }
        cx.notify();
    }

    #[must_use]
    pub fn current_gaming_scan_key(&self) -> (String, Option<String>) {
        let game_id = self
            .active_game()
            .map(|g| g.id.as_str())
            .unwrap_or(self.settings.favorite_game.as_str());
        normalize_gaming_scan_key(game_id, self.gaming_manual_open, &self.gaming_manual_host)
    }

    /// True when the displayed `gaming_report` has ranked candidates matching the currently
    /// selected game & manual host, allowing `Connect Best` to connect immediately without rescanning.
    #[must_use]
    pub fn has_fresh_gaming_report(&self) -> bool {
        self.gaming_report
            .as_ref()
            .is_some_and(|r| !r.candidates.is_empty())
            && self.gaming_report_key.as_ref() == Some(&self.current_gaming_scan_key())
    }

    pub fn connect_best_gaming_cached(&mut self, cx: &mut Context<Self>) {
        if self.has_fresh_gaming_report()
            && let Some(report) = self.gaming_report.clone()
            && let Some(best) = report.candidates.first().cloned()
        {
            self.connect_gaming_candidate(&best, &report, cx);
        } else {
            self.run_gaming_scan(true, cx);
        }
    }

    pub fn cancel_gaming_scan(&mut self, cx: &mut Context<Self>) {
        if self.gaming_run_mode == GamingRunMode::Idle {
            return;
        }
        if let Some(flag) = self.gaming_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.gaming_scan_seq = self.gaming_scan_seq.wrapping_add(1);
        self.gaming_run_mode = GamingRunMode::Idle;
        self.gaming_progress = None;
        self.gaming_detected_preview = None;
        self.gaming_error = None;

        let ctrl = self.controller.clone();
        self.tokio.spawn(async move {
            ctrl.cancel_gaming_scan().await;
        });

        self.show_toast("Scan canceled", false, cx);
    }

    pub fn run_gaming_scan(&mut self, connect_best: bool, cx: &mut Context<Self>) {
        if self.gaming_run_mode != GamingRunMode::Idle {
            return;
        }
        self.game_picker_open = false;
        self.gaming_error = None;
        self.gaming_detected_preview = None;
        self.gaming_scan_seq = self.gaming_scan_seq.wrapping_add(1);
        let seq = self.gaming_scan_seq;
        let cancel = Arc::new(AtomicBool::new(false));
        self.gaming_cancel = Some(cancel.clone());
        self.gaming_run_mode = if connect_best {
            GamingRunMode::ConnectingBest
        } else {
            GamingRunMode::Scanning
        };

        let game_name = self
            .active_game()
            .map(|g| g.name.clone())
            .unwrap_or_else(|| self.settings.favorite_game.clone());
        let game_id = self
            .active_game()
            .map(|g| g.id.clone())
            .unwrap_or_else(|| self.settings.favorite_game.clone());
        let scan_key = self.current_gaming_scan_key();
        let manual = scan_key.1.clone();
        self.gaming_progress = Some(if manual.is_some() {
            GamingScanProgress::ProbingRelays { cluster_count: 0 }
        } else {
            GamingScanProgress::DetectingServer { game_name }
        });
        cx.notify();

        let game_only = self.settings.game_only_routing;
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        let tx_prog = tx.clone();
        let control = ScanControl::new(
            cancel,
            Some(Arc::new(move |progress| {
                let _ = tx_prog.send(AsyncUiEvent::GamingScanProgress { seq, progress });
            })),
        );

        self.tokio.spawn(async move {
            let res = if connect_best {
                ctrl.connect_gaming_best_auto_with_control(
                    &game_id,
                    manual.as_deref(),
                    game_only,
                    control,
                )
                .await
            } else {
                ctrl.scan_gaming_auto_with_control(&game_id, manual.as_deref(), control)
                    .await
                    .map(|report| (report, false))
            };
            let _ = tx.send(AsyncUiEvent::GamingScanDone {
                seq,
                connect_best,
                scan_key,
                res,
            });
        });
    }

    pub fn connect_gaming_candidate(
        &mut self,
        cand: &EndpointCandidate,
        report: &GamingScanReport,
        cx: &mut Context<Self>,
    ) {
        let cidrs = if self.settings.game_only_routing {
            report.game_cidrs.clone()
        } else {
            Vec::new()
        };
        self.connect_cluster(
            cand.cluster_id.clone(),
            Some(format!("{}:51820", cand.endpoint_ip)),
            Some(report.recommended_mtu),
            cidrs,
            false,
            cx,
        );
    }

    // ── Split Tunneling ─────────────────────────────────────────────────────────────────────

    pub fn refresh_split_statuses(&self, mode_override: Option<SplitMode>) {
        let modes: Vec<SplitMode> = match mode_override {
            Some(m) if m != SplitMode::Off => vec![m],
            Some(_) => Vec::new(),
            None => vec![SplitMode::Bypass, SplitMode::OnlyVpn],
        };
        for mode in modes {
            let apps = self.settings.split_tunnel.apps_for_mode(mode).to_vec();
            let ctrl = self.controller.clone();
            let tx = self.tx.clone();
            self.tokio.spawn(async move {
                let statuses = if apps.is_empty() {
                    Vec::new()
                } else {
                    ctrl.get_split_app_statuses(apps, mode).await
                };
                let _ = tx.send(AsyncUiEvent::SplitStatusesLoaded { mode, statuses });
            });
        }
    }

    pub fn discover_split_apps(&mut self, cx: &mut Context<Self>) {
        if self.discovering_apps {
            return;
        }
        self.discovering_apps = true;
        cx.notify();
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let apps = ctrl.discover_split_apps().await;
            let _ = tx.send(AsyncUiEvent::DesktopAppsDiscovered(apps));
        });
    }

    pub fn set_add_app_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.add_app_query != query {
            self.add_app_query = query;
            cx.notify();
        }
    }

    pub fn set_split_mode(&mut self, mode: SplitMode, cx: &mut Context<Self>) {
        if self.settings.split_tunnel.mode == mode {
            return;
        }
        self.scrolls.reset(Route::SplitTunnel);
        self.update_settings(
            |s| {
                s.split_tunnel.mode = mode;
                s.split_tunnel.sync_active_apps();
            },
            cx,
        );
    }

    pub fn set_split_app_enabled(
        &mut self,
        mode: SplitMode,
        app_id: String,
        enabled: bool,
        aliases: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let target_mode = if mode == SplitMode::OnlyVpn {
            SplitMode::OnlyVpn
        } else {
            SplitMode::Bypass
        };
        self.update_settings(
            |s| {
                let list = match target_mode {
                    SplitMode::OnlyVpn => &mut s.split_tunnel.only_vpn_apps,
                    _ => &mut s.split_tunnel.bypass_apps,
                };
                list.retain(|x| x != &app_id && !aliases.contains(x));
                if enabled {
                    list.push(app_id);
                }
                s.split_tunnel.mode = target_mode;
                s.split_tunnel.sync_active_apps();
            },
            cx,
        );
    }

    pub fn launch_split_app(&mut self, command: String, cx: &mut Context<Self>) {
        let mode = self.settings.split_tunnel.mode;
        let ctrl = self.controller.clone();
        let tx = self.tx.clone();
        self.tokio.spawn(async move {
            let res = ctrl.split_launch_app(&command, mode).await;
            if res.is_ok() {
                tokio::time::sleep(Duration::from_millis(450)).await;
            }
            let _ = tx.send(AsyncUiEvent::SplitAppLaunched { mode, res });
        });
        cx.notify();
    }

    // ── Async Event Dispatch ────────────────────────────────────────────────────────────────

    pub fn apply_async_event(&mut self, ev: AsyncUiEvent, cx: &mut Context<Self>) {
        match ev {
            AsyncUiEvent::DaemonStatus(env) => {
                let prev_state = self.daemon.status.state;
                let prev_endpoint = self.daemon.status.endpoint.clone();
                let prev_cluster = self.daemon.status.cluster_id.clone();
                self.daemon = env;
                let route_changed = self.daemon.status.state != prev_state
                    || self.daemon.status.endpoint != prev_endpoint
                    || self.daemon.status.cluster_id != prev_cluster;
                if self.daemon.status.state != prev_state {
                    let theme = self.theme();
                    sync_tray_status(&self.daemon.status, &theme, cx);
                }
                if route_changed {
                    self.user_location = None;
                    self.refresh_location();
                    if self.logged_in == Some(true)
                        && matches!(
                            self.daemon.status.state,
                            TunnelState::Protected | TunnelState::Disconnected
                        )
                        && (self.clusters.is_empty() || self.user_me.is_none())
                    {
                        self.bootstrap_authed_data();
                    }
                }
                if matches!(self.current_route(), Route::Settings | Route::SplitTunnel) {
                    self.refresh_split_statuses(None);
                }
            }
            AsyncUiEvent::AuthChecked {
                logged_in,
                settings,
                games,
            } => {
                self.settings = settings;
                self.games = games;
                self.palette = if self.settings.matugen {
                    dux_palette(self.settings.skin)
                } else {
                    None
                };
                let theme = self.theme();
                apply_palette(self.is_dark(), &theme, cx);
                sync_tray_theme(self.daemon.status.state, &theme, cx);
                self.logged_in = Some(logged_in);
                if logged_in {
                    self.bootstrap_authed_data();
                } else {
                    self.start_pair_flow(cx);
                }
                if !self.demo_mode
                    && self.settings.check_for_updates
                    && self.last_update_check.is_none()
                {
                    self.check_for_updates(cx);
                }
            }
            AsyncUiEvent::Bootstrapped {
                clusters,
                user_me,
                location,
                location_seq,
            } => {
                if let Some(list) = clusters {
                    self.clusters = list;
                    // Auto-expand active or selected country once so the city row is immediately visible.
                    if self.expanded_countries.is_empty()
                        && let Some(sel) = self.selected_cluster()
                        && let Some(country) = sel.country.clone().or_else(|| sel.country_code.clone())
                    {
                        self.expanded_countries.insert(country);
                    }
                }
                if let Some(me) = user_me {
                    self.user_me = Some(me);
                }
                if location_seq == self.location_req_seq
                    && let Some(loc) = location
                {
                    self.user_location = Some(loc);
                }
            }
            AsyncUiEvent::ServersRefreshed(res) => {
                self.servers_syncing = false;
                match res {
                    Ok(list) => {
                        self.clusters = list;
                        self.show_toast("Servers refreshed", false, cx);
                    }
                    Err(e) => self.show_toast(e, true, cx),
                }
            }
            AsyncUiEvent::UserLocationLoaded { seq, location } => {
                if seq == self.location_req_seq {
                    self.user_location = Some(location);
                }
            }
            AsyncUiEvent::PairCodeReady { seq, res } => {
                if seq != self.pair_flow_seq {
                    return;
                }
                self.pair_busy = false;
                match res {
                    Ok(resp) => {
                        self.pair_code = Some(resp.code);
                        self.pair_error = None;
                    }
                    Err(err) => {
                        self.pair_error = Some(err);
                    }
                }
            }
            AsyncUiEvent::PairAuthenticated { seq } => {
                if seq != self.pair_flow_seq {
                    return;
                }
                self.pair_busy = false;
                self.pair_error = None;
                self.logged_in = Some(true);
                self.bootstrap_authed_data();
            }
            AsyncUiEvent::PairError { seq, message } => {
                if seq != self.pair_flow_seq {
                    return;
                }
                self.pair_busy = false;
                self.pair_error = Some(message);
            }
            AsyncUiEvent::TunnelDone {
                res,
                pop_to_home,
                last_cluster_id,
            } => {
                self.tunnel_busy = false;
                self.connecting_cluster_id = None;
                match res {
                    Ok(status) => {
                        self.killswitch_pending = None;
                        self.daemon = DaemonEnvelope {
                            reachable: true,
                            status,
                            error: None,
                        };
                        if let Some(cid) = last_cluster_id {
                            self.settings.last_cluster_id = Some(cid);
                        }
                        self.user_location = None;
                        self.refresh_location();
                        if pop_to_home {
                            self.pop_to_home(cx);
                        }
                    }
                    Err(err) => {
                        self.refresh_daemon();
                        self.show_toast(err, true, cx);
                    }
                }
            }
            AsyncUiEvent::DisconnectDone {
                res,
                keep_killswitch,
            } => {
                self.tunnel_busy = false;
                match res {
                    Ok(status) => {
                        self.killswitch_pending = None;
                        self.daemon = DaemonEnvelope {
                            reachable: true,
                            status,
                            error: None,
                        };
                        self.settings.killswitch = keep_killswitch;
                        self.user_location = None;
                        self.refresh_location();
                    }
                    Err(err) => {
                        self.refresh_daemon();
                        self.show_toast(err, true, cx);
                    }
                }
            }
            AsyncUiEvent::KillswitchDone { seq, prev, res } => {
                if seq != self.killswitch_req_seq {
                    return;
                }
                self.killswitch_pending = None;
                match res {
                    Ok(status) => {
                        self.settings.killswitch = status.killswitch;
                        self.daemon = DaemonEnvelope {
                            reachable: true,
                            status,
                            error: None,
                        };
                    }
                    Err(err) => {
                        self.restore_network_settings(prev);
                        self.show_toast(err, true, cx);
                    }
                }
            }
            AsyncUiEvent::SettingsSaved(res) => match res {
                Ok(saved) => {
                    let mode = saved.split_tunnel.mode;
                    self.restore_network_settings(saved);
                    if mode != SplitMode::Off {
                        self.refresh_split_statuses(Some(mode));
                    }
                }
                Err(err) => self.show_toast(err, true, cx),
            },
            AsyncUiEvent::GamingScanProgress { seq, progress } => {
                if seq != self.gaming_scan_seq || self.gaming_run_mode == GamingRunMode::Idle {
                    return;
                }
                if let GamingScanProgress::DetectedServer {
                    ref label,
                    ref remote_ip,
                    remote_port,
                    ref protocol,
                } = progress
                {
                    self.gaming_detected_preview = Some((
                        label.clone(),
                        remote_ip.clone(),
                        remote_port,
                        protocol.clone(),
                    ));
                }
                self.gaming_progress = Some(progress);
            }
            AsyncUiEvent::GamingScanDone {
                seq,
                connect_best,
                scan_key,
                res,
            } => {
                if seq != self.gaming_scan_seq {
                    return;
                }
                self.gaming_run_mode = GamingRunMode::Idle;
                self.gaming_cancel = None;
                self.gaming_progress = None;
                self.gaming_detected_preview = None;
                match res {
                    Ok((report, connected)) => {
                        self.gaming_error = None;
                        self.gaming_report = Some(report);
                        self.gaming_report_key = Some(scan_key);
                        if connected {
                            self.user_location = None;
                            self.refresh_daemon();
                            self.refresh_location();
                            self.show_toast("Connected to fastest gaming route", false, cx);
                        } else if connect_best {
                            self.show_toast(
                                "Direct connection is faster — not connecting",
                                false,
                                cx,
                            );
                        }
                    }
                    Err(err) => {
                        self.gaming_error = Some(err);
                    }
                }
            }
            AsyncUiEvent::UpdateCheckDone { seq, status } => {
                if seq != self.update_req_seq {
                    return;
                }
                self.update_status = status;
            }
            AsyncUiEvent::UpdateAuthorizing { seq } => {
                if seq != self.update_req_seq {
                    return;
                }
                self.update_status = UpdateStatus::Authorizing;
            }
            AsyncUiEvent::UpdateInstallDone { seq, update, res } => {
                if seq != self.update_req_seq {
                    return;
                }
                match res {
                    Ok(bin_dir) => {
                        self.update_status = UpdateStatus::Installed(update.tag().to_string());
                        update::restart_gui_into(&bin_dir);
                        cx.defer(|cx| cx.quit());
                    }
                    Err(InstallError::Canceled) => {
                        update::clear_pending_reconnect();
                        self.update_status = UpdateStatus::Available(update);
                        self.show_toast("Update canceled", false, cx);
                    }
                    Err(err) => {
                        update::clear_pending_reconnect();
                        self.update_status = UpdateStatus::Failed(err.user_message());
                        self.show_toast(err.user_message(), true, cx);
                    }
                }
            }
            AsyncUiEvent::SplitStatusesLoaded { mode, statuses } => match mode {
                SplitMode::Bypass => self.split_statuses_bypass = statuses,
                SplitMode::OnlyVpn => self.split_statuses_only_vpn = statuses,
                SplitMode::Off => {}
            },
            AsyncUiEvent::DesktopAppsDiscovered(apps) => {
                self.discovering_apps = false;
                self.discovered_apps = apps;
            }
            AsyncUiEvent::SplitAppLaunched { mode, res } => match res {
                Ok(_) => {
                    self.refresh_split_statuses(Some(mode));
                }
                Err(err) => self.show_toast(err, true, cx),
            },
            AsyncUiEvent::SignedOut => {
                self.logged_in = Some(false);
                self.clusters.clear();
                self.user_me = None;
                self.user_location = None;
                self.gaming_report = None;
                self.gaming_report_key = None;
                self.gaming_error = None;
                self.split_statuses_bypass.clear();
                self.split_statuses_only_vpn.clear();
                self.pop_to_home(cx);
                self.start_pair_flow(cx);
            }
            AsyncUiEvent::TraySyncStatus(st) => {
                let theme = self.theme();
                sync_tray_status(&st, &theme, cx);
                return;
            }
            AsyncUiEvent::TryInstallDeferredTray => {
                // Handled in `spawn_store_pump` before reaching `apply_async_event`.
                return;
            }
        }
        // A tunnel transition can change the consequences of the requested action.
        if matches!(self.confirmation, Some(Confirmation::Killswitch { .. }))
            && self.confirmation != self.killswitch_change()
        {
            self.confirmation = None;
        }
        if self.confirmation == Some(Confirmation::DisconnectForDirect)
            && self.daemon.status.state != TunnelState::Protected
        {
            self.confirmation = None;
        }
        cx.notify();
    }
}

/// Spawns the foreground GPUI async pumps bridging Tokio events and the 1s Matugen/UI ticker.
pub fn spawn_store_pump(
    store: Entity<HadalStore>,
    mut rx: UnboundedReceiver<AsyncUiEvent>,
    install_tray_fn: impl Fn(&mut App) -> bool + 'static,
    cx: &mut App,
) {
    let store_ev = store.clone();
    cx.spawn(async move |cx| {
        while let Some(ev) = rx.recv().await {
            cx.update(|cx| {
                if matches!(ev, AsyncUiEvent::TryInstallDeferredTray) {
                    if !cx.has_global::<crate::tray::TrayHandle>() {
                        install_tray_fn(cx);
                    }
                    return;
                }
                store_ev.update(cx, |s, cx| s.apply_async_event(ev, cx));
            });
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            cx.update(|cx| {
                store.update(cx, HadalStore::tick_1s);
            });
        }
    })
    .detach();
}

pub fn set_auto_connect_enabled(settings: &mut AppSettings, enabled: bool) {
    settings.auto_connect = if enabled {
        AutoConnectMode::LastServer
    } else {
        AutoConnectMode::Off
    };
}

#[cfg(test)]
mod tests {
    use super::{Route, RouteScrolls, normalize_gaming_scan_key, resolve_killswitch_checked};
    use gpui::{Point, px};
    use hadal_core::TunnelState;

    #[test]
    fn route_scrolls_reset_only_target_and_bump_epoch() {
        let mut scrolls = RouteScrolls::default();
        scrolls.home.handle.set_offset(Point::new(px(0.0), px(-180.0)));
        scrolls
            .settings
            .handle
            .set_offset(Point::new(px(0.0), px(-240.0)));
        scrolls
            .split_tunnel
            .handle
            .set_offset(Point::new(px(0.0), px(-90.0)));

        // Pushing into SplitTunnel resets SplitTunnel only; parent Settings and Home survive.
        scrolls.reset(Route::SplitTunnel);
        assert_eq!(scrolls.split_tunnel.handle.offset().y, px(0.0));
        assert_eq!(scrolls.split_tunnel.epoch, 1);
        assert_eq!(scrolls.settings.handle.offset().y, px(-240.0));
        assert_eq!(scrolls.settings.epoch, 0);
        assert_eq!(scrolls.home.handle.offset().y, px(-180.0));

        // Returning to Home and pushing into Settings resets Settings to top while Home survives.
        scrolls.reset(Route::Settings);
        assert_eq!(scrolls.settings.handle.offset().y, px(0.0));
        assert_eq!(scrolls.settings.epoch, 1);
        assert_eq!(scrolls.home.handle.offset().y, px(-180.0));
        assert_eq!(scrolls.slot(Route::Settings).epoch, 1);
    }

    #[test]
    fn normalize_gaming_scan_key_tracks_game_and_manual_host_state() {
        assert_eq!(
            normalize_gaming_scan_key("Fortnite", false, "1.2.3.4"),
            ("fortnite".to_string(), None)
        );
        assert_eq!(
            normalize_gaming_scan_key("  valorant ", true, "   "),
            ("valorant".to_string(), None)
        );
        assert_eq!(
            normalize_gaming_scan_key("cs2", true, " 18.197.42.10 "),
            ("cs2".to_string(), Some("18.197.42.10".to_string()))
        );
    }

    #[test]
    fn resolve_killswitch_checked_tracks_optimistic_pending_and_live_daemon_state() {
        // Optimistic pending toggle overrides stale daemon status while IPC is in flight.
        assert!(!resolve_killswitch_checked(
            Some(false),
            true,
            TunnelState::Protected,
            true,
            false,
        ));
        assert!(resolve_killswitch_checked(
            Some(true),
            true,
            TunnelState::Disconnected,
            false,
            true,
        ));

        // While connected/locked with no pending toggle, live daemon state wins over stale settings
        // (e.g. external `hadal-cli killswitch off` must not stay stuck ON).
        assert!(!resolve_killswitch_checked(
            None,
            true,
            TunnelState::Protected,
            false,
            true,
        ));
        assert!(resolve_killswitch_checked(
            None,
            true,
            TunnelState::KillswitchLocked,
            true,
            false,
        ));

        // When disconnected or daemon-offline, reflect saved settings preference.
        assert!(resolve_killswitch_checked(
            None,
            true,
            TunnelState::Disconnected,
            false,
            true,
        ));
        assert!(!resolve_killswitch_checked(
            None,
            false,
            TunnelState::Protected,
            true,
            false,
        ));
    }
}
