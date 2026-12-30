use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::config::DEFAULT_WG_PORT;
use crate::error::{Result, HadalError};
use crate::gaming::doh::{
    discover_doh_ipv4s_with, discover_doh_pool_ipv4s_with, ReqwestDohTransport,
    MAX_PROBED_IPS_PER_CLUSTER,
};
use crate::gaming::selection::{select_candidate_clusters, sort_gaming_candidates};
use crate::gaming::traits::{DohTransport, NetworkProber};
use crate::gaming::types::{
    build_endpoint_candidate, cidrs_from_ipv4s, recommended_wg_mtu, resolve_gaming_target,
    strip_host_port, EndpointCandidate, GamingScanReport, PingStats,
};
use crate::servers::Cluster;

const MAX_PROBE_WORKERS: usize = 16;
/// Number of geographic corridor Surfshark cities probed in Stage 1 so secondary regional hubs
/// (e.g. Sofia/Bucharest, or secondary NA/APAC corridor cities) are not squeezed out.
pub const CANDIDATE_CLUSTER_LIMIT: usize = 20;

/// Production [`NetworkProber`] executing `ping` and system DNS lookups.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemNetworkProber;

impl NetworkProber for SystemNetworkProber {
    fn measure_icmp(
        &self,
        target: &str,
        count: u32,
        fwmark: Option<u32>,
        iface: Option<&str>,
    ) -> Option<PingStats> {
        let mut cmd = Command::new("ping");
        let count_str = count.to_string();
        cmd.args(["-4", "-n", "-c", &count_str, "-i", "0.2", "-W", "1"]);
        if let Some(mark) = fwmark {
            cmd.args(["-m", &mark.to_string()]);
        }
        if let Some(dev) = iface {
            cmd.args(["-I", dev]);
        }
        let out = cmd.arg(target).output().ok()?;
        parse_ping_output(target, &String::from_utf8_lossy(&out.stdout))
    }

    fn df_ping_ok(&self, target: &str, payload: u16, fwmark: Option<u32>) -> bool {
        let mut cmd = Command::new("ping");
        let payload_str = payload.to_string();
        cmd.args(["-4", "-n", "-M", "do", "-c", "1", "-W", "1"]);
        if let Some(mark) = fwmark {
            cmd.args(["-m", &mark.to_string()]);
        }
        cmd.args(["-s", &payload_str, target])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn resolve_ipv4s(&self, host: &str) -> Vec<Ipv4Addr> {
        let mut ips = Vec::new();
        if let Ok(addrs) = format!("{host}:443").to_socket_addrs() {
            for addr in addrs {
                if let SocketAddr::V4(v4) = addr {
                    if !ips.contains(v4.ip()) {
                        ips.push(*v4.ip());
                    }
                }
            }
        }
        ips
    }
}

/// Process `items` concurrently using a bounded pool of OS threads so probing never spawns
/// hundreds of simultaneous threads on large cluster pools.
fn map_bounded_threads<T, R, F>(items: Vec<T>, max_workers: usize, f: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> Option<R> + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let worker_count = max_workers.max(1).min(items.len());
    let queue = Mutex::new(items.into_iter());
    let results = Mutex::new(Vec::new());

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| loop {
                let next = {
                    let mut guard = queue.lock().expect("probe queue lock");
                    guard.next()
                };
                let Some(item) = next else {
                    break;
                };
                if let Some(out) = f(item) {
                    results.lock().expect("probe results lock").push(out);
                }
            });
        }
    });

    results.into_inner().expect("probe results unwrap")
}

pub fn measure_icmp_stats(target: &str, count: u32) -> Option<PingStats> {
    SystemNetworkProber.measure_icmp(target, count, None, None)
}

pub fn measure_icmp_stats_with_mark(
    target: &str,
    count: u32,
    fwmark: Option<u32>,
) -> Option<PingStats> {
    SystemNetworkProber.measure_icmp(target, count, fwmark, None)
}

pub fn measure_icmp_stats_on_iface(iface: &str, target: &str, count: u32) -> Option<PingStats> {
    SystemNetworkProber.measure_icmp(target, count, None, Some(iface))
}

pub fn measure_icmp_stats_on_iface_with_mark(
    iface: &str,
    target: &str,
    count: u32,
    fwmark: Option<u32>,
) -> Option<PingStats> {
    SystemNetworkProber.measure_icmp(target, count, fwmark, Some(iface))
}

pub fn parse_ping_output(target: &str, stdout: &str) -> Option<PingStats> {
    let mut loss_pct = 0.0;
    for line in stdout.lines() {
        if line.contains("packet loss") {
            if let Some(pct_part) = line.split('%').next() {
                if let Some(num) = pct_part.split_whitespace().last() {
                    if let Ok(v) = num.parse::<f64>() {
                        loss_pct = v;
                    }
                }
            }
        }
        if let Some((_, stats_part)) = line.split_once(" = ") {
            let nums: Vec<&str> = stats_part.split_whitespace().next()?.split('/').collect();
            if nums.len() >= 4 {
                let min_ms = nums[0].parse().ok()?;
                let avg_ms = nums[1].parse().ok()?;
                let max_ms = nums[2].parse().ok()?;
                let mdev_ms = nums[3].parse().ok()?;
                return Some(PingStats {
                    target: target.to_string(),
                    min_ms,
                    avg_ms,
                    max_ms,
                    mdev_ms,
                    loss_pct,
                });
            }
        }
    }
    None
}

pub fn pick_fastest_ipv4_with_mark(ips: &[Ipv4Addr], fwmark: Option<u32>) -> Ipv4Addr {
    pick_fastest_ipv4_with_prober(ips, fwmark, &SystemNetworkProber)
        .unwrap_or(Ipv4Addr::UNSPECIFIED)
}

pub fn pick_fastest_ipv4_with_prober(
    ips: &[Ipv4Addr],
    fwmark: Option<u32>,
    prober: &dyn NetworkProber,
) -> Option<Ipv4Addr> {
    if ips.is_empty() {
        return None;
    }
    let measured = map_bounded_threads(ips.to_vec(), MAX_PROBE_WORKERS, |ip| {
        let stats = prober.measure_icmp(&ip.to_string(), 2, fwmark, None);
        Some((ip, stats.map(|s| s.min_ms)))
    });

    let mut best = ips[0];
    let mut best_ms = f64::INFINITY;
    for (ip, min_ms) in measured {
        if let Some(ms) = min_ms {
            if ms < best_ms || (ms == best_ms && ip < best) {
                best_ms = ms;
                best = ip;
            }
        }
    }
    Some(best)
}

/// Probe WAN Path MTU via DF (`-M do`) ICMP binary search and derive an optimal WireGuard MTU.
pub fn discover_wan_pmtu(probe_host: &str) -> u16 {
    discover_wan_pmtu_with_prober(probe_host, None, &SystemNetworkProber)
}

pub fn discover_wan_pmtu_with_mark(probe_host: &str, fwmark: Option<u32>) -> u16 {
    discover_wan_pmtu_with_prober(probe_host, fwmark, &SystemNetworkProber)
}

pub fn discover_wan_pmtu_with_prober(
    probe_host: &str,
    fwmark: Option<u32>,
    prober: &dyn NetworkProber,
) -> u16 {
    // ICMP payload max = PMTU - 28 (20 IPv4 + 8 ICMP)
    let mut lo: u16 = 1252; // 1280 MTU
    let mut hi: u16 = 1472; // 1500 MTU
    let mut best_payload: u16 = 1464; // fallback 1492 PPPoE

    if prober.df_ping_ok(probe_host, 1472, fwmark) {
        return 1500;
    }
    if prober.df_ping_ok(probe_host, 1464, fwmark) {
        return 1492;
    }

    while lo <= hi {
        let mid = (lo + hi) / 2;
        if prober.df_ping_ok(probe_host, mid, fwmark) {
            best_payload = mid;
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    best_payload + 28
}

/// Send a single IPv4 Don't-Fragment ICMP echo bound to a specific network interface (e.g. `hadal-wg`).
pub fn df_ping_on_iface(iface: &str, target: &str, payload: u16, fwmark: Option<u32>) -> bool {
    let mut cmd = Command::new("ping");
    let payload_str = payload.to_string();
    cmd.args(["-4", "-n", "-M", "do", "-c", "1", "-W", "1", "-I", iface]);
    if let Some(mark) = fwmark {
        cmd.args(["-m", &mark.to_string()]);
    }
    cmd.args(["-s", &payload_str, target])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Discover the true end-to-end Path MTU *inside* an active WireGuard tunnel (`<= max_mtu`).
///
/// Catches hidden provider-internal bottlenecks (e.g. an exit-node backbone hop at MTU 1370 when
/// WAN PMTU derived 1412) that otherwise silently blackhole oversized post-quantum TLS ClientHellos
/// (such as `systemd-resolved` DNS-over-TLS on TCP:853) when server-side NAT breaks ICMP Frag-Needed.
pub fn discover_tunnel_pmtu_on_iface(iface: &str, target: &str, max_mtu: u16) -> Option<u16> {
    discover_tunnel_pmtu_with(max_mtu, |payload| {
        df_ping_on_iface(iface, target, payload, None)
    })
}

/// Deterministic inner-tunnel PMTU search over a caller-supplied DF probe closure.
///
/// - Healthy paths return `Some(max_mtu)` in a single probe.
/// - Unreachable/ICMP-blocked targets return `None` without falsely shrinking MTU.
/// - Cold WireGuard handshakes or single-packet loss are filtered by re-verifying `max_mtu`
///   once small-packet reachability (`1280` MTU) confirms the tunnel is alive.
pub fn discover_tunnel_pmtu_with<F>(max_mtu: u16, mut df_probe: F) -> Option<u16>
where
    F: FnMut(u16) -> bool,
{
    const MIN_TUNNEL_MTU: u16 = 1280;
    const IPV4_ICMP_HDR: u16 = 28;
    const MIN_PAYLOAD: u16 = MIN_TUNNEL_MTU - IPV4_ICMP_HDR; // 1252
    const SEARCH_GRANULARITY: u16 = 7;

    if max_mtu <= MIN_TUNNEL_MTU {
        return df_probe(MIN_PAYLOAD).then_some(MIN_TUNNEL_MTU);
    }

    let max_payload = max_mtu - IPV4_ICMP_HDR;

    // Fast path: full configured MTU works on the first probe.
    if df_probe(max_payload) {
        return Some(max_mtu);
    }

    // Distinguish an MTU bottleneck from an unreachable or ICMP-blocking target.
    if !df_probe(MIN_PAYLOAD) {
        return None;
    }

    // Tunnel is confirmed alive now; re-test max_payload once to rule out a cold-handshake drop.
    if df_probe(max_payload) {
        return Some(max_mtu);
    }

    let mut lo = MIN_PAYLOAD + 1;
    let mut hi = max_payload - 1;
    let mut best = MIN_PAYLOAD;

    while lo <= hi && hi.saturating_sub(lo) >= SEARCH_GRANULARITY {
        let mid = lo + (hi - lo) / 2;
        if df_probe(mid) {
            best = mid;
            lo = mid + 1;
        } else {
            hi = mid.saturating_sub(1);
        }
    }

    Some(best + IPV4_ICMP_HDR)
}

pub fn resolve_game_cidrs(host: &str) -> Vec<String> {
    resolve_game_cidrs_with_prober(host, &SystemNetworkProber)
}

pub fn resolve_game_cidrs_with_prober(host: &str, prober: &dyn NetworkProber) -> Vec<String> {
    cidrs_from_ipv4s(&prober.resolve_ipv4s(host))
}

/// Run Stage 1 WAN probing across candidate Surfshark clusters without pre-truncating diverse `/16`
/// candidates, allowing Stage 2 live tunnel verification to evaluate all discovered subnets first.
pub async fn probe_gaming_candidates(
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
) -> Result<GamingScanReport> {
    let doh = Arc::new(ReqwestDohTransport::default_client(true)?);
    let prober = Arc::new(SystemNetworkProber);
    probe_gaming_candidates_with(
        clusters,
        game_id,
        region_id,
        custom_host,
        user_coords,
        doh,
        prober,
    )
    .await
}

pub async fn probe_gaming_candidates_with(
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
) -> Result<GamingScanReport> {
    probe_gaming_candidates_with_coords(
        clusters,
        game_id,
        region_id,
        custom_host,
        user_coords,
        None,
        doh,
        prober,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn probe_gaming_candidates_with_coords(
    clusters: &[Cluster],
    game_id: &str,
    region_id: &str,
    custom_host: Option<&str>,
    user_coords: Option<(f64, f64)>,
    override_target_coords: Option<(f64, f64)>,
    doh: Arc<dyn DohTransport>,
    prober: Arc<dyn NetworkProber>,
) -> Result<GamingScanReport> {
    let (target_host, resolved_coords) = resolve_gaming_target(game_id, region_id, custom_host)?;
    let target_coords = override_target_coords.or(resolved_coords);
    let selected = select_candidate_clusters(clusters, user_coords, target_coords, CANDIDATE_CLUSTER_LIMIT);

    // Resolve target IPv4 pool once so baseline_direct, game_cidrs, and Stage-2 tunnel
    // verification all measure the exact same pinned target IPv4 address.
    let target_host_clean = strip_host_port(&target_host);
    let target_doh_task = {
        let doh_clone = doh.clone();
        let host_clone = target_host_clean.clone();
        tokio::spawn(async move { discover_doh_ipv4s_with(doh_clone, &host_clone, 443).await })
    };

    let mut doh_tasks = Vec::new();
    for cluster in &selected {
        let domain = cluster.connection_name.clone().unwrap_or_default();
        let cluster_clone = cluster.clone();
        let doh_clone = doh.clone();
        doh_tasks.push(tokio::spawn(async move {
            let host = strip_host_port(&domain);
            let ips = discover_doh_pool_ipv4s_with(doh_clone, &host, DEFAULT_WG_PORT).await;
            (cluster_clone, ips)
        }));
    }

    let doh_target_ips: Vec<Ipv4Addr> = target_doh_task
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|s| *s.ip())
        .collect();

    let target_display = target_host.clone();
    let target_clean_clone = target_host_clean.clone();
    let baseline_prober = prober.clone();
    let baseline_task = tokio::task::spawn_blocking(move || {
        let mut target_ips = doh_target_ips;
        for ip in baseline_prober.resolve_ipv4s(&target_clean_clone) {
            if !target_ips.contains(&ip) {
                target_ips.push(ip);
            }
        }
        target_ips.sort();

        let pinned_ip = if target_ips.len() > 1 {
            pick_fastest_ipv4_with_prober(&target_ips, None, baseline_prober.as_ref())
        } else {
            target_ips.first().copied()
        };

        let baseline = pinned_ip
            .and_then(|ip| {
                let mut stats = baseline_prober.measure_icmp(&ip.to_string(), 5, None, None)?;
                stats.target = target_display.clone();
                Some(stats)
            })
            .or_else(|| baseline_prober.measure_icmp(&target_display, 5, None, None));

        let pmtu = discover_wan_pmtu_with_prober("1.1.1.1", None, baseline_prober.as_ref());
        let cidrs = cidrs_from_ipv4s(&target_ips);
        (pinned_ip.map(|ip| ip.to_string()), baseline, pmtu, cidrs)
    });

    let mut probe_items: Vec<(Cluster, Ipv4Addr)> = Vec::new();
    for task in doh_tasks {
        if let Ok((cluster, ips)) = task.await {
            for sock in ips.into_iter().take(MAX_PROBED_IPS_PER_CLUSTER) {
                probe_items.push((cluster.clone(), *sock.ip()));
            }
        }
    }

    let (resolved_target_ip, baseline_direct, wan_pmtu, game_cidrs) = baseline_task
        .await
        .map_err(|e| HadalError::Custom(format!("Baseline task failed: {e}")))?;
    let recommended_mtu = recommended_wg_mtu(wan_pmtu);

    let endpoint_prober = prober;
    let probed: Vec<EndpointCandidate> = tokio::task::spawn_blocking(move || {
        let mut list = map_bounded_threads(probe_items, MAX_PROBE_WORKERS, |(cluster, ip)| {
            let ip_str = ip.to_string();
            let stats = endpoint_prober.measure_icmp(&ip_str, 3, None, None)?;
            Some(build_endpoint_candidate(
                &cluster,
                &ip_str,
                stats.min_ms,
                target_coords,
            ))
        });
        sort_gaming_candidates(&mut list);
        list
    })
    .await
    .map_err(|e| HadalError::Custom(format!("Probe task failed: {e}")))?;

    Ok(GamingScanReport {
        game_id: game_id.to_string(),
        region_id: region_id.to_string(),
        target_host,
        resolved_target_ip,
        baseline_direct,
        active_tunnel_ping: None,
        active_tunnel_label: None,
        wan_pmtu,
        recommended_mtu,
        candidates: probed,
        game_cidrs,
        detected_server: None,
        resolved_region_label: None,
    })
}
