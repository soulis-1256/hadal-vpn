use serde::{Deserialize, Serialize};

use crate::config::split_host_port_u16;
use crate::error::{Result, HadalError};
use crate::servers::{Cluster, Coordinates};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameRegion {
    pub id: String,
    pub label: String,
    pub group: String,
    pub ping_host: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameProfile {
    pub id: String,
    pub name: String,
    pub regions: Vec<GameRegion>,
    #[serde(default)]
    pub process_aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DetectedGameServer {
    pub remote_ip: String,
    pub remote_port: u16,
    pub protocol: String,
    pub matched_pid: u32,
    pub process_name: String,
    #[serde(default)]
    pub packets: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PingStats {
    pub target: String,
    pub min_ms: f64,
    pub avg_ms: f64,
    pub max_ms: f64,
    pub mdev_ms: f64,
    pub loss_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EndpointCandidate {
    pub cluster_id: String,
    pub domain: String,
    pub endpoint_ip: String,
    pub location: String,
    pub country: String,
    pub load: Option<u32>,
    pub direct_rtt_ms: f64,
    pub estimated_total_ms: f64,
    pub verified_tunnel_ms: Option<f64>,
    pub verified_mdev_ms: Option<f64>,
    #[serde(default)]
    pub verified_loss_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GamingScanReport {
    pub game_id: String,
    pub region_id: String,
    pub target_host: String,
    #[serde(default)]
    pub resolved_target_ip: Option<String>,
    pub baseline_direct: Option<PingStats>,
    #[serde(default)]
    pub active_tunnel_ping: Option<PingStats>,
    #[serde(default)]
    pub active_tunnel_label: Option<String>,
    pub wan_pmtu: u16,
    pub recommended_mtu: u16,
    pub candidates: Vec<EndpointCandidate>,
    pub game_cidrs: Vec<String>,
    #[serde(default)]
    pub detected_server: Option<DetectedGameServer>,
    #[serde(default)]
    pub resolved_region_label: Option<String>,
}

/// Real-time progress stages emitted while a Gaming Boost scan is in flight.
#[derive(Debug, Clone, PartialEq)]
pub enum GamingScanProgress {
    DetectingServer {
        game_name: String,
    },
    DetectedServer {
        label: String,
        remote_ip: String,
        remote_port: u16,
        protocol: String,
    },
    ProbingRelays {
        cluster_count: usize,
    },
    SwitchingToDatacenterProbe {
        region_label: String,
    },
    VerifyingRelays {
        completed: usize,
        total: usize,
        best_location: Option<String>,
        best_ms: Option<f64>,
    },
    ConfirmingFinalists {
        count: usize,
    },
}

impl GamingScanReport {
    /// Returns the best candidate's verified (or estimated) RTT in milliseconds.
    #[must_use]
    pub fn best_candidate_rtt_ms(&self) -> Option<f64> {
        let best = self
            .candidates
            .iter()
            .find(|c| c.verified_tunnel_ms.is_some())
            .or_else(|| self.candidates.first())?;
        Some(best.verified_tunnel_ms.unwrap_or(best.estimated_total_ms))
    }

    /// True when a direct WAN baseline was measured and beats the best VPN candidate
    /// (i.e. every tested VPN route adds latency over playing without VPN).
    #[must_use]
    pub fn direct_beats_best_vpn(&self) -> bool {
        match (
            self.baseline_direct.as_ref().map(|b| b.avg_ms),
            self.best_candidate_rtt_ms(),
        ) {
            (Some(direct), Some(best_vpn)) => best_vpn > direct,
            _ => false,
        }
    }
}

fn make_region(
    id: &str,
    label: &str,
    group: &str,
    ping_host: &str,
    latitude: f64,
    longitude: f64,
) -> GameRegion {
    GameRegion {
        id: id.into(),
        label: label.into(),
        group: group.into(),
        ping_host: ping_host.into(),
        latitude,
        longitude,
    }
}

/// Shared AWS GameLift/EC2 datacenter metadata for games hosted directly on verified AWS regions.
fn aws_region_entry(code: &str) -> Option<(&'static str, &'static str, f64, f64)> {
    match code {
        "eu-central-1" => Some(("Europe · Frankfurt", "Europe", 50.1109, 8.6821)),
        "eu-west-1" => Some(("Europe · Ireland (Dublin)", "Europe", 53.3498, -6.2603)),
        "eu-west-2" => Some(("Europe · United Kingdom (London)", "Europe", 51.5072, -0.1276)),
        "eu-west-3" => Some(("Europe · France (Paris)", "Europe", 48.8566, 2.3522)),
        "eu-south-1" => Some(("Europe · Italy (Milan)", "Europe", 45.4642, 9.1900)),
        "eu-north-1" => Some(("Europe · Sweden (Stockholm)", "Europe", 59.3293, 18.0686)),
        "us-east-1" => Some(("NA-East · N. Virginia", "North America", 39.0438, -77.4874)),
        "us-east-2" => Some(("NA-East · Ohio", "North America", 40.0992, -82.806)),
        "us-west-1" => Some(("NA-West · N. California", "North America", 37.3382, -121.8863)),
        "us-west-2" => Some(("NA-West · Oregon", "North America", 45.8399, -119.7006)),
        "ca-central-1" => Some(("Canada · Montreal", "North America", 45.5017, -73.5673)),
        "sa-east-1" => Some(("Brazil · São Paulo", "South America", -23.5505, -46.6333)),
        "me-south-1" => Some(("Middle East · Bahrain", "Middle East", 26.2285, 50.586)),
        "me-central-1" => Some(("Middle East · UAE", "Middle East", 24.4539, 54.3773)),
        "af-south-1" => Some(("Africa · Cape Town", "Africa", -33.9249, 18.4241)),
        "ap-northeast-1" => Some(("Asia · Tokyo", "Asia", 35.6762, 139.6503)),
        "ap-northeast-2" => Some(("Asia · Seoul", "Asia", 37.5665, 126.978)),
        "ap-southeast-1" => Some(("Asia · Singapore", "Asia", 1.3521, 103.8198)),
        "ap-east-1" => Some(("Asia · Hong Kong", "Asia", 22.3193, 114.1694)),
        "ap-south-1" => Some(("Asia · Mumbai", "Asia", 19.076, 72.8777)),
        "ap-southeast-2" => Some(("Oceania · Sydney", "Oceania", -33.8688, 151.2093)),
        _ => None,
    }
}

fn aws_game_profile(
    id: &str,
    name: &str,
    region_codes: &[&str],
    process_aliases: &[&str],
) -> GameProfile {
    let regions = region_codes
        .iter()
        .filter_map(|&code| {
            let (label, group, lat, lon) = aws_region_entry(code)?;
            Some(make_region(
                code,
                label,
                group,
                &format!("dynamodb.{code}.amazonaws.com"),
                lat,
                lon,
            ))
        })
        .collect();
    GameProfile {
        id: id.into(),
        name: name.into(),
        regions,
        process_aliases: process_aliases.iter().map(|s| (*s).to_string()).collect(),
    }
}

pub fn builtin_games() -> Vec<GameProfile> {
    const FORTNITE_REGIONS: &[(&str, &str, &str, &str, f64, f64)] = &[
        (
            "eu-de",
            "Europe · Germany (Frankfurt · AWS)",
            "Europe",
            "ping-de.ds.on.epicgames.com",
            50.1109,
            8.6821,
        ),
        (
            "eu-de-gcp",
            "Europe · Germany (Frankfurt · GCP)",
            "Europe",
            "storage.europe-west3.rep.googleapis.com",
            50.1109,
            8.6821,
        ),
        (
            "eu-fr",
            "Europe · France (Paris · AWS)",
            "Europe",
            "ping-fr.ds.on.epicgames.com",
            48.8566,
            2.3522,
        ),
        (
            "eu-fr-gcp",
            "Europe · France (Paris · GCP)",
            "Europe",
            "storage.europe-west9.rep.googleapis.com",
            48.8566,
            2.3522,
        ),
        (
            "eu-gb",
            "Europe · UK (London · AWS)",
            "Europe",
            "ping-gb.ds.on.epicgames.com",
            51.5072,
            -0.1276,
        ),
        (
            "eu-gb-gcp",
            "Europe · UK (London · GCP)",
            "Europe",
            "storage.europe-west2.rep.googleapis.com",
            51.5072,
            -0.1276,
        ),
        (
            "eu-be-gcp",
            "Europe · Belgium (St. Ghislain · GCP)",
            "Europe",
            "storage.europe-west1.rep.googleapis.com",
            50.4541,
            3.8190,
        ),
        (
            "eu-it-gcp",
            "Europe · Italy (Milan · GCP)",
            "Europe",
            "storage.europe-west8.rep.googleapis.com",
            45.4642,
            9.1900,
        ),
        (
            "na-va",
            "NA-East · Virginia (AWS)",
            "North America",
            "ping-va.ds.on.epicgames.com",
            39.0438,
            -77.4874,
        ),
        (
            "na-va-gcp",
            "NA-East · Virginia (GCP)",
            "North America",
            "storage.us-east4.rep.googleapis.com",
            39.0438,
            -77.4874,
        ),
        (
            "na-oh",
            "NA-East · Ohio (AWS)",
            "North America",
            "ping-oh.ds.on.epicgames.com",
            40.0992,
            -82.806,
        ),
        (
            "na-oh-gcp",
            "NA-East · Ohio (GCP)",
            "North America",
            "storage.us-east5.rep.googleapis.com",
            40.0992,
            -82.806,
        ),
        (
            "na-tx",
            "NA-Central · Texas (AWS)",
            "North America",
            "ping-tx.ds.on.epicgames.com",
            32.7767,
            -96.797,
        ),
        (
            "na-tx-gcp",
            "NA-Central · Texas (GCP)",
            "North America",
            "storage.us-south1.rep.googleapis.com",
            32.7767,
            -96.797,
        ),
        (
            "na-ia",
            "NA-Central · Iowa (AWS)",
            "North America",
            "ping-ia.ds.on.epicgames.com",
            41.5868,
            -93.625,
        ),
        (
            "na-ia-gcp",
            "NA-Central · Iowa (GCP)",
            "North America",
            "storage.us-central1.rep.googleapis.com",
            41.5868,
            -93.625,
        ),
        (
            "na-or",
            "NA-West · Oregon (AWS)",
            "North America",
            "ping-or.ds.on.epicgames.com",
            45.8399,
            -119.7006,
        ),
        (
            "na-or-gcp",
            "NA-West · Oregon (GCP)",
            "North America",
            "storage.us-west1.rep.googleapis.com",
            45.8399,
            -119.7006,
        ),
        (
            "na-ncal",
            "NA-West · N. California (AWS)",
            "North America",
            "ping-ncal.ds.on.epicgames.com",
            37.3382,
            -121.8863,
        ),
        (
            "na-ncal-gcp",
            "NA-West · Los Angeles (GCP)",
            "North America",
            "storage.us-west2.rep.googleapis.com",
            34.0522,
            -118.2437,
        ),
        (
            "na-mx",
            "Mexico",
            "North America",
            "ping-mx.ds.on.epicgames.com",
            19.4326,
            -99.1332,
        ),
        (
            "sa-br",
            "Brazil · São Paulo (AWS)",
            "South America",
            "ping-sao.ds.on.epicgames.com",
            -23.5505,
            -46.6333,
        ),
        (
            "sa-br-gcp",
            "Brazil · São Paulo (GCP)",
            "South America",
            "storage.southamerica-east1.rep.googleapis.com",
            -23.5505,
            -46.6333,
        ),
        (
            "ap-tok",
            "Asia · Tokyo (AWS)",
            "Asia",
            "ping-tok.ds.on.epicgames.com",
            35.6762,
            139.6503,
        ),
        (
            "ap-tok-gcp",
            "Asia · Tokyo (GCP)",
            "Asia",
            "storage.asia-northeast1.rep.googleapis.com",
            35.6762,
            139.6503,
        ),
        (
            "oce-syd",
            "Oceania · Sydney (AWS)",
            "Oceania",
            "ping-syd.ds.on.epicgames.com",
            -33.8688,
            151.2093,
        ),
        (
            "oce-syd-gcp",
            "Oceania · Sydney (GCP)",
            "Oceania",
            "storage.australia-southeast1.rep.googleapis.com",
            -33.8688,
            151.2093,
        ),
        (
            "me-bah",
            "Middle East · Bahrain",
            "Middle East",
            "ping-bah.ds.on.epicgames.com",
            26.2285,
            50.586,
        ),
        (
            "me-mum",
            "Middle East · Mumbai (AWS)",
            "Middle East",
            "ping-mum.ds.on.epicgames.com",
            19.076,
            72.8777,
        ),
        (
            "me-mum-gcp",
            "Middle East · Mumbai (GCP)",
            "Middle East",
            "storage.asia-south1.rep.googleapis.com",
            19.076,
            72.8777,
        ),
        (
            "me-il",
            "Middle East · Israel (AWS)",
            "Middle East",
            "ping-il.ds.on.epicgames.com",
            32.0853,
            34.7818,
        ),
        (
            "me-il-gcp",
            "Middle East · Tel Aviv (GCP)",
            "Middle East",
            "storage.me-west1.rep.googleapis.com",
            32.0853,
            34.7818,
        ),
    ];

    const FFXIV_REGIONS: &[(&str, &str, &str, &str, f64, f64)] = &[
        (
            "eu-chaos",
            "Europe · Chaos (Frankfurt)",
            "Europe",
            "neolobby06.ffxiv.com",
            50.1155,
            8.6842,
        ),
        (
            "eu-light",
            "Europe · Light (Frankfurt)",
            "Europe",
            "neolobby07.ffxiv.com",
            50.1155,
            8.6842,
        ),
        (
            "na-aether",
            "NA · Aether (San Jose)",
            "North America",
            "neolobby02.ffxiv.com",
            37.3394,
            -121.8950,
        ),
        (
            "na-primal",
            "NA · Primal (San Jose)",
            "North America",
            "neolobby04.ffxiv.com",
            37.3394,
            -121.8950,
        ),
        (
            "na-crystal",
            "NA · Crystal (San Jose)",
            "North America",
            "neolobby08.ffxiv.com",
            37.3394,
            -121.8950,
        ),
        (
            "na-dynamis",
            "NA · Dynamis (San Jose)",
            "North America",
            "neolobby11.ffxiv.com",
            37.3394,
            -121.8950,
        ),
        (
            "jp-tokyo",
            "Japan · Tokyo",
            "Asia",
            "neolobby01.ffxiv.com",
            35.6895,
            139.6917,
        ),
        (
            "oce-materia",
            "Oceania · Materia (Sydney)",
            "Oceania",
            "neolobby09.ffxiv.com",
            -33.8678,
            151.2073,
        ),
    ];

    const WOT_REGIONS: &[(&str, &str, &str, &str, f64, f64)] = &[
        (
            "eu1",
            "EU1 · Amsterdam",
            "Europe",
            "login.p1.worldoftanks.eu",
            52.3740,
            4.8897,
        ),
        (
            "eu2",
            "EU2 · Luxembourg",
            "Europe",
            "login.p2.worldoftanks.eu",
            49.5804,
            6.1117,
        ),
        (
            "eu3",
            "EU3 · Central (Luxembourg)",
            "Europe",
            "login.p3.worldoftanks.eu",
            49.5804,
            6.1117,
        ),
        (
            "eu4",
            "EU4 · Kazakhstan (Almaty)",
            "Asia",
            "login.p4.worldoftanks.eu",
            43.2525,
            76.9115,
        ),
    ];

    let to_regions = |rows: &[(&str, &str, &str, &str, f64, f64)]| -> Vec<GameRegion> {
        rows.iter()
            .map(|&(id, label, grp, host, lat, lon)| make_region(id, label, grp, host, lat, lon))
            .collect()
    };

    let to_aliases = |rows: &[&str]| -> Vec<String> { rows.iter().map(|s| (*s).to_string()).collect() };

    vec![
        GameProfile {
            id: "fortnite".into(),
            name: "Fortnite".into(),
            regions: to_regions(FORTNITE_REGIONS),
            process_aliases: to_aliases(&[
                "fortniteclient-win64-shipping.exe",
                "fortniteclient-win64-shipping",
                "fortniteclient",
                "fortnite",
            ]),
        },
        aws_game_profile(
            "apex",
            "Apex Legends",
            &[
                "eu-central-1",
                "eu-west-2",
                "eu-north-1",
                "us-east-1",
                "us-east-2",
                "us-west-2",
                "sa-east-1",
                "me-south-1",
                "ap-northeast-1",
                "ap-southeast-1",
                "ap-east-1",
                "ap-southeast-2",
            ],
            &["r5apex.exe", "r5apex_dx12.exe", "r5apex", "r5apex_dx12"],
        ),
        aws_game_profile(
            "pubg",
            "PUBG",
            &[
                "eu-central-1",
                "eu-west-1",
                "eu-west-2",
                "eu-north-1",
                "us-east-1",
                "us-east-2",
                "us-west-1",
                "us-west-2",
                "ca-central-1",
                "sa-east-1",
                "me-south-1",
                "af-south-1",
                "ap-northeast-2",
                "ap-northeast-1",
                "ap-southeast-1",
                "ap-south-1",
                "ap-southeast-2",
            ],
            &["tslgame.exe", "tslgame"],
        ),
        aws_game_profile(
            "dbd",
            "Dead by Daylight",
            &[
                "eu-central-1",
                "eu-west-1",
                "eu-west-2",
                "us-east-1",
                "us-east-2",
                "us-west-1",
                "us-west-2",
                "ca-central-1",
                "sa-east-1",
                "me-south-1",
                "ap-northeast-2",
                "ap-northeast-1",
                "ap-southeast-1",
                "ap-east-1",
                "ap-south-1",
                "ap-southeast-2",
            ],
            &[
                "deadbydaylight-win64-shipping.exe",
                "deadbydaylight-egs-shipping.exe",
                "deadbydaylight",
            ],
        ),
        GameProfile {
            id: "ffxiv".into(),
            name: "FFXIV".into(),
            regions: to_regions(FFXIV_REGIONS),
            process_aliases: to_aliases(&["ffxiv_dx11.exe", "ffxiv.exe", "ffxiv_dx11", "ffxiv"]),
        },
        GameProfile {
            id: "wot".into(),
            name: "World of Tanks".into(),
            regions: to_regions(WOT_REGIONS),
            process_aliases: to_aliases(&["worldoftanks.exe", "worldoftanks"]),
        },
        aws_game_profile(
            "cs2",
            "Counter-Strike 2",
            &[
                "eu-central-1",
                "eu-west-1",
                "eu-west-2",
                "eu-west-3",
                "eu-south-1",
                "eu-north-1",
                "us-east-1",
                "us-east-2",
                "us-west-1",
                "us-west-2",
                "sa-east-1",
                "me-central-1",
                "af-south-1",
                "ap-northeast-1",
                "ap-northeast-2",
                "ap-southeast-1",
                "ap-south-1",
                "ap-southeast-2",
            ],
            &["cs2", "cs2.exe"],
        ),
        aws_game_profile(
            "rocketleague",
            "Rocket League",
            &[
                "eu-central-1",
                "eu-west-1",
                "eu-west-2",
                "us-east-1",
                "us-west-2",
                "sa-east-1",
                "me-south-1",
                "af-south-1",
                "ap-northeast-1",
                "ap-southeast-1",
                "ap-southeast-2",
            ],
            &["rocketleague.exe", "rocketleague"],
        ),
        aws_game_profile(
            "overwatch",
            "Overwatch 2",
            &[
                "eu-central-1",
                "eu-west-2",
                "eu-north-1",
                "us-east-1",
                "us-west-1",
                "sa-east-1",
                "me-south-1",
                "ap-northeast-1",
                "ap-northeast-2",
                "ap-southeast-1",
                "ap-southeast-2",
            ],
            &["overwatch.exe", "overwatch"],
        ),
    ]
}

pub fn find_game_profile(game_id: &str) -> Option<GameProfile> {
    builtin_games()
        .into_iter()
        .find(|g| g.id.eq_ignore_ascii_case(game_id))
}

pub fn find_game_region(game_id: &str, region_id: &str) -> Option<GameRegion> {
    find_game_profile(game_id).and_then(|g| {
        g.regions
            .into_iter()
            .find(|r| r.id.eq_ignore_ascii_case(region_id))
    })
}

/// Resolve a game region dynamically when `region_id` is `"auto"` or empty by selecting the
/// geographically closest region to `user_coords` (avoiding any Europe-hardcoded default).
pub fn resolve_auto_game_region(
    game_id: &str,
    region_id: &str,
    user_coords: Option<(f64, f64)>,
) -> Option<GameRegion> {
    let trimmed = region_id.trim();
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
        if let Some(exact) = find_game_region(game_id, trimmed) {
            return Some(exact);
        }
    }
    if let Some((lat, lon)) = user_coords {
        if let Some(nearest) = find_nearest_game_region(game_id, lat, lon, None) {
            return Some(nearest);
        }
    }
    find_game_profile(game_id).and_then(|g| g.regions.into_iter().next())
}

/// Match detected live server coordinates (and optional ISP/cloud org hint) to the nearest
/// pingable region for `game_id` (falling back across all built-in regions if needed).
pub fn find_nearest_game_region(
    game_id: &str,
    lat: f64,
    lon: f64,
    org_hint: Option<&str>,
) -> Option<GameRegion> {
    let want_gcp = org_hint
        .map(|s| {
            let l = s.to_lowercase();
            l.contains("google") || l.contains("gcp")
        })
        .unwrap_or(false);
    let want_aws = org_hint
        .map(|s| {
            let l = s.to_lowercase();
            l.contains("amazon") || l.contains("aws")
        })
        .unwrap_or(false);

    let score_region = |r: &GameRegion| -> f64 {
        let dist = haversine_km(lat, lon, r.latitude, r.longitude);
        let is_gcp = r.id.contains("gcp") || r.ping_host.contains("googleapis.com");
        let is_aws = r.label.contains("AWS")
            || r.ping_host.contains("amazonaws.com")
            || r.ping_host.contains("epicgames.com");
        let provider_bias = if (want_gcp && is_gcp) || (want_aws && is_aws) {
            -120.0
        } else {
            0.0
        };
        dist + provider_bias
    };

    let candidates: Vec<GameRegion> = find_game_profile(game_id)
        .map(|g| g.regions)
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| {
            builtin_games()
                .into_iter()
                .flat_map(|g| g.regions)
                .collect()
        });

    candidates.into_iter().min_by(|a, b| {
        score_region(a)
            .partial_cmp(&score_region(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

/// Extract the bare host from a `host` or `host:port` string without duplicating port-splitting logic.
pub fn strip_host_port(host_or_addr: &str) -> String {
    let trimmed = host_or_addr.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    split_host_port_u16(trimmed).0
}

pub fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 6371.0_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().atan2((1.0 - a).sqrt())
}

/// Estimate realistic second-hop optical fiber RTT (ms) from a VPN relay to a target datacenter.
/// Accounts for route curvature (~1.45x geodesic), fiber refractive index (~102 km/ms RTT),
/// and ~0.8 ms same-city IX/AWS peering overhead.
pub fn estimate_fiber_rtt_ms(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    0.8 + haversine_km(lat1, lon1, lat2, lon2) / 52.0
}

pub fn is_special_cluster(c: &Cluster) -> bool {
    let name = c.connection_name.as_deref().unwrap_or("").to_lowercase();
    let ctype = c.cluster_type.as_deref().unwrap_or("").to_lowercase();
    name.contains("-st") || ctype.contains("static") || c.tags.iter().any(|t| t == "static")
}

/// Detect virtual/geo-spoofed Surfshark clusters whose advertised city coordinates do not match
/// their physical server location (e.g. `li-qvu` Vaduz hosted in Vienna).
pub fn is_virtual_cluster(c: &Cluster) -> bool {
    let ctype = c.cluster_type.as_deref().unwrap_or("").to_lowercase();
    ctype.contains("virtual") || c.tags.iter().any(|t| t.eq_ignore_ascii_case("virtual"))
}

pub fn recommended_wg_mtu(wan_pmtu: u16) -> u16 {
    // Subtract 80 bytes (worst-case IPv6/NAT-T + WireGuard encapsulation) so frames never fragment.
    wan_pmtu.saturating_sub(80).clamp(1280, 1420)
}

/// Convert a slice of IPv4 addresses into deduplicated `/24` game-routing prefixes.
pub fn cidrs_from_ipv4s(ips: &[std::net::Ipv4Addr]) -> Vec<String> {
    let mut cidrs = Vec::new();
    for ip in ips {
        let octets = ip.octets();
        // /24 covers match instances on the same game server subnet while keeping non-game traffic off VPN
        let cidr = format!("{}.{}.{}.0/24", octets[0], octets[1], octets[2]);
        if !cidrs.contains(&cidr) {
            cidrs.push(cidr);
        }
    }
    cidrs
}

/// Resolve the target host and optional geographic coordinates for a built-in game region or custom host.
pub fn resolve_gaming_target(
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
) -> Result<(String, Option<(f64, f64)>)> {
    let region = find_game_region(game_id, region_id);
    let target_host = custom_host
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .or_else(|| region.as_ref().map(|r| r.ping_host.clone()))
        .ok_or_else(|| HadalError::Custom(format!("Unknown game/region {game_id}/{region_id}")))?;
    let target_coords = region.as_ref().map(|r| (r.latitude, r.longitude));
    Ok((target_host, target_coords))
}

/// Construct a scored [`EndpointCandidate`] from a cluster, measured WAN RTT, and target coordinates.
pub fn build_endpoint_candidate(
    cluster: &Cluster,
    endpoint_ip: &str,
    direct_rtt_ms: f64,
    target_coords: Option<(f64, f64)>,
) -> EndpointCandidate {
    let domain = cluster.connection_name.clone().unwrap_or_default();
    let target_est_ms = if let (
        Some(Coordinates {
            latitude: Some(lat),
            longitude: Some(lon),
        }),
        Some((tlat, tlon)),
    ) = (&cluster.coordinates, target_coords)
    {
        estimate_fiber_rtt_ms(*lat, *lon, tlat, tlon)
    } else {
        6.0
    };
    EndpointCandidate {
        cluster_id: cluster.id.clone(),
        domain,
        endpoint_ip: endpoint_ip.to_string(),
        location: cluster.location.clone().unwrap_or_else(|| "Unknown".into()),
        country: cluster.country.clone().unwrap_or_else(|| "Unknown".into()),
        load: cluster.load,
        direct_rtt_ms,
        estimated_total_ms: direct_rtt_ms + target_est_ms,
        verified_tunnel_ms: None,
        verified_mdev_ms: None,
        verified_loss_pct: None,
    }
}
