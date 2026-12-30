//! Deterministic offline demo fixture presets for headless Sway CI screenshots.
//!
//! Launches `hadal-gui` with synthetic Surfshark clusters, Gaming Boost reports, and split
//! tunneling statuses — zero network calls, zero daemon socket access, and zero system writes.

use std::sync::Arc;

use hadal_core::auth::{AuthResponse, RemoteCodeResponse, UserMe};
use hadal_core::{
    AppSettings, Cluster, Coordinates, DaemonRequest, DaemonResponse, DaemonStatus,
    DesktopAppEntry, DetectedGameServer, EndpointCandidate, GamingScanReport, PingStats,
    RegisterPublicKeyResponse, Skin, SplitAppStatus, SplitMode, TunnelState, UserLocation,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::backend::{
    AccountApi, BoxFuture, DaemonBridge, DaemonIpcError, SettingsAndSplitBackend, StatusEmitter,
    TrayUpdater,
};
use crate::notifications::NotificationTransport;
use crate::state::{AppController, AppServices, DaemonEnvelope};
use crate::store::{AsyncUiEvent, HadalStore, Route};
use crate::theme::dux_palette;
use crate::update::UpdateStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemoPreset {
    SlipstreamHome,
    SlipstreamBoost,
    SlipstreamSplit,
    MaterialHome,
    MaterialBoost,
    MaterialSplit,
    MaterialLightSettings,
    MatugenHome,
}

impl DemoPreset {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "slipstream-home" => Some(Self::SlipstreamHome),
            "slipstream-boost" => Some(Self::SlipstreamBoost),
            "slipstream-split" => Some(Self::SlipstreamSplit),
            "material-home" => Some(Self::MaterialHome),
            "material-boost" => Some(Self::MaterialBoost),
            "material-split" => Some(Self::MaterialSplit),
            "material-light-settings" => Some(Self::MaterialLightSettings),
            "matugen-home" => Some(Self::MatugenHome),
            _ => None,
        }
    }

    pub const ALL_NAMES: &'static [&'static str] = &[
        "slipstream-home",
        "slipstream-boost",
        "slipstream-split",
        "material-home",
        "material-boost",
        "material-split",
        "material-light-settings",
        "matugen-home",
    ];

    fn skin(self) -> Skin {
        match self {
            Self::SlipstreamHome
            | Self::SlipstreamBoost
            | Self::SlipstreamSplit
            | Self::MatugenHome => Skin::Slipstream,
            Self::MaterialHome
            | Self::MaterialBoost
            | Self::MaterialSplit
            | Self::MaterialLightSettings => Skin::MaterialExpressive,
        }
    }

    fn dark_mode(self) -> bool {
        !matches!(self, Self::MaterialLightSettings)
    }

    fn matugen(self) -> bool {
        matches!(self, Self::MatugenHome)
    }

    fn route_stack(self) -> Vec<Route> {
        match self {
            Self::SlipstreamHome | Self::MaterialHome | Self::MatugenHome => vec![Route::Home],
            Self::SlipstreamBoost | Self::MaterialBoost => vec![Route::Home, Route::Gaming],
            Self::SlipstreamSplit | Self::MaterialSplit => vec![Route::Home, Route::SplitTunnel],
            Self::MaterialLightSettings => vec![Route::Home, Route::Settings],
        }
    }
}

fn demo_settings(preset: DemoPreset) -> AppSettings {
    let mut settings = AppSettings {
        skin: preset.skin(),
        dark_mode: preset.dark_mode(),
        matugen: preset.matugen(),
        killswitch: matches!(preset, DemoPreset::MaterialLightSettings),
        ipv6_block: true,
        bypass_lan: true,
        auto_mtu: true,
        favorite_game: "fortnite".to_string(),
        favorite_game_region: "auto".to_string(),
        last_cluster_id: Some("de-fra".to_string()),
        check_for_updates: true,
        ..AppSettings::default()
    };
    settings.split_tunnel.mode = SplitMode::Bypass;
    settings.split_tunnel.bypass_apps = vec![
        "steam".into(),
        "discord".into(),
        "obs".into(),
        "zen-browser".into(),
        "spotify".into(),
    ];
    settings.split_tunnel.sync_active_apps();
    settings
}

fn demo_clusters() -> Vec<Cluster> {
    let row = |id: &str,
               country: &str,
               cc: &str,
               loc: &str,
               host: &str,
               load: u32,
               lat: f64,
               lon: f64| Cluster {
        id: id.into(),
        country: Some(country.into()),
        country_code: Some(cc.into()),
        region: Some("Europe".into()),
        region_code: Some("eu".into()),
        location: Some(loc.into()),
        connection_name: Some(host.into()),
        pub_key: Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into()),
        tags: Vec::new(),
        load: Some(load),
        coordinates: Some(Coordinates {
            latitude: Some(lat),
            longitude: Some(lon),
        }),
        flag_url: None,
        cluster_type: Some("generic".into()),
    };

    vec![
        row("de-fra", "Germany", "DE", "Frankfurt", "de-fra.prod.surfshark.com", 18, 50.11, 8.68),
        row("de-ber", "Germany", "DE", "Berlin", "de-ber.prod.surfshark.com", 24, 52.52, 13.40),
        row("fr-par", "France", "FR", "Paris", "fr-par.prod.surfshark.com", 26, 48.86, 2.35),
        row("it-mil", "Italy", "IT", "Milan", "it-mil.prod.surfshark.com", 19, 45.46, 9.19),
        row("nl-ams", "Netherlands", "NL", "Amsterdam", "nl-ams.prod.surfshark.com", 12, 52.37, 4.90),
        row("ch-zur", "Switzerland", "CH", "Zurich", "ch-zur.prod.surfshark.com", 14, 47.37, 8.54),
        row("pl-waw", "Poland", "PL", "Warsaw", "pl-waw.prod.surfshark.com", 16, 52.23, 21.01),
        row("at-vie", "Austria", "AT", "Vienna", "at-vie.prod.surfshark.com", 17, 48.21, 16.37),
        row("es-mad", "Spain", "ES", "Madrid", "es-mad.prod.surfshark.com", 21, 40.42, -3.70),
        row("se-sto", "Sweden", "SE", "Stockholm", "se-sto.prod.surfshark.com", 15, 59.33, 18.07),
        row("uk-lon", "United Kingdom", "GB", "London", "uk-lon.prod.surfshark.com", 22, 51.51, -0.13),
        row("be-bru", "Belgium", "BE", "Brussels", "be-bru.prod.surfshark.com", 18, 50.85, 4.35),
    ]
}

fn demo_daemon_status(preset: DemoPreset) -> DaemonStatus {
    DaemonStatus {
        state: TunnelState::Protected,
        interface: "hadal0".into(),
        cluster_id: Some("de-fra".into()),
        location: Some("Frankfurt".into()),
        country: Some("Germany".into()),
        domain: Some("de-fra.prod.surfshark.com".into()),
        endpoint: Some("203.0.113.42:51820".into()),
        address: Some("10.14.0.2/16".into()),
        mtu: Some(1420),
        killswitch: matches!(preset, DemoPreset::MaterialLightSettings),
        ipv6_block: true,
        bypass_lan: true,
        split_mode: SplitMode::Bypass,
        ..DaemonStatus::default()
    }
}

fn demo_gaming_report() -> GamingScanReport {
    GamingScanReport {
        game_id: "fortnite".into(),
        region_id: "detected".into(),
        target_host: "198.51.100.24".into(),
        resolved_target_ip: Some("198.51.100.24".into()),
        baseline_direct: Some(PingStats {
            target: "198.51.100.24".into(),
            min_ms: 35.1,
            avg_ms: 36.4,
            max_ms: 38.2,
            mdev_ms: 0.7,
            loss_pct: 0.0,
        }),
        active_tunnel_ping: Some(PingStats {
            target: "198.51.100.24".into(),
            min_ms: 23.9,
            avg_ms: 24.5,
            max_ms: 25.3,
            mdev_ms: 0.4,
            loss_pct: 0.0,
        }),
        active_tunnel_label: Some("Frankfurt".into()),
        wan_pmtu: 1500,
        recommended_mtu: 1420,
        candidates: vec![
            EndpointCandidate {
                cluster_id: "de-fra".into(),
                domain: "de-fra.prod.surfshark.com".into(),
                endpoint_ip: "203.0.113.42".into(),
                location: "Frankfurt".into(),
                country: "Germany".into(),
                load: Some(18),
                direct_rtt_ms: 21.8,
                estimated_total_ms: 24.5,
                verified_tunnel_ms: Some(24.5),
                verified_mdev_ms: Some(0.4),
                verified_loss_pct: Some(0.0),
            },
            EndpointCandidate {
                cluster_id: "de-ber".into(),
                domain: "de-ber.prod.surfshark.com".into(),
                endpoint_ip: "203.0.113.43".into(),
                location: "Berlin".into(),
                country: "Germany".into(),
                load: Some(24),
                direct_rtt_ms: 24.0,
                estimated_total_ms: 26.8,
                verified_tunnel_ms: Some(26.8),
                verified_mdev_ms: Some(0.5),
                verified_loss_pct: Some(0.0),
            },
            EndpointCandidate {
                cluster_id: "fr-par".into(),
                domain: "fr-par.prod.surfshark.com".into(),
                endpoint_ip: "203.0.113.44".into(),
                location: "Paris".into(),
                country: "France".into(),
                load: Some(26),
                direct_rtt_ms: 25.4,
                estimated_total_ms: 28.2,
                verified_tunnel_ms: Some(28.2),
                verified_mdev_ms: Some(0.6),
                verified_loss_pct: Some(0.0),
            },
            EndpointCandidate {
                cluster_id: "nl-ams".into(),
                domain: "nl-ams.prod.surfshark.com".into(),
                endpoint_ip: "203.0.113.45".into(),
                location: "Amsterdam".into(),
                country: "Netherlands".into(),
                load: Some(12),
                direct_rtt_ms: 26.7,
                estimated_total_ms: 29.4,
                verified_tunnel_ms: Some(29.4),
                verified_mdev_ms: Some(0.6),
                verified_loss_pct: Some(0.0),
            },
        ],
        game_cidrs: vec!["198.51.100.0/24".into()],
        detected_server: Some(DetectedGameServer {
            remote_ip: "198.51.100.24".into(),
            remote_port: 9014,
            protocol: "udp".into(),
            matched_pid: 4242,
            process_name: "FortniteClient-Win64-Shipping.exe".into(),
            packets: 4200,
        }),
        resolved_region_label: Some("Frankfurt · EU Central".into()),
    }
}

fn demo_split_statuses() -> Vec<SplitAppStatus> {
    vec![
        SplitAppStatus {
            name: "steam".into(),
            display_name: "Steam".into(),
            running: true,
            in_split_slice: true,
            slice: Some("hadal-bypass.slice".into()),
            pids: (1001..=1012).collect(),
        },
        SplitAppStatus {
            name: "discord".into(),
            display_name: "Discord".into(),
            running: true,
            in_split_slice: true,
            slice: Some("hadal-bypass.slice".into()),
            pids: (2001..=2008).collect(),
        },
        SplitAppStatus {
            name: "obs".into(),
            display_name: "OBS Studio".into(),
            running: false,
            in_split_slice: false,
            slice: None,
            pids: Vec::new(),
        },
        SplitAppStatus {
            name: "zen-browser".into(),
            display_name: "Zen Browser".into(),
            running: true,
            in_split_slice: true,
            slice: Some("hadal-bypass.slice".into()),
            pids: (3001..=3004).collect(),
        },
        SplitAppStatus {
            name: "spotify".into(),
            display_name: "Spotify".into(),
            running: false,
            in_split_slice: false,
            slice: None,
            pids: Vec::new(),
        },
    ]
}

/// Build an offline `HadalStore` pre-populated for deterministic screenshot capture.
pub fn build_demo_store(
    preset: DemoPreset,
    tokio: tokio::runtime::Handle,
    tx: UnboundedSender<AsyncUiEvent>,
) -> HadalStore {
    let settings = demo_settings(preset);
    let status = demo_daemon_status(preset);
    let controller = Arc::new(AppController::new(AppServices {
        account: Arc::new(DemoAccountApi),
        daemon: Arc::new(DemoDaemonBridge {
            status: status.clone(),
        }),
        settings_split: Arc::new(DemoSettingsAndSplit {
            settings: settings.clone(),
        }),
        notifier_transport: Arc::new(NoopNotifier),
        tray: Arc::new(NoopTray),
        emitter: Arc::new(NoopEmitter),
    }));

    let mut store = HadalStore::new(controller, tokio, tx);
    store.demo_mode = true;
    store.demo_live_ping_ms = Some(24.0);
    store.logged_in = Some(true);
    store.settings = settings;
    store.palette = if store.settings.matugen {
        dux_palette(store.settings.skin)
    } else {
        None
    };
    store.route_stack = preset.route_stack();
    store.daemon = DaemonEnvelope {
        reachable: true,
        status,
        error: None,
    };
    store.clusters = demo_clusters();
    store.expanded_countries.insert("Germany".into());
    store.user_location = Some(UserLocation {
        ip: "203.0.113.42".into(),
        isp: Some("Surfshark".into()),
        country_code: Some("DE".into()),
        country: Some("Germany".into()),
        region: Some("Hesse".into()),
        city: Some("Frankfurt".into()),
        secured: true,
    });
    store.user_me = Some(UserMe {
        id: Some("demo-user".into()),
        email: Some("pilot@hadal.example".into()),
        status: Some("active".into()),
        expires_at: None,
        extra: serde_json::Value::Null,
    });
    store.gaming_report = Some(demo_gaming_report());
    store.gaming_report_key = Some(("fortnite".into(), None));
    store.split_statuses_bypass = demo_split_statuses();
    store.update_status = UpdateStatus::Current;
    store
}

struct DemoAccountApi;

impl AccountApi for DemoAccountApi {
    fn is_logged_in(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
    fn create_remote_login(&self) -> BoxFuture<'_, Result<RemoteCodeResponse, String>> {
        Box::pin(async { Err("offline demo".into()) })
    }
    fn poll_remote_login<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<AuthResponse, String>> {
        Box::pin(async { Err("offline demo".into()) })
    }
    fn get_user_me(&self) -> BoxFuture<'_, Result<UserMe, String>> {
        Box::pin(async { Err("offline demo".into()) })
    }
    fn clear_session(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn get_clusters(&self) -> BoxFuture<'_, Result<Vec<Cluster>, String>> {
        Box::pin(async { Ok(demo_clusters()) })
    }
    fn get_user_location(&self) -> BoxFuture<'_, Result<UserLocation, String>> {
        Box::pin(async { Err("offline demo".into()) })
    }
    fn register_public_key<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<RegisterPublicKeyResponse, String>> {
        Box::pin(async { Err("offline demo".into()) })
    }
}

struct DemoDaemonBridge {
    status: DaemonStatus,
}

impl DaemonBridge for DemoDaemonBridge {
    fn query_status(&self) -> BoxFuture<'_, Result<DaemonStatus, DaemonIpcError>> {
        let s = self.status.clone();
        Box::pin(async move { Ok(s) })
    }
    fn send(&self, _: DaemonRequest) -> BoxFuture<'_, Result<DaemonResponse, DaemonIpcError>> {
        let s = self.status.clone();
        Box::pin(async move { Ok(DaemonResponse::Status(s)) })
    }
    fn prepare_connect_target<'a>(
        &'a self,
        _: &'a str,
        _: bool,
        _: Option<u16>,
        _: Option<&'a str>,
        _: Option<u16>,
    ) -> BoxFuture<'a, Result<(String, u16, u16), String>> {
        Box::pin(async { Err("offline demo".into()) })
    }
    fn scan_gaming<'a>(
        &'a self,
        _: &'a [Cluster],
        _: &'a str,
        _: &'a str,
        _: Option<&'a str>,
        _: Option<(f64, f64)>,
    ) -> BoxFuture<'a, Result<GamingScanReport, String>> {
        Box::pin(async { Ok(demo_gaming_report()) })
    }
}

struct DemoSettingsAndSplit {
    settings: AppSettings,
}

impl SettingsAndSplitBackend for DemoSettingsAndSplit {
    fn load_settings(&self) -> AppSettings {
        self.settings.clone()
    }
    fn save_settings(&self, _: &AppSettings) -> Result<(), String> {
        Ok(())
    }
    fn ensure_user_slice_dir(&self, _: &str) -> Option<String> {
        None
    }
    fn resolve_app_aliases(&self, _: Vec<String>) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async { Vec::new() })
    }
    fn reconcile_split_slices(&self, _: Vec<String>, _: SplitMode) -> BoxFuture<'_, Vec<u32>> {
        Box::pin(async { Vec::new() })
    }
    fn discover_desktop_apps(&self) -> BoxFuture<'_, Vec<DesktopAppEntry>> {
        Box::pin(async { Vec::new() })
    }
    fn app_statuses(
        &self,
        _: Vec<String>,
        _: Option<&'static str>,
    ) -> BoxFuture<'_, Vec<SplitAppStatus>> {
        Box::pin(async { demo_split_statuses() })
    }
    fn launch_app_in_slice(&self, _: &str, _: &str) -> Result<u32, String> {
        Err("offline demo".into())
    }
}

struct NoopNotifier;
impl NotificationTransport for NoopNotifier {
    fn notify_connected<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

struct NoopTray;
impl TrayUpdater for NoopTray {
    fn update_status<'a>(&'a self, _: &'a DaemonStatus) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

struct NoopEmitter;
impl StatusEmitter for NoopEmitter {
    fn emit_daemon_status(&self, _: &DaemonEnvelope) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_demo_presets_parse_and_build_expected_state() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        for &name in DemoPreset::ALL_NAMES {
            let preset = DemoPreset::parse(name).expect("preset must parse");
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let store = build_demo_store(preset, rt.handle().clone(), tx);
            assert!(store.demo_mode);
            assert_eq!(store.logged_in, Some(true));
            assert_eq!(store.clusters.len(), 12);
            assert!(store.has_fresh_gaming_report());
            assert!(!store.gaming_report.as_ref().unwrap().direct_beats_best_vpn());
        }
        assert_eq!(DemoPreset::parse("unknown"), None);
    }
}
