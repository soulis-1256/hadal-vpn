use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::client::{HadalClient, KeyRegistrar};
use crate::config::{endpoint_for_domain, split_host_port_u16, DEFAULT_WG_PORT};
use crate::error::{HadalError, Result};
use crate::gaming::doh::{
    discover_doh_ipv4s_with, resolve_fastest_endpoint_ip_with, ReqwestDohTransport,
};
use crate::gaming::probe::{
    discover_wan_pmtu_with_prober, probe_gaming_candidates_with_coords, SystemNetworkProber,
    CANDIDATE_CLUSTER_LIMIT,
};
use crate::gaming::selection::{
    finalize_gaming_candidates, pick_diverse_verify_targets, pick_pass2_finalists,
    select_candidate_clusters, sort_gaming_candidates,
};
use crate::gaming::traits::{DohTransport, NetworkProber};
use crate::gaming::types::{
    build_endpoint_candidate, cidrs_from_ipv4s, estimate_fiber_rtt_ms, find_game_profile,
    find_nearest_game_region, haversine_km, recommended_wg_mtu, resolve_auto_game_region,
    resolve_gaming_target, strip_host_port, DetectedGameServer, EndpointCandidate,
    GamingScanProgress, GamingScanReport, PingStats,
};
use crate::ipc::{
    DaemonClient, DaemonRequest, DaemonResponse, TunnelState, UnixDaemonClient,
    VerifiedTunnelResult, VerifyTarget,
};
use crate::servers::{Cluster, Coordinates};
use crate::wireguard::{KeyPairGenerator, OsKeyPairGenerator};

const VERIFY_PROGRESS_CHUNK: usize = 3;

pub type ScanProgressCallback = Arc<dyn Fn(GamingScanProgress) + Send + Sync>;

/// Cancellation handle and live progress callback shared across a Gaming Boost scan.
#[derive(Clone, Default)]
pub struct ScanControl {
    pub cancel: Arc<AtomicBool>,
    pub on_progress: Option<ScanProgressCallback>,
}

impl ScanControl {
    pub fn new(cancel: Arc<AtomicBool>, on_progress: Option<ScanProgressCallback>) -> Self {
        Self {
            cancel,
            on_progress,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn emit(&self, progress: GamingScanProgress) {
        if let Some(cb) = &self.on_progress {
            cb(progress);
        }
    }
}

fn cancelled_error() -> HadalError {
    HadalError::Custom("Gaming scan canceled".into())
}

async fn check_cancelled(daemon: &dyn DaemonClient, control: &ScanControl) -> Result<()> {
    if control.is_cancelled() {
        let _ = daemon.send(&DaemonRequest::CancelGamingScan).await;
        return Err(cancelled_error());
    }
    Ok(())
}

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

type ResolvedTarget = (String, String, Option<(f64, f64)>);

fn resolve_target_with_auto(
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
) -> Result<ResolvedTarget> {
    if let Some(host) = custom_host.map(str::trim).filter(|s| !s.is_empty()) {
        let (target_host, coords) = resolve_gaming_target(game_id, region_id, Some(host))?;
        return Ok((region_id.to_string(), target_host, coords));
    }
    if region_id.trim().is_empty() || region_id.eq_ignore_ascii_case("auto") {
        let region = resolve_auto_game_region(game_id, region_id, user_coords).ok_or_else(|| {
            HadalError::Custom(format!("No built-in regions available for game '{game_id}'"))
        })?;
        return Ok((
            region.id,
            region.ping_host,
            Some((region.latitude, region.longitude)),
        ));
    }
    let (target_host, coords) = resolve_gaming_target(game_id, region_id, None)?;
    Ok((region_id.to_string(), target_host, coords))
}

/// Run a Gaming Mode scan, automatically routing WAN baseline/PMTU/endpoint probes through
/// `hadald`'s `CONTROL_FWMARK` whenever the tunnel is `Protected` or `KillswitchLocked`.
pub async fn scan_gaming_with_daemon(
    socket_path: &Path,
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
    verify_client: Option<&HadalClient>,
) -> Result<GamingScanReport> {
    scan_gaming_with_daemon_control(
        socket_path,
        clusters,
        game_id,
        region_id,
        custom_host,
        user_coords,
        verify_client,
        ScanControl::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn scan_gaming_with_daemon_control(
    socket_path: &Path,
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
    verify_client: Option<&HadalClient>,
    control: ScanControl,
) -> Result<GamingScanReport> {
    let daemon = UnixDaemonClient::new(socket_path);
    let doh = Arc::new(ReqwestDohTransport::default_client(true)?);
    let prober = Arc::new(SystemNetworkProber);
    let keys = OsKeyPairGenerator;
    let registrar: Option<&dyn KeyRegistrar> = verify_client.map(|c| c as &dyn KeyRegistrar);
    scan_gaming_with_deps_control(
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
        None,
        &control,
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
    scan_gaming_with_deps_control(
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
        override_target_coords,
        &ScanControl::default(),
    )
    .await
}

/// Stage 1 only: resolve target baseline, WAN PMTU, and candidate Surfshark WAN endpoint RTTs
/// without running Stage 2 WireGuard tunnel verification yet.
#[allow(clippy::too_many_arguments)]
async fn run_stage1_probe(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
    override_target_coords: Option<(f64, f64)>,
    control: &ScanControl,
) -> Result<(GamingScanReport, Option<TunnelState>)> {
    check_cancelled(daemon, control).await?;

    let status = daemon.status().await.ok();
    let daemon_state = status.as_ref().map(|s| s.state);
    let needs_control_wan = matches!(
        daemon_state,
        Some(TunnelState::Protected | TunnelState::KillswitchLocked)
    );

    let (effective_region_id, target_host, resolved_coords) =
        resolve_target_with_auto(game_id, region_id, custom_host, user_coords)?;
    let target_coords = override_target_coords.or(resolved_coords);
    let selected =
        select_candidate_clusters(clusters, user_coords, target_coords, CANDIDATE_CLUSTER_LIMIT);

    control.emit(GamingScanProgress::ProbingRelays {
        cluster_count: selected.len(),
    });

    if !needs_control_wan {
        let report = probe_gaming_candidates_with_coords(
            clusters,
            game_id,
            &effective_region_id,
            Some(&target_host),
            user_coords,
            target_coords,
            doh,
            prober,
        )
        .await?;
        check_cancelled(daemon, control).await?;
        return Ok((report, daemon_state));
    }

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

    let is_protected = daemon_state == Some(TunnelState::Protected);
    let active_label = status
        .as_ref()
        .filter(|s| s.state == TunnelState::Protected)
        .and_then(|s| s.location.clone().or_else(|| s.country.clone()));

    let resp = daemon
        .send(&DaemonRequest::ProbeWanGaming {
            target_host: target_host.clone(),
            domains,
        })
        .await?;

    check_cancelled(daemon, control).await?;

    let probe = match resp {
        DaemonResponse::WanGamingProbed(p) => p,
        other => {
            return Err(HadalError::Custom(format!(
                "Unexpected ProbeWanGaming response: {other:?}"
            )));
        }
    };

    let active_tunnel_ping = measure_active_tunnel_ping(
        is_protected,
        probe.resolved_target_ip.as_deref(),
        &target_host,
        prober,
    )
    .await;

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

    let report = GamingScanReport {
        game_id: game_id.to_string(),
        region_id: effective_region_id,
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

    Ok((report, daemon_state))
}

async fn measure_active_tunnel_ping(
    is_protected: bool,
    resolved_target_ip: Option<&str>,
    target_host: &str,
    prober: Arc<dyn NetworkProber>,
) -> Option<PingStats> {
    if !is_protected {
        return None;
    }
    let pinned_target = resolved_target_ip.map(str::to_string);
    let display_target = target_host.to_string();
    tokio::task::spawn_blocking(move || {
        pinned_target
            .as_deref()
            .and_then(|ip| {
                let mut st = prober.measure_icmp(ip, 4, None, None)?;
                st.target = display_target.clone();
                Some(st)
            })
            .or_else(|| prober.measure_icmp(&display_target, 4, None, None))
    })
    .await
    .ok()
    .flatten()
}

/// Retarget an existing Stage-1 report onto a co-located datacenter ping host while reusing all
/// already-discovered Surfshark WAN endpoint candidates (avoiding redundant DoH + WAN probing).
#[allow(clippy::too_many_arguments)]
async fn retarget_report_to_datacenter(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
    clusters: &[Cluster],
    daemon_state: Option<TunnelState>,
    report: &mut GamingScanReport,
    new_region_id: &str,
    new_target_host: &str,
    new_coords: (f64, f64),
    control: &ScanControl,
) -> Result<()> {
    check_cancelled(daemon, control).await?;

    let needs_control_wan = matches!(
        daemon_state,
        Some(TunnelState::Protected | TunnelState::KillswitchLocked)
    );
    let is_protected = daemon_state == Some(TunnelState::Protected);

    let (resolved_ip, baseline_direct, game_cidrs) = if needs_control_wan {
        let resp = daemon
            .send(&DaemonRequest::ProbeWanGaming {
                target_host: new_target_host.to_string(),
                domains: Vec::new(),
            })
            .await?;
        let probe = match resp {
            DaemonResponse::WanGamingProbed(p) => p,
            other => {
                return Err(HadalError::Custom(format!(
                    "Unexpected ProbeWanGaming response: {other:?}"
                )));
            }
        };
        (
            probe.resolved_target_ip,
            probe.baseline_direct,
            probe.game_cidrs,
        )
    } else {
        let host_clean = strip_host_port(new_target_host);
        let doh_ips: Vec<Ipv4Addr> = discover_doh_ipv4s_with(doh, &host_clean, 443)
            .await
            .into_iter()
            .map(|s| *s.ip())
            .collect();
        let display_target = new_target_host.to_string();
        let baseline_prober = prober.clone();
        tokio::task::spawn_blocking(move || {
            let mut ips = doh_ips;
            for ip in baseline_prober.resolve_ipv4s(&host_clean) {
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
            ips.sort();
            let pinned = if ips.len() > 1 {
                crate::gaming::probe::pick_fastest_ipv4_with_prober(
                    &ips,
                    None,
                    baseline_prober.as_ref(),
                )
            } else {
                ips.first().copied()
            };
            let baseline = pinned
                .and_then(|ip| {
                    let mut st = baseline_prober.measure_icmp(&ip.to_string(), 5, None, None)?;
                    st.target = display_target.clone();
                    Some(st)
                })
                .or_else(|| baseline_prober.measure_icmp(&display_target, 5, None, None));
            let cidrs = cidrs_from_ipv4s(&ips);
            (pinned.map(|ip| ip.to_string()), baseline, cidrs)
        })
        .await
        .map_err(|e| HadalError::Custom(format!("Fallback baseline task failed: {e}")))?
    };

    check_cancelled(daemon, control).await?;

    let active_tunnel_ping = measure_active_tunnel_ping(
        is_protected,
        resolved_ip.as_deref(),
        new_target_host,
        prober,
    )
    .await;

    let coords_by_cluster: HashMap<&str, (f64, f64)> = clusters
        .iter()
        .filter_map(|c| {
            let Coordinates {
                latitude: Some(lat),
                longitude: Some(lon),
            } = c.coordinates.as_ref()?
            else {
                return None;
            };
            Some((c.id.as_str(), (*lat, *lon)))
        })
        .collect();

    report.region_id = new_region_id.to_string();
    report.target_host = new_target_host.to_string();
    report.resolved_target_ip = resolved_ip;
    report.baseline_direct = baseline_direct;
    report.active_tunnel_ping = active_tunnel_ping;
    report.game_cidrs = game_cidrs;
    for cand in &mut report.candidates {
        cand.verified_tunnel_ms = None;
        cand.verified_mdev_ms = None;
        cand.verified_loss_pct = None;
        let second_hop = coords_by_cluster
            .get(cand.cluster_id.as_str())
            .map(|&(lat, lon)| estimate_fiber_rtt_ms(lat, lon, new_coords.0, new_coords.1))
            .unwrap_or(6.0);
        cand.estimated_total_ms = cand.direct_rtt_ms + second_hop;
    }
    sort_gaming_candidates(&mut report.candidates);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn scan_gaming_with_deps_control(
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
    control: &ScanControl,
) -> Result<GamingScanReport> {
    let (mut report, daemon_state) = run_stage1_probe(
        daemon,
        doh.clone(),
        prober,
        clusters,
        game_id,
        region_id,
        custom_host,
        user_coords,
        override_target_coords,
        control,
    )
    .await?;

    let can_verify = matches!(
        daemon_state,
        Some(TunnelState::Disconnected | TunnelState::Protected)
    );
    if can_verify {
        if let Some(reg) = registrar {
            verify_top_candidates_with_control(
                daemon,
                doh,
                keys,
                reg,
                clusters,
                &mut report,
                control,
            )
            .await?;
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

fn current_best_verified(report: &GamingScanReport) -> (Option<String>, Option<f64>) {
    report
        .candidates
        .iter()
        .find(|c| c.verified_tunnel_ms.is_some())
        .map(|c| (Some(c.location.clone()), c.verified_tunnel_ms))
        .unwrap_or((None, None))
}

async fn resolve_verify_target_ip(
    doh: Arc<dyn DohTransport>,
    report: &mut GamingScanReport,
) -> Option<String> {
    if let Some(pinned) = report.resolved_target_ip.clone() {
        return Some(pinned);
    }
    let host = strip_host_port(&report.target_host);
    let mut resolved: Vec<Ipv4Addr> = discover_doh_ipv4s_with(doh, &host, 443)
        .await
        .into_iter()
        .map(|s| *s.ip())
        .collect();
    resolved.sort();
    resolved.dedup();
    let first = resolved.first().map(ToString::to_string)?;
    report.resolved_target_ip = Some(first.clone());
    Some(first)
}

/// Measure real end-to-end RTT through an isolated `hadal-probe` WireGuard tunnel.
pub async fn verify_top_candidates_with(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    keys: &dyn KeyPairGenerator,
    registrar: &dyn KeyRegistrar,
    clusters: &[Cluster],
    report: &mut GamingScanReport,
) {
    let _ = verify_top_candidates_with_control(
        daemon,
        doh,
        keys,
        registrar,
        clusters,
        report,
        &ScanControl::default(),
    )
    .await;
}

pub async fn verify_top_candidates_with_control(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    keys: &dyn KeyPairGenerator,
    registrar: &dyn KeyRegistrar,
    clusters: &[Cluster],
    report: &mut GamingScanReport,
    control: &ScanControl,
) -> Result<()> {
    check_cancelled(daemon, control).await?;

    if report.candidates.is_empty() || !registrar.has_session().await {
        return Ok(());
    }

    let diverse = pick_diverse_verify_targets(&report.candidates, 12);
    let targets = build_verify_targets(&diverse, clusters);
    if targets.is_empty() {
        return Ok(());
    }

    let Some(target_ip) = resolve_verify_target_ip(doh, report).await else {
        return Ok(());
    };

    let Ok(wg_key) = registrar.ensure_wireguard_key(keys).await else {
        return Ok(());
    };

    let total = targets.len();
    let mut completed = 0usize;
    let mut any_pass_ok = false;

    control.emit(GamingScanProgress::VerifyingRelays {
        completed: 0,
        total,
        best_location: None,
        best_ms: None,
    });

    // When a live progress listener or cancellation handle is active, split Pass 1 into small
    // chunks so the UI receives real-time relay counts and cancel interrupts promptly.
    let chunk_size = if control.on_progress.is_some() {
        VERIFY_PROGRESS_CHUNK
    } else {
        total.max(1)
    };

    for chunk in targets.chunks(chunk_size) {
        check_cancelled(daemon, control).await?;
        let ok = run_verify_pass(
            daemon,
            &target_ip,
            &wg_key.private_key,
            &wg_key.address,
            chunk.to_vec(),
            4,
            report,
        )
        .await;
        check_cancelled(daemon, control).await?;
        if !ok {
            break;
        }
        any_pass_ok = true;
        completed += chunk.len();
        let (best_location, best_ms) = current_best_verified(report);
        control.emit(GamingScanProgress::VerifyingRelays {
            completed,
            total,
            best_location,
            best_ms,
        });
    }

    if !any_pass_ok {
        return Ok(());
    }

    // Pass 2: Confirm top 3 reachable winners with deeper steady-state sampling, plus up to 1
    // fast unverified sibling IP from each of the top 2 winning /16 subnets to beat per-IP ECMP.
    let finalist_cands = pick_pass2_finalists(&report.candidates, 3, 2);
    let finalist_targets = build_verify_targets(&finalist_cands, clusters);
    if !finalist_targets.is_empty() {
        check_cancelled(daemon, control).await?;
        control.emit(GamingScanProgress::ConfirmingFinalists {
            count: finalist_targets.len(),
        });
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
        check_cancelled(daemon, control).await?;
    }
    Ok(())
}

/// Probe a single candidate tunnel quickly against `report.target_host` to confirm whether an
/// ICMP-silent live match IP is also unreachable via WireGuard (avoiding a 25–30s sweep over
/// 12 dead tunnels before switching to a co-located datacenter probe).
async fn probe_single_tunnel_reachability(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    keys: &dyn KeyPairGenerator,
    registrar: &dyn KeyRegistrar,
    clusters: &[Cluster],
    report: &mut GamingScanReport,
    control: &ScanControl,
) -> Result<bool> {
    check_cancelled(daemon, control).await?;
    if report.candidates.is_empty() || !registrar.has_session().await {
        return Ok(false);
    }
    let first_diverse = pick_diverse_verify_targets(&report.candidates, 1);
    let targets = build_verify_targets(&first_diverse, clusters);
    if targets.is_empty() {
        return Ok(false);
    }
    let Some(target_ip) = resolve_verify_target_ip(doh, report).await else {
        return Ok(false);
    };
    let Ok(wg_key) = registrar.ensure_wireguard_key(keys).await else {
        return Ok(false);
    };
    let ok = run_verify_pass(
        daemon,
        &target_ip,
        &wg_key.private_key,
        &wg_key.address,
        targets,
        2,
        report,
    )
    .await;
    check_cancelled(daemon, control).await?;
    Ok(ok && report.candidates.iter().any(|c| c.verified_tunnel_ms.is_some()))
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

/// Resolve geographic `(latitude, longitude)` for an unsecured public IPv4 via `ipwho.is`,
/// used as a fallback when a player lives in a suburb/city of a large country (US/CA/AU)
/// that does not match an exact Surfshark PoP city name.
pub async fn lookup_ip_geo_coords(
    daemon: &dyn DaemonClient,
    ip: &str,
    via_daemon_control: bool,
) -> Option<(f64, f64)> {
    let clean = ip.trim();
    if clean.is_empty() {
        return None;
    }
    lookup_detected_ip_geo(daemon, clean, via_daemon_control)
        .await
        .map(|g| (g.lat, g.lon))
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
    if let Ok(ip) = remote_ip.parse::<Ipv4Addr>() {
        for cidr in cidrs_from_ipv4s(&[ip]).into_iter().rev() {
            if let Some(pos) = report.game_cidrs.iter().position(|c| c == &cidr) {
                report.game_cidrs.remove(pos);
            }
            report.game_cidrs.insert(0, cidr);
        }
    }
}

/// Detect the currently active game match server via `hadald` and run the full WireGuard
/// gaming route tournament against it.
pub async fn detect_and_scan_gaming_with_daemon(
    socket_path: &Path,
    clusters: &[Cluster],
    game_id: &str,
    user_coords: Option<(f64, f64)>,
    verify_client: Option<&HadalClient>,
) -> Result<GamingScanReport> {
    detect_and_scan_gaming_with_daemon_control(
        socket_path,
        clusters,
        game_id,
        user_coords,
        verify_client,
        ScanControl::default(),
    )
    .await
}

pub async fn detect_and_scan_gaming_with_daemon_control(
    socket_path: &Path,
    clusters: &[Cluster],
    game_id: &str,
    user_coords: Option<(f64, f64)>,
    verify_client: Option<&HadalClient>,
    control: ScanControl,
) -> Result<GamingScanReport> {
    let daemon = UnixDaemonClient::new(socket_path);
    let doh = Arc::new(ReqwestDohTransport::default_client(true)?);
    let prober = Arc::new(SystemNetworkProber);
    let keys = OsKeyPairGenerator;
    let registrar: Option<&dyn KeyRegistrar> = verify_client.map(|c| c as &dyn KeyRegistrar);
    detect_and_scan_gaming_with_deps_control(
        &daemon,
        doh,
        prober,
        &keys,
        registrar,
        clusters,
        game_id,
        user_coords,
        &control,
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
    detect_and_scan_gaming_with_deps_control(
        daemon,
        doh,
        prober,
        keys,
        registrar,
        clusters,
        game_id,
        user_coords,
        &ScanControl::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn detect_and_scan_gaming_with_deps_control(
    daemon: &dyn DaemonClient,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
    keys: &dyn KeyPairGenerator,
    registrar: Option<&dyn KeyRegistrar>,
    clusters: &[Cluster],
    game_id: &str,
    user_coords: Option<(f64, f64)>,
    control: &ScanControl,
) -> Result<GamingScanReport> {
    check_cancelled(daemon, control).await?;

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

    control.emit(GamingScanProgress::DetectingServer {
        game_name: display_name.clone(),
    });

    let resp = daemon
        .send(&DaemonRequest::DetectGameServer { aliases })
        .await?;

    check_cancelled(daemon, control).await?;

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
    check_cancelled(daemon, control).await?;

    let geo_coords = geo.as_ref().map(|g| (g.lat, g.lon));
    let detected_label = format_detected_region_label(geo.as_ref(), &detected, None);
    control.emit(GamingScanProgress::DetectedServer {
        label: detected_label,
        remote_ip: detected.remote_ip.clone(),
        remote_port: detected.remote_port,
        protocol: detected.protocol.clone(),
    });

    // Stage 1: Probe WAN baseline & corridor Surfshark endpoints ONCE.
    let (mut report, daemon_state) = run_stage1_probe(
        daemon,
        doh.clone(),
        prober.clone(),
        clusters,
        game_id,
        "auto",
        Some(&detected.remote_ip),
        user_coords,
        geo_coords,
        control,
    )
    .await?;

    let can_verify = matches!(
        daemon_state,
        Some(TunnelState::Disconnected | TunnelState::Protected)
    );

    // Fast fail on ICMP-blocking cloud match VMs (GCP / AWS GameLift):
    // When direct ICMP fails, test at most 1 tunnel (~1.5s) instead of burning ~30s across 12
    // dead tunnels, then switch to the co-located datacenter probe reusing all Stage-1 candidates.
    let mut fallback_region_label: Option<String> = None;
    let fallback_region = geo.as_ref().and_then(|g| {
        let reg = find_nearest_game_region(game_id, g.lat, g.lon, g.org.as_deref())?;
        let dist_km = haversine_km(g.lat, g.lon, reg.latitude, reg.longitude);
        (dist_km <= 2_500.0).then_some(reg)
    });

    let mut switched_to_fallback = false;
    if report.baseline_direct.is_none() {
        let live_tunnel_ok = if can_verify {
            if let Some(reg) = registrar {
                probe_single_tunnel_reachability(
                    daemon,
                    doh.clone(),
                    keys,
                    reg,
                    clusters,
                    &mut report,
                    control,
                )
                .await?
            } else {
                false
            }
        } else {
            false
        };

        if !live_tunnel_ok {
            if let Some(region) = fallback_region {
                control.emit(GamingScanProgress::SwitchingToDatacenterProbe {
                    region_label: region.label.clone(),
                });
                if retarget_report_to_datacenter(
                    daemon,
                    doh.clone(),
                    prober.clone(),
                    clusters,
                    daemon_state,
                    &mut report,
                    &region.id,
                    &region.ping_host,
                    (region.latitude, region.longitude),
                    control,
                )
                .await
                .is_ok()
                {
                    fallback_region_label = Some(region.label);
                    switched_to_fallback = true;
                }
            }
        }
    }

    if can_verify {
        if let Some(reg) = registrar {
            let should_verify = switched_to_fallback
                || report.baseline_direct.is_some()
                || report.candidates.iter().any(|c| c.verified_tunnel_ms.is_some());
            if should_verify {
                verify_top_candidates_with_control(
                    daemon,
                    doh,
                    keys,
                    reg,
                    clusters,
                    &mut report,
                    control,
                )
                .await?;
            }
        }
    }

    finalize_gaming_candidates(&mut report.candidates, 3, 15);
    prepend_detected_cidr(&mut report, &detected.remote_ip);
    report.resolved_region_label = Some(format_detected_region_label(
        geo.as_ref(),
        &detected,
        fallback_region_label.as_deref(),
    ));
    report.detected_server = Some(detected);
    Ok(report)
}
