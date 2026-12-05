use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use crate::gaming::types::{
    haversine_km, is_special_cluster, is_virtual_cluster, EndpointCandidate,
};
use crate::servers::{Cluster, Coordinates, UserLocation};

/// Maximum geographic diameter (km) of a country's physical clusters for which a country centroid
/// is a safe fallback when the user's exact city is not a Surfshark PoP. Prevents collapsing
/// suburbs in multi-timezone countries (US/CA/AU/BR) to a misleading national center.
const MAX_COUNTRY_CENTROID_SPREAD_KM: f64 = 1_500.0;

/// Infer approximate user `(latitude, longitude)` from an unsecured [`UserLocation`] using the
/// physical Surfshark cluster catalog (zero third-party GeoIP dependencies).
///
/// Returns `None` when `loc.secured` is true (active VPN exit node != player's real location) or
/// when a country spans > 1,500 km without a city/region match.
pub fn infer_user_coords(loc: &UserLocation, clusters: &[Cluster]) -> Option<(f64, f64)> {
    if loc.secured {
        return None;
    }

    let cc = loc
        .country_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let country = loc
        .country
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if cc.is_none() && country.is_none() {
        return None;
    }

    let matching: Vec<(&Cluster, f64, f64)> = clusters
        .iter()
        .filter(|c| !is_special_cluster(c) && !is_virtual_cluster(c))
        .filter_map(|c| {
            let Coordinates {
                latitude: Some(lat),
                longitude: Some(lon),
            } = c.coordinates.as_ref()?
            else {
                return None;
            };
            let c_cc = c
                .country_code
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let c_country = c
                .country
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let country_matches = match (cc, c_cc) {
                (Some(want), Some(have)) => want.eq_ignore_ascii_case(have),
                _ => match (country, c_country) {
                    (Some(want), Some(have)) => want.eq_ignore_ascii_case(have),
                    _ => false,
                },
            };
            country_matches.then_some((c, *lat, *lon))
        })
        .collect();

    if matching.is_empty() {
        return None;
    }

    // 1. Exact city match against a physical cluster in the user's country
    if let Some(city) = loc.city.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(&(_, lat, lon)) = matching.iter().find(|(c, _, _)| {
            c.location
                .as_deref()
                .is_some_and(|l| l.trim().eq_ignore_ascii_case(city))
        }) {
            return Some((lat, lon));
        }
    }

    // 2. Exact region match (e.g. city-states or state-named hubs like New York / Singapore)
    if let Some(region) = loc
        .region
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(&(_, lat, lon)) = matching.iter().find(|(c, _, _)| {
            c.location
                .as_deref()
                .is_some_and(|l| l.trim().eq_ignore_ascii_case(region))
        }) {
            return Some((lat, lon));
        }
    }

    // 3. Centroid fallback only when the country's physical PoPs are geographically compact
    let mut max_spread_km = 0.0_f64;
    for (i, &(_, lat1, lon1)) in matching.iter().enumerate() {
        for &(_, lat2, lon2) in matching.iter().skip(i + 1) {
            max_spread_km = max_spread_km.max(haversine_km(lat1, lon1, lat2, lon2));
        }
    }
    if max_spread_km > MAX_COUNTRY_CENTROID_SPREAD_KM {
        return None;
    }

    let n = matching.len() as f64;
    let avg_lat = matching.iter().map(|&(_, lat, _)| lat).sum::<f64>() / n;
    let avg_lon = matching.iter().map(|&(_, _, lon)| lon).sum::<f64>() / n;
    Some((avg_lat, avg_lon))
}

/// Select the top Surfshark dynamic physical clusters geometrically closest to the user or target game region.
/// Excludes static and virtual geo-spoofed clusters so coordinates reflect physical routing paths.
pub fn select_candidate_clusters(
    clusters: &[Cluster],
    user_coords: Option<(f64, f64)>,
    target_coords: Option<(f64, f64)>,
    max_clusters: usize,
) -> Vec<Cluster> {
    let mut dynamic: Vec<Cluster> = clusters
        .iter()
        .filter(|c| {
            !is_special_cluster(c)
                && !is_virtual_cluster(c)
                && c.pub_key.as_deref().is_some_and(|k| !k.is_empty())
                && c.connection_name.as_deref().is_some_and(|s| !s.is_empty())
        })
        .cloned()
        .collect();

    // Score each cluster by combined distance from user & game target (corridor heuristic)
    // so relay cities along the line between player and game datacenter rank highest.
    dynamic.sort_by(|a, b| {
        let score = |c: &Cluster| -> f64 {
            let Some(Coordinates {
                latitude: Some(lat),
                longitude: Some(lon),
            }) = c.coordinates
            else {
                return 50_000.0;
            };
            let user_km = user_coords
                .map(|(ulat, ulon)| crate::gaming::types::haversine_km(ulat, ulon, lat, lon))
                .unwrap_or(0.0);
            let target_km = target_coords
                .map(|(tlat, tlon)| crate::gaming::types::haversine_km(lat, lon, tlat, tlon))
                .unwrap_or(0.0);
            let load_penalty = c.load.unwrap_or(30) as f64 * 4.0;
            user_km + target_km * 1.15 + load_penalty
        };
        score(a)
            .partial_cmp(&score(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    dynamic.truncate(max_clusters);
    dynamic
}

/// Group endpoints within a cluster by `/16` (`prefix_octets = 2`) or `/24` (`prefix_octets = 3`)
/// as a provider-agnostic proxy for distinct upstream hosting networks.
fn cluster_subnet_key(cand: &EndpointCandidate, prefix_octets: u8) -> (String, String) {
    let net = cand
        .endpoint_ip
        .parse::<std::net::Ipv4Addr>()
        .map(|ip| {
            let o = ip.octets();
            if prefix_octets <= 2 {
                format!("{}.{}.0.0/16", o[0], o[1])
            } else {
                format!("{}.{}.{}.0/24", o[0], o[1], o[2])
            }
        })
        .unwrap_or_else(|_| cand.endpoint_ip.clone());
    (cand.cluster_id.clone(), net)
}

/// Pick up to `max_count` Pass-1 verification targets balancing broad city coverage (top 6 cities)
/// and per-city `/16` provider diversity so no single city (such as an optimistic local relay or
/// multi-provider distant hub) can starve other corridor cities out of Stage-2 verification.
pub fn pick_diverse_verify_targets(
    candidates: &[EndpointCandidate],
    max_count: usize,
) -> Vec<EndpointCandidate> {
    if max_count == 0 || candidates.is_empty() {
        return Vec::new();
    }

    let mut selected_indices = Vec::with_capacity(max_count.min(candidates.len()));
    let mut city_counts: HashMap<String, usize> = HashMap::new();
    let mut seen_sub16 = HashSet::new();
    let mut seen_sub24 = HashSet::new();
    let max_initial_cities = max_count.min(6);

    // Pass 1: Cover up to the top 6 distinct cities first (1 best IP per city)
    for (idx, cand) in candidates.iter().enumerate() {
        if selected_indices.len() >= max_initial_cities {
            break;
        }
        if let Entry::Vacant(e) = city_counts.entry(cand.cluster_id.clone()) {
            e.insert(1);
            seen_sub16.insert(cluster_subnet_key(cand, 2));
            seen_sub24.insert(cluster_subnet_key(cand, 3));
            selected_indices.push(idx);
        }
    }

    // Pass 2: Add remaining distinct (cluster, /16) providers in strict Stage-1 rank order
    // (capped at 3 per city so no single city hogs all slots, while never letting a much slower
    // distant city's 2nd provider jump ahead of a fast corridor city's 3rd provider).
    for (idx, cand) in candidates.iter().enumerate() {
        if selected_indices.len() >= max_count {
            break;
        }
        if selected_indices.contains(&idx) {
            continue;
        }
        let c_count = city_counts.get(&cand.cluster_id).copied().unwrap_or(0);
        if c_count < 3 && seen_sub16.insert(cluster_subnet_key(cand, 2)) {
            city_counts.insert(cand.cluster_id.clone(), c_count + 1);
            seen_sub24.insert(cluster_subnet_key(cand, 3));
            selected_indices.push(idx);
        }
    }

    // Pass 3: Remaining distinct (cluster, /16) providers across any city
    for (idx, cand) in candidates.iter().enumerate() {
        if selected_indices.len() >= max_count {
            break;
        }
        if !selected_indices.contains(&idx) && seen_sub16.insert(cluster_subnet_key(cand, 2)) {
            *city_counts.entry(cand.cluster_id.clone()).or_insert(0) += 1;
            seen_sub24.insert(cluster_subnet_key(cand, 3));
            selected_indices.push(idx);
        }
    }

    // Pass 4: Distinct /24 prefixes, then remaining best-ranked candidates
    for (idx, cand) in candidates.iter().enumerate() {
        if selected_indices.len() >= max_count {
            break;
        }
        if !selected_indices.contains(&idx) && seen_sub24.insert(cluster_subnet_key(cand, 3)) {
            selected_indices.push(idx);
        }
    }
    for idx in 0..candidates.len() {
        if selected_indices.len() >= max_count {
            break;
        }
        if !selected_indices.contains(&idx) {
            selected_indices.push(idx);
        }
    }

    selected_indices
        .into_iter()
        .map(|i| candidates[i].clone())
        .collect()
}

/// Select Pass-2 finalists: the top `max_finalists` reachable Pass-1 winners plus up to 1 fast
/// unverified sibling IP from each of the top `sibling_sub16_leaders` winning `(cluster, /16)`
/// subnets so intra-`/24` ECMP / second-hop variance inside proven winning providers gets measured
/// without wasting Pass-1 probes on unverified guesses.
pub fn pick_pass2_finalists(
    candidates: &[EndpointCandidate],
    max_finalists: usize,
    sibling_sub16_leaders: usize,
) -> Vec<EndpointCandidate> {
    let mut picked: Vec<EndpointCandidate> = candidates
        .iter()
        .filter(|c| c.verified_tunnel_ms.is_some() && c.verified_loss_pct.unwrap_or(0.0) < 100.0)
        .take(max_finalists)
        .cloned()
        .collect();

    if picked.is_empty() || sibling_sub16_leaders == 0 {
        return picked;
    }

    let mut seen_ips: HashSet<String> = picked.iter().map(|c| c.endpoint_ip.clone()).collect();
    let mut sibling_keys = Vec::new();
    for winner in picked.iter().take(sibling_sub16_leaders) {
        let key = cluster_subnet_key(winner, 2);
        if !sibling_keys.iter().any(|(k, _)| k == &key) {
            sibling_keys.push((key, winner.direct_rtt_ms));
        }
    }

    for (want_key, winner_direct_ms) in sibling_keys {
        let max_direct = winner_direct_ms + 3.0;
        let sibling = candidates
            .iter()
            .filter(|c| {
                c.verified_tunnel_ms.is_none()
                    && !seen_ips.contains(&c.endpoint_ip)
                    && c.direct_rtt_ms <= max_direct
                    && cluster_subnet_key(c, 2) == want_key
            })
            .min_by(|a, b| {
                a.direct_rtt_ms
                    .partial_cmp(&b.direct_rtt_ms)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        if let Some(sib) = sibling {
            seen_ips.insert(sib.endpoint_ip.clone());
            picked.push(sib.clone());
        }
    }

    picked
}

/// Sort candidates putting live E2E-verified endpoints first, ordering by zero packet loss
/// and lowest tail-adjusted RTT (`avg_ms + mdev_ms`), followed by unverified estimates.
pub fn sort_gaming_candidates(candidates: &mut [EndpointCandidate]) {
    candidates.sort_by(|a, b| match (a.verified_tunnel_ms, b.verified_tunnel_ms) {
        (Some(avg_a), Some(avg_b)) => {
            let loss_a = a.verified_loss_pct.unwrap_or(0.0);
            let loss_b = b.verified_loss_pct.unwrap_or(0.0);
            let loss_cmp = loss_a
                .partial_cmp(&loss_b)
                .unwrap_or(std::cmp::Ordering::Equal);
            if loss_cmp != std::cmp::Ordering::Equal {
                return loss_cmp;
            }
            let mdev_a = a.verified_mdev_ms.unwrap_or(0.0);
            let mdev_b = b.verified_mdev_ms.unwrap_or(0.0);
            let eff_a = avg_a + mdev_a;
            let eff_b = avg_b + mdev_b;
            eff_a
                .partial_cmp(&eff_b)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    avg_a
                        .partial_cmp(&avg_b)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| {
                    mdev_a
                        .partial_cmp(&mdev_b)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        }
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a
            .estimated_total_ms
            .partial_cmp(&b.estimated_total_ms)
            .unwrap_or(std::cmp::Ordering::Equal),
    });
}

/// Sort candidates (verified first, then estimated) and retain at most `max_per_cluster` IPs per
/// city while prioritizing distinct `/16` upstream subnets before keeping duplicates from one subnet.
pub fn finalize_gaming_candidates(
    candidates: &mut Vec<EndpointCandidate>,
    max_per_cluster: usize,
    max_total: usize,
) {
    sort_gaming_candidates(candidates);
    if max_per_cluster == 0 || max_total == 0 {
        candidates.clear();
        return;
    }

    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut seen_sub16: HashSet<(String, String)> = HashSet::new();
    let mut selected = vec![false; candidates.len()];

    // Pass 1: Keep top entry from each distinct (cluster, /16) subnet up to max_per_cluster
    for (idx, cand) in candidates.iter().enumerate() {
        let count = counts.get(&cand.cluster_id).copied().unwrap_or(0);
        if count >= max_per_cluster {
            continue;
        }
        if seen_sub16.insert(cluster_subnet_key(cand, 2)) {
            selected[idx] = true;
            counts.insert(cand.cluster_id.clone(), count + 1);
        }
    }

    // Pass 2: Fill remaining per-cluster capacity from additional IPs when fewer /16s exist
    for (idx, cand) in candidates.iter().enumerate() {
        if selected[idx] {
            continue;
        }
        let count = counts.get(&cand.cluster_id).copied().unwrap_or(0);
        if count < max_per_cluster {
            selected[idx] = true;
            counts.insert(cand.cluster_id.clone(), count + 1);
        }
    }

    let mut idx = 0;
    candidates.retain(|_| {
        let keep = selected[idx];
        idx += 1;
        keep
    });
    candidates.truncate(max_total);
}
