use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::{watch, Mutex};
use tracing::{error, info, warn};

use hadal_core::{
    app_aliases, normalize_wg_address, ConnectSpec, DaemonRequest, DaemonResponse, DaemonStatus,
    HadalError, Result, SplitMode, SplitTunnelConfig, TunnelState, VerifiedTunnelResult,
    VerifyTarget,
};
use ipnet::Ipv4Net;

use super::persistence::{
    load_persisted_killswitch, save_persisted_killswitch, PersistedKillswitch,
};
use super::DaemonBackends;
use crate::net::firewall::{FirewallSpec, ProbeFirewallSpec};
use crate::net::proc_watcher::SplitWatchConfig;
use crate::net::routing::{
    RoutingConfig, CONTROL_FWMARK, ONLY_VPN_FWMARK, PROBE_INNER_FWMARK,
};
use crate::net::sock_diag::WanResetFilter;
use crate::net::wireguard::{WgPeerConfig, WG_FWMARK};

const PROBE_IFACE: &str = "hadal-probe";

fn parse_ipv4_cidr_host(addr: Option<&str>) -> Option<Ipv4Addr> {
    addr?.trim().split('/').next()?.parse::<Ipv4Addr>().ok()
}

fn state_allows_probe(state: TunnelState) -> bool {
    matches!(state, TunnelState::Disconnected | TunnelState::Protected)
}

fn normalize_aliases(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw {
        let norm = item.trim().to_lowercase();
        if !norm.is_empty() && seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

fn resolve_effective_aliases(explicit: &[String], apps: &[String]) -> Vec<String> {
    if !explicit.is_empty() {
        return normalize_aliases(explicit);
    }
    let mut expanded = Vec::new();
    for app in apps {
        expanded.extend(app_aliases(app));
    }
    normalize_aliases(&expanded)
}

struct DaemonInner {
    iface: String,
    status: DaemonStatus,
    endpoint_ip: Option<Ipv4Addr>,
    endpoint_port: u16,
    split_app_aliases: Vec<String>,
    probe_fw: Option<ProbeFirewallSpec>,
}

impl DaemonInner {
    fn firewall_spec(&self, tunnel_active: bool) -> FirewallSpec {
        FirewallSpec {
            wg_iface: self.iface.clone(),
            wg_mtu: self.status.mtu,
            endpoint_ip: self.endpoint_ip,
            endpoint_port: self.endpoint_port,
            killswitch: self.status.killswitch,
            ipv6_block: self.status.ipv6_block,
            bypass_lan: self.status.bypass_lan,
            split_mode: self.status.split_mode,
            split_cgroup_paths: self.status.split_cgroup_paths.clone(),
            game_only_cidrs: self.status.game_only_cidrs.clone(),
            tunnel_active,
            probe: self.probe_fw.clone(),
        }
    }

    fn split_watch_config(&self, tunnel_active: bool, drain_slices: bool) -> SplitWatchConfig {
        let active = tunnel_active && self.status.split_mode != SplitMode::Off;
        SplitWatchConfig {
            mode: if tunnel_active {
                self.status.split_mode
            } else {
                SplitMode::Off
            },
            slice_rel_path: if active {
                self.status.split_cgroup_paths.first().cloned()
            } else {
                None
            },
            aliases: if active {
                self.split_app_aliases.clone()
            } else {
                Vec::new()
            },
            drain_slices,
            reset_sockets_on_reconcile: tunnel_active,
        }
    }

    fn clear_tunnel_metadata(&mut self) {
        self.endpoint_ip = None;
        self.status.cluster_id = None;
        self.status.domain = None;
        self.status.endpoint = None;
        self.status.location = None;
        self.status.country = None;
        self.status.address = None;
        self.status.mtu = None;
        self.status.dns.clear();
        self.status.game_only_cidrs.clear();
        self.status.rx_bytes = 0;
        self.status.tx_bytes = 0;
        self.status.last_handshake_epoch = None;
    }
}

/// Orchestrates tunnel lifecycle, killswitch/firewall invariants, split-tunneling, and control-plane IPC.
pub struct DaemonController {
    state: Arc<Mutex<DaemonInner>>,
    probe_lock: Arc<Mutex<()>>,
    probe_cancelled: Arc<AtomicBool>,
    backends: DaemonBackends,
    persistent_state_dir: Option<PathBuf>,
}

impl DaemonController {
    pub fn new(iface: String, backends: DaemonBackends) -> Self {
        Self::with_persistent_state_dir(iface, backends, None)
    }

    pub fn with_persistent_state_dir(
        iface: String,
        backends: DaemonBackends,
        persistent_state_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(DaemonInner {
                iface: iface.clone(),
                status: DaemonStatus {
                    interface: iface,
                    split_mode: SplitMode::Off,
                    ..Default::default()
                },
                endpoint_ip: None,
                endpoint_port: 51820,
                split_app_aliases: Vec::new(),
                probe_fw: None,
            })),
            probe_lock: Arc::new(Mutex::new(())),
            probe_cancelled: Arc::new(AtomicBool::new(false)),
            backends,
            persistent_state_dir,
        }
    }

    /// Arm the fail-closed nftables killswitch on daemon boot when persisted policy has `enabled=true`.
    pub async fn arm_boot_killswitch_if_persisted(&self) -> Result<bool> {
        let Some(dir) = self.persistent_state_dir.as_deref() else {
            return Ok(false);
        };
        let Some(persisted) = load_persisted_killswitch(dir) else {
            return Ok(false);
        };
        if !persisted.enabled {
            return Ok(false);
        }

        let mut guard = self.state.lock().await;
        guard.status.killswitch = true;
        guard.status.ipv6_block = persisted.ipv6_block;
        guard.status.bypass_lan = persisted.bypass_lan;
        guard.status.state = TunnelState::KillswitchLocked;
        guard.status.boot_locked = true;
        self.backends
            .firewall
            .apply_firewall(&guard.firewall_spec(false))?;
        info!(
            "Armed persisted boot-time killswitch (ipv6_block={}, bypass_lan={})",
            persisted.ipv6_block, persisted.bypass_lan
        );
        Ok(true)
    }

    fn persist_killswitch_policy(&self, enabled: bool, ipv6_block: bool, bypass_lan: bool) {
        let Some(dir) = self.persistent_state_dir.as_deref() else {
            return;
        };
        let policy = PersistedKillswitch {
            enabled,
            ipv6_block,
            bypass_lan,
        };
        if let Err(err) = save_persisted_killswitch(dir, policy) {
            warn!(
                "Failed to persist killswitch state to {}: {err}",
                dir.display()
            );
        }
    }

    pub async fn status(&self) -> DaemonStatus {
        let mut guard = self.state.lock().await;
        self.refresh_telemetry_locked(&mut guard).await;
        guard.status.clone()
    }

    pub async fn connect(&self, spec: ConnectSpec) -> Result<DaemonStatus> {
        let endpoint_ip: Ipv4Addr = spec.endpoint_ip.parse().map_err(|e| {
            HadalError::WireGuard(format!("Invalid endpoint IP '{}': {e}", spec.endpoint_ip))
        })?;
        let dns_ips: Vec<Ipv4Addr> = spec
            .dns
            .iter()
            .filter_map(|s| s.trim().parse::<Ipv4Addr>().ok())
            .collect();

        // Cancel any background gaming tunnel verification before transitioning into Connecting.
        self.probe_cancelled.store(true, Ordering::SeqCst);

        let mut guard = self.state.lock().await;
        let prev_status = guard.status.clone();
        let prev_endpoint_ip = guard.endpoint_ip;
        let prev_endpoint_port = guard.endpoint_port;
        let prev_split_aliases = guard.split_app_aliases.clone();
        let prev_tunnel_ip = parse_ipv4_cidr_host(prev_status.address.as_deref());
        let new_tunnel_ip = parse_ipv4_cidr_host(Some(&spec.address));

        guard.status.state = TunnelState::Connecting;
        guard.status.last_error = None;
        guard.probe_fw = None;
        guard.status.killswitch = spec.killswitch;
        guard.status.ipv6_block = spec.ipv6_block;
        guard.status.bypass_lan = spec.bypass_lan;
        guard.status.split_mode = spec.split_mode;
        guard.status.split_cgroup_paths = spec.split_cgroup_paths.clone();
        guard.split_app_aliases = normalize_aliases(&spec.split_app_aliases);
        guard.status.game_only_cidrs = spec.game_only_cidrs.clone();
        guard.status.mtu = Some(spec.mtu);
        guard.endpoint_ip = Some(endpoint_ip);
        guard.endpoint_port = spec.endpoint_port;

        // Fail-closed: arm firewall killswitch BEFORE bringing up/rebuilding tunnel.
        if spec.killswitch || spec.ipv6_block {
            if let Err(err) = self
                .backends
                .firewall
                .apply_firewall(&guard.firewall_spec(false))
            {
                guard.status = prev_status;
                guard.endpoint_ip = prev_endpoint_ip;
                guard.endpoint_port = prev_endpoint_port;
                guard.split_app_aliases = prev_split_aliases;
                guard.status.last_error = Some(err.to_string());
                return Err(err);
            }
        }

        let iface = guard.iface.clone();
        let fw_active_spec = guard.firewall_spec(true);
        let setup_res: Result<()> = async {
            let ifindex = self
                .backends
                .wg
                .ensure_interface(&iface, &spec.address, spec.mtu)
                .await?;
            // Arm routing + mangle_in BEFORE apply_config sends the first handshake packet
            // so strict rp_filter=1 never drops the handshake response in a race.
            let routing_cfg = RoutingConfig {
                ifindex,
                split_mode: spec.split_mode,
                bypass_lan: spec.bypass_lan,
                game_only_cidrs: spec.game_only_cidrs.clone(),
                dns_ips: dns_ips.clone(),
            };
            self.backends.routing.configure_routing(&routing_cfg).await?;
            self.backends.dns.apply_dns(ifindex, &dns_ips).await?;
            self.backends.firewall.apply_firewall(&fw_active_spec)?;
            self.backends.wg.apply_config(&WgPeerConfig {
                iface: iface.clone(),
                priv_key_b64: spec.priv_key.clone(),
                peer_pub_key_b64: spec.pub_key.clone(),
                endpoint_ip,
                endpoint_port: spec.endpoint_port,
                allowed_cidrs: spec.game_only_cidrs.clone(),
                dns_ips: dns_ips.clone(),
                fwmark: WG_FWMARK,
            })?;
            Ok(())
        }
        .await;

        if let Err(err) = setup_res {
            error!("Connect failed: {err}");
            self.cleanup_tunnel_only_locked(&guard.iface).await;
            guard.clear_tunnel_metadata();
            guard.status.last_error = Some(err.to_string());
            if guard.status.killswitch {
                guard.status.state = TunnelState::KillswitchLocked;
                guard.status.boot_locked = false;
                let _ = self
                    .backends
                    .firewall
                    .apply_firewall(&guard.firewall_spec(false));
                self.persist_killswitch_policy(
                    true,
                    guard.status.ipv6_block,
                    guard.status.bypass_lan,
                );
            } else {
                guard.status.split_mode = prev_status.split_mode;
                guard.status.split_cgroup_paths = prev_status.split_cgroup_paths;
                guard.split_app_aliases = prev_split_aliases;
                guard.status.bypass_lan = prev_status.bypass_lan;
                guard.status.ipv6_block = prev_status.ipv6_block;
                guard.status.boot_locked = false;
                guard.status.state = TunnelState::Disconnected;
                let _ = self.backends.firewall.clear_firewall();
            }
            self.backends
                .split_watcher
                .update_watch(SplitWatchConfig::inactive());
            return Err(err);
        }

        // Verify actual end-to-end Path MTU *inside* the active tunnel against the tunnel DNS
        // servers (catching hidden provider-internal bottlenecks like MTU=1370 behind a 1492 WAN
        // that would otherwise blackhole post-quantum TLS ClientHellos on DoT TCP:853).
        if spec.mtu > 1280 {
            let mut probe_targets: Vec<Ipv4Addr> = Vec::new();
            for &ip in &dns_ips {
                if !probe_targets.contains(&ip) {
                    probe_targets.push(ip);
                    if probe_targets.len() >= 2 {
                        break;
                    }
                }
            }
            if probe_targets.is_empty()
                && spec.game_only_cidrs.is_empty()
                && spec.split_mode != SplitMode::OnlyVpn
            {
                probe_targets.push(Ipv4Addr::new(1, 1, 1, 1));
            }

            let mut effective_mtu = spec.mtu;
            for target_ip in probe_targets {
                let target_str = target_ip.to_string();
                if let Some(discovered) = self
                    .backends
                    .prober
                    .discover_pmtu_on_iface(&iface, &target_str, effective_mtu)
                    .await
                {
                    let clamped = discovered.clamp(1280, effective_mtu);
                    if clamped < effective_mtu {
                        effective_mtu = clamped;
                    }
                }
            }

            if effective_mtu < spec.mtu {
                match self.backends.wg.set_mtu(&iface, effective_mtu).await {
                    Ok(()) => {
                        guard.status.mtu = Some(effective_mtu);
                        if let Err(err) = self
                            .backends
                            .firewall
                            .apply_firewall(&guard.firewall_spec(true))
                        {
                            warn!(
                                "Failed to refresh firewall MSS clamp after MTU change ({} -> {}): {err}",
                                spec.mtu, effective_mtu
                            );
                        }
                        // Reset any DoT/TLS sockets that raced open at the higher initial MTU during
                        // probing so they immediately reconnect using the clamped tunnel MTU.
                        if let Some(tun_ip) = new_tunnel_ip {
                            let closed = self.backends.sock_diag.reset_tunnel_sockets(tun_ip);
                            if closed > 0 {
                                info!(
                                    "Reset {closed} tunnel socket(s) after inner-tunnel MTU clamp ({tun_ip})"
                                );
                            }
                        }
                        info!(
                            "Clamped {} MTU from {} to {} after inner-tunnel PMTU probe",
                            iface, spec.mtu, effective_mtu
                        );
                    }
                    Err(err) => {
                        warn!(
                            "Inner-tunnel PMTU probe detected MTU {} (< {}), but updating {} MTU failed: {err}",
                            effective_mtu, spec.mtu, iface
                        );
                    }
                }
            }
        }

        guard.status.state = TunnelState::Protected;
        guard.status.boot_locked = false;
        guard.status.cluster_id = spec.cluster_id;
        guard.status.domain = Some(spec.domain);
        guard.status.endpoint = Some(format!("{endpoint_ip}:{}", spec.endpoint_port));
        guard.status.location = spec.location;
        guard.status.country = spec.country;
        guard.status.address = Some(spec.address);
        guard.status.dns = spec.dns;
        self.persist_killswitch_policy(
            guard.status.killswitch,
            guard.status.ipv6_block,
            guard.status.bypass_lan,
        );
        self.refresh_telemetry_locked(&mut guard).await;
        self.backends
            .split_watcher
            .update_watch(guard.split_watch_config(true, false));

        // Reset sockets bound to the previous tunnel IP when switching servers so flows fail fast
        // instead of hanging on the old exit endpoint.
        if prev_status.state == TunnelState::Protected
            && (prev_endpoint_ip != Some(endpoint_ip) || prev_tunnel_ip != new_tunnel_ip)
        {
            if let Some(old_ip) = prev_tunnel_ip {
                let closed = self.backends.sock_diag.reset_tunnel_sockets(old_ip);
                if closed > 0 {
                    info!("Reset {closed} stale tunnel socket(s) on server switch ({old_ip})");
                }
            }
        }

        // Reset pre-existing non-bypassed WAN sockets bound to the physical NIC so apps (e.g.
        // long-lived HTTP/2 streams) immediately reconnect through the tunnel instead of hanging.
        if guard.status.split_mode != SplitMode::OnlyVpn {
            let is_bypass = guard.status.split_mode == SplitMode::Bypass;
            let wan_filter = WanResetFilter {
                tunnel_ip: new_tunnel_ip,
                endpoint_ip: Some(endpoint_ip),
                endpoint_port: spec.endpoint_port,
                include_ipv6: guard.status.ipv6_block || guard.status.killswitch,
                exclude_cgroup_paths: if is_bypass {
                    guard.status.split_cgroup_paths.clone()
                } else {
                    Vec::new()
                },
                exclude_app_aliases: if is_bypass {
                    guard.split_app_aliases.clone()
                } else {
                    Vec::new()
                },
                only_dest_cidrs: guard
                    .status
                    .game_only_cidrs
                    .iter()
                    .filter_map(|s| s.trim().parse::<Ipv4Net>().ok())
                    .collect(),
            };
            let closed = self.backends.sock_diag.reset_stale_wan_sockets(&wan_filter);
            if closed > 0 {
                info!("Reset {closed} stale pre-connect WAN socket(s) on tunnel activate");
            }
        }

        info!(
            "Tunnel protected via {} ({})",
            guard.status.endpoint.as_deref().unwrap_or("-"),
            guard.iface
        );
        Ok(guard.status.clone())
    }

    pub async fn disconnect(&self, keep_killswitch: bool) -> Result<DaemonStatus> {
        self.probe_cancelled.store(true, Ordering::SeqCst);
        let mut guard = self.state.lock().await;
        self.backends
            .split_watcher
            .update_watch(SplitWatchConfig::inactive());
        guard.probe_fw = None;
        let iface = guard.iface.clone();
        let old_tunnel_ip = parse_ipv4_cidr_host(guard.status.address.as_deref());
        self.cleanup_tunnel_only_locked(&iface).await;
        guard.clear_tunnel_metadata();
        guard.status.last_error = None;
        guard.status.killswitch = keep_killswitch;
        guard.status.boot_locked = false;

        if keep_killswitch {
            self.backends
                .firewall
                .apply_firewall(&guard.firewall_spec(false))?;
            guard.status.state = TunnelState::KillswitchLocked;
            info!("Disconnected with killswitch locked");
        } else {
            let _ = self.backends.firewall.clear_firewall();
            guard.status.state = TunnelState::Disconnected;
            info!("Disconnected cleanly (firewall cleared)");
        }
        if let Some(old_ip) = old_tunnel_ip {
            let closed = self.backends.sock_diag.reset_tunnel_sockets(old_ip);
            if closed > 0 {
                info!("Reset {closed} stale tunnel socket(s) on disconnect ({old_ip})");
            }
        }
        self.persist_killswitch_policy(
            keep_killswitch,
            guard.status.ipv6_block,
            guard.status.bypass_lan,
        );
        Ok(guard.status.clone())
    }

    /// Tear down active tunnel and live nftables rules on daemon shutdown while preserving
    /// persisted boot-time killswitch policy on disk for the next boot.
    pub async fn shutdown(&self) {
        self.probe_cancelled.store(true, Ordering::SeqCst);
        let mut guard = self.state.lock().await;
        self.backends
            .split_watcher
            .update_watch(SplitWatchConfig::inactive());
        guard.probe_fw = None;
        let iface = guard.iface.clone();
        let old_tunnel_ip = parse_ipv4_cidr_host(guard.status.address.as_deref());
        self.cleanup_tunnel_only_locked(&iface).await;
        guard.clear_tunnel_metadata();
        guard.status.last_error = None;
        guard.status.killswitch = false;
        guard.status.boot_locked = false;
        guard.status.state = TunnelState::Disconnected;
        let _ = self.backends.firewall.clear_firewall();
        if let Some(old_ip) = old_tunnel_ip {
            let closed = self.backends.sock_diag.reset_tunnel_sockets(old_ip);
            if closed > 0 {
                info!("Reset {closed} stale tunnel socket(s) on shutdown ({old_ip})");
            }
        }
    }

    pub async fn set_killswitch(
        &self,
        enabled: bool,
        ipv6_block: bool,
        bypass_lan: bool,
    ) -> Result<DaemonStatus> {
        if enabled {
            self.probe_cancelled.store(true, Ordering::SeqCst);
        }
        let mut guard = self.state.lock().await;
        if enabled {
            guard.probe_fw = None;
        }
        guard.status.killswitch = enabled;
        guard.status.ipv6_block = ipv6_block;
        guard.status.bypass_lan = bypass_lan;
        guard.status.boot_locked = false;

        let tunnel_active = guard.status.state == TunnelState::Protected;
        if !tunnel_active {
            guard.status.state = if enabled {
                TunnelState::KillswitchLocked
            } else {
                TunnelState::Disconnected
            };
        }
        self.backends
            .firewall
            .apply_firewall(&guard.firewall_spec(tunnel_active))?;
        self.persist_killswitch_policy(enabled, ipv6_block, bypass_lan);
        info!(
            "Updated killswitch policy (enabled={}, ipv6_block={}, bypass_lan={}, state={:?})",
            enabled, ipv6_block, bypass_lan, guard.status.state
        );
        Ok(guard.status.clone())
    }

    pub async fn update_split_tunnel(&self, cfg: SplitTunnelConfig) -> Result<DaemonStatus> {
        let mut guard = self.state.lock().await;
        let new_aliases = if cfg.mode == SplitMode::Off {
            Vec::new()
        } else {
            resolve_effective_aliases(&cfg.app_aliases, cfg.apps_for_mode(cfg.mode))
        };
        let routing_changed = guard.status.split_mode != cfg.mode
            || guard.status.split_cgroup_paths != cfg.cgroup_paths
            || guard.status.game_only_cidrs != cfg.game_only_cidrs;
        let aliases_changed = guard.split_app_aliases != new_aliases;
        if !routing_changed && !aliases_changed {
            return Ok(guard.status.clone());
        }

        guard.status.split_mode = cfg.mode;
        guard.status.split_cgroup_paths = cfg.cgroup_paths;
        guard.status.game_only_cidrs = cfg.game_only_cidrs;
        guard.split_app_aliases = new_aliases;

        let tunnel_active = guard.status.state == TunnelState::Protected;
        if routing_changed {
            if tunnel_active {
                let dns_ips: Vec<Ipv4Addr> = guard
                    .status
                    .dns
                    .iter()
                    .filter_map(|s| s.trim().parse::<Ipv4Addr>().ok())
                    .collect();
                if let Some(ifindex) = self.backends.wg.get_ifindex(&guard.iface).await? {
                    let routing_cfg = RoutingConfig {
                        ifindex,
                        split_mode: guard.status.split_mode,
                        bypass_lan: guard.status.bypass_lan,
                        game_only_cidrs: guard.status.game_only_cidrs.clone(),
                        dns_ips,
                    };
                    self.backends.routing.configure_routing(&routing_cfg).await?;
                }
            }
            self.backends
                .firewall
                .apply_firewall(&guard.firewall_spec(tunnel_active))?;
        }
        if tunnel_active {
            self.backends
                .split_watcher
                .update_watch(guard.split_watch_config(true, true));
        }
        Ok(guard.status.clone())
    }

    pub fn reset_app_sockets(&self, pids: &[u32]) -> usize {
        let closed = self.backends.sock_diag.reset_app_sockets(pids);
        info!(
            "Reset {closed} stale socket(s) across {} moved PID(s)",
            pids.len()
        );
        closed
    }

    pub async fn verify_gaming_tunnels(
        &self,
        target_ip: String,
        priv_key: String,
        address: String,
        mtu: u16,
        targets: Vec<VerifyTarget>,
        samples: Option<u32>,
    ) -> Result<Vec<VerifiedTunnelResult>> {
        {
            let guard = self.state.lock().await;
            if !state_allows_probe(guard.status.state) {
                return Ok(Vec::new());
            }
        }
        let target_ipv4: Ipv4Addr = target_ip.parse().map_err(|e| {
            HadalError::WireGuard(format!("Invalid probe target IP '{target_ip}': {e}"))
        })?;
        let sample_count = samples.unwrap_or(4).clamp(2, 16);

        let _probe_guard = self.probe_lock.lock().await;
        let (
            initial_state,
            active_iface,
            active_endpoint_ip,
            active_split_mode,
            active_game_cidrs,
        ) = {
            let guard = self.state.lock().await;
            if !state_allows_probe(guard.status.state) {
                return Ok(Vec::new());
            }
            (
                guard.status.state,
                guard.iface.clone(),
                guard.endpoint_ip,
                guard.status.split_mode,
                guard.status.game_only_cidrs.clone(),
            )
        };
        self.probe_cancelled.store(false, Ordering::SeqCst);

        let mut active_targets = Vec::new();
        let mut external_targets = Vec::new();
        for target in targets.into_iter().take(16) {
            let Ok(ep_ip) = target.endpoint_ip.parse::<Ipv4Addr>() else {
                continue;
            };
            if initial_state == TunnelState::Protected && active_endpoint_ip == Some(ep_ip) {
                active_targets.push(target);
            } else {
                external_targets.push((target, ep_ip));
            }
        }

        let dst = target_ipv4.to_string();
        let mut results = Vec::new();

        // Measure any candidate matching the live active tunnel directly on `hadal-wg` so we never
        // send a duplicate WireGuard handshake to the same server IP.
        let active_covers_target = active_game_cidrs.is_empty()
            || active_game_cidrs
                .iter()
                .filter_map(|c| c.parse::<Ipv4Net>().ok())
                .any(|net| net.contains(&target_ipv4));
        let active_probe_fwmark =
            if active_game_cidrs.is_empty() && active_split_mode == SplitMode::OnlyVpn {
                Some(ONLY_VPN_FWMARK)
            } else {
                None
            };
        if active_covers_target {
            for target in active_targets {
                if self.probe_cancelled.load(Ordering::SeqCst)
                    || !state_allows_probe(self.state.lock().await.status.state)
                {
                    return Ok(results);
                }
                if let Some(st) = self
                    .backends
                    .prober
                    .measure_icmp_on_iface(&active_iface, &dst, sample_count, active_probe_fwmark)
                    .await
                {
                    results.push(VerifiedTunnelResult {
                        cluster_id: target.cluster_id,
                        endpoint_ip: target.endpoint_ip,
                        min_ms: st.min_ms,
                        avg_ms: st.avg_ms,
                        mdev_ms: st.mdev_ms,
                        loss_pct: st.loss_pct,
                    });
                }
            }
        }

        if external_targets.is_empty() || self.probe_cancelled.load(Ordering::SeqCst) {
            return Ok(results);
        }

        let mut probe_endpoints: Vec<(Ipv4Addr, u16)> = Vec::new();
        for (target, ep_ip) in &external_targets {
            let pair = (*ep_ip, target.endpoint_port);
            if !probe_endpoints.contains(&pair) {
                probe_endpoints.push(pair);
            }
        }

        // Always use a /32 host address on `hadal-probe` so creating it never injects a
        // duplicate subnet route into `table main` while `hadal-wg` is connected.
        let probe_address = normalize_wg_address(&address);
        let _ = self.backends.routing.teardown_probe_routing().await;
        let _ = self.backends.wg.delete_interface(PROBE_IFACE).await;
        let ifindex = self
            .backends
            .wg
            .ensure_interface(PROBE_IFACE, &probe_address, mtu)
            .await?;

        let probe_res: Result<()> = async {
            self.backends
                .routing
                .configure_probe_routing(ifindex, target_ipv4)
                .await?;

            {
                let mut guard = self.state.lock().await;
                if self.probe_cancelled.load(Ordering::SeqCst)
                    || !state_allows_probe(guard.status.state)
                {
                    return Ok(());
                }
                guard.probe_fw = Some(ProbeFirewallSpec {
                    probe_iface: PROBE_IFACE.to_string(),
                    endpoints: probe_endpoints,
                });
                let tunnel_active = guard.status.state == TunnelState::Protected;
                self.backends
                    .firewall
                    .apply_firewall(&guard.firewall_spec(tunnel_active))?;
            }

            let allowed = vec![format!("{target_ipv4}/32")];
            for (target, ep_ip) in external_targets {
                if self.probe_cancelled.load(Ordering::SeqCst)
                    || !state_allows_probe(self.state.lock().await.status.state)
                {
                    break;
                }
                if self
                    .backends
                    .wg
                    .apply_config(&WgPeerConfig {
                        iface: PROBE_IFACE.to_string(),
                        priv_key_b64: priv_key.clone(),
                        peer_pub_key_b64: target.pub_key.clone(),
                        endpoint_ip: ep_ip,
                        endpoint_port: target.endpoint_port,
                        allowed_cidrs: allowed.clone(),
                        dns_ips: Vec::new(),
                        fwmark: CONTROL_FWMARK,
                    })
                    .is_err()
                {
                    continue;
                }

                // Complete Noise handshake with 1 warmup echo before taking steady-state samples.
                let warmup_ok = self
                    .backends
                    .prober
                    .measure_icmp_on_iface(PROBE_IFACE, &dst, 1, Some(PROBE_INNER_FWMARK))
                    .await
                    .is_some()
                    || self
                        .backends
                        .prober
                        .measure_icmp_on_iface(PROBE_IFACE, &dst, 1, Some(PROBE_INNER_FWMARK))
                        .await
                        .is_some();
                if !warmup_ok {
                    continue;
                }

                if self.probe_cancelled.load(Ordering::SeqCst)
                    || !state_allows_probe(self.state.lock().await.status.state)
                {
                    break;
                }

                if let Some(st) = self
                    .backends
                    .prober
                    .measure_icmp_on_iface(
                        PROBE_IFACE,
                        &dst,
                        sample_count,
                        Some(PROBE_INNER_FWMARK),
                    )
                    .await
                {
                    results.push(VerifiedTunnelResult {
                        cluster_id: target.cluster_id,
                        endpoint_ip: target.endpoint_ip,
                        min_ms: st.min_ms,
                        avg_ms: st.avg_ms,
                        mdev_ms: st.mdev_ms,
                        loss_pct: st.loss_pct,
                    });
                }
            }
            Ok(())
        }
        .await;

        let _ = self.backends.routing.teardown_probe_routing().await;
        let _ = self.backends.wg.delete_interface(PROBE_IFACE).await;
        {
            let mut guard = self.state.lock().await;
            if guard.probe_fw.take().is_some() {
                let tunnel_active = guard.status.state == TunnelState::Protected;
                let _ = self
                    .backends
                    .firewall
                    .apply_firewall(&guard.firewall_spec(tunnel_active));
            }
        }
        probe_res?;
        Ok(results)
    }

    pub async fn dispatch_request(
        &self,
        req: DaemonRequest,
        shutdown_tx: Option<&watch::Sender<bool>>,
    ) -> DaemonResponse {
        match req {
            DaemonRequest::ControlHttp {
                method,
                url,
                headers,
                body,
            } => match self
                .backends
                .control
                .http_fetch(&method, &url, &headers, body)
                .await
            {
                Ok((status, body)) => DaemonResponse::Http { status, body },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::PrepareEndpoint {
                domain,
                discover_pmtu,
            } => match self
                .backends
                .control
                .prepare_endpoint(&domain, discover_pmtu)
                .await
            {
                Ok((endpoint_ip, wan_pmtu)) => DaemonResponse::Prepared {
                    endpoint_ip,
                    wan_pmtu,
                },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::ProbeWanGaming {
                target_host,
                domains,
            } => match self
                .backends
                .control
                .probe_wan_gaming(&target_host, &domains)
                .await
            {
                Ok(probe) => DaemonResponse::WanGamingProbed(probe),
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::Status => DaemonResponse::Status(self.status().await),
            DaemonRequest::Connect(spec) => match self.connect(spec).await {
                Ok(st) => DaemonResponse::Status(st),
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::Disconnect { keep_killswitch } => {
                match self.disconnect(keep_killswitch).await {
                    Ok(st) => DaemonResponse::Status(st),
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::SetKillswitch {
                enabled,
                ipv6_block,
                bypass_lan,
            } => match self.set_killswitch(enabled, ipv6_block, bypass_lan).await {
                Ok(st) => DaemonResponse::Status(st),
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::UpdateSplitTunnel(cfg) => match self.update_split_tunnel(cfg).await {
                Ok(st) => DaemonResponse::Status(st),
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::ResetAppSockets { pids } => {
                self.reset_app_sockets(&pids);
                DaemonResponse::Ok
            }
            DaemonRequest::VerifyGamingTunnels {
                target_ip,
                priv_key,
                address,
                mtu,
                targets,
                samples,
            } => match self
                .verify_gaming_tunnels(target_ip, priv_key, address, mtu, targets, samples)
                .await
            {
                Ok(res) => DaemonResponse::GamingTunnelsVerified(res),
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::DetectGameServer { aliases } => {
                let exclude_ep = {
                    let guard = self.state.lock().await;
                    guard
                        .status
                        .endpoint
                        .as_deref()
                        .and_then(|ep| ep.split(':').next())
                        .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
                };
                let sock_diag = self.backends.sock_diag.clone();
                let found = tokio::task::spawn_blocking(move || {
                    sock_diag.detect_game_server(&aliases, exclude_ep)
                })
                .await
                .ok()
                .flatten();
                DaemonResponse::GameServerDetected(found)
            }
            DaemonRequest::CancelGamingScan => {
                self.probe_cancelled.store(true, Ordering::SeqCst);
                DaemonResponse::Ok
            }
            DaemonRequest::Shutdown => {
                if let Some(tx) = shutdown_tx {
                    let _ = tx.send(true);
                }
                DaemonResponse::Ok
            }
        }
    }

    async fn cleanup_tunnel_only_locked(&self, iface: &str) {
        let ifindex = self.backends.wg.get_ifindex(iface).await.ok().flatten();
        let _ = self.backends.dns.revert_dns(ifindex).await;
        let _ = self.backends.routing.teardown_routing().await;
        let _ = self.backends.wg.delete_interface(iface).await;
    }

    async fn refresh_telemetry_locked(&self, guard: &mut DaemonInner) {
        let iface_exists = self
            .backends
            .wg
            .get_ifindex(&guard.iface)
            .await
            .ok()
            .flatten()
            .is_some();

        if guard.status.state == TunnelState::Protected && !iface_exists {
            warn!("Interface {} disappeared unexpectedly!", guard.iface);
            self.probe_cancelled.store(true, Ordering::SeqCst);
            self.backends
                .split_watcher
                .update_watch(SplitWatchConfig::inactive());
            guard.probe_fw = None;
            let old_tunnel_ip = parse_ipv4_cidr_host(guard.status.address.as_deref());
            let _ = self.backends.dns.revert_dns(None).await;
            let _ = self.backends.routing.teardown_routing().await;
            guard.clear_tunnel_metadata();
            guard.status.state = if guard.status.killswitch {
                TunnelState::KillswitchLocked
            } else {
                TunnelState::Disconnected
            };
            let _ = self
                .backends
                .firewall
                .apply_firewall(&guard.firewall_spec(false));
            if let Some(old_ip) = old_tunnel_ip {
                let closed = self.backends.sock_diag.reset_tunnel_sockets(old_ip);
                if closed > 0 {
                    info!("Reset {closed} stale tunnel socket(s) after unexpected interface drop ({old_ip})");
                }
            }
            return;
        }

        if guard.status.state == TunnelState::Protected {
            if let Some(tel) = self.backends.wg.read_telemetry(&guard.iface) {
                guard.status.rx_bytes = tel.rx_bytes;
                guard.status.tx_bytes = tel.tx_bytes;
                guard.status.last_handshake_epoch = tel.last_handshake_epoch;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex as StdMutex;
    use futures_util::future::BoxFuture;
    use hadal_core::{PingStats, WanGamingProbe};
    use crate::net::control::ControlBackend;
    use crate::net::dns::DnsBackend;
    use crate::net::firewall::FirewallBackend;
    use crate::net::probe::TunnelProber;
    use crate::net::proc_watcher::NoopSplitWatcher;
    use crate::net::routing::RoutingBackend;
    use crate::net::sock_diag::SockDiagBackend;
    use crate::net::wireguard::{WgTelemetry, WireGuardBackend};

    #[derive(Default)]
    struct FakeWg {
        ifindex: StdMutex<Option<u32>>,
        telemetry: StdMutex<Option<WgTelemetry>>,
        deleted: StdMutex<Vec<String>>,
        fail_apply: AtomicBool,
    }

    impl WireGuardBackend for FakeWg {
        fn ensure_interface<'a>(&'a self, _iface: &'a str, _addr: &'a str, _mtu: u16) -> BoxFuture<'a, Result<u32>> {
            Box::pin(async {
                *self.ifindex.lock().unwrap() = Some(42);
                Ok(42)
            })
        }
        fn delete_interface<'a>(&'a self, iface: &'a str) -> BoxFuture<'a, Result<()>> {
            let iface = iface.to_string();
            Box::pin(async move {
                self.deleted.lock().unwrap().push(iface.clone());
                if iface == "hadal-wg" {
                    *self.ifindex.lock().unwrap() = None;
                }
                Ok(())
            })
        }
        fn get_ifindex<'a>(&'a self, _iface: &'a str) -> BoxFuture<'a, Result<Option<u32>>> {
            Box::pin(async { Ok(*self.ifindex.lock().unwrap()) })
        }
        fn apply_config(&self, _cfg: &WgPeerConfig) -> Result<()> {
            if self.fail_apply.load(Ordering::SeqCst) {
                return Err(HadalError::WireGuard("wg apply failed".into()));
            }
            Ok(())
        }
        fn read_telemetry(&self, _iface: &str) -> Option<WgTelemetry> {
            self.telemetry.lock().unwrap().clone()
        }
    }

    #[derive(Default)]
    struct FakeFirewall {
        applied: StdMutex<Vec<FirewallSpec>>,
        cleared: AtomicUsize,
    }
    impl FirewallBackend for FakeFirewall {
        fn apply_firewall(&self, spec: &FirewallSpec) -> Result<()> {
            self.applied.lock().unwrap().push(spec.clone());
            Ok(())
        }
        fn clear_firewall(&self) -> Result<()> {
            self.cleared.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeRouting {
        configs: StdMutex<Vec<RoutingConfig>>,
        teardowns: AtomicUsize,
    }
    impl RoutingBackend for FakeRouting {
        fn configure_routing<'a>(&'a self, cfg: &'a RoutingConfig) -> BoxFuture<'a, Result<()>> {
            let cfg = cfg.clone();
            Box::pin(async move {
                self.configs.lock().unwrap().push(cfg);
                Ok(())
            })
        }
        fn teardown_routing(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async {
                self.teardowns.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
        fn configure_probe_routing(&self, _ifindex: u32, _dest: Ipv4Addr) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }
        fn teardown_probe_routing(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[derive(Default)]
    struct FakeDns {
        reverted: AtomicUsize,
    }
    impl DnsBackend for FakeDns {
        fn apply_dns<'a>(&'a self, _ifindex: u32, _servers: &'a [Ipv4Addr]) -> BoxFuture<'a, Result<()>> {
            Box::pin(async { Ok(()) })
        }
        fn revert_dns(&self, _ifindex: Option<u32>) -> BoxFuture<'_, Result<()>> {
            Box::pin(async {
                self.reverted.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    #[derive(Default)]
    struct FakeSockDiag;
    impl SockDiagBackend for FakeSockDiag {
        fn reset_app_sockets(&self, pids: &[u32]) -> usize {
            pids.len()
        }
    }

    #[derive(Default)]
    struct FakeControl;
    impl ControlBackend for FakeControl {
        fn http_fetch<'a>(&'a self, _m: &'a str, _u: &'a str, _h: &'a [(String, String)], _b: Option<Vec<u8>>) -> BoxFuture<'a, Result<(u16, Vec<u8>)>> {
            Box::pin(async { Ok((200, Vec::new())) })
        }
        fn prepare_endpoint<'a>(&'a self, _d: &'a str, _p: bool) -> BoxFuture<'a, Result<(String, Option<u16>)>> {
            Box::pin(async { Ok(("192.0.2.1".into(), Some(1492))) })
        }
        fn probe_wan_gaming<'a>(&'a self, _t: &'a str, _d: &'a [String]) -> BoxFuture<'a, Result<WanGamingProbe>> {
            Box::pin(async {
                Ok(WanGamingProbe {
                    resolved_target_ip: None,
                    baseline_direct: None,
                    wan_pmtu: 1492,
                    game_cidrs: Vec::new(),
                    endpoints: Vec::new(),
                })
            })
        }
    }

    #[derive(Default)]
    struct SlowProber {
        delay_ms: u64,
    }
    impl TunnelProber for SlowProber {
        fn measure_icmp_on_iface<'a>(
            &'a self,
            _iface: &'a str,
            target_ip: &'a str,
            _count: u32,
            _fwmark: Option<u32>,
        ) -> BoxFuture<'a, Option<PingStats>> {
            let target = target_ip.to_string();
            let d = self.delay_ms;
            Box::pin(async move {
                if d > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(d)).await;
                }
                Some(PingStats {
                    target,
                    min_ms: 11.0,
                    avg_ms: 12.5,
                    max_ms: 14.0,
                    mdev_ms: 0.7,
                    loss_pct: 0.0,
                })
            })
        }
    }

    fn test_backends(wg: Arc<FakeWg>, fw: Arc<FakeFirewall>, prober: Arc<SlowProber>) -> DaemonBackends {
        DaemonBackends {
            wg,
            firewall: fw,
            routing: Arc::new(FakeRouting::default()),
            dns: Arc::new(FakeDns::default()),
            sock_diag: Arc::new(FakeSockDiag),
            split_watcher: Arc::new(NoopSplitWatcher),
            control: Arc::new(FakeControl),
            prober,
        }
    }

    fn sample_spec(killswitch: bool) -> ConnectSpec {
        ConnectSpec {
            cluster_id: Some("de-fra".into()),
            domain: "de-fra.prod.surfshark.com".into(),
            endpoint_ip: "138.199.19.164".into(),
            endpoint_port: 51820,
            pub_key: "pub".into(),
            priv_key: "priv".into(),
            address: "10.14.0.2/16".into(),
            dns: vec!["1.1.1.1".into()],
            mtu: 1412,
            killswitch,
            ipv6_block: true,
            bypass_lan: true,
            split_mode: SplitMode::Off,
            split_cgroup_paths: vec![],
            split_app_aliases: vec![],
            game_only_cidrs: vec!["3.66.0.0/16".into()],
            location: Some("Frankfurt".into()),
            country: Some("Germany".into()),
        }
    }

    #[tokio::test]
    async fn connect_failure_rolls_back_endpoint_and_keeps_killswitch_locked() {
        let wg = Arc::new(FakeWg::default());
        wg.fail_apply.store(true, Ordering::SeqCst);
        let fw = Arc::new(FakeFirewall::default());
        let ctrl = DaemonController::new("hadal-wg".into(), test_backends(wg, fw.clone(), Arc::new(SlowProber::default())));

        let err = ctrl.connect(sample_spec(true)).await.unwrap_err();
        assert!(err.to_string().contains("wg apply failed"));

        let st = ctrl.status().await;
        assert_eq!(st.state, TunnelState::KillswitchLocked);
        assert!(st.endpoint.is_none());
        assert!(st.game_only_cidrs.is_empty());
        assert!(st.last_error.is_some());

        let last_fw = fw.applied.lock().unwrap().last().cloned().unwrap();
        assert!(!last_fw.tunnel_active);
        assert!(last_fw.endpoint_ip.is_none());
        assert!(last_fw.killswitch);
    }

    #[tokio::test]
    async fn update_split_tunnel_clears_game_only_cidrs_and_disconnect_resets_them() {
        let wg = Arc::new(FakeWg::default());
        let fw = Arc::new(FakeFirewall::default());
        let ctrl = DaemonController::new("hadal-wg".into(), test_backends(wg, fw, Arc::new(SlowProber::default())));

        let st = ctrl.connect(sample_spec(true)).await.unwrap();
        assert_eq!(st.game_only_cidrs, vec!["3.66.0.0/16"]);

        let updated = ctrl
            .update_split_tunnel(SplitTunnelConfig {
                mode: SplitMode::Bypass,
                game_only_cidrs: vec![],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(updated.game_only_cidrs.is_empty());
        assert_eq!(updated.split_mode, SplitMode::Bypass);

        let disc = ctrl.disconnect(false).await.unwrap();
        assert_eq!(disc.state, TunnelState::Disconnected);
        assert!(disc.game_only_cidrs.is_empty());
    }

    #[tokio::test]
    async fn verify_gaming_tunnels_does_not_starve_status_queries() {
        let wg = Arc::new(FakeWg::default());
        let fw = Arc::new(FakeFirewall::default());
        let prober = Arc::new(SlowProber { delay_ms: 80 });
        let ctrl = Arc::new(DaemonController::new("hadal-wg".into(), test_backends(wg.clone(), fw, prober)));

        let probe_ctrl = ctrl.clone();
        let probe_task = tokio::spawn(async move {
            probe_ctrl
                .verify_gaming_tunnels(
                    "1.1.1.1".into(),
                    "priv".into(),
                    "10.14.0.2/16".into(),
                    1412,
                    vec![VerifyTarget {
                        cluster_id: "c1".into(),
                        endpoint_ip: "192.0.2.10".into(),
                        endpoint_port: 51820,
                        pub_key: "pub".into(),
                    }],
                    Some(4),
                )
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        let status_res = tokio::time::timeout(
            std::time::Duration::from_millis(40),
            ctrl.status(),
        )
        .await
        .expect("Status must not block behind VerifyGamingTunnels");
        assert_eq!(status_res.state, TunnelState::Disconnected);

        let verified = probe_task.await.unwrap().unwrap();
        assert_eq!(verified.len(), 1);
        assert!(wg.deleted.lock().unwrap().iter().any(|n| n == PROBE_IFACE));
    }
}
