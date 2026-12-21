use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::Duration;

use hadal_core::split_tunnel::{
    find_game_process_pids, find_matching_pids_by_aliases, list_proc_snapshots, ProcessSnapshot,
};
use hadal_core::DetectedGameServer;
use ipnet::Ipv4Net;
use tracing::{debug, info};

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const SOCK_DESTROY: u16 = 21;

const NLMSG_HDRLEN: usize = 16;
const INET_DIAG_SOCKID_LEN: usize = 48;
const INET_DIAG_REQ_V2_LEN: usize = 56;
const INET_DIAG_MSG_LEN: usize = 72;

// Linux kernel TCP/UDP socket states (`include/net/tcp_states.h`)
const TCP_ESTABLISHED: u8 = 1;
const TCP_SYN_SENT: u8 = 2;
const TCP_SYN_RECV: u8 = 3;
const TCP_CLOSE: u8 = 7; // Kernel uses TCP_CLOSE (7) for unconnected (UNCONN) UDP sockets

const TCP_ACTIVE_STATES: u32 = (1 << TCP_ESTABLISHED) | (1 << TCP_SYN_SENT) | (1 << TCP_SYN_RECV);
const UDP_TARGET_STATES: u32 = (1 << TCP_ESTABLISHED) | (1 << TCP_CLOSE);

/// Scope for resetting pre-existing WAN sockets that become blackholed when a tunnel activates.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WanResetFilter {
    /// Active WireGuard client IPv4 (sockets already bound to this IP are untouched).
    pub tunnel_ip: Option<Ipv4Addr>,
    /// Active WireGuard peer endpoint (UDP sockets to this peer are never touched).
    pub endpoint_ip: Option<Ipv4Addr>,
    pub endpoint_port: u16,
    /// Whether to also reset global IPv6 flows (true when `ipv6_block` or `killswitch` is active).
    pub include_ipv6: bool,
    /// Relative cgroupv2 paths whose PIDs bypass the VPN and must not be reset.
    pub exclude_cgroup_paths: Vec<String>,
    /// App aliases (plus descendants) bypassing the VPN so they are excluded even before `proc_watcher` moves them.
    pub exclude_app_aliases: Vec<String>,
    /// When non-empty (`game_only_cidrs` mode), only reset sockets whose destination IP falls inside these CIDRs.
    pub only_dest_cidrs: Vec<Ipv4Net>,
}

/// Abstraction over `NETLINK_SOCK_DIAG` socket handoff across split-tunnel and tunnel lifecycle transitions.
pub trait SockDiagBackend: Send + Sync {
    fn reset_app_sockets(&self, pids: &[u32]) -> usize;

    /// Abort active TCP/UDP sockets bound to a torn-down or switched WireGuard tunnel IPv4
    /// so apps receive an immediate `ECONNRESET` instead of hanging until `tcp_retries2`.
    fn reset_tunnel_sockets(&self, _tunnel_ip: Ipv4Addr) -> usize {
        0
    }

    /// Abort pre-existing non-bypassed public-WAN sockets bound to the physical NIC after
    /// bringing up a WireGuard tunnel so apps immediately reconnect through the tunnel.
    fn reset_stale_wan_sockets(&self, _filter: &WanResetFilter) -> usize {
        0
    }

    /// Inspect live WAN game server sockets owned by running processes matching `aliases`.
    fn detect_game_server(
        &self,
        _aliases: &[String],
        _exclude_endpoint: Option<Ipv4Addr>,
    ) -> Option<DetectedGameServer> {
        None
    }
}

/// Real kernel `NETLINK_SOCK_DIAG` (`SOCK_DESTROY`) backend.
pub struct NetlinkSockDiag;

impl SockDiagBackend for NetlinkSockDiag {
    fn reset_app_sockets(&self, pids: &[u32]) -> usize {
        reset_app_sockets(pids)
    }

    fn reset_tunnel_sockets(&self, tunnel_ip: Ipv4Addr) -> usize {
        reset_tunnel_sockets(tunnel_ip)
    }

    fn reset_stale_wan_sockets(&self, filter: &WanResetFilter) -> usize {
        reset_stale_wan_sockets(filter)
    }

    fn detect_game_server(
        &self,
        aliases: &[String],
        exclude_endpoint: Option<Ipv4Addr>,
    ) -> Option<DetectedGameServer> {
        detect_game_server_live(aliases, exclude_endpoint)
    }
}

#[derive(Debug, Clone)]
struct DiagTarget {
    family: u8,
    protocol: u8,
    state: u8,
    sockid: [u8; INET_DIAG_SOCKID_LEN],
}

fn align_nlmsg(len: usize) -> usize {
    (len + 3) & !3
}

fn collect_pid_socket_inodes(pids: &[u32]) -> HashSet<u64> {
    let mut inodes = HashSet::new();
    for pid in pids {
        let fd_dir = format!("/proc/{pid}/fd");
        let Ok(entries) = std::fs::read_dir(&fd_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(link) = std::fs::read_link(entry.path()) {
                let s = link.to_string_lossy();
                if let Some(num) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    if let Ok(ino) = num.parse::<u64>() {
                        if ino != 0 {
                            inodes.insert(ino);
                        }
                    }
                }
            }
        }
    }
    inodes
}

fn extract_ipv4_from_diag(family: u8, addr: &[u8; 16]) -> Option<Ipv4Addr> {
    match family as i32 {
        libc::AF_INET => Some(Ipv4Addr::new(addr[0], addr[1], addr[2], addr[3])),
        libc::AF_INET6 => Ipv6Addr::from(*addr).to_ipv4_mapped(),
        _ => None,
    }
}

fn is_non_wan_ipv4(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    let is_cgnat = oct[0] == 100 && (oct[1] & 0b1100_0000) == 64;
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || is_cgnat
}

fn is_non_wan_diag_addr(family: u8, addr: &[u8; 16]) -> bool {
    match family as i32 {
        libc::AF_INET => is_non_wan_ipv4(Ipv4Addr::new(addr[0], addr[1], addr[2], addr[3])),
        libc::AF_INET6 => {
            let v6 = Ipv6Addr::from(*addr);
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_non_wan_ipv4(v4);
            }
            let seg0 = v6.segments()[0];
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            v6.is_unspecified() || v6.is_loopback() || v6.is_multicast() || is_link_local || is_ula
        }
        _ => true,
    }
}

fn collect_cgroup_tree_pids(dir: &Path, out: &mut HashSet<u32>) {
    if let Ok(raw) = std::fs::read_to_string(dir.join("cgroup.procs")) {
        for line in raw.lines() {
            if let Ok(pid) = line.trim().parse::<u32>() {
                if pid > 1 {
                    out.insert(pid);
                }
            }
        }
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_cgroup_tree_pids(&path, out);
        }
    }
}

fn collect_excluded_inodes(filter: &WanResetFilter) -> HashSet<u64> {
    let self_pid = std::process::id();
    let mut pids = HashSet::from([self_pid]);

    for cg in &filter.exclude_cgroup_paths {
        let trimmed = cg.trim().trim_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let dir = Path::new("/sys/fs/cgroup").join(trimmed);
        if dir.is_dir() {
            collect_cgroup_tree_pids(&dir, &mut pids);
        }
    }

    if !filter.exclude_app_aliases.is_empty() {
        let procs = list_proc_snapshots();
        for pid in find_matching_pids_by_aliases(&procs, &filter.exclude_app_aliases, self_pid) {
            pids.insert(pid);
        }
    }

    let pid_list: Vec<u32> = pids.into_iter().collect();
    collect_pid_socket_inodes(&pid_list)
}

/// Inspect a kernel `inet_diag_msg` payload (`>= 72` bytes) and return a destroy target
/// if it is bound to the torn-down/switched WireGuard `tunnel_ip`.
fn parse_tunnel_ip_target(msg: &[u8], protocol: u8, tunnel_ip: Ipv4Addr) -> Option<DiagTarget> {
    if msg.len() < INET_DIAG_MSG_LEN {
        return None;
    }

    let family = msg[0];
    let state = msg[1];
    let sockid: [u8; INET_DIAG_SOCKID_LEN] = msg[4..52].try_into().ok()?;
    let sport = u16::from_be_bytes([sockid[0], sockid[1]]);
    let dport = u16::from_be_bytes([sockid[2], sockid[3]]);
    let src: [u8; 16] = sockid[4..20].try_into().ok()?;
    let dst: [u8; 16] = sockid[20..36].try_into().ok()?;

    if extract_ipv4_from_diag(family, &src) != Some(tunnel_ip) {
        return None;
    }
    if is_loopback_diag_addr(family, &dst) {
        return None;
    }

    match protocol as i32 {
        libc::IPPROTO_TCP => {
            if !matches!(state, TCP_ESTABLISHED | TCP_SYN_SENT | TCP_SYN_RECV)
                || sport == 0
                || dport == 0
            {
                return None;
            }
        }
        libc::IPPROTO_UDP => {
            if state == TCP_ESTABLISHED {
                if sport == 0 || dport == 0 {
                    return None;
                }
            } else if state == TCP_CLOSE && dport == 0 {
                if sport == 0 {
                    return None;
                }
            } else {
                return None;
            }
        }
        _ => return None,
    }

    Some(DiagTarget {
        family,
        protocol,
        state,
        sockid,
    })
}

/// Inspect a kernel `inet_diag_msg` payload (`>= 72` bytes) and return a destroy target
/// if it is a pre-existing non-bypassed public-WAN flow that will be blackholed by the tunnel.
fn parse_stale_wan_target(
    msg: &[u8],
    protocol: u8,
    filter: &WanResetFilter,
    excluded_inodes: &HashSet<u64>,
) -> Option<DiagTarget> {
    if msg.len() < INET_DIAG_MSG_LEN {
        return None;
    }

    let family = msg[0];
    let state = msg[1];
    let inode = u32::from_ne_bytes(msg[68..72].try_into().ok()?) as u64;
    if inode != 0 && excluded_inodes.contains(&inode) {
        return None;
    }

    let sockid: [u8; INET_DIAG_SOCKID_LEN] = msg[4..52].try_into().ok()?;
    let sport = u16::from_be_bytes([sockid[0], sockid[1]]);
    let dport = u16::from_be_bytes([sockid[2], sockid[3]]);
    let src: [u8; 16] = sockid[4..20].try_into().ok()?;
    let dst: [u8; 16] = sockid[20..36].try_into().ok()?;

    if sport == 0 || dport == 0 {
        return None;
    }
    if is_loopback_diag_addr(family, &src) || is_non_wan_diag_addr(family, &dst) {
        return None;
    }

    match protocol as i32 {
        libc::IPPROTO_TCP => {
            if !matches!(state, TCP_ESTABLISHED | TCP_SYN_SENT | TCP_SYN_RECV) {
                return None;
            }
        }
        libc::IPPROTO_UDP => {
            // Only destroy connected UDP flows (preserve system UNCONN listeners like DNS/Tailscale).
            if state != TCP_ESTABLISHED {
                return None;
            }
            if filter.endpoint_ip.is_some()
                && extract_ipv4_from_diag(family, &dst) == filter.endpoint_ip
                && dport == filter.endpoint_port
            {
                return None;
            }
        }
        _ => return None,
    }

    if filter.tunnel_ip.is_some() && extract_ipv4_from_diag(family, &src) == filter.tunnel_ip {
        return None;
    }

    let dst_v4 = extract_ipv4_from_diag(family, &dst);
    if !filter.only_dest_cidrs.is_empty() {
        let v4 = dst_v4?;
        if !filter.only_dest_cidrs.iter().any(|cidr| cidr.contains(&v4)) {
            return None;
        }
    } else if family as i32 == libc::AF_INET6 && dst_v4.is_none() && !filter.include_ipv6 {
        return None;
    }

    Some(DiagTarget {
        family,
        protocol,
        state,
        sockid,
    })
}

fn is_loopback_diag_addr(family: u8, addr: &[u8; 16]) -> bool {
    match family as i32 {
        libc::AF_INET => Ipv4Addr::new(addr[0], addr[1], addr[2], addr[3]).is_loopback(),
        libc::AF_INET6 => {
            let v6 = Ipv6Addr::from(*addr);
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        _ => false,
    }
}

/// Inspect a kernel `inet_diag_msg` payload (`>= 72` bytes) and return a destroy target
/// if it belongs to `inodes` and is an eligible WAN flow.
fn parse_diag_target(msg: &[u8], protocol: u8, inodes: &HashSet<u64>) -> Option<DiagTarget> {
    if msg.len() < INET_DIAG_MSG_LEN {
        return None;
    }

    let family = msg[0];
    let state = msg[1];
    let inode = u32::from_ne_bytes(msg[68..72].try_into().ok()?) as u64;
    if inode == 0 || !inodes.contains(&inode) {
        return None;
    }

    let sockid: [u8; INET_DIAG_SOCKID_LEN] = msg[4..52].try_into().ok()?;
    let sport = u16::from_be_bytes([sockid[0], sockid[1]]);
    let dport = u16::from_be_bytes([sockid[2], sockid[3]]);
    let src: [u8; 16] = sockid[4..20].try_into().ok()?;
    let dst: [u8; 16] = sockid[20..36].try_into().ok()?;

    if is_loopback_diag_addr(family, &src) || is_loopback_diag_addr(family, &dst) {
        return None;
    }

    match protocol as i32 {
        libc::IPPROTO_TCP => {
            if !matches!(state, TCP_ESTABLISHED | TCP_SYN_SENT | TCP_SYN_RECV)
                || sport == 0
                || dport == 0
            {
                return None;
            }
        }
        libc::IPPROTO_UDP => {
            if state == TCP_ESTABLISHED {
                if sport == 0 || dport == 0 {
                    return None;
                }
            } else if state == TCP_CLOSE && dport == 0 {
                // Keep well-known control/discovery ports intact while resetting QUIC/game flows
                if sport == 0 || matches!(sport, 53 | 67 | 68 | 123 | 546 | 547 | 5353 | 5355) {
                    return None;
                }
            } else {
                return None;
            }
        }
        _ => return None,
    }

    Some(DiagTarget {
        family,
        protocol,
        state,
        sockid,
    })
}

fn build_diag_packet(
    msg_type: u16,
    flags: u16,
    seq: u32,
    family: u8,
    protocol: u8,
    states: u32,
    sockid: &[u8; INET_DIAG_SOCKID_LEN],
) -> [u8; NLMSG_HDRLEN + INET_DIAG_REQ_V2_LEN] {
    let total_len = (NLMSG_HDRLEN + INET_DIAG_REQ_V2_LEN) as u32;
    let mut pkt = [0u8; NLMSG_HDRLEN + INET_DIAG_REQ_V2_LEN];

    pkt[0..4].copy_from_slice(&total_len.to_ne_bytes());
    pkt[4..6].copy_from_slice(&msg_type.to_ne_bytes());
    pkt[6..8].copy_from_slice(&flags.to_ne_bytes());
    pkt[8..12].copy_from_slice(&seq.to_ne_bytes());

    let req = &mut pkt[NLMSG_HDRLEN..];
    req[0] = family;
    req[1] = protocol;
    req[2] = 0;
    req[3] = 0;
    req[4..8].copy_from_slice(&states.to_ne_bytes());
    req[8..56].copy_from_slice(sockid);
    pkt
}

fn open_sock_diag() -> io::Result<OwnedFd> {
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    let tv = libc::timeval {
        tv_sec: 2,
        tv_usec: 0,
    };
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    Ok(fd)
}

fn nl_send_all(fd: &OwnedFd, buf: &[u8]) -> io::Result<()> {
    loop {
        let rc = unsafe { libc::send(fd.as_raw_fd(), buf.as_ptr().cast(), buf.len(), 0) };
        if rc >= 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn nl_recv(fd: &OwnedFd, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        let rc = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if rc >= 0 {
            return Ok(rc as usize);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn dump_sockets_with<F>(
    fd: &OwnedFd,
    seq: &mut u32,
    family: u8,
    protocol: u8,
    states: u32,
    mut matcher: F,
    out: &mut Vec<DiagTarget>,
) -> io::Result<()>
where
    F: FnMut(&[u8], u8) -> Option<DiagTarget>,
{
    *seq += 1;
    let empty_id = [0u8; INET_DIAG_SOCKID_LEN];
    let req = build_diag_packet(
        SOCK_DIAG_BY_FAMILY,
        (libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16,
        *seq,
        family,
        protocol,
        states,
        &empty_id,
    );
    nl_send_all(fd, &req)?;

    let mut recv_buf = vec![0u8; 65536];
    loop {
        let n = nl_recv(fd, &mut recv_buf)?;
        if n == 0 {
            break;
        }
        let mut off = 0usize;
        let mut done = false;
        while off + NLMSG_HDRLEN <= n {
            let mlen = u32::from_ne_bytes(recv_buf[off..off + 4].try_into().unwrap()) as usize;
            let mtype = u16::from_ne_bytes(recv_buf[off + 4..off + 6].try_into().unwrap());
            if mlen < NLMSG_HDRLEN || off + mlen > n {
                break;
            }
            if mtype == libc::NLMSG_DONE as u16 {
                done = true;
                break;
            }
            if mtype == libc::NLMSG_ERROR as u16 {
                return Ok(());
            }
            if mtype == SOCK_DIAG_BY_FAMILY {
                let payload = &recv_buf[off + NLMSG_HDRLEN..off + mlen];
                if let Some(target) = matcher(payload, protocol) {
                    out.push(target);
                }
            }
            off += align_nlmsg(mlen);
        }
        if done {
            break;
        }
    }
    Ok(())
}

fn destroy_target(fd: &OwnedFd, seq: &mut u32, target: &DiagTarget) -> bool {
    *seq += 1;
    let req = build_diag_packet(
        SOCK_DESTROY,
        (libc::NLM_F_REQUEST | libc::NLM_F_ACK) as u16,
        *seq,
        target.family,
        target.protocol,
        1u32 << target.state,
        &target.sockid,
    );
    if nl_send_all(fd, &req).is_err() {
        return false;
    }

    let mut ack = [0u8; 4096];
    let Ok(n) = nl_recv(fd, &mut ack) else {
        return false;
    };
    if n < NLMSG_HDRLEN + 4 {
        return false;
    }
    let mtype = u16::from_ne_bytes(ack[4..6].try_into().unwrap());
    if mtype != libc::NLMSG_ERROR as u16 {
        return false;
    }
    let err = i32::from_ne_bytes(ack[NLMSG_HDRLEN..NLMSG_HDRLEN + 4].try_into().unwrap());
    err == 0
}

/// Abort pre-existing WAN TCP/UDP sockets (IPv4, IPv6, and unconnected QUIC/HTTP3 sockets)
/// owned by PIDs that just migrated across split-tunnel cgroups, using kernel `NETLINK_SOCK_DIAG`
/// (`SOCK_DESTROY` with exact 64-bit socket cookies) in-process.
pub fn reset_app_sockets(pids: &[u32]) -> usize {
    if pids.is_empty() {
        return 0;
    }
    let inodes = collect_pid_socket_inodes(pids);
    if inodes.is_empty() {
        return 0;
    }

    let Ok(fd) = open_sock_diag() else {
        return 0;
    };

    let mut seq = 0u32;
    let mut targets = Vec::new();
    for (family, protocol, states) in [
        (libc::AF_INET as u8, libc::IPPROTO_TCP as u8, TCP_ACTIVE_STATES),
        (libc::AF_INET6 as u8, libc::IPPROTO_TCP as u8, TCP_ACTIVE_STATES),
        (libc::AF_INET as u8, libc::IPPROTO_UDP as u8, UDP_TARGET_STATES),
        (libc::AF_INET6 as u8, libc::IPPROTO_UDP as u8, UDP_TARGET_STATES),
    ] {
        let _ = dump_sockets_with(
            &fd,
            &mut seq,
            family,
            protocol,
            states,
            |payload, proto| parse_diag_target(payload, proto, &inodes),
            &mut targets,
        );
    }

    targets
        .iter()
        .filter(|target| destroy_target(&fd, &mut seq, target))
        .count()
}

/// Abort all active TCP/UDP sockets bound to `tunnel_ip` (including IPv4-mapped IPv6 sockets)
/// when tearing down or switching a WireGuard tunnel so apps immediately reconnect instead of
/// stalling on half-open zombie connections.
pub fn reset_tunnel_sockets(tunnel_ip: Ipv4Addr) -> usize {
    let Ok(fd) = open_sock_diag() else {
        return 0;
    };

    let mut seq = 0u32;
    let mut targets = Vec::new();
    for (family, protocol, states) in [
        (libc::AF_INET as u8, libc::IPPROTO_TCP as u8, TCP_ACTIVE_STATES),
        (libc::AF_INET6 as u8, libc::IPPROTO_TCP as u8, TCP_ACTIVE_STATES),
        (libc::AF_INET as u8, libc::IPPROTO_UDP as u8, UDP_TARGET_STATES),
        (libc::AF_INET6 as u8, libc::IPPROTO_UDP as u8, UDP_TARGET_STATES),
    ] {
        let _ = dump_sockets_with(
            &fd,
            &mut seq,
            family,
            protocol,
            states,
            |payload, proto| parse_tunnel_ip_target(payload, proto, tunnel_ip),
            &mut targets,
        );
    }

    targets
        .iter()
        .filter(|target| destroy_target(&fd, &mut seq, target))
        .count()
}

/// Abort pre-existing non-bypassed public-WAN sockets bound to the physical NIC after a WireGuard
/// tunnel activates, preserving loopback, LAN/Tailscale, WireGuard peer, `hadald`, and split-bypass apps.
pub fn reset_stale_wan_sockets(filter: &WanResetFilter) -> usize {
    let excluded_inodes = collect_excluded_inodes(filter);
    let Ok(fd) = open_sock_diag() else {
        return 0;
    };

    let mut seq = 0u32;
    let mut targets = Vec::new();
    for (family, protocol, states) in [
        (libc::AF_INET as u8, libc::IPPROTO_TCP as u8, TCP_ACTIVE_STATES),
        (libc::AF_INET6 as u8, libc::IPPROTO_TCP as u8, TCP_ACTIVE_STATES),
        (
            libc::AF_INET as u8,
            libc::IPPROTO_UDP as u8,
            1u32 << TCP_ESTABLISHED,
        ),
        (
            libc::AF_INET6 as u8,
            libc::IPPROTO_UDP as u8,
            1u32 << TCP_ESTABLISHED,
        ),
    ] {
        let _ = dump_sockets_with(
            &fd,
            &mut seq,
            family,
            protocol,
            states,
            |payload, proto| parse_stale_wan_target(payload, proto, filter, &excluded_inodes),
            &mut targets,
        );
    }

    targets
        .iter()
        .filter(|target| destroy_target(&fd, &mut seq, target))
        .count()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedGameEndpoint {
    remote_ip: Ipv4Addr,
    remote_port: u16,
    is_udp: bool,
    assured: bool,
    pid: u32,
    process_name: String,
    packets: u64,
    packet_delta: u64,
    timeout_secs: u64,
}

fn is_wineserver_proc(p: &ProcessSnapshot) -> bool {
    p.name.eq_ignore_ascii_case("wineserver")
        || p.exe
            .as_deref()
            .and_then(|e| e.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("wineserver"))
}

fn looks_like_wine_game(p: &ProcessSnapshot) -> bool {
    p.cmd.iter().any(|tok| {
        let lower = tok.to_lowercase();
        lower.ends_with(".exe")
            || lower.contains(":\\")
            || lower.contains("proton")
            || lower.contains("wine")
    }) || p.exe.as_deref().is_some_and(|e| {
        let s = e.to_string_lossy().to_lowercase();
        s.contains("wine") || s.contains("proton")
    })
}

fn read_wine_prefixes(proc_root: &Path, pid: u32) -> Vec<String> {
    let Ok(bytes) = std::fs::read(proc_root.join(pid.to_string()).join("environ")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in bytes.split(|&b| b == 0) {
        let s = String::from_utf8_lossy(entry);
        if let Some(val) = s
            .strip_prefix("WINEPREFIX=")
            .or_else(|| s.strip_prefix("STEAM_COMPAT_DATA_PATH="))
        {
            let norm = val.trim().trim_end_matches('/').to_string();
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

fn read_app_cgroup(proc_root: &Path, pid: u32) -> Option<String> {
    let raw = std::fs::read_to_string(proc_root.join(pid.to_string()).join("cgroup")).ok()?;
    for line in raw.lines() {
        let path = line.split_once("::").map(|(_, p)| p).unwrap_or(line).trim();
        if path.is_empty() || path == "/" || path.ends_with("/init.scope") {
            continue;
        }
        if path.ends_with(".scope") || path.contains("/app-") {
            return Some(path.to_string());
        }
    }
    None
}

/// Wine/Proton routes Winsock TCP & UDP socket file descriptors through the prefix's
/// `wineserver` daemon rather than holding them persistently on the `.exe` PID itself.
/// Resolve the exact `wineserver` PID(s) sharing the matched game's `WINEPREFIX`,
/// `STEAM_COMPAT_DATA_PATH`, or systemd app scope so live socket detection works seamlessly
/// under Proton, GE-Proton, Lutris, Heroic, and Wine.
fn collect_wine_companion_pids(
    proc_root: &Path,
    procs: &[ProcessSnapshot],
    game_pids: &[u32],
) -> Vec<u32> {
    let wineservers: Vec<u32> = procs
        .iter()
        .filter(|p| is_wineserver_proc(p))
        .map(|p| p.pid)
        .collect();
    if wineservers.is_empty() || game_pids.is_empty() {
        return Vec::new();
    }

    let game_pid_set: HashSet<u32> = game_pids.iter().copied().collect();
    let mut game_prefixes: HashSet<String> = HashSet::new();
    let mut game_cgroups: HashSet<String> = HashSet::new();
    let mut has_wine_game = false;

    for proc_info in procs.iter().filter(|p| game_pid_set.contains(&p.pid)) {
        if looks_like_wine_game(proc_info) {
            has_wine_game = true;
        }
        for pref in read_wine_prefixes(proc_root, proc_info.pid) {
            has_wine_game = true;
            game_prefixes.insert(pref);
        }
        if let Some(cg) = read_app_cgroup(proc_root, proc_info.pid) {
            game_cgroups.insert(cg);
        }
    }

    let mut matched = Vec::new();
    for &ws_pid in &wineservers {
        let ws_prefixes = read_wine_prefixes(proc_root, ws_pid);
        let prefix_match = ws_prefixes.iter().any(|p| game_prefixes.contains(p));
        let cgroup_match = read_app_cgroup(proc_root, ws_pid)
            .is_some_and(|cg| game_cgroups.contains(&cg));
        if prefix_match || cgroup_match {
            matched.push(ws_pid);
        }
    }

    // Fallback when a custom Wine wrapper strips WINEPREFIX/cgroup but only one wineserver exists.
    if matched.is_empty() && has_wine_game && wineservers.len() == 1 {
        matched.push(wineservers[0]);
    }

    matched.sort_unstable();
    matched.dedup();
    matched
}

fn friendly_game_process_name(procs: &[ProcessSnapshot], game_pids: &[u32]) -> Option<String> {
    let game_set: HashSet<u32> = game_pids.iter().copied().collect();
    let mut candidates: Vec<(u8, String)> = Vec::new();
    for p in procs.iter().filter(|p| game_set.contains(&p.pid)) {
        let cmd_base = p
            .cmd
            .first()
            .and_then(|s| s.rsplit(['/', '\\']).next())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let label = cmd_base.unwrap_or(p.name.as_str()).to_string();
        let lower = label.to_lowercase();
        let rank = if lower.contains("crashreport") || lower.contains("bootstrap") {
            0
        } else if lower.contains("launcher") || lower.contains("_eac") {
            1
        } else {
            2
        };
        candidates.push((rank, label));
    }
    candidates
        .into_iter()
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, label)| label)
}

fn is_ignored_game_port(is_udp: bool, port: u16) -> bool {
    if port == 0 || matches!(port, 53 | 67 | 68 | 123 | 5353 | 5355) {
        return true;
    }
    // Ignore pure HTTP/HTTPS launcher/store/telemetry TCP sockets so idling in a lobby never
    // impersonates an active match server.
    if !is_udp && matches!(port, 80 | 443 | 8080 | 8443) {
        return true;
    }
    false
}

fn collect_inode_owners(
    pids: &[u32],
    proc_names: &HashMap<u32, String>,
) -> HashMap<u64, (u32, String)> {
    let mut owners = HashMap::new();
    for &pid in pids {
        let fd_dir = format!("/proc/{pid}/fd");
        let Ok(entries) = std::fs::read_dir(&fd_dir) else {
            continue;
        };
        let pname = proc_names
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| format!("pid-{pid}"));
        for entry in entries.flatten() {
            if let Ok(link) = std::fs::read_link(entry.path()) {
                let s = link.to_string_lossy();
                if let Some(num) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    if let Ok(ino) = num.parse::<u64>() {
                        if ino != 0 {
                            owners.entry(ino).or_insert_with(|| (pid, pname.clone()));
                        }
                    }
                }
            }
        }
    }
    owners
}

/// Parse `/proc/net/nf_conntrack` IPv4 UDP lines matching any locally bound `watched_sports`
/// belonging to the target game's PIDs.
fn parse_nf_conntrack_udp_flows(
    raw: &str,
    watched_sports: &HashMap<u16, (u32, String)>,
    exclude_endpoint: Option<Ipv4Addr>,
) -> Vec<ObservedGameEndpoint> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 8 {
            continue;
        }
        if tokens[0] != "ipv4" || tokens[2] != "udp" {
            continue;
        }

        let assured = tokens.contains(&"[ASSURED]");
        let timeout_secs = tokens[4].parse::<u64>().unwrap_or(0);
        let mut dst_ip: Option<Ipv4Addr> = None;
        let mut sport: Option<u16> = None;
        let mut dport: Option<u16> = None;
        let mut orig_packets: u64 = 0;
        let mut seen_src_count = 0usize;

        for tok in &tokens[4..] {
            if tok.starts_with("src=") {
                seen_src_count += 1;
                if seen_src_count >= 2 {
                    break; // Stop before the reply tuple
                }
            } else if let Some(val) = tok.strip_prefix("dst=") {
                if dst_ip.is_none() {
                    dst_ip = val.parse::<Ipv4Addr>().ok();
                }
            } else if let Some(val) = tok.strip_prefix("sport=") {
                if sport.is_none() {
                    sport = val.parse::<u16>().ok();
                }
            } else if let Some(val) = tok.strip_prefix("dport=") {
                if dport.is_none() {
                    dport = val.parse::<u16>().ok();
                }
            } else if let Some(val) = tok.strip_prefix("packets=") {
                if orig_packets == 0 {
                    orig_packets = val.parse::<u64>().unwrap_or(0);
                }
            }
        }

        let (Some(sp), Some(dp), Some(dip)) = (sport, dport, dst_ip) else {
            continue;
        };
        let Some((pid, pname)) = watched_sports.get(&sp) else {
            continue;
        };
        if is_non_wan_ipv4(dip) || exclude_endpoint == Some(dip) || is_ignored_game_port(true, dp)
        {
            continue;
        }

        out.push(ObservedGameEndpoint {
            remote_ip: dip,
            remote_port: dp,
            is_udp: true,
            assured,
            pid: *pid,
            process_name: pname.clone(),
            packets: orig_packets,
            packet_delta: 0,
            timeout_secs,
        });
    }
    out
}

/// Rank observed live game server endpoints, preferring active non-HTTP/STUN UDP match sockets
/// (especially flows transmitting packets right now), followed by dedicated non-HTTP TCP sockets.
fn rank_detected_game_endpoints(candidates: &[ObservedGameEndpoint]) -> Option<DetectedGameServer> {
    if candidates.is_empty() {
        return None;
    }

    let score = |c: &ObservedGameEndpoint| -> (u8, u64, u8, u64, u64, u8) {
        let is_quic_or_stun = c.is_udp && matches!(c.remote_port, 80 | 443 | 3478 | 3479 | 19302);
        let tier = if c.is_udp && !is_quic_or_stun {
            3 // Real UDP match server (e.g. UE4/UE5, Source, Apex, PUBG, DBD, WoT)
        } else if !c.is_udp {
            2 // Dedicated game TCP server (e.g. FFXIV, MMO world servers)
        } else {
            1 // UDP 443 / STUN fallback
        };
        let assured_rank = u8::from(c.assured);
        let high_port = u8::from(c.remote_port >= 1024);
        (
            tier,
            c.packet_delta,
            assured_rank,
            c.packets,
            c.timeout_secs,
            high_port,
        )
    };

    let best = candidates.iter().max_by(|a, b| score(a).cmp(&score(b)))?;
    Some(DetectedGameServer {
        remote_ip: best.remote_ip.to_string(),
        remote_port: best.remote_port,
        protocol: if best.is_udp { "udp" } else { "tcp" }.to_string(),
        matched_pid: best.pid,
        process_name: best.process_name.clone(),
        packets: best.packets,
    })
}

fn inspect_diag_for_game(
    msg: &[u8],
    protocol: u8,
    owners: &HashMap<u64, (u32, String)>,
    exclude_endpoint: Option<Ipv4Addr>,
    direct_out: &mut Vec<ObservedGameEndpoint>,
    unconn_udp_sports: &mut HashMap<u16, (u32, String)>,
) {
    if msg.len() < INET_DIAG_MSG_LEN {
        return;
    }
    let family = msg[0];
    let state = msg[1];
    let inode = u32::from_ne_bytes(msg[68..72].try_into().unwrap()) as u64;
    let Some((pid, pname)) = owners.get(&inode) else {
        return;
    };

    let Ok(sockid): Result<[u8; INET_DIAG_SOCKID_LEN], _> = msg[4..52].try_into() else {
        return;
    };
    let sport = u16::from_be_bytes([sockid[0], sockid[1]]);
    let dport = u16::from_be_bytes([sockid[2], sockid[3]]);
    let dst: [u8; 16] = sockid[20..36].try_into().unwrap();
    let is_udp = protocol as i32 == libc::IPPROTO_UDP;

    if is_udp && state == TCP_CLOSE && dport == 0 {
        if sport != 0 && !matches!(sport, 53 | 67 | 68 | 123 | 5353 | 5355) {
            unconn_udp_sports
                .entry(sport)
                .or_insert_with(|| (*pid, pname.clone()));
        }
        return;
    }

    if state != TCP_ESTABLISHED || dport == 0 {
        return;
    }
    let Some(dst_v4) = extract_ipv4_from_diag(family, &dst) else {
        return;
    };
    if is_non_wan_ipv4(dst_v4)
        || exclude_endpoint == Some(dst_v4)
        || is_ignored_game_port(is_udp, dport)
    {
        return;
    }

    direct_out.push(ObservedGameEndpoint {
        remote_ip: dst_v4,
        remote_port: dport,
        is_udp,
        assured: true,
        pid: *pid,
        process_name: pname.clone(),
        packets: 0,
        packet_delta: 0,
        timeout_secs: 0,
    });
}

/// Detect the active live game server remote IP/port for processes matching `aliases`.
/// Inspects connected TCP/UDP sockets via `NETLINK_SOCK_DIAG` and resolves unconnected
/// `sendto()` UDP game sockets via `/proc/net/nf_conntrack`, including companion
/// `wineserver` daemons for Wine/Proton games.
pub fn detect_game_server_live(
    aliases: &[String],
    exclude_endpoint: Option<Ipv4Addr>,
) -> Option<DetectedGameServer> {
    if aliases.is_empty() {
        return None;
    }

    let procs = list_proc_snapshots();
    let game_pids = find_game_process_pids(&procs, aliases, std::process::id());
    if game_pids.is_empty() {
        debug!("detect_game_server: no running processes matched aliases {aliases:?}");
        return None;
    }

    let wine_companions = collect_wine_companion_pids(Path::new("/proc"), &procs, &game_pids);
    let friendly_name = friendly_game_process_name(&procs, &game_pids);

    let mut all_pids = game_pids.clone();
    for &ws_pid in &wine_companions {
        if !all_pids.contains(&ws_pid) {
            all_pids.push(ws_pid);
        }
    }

    let mut proc_names: HashMap<u32, String> =
        procs.into_iter().map(|p| (p.pid, p.name)).collect();
    if let Some(ref game_label) = friendly_name {
        for &ws_pid in &wine_companions {
            proc_names.insert(ws_pid, game_label.clone());
        }
        // Also replace generic engine thread names (e.g. Unreal's `GameThread`) with the exe name.
        for &gp in &game_pids {
            if proc_names
                .get(&gp)
                .is_some_and(|n| n.eq_ignore_ascii_case("gamethread"))
            {
                proc_names.insert(gp, game_label.clone());
            }
        }
    }

    let owners = collect_inode_owners(&all_pids, &proc_names);
    if owners.is_empty() {
        debug!(
            "detect_game_server: matched PIDs {game_pids:?} (wine companions {wine_companions:?}) have no open sockets"
        );
        return None;
    }

    let fd = open_sock_diag().ok()?;
    let mut seq = 0u32;
    let mut candidates = Vec::new();
    let mut unconn_udp_sports = HashMap::new();
    let mut dummy_targets = Vec::new();

    for (family, protocol, states) in [
        (libc::AF_INET as u8, libc::IPPROTO_UDP as u8, UDP_TARGET_STATES),
        (libc::AF_INET6 as u8, libc::IPPROTO_UDP as u8, UDP_TARGET_STATES),
        (
            libc::AF_INET as u8,
            libc::IPPROTO_TCP as u8,
            1u32 << TCP_ESTABLISHED,
        ),
        (
            libc::AF_INET6 as u8,
            libc::IPPROTO_TCP as u8,
            1u32 << TCP_ESTABLISHED,
        ),
    ] {
        let _ = dump_sockets_with(
            &fd,
            &mut seq,
            family,
            protocol,
            states,
            |payload, proto| {
                inspect_diag_for_game(
                    payload,
                    proto,
                    &owners,
                    exclude_endpoint,
                    &mut candidates,
                    &mut unconn_udp_sports,
                );
                None
            },
            &mut dummy_targets,
        );
    }

    if !unconn_udp_sports.is_empty() {
        if let Ok(raw1) = std::fs::read_to_string("/proc/net/nf_conntrack") {
            let mut flows1 =
                parse_nf_conntrack_udp_flows(&raw1, &unconn_udp_sports, exclude_endpoint);
            if flows1.len() > 1 && flows1.iter().any(|f| f.packets > 0) {
                std::thread::sleep(Duration::from_millis(220));
                if let Ok(raw2) = std::fs::read_to_string("/proc/net/nf_conntrack") {
                    let flows2 =
                        parse_nf_conntrack_udp_flows(&raw2, &unconn_udp_sports, exclude_endpoint);
                    let p1_by_key: HashMap<(Ipv4Addr, u16), u64> = flows1
                        .iter()
                        .map(|f| ((f.remote_ip, f.remote_port), f.packets))
                        .collect();
                    flows1 = flows2
                        .into_iter()
                        .map(|mut f| {
                            let prev = p1_by_key
                                .get(&(f.remote_ip, f.remote_port))
                                .copied()
                                .unwrap_or(f.packets);
                            f.packet_delta = f.packets.saturating_sub(prev);
                            f
                        })
                        .collect();
                }
            }
            candidates.extend(flows1);
        }
    }

    let best = rank_detected_game_endpoints(&candidates);
    if let Some(ref det) = best {
        info!(
            "detect_game_server: matched {}:{} ({}) via {} (pid {}, game_pids={:?}, wine={:?}, watched_udp_ports={})",
            det.remote_ip,
            det.remote_port,
            det.protocol,
            det.process_name,
            det.matched_pid,
            game_pids,
            wine_companions,
            unconn_udp_sports.len()
        );
    } else {
        info!(
            "detect_game_server: no active match endpoint found (game_pids={:?}, wine={:?}, watched_udp_ports={:?})",
            game_pids,
            wine_companions,
            unconn_udp_sports.keys().collect::<Vec<_>>()
        );
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeDiagMsg {
        family: u8,
        state: u8,
        sport: u16,
        dport: u16,
        src: [u8; 16],
        dst: [u8; 16],
        cookie: [u32; 2],
        inode: u32,
    }

    impl FakeDiagMsg {
        fn encode(&self) -> [u8; INET_DIAG_MSG_LEN] {
            let mut msg = [0u8; INET_DIAG_MSG_LEN];
            msg[0] = self.family;
            msg[1] = self.state;
            msg[4..6].copy_from_slice(&self.sport.to_be_bytes());
            msg[6..8].copy_from_slice(&self.dport.to_be_bytes());
            msg[8..24].copy_from_slice(&self.src);
            msg[24..40].copy_from_slice(&self.dst);
            msg[44..48].copy_from_slice(&self.cookie[0].to_ne_bytes());
            msg[48..52].copy_from_slice(&self.cookie[1].to_ne_bytes());
            msg[68..72].copy_from_slice(&self.inode.to_ne_bytes());
            msg
        }
    }

    fn v4_slot(ip: Ipv4Addr) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[..4].copy_from_slice(&ip.octets());
        b
    }

    #[test]
    fn filters_and_extracts_tcp_ipv6_and_unconnected_quic_cookies() {
        let inodes = HashSet::from([101u64, 102, 103, 104, 105, 106]);

        let tcp4 = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 51800,
            dport: 443,
            src: v4_slot(Ipv4Addr::new(10, 14, 0, 2)),
            dst: v4_slot(Ipv4Addr::new(142, 251, 155, 119)),
            cookie: [0xdead_beef, 0x1234_5678],
            inode: 101,
        }
        .encode();
        let t1 = parse_diag_target(&tcp4, libc::IPPROTO_TCP as u8, &inodes)
            .expect("IPv4 TCP matched");
        assert_eq!(t1.family, libc::AF_INET as u8);
        assert_eq!(&t1.sockid[40..44], &0xdead_beefu32.to_ne_bytes());

        let src6 = "2a02:85f:eca4:6101:7a7d:e135:b9b6:1b6f"
            .parse::<Ipv6Addr>()
            .unwrap()
            .octets();
        let dst6 = "2a04:4e42:4d::347".parse::<Ipv6Addr>().unwrap().octets();
        let tcp6 = FakeDiagMsg {
            family: libc::AF_INET6 as u8,
            state: TCP_ESTABLISHED,
            sport: 36612,
            dport: 443,
            src: src6,
            dst: dst6,
            cookie: [11, 22],
            inode: 102,
        }
        .encode();
        assert!(parse_diag_target(&tcp6, libc::IPPROTO_TCP as u8, &inodes).is_some());

        let udp_unconn = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_CLOSE,
            sport: 33489,
            dport: 0,
            src: [0; 16],
            dst: [0; 16],
            cookie: [0x40, 0],
            inode: 103,
        }
        .encode();
        let t3 = parse_diag_target(&udp_unconn, libc::IPPROTO_UDP as u8, &inodes)
            .expect("HTTP/3 UNCONN UDP matched");
        assert_eq!(t3.state, TCP_CLOSE);

        let lo_v4 = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 40000,
            dport: 1234,
            src: v4_slot(Ipv4Addr::LOCALHOST),
            dst: v4_slot(Ipv4Addr::LOCALHOST),
            cookie: [1, 1],
            inode: 104,
        }
        .encode();
        assert!(parse_diag_target(&lo_v4, libc::IPPROTO_TCP as u8, &inodes).is_none());

        let mapped_lo = Ipv4Addr::LOCALHOST.to_ipv6_mapped().octets();
        let lo_v6_mapped = FakeDiagMsg {
            family: libc::AF_INET6 as u8,
            state: TCP_ESTABLISHED,
            sport: 40001,
            dport: 1234,
            src: mapped_lo,
            dst: mapped_lo,
            cookie: [2, 2],
            inode: 105,
        }
        .encode();
        assert!(parse_diag_target(&lo_v6_mapped, libc::IPPROTO_TCP as u8, &inodes).is_none());

        let mdns = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_CLOSE,
            sport: 5353,
            dport: 0,
            src: [0; 16],
            dst: [0; 16],
            cookie: [3, 3],
            inode: 106,
        }
        .encode();
        assert!(parse_diag_target(&mdns, libc::IPPROTO_UDP as u8, &inodes).is_none());
    }

    #[test]
    fn tunnel_ip_filter_targets_only_sockets_bound_to_tunnel_ipv4() {
        let tunnel_ip = Ipv4Addr::new(10, 14, 0, 2);

        let wg_tcp = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 44120,
            dport: 443,
            src: v4_slot(tunnel_ip),
            dst: v4_slot(Ipv4Addr::new(142, 251, 155, 119)),
            cookie: [1, 2],
            inode: 201,
        }
        .encode();
        assert!(parse_tunnel_ip_target(&wg_tcp, libc::IPPROTO_TCP as u8, tunnel_ip).is_some());

        let wg_v6_mapped = FakeDiagMsg {
            family: libc::AF_INET6 as u8,
            state: TCP_ESTABLISHED,
            sport: 44121,
            dport: 443,
            src: tunnel_ip.to_ipv6_mapped().octets(),
            dst: Ipv4Addr::new(142, 251, 155, 119).to_ipv6_mapped().octets(),
            cookie: [3, 4],
            inode: 202,
        }
        .encode();
        assert!(
            parse_tunnel_ip_target(&wg_v6_mapped, libc::IPPROTO_TCP as u8, tunnel_ip).is_some()
        );

        let lan_tcp = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 51000,
            dport: 443,
            src: v4_slot(Ipv4Addr::new(192, 168, 2, 15)),
            dst: v4_slot(Ipv4Addr::new(142, 251, 155, 119)),
            cookie: [5, 6],
            inode: 203,
        }
        .encode();
        assert!(parse_tunnel_ip_target(&lan_tcp, libc::IPPROTO_TCP as u8, tunnel_ip).is_none());

        let unconn_any = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_CLOSE,
            sport: 41641,
            dport: 0,
            src: [0; 16],
            dst: [0; 16],
            cookie: [7, 8],
            inode: 204,
        }
        .encode();
        assert!(parse_tunnel_ip_target(&unconn_any, libc::IPPROTO_UDP as u8, tunnel_ip).is_none());
    }

    #[test]
    fn stale_wan_filter_resets_public_flows_while_preserving_lan_bypass_and_wg_peer() {
        let filter = WanResetFilter {
            tunnel_ip: Some(Ipv4Addr::new(10, 14, 0, 2)),
            endpoint_ip: Some(Ipv4Addr::new(89, 187, 168, 239)),
            endpoint_port: 51820,
            include_ipv6: true,
            exclude_cgroup_paths: vec![],
            exclude_app_aliases: vec![],
            only_dest_cidrs: vec![],
        };
        let excluded = HashSet::from([302u64]);

        // Pre-connect WAN TCP flow on LAN IP -> MUST reset
        let stale_wan = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 52000,
            dport: 443,
            src: v4_slot(Ipv4Addr::new(192, 168, 2, 15)),
            dst: v4_slot(Ipv4Addr::new(142, 251, 155, 119)),
            cookie: [10, 11],
            inode: 301,
        }
        .encode();
        assert!(
            parse_stale_wan_target(&stale_wan, libc::IPPROTO_TCP as u8, &filter, &excluded)
                .is_some()
        );

        // Bypassed app (inode in excluded) -> MUST preserve
        let bypassed = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 52001,
            dport: 443,
            src: v4_slot(Ipv4Addr::new(192, 168, 2, 15)),
            dst: v4_slot(Ipv4Addr::new(162, 159, 136, 234)),
            cookie: [12, 13],
            inode: 302,
        }
        .encode();
        assert!(
            parse_stale_wan_target(&bypassed, libc::IPPROTO_TCP as u8, &filter, &excluded)
                .is_none()
        );

        // Already on tunnel IP -> MUST preserve
        let already_vpn = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 52002,
            dport: 443,
            src: v4_slot(Ipv4Addr::new(10, 14, 0, 2)),
            dst: v4_slot(Ipv4Addr::new(142, 251, 155, 119)),
            cookie: [14, 15],
            inode: 303,
        }
        .encode();
        assert!(
            parse_stale_wan_target(&already_vpn, libc::IPPROTO_TCP as u8, &filter, &excluded)
                .is_none()
        );

        // LAN / Tailscale CGNAT destinations -> MUST preserve
        let tailscale_dst = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 52003,
            dport: 22,
            src: v4_slot(Ipv4Addr::new(100, 115, 3, 7)),
            dst: v4_slot(Ipv4Addr::new(100, 99, 10, 5)),
            cookie: [16, 17],
            inode: 304,
        }
        .encode();
        assert!(
            parse_stale_wan_target(&tailscale_dst, libc::IPPROTO_TCP as u8, &filter, &excluded)
                .is_none()
        );

        // WireGuard peer UDP socket -> MUST preserve
        let wg_peer = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 51820,
            dport: 51820,
            src: v4_slot(Ipv4Addr::new(192, 168, 2, 15)),
            dst: v4_slot(Ipv4Addr::new(89, 187, 168, 239)),
            cookie: [18, 19],
            inode: 305,
        }
        .encode();
        assert!(
            parse_stale_wan_target(&wg_peer, libc::IPPROTO_UDP as u8, &filter, &excluded).is_none()
        );

        // Global IPv6 TCP socket when include_ipv6=true -> MUST reset; Tailscale ULA fd7a:: -> preserve
        let global_v6 = FakeDiagMsg {
            family: libc::AF_INET6 as u8,
            state: TCP_ESTABLISHED,
            sport: 52004,
            dport: 443,
            src: "2a02:85f:ecbf:f001::15".parse::<Ipv6Addr>().unwrap().octets(),
            dst: "2606:4700:4700::1111".parse::<Ipv6Addr>().unwrap().octets(),
            cookie: [20, 21],
            inode: 306,
        }
        .encode();
        assert!(
            parse_stale_wan_target(&global_v6, libc::IPPROTO_TCP as u8, &filter, &excluded)
                .is_some()
        );

        let ula_v6 = FakeDiagMsg {
            family: libc::AF_INET6 as u8,
            state: TCP_ESTABLISHED,
            sport: 52005,
            dport: 443,
            src: "fd7a:115c:a1e0::1".parse::<Ipv6Addr>().unwrap().octets(),
            dst: "fd7a:115c:a1e0::2".parse::<Ipv6Addr>().unwrap().octets(),
            cookie: [22, 23],
            inode: 307,
        }
        .encode();
        assert!(
            parse_stale_wan_target(&ula_v6, libc::IPPROTO_TCP as u8, &filter, &excluded).is_none()
        );

        // Game-only CIDR scoping -> only matching CIDRs reset
        let game_filter = WanResetFilter {
            only_dest_cidrs: vec!["3.66.0.0/16".parse().unwrap()],
            ..filter
        };
        assert!(parse_stale_wan_target(
            &stale_wan,
            libc::IPPROTO_TCP as u8,
            &game_filter,
            &excluded
        )
        .is_none());
        let game_flow = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 52006,
            dport: 443,
            src: v4_slot(Ipv4Addr::new(192, 168, 2, 15)),
            dst: v4_slot(Ipv4Addr::new(3, 66, 90, 12)),
            cookie: [24, 25],
            inode: 308,
        }
        .encode();
        assert!(parse_stale_wan_target(
            &game_flow,
            libc::IPPROTO_TCP as u8,
            &game_filter,
            &excluded
        )
        .is_some());
    }

    #[test]
    fn parses_nf_conntrack_udp_and_ranks_live_match_server() {
        let conntrack = "\
ipv4     2 udp      17 179 src=192.168.1.20 dst=18.197.42.10 sport=54321 dport=9052 packets=840 bytes=120000 src=18.197.42.10 dst=192.168.1.20 sport=9052 dport=54321 packets=820 bytes=140000 [ASSURED] mark=0 zone=0 use=2
ipv4     2 udp      17 28 src=192.168.1.20 dst=142.250.74.46 sport=54321 dport=443 packets=12 bytes=2400 src=142.250.74.46 dst=192.168.1.20 sport=443 dport=54321 packets=10 bytes=1800 [ASSURED] mark=0 zone=0 use=2
ipv4     2 udp      17 29 src=192.168.1.20 dst=89.187.168.239 sport=54321 dport=51820 packets=5000 bytes=900000 src=89.187.168.239 dst=192.168.1.20 sport=51820 dport=54321 [ASSURED] mark=0 zone=0 use=2
ipv4     2 udp      17 29 src=192.168.1.20 dst=192.168.1.1 sport=54321 dport=53 packets=4 bytes=300 src=192.168.1.1 dst=192.168.1.20 sport=53 dport=54321 [ASSURED] mark=0 zone=0 use=2
";
        let mut watched = HashMap::new();
        watched.insert(54321u16, (7777u32, "FortniteClient-".to_string()));
        let wg_peer = Some(Ipv4Addr::new(89, 187, 168, 239));

        let flows = parse_nf_conntrack_udp_flows(conntrack, &watched, wg_peer);
        assert_eq!(flows.len(), 2);
        let best = rank_detected_game_endpoints(&flows).expect("should pick live game server");
        assert_eq!(best.remote_ip, "18.197.42.10");
        assert_eq!(best.remote_port, 9052);
        assert_eq!(best.protocol, "udp");
        assert_eq!(best.matched_pid, 7777);
    }

    #[test]
    fn diag_game_inspector_ignores_https_lobby_and_keeps_dedicated_tcp_game_server() {
        let mut owners = HashMap::new();
        owners.insert(901u64, (5555u32, "ffxiv_dx11.exe".to_string()));
        owners.insert(902u64, (5555u32, "ffxiv_dx11.exe".to_string()));

        let https_lobby = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 51111,
            dport: 443,
            src: v4_slot(Ipv4Addr::new(192, 168, 1, 20)),
            dst: v4_slot(Ipv4Addr::new(104, 18, 12, 5)),
            cookie: [1, 2],
            inode: 901,
        }
        .encode();
        let ffxiv_world = FakeDiagMsg {
            family: libc::AF_INET as u8,
            state: TCP_ESTABLISHED,
            sport: 51112,
            dport: 55021,
            src: v4_slot(Ipv4Addr::new(192, 168, 1, 20)),
            dst: v4_slot(Ipv4Addr::new(195, 82, 50, 49)),
            cookie: [3, 4],
            inode: 902,
        }
        .encode();

        let mut direct = Vec::new();
        let mut unconn = HashMap::new();
        inspect_diag_for_game(
            &https_lobby,
            libc::IPPROTO_TCP as u8,
            &owners,
            None,
            &mut direct,
            &mut unconn,
        );
        inspect_diag_for_game(
            &ffxiv_world,
            libc::IPPROTO_TCP as u8,
            &owners,
            None,
            &mut direct,
            &mut unconn,
        );
        assert_eq!(direct.len(), 1);
        let best = rank_detected_game_endpoints(&direct).expect("should pick ffxiv world server");
        assert_eq!(best.remote_ip, "195.82.50.49");
        assert_eq!(best.remote_port, 55021);
        assert_eq!(best.protocol, "tcp");
    }

    #[test]
    fn resolves_companion_wineserver_via_proton_compat_path_and_prefers_active_timeout() {
        let root = std::env::temp_dir().join(format!(
            "hadald-wine-companion-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // Simulate Proton Fortnite + its prefix wineserver + an unrelated second wineserver
        for (pid, env_bytes, cg) in [
            (
                1001u32,
                b"STEAM_COMPAT_DATA_PATH=/home/u/compatdata/Fortnite\0".as_slice(),
                "0::/user.slice/app.slice/app-epic-123.scope\n",
            ),
            (
                1002u32,
                b"STEAM_COMPAT_DATA_PATH=/home/u/compatdata/Fortnite\0".as_slice(),
                "0::/user.slice/app.slice/app-epic-123.scope\n",
            ),
            (
                2001u32,
                b"WINEPREFIX=/home/u/other-prefix\0".as_slice(),
                "0::/user.slice/app.slice/app-other-999.scope\n",
            ),
        ] {
            let dir = root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("environ"), env_bytes).unwrap();
            std::fs::write(dir.join("cgroup"), cg).unwrap();
        }

        let procs = vec![
            ProcessSnapshot {
                pid: 1001,
                ppid: Some(1),
                name: "wineserver".into(),
                exe: Some(std::path::PathBuf::from("/opt/GE-Proton/files/bin/wineserver")),
                cmd: vec!["/opt/GE-Proton/files/bin/wineserver".into()],
                is_thread: false,
            },
            ProcessSnapshot {
                pid: 1002,
                ppid: Some(1000),
                name: "GameThread".into(),
                exe: None,
                cmd: vec![r"Z:\Games\Fortnite\Binaries\Win64\FortniteClient-Win64-Shipping.exe".into()],
                is_thread: false,
            },
            ProcessSnapshot {
                pid: 2001,
                ppid: Some(1),
                name: "wineserver".into(),
                exe: Some(std::path::PathBuf::from("/usr/bin/wineserver")),
                cmd: vec!["/usr/bin/wineserver".into()],
                is_thread: false,
            },
        ];

        let companions = collect_wine_companion_pids(&root, &procs, &[1002]);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(companions, vec![1001]);
        assert_eq!(
            friendly_game_process_name(&procs, &[1002]).as_deref(),
            Some("FortniteClient-Win64-Shipping.exe")
        );

        // When nf_conntrack_acct=0 (no packets= field), higher active timeout wins among [ASSURED] UDP flows.
        let conntrack = "\
ipv4     2 udp      17 24 src=192.168.2.15 dst=52.20.1.1 sport=38265 dport=9001 src=52.20.1.1 dst=192.168.2.15 sport=9001 dport=38265 [ASSURED] mark=0 zone=0 use=2
ipv4     2 udp      17 179 src=192.168.2.15 dst=18.198.45.12 sport=43356 dport=9052 src=18.198.45.12 dst=192.168.2.15 sport=9052 dport=43356 [ASSURED] mark=0 zone=0 use=2
";
        let mut watched = HashMap::new();
        watched.insert(38265u16, (1001u32, "FortniteClient-Win64-Shipping.exe".into()));
        watched.insert(43356u16, (1001u32, "FortniteClient-Win64-Shipping.exe".into()));
        let flows = parse_nf_conntrack_udp_flows(conntrack, &watched, None);
        let best = rank_detected_game_endpoints(&flows).expect("active flow");
        assert_eq!(best.remote_ip, "18.198.45.12");
        assert_eq!(best.remote_port, 9052);
    }
}
