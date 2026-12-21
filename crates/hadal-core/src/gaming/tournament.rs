use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::client::{KeyRegistrar, HadalClient};
use crate::config::{endpoint_for_domain, split_host_port_u16, DEFAULT_WG_PORT};
use crate::error::{Result, HadalError};
use crate::gaming::doh::{
    discover_doh_ipv4s_with, resolve_fastest_endpoint_ip_with, ReqwestDohTransport,
};
use crate::gaming::probe::{
    discover_wan_pmtu_with_prober, probe_gaming_candidates_with_coords, SystemNetworkProber,
};
use crate::gaming::selection::{
    finalize_gaming_candidates, pick_diverse_verify_targets, pick_pass2_finalists,
    select_candidate_clusters, sort_gaming_candidates,
};
use crate::gaming::traits::{DohTransport, NetworkProber};
use crate::gaming::types::{
    build_endpoint_candidate, cidrs_from_ipv4s, find_game_profile, find_nearest_game_region,
    haversine_km, recommended_wg_mtu, resolve_gaming_target, strip_host_port, DetectedGameServer,
    EndpointCandidate, GamingScanReport,
};
use crate::ipc::{
    DaemonClient, DaemonRequest, DaemonResponse, TunnelState, UnixDaemonClient,
    VerifiedTunnelResult, VerifyTarget,
};
use crate::servers::Cluster;
use crate::wireguard::{KeyPairGenerator, OsKeyPairGenerator};

/// Resolve the endpoint IP and effective WireGuard MTU, routing DoH + ICMP/PMTU probes through
/// `hadald`'s control-plane mark whenever the daemon is currently in `KillswitchLocked`.
pub async fn prepare_connect_target(
    socket_path: &Path,
    domain: &str,
    auto_mtu: bool,
    manual_mtu: Option<u16>,
    endpoint_override: Option<&str>,
    mtu_override: Option<u16>,
) -> Result<(String, u16, u16)> {
    let daemon = UnixDaemonClient::new(socket_path);
    let doh = Arc::new(ReqwestDohTransport::default_client(true)?);
    let prober = Arc::new(SystemNetworkProber);
    prepare_connect_target_with(
        &daemon,
        doh,
        prober,
        domain,
        auto_mtu,
        manual_mtu,
        endpoint_override,
        mtu_override,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn prepare_connect_target_with(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
    domain: &str,
    auto_mtu: bool,
    manual_mtu: Option<u16>,
    endpoint_override: Option<&str>,
    mtu_override: Option<u16>,
) -> Result<(String, u16, u16)> {
    let raw_target = endpoint_override
        .map(str::to_string)
        .unwrap_or_else(|| endpoint_for_domain(domain));
    let (host, port) = split_host_port_u16(&raw_target);
    let need_pmtu = mtu_override.is_none() && auto_mtu;

    let locked = daemon
        .status()
        .await
        .map(|s| s.state == TunnelState::KillswitchLocked)
        .unwrap_or(false);

    if locked {
        match daemon
            .send(&DaemonRequest::PrepareEndpoint {
                domain: host,
                discover_pmtu: need_pmtu,
            })
            .await?
        {
            DaemonResponse::Prepared {
                endpoint_ip,
                wan_pmtu,
            } => {
                let effective_mtu = resolve_effective_mtu(
                    mtu_override,
                    auto_mtu,
                    manual_mtu,
                    wan_pmtu.unwrap_or(1492),
                );
                return Ok((endpoint_ip, port, effective_mtu));
            }
            other => {
                return Err(HadalError::Custom(format!(
                    "Unexpected PrepareEndpoint response: {other:?}"
                )));
            }
        }
    }

    let endpoint_ip = resolve_fastest_endpoint_ip_with(&host, doh, prober.clone())
        .await?
        .to_string();
    let wan_pmtu = if need_pmtu {
        tokio::task::spawn_blocking(move || {
            discover_wan_pmtu_with_prober("1.1.1.1", None, prober.as_ref())
        })
        .await
        .unwrap_or(1492)
    } else {
        1492
    };
    let effective_mtu = resolve_effective_mtu(mtu_override, auto_mtu, manual_mtu, wan_pmtu);
    Ok((endpoint_ip, port, effective_mtu))
}

fn resolve_effective_mtu(
    mtu_override: Option<u16>,
    auto_mtu: bool,
    manual_mtu: Option<u16>,
    wan_pmtu: u16,
) -> u16 {
    match mtu_override {
        Some(m) => m,
        None if auto_mtu => recommended_wg_mtu(wan_pmtu),
        None => manual_mtu.unwrap_or(1412),
    }
}

/// Run a Gaming Mode scan, automatically routing WAN baseline/PMTU/endpoint probes through
/// `hadald`'s `CONTROL_FWMARK` whenever the tunnel is `Protected` or `KillswitchLocked` so
/// measurements always reflect the real ISP WAN rather than the active WireGuard tunnel.
pub async fn scan_gaming_with_daemon(
    socket_path: &Path,
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
    verify_client: Option<&HadalClient>,
) -> Result<GamingScanReport> {
    let daemon = UnixDaemonClient::new(socket_path);
    let doh = Arc::new(ReqwestDohTransport::default_client(true)?);
    let prober = Arc::new(SystemNetworkProber);
    let keys = OsKeyPairGenerator;
    let registrar: Option<&dyn KeyRegistrar> = verify_client.map(|c| c as &dyn KeyRegistrar);
    scan_gaming_with_deps(
        &daemon,
        doh,
        prober,
        &keys,
        registrar,
        clusters,
        game_id,
        region_id,
        custom_host,
        user_coords,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn scan_gaming_with_deps(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
    keys: &dyn KeyPairGenerator,
    registrar: Option<&dyn KeyRegistrar>,
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
) -> Result<GamingScanReport> {
    scan_gaming_with_deps_and_coords(
        daemon,
        doh,
        prober,
        keys,
        registrar,
        clusters,
        game_id,
        region_id,
        custom_host,
        user_coords,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn scan_gaming_with_deps_and_coords(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
    keys: &dyn KeyPairGenerator,
    registrar: Option<&dyn KeyRegistrar>,
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
    override_target_coords: Option<(f64, f64)>,
) -> Result<GamingScanReport> {
    let status = daemon.status().await.ok();
    let needs_control_wan = status.as_ref().is_some_and(|s| {
        matches!(
            s.state,
            TunnelState::Protected | TunnelState::KillswitchLocked
        )
    });

    if !needs_control_wan {
        let mut report = probe_gaming_candidates_with_coords(
            clusters,
            game_id,
            region_id,
            custom_host,
            user_coords,
            override_target_coords,
            doh.clone(),
            prober,
        )
        .await?;
        if status
            .as_ref()
            .is_some_and(|s| s.state == TunnelState::Disconnected)
        {
            if let Some(reg) = registrar {
                verify_top_candidates_with(daemon, doh, keys, reg, clusters, &mut report).await;
            }
        }
        finalize_gaming_candidates(&mut report.candidates, 3, 15);
        return Ok(report);
    }

    let (target_host, resolved_coords) = resolve_gaming_target(game_id, region_id, custom_host)?;
    let target_coords = override_target_coords.or(resolved_coords);
    let selected = select_candidate_clusters(clusters, user_coords, target_coords, 12);

    let mut cluster_by_domain: HashMap<String, Cluster> = HashMap::new();
    let mut domains = Vec::new();
    for c in selected {
        if let Some(ref dom) = c.connection_name {
            let host = strip_host_port(dom);
            if !host.is_empty() && !cluster_by_domain.contains_key(&host) {
                domains.push(host.clone());
                cluster_by_domain.insert(host, c);
            }
        }
    }

    let is_protected = status
        .as_ref()
        .is_some_and(|s| s.state == TunnelState::Protected);
    let active_label = status
        .as_ref()
        .filter(|s| s.state == TunnelState::Protected)
        .and_then(|s| s.location.clone().or_else(|| s.country.clone()));

    let resp = daemon
        .send(&DaemonRequest::ProbeWanGaming {
            target_host: target_host.clone(),
            domains,
        })
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("unknown variant") {
                HadalError::Custom(
                    "Installed hadald is older than this client; reinstall hadald and run `sudo systemctl restart hadald`."
                        .into(),
                )
            } else {
                e
            }
        })?;

    let probe = match resp {
        DaemonResponse::WanGamingProbed(p) => p,
        other => {
            return Err(HadalError::Custom(format!(
                "Unexpected ProbeWanGaming response: {other:?}"
            )));
        }
    };

    // Measure the active tunnel against the exact same pinned target IP returned by WAN probing
    // (falling back to target_host if an older daemon omitted resolved_target_ip).
    let active_tunnel_ping = if is_protected {
        let pinned_target = probe.resolved_target_ip.clone();
        let display_target = target_host.clone();
        let tunnel_prober = prober.clone();
        tokio::task::spawn_blocking(move || {
            pinned_target
                .as_deref()
                .and_then(|ip| {
                    let mut st = tunnel_prober.measure_icmp(ip, 4, None, None)?;
                    st.target = display_target.clone();
                    Some(st)
                })
                .or_else(|| tunnel_prober.measure_icmp(&display_target, 4, None, None))
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };

    let mut candidates: Vec<EndpointCandidate> = probe
        .endpoints
        .into_iter()
        .filter_map(|ep| {
            let cluster = cluster_by_domain.get(&ep.domain)?;
            Some(build_endpoint_candidate(
                cluster,
                &ep.endpoint_ip,
                ep.min_ms,
                target_coords,
            ))
        })
        .collect();
    sort_gaming_candidates(&mut candidates);

    let mut report = GamingScanReport {
        game_id: game_id.to_string(),
        region_id: region_id.to_string(),
        target_host,
        resolved_target_ip: probe.resolved_target_ip,
        baseline_direct: probe.baseline_direct,
        active_tunnel_ping,
        active_tunnel_label: active_label,
        wan_pmtu: probe.wan_pmtu,
        recommended_mtu: recommended_wg_mtu(probe.wan_pmtu),
        candidates,
        game_cidrs: probe.game_cidrs,
        detected_server: None,
        resolved_region_label: None,
    };

    if is_protected {
        if let Some(reg) = registrar {
            verify_top_candidates_with(daemon, doh, keys, reg, clusters, &mut report).await;
        }
    }
    finalize_gaming_candidates(&mut report.candidates, 3, 15);
    Ok(report)
}

pub fn build_verify_targets(
    candidates: &[EndpointCandidate],
    clusters: &[Cluster],
) -> Vec<VerifyTarget> {
    candidates
        .iter()
        .filter_map(|cand| {
            let pub_key = clusters
                .iter()
                .find(|c| c.id == cand.cluster_id)
                .and_then(|c| c.pub_key.clone())
                .filter(|k| !k.is_empty())?;
            Some(VerifyTarget {
                cluster_id: cand.cluster_id.clone(),
                endpoint_ip: cand.endpoint_ip.clone(),
                endpoint_port: DEFAULT_WG_PORT,
                pub_key,
            })
        })
        .collect()
}

pub fn apply_verified_results(report: &mut GamingScanReport, results: Vec<VerifiedTunnelResult>) {
    for res in results {
        if let Some(cand) = report
            .candidates
            .iter_mut()
            .find(|c| c.cluster_id == res.cluster_id && c.endpoint_ip == res.endpoint_ip)
        {
            cand.verified_tunnel_ms = Some(res.avg_ms);
            cand.verified_mdev_ms = Some(res.mdev_ms);
            cand.verified_loss_pct = Some(res.loss_pct);
        }
    }
    sort_gaming_candidates(&mut report.candidates);
}

/// Measure real end-to-end RTT through an isolated `hadal-probe` WireGuard tunnel (both when
/// disconnected and while protected): Pass 1 sweeps up to 12 city & `/16`-subnet diverse
/// candidates (4 samples each), then Pass 2 confirms the top 3 winners with 8 steady-state samples
/// so jitter/loss decide the podium.
pub async fn verify_top_candidates_with(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    keys: &dyn KeyPairGenerator,
    registrar: &dyn KeyRegistrar,
    clusters: &[Cluster],
    report: &mut GamingScanReport,
) {
    if report.candidates.is_empty() || !registrar.has_session().await {
        return;
    }

    let diverse = pick_diverse_verify_targets(&report.candidates, 12);
    let targets = build_verify_targets(&diverse, clusters);
    if targets.is_empty() {
        return;
    }

    let target_ip = if let Some(pinned) = report.resolved_target_ip.clone() {
        pinned
    } else {
        let host = strip_host_port(&report.target_host);
        let mut resolved: Vec<std::net::Ipv4Addr> = discover_doh_ipv4s_with(doh, &host, 443)
            .await
            .into_iter()
            .map(|s| *s.ip())
            .collect();
        resolved.sort();
        resolved.dedup();
        let Some(first) = resolved.first().map(ToString::to_string) else {
            return;
        };
        report.resolved_target_ip = Some(first.clone());
        first
    };

    let Ok(wg_key) = registrar.ensure_wireguard_key(keys).await else {
        return;
    };

    if !run_verify_pass(
        daemon,
        &target_ip,
        &wg_key.private_key,
        &wg_key.address,
        targets,
        4,
        report,
    )
    .await
    {
        return;
    }

    // Pass 2: Confirm top 3 reachable winners with deeper steady-state sampling, plus up to 1
    // fast unverified sibling IP from each of the top 2 winning /16 subnets to beat per-IP ECMP.
    let finalist_cands = pick_pass2_finalists(&report.candidates, 3, 2);
    let finalist_targets = build_verify_targets(&finalist_cands, clusters);
    if !finalist_targets.is_empty() {
        let _ = run_verify_pass(
            daemon,
            &target_ip,
            &wg_key.private_key,
            &wg_key.address,
            finalist_targets,
            8,
            report,
        )
        .await;
    }
}

async fn run_verify_pass(
    daemon: &dyn DaemonClient,
    target_ip: &str,
    priv_key: &str,
    address: &str,
    targets: Vec<VerifyTarget>,
    samples: u32,
    report: &mut GamingScanReport,
) -> bool {
    let Ok(DaemonResponse::GamingTunnelsVerified(results)) = daemon
        .send(&DaemonRequest::VerifyGamingTunnels {
            target_ip: target_ip.to_string(),
            priv_key: priv_key.to_string(),
            address: address.to_string(),
            mtu: report.recommended_mtu,
            targets,
            samples: Some(samples),
        })
        .await
    else {
        return false;
    };
    apply_verified_results(report, results);
    true
}

#[derive(Debug, Clone)]
struct DetectedIpGeo {
    lat: f64,
    lon: f64,
    city: Option<String>,
    country: Option<String>,
    org: Option<String>,
}

fn parse_ipwho_geo(body: &[u8]) -> Option<DetectedIpGeo> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if v.get("success").and_then(|s| s.as_bool()) == Some(false) {
        return None;
    }
    let lat = v.get("latitude")?.as_f64()?;
    let lon = v.get("longitude")?.as_f64()?;
    let city = v
        .get("city")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let country = v
        .get("country")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let org = v
        .get("connection")
        .and_then(|c| c.get("org").or_else(|| c.get("isp")))
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    Some(DetectedIpGeo {
        lat,
        lon,
        city,
        country,
        org,
    })
}

async fn lookup_detected_ip_geo(
    daemon: &dyn DaemonClient,
    ip: &str,
    via_daemon_control: bool,
) -> Option<DetectedIpGeo> {
    let url = format!("https://ipwho.is/{ip}");
    if via_daemon_control {
        if let Ok(DaemonResponse::Http {
            status: 200..=299,
            body,
        }) = daemon
            .send(&DaemonRequest::ControlHttp {
                method: "GET".into(),
                url,
                headers: Vec::new(),
                body: None,
            })
            .await
        {
            return parse_ipwho_geo(&body);
        }
        return None;
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(2500))
        .build()
        .ok()?;
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.bytes().await.ok()?;
    parse_ipwho_geo(&body)
}

fn format_detected_region_label(
    geo: Option<&DetectedIpGeo>,
    detected: &DetectedGameServer,
    fallback_region: Option<&str>,
) -> String {
    if let Some(g) = geo {
        let place = match (g.city.as_deref(), g.country.as_deref()) {
            (Some(c), Some(co)) if !c.eq_ignore_ascii_case(co) => format!("{c}, {co}"),
            (Some(c), _) => c.to_string(),
            (None, Some(co)) => co.to_string(),
            (None, None) => String::new(),
        };
        if !place.is_empty() {
            return place;
        }
    }
    if let Some(reg) = fallback_region {
        return reg.to_string();
    }
    format!("Live · {}:{}", detected.remote_ip, detected.remote_port)
}

fn prepend_detected_cidr(report: &mut GamingScanReport, remote_ip: &str) {
    if let Ok(ip) = remote_ip.parse::<std::net::Ipv4Addr>() {
        for cidr in cidrs_from_ipv4s(&[ip]).into_iter().rev() {
            if let Some(pos) = report.game_cidrs.iter().position(|c| c == &cidr) {
                report.game_cidrs.remove(pos);
            }
            report.game_cidrs.insert(0, cidr);
        }
    }
}

/// Detect the currently active game match server via `hadald` and run the full WireGuard
/// gaming route tournament against it (automatically falling back to the co-located datacenter
/// ping probe when the live match instance drops ICMP, while keeping the live match `/24` in
/// `game_cidrs` for Game-Only Split).
pub async fn detect_and_scan_gaming_with_daemon(
    socket_path: &Path,
    clusters: &[Cluster],
    game_id: &str,
    user_coords: Option<(f64, f64)>,
    verify_client: Option<&HadalClient>,
) -> Result<GamingScanReport> {
    let daemon = UnixDaemonClient::new(socket_path);
    let doh = Arc::new(ReqwestDohTransport::default_client(true)?);
    let prober = Arc::new(SystemNetworkProber);
    let keys = OsKeyPairGenerator;
    let registrar: Option<&dyn KeyRegistrar> = verify_client.map(|c| c as &dyn KeyRegistrar);
    detect_and_scan_gaming_with_deps(
        &daemon,
        doh,
        prober,
        &keys,
        registrar,
        clusters,
        game_id,
        user_coords,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn detect_and_scan_gaming_with_deps(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
    keys: &dyn KeyPairGenerator,
    registrar: Option<&dyn KeyRegistrar>,
    clusters: &[Cluster],
    game_id: &str,
    user_coords: Option<(f64, f64)>,
) -> Result<GamingScanReport> {
    let profile = find_game_profile(game_id);
    let display_name = profile
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| game_id.to_string());
    let aliases = profile
        .as_ref()
        .map(|p| p.process_aliases.clone())
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| vec![game_id.to_string()]);

    let resp = daemon
        .send(&DaemonRequest::DetectGameServer { aliases })
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("unknown variant") {
                HadalError::Custom(
                    "Installed hadald is older than this client; restart hadald after rebuilding for live server auto-detection, or expand Manual target."
                        .into(),
                )
            } else {
                e
            }
        })?;

    let detected = match resp {
        DaemonResponse::GameServerDetected(Some(found)) => found,
        DaemonResponse::GameServerDetected(None) => {
            return Err(HadalError::Custom(format!(
                "No active match server detected for {display_name}. Launch {display_name} and join a match, then hit Scan."
            )));
        }
        other => {
            return Err(HadalError::Custom(format!(
                "Unexpected DetectGameServer response: {other:?}"
            )));
        }
    };

    let via_control = daemon
        .status()
        .await
        .ok()
        .is_some_and(|s| matches!(s.state, TunnelState::Protected | TunnelState::KillswitchLocked));

    let geo = lookup_detected_ip_geo(daemon, &detected.remote_ip, via_control).await;
    let geo_coords = geo.as_ref().map(|g| (g.lat, g.lon));

    // Try probing the live match server IP directly first.
    let mut report = scan_gaming_with_deps_and_coords(
        daemon,
        doh.clone(),
        prober.clone(),
        keys,
        registrar,
        clusters,
        game_id,
        "auto",
        Some(&detected.remote_ip),
        user_coords,
        geo_coords,
    )
    .await?;

    // Many cloud match instances (AWS GameLift / GCP) block ICMP even while actively streaming UDP.
    // When direct ICMP fails, automatically re-probe the nearest co-located datacenter host so
    // WireGuard verification measures real end-to-end RTT into the same region.
    let mut fallback_region_label: Option<String> = None;
    let has_verified = report
        .candidates
        .iter()
        .any(|c| c.verified_tunnel_ms.is_some());
    if report.baseline_direct.is_none() && !has_verified {
        if let Some(ref g) = geo {
            if let Some(region) =
                find_nearest_game_region(game_id, g.lat, g.lon, g.org.as_deref())
            {
                let dist_km = haversine_km(g.lat, g.lon, region.latitude, region.longitude);
                if dist_km <= 2_500.0 {
                    if let Ok(dc_report) = scan_gaming_with_deps_and_coords(
                        daemon,
                        doh,
                        prober,
                        keys,
                        registrar,
                        clusters,
                        game_id,
                        &region.id,
                        Some(&region.ping_host),
                        user_coords,
                        Some((region.latitude, region.longitude)),
                    )
                    .await
                    {
                        fallback_region_label = Some(region.label);
                        report = dc_report;
                    }
                }
            }
        }
    }

    prepend_detected_cidr(&mut report, &detected.remote_ip);
    report.resolved_region_label = Some(format_detected_region_label(
        geo.as_ref(),
        &detected,
        fallback_region_label.as_deref(),
    ));
    report.detected_server = Some(detected);
    Ok(report)
}
