use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use hadal_core::auth::{AuthResponse, RemoteCodeResponse, UserMe};
use hadal_core::{
    AppSettings, AutoConnectMode, Cluster, Coordinates, DaemonRequest, DaemonResponse,
    DaemonStatus, DesktopAppEntry, EndpointCandidate, GamingScanReport, RegisterPublicKeyResponse,
    SplitAppStatus, SplitMode, TunnelState, UserLocation, BYPASS_SLICE, VPN_SLICE,
};
use hadal_gui_lib::backend::{
    AccountApi, BoxFuture, DaemonBridge, DaemonIpcError, SettingsAndSplitBackend, StatusEmitter,
    TrayUpdater, WindowPresenter,
};
use hadal_gui_lib::hyprland::{
    build_popover_rule_lua, classify_socket2_event, HyprlandController, HyprlandTransport,
    Socket2Action, POPOVER_H, POPOVER_W,
};
use hadal_gui_lib::notifications::{
    format_connected_notification, ConnectionNotifier, NotificationTransport,
};
use hadal_gui_lib::state::{AppController, AppServices, DaemonEnvelope};
use hadal_gui_lib::theme::HadalTheme;
use hadal_gui_lib::tray::{
    format_tray_label, handle_tray_menu_action, render_tray_squid_svg, tray_icon_style,
};

type ConnectPrepareCall = (String, bool, Option<u16>, Option<String>, Option<u16>);
type ScanGamingCall = (String, String, Option<String>, Option<(f64, f64)>);

fn make_cluster(id: &str, location: &str, country: &str, load: u32) -> Cluster {
    Cluster {
        id: id.into(),
        country: Some(country.into()),
        country_code: None,
        region: None,
        region_code: None,
        location: Some(location.into()),
        connection_name: Some(format!("{id}.prod.surfshark.com")),
        pub_key: Some(format!("pk-{id}")),
        tags: vec![],
        load: Some(load),
        coordinates: Some(Coordinates {
            latitude: Some(50.11),
            longitude: Some(8.68),
        }),
        flag_url: None,
        cluster_type: None,
    }
}

struct FakeAccount {
    logged_in: AtomicBool,
    clusters: StdMutex<Vec<Cluster>>,
    cluster_fetches: AtomicUsize,
    cleared: AtomicUsize,
    registered_keys: StdMutex<Vec<String>>,
}

impl Default for FakeAccount {
    fn default() -> Self {
        Self {
            logged_in: AtomicBool::new(true),
            clusters: StdMutex::new(vec![
                make_cluster("de-fra", "Frankfurt", "Germany", 22),
                make_cluster("nl-ams", "Amsterdam", "Netherlands", 12),
            ]),
            cluster_fetches: AtomicUsize::new(0),
            cleared: AtomicUsize::new(0),
            registered_keys: StdMutex::new(Vec::new()),
        }
    }
}

impl AccountApi for FakeAccount {
    fn is_logged_in(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { self.logged_in.load(Ordering::SeqCst) })
    }

    fn create_remote_login(&self) -> BoxFuture<'_, Result<RemoteCodeResponse, String>> {
        Box::pin(async {
            Ok(RemoteCodeResponse {
                code: "HADAL99".into(),
                hash: "hash-99".into(),
                expires_at: Some(9_999_999),
            })
        })
    }

    fn poll_remote_login<'a>(
        &'a self,
        hash: &'a str,
    ) -> BoxFuture<'a, Result<AuthResponse, String>> {
        let valid = hash == "hash-99";
        Box::pin(async move {
            if valid {
                Ok(AuthResponse {
                    token: Some("pair-jwt".into()),
                    token_expires_at: None,
                    renew_token: Some("pair-ren".into()),
                    extra: Default::default(),
                })
            } else {
                Err("expired".into())
            }
        })
    }

    fn get_user_me(&self) -> BoxFuture<'_, Result<UserMe, String>> {
        Box::pin(async {
            Ok(UserMe {
                id: Some("u1".into()),
                email: Some("user@example.com".into()),
                status: Some("active".into()),
                expires_at: None,
                extra: Default::default(),
            })
        })
    }

    fn clear_session(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            self.logged_in.store(false, Ordering::SeqCst);
            self.cleared.fetch_add(1, Ordering::SeqCst);
        })
    }

    fn get_clusters(&self) -> BoxFuture<'_, Result<Vec<Cluster>, String>> {
        Box::pin(async {
            self.cluster_fetches.fetch_add(1, Ordering::SeqCst);
            Ok(self.clusters.lock().unwrap().clone())
        })
    }

    fn get_user_location(&self) -> BoxFuture<'_, Result<UserLocation, String>> {
        Box::pin(async {
            Ok(UserLocation {
                ip: "198.51.100.5".into(),
                isp: Some("Example ISP".into()),
                country_code: Some("DE".into()),
                country: Some("Germany".into()),
                region: None,
                city: Some("Frankfurt".into()),
                secured: false,
            })
        })
    }

    fn register_public_key<'a>(
        &'a self,
        pub_key: &'a str,
    ) -> BoxFuture<'a, Result<RegisterPublicKeyResponse, String>> {
        let key = pub_key.to_string();
        Box::pin(async move {
            self.registered_keys.lock().unwrap().push(key);
            Ok(RegisterPublicKeyResponse {
                ip: Some("10.14.0.9".into()),
                extra: Default::default(),
            })
        })
    }
}

#[derive(Default)]
struct FakeDaemon {
    unreachable: AtomicBool,
    reject_update_split: AtomicBool,
    status: StdMutex<DaemonStatus>,
    sent_requests: StdMutex<Vec<DaemonRequest>>,
    prepare_calls: StdMutex<Vec<ConnectPrepareCall>>,
    scan_calls: StdMutex<Vec<ScanGamingCall>>,
    auto_scan_calls: StdMutex<Vec<String>>,
    scan_report: StdMutex<Option<GamingScanReport>>,
    auto_scan_report: StdMutex<Option<GamingScanReport>>,
}

impl DaemonBridge for FakeDaemon {
    fn query_status(&self) -> BoxFuture<'_, Result<DaemonStatus, DaemonIpcError>> {
        Box::pin(async {
            if self.unreachable.load(Ordering::SeqCst) {
                return Err(DaemonIpcError::unreachable(
                    "Cannot reach hadald at /run/hadald/hadald.sock",
                ));
            }
            Ok(self.status.lock().unwrap().clone())
        })
    }

    fn send(&self, req: DaemonRequest) -> BoxFuture<'_, Result<DaemonResponse, DaemonIpcError>> {
        Box::pin(async move {
            self.sent_requests.lock().unwrap().push(req.clone());
            if self.unreachable.load(Ordering::SeqCst) {
                return Err(DaemonIpcError::unreachable(
                    "Cannot reach hadald at /run/hadald/hadald.sock",
                ));
            }
            if self.reject_update_split.load(Ordering::SeqCst)
                && matches!(req, DaemonRequest::UpdateSplitTunnel(_))
            {
                return Err(DaemonIpcError::rejected("nft rule error"));
            }

            let mut guard = self.status.lock().unwrap();
            match req {
                DaemonRequest::Connect(spec) => {
                    guard.state = TunnelState::Protected;
                    guard.cluster_id = spec.cluster_id;
                    guard.domain = Some(spec.domain);
                    guard.endpoint = Some(format!("{}:{}", spec.endpoint_ip, spec.endpoint_port));
                    guard.location = spec.location;
                    guard.country = spec.country;
                    guard.mtu = Some(spec.mtu);
                    guard.killswitch = spec.killswitch;
                    guard.ipv6_block = spec.ipv6_block;
                    guard.bypass_lan = spec.bypass_lan;
                    guard.boot_locked = false;
                    guard.split_mode = spec.split_mode;
                    guard.split_cgroup_paths = spec.split_cgroup_paths;
                    guard.game_only_cidrs = spec.game_only_cidrs;
                    Ok(DaemonResponse::Status(guard.clone()))
                }
                DaemonRequest::Disconnect { keep_killswitch } => {
                    guard.killswitch = keep_killswitch;
                    guard.boot_locked = false;
                    guard.state = if keep_killswitch {
                        TunnelState::KillswitchLocked
                    } else {
                        TunnelState::Disconnected
                    };
                    guard.endpoint = None;
                    guard.game_only_cidrs.clear();
                    Ok(DaemonResponse::Status(guard.clone()))
                }
                DaemonRequest::SetKillswitch {
                    enabled,
                    ipv6_block,
                    bypass_lan,
                } => {
                    guard.killswitch = enabled;
                    guard.ipv6_block = ipv6_block;
                    guard.bypass_lan = bypass_lan;
                    guard.boot_locked = false;
                    if guard.state != TunnelState::Protected {
                        guard.state = if enabled {
                            TunnelState::KillswitchLocked
                        } else {
                            TunnelState::Disconnected
                        };
                    }
                    Ok(DaemonResponse::Status(guard.clone()))
                }
                DaemonRequest::UpdateSplitTunnel(cfg) => {
                    guard.split_mode = cfg.mode;
                    guard.split_cgroup_paths = cfg.cgroup_paths;
                    guard.game_only_cidrs = cfg.game_only_cidrs;
                    Ok(DaemonResponse::Status(guard.clone()))
                }
                DaemonRequest::ResetAppSockets { .. } | DaemonRequest::Shutdown => {
                    Ok(DaemonResponse::Ok)
                }
                _ => Ok(DaemonResponse::Status(guard.clone())),
            }
        })
    }

    fn prepare_connect_target<'a>(
        &'a self,
        domain: &'a str,
        auto_mtu: bool,
        manual_mtu: Option<u16>,
        endpoint_override: Option<&'a str>,
        mtu_override: Option<u16>,
    ) -> BoxFuture<'a, Result<(String, u16, u16), String>> {
        self.prepare_calls.lock().unwrap().push((
            domain.to_string(),
            auto_mtu,
            manual_mtu,
            endpoint_override.map(ToString::to_string),
            mtu_override,
        ));
        let ip = endpoint_override
            .and_then(|s| s.split(':').next())
            .unwrap_or("192.0.2.50")
            .to_string();
        let mtu = mtu_override.or(manual_mtu).unwrap_or(1412);
        Box::pin(async move { Ok((ip, 51820, mtu)) })
    }

    fn scan_gaming<'a>(
        &'a self,
        _clusters: &'a [Cluster],
        game_id: &'a str,
        region_id: &'a str,
        custom_host: Option<&'a str>,
        user_coords: Option<(f64, f64)>,
    ) -> BoxFuture<'a, Result<GamingScanReport, String>> {
        self.scan_calls.lock().unwrap().push((
            game_id.to_string(),
            region_id.to_string(),
            custom_host.map(ToString::to_string),
            user_coords,
        ));
        let report = self.scan_report.lock().unwrap().clone();
        Box::pin(async move { report.ok_or_else(|| "no report".to_string()) })
    }

    fn detect_and_scan_gaming<'a>(
        &'a self,
        _clusters: &'a [Cluster],
        game_id: &'a str,
        _user_coords: Option<(f64, f64)>,
    ) -> BoxFuture<'a, Result<GamingScanReport, String>> {
        self.auto_scan_calls.lock().unwrap().push(game_id.to_string());
        let report = self.auto_scan_report.lock().unwrap().clone();
        Box::pin(async move {
            report.ok_or_else(|| format!("No active match server detected for {game_id}"))
        })
    }
}

#[derive(Default)]
struct FakeSettingsSplit {
    settings: StdMutex<AppSettings>,
    moved_pids: StdMutex<Vec<u32>>,
    reconcile_calls: StdMutex<Vec<(Vec<String>, SplitMode)>>,
    status_slices: StdMutex<Vec<Option<&'static str>>>,
    launched: StdMutex<Vec<(String, String)>>,
}

impl SettingsAndSplitBackend for FakeSettingsSplit {
    fn load_settings(&self) -> AppSettings {
        self.settings.lock().unwrap().clone()
    }

    fn save_settings(&self, settings: &AppSettings) -> Result<(), String> {
        *self.settings.lock().unwrap() = settings.clone();
        Ok(())
    }

    fn ensure_user_slice_dir(&self, slice: &str) -> Option<String> {
        Some(format!("user.slice/user-1000.slice/app.slice/{slice}"))
    }

    fn resolve_app_aliases(&self, apps: Vec<String>) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async move { apps })
    }

    fn reconcile_split_slices(&self, apps: Vec<String>, mode: SplitMode) -> BoxFuture<'_, Vec<u32>> {
        self.reconcile_calls.lock().unwrap().push((apps, mode));
        Box::pin(async { self.moved_pids.lock().unwrap().clone() })
    }

    fn discover_desktop_apps(&self) -> BoxFuture<'_, Vec<DesktopAppEntry>> {
        Box::pin(async {
            vec![DesktopAppEntry {
                id: "steam".into(),
                name: "Steam".into(),
                exec: "steam".into(),
                bin: "steam".into(),
                wm_class: Some("steam".into()),
                running: true,
            }]
        })
    }

    fn app_statuses(
        &self,
        apps: Vec<String>,
        slice: Option<&'static str>,
    ) -> BoxFuture<'_, Vec<SplitAppStatus>> {
        self.status_slices.lock().unwrap().push(slice);
        Box::pin(async move {
            apps.into_iter()
                .map(|app| SplitAppStatus {
                    display_name: app.clone(),
                    name: app,
                    running: true,
                    pids: vec![123],
                    in_split_slice: slice.is_some(),
                    slice: slice.map(ToString::to_string),
                })
                .collect()
        })
    }

    fn launch_app_in_slice(&self, command: &str, slice: &str) -> Result<u32, String> {
        self.launched
            .lock()
            .unwrap()
            .push((command.to_string(), slice.to_string()));
        Ok(4242)
    }
}

#[derive(Default)]
struct FakeTray {
    updates: StdMutex<Vec<DaemonStatus>>,
}

impl TrayUpdater for FakeTray {
    fn update_status<'a>(&'a self, status: &'a DaemonStatus) -> BoxFuture<'a, ()> {
        let st = status.clone();
        Box::pin(async move {
            self.updates.lock().unwrap().push(st);
        })
    }
}

#[derive(Default)]
struct FakeEmitter {
    events: StdMutex<Vec<DaemonEnvelope>>,
}

impl StatusEmitter for FakeEmitter {
    fn emit_daemon_status(&self, env: &DaemonEnvelope) {
        self.events.lock().unwrap().push(env.clone());
    }
}

#[derive(Default)]
struct FakeNotifier {
    notes: StdMutex<Vec<(String, String)>>,
}

impl NotificationTransport for FakeNotifier {
    fn notify_connected<'a>(&'a self, summary: &'a str, body: &'a str) -> BoxFuture<'a, ()> {
        let s = summary.to_string();
        let b = body.to_string();
        Box::pin(async move {
            self.notes.lock().unwrap().push((s, b));
        })
    }
}

#[derive(Default)]
struct FakePresenter {
    toggles: AtomicUsize,
    unlock_requests: AtomicUsize,
    exits: AtomicUsize,
}

impl WindowPresenter for FakePresenter {
    fn toggle_main_window(&self, _click_hint: Option<(i32, i32)>) {
        self.toggles.fetch_add(1, Ordering::SeqCst);
    }
    fn request_killswitch_unlock(&self) {
        self.unlock_requests.fetch_add(1, Ordering::SeqCst);
    }
    fn exit_app(&self) {
        self.exits.fetch_add(1, Ordering::SeqCst);
    }
}

struct ControllerHarness {
    ctrl: AppController,
    account: Arc<FakeAccount>,
    daemon: Arc<FakeDaemon>,
    settings_split: Arc<FakeSettingsSplit>,
    tray: Arc<FakeTray>,
    emitter: Arc<FakeEmitter>,
    notifier: Arc<FakeNotifier>,
}

fn new_harness() -> ControllerHarness {
    let account = Arc::new(FakeAccount::default());
    let daemon = Arc::new(FakeDaemon::default());
    let settings_split = Arc::new(FakeSettingsSplit::default());
    let tray = Arc::new(FakeTray::default());
    let emitter = Arc::new(FakeEmitter::default());
    let notifier = Arc::new(FakeNotifier::default());
    let ctrl = AppController::new(AppServices {
        account: account.clone(),
        daemon: daemon.clone(),
        settings_split: settings_split.clone(),
        notifier_transport: notifier.clone(),
        tray: tray.clone(),
        emitter: emitter.clone(),
    });
    ControllerHarness {
        ctrl,
        account,
        daemon,
        settings_split,
        tray,
        emitter,
        notifier,
    }
}

fn sample_gaming_report() -> GamingScanReport {
    GamingScanReport {
        game_id: "fortnite".into(),
        region_id: "eu-de".into(),
        target_host: "ping-de.ds.on.epicgames.com".into(),
        resolved_target_ip: Some("3.66.90.29".into()),
        baseline_direct: None,
        active_tunnel_ping: None,
        active_tunnel_label: None,
        wan_pmtu: 1500,
        recommended_mtu: 1420,
        candidates: vec![EndpointCandidate {
            cluster_id: "de-fra".into(),
            domain: "de-fra.prod.surfshark.com".into(),
            endpoint_ip: "156.146.33.77".into(),
            location: "Frankfurt".into(),
            country: "Germany".into(),
            load: Some(22),
            direct_rtt_ms: 21.0,
            estimated_total_ms: 29.0,
            verified_tunnel_ms: Some(28.5),
            verified_mdev_ms: Some(0.3),
            verified_loss_pct: Some(0.0),
        }],
        game_cidrs: vec!["3.66.90.0/24".into()],
        detected_server: None,
        resolved_region_label: None,
    }
}

#[tokio::test]
async fn auth_server_cache_connect_disconnect_and_killswitch_lifecycle() {
    let h = new_harness();

    assert!(h.ctrl.is_logged_in().await);
    assert_eq!(h.ctrl.create_remote_login().await.unwrap().code, "HADAL99");
    assert_eq!(
        h.ctrl.poll_remote_login("hash-99").await.unwrap().token.as_deref(),
        Some("pair-jwt")
    );
    assert_eq!(
        h.ctrl.get_user_me().await.unwrap().email.as_deref(),
        Some("user@example.com")
    );
    assert_eq!(h.ctrl.get_user_location().await.unwrap().ip, "198.51.100.5");

    // Cluster caching + forced refresh + logout cache eviction
    let first = h.ctrl.resolve_clusters(false).await.unwrap();
    let second = h.ctrl.resolve_clusters(false).await.unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(second.len(), 2);
    assert_eq!(h.account.cluster_fetches.load(Ordering::SeqCst), 1);

    let _ = h.ctrl.resolve_clusters(true).await.unwrap();
    assert_eq!(h.account.cluster_fetches.load(Ordering::SeqCst), 2);

    h.ctrl.logout().await.unwrap();
    assert!(!h.ctrl.is_logged_in().await);
    let _ = h.ctrl.resolve_clusters(false).await.unwrap();
    assert_eq!(h.account.cluster_fetches.load(Ordering::SeqCst), 3);

    // Quick connect selects lowest-load server (nl-ams = 12) when last_cluster_id is None
    let qc = h.ctrl.quick_connect().await.unwrap();
    assert_eq!(qc.state, TunnelState::Protected);
    assert_eq!(qc.cluster_id.as_deref(), Some("nl-ams"));
    assert_eq!(
        h.settings_split.settings.lock().unwrap().last_cluster_id.as_deref(),
        Some("nl-ams")
    );
    assert_eq!(h.account.registered_keys.lock().unwrap().len(), 1);
    assert_eq!(h.tray.updates.lock().unwrap().len(), 1);
    assert_eq!(h.notifier.notes.lock().unwrap().len(), 1);
    assert_eq!(h.emitter.events.lock().unwrap().len(), 1);

    // Explicit cluster connect validates missing fields & forwards overrides
    let err_missing = h
        .ctrl
        .connect_cluster("does-not-exist", None, None, vec![])
        .await
        .unwrap_err();
    assert!(err_missing.contains("not found"));

    h.account.clusters.lock().unwrap().push(Cluster {
        id: "broken-dom".into(),
        connection_name: None,
        ..make_cluster("broken-dom", "X", "Y", 1)
    });
    h.account.clusters.lock().unwrap().push(Cluster {
        id: "broken-pk".into(),
        pub_key: None,
        ..make_cluster("broken-pk", "X", "Y", 1)
    });
    h.ctrl.resolve_clusters(true).await.unwrap();
    assert!(h
        .ctrl
        .connect_cluster("broken-dom", None, None, vec![])
        .await
        .unwrap_err()
        .contains("no WireGuard domain"));
    assert!(h
        .ctrl
        .connect_cluster("broken-pk", None, None, vec![])
        .await
        .unwrap_err()
        .contains("no WireGuard public key"));

    let st = h
        .ctrl
        .connect_cluster(
            "de-fra",
            Some("198.51.100.88:51820"),
            Some(1400),
            vec!["3.66.0.0/16".into()],
        )
        .await
        .unwrap();
    assert_eq!(st.endpoint.as_deref(), Some("198.51.100.88:51820"));
    assert_eq!(st.mtu, Some(1400));
    assert_eq!(st.game_only_cidrs, vec!["3.66.0.0/16"]);

    // Disconnect & SetKillswitch persist settings + respect ipv6_block & bypass_lan
    let ks_st = h.ctrl.set_killswitch(false, true, false).await.unwrap();
    assert!(!ks_st.killswitch);
    assert!(ks_st.ipv6_block);
    assert!(!ks_st.bypass_lan);

    let disc = h.ctrl.disconnect_tunnel(true).await.unwrap();
    assert_eq!(disc.state, TunnelState::KillswitchLocked);
    assert!(h.settings_split.settings.lock().unwrap().killswitch);
}

#[tokio::test]
async fn settings_sync_split_tunnel_gaming_polling_and_tray_actions() {
    let h = new_harness();
    *h.daemon.status.lock().unwrap() = DaemonStatus {
        state: TunnelState::Protected,
        cluster_id: Some("de-fra".into()),
        location: Some("Frankfurt".into()),
        country: Some("Germany".into()),
        domain: Some("de-fra.prod.surfshark.com".into()),
        game_only_cidrs: vec!["3.66.0.0/16".into()],
        ..DaemonStatus::default()
    };
    *h.settings_split.moved_pids.lock().unwrap() = vec![701, 702];

    // 1. Save settings preserves custom cgroups, clears stale managed slice, preserves game CIDRs, syncs killswitch & resets sockets
    let mut next = AppSettings {
        killswitch: true,
        ipv6_block: false,
        bypass_lan: false,
        ..AppSettings::default()
    };
    next.split_tunnel.mode = SplitMode::OnlyVpn;
    next.split_tunnel.only_vpn_apps = vec!["steam".into()];
    next.split_tunnel.cgroup_paths = vec![
        "custom.slice/pinned.scope".into(),
        format!("user.slice/{BYPASS_SLICE}"),
    ];
    let saved = h.ctrl.save_settings_and_sync(next).await.unwrap();
    assert!(saved.split_tunnel.cgroup_paths.contains(&"custom.slice/pinned.scope".into()));
    assert!(!saved
        .split_tunnel
        .cgroup_paths
        .iter()
        .any(|p| p.ends_with(BYPASS_SLICE)));
    assert!(saved
        .split_tunnel
        .cgroup_paths
        .iter()
        .any(|p| p.ends_with(VPN_SLICE)));
    assert_eq!(
        h.settings_split.reconcile_calls.lock().unwrap().as_slice(),
        &[(vec!["steam".into()], SplitMode::OnlyVpn)]
    );

    let sent = h.daemon.sent_requests.lock().unwrap().clone();
    assert!(sent.iter().any(|r| matches!(
        r,
        DaemonRequest::UpdateSplitTunnel(cfg) if cfg.game_only_cidrs == vec!["3.66.0.0/16"]
    )));
    assert!(sent.iter().any(|r| matches!(
        r,
        DaemonRequest::SetKillswitch { enabled: true, ipv6_block: false, bypass_lan: false }
    )));
    assert!(sent.iter().any(|r| matches!(
        r,
        DaemonRequest::ResetAppSockets { pids } if pids == &vec![701, 702]
    )));

    // Reachable daemon rejection must surface as Err; unreachable daemon must succeed locally
    h.daemon.reject_update_split.store(true, Ordering::SeqCst);
    let rej_err = h
        .ctrl
        .save_settings_and_sync(saved.clone())
        .await
        .unwrap_err();
    assert!(rej_err.contains("nft rule error"));

    h.daemon.unreachable.store(true, Ordering::SeqCst);
    assert!(h.ctrl.save_settings_and_sync(saved.clone()).await.is_ok());

    // 2. split_launch_app launches in right slice and syncs daemon when reachable
    h.daemon.unreachable.store(false, Ordering::SeqCst);
    h.daemon.reject_update_split.store(false, Ordering::SeqCst);
    let pid = h
        .ctrl
        .split_launch_app("steam", SplitMode::OnlyVpn)
        .await
        .unwrap();
    assert_eq!(pid, 4242);
    assert_eq!(
        h.settings_split.launched.lock().unwrap().as_slice(),
        &[("steam".into(), VPN_SLICE.into())]
    );
    let apps = h
        .ctrl
        .get_split_app_statuses(vec!["steam".into()], SplitMode::Bypass)
        .await;
    assert_eq!(apps.len(), 1);
    assert_eq!(h.ctrl.discover_split_apps().await.len(), 1);

    // 3. Gaming scan + connect_gaming_best + gaming_quick_connect
    // Calling get_user_location() while unsecured caches the player's real coords for Protected scans.
    let _ = h.ctrl.get_user_location().await.unwrap();
    *h.daemon.scan_report.lock().unwrap() = Some(sample_gaming_report());
    let report = h
        .ctrl
        .scan_gaming("fortnite", "eu-de", Some("   "))
        .await
        .unwrap();
    assert_eq!(report.wan_pmtu, 1500);
    {
        let calls = h.daemon.scan_calls.lock().unwrap();
        let last = calls.last().unwrap();
        assert_eq!(last.2, None);
        assert_eq!(last.3, Some((50.11, 8.68)));
    }

    let g_rep = h
        .ctrl
        .connect_gaming_best("fortnite", "eu-de", Some("1.2.3.4"), true)
        .await
        .unwrap();
    assert_eq!(g_rep.recommended_mtu, 1420);
    let conn_status = h.daemon.status.lock().unwrap().clone();
    assert_eq!(conn_status.endpoint.as_deref(), Some("156.146.33.77:51820"));
    assert_eq!(conn_status.mtu, Some(1420));
    assert_eq!(conn_status.game_only_cidrs, vec!["3.66.90.0/24"]);

    // 4. poll_once passive startup suppresses spurious initial notification, then area change fires notification once
    let h_poll = new_harness();
    *h_poll.daemon.status.lock().unwrap() = DaemonStatus {
        state: TunnelState::Protected,
        cluster_id: Some("de-fra".into()),
        location: Some("Frankfurt".into()),
        country: Some("Germany".into()),
        ..DaemonStatus::default()
    };
    h_poll.ctrl.poll_once().await;
    assert!(h_poll.notifier.notes.lock().unwrap().is_empty());
    assert_eq!(h_poll.emitter.events.lock().unwrap().len(), 1);

    // Repeating identical poll does not re-emit
    h_poll.ctrl.poll_once().await;
    assert_eq!(h_poll.emitter.events.lock().unwrap().len(), 1);

    // Switching server area triggers 1 notification + new emission
    *h_poll.daemon.status.lock().unwrap() = DaemonStatus {
        state: TunnelState::Protected,
        cluster_id: Some("nl-ams".into()),
        location: Some("Amsterdam".into()),
        country: Some("Netherlands".into()),
        ..DaemonStatus::default()
    };
    h_poll.ctrl.poll_once().await;
    assert_eq!(h_poll.notifier.notes.lock().unwrap().len(), 1);
    assert_eq!(
        h_poll.notifier.notes.lock().unwrap()[0].0,
        "Connected to Amsterdam, Netherlands"
    );
    assert_eq!(h_poll.emitter.events.lock().unwrap().len(), 2);

    // 5. Tray menu actions
    let presenter = Arc::new(FakePresenter::default());
    handle_tray_menu_action("toggle", &h.ctrl, presenter.as_ref()).await;
    // Disconnect from Protected respects killswitch=true -> KillswitchLocked
    handle_tray_menu_action("disconnect", &h.ctrl, presenter.as_ref()).await;
    assert_eq!(
        h.daemon.status.lock().unwrap().state,
        TunnelState::KillswitchLocked
    );
    // Unlocking from the tray requires confirmation in the popover.
    handle_tray_menu_action("disconnect", &h.ctrl, presenter.as_ref()).await;
    assert_eq!(presenter.unlock_requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        h.daemon.status.lock().unwrap().state,
        TunnelState::KillswitchLocked
    );
    handle_tray_menu_action("quick_connect", &h.ctrl, presenter.as_ref()).await;
    handle_tray_menu_action("gaming_connect", &h.ctrl, presenter.as_ref()).await;
    handle_tray_menu_action("quit", &h.ctrl, presenter.as_ref()).await;
    assert_eq!(presenter.toggles.load(Ordering::SeqCst), 1);
    assert_eq!(presenter.exits.load(Ordering::SeqCst), 1);
}

#[test]
fn tray_squid_svg_styles_and_label_formatting_cover_all_tunnel_states() {
    let dark = HadalTheme::dark();
    let protected = tray_icon_style(TunnelState::Protected, &dark);
    let connecting = tray_icon_style(TunnelState::Connecting, &dark);
    let locked = tray_icon_style(TunnelState::KillswitchLocked, &dark);
    let disconnected = tray_icon_style(TunnelState::Disconnected, &dark);

    assert_eq!(protected.opacity_pct, 100);
    assert_eq!(connecting.color_rgb, protected.color_rgb);
    assert_eq!(connecting.opacity_pct, 72);
    assert_eq!(locked.opacity_pct, 100);
    assert_ne!(locked.color_rgb, protected.color_rgb);
    assert_eq!(disconnected.opacity_pct, 40);

    for state in [
        TunnelState::Protected,
        TunnelState::Connecting,
        TunnelState::KillswitchLocked,
        TunnelState::Disconnected,
    ] {
        let svg = render_tray_squid_svg(state, &dark);
        assert!(svg.contains(r#"viewBox="0 0 32 32""#));
        assert!(svg.contains(r#"fill-rule="evenodd""#));
        assert!(svg.contains(r#"matrix(-1 0 0 1 32 0)"#));
    }

    assert_eq!(
        format_tray_label(&DaemonStatus {
            state: TunnelState::Protected,
            location: Some("Frankfurt".into()),
            ..DaemonStatus::default()
        }),
        "Protected · Frankfurt"
    );
    assert_eq!(
        format_tray_label(&DaemonStatus {
            state: TunnelState::Connecting,
            ..DaemonStatus::default()
        }),
        "Connecting tunnel…"
    );
    assert_eq!(
        format_tray_label(&DaemonStatus {
            state: TunnelState::KillswitchLocked,
            ..DaemonStatus::default()
        }),
        "Killswitch Locked"
    );
    assert_eq!(
        format_tray_label(&DaemonStatus::default()),
        "Disconnected"
    );
}

struct FakeHyprTransport {
    enabled: bool,
    monitors_json: String,
    cursor_json: String,
    clients_sequence: StdMutex<Vec<String>>,
    evals: StdMutex<Vec<String>>,
    pid: u32,
}

impl HyprlandTransport for FakeHyprTransport {
    fn is_hyprland(&self) -> bool {
        self.enabled
    }

    fn query_raw_json(&self, subcmd: &str) -> Option<String> {
        match subcmd {
            "monitors" => Some(self.monitors_json.clone()),
            "cursorpos" => Some(self.cursor_json.clone()),
            "clients" => {
                let mut seq = self.clients_sequence.lock().unwrap();
                if seq.len() > 1 {
                    Some(seq.remove(0))
                } else {
                    seq.first().cloned()
                }
            }
            _ => None,
        }
    }

    fn eval_lua(&self, lua: &str) {
        self.evals.lock().unwrap().push(lua.to_string());
    }

    fn current_pid(&self) -> u32 {
        self.pid
    }

    fn socket2_path(&self) -> Option<std::path::PathBuf> {
        None
    }
}

#[test]
fn hyprland_layout_window_snapping_and_notifier_invariants() {
    assert_eq!(
        classify_socket2_event("configreloaded>>1"),
        Socket2Action::ConfigReloaded
    );
    assert_eq!(
        classify_socket2_event("openwindow>>0xabc,1,hadal-gui,Hadal VPN"),
        Socket2Action::HadalWindowOpened
    );
    assert_eq!(
        classify_socket2_event("openwindow>>0xabc,1,firefox,Mozilla"),
        Socket2Action::Ignore
    );
    assert!(build_popover_rule_lua(Some((120, 48)))
        .contains(&format!("size = {{ {POPOVER_W}, {POPOVER_H} }}, move = \"120 48\"")));

    // Scaled & rotated secondary monitor with top bar reserved=40px
    let transport = Arc::new(FakeHyprTransport {
        enabled: true,
        monitors_json: serde_json::json!([
            {"x": 0, "y": 0, "width": 1920, "height": 1080, "scale": 1.0, "reserved": [0, 0, 0, 44], "focused": true},
            {"x": 1920, "y": 0, "width": 2160, "height": 3840, "scale": 1.5, "transform": 1, "reserved": [0, 40, 0, 0], "focused": false}
        ])
        .to_string(),
        cursor_json: r#"{"x": 3000, "y": 20}"#.into(),
        clients_sequence: StdMutex::new(vec![
            "[]".into(),
            serde_json::json!([
                {"address": "0x11", "pid": 9999, "mapped": true, "tags": []},
                {"address": "0x22", "pid": 4242, "mapped": true, "tags": []}
            ])
            .to_string(),
        ]),
        evals: StdMutex::new(Vec::new()),
        pid: 4242,
    });

    let hypr = HyprlandController::new(transport.clone());
    // Logical size of monitor 2 after transform=1 + scale=1.5 is (2560, 1440), top reserved=40 => y = 0 + 40 + 10 = 50
    let pos = hypr.compute_tray_popover_pos(Some((3000, 20))).unwrap();
    assert_eq!(pos, (3000 - POPOVER_W / 2, 50));

    assert!(hypr.snap_window_to_tray_with_attempts(Some((3000, 20)), 3, Duration::ZERO));
    let evals = transport.evals.lock().unwrap();
    assert!(evals.iter().any(|l| l.contains("hl.window_rule")));
    assert!(evals
        .iter()
        .any(|l| l.contains("address:0x22") && l.contains(&format!("y = {}", pos.1))));
    drop(evals);

    hypr.handle_socket2_event("configreloaded");
    assert!(transport.evals.lock().unwrap().len() >= 3);

    // ConnectionNotifier + Game-only detail formatting
    let mut notifier = ConnectionNotifier::default();
    let game_st = DaemonStatus {
        state: TunnelState::Protected,
        cluster_id: Some("de-fra".into()),
        location: Some("Frankfurt".into()),
        country: Some("Germany".into()),
        domain: Some("de-fra.prod.surfshark.com".into()),
        mtu: Some(1412),
        game_only_cidrs: vec!["3.66.0.0/16".into()],
        ..DaemonStatus::default()
    };
    let (summary, body) = format_connected_notification(&game_st).unwrap();
    assert_eq!(summary, "Connected to Frankfurt, Germany");
    assert!(body.contains("MTU 1412"));
    assert!(body.contains("Game-only"));

    // Passive poll suppresses initial alert; unreachable resets baseline so recovery alerts once
    assert_eq!(notifier.record_and_check(true, &game_st, false), None);
    assert_eq!(notifier.record_and_check(false, &game_st, false), None);
    assert!(notifier.record_and_check(true, &game_st, false).is_some());
}

#[tokio::test]
async fn startup_auto_connect_respects_mode_auth_daemon_reachability_and_existing_state() {
    let h = new_harness();

    // 1. Disabled by default -> skips cleanly
    assert!(!h.ctrl.run_startup_auto_connect().await.unwrap());
    assert!(h.daemon.sent_requests.lock().unwrap().is_empty());

    // 2. Enabled (LastServer) while logged out -> skips cleanly
    h.settings_split.settings.lock().unwrap().auto_connect = AutoConnectMode::LastServer;
    h.account.logged_in.store(false, Ordering::SeqCst);
    assert!(!h.ctrl.run_startup_auto_connect().await.unwrap());
    assert!(h.daemon.sent_requests.lock().unwrap().is_empty());

    // 3. Logged in while daemon unreachable -> returns Err so startup loop retries
    h.account.logged_in.store(true, Ordering::SeqCst);
    h.daemon.unreachable.store(true, Ordering::SeqCst);
    assert!(h.ctrl.run_startup_auto_connect().await.is_err());

    // 4. Already Protected or manually KillswitchLocked (boot_locked=false) -> skips without disrupting
    h.daemon.unreachable.store(false, Ordering::SeqCst);
    {
        let mut st = h.daemon.status.lock().unwrap();
        st.state = TunnelState::KillswitchLocked;
        st.boot_locked = false;
    }
    assert!(!h.ctrl.run_startup_auto_connect().await.unwrap());
    h.daemon.status.lock().unwrap().state = TunnelState::Protected;
    assert!(!h.ctrl.run_startup_auto_connect().await.unwrap());

    // 4b. Boot-time KillswitchLocked (boot_locked=true) -> auto-connects seamlessly and clears boot_locked
    {
        let mut st = h.daemon.status.lock().unwrap();
        st.state = TunnelState::KillswitchLocked;
        st.killswitch = true;
        st.boot_locked = true;
    }
    h.settings_split.settings.lock().unwrap().last_cluster_id = Some("de-fra".into());
    assert!(h.ctrl.run_startup_auto_connect().await.unwrap());
    {
        let st = h.daemon.status.lock().unwrap();
        assert_eq!(st.state, TunnelState::Protected);
        assert!(!st.boot_locked);
        assert_eq!(st.cluster_id.as_deref(), Some("de-fra"));
    }

    // 5. Disconnected + LastServer -> connects to saved last_cluster_id
    h.daemon.status.lock().unwrap().state = TunnelState::Disconnected;
    h.settings_split.settings.lock().unwrap().last_cluster_id = Some("de-fra".into());
    assert!(h.ctrl.run_startup_auto_connect().await.unwrap());
    assert_eq!(h.daemon.status.lock().unwrap().state, TunnelState::Protected);
    assert_eq!(
        h.daemon.status.lock().unwrap().cluster_id.as_deref(),
        Some("de-fra")
    );

    // 6. Disconnected + GamingBest -> runs gaming_quick_connect and connects to best endpoint
    h.daemon.status.lock().unwrap().state = TunnelState::Disconnected;
    h.settings_split.settings.lock().unwrap().auto_connect = AutoConnectMode::GamingBest;
    *h.daemon.scan_report.lock().unwrap() = Some(sample_gaming_report());
    assert!(h.ctrl.run_startup_auto_connect().await.unwrap());
    let st = h.daemon.status.lock().unwrap().clone();
    assert_eq!(st.state, TunnelState::Protected);
    assert_eq!(st.endpoint.as_deref(), Some("156.146.33.77:51820"));
}

#[tokio::test]
async fn auto_detect_gaming_scan_routes_live_match_and_respects_manual_override() {
    let h = new_harness();

    // When no match is active, scan_gaming_auto returns an actionable error cleanly.
    let err = h.ctrl.scan_gaming_auto("fortnite", None).await.unwrap_err();
    assert!(err.contains("No active match server detected"));
    assert_eq!(
        h.daemon.auto_scan_calls.lock().unwrap().as_slice(),
        &["fortnite".to_string()]
    );

    // When a live match server is detected, connect_gaming_best_auto connects using detected CIDRs.
    let mut live_report = sample_gaming_report();
    live_report.game_cidrs = vec!["18.197.42.0/24".into()];
    live_report.resolved_region_label = Some("Frankfurt, Germany".into());
    *h.daemon.auto_scan_report.lock().unwrap() = Some(live_report);

    let rep = h
        .ctrl
        .connect_gaming_best_auto("fortnite", None, true)
        .await
        .unwrap();
    assert_eq!(rep.resolved_region_label.as_deref(), Some("Frankfurt, Germany"));
    let st = h.daemon.status.lock().unwrap().clone();
    assert_eq!(st.state, TunnelState::Protected);
    assert_eq!(st.game_only_cidrs, vec!["18.197.42.0/24".to_string()]);

    // Manual override bypasses auto-detection and routes straight to scan_gaming.
    *h.daemon.scan_report.lock().unwrap() = Some(sample_gaming_report());
    let manual = h
        .ctrl
        .scan_gaming_auto("fortnite", Some("18.197.42.10"))
        .await
        .unwrap();
    assert_eq!(manual.target_host, "ping-de.ds.on.epicgames.com");
    assert_eq!(
        h.daemon.scan_calls.lock().unwrap().last().unwrap().2.as_deref(),
        Some("18.197.42.10")
    );
}

// GPUI only records debug selectors in debug builds.
#[cfg(debug_assertions)]
#[gpui::test]
fn appearance_controls_and_rail(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext, Modifiers, VisualTestContext, px, size};
    use hadal_core::Skin;
    use hadal_gui_lib::{
        store::{HadalStore, Route},
        views::HadalAppView,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let h = new_harness();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let store = cx.new(|_| {
        let mut s = HadalStore::new(Arc::new(h.ctrl), rt.handle().clone(), tx);
        s.logged_in = Some(true);
        s.settings.skin = Skin::MaterialExpressive;
        s.settings.matugen = true;
        s.settings.dark_mode = false;
        s.clusters = vec![
            make_cluster("at-vie", "Vienna", "Austria", 14),
            make_cluster("de-fra", "Frankfurt", "Germany", 28),
            make_cluster("de-ber", "Berlin", "Germany", 22),
        ];
        s.gaming_report_key = Some(s.current_gaming_scan_key());
        s.gaming_report = Some(sample_gaming_report());
        s.route_stack.push(Route::Settings);
        s
    });
    let handle = cx.open_window(
        size(px(POPOVER_W as f32), px(POPOVER_H as f32)),
        |window, cx| {
            let view = cx.new(|cx| HadalAppView::new(store.clone(), window, cx));
            hadal_gui_lib::windows::popover_root(view, window, cx)
        },
    );
    let mut view = VisualTestContext::from_window(handle.into(), cx);
    view.run_until_parked();
    let switch = view.debug_bounds("set-dark-sw").unwrap().center();
    view.simulate_mouse_move(switch, None, Modifiers::default());
    view.background_executor
        .advance_clock(Duration::from_millis(650));
    view.run_until_parked();
    let tip = view
        .debug_bounds("hadal-tooltip")
        .expect("Dux switch tooltip on hover");
    assert!(
        tip.left() >= px(8.) && tip.right() <= px(POPOVER_W as f32 - 8.),
        "{tip:?}"
    );
    assert!(tip.size.width <= px(280.));
    view.simulate_click(switch, Modifiers::default());
    view.run_until_parked();
    store.read_with(cx, |s, _| {
        assert!(s.settings.matugen);
        assert!(!s.settings.dark_mode);
    });
    let click = |view: &mut VisualTestContext, name| {
        let pt = view.debug_bounds(name).expect(name).center();
        view.simulate_click(pt, Modifiers::default());
        view.run_until_parked();
    };
    click(&mut view, "skin-dropdown");
    click(&mut view, "Slipstream");
    assert_eq!(
        h.settings_split.settings.lock().unwrap().skin,
        Skin::Slipstream
    );
    let dark_switch = view.debug_bounds("set-dark-sw").unwrap().center();
    view.simulate_mouse_move(dark_switch, None, Modifiers::default());
    view.background_executor
        .advance_clock(Duration::from_millis(650));
    view.run_until_parked();
    assert!(view.debug_bounds("hadal-tooltip").is_some());
    click(&mut view, "set-dark-sw");
    store.read_with(cx, |s, _| {
        assert!(s.theme().is_slipstream() && s.theme().dark);
        assert!(!s.settings.dark_mode);
    });
    click(&mut view, "Home");
    store.read_with(cx, |s, _| assert_eq!(s.current_route(), Route::Home));
    let de = view.debug_bounds("country-Germany").unwrap();
    let at = view.debug_bounds("country-Austria").unwrap();
    assert!(
        de.top() < at.top(),
        "Boost result outranks the lower-load country"
    );
    assert!(view.debug_bounds("server-de-fra").is_none());
    click(&mut view, "country-Germany");
    let fra = view.debug_bounds("server-de-fra").unwrap();
    let ber = view.debug_bounds("server-de-ber").unwrap();
    assert!(
        fra.top() < ber.top(),
        "Boost also ranks cities within a country"
    );
    store.read_with(cx, |s, _| assert!(!s.tunnel_busy));
    click(&mut view, "country-Germany");
    assert!(view.debug_bounds("server-de-fra").is_none());
    click(&mut view, "country-Austria");
    store.update(cx, |s, cx| s.set_location_query("Frankfurt".into(), cx));
    view.run_until_parked();
    assert!(view.debug_bounds("server-de-fra").is_some());
    assert!(view.debug_bounds("server-de-ber").is_none());
    assert!(view.debug_bounds("country-Austria").is_none());
    store.update(cx, |s, cx| s.set_location_query(String::new(), cx));
    view.run_until_parked();
    assert!(view.debug_bounds("server-de-fra").is_none());
    assert!(view.debug_bounds("server-at-vie").is_some());
    click(&mut view, "Low Load");
    assert!(view.debug_bounds("country-Germany").is_none());
    assert!(view.debug_bounds("server-at-vie").is_some());
    click(&mut view, "Split Tunneling");
    click(&mut view, "Gaming Boost");
    store.read_with(cx, |s, _| {
        assert_eq!(s.route_stack, [Route::Home, Route::Gaming])
    });
    click(&mut view, "Settings");
    click(&mut view, "skin-dropdown");
    click(&mut view, "Material Expressive");
    store.read_with(cx, |s, _| {
        assert_eq!(s.settings.skin, Skin::MaterialExpressive);
        assert!(s.settings.matugen);
        assert!(!s.settings.dark_mode);
    });
    store.update(cx, |s, cx| s.pop_to_home(cx));
    view.run_until_parked();
    store.read_with(cx, |s, _| assert!(s.country_is_open("Austria")));
    click(&mut view, "country-Austria");
    store.read_with(cx, |s, _| assert!(!s.country_is_open("Austria")));

    // A locked fake daemon accepts a connection without starting the latency probe.
    store.update(cx, |s, cx| {
        s.daemon.reachable = true;
        s.daemon.status.state = TunnelState::KillswitchLocked;
        s.set_location_filter(hadal_gui_lib::store::NodeFilter::All, cx);
        s.set_skin(Skin::Slipstream, cx);
    });
    view.run_until_parked();
    assert!(view.debug_bounds("server-at-vie").is_none());
    click(&mut view, "country-Germany");
    store.read_with(cx, |s, _| assert!(!s.tunnel_busy));
    click(&mut view, "server-de-fra");
    store.read_with(cx, |s, _| {
        assert!(s.tunnel_busy);
        assert_eq!(s.connecting_cluster_id.as_deref(), Some("de-fra"));
    });
}

#[gpui::test]
fn skin_preserves_material_preferences_across_network_updates(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    use hadal_core::Skin;
    use hadal_gui_lib::store::{AsyncUiEvent, HadalStore};

    let rt = tokio::runtime::Runtime::new().unwrap();
    let h = new_harness();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(gpui_component::init);
    let store = cx.new(|_| HadalStore::new(Arc::new(h.ctrl), rt.handle().clone(), tx));
    store.update(cx, |s, cx| {
        s.settings.skin = Skin::MaterialExpressive;
        s.settings.matugen = true;
        s.settings.dark_mode = false;
        s.toggle_dark_mode(cx);
        assert!(s.settings.matugen);
        assert!(!s.settings.dark_mode);
        let pending = s.settings.clone();
        s.set_skin(Skin::Slipstream, cx);
        s.apply_async_event(AsyncUiEvent::SettingsSaved(Ok(pending)), cx);
        assert!(s.theme().is_slipstream() && s.theme().dark);
        assert_eq!(s.controller.get_settings().skin, Skin::Slipstream);
        s.toggle_matugen(cx);
        assert_eq!(s.theme(), HadalTheme::slipstream());
        s.toggle_dark_mode(cx);
        assert!(!s.settings.dark_mode);
        s.toggle_matugen(cx);
        s.set_skin(Skin::MaterialExpressive, cx);
        assert!(s.settings.matugen);
        assert!(!s.settings.dark_mode);
        s.toggle_matugen(cx);
        s.toggle_dark_mode(cx);
        assert!(s.settings.dark_mode);
        assert_eq!(s.theme(), HadalTheme::dark());
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn home_actions_keep_the_lock_independent_of_the_tunnel(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext, Modifiers, VisualTestContext, px, size};
    use hadal_core::Skin;
    use hadal_gui_lib::{
        store::{AsyncUiEvent, HadalStore},
        views::HadalAppView,
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    let h = new_harness();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let store = cx.new(|_| {
        let mut s = HadalStore::new(Arc::new(h.ctrl), rt.handle().clone(), tx);
        s.logged_in = Some(true);
        s.daemon.reachable = true;
        s.daemon.status.state = TunnelState::KillswitchLocked;
        s.daemon.status.killswitch = true;
        s.clusters = h.account.clusters.lock().unwrap().clone();
        s
    });
    let handle = cx.open_window(size(px(396.), px(560.)), |window, cx| {
        let view = cx.new(|cx| HadalAppView::new(store.clone(), window, cx));
        hadal_gui_lib::windows::popover_root(view, window, cx)
    });
    let mut view = VisualTestContext::from_window(handle.into(), cx);
    let primary = "home-primary-cta";
    let lock = "home-killswitch";
    for skin in [Skin::MaterialExpressive, Skin::Slipstream] {
        store.update(cx, |s, cx| {
            s.set_skin(skin, cx);
            s.open_route(hadal_gui_lib::store::Route::Settings, cx);
        });
        view.run_until_parked();
        let switch = view.debug_bounds("set-ks-sw").unwrap().center();
        view.simulate_click(switch, Modifiers::default());
        view.run_until_parked();
        assert!(view.debug_bounds("change-confirmation").is_some());
        view.simulate_keystrokes("escape");
        view.run_until_parked();
        assert!(view.debug_bounds("change-confirmation").is_none());
        view.simulate_click(switch, Modifiers::default());
        view.run_until_parked();
        assert!(view.debug_bounds("change-confirmation").is_some());
        // A prompt describing the previous connection must not survive a transition.
        store.update(cx, |s, cx| {
            let mut env = s.daemon.clone();
            env.reachable = false;
            s.apply_async_event(AsyncUiEvent::DaemonStatus(env), cx);
        });
        view.run_until_parked();
        assert!(view.debug_bounds("change-confirmation").is_none());
        store.update(cx, |s, cx| {
            assert!(s.killswitch_pending.is_none());
            s.daemon.reachable = true;
            s.pop_to_home(cx);
        });

        let locked = DaemonStatus {
            state: TunnelState::KillswitchLocked,
            killswitch: true,
            interface: String::new(),
            ..Default::default()
        };
        *h.daemon.status.lock().unwrap() = locked.clone();
        h.settings_split.settings.lock().unwrap().killswitch = true;
        store.update(cx, |s, cx| {
            s.daemon.status = locked;
            s.settings.killswitch = true;
            s.set_skin(skin, cx);
            cx.notify();
        });
        view.run_until_parked();
        let main = view.debug_bounds(primary).unwrap();
        let toggle = view.debug_bounds(lock).unwrap();
        assert_eq!(main.top(), toggle.top());
        assert!(main.right() < toggle.left() && toggle.right() <= px(396.));
        let ratio = f32::from(main.size.width) / f32::from(main.size.width + toggle.size.width);
        assert!((0.68..0.72).contains(&ratio));
        assert_eq!(main.top() < px(150.), skin == Skin::Slipstream);

        for (button, expected, enabled) in [
            (primary, TunnelState::Protected, true),
            (primary, TunnelState::KillswitchLocked, true),
            (lock, TunnelState::Disconnected, false),
            (primary, TunnelState::Protected, false),
            (lock, TunnelState::Protected, true),
            (lock, TunnelState::Protected, false),
            (primary, TunnelState::Disconnected, false),
            (lock, TunnelState::KillswitchLocked, true),
        ] {
            let pt = view.debug_bounds(button).expect(button).center();
            view.simulate_click(pt, Modifiers::default());
            view.run_until_parked();
            if button == lock {
                store.read_with(cx, |s, _| {
                    assert!(s.killswitch_pending.is_none());
                    assert_ne!(s.effective_killswitch_checked(), enabled);
                });
                let cancel = view.debug_bounds("change-cancel").unwrap().center();
                view.simulate_click(cancel, Modifiers::default());
                view.run_until_parked();
                assert!(view.debug_bounds("change-confirmation").is_none());
                assert_ne!(
                    h.settings_split.settings.lock().unwrap().killswitch,
                    enabled
                );
                view.simulate_click(pt, Modifiers::default());
                view.run_until_parked();
                let confirm = view.debug_bounds("change-confirm").unwrap().center();
                view.simulate_click(confirm, Modifiers::default());
                view.run_until_parked();
            }
            assert!(view.debug_bounds("change-confirmation").is_none());
            store.read_with(cx, |s, _| {
                assert_eq!(s.tunnel_busy, button == primary);
                assert_eq!(s.killswitch_pending.is_some(), button == lock);
                assert_eq!(s.effective_killswitch_checked(), enabled);
            });
            loop {
                let event = rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), rx.recv())
                        .await
                        .unwrap()
                        .unwrap()
                });
                let done = matches!(
                    event,
                    AsyncUiEvent::TunnelDone { .. }
                        | AsyncUiEvent::DisconnectDone { .. }
                        | AsyncUiEvent::KillswitchDone { .. }
                );
                store.update(cx, |s, cx| s.apply_async_event(event, cx));
                if done {
                    break;
                }
            }
            view.run_until_parked();
            store.read_with(cx, |s, _| {
                assert_eq!(s.daemon.status.state, expected);
                assert_eq!(s.effective_killswitch_checked(), enabled);
                assert!(!s.tunnel_busy && s.killswitch_pending.is_none());
            });
            assert_eq!(
                h.settings_split.settings.lock().unwrap().killswitch,
                enabled
            );
            assert!(view.debug_bounds(primary).is_some());
        }
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn split_tunnel_scrolls_only_when_apps_overflow(cx: &mut gpui::TestAppContext) {
    use gpui::{
        AppContext, Modifiers, MouseButton, ScrollDelta, ScrollEvent, VisualTestContext, point, px,
        size,
    };
    use hadal_core::Skin;
    use hadal_gui_lib::{
        store::{HadalStore, Route},
        views::HadalAppView,
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    let h = new_harness();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let store = cx.new(|_| {
        let mut s = HadalStore::new(Arc::new(h.ctrl), rt.handle().clone(), tx);
        s.logged_in = Some(true);
        s.settings.split_tunnel.mode = SplitMode::Bypass;
        s.route_stack.push(Route::SplitTunnel);
        s
    });
    let handle = cx.open_window(size(px(396.), px(560.)), |window, cx| {
        let view = cx.new(|cx| HadalAppView::new(store.clone(), window, cx));
        hadal_gui_lib::windows::popover_root(view, window, cx)
    });
    let mut view = VisualTestContext::from_window(handle.into(), cx);
    let scroll = store.read_with(cx, |s, _| s.scrolls.split_tunnel.handle.clone());
    for skin in [Skin::MaterialExpressive, Skin::Slipstream] {
        for scale in [1., 1.1, 1.2, 1.25, 4. / 3., 1.5, 1.6, 1.75, 2., 2.5] {
            view.update(|window, _| window.set_scale_factor(scale));
            for count in [5, 12, 5] {
                store.update(cx, |s, cx| {
                    s.settings.skin = skin;
                    s.settings.split_tunnel.bypass_apps =
                        (0..count).map(|i| format!("test-app-{i}")).collect();
                    cx.notify();
                });
                view.run_until_parked();
                let policy = view.debug_bounds("split-policy").unwrap();
                let add = view.debug_bounds("split-add").unwrap();
                assert!(policy.bottom() < scroll.bounds().top());
                assert!(scroll.bounds().bottom() < add.top());
                assert!(add.bottom() < px(560.));
                view.simulate_event(ScrollEvent {
                    position: scroll.bounds().center(),
                    delta: ScrollDelta::Lines(point(0., -3.)),
                    ..Default::default()
                });
                view.run_until_parked();
                assert_eq!(view.debug_bounds("split-policy"), Some(policy));
                assert_eq!(view.debug_bounds("split-add"), Some(add));
                if count == 5 {
                    let center = scroll.bounds().center();
                    view.simulate_mouse_down(center, MouseButton::Middle, Modifiers::default());
                    view.simulate_mouse_up(center, MouseButton::Middle, Modifiers::default());
                    view.run_until_parked();
                    assert!(view.debug_bounds("middle-scroll-anchor").is_none());
                    assert_eq!(scroll.max_offset().y, px(0.), "{skin:?} at {scale}×");
                    assert_eq!(scroll.offset().y, px(0.));
                } else {
                    assert!(scroll.max_offset().y > px(0.));
                    assert!(scroll.offset().y < px(0.));
                    let bounds = scroll.bounds();
                    let x = bounds.right() - px(7.);
                    let end = point(x, bounds.bottom() - px(12.));
                    let start = point(x, bounds.top());
                    let mods = Modifiers::default();
                    view.simulate_click(end, mods);
                    view.run_until_parked();
                    assert!((scroll.offset().y + scroll.max_offset().y).abs() < px(0.01));
                    view.simulate_mouse_down(end, MouseButton::Left, mods);
                    view.simulate_mouse_move(start, Some(MouseButton::Left), mods);
                    view.simulate_mouse_up(start, MouseButton::Left, mods);
                    view.run_until_parked();
                    assert_eq!(scroll.offset().y, px(0.));
                    assert_eq!(view.debug_bounds("split-add"), Some(add));
                }
            }
        }
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn split_mode_requires_confirmation_in_both_skins(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext, Modifiers, VisualTestContext, px, size};
    use hadal_core::Skin;
    use hadal_gui_lib::{
        store::{AsyncUiEvent, HadalStore, Route},
        views::HadalAppView,
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    let h = new_harness();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let store = cx.new(|_| {
        let mut s = HadalStore::new(Arc::new(h.ctrl), rt.handle().clone(), tx);
        s.logged_in = Some(true);
        s.route_stack.push(Route::SplitTunnel);
        s
    });
    let handle = cx.open_window(size(px(396.), px(560.)), |window, cx| {
        let view = cx.new(|cx| HadalAppView::new(store.clone(), window, cx));
        hadal_gui_lib::windows::popover_root(view, window, cx)
    });
    let mut view = VisualTestContext::from_window(handle.into(), cx);
    let click = |view: &mut VisualTestContext, name| {
        let pt = view.debug_bounds(name).expect(name).center();
        view.simulate_click(pt, Modifiers::default());
        view.run_until_parked();
    };
    let request_count = || {
        h.daemon
            .sent_requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| matches!(r, DaemonRequest::UpdateSplitTunnel(_)))
            .count()
    };
    let mut current = SplitMode::Off;
    for skin in [Skin::MaterialExpressive, Skin::Slipstream] {
        store.update(cx, |s, cx| {
            s.settings.skin = skin;
            cx.notify();
        });
        view.run_until_parked();
        click(&mut view, "Off");
        assert!(view.debug_bounds("change-confirmation").is_none());
        for (label, mode) in [
            ("Bypass VPN", SplitMode::Bypass),
            ("Route via VPN", SplitMode::OnlyVpn),
            ("Off", SplitMode::Off),
        ] {
            let before = request_count();
            click(&mut view, label);
            assert!(view.debug_bounds("change-confirmation").is_some());
            view.simulate_keystrokes("escape");
            view.run_until_parked();
            assert!(view.debug_bounds("change-confirmation").is_none());
            click(&mut view, label);
            click(&mut view, "change-cancel");
            assert!(view.debug_bounds("change-confirmation").is_none());
            click(&mut view, label);
            store.read_with(cx, |s, _| {
                assert_eq!(s.settings.split_tunnel.mode, current);
                assert_eq!(s.controller.get_settings().split_tunnel.mode, current);
            });
            assert_eq!(request_count(), before);
            click(&mut view, "change-confirm");
            assert!(view.debug_bounds("change-confirmation").is_none());
            loop {
                let event = rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), rx.recv())
                        .await
                        .unwrap()
                        .unwrap()
                });
                let saved = matches!(event, AsyncUiEvent::SettingsSaved(_));
                store.update(cx, |s, cx| s.apply_async_event(event, cx));
                if saved {
                    break;
                }
            }
            view.run_until_parked();
            assert_eq!(request_count(), before + 1);
            store.read_with(cx, |s, _| {
                assert_eq!(s.settings.split_tunnel.mode, mode);
                assert_eq!(s.controller.get_settings().split_tunnel.mode, mode);
            });
            current = mode;
        }
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn middle_scroll_moves_only_the_target_and_consumes_the_stop_click(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext, Modifiers, MouseButton, VisualTestContext, point, px, size};
    use hadal_core::Skin;
    use hadal_gui_lib::{store::HadalStore, views::HadalAppView};

    let rt = tokio::runtime::Runtime::new().unwrap();
    let h = new_harness();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let store = cx.new(|_| {
        let mut s = HadalStore::new(Arc::new(h.ctrl), rt.handle().clone(), tx);
        s.logged_in = Some(true);
        s.daemon.reachable = true;
        s.daemon.status.state = TunnelState::KillswitchLocked;
        s.daemon.status.killswitch = true;
        s.settings.matugen = false;
        s
    });
    let handle = cx.open_window(size(px(396.), px(560.)), |window, cx| {
        let view = cx.new(|cx| HadalAppView::new(store.clone(), window, cx));
        hadal_gui_lib::windows::popover_root(view, window, cx)
    });
    let mut view = VisualTestContext::from_window(handle.into(), cx);
    let mods = Modifiers::default();
    let middle = MouseButton::Middle;
    let tick = |view: &mut VisualTestContext| {
        view.run_until_parked();
        view.background_executor
            .advance_clock(Duration::from_millis(32));
        view.run_until_parked();
    };
    for (skin, dark) in [
        (Skin::MaterialExpressive, false),
        (Skin::MaterialExpressive, true),
        (Skin::Slipstream, true),
    ] {
        store.update(cx, |s, cx| {
            s.set_skin(skin, cx);
            s.settings.dark_mode = dark;
            s.clusters = (0..35)
                .map(|i| make_cluster(&format!("id{i}"), "City", &format!("Country {i}"), 20))
                .collect();
            cx.notify();
        });
        view.run_until_parked();
        let scroll = store.read_with(cx, |s, _| s.scrolls.home.handle.clone());
        scroll.set_offset(point(px(0.), px(0.)));
        let anchor = scroll.bounds().center();
        let down = anchor + point(px(0.), px(95.));
        let up = anchor - point(px(0.), px(95.));
        let lock = view.debug_bounds("home-killswitch").unwrap();
        view.simulate_mouse_down(anchor, middle, mods);
        view.simulate_mouse_up(anchor, middle, mods);
        tick(&mut view);
        assert!(view.debug_bounds("middle-scroll-anchor").is_some());
        assert!(view.debug_bounds("middle-scroll-top").is_some());
        assert!(view.debug_bounds("middle-scroll-bottom").is_none());
        let initial = scroll.offset().y;
        view.simulate_mouse_move(down, None, mods);
        tick(&mut view);
        let moved = scroll.offset().y;
        assert!(view.debug_bounds("middle-scroll-top").is_none());
        assert!(view.debug_bounds("middle-scroll-bottom").is_none());
        assert!(moved < initial, "{skin:?} {moved:?} {initial:?}");
        tick(&mut view);
        assert!(scroll.offset().y < moved);
        view.simulate_mouse_move(anchor, None, mods);
        let paused = scroll.offset().y;
        tick(&mut view);
        assert_eq!(scroll.offset().y, paused);
        view.simulate_mouse_move(up, None, mods);
        tick(&mut view);
        assert!(scroll.offset().y > paused);
        view.simulate_click(lock.center(), mods);
        tick(&mut view);
        assert!(view.debug_bounds("middle-scroll-anchor").is_none());
        assert!(view.debug_bounds("change-confirmation").is_none());
        assert_eq!(view.debug_bounds("home-killswitch"), Some(lock));
        view.simulate_mouse_down(anchor, middle, mods);
        view.run_until_parked();
        view.simulate_mouse_move(down, middle, mods);
        tick(&mut view);
        let held = scroll.offset().y;
        view.simulate_mouse_up(down, middle, mods);
        tick(&mut view);
        assert_eq!(scroll.offset().y, held);
        assert!(view.debug_bounds("middle-scroll-anchor").is_none());

        // Wayland can deliver the release outside the surface before pointer leave.
        let outside = point(px(420.), down.y);
        view.simulate_mouse_down(anchor, middle, mods);
        view.run_until_parked();
        view.simulate_mouse_move(down, middle, mods);
        tick(&mut view);
        assert!(scroll.offset().y < held);
        view.simulate_mouse_move(outside, middle, mods);
        view.simulate_mouse_up(outside, middle, mods);
        let released = scroll.offset().y;
        tick(&mut view);
        assert_eq!(scroll.offset().y, released);
        assert!(view.debug_bounds("middle-scroll-anchor").is_none());
        view.simulate_mouse_move(anchor, None, mods);
        tick(&mut view);
        assert_eq!(scroll.offset().y, released);

        view.simulate_mouse_down(anchor, middle, mods);
        view.simulate_mouse_up(anchor, middle, mods);
        view.run_until_parked();
        // Start within one tick of the bottom and reverse without restarting the gesture.
        scroll.set_offset(point(px(0.), -scroll.max_offset().y + px(1.)));
        view.simulate_mouse_move(down, None, mods);
        tick(&mut view);
        assert!(view.debug_bounds("middle-scroll-bottom").is_some());
        assert!(view.debug_bounds("middle-scroll-top").is_none());
        view.simulate_mouse_move(up, None, mods);
        tick(&mut view);
        assert!(view.debug_bounds("middle-scroll-bottom").is_none());
        scroll.set_offset(point(px(0.), -px(1.)));
        tick(&mut view);
        assert!(view.debug_bounds("middle-scroll-top").is_some());
        assert!(view.debug_bounds("middle-scroll-bottom").is_none());
        view.simulate_keystrokes("escape");
        tick(&mut view);
        assert!(view.debug_bounds("middle-scroll-anchor").is_none());
        assert!(store.read_with(cx, |s, _| s.expanded_countries.is_empty()));
    }
}

#[tokio::test]
async fn gaming_scan_refuses_connect_when_direct_is_faster_and_honors_cancel() {
    use hadal_core::{PingStats, ScanControl};

    let h = new_harness();
    // Best VPN (46.8 ms) is slower than Direct (41.2 ms)
    *h.daemon.auto_scan_report.lock().unwrap() = Some(GamingScanReport {
        game_id: "fortnite".into(),
        region_id: "detected".into(),
        target_host: "34.179.197.200".into(),
        resolved_target_ip: Some("34.179.197.200".into()),
        baseline_direct: Some(PingStats {
            target: "34.179.197.200".into(),
            min_ms: 40.5,
            avg_ms: 41.2,
            max_ms: 42.1,
            mdev_ms: 0.4,
            loss_pct: 0.0,
        }),
        active_tunnel_ping: None,
        active_tunnel_label: None,
        wan_pmtu: 1500,
        recommended_mtu: 1420,
        candidates: vec![EndpointCandidate {
            cluster_id: "de-fra".into(),
            domain: "de-fra.prod.surfshark.com".into(),
            endpoint_ip: "45.150.174.96".into(),
            location: "Frankfurt".into(),
            country: "Germany".into(),
            load: Some(23),
            direct_rtt_ms: 44.0,
            estimated_total_ms: 45.2,
            verified_tunnel_ms: Some(46.8),
            verified_mdev_ms: Some(0.5),
            verified_loss_pct: Some(0.0),
        }],
        game_cidrs: vec!["34.179.197.0/24".into()],
        detected_server: None,
        resolved_region_label: Some("Frankfurt, Germany".into()),
    });

    // Scan & Connect stops cleanly without sending DaemonRequest::Connect
    let (report, connected) = h
        .ctrl
        .connect_gaming_best_auto_with_control("fortnite", None, false, ScanControl::default())
        .await
        .expect("scan should succeed");
    assert!(report.direct_beats_best_vpn());
    assert!(!connected);
    assert!(h
        .daemon
        .sent_requests
        .lock()
        .unwrap()
        .iter()
        .all(|r| !matches!(r, DaemonRequest::Connect(_))));

    // Pre-canceled scan never connects even when VPN would win
    let report_fast = {
        let mut r = report;
        r.candidates[0].verified_tunnel_ms = Some(35.0);
        r
    };
    *h.daemon.auto_scan_report.lock().unwrap() = Some(report_fast);
    let cancel = Arc::new(AtomicBool::new(true));
    let err = h
        .ctrl
        .connect_gaming_best_auto_with_control(
            "fortnite",
            None,
            false,
            ScanControl::new(cancel, None),
        )
        .await
        .expect_err("canceled scan must not connect");
    assert!(err.to_lowercase().contains("cancel"));
    assert!(h
        .daemon
        .sent_requests
        .lock()
        .unwrap()
        .iter()
        .all(|r| !matches!(r, DaemonRequest::Connect(_))));

    // Explicit cancel forwards DaemonRequest::CancelGamingScan to hadald
    h.ctrl.cancel_gaming_scan().await;
    assert!(h
        .daemon
        .sent_requests
        .lock()
        .unwrap()
        .iter()
        .any(|r| matches!(r, DaemonRequest::CancelGamingScan)));
}
