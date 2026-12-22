use futures_util::future::BoxFuture;
use hadal_core::{
    discover_tunnel_pmtu_on_iface, measure_icmp_stats_on_iface_with_mark, PingStats,
};

/// Interface-bound ICMP prober abstraction for end-to-end gaming tunnel verification
/// and post-connect inner-tunnel PMTU discovery.
pub trait TunnelProber: Send + Sync {
    fn measure_icmp_on_iface<'a>(
        &'a self,
        iface: &'a str,
        target_ip: &'a str,
        count: u32,
        fwmark: Option<u32>,
    ) -> BoxFuture<'a, Option<PingStats>>;

    /// Probe actual end-to-end Path MTU through `iface` (`<= max_mtu`).
    /// Returns `None` if `target_ip` does not reply to ICMP at all (leave MTU unchanged).
    fn discover_pmtu_on_iface<'a>(
        &'a self,
        _iface: &'a str,
        _target_ip: &'a str,
        max_mtu: u16,
    ) -> BoxFuture<'a, Option<u16>> {
        Box::pin(async move { Some(max_mtu) })
    }
}

/// Real ICMP prober executing `ping -I <iface> [-m <mark>]` on a blocking worker thread.
pub struct SystemTunnelProber;

impl TunnelProber for SystemTunnelProber {
    fn measure_icmp_on_iface<'a>(
        &'a self,
        iface: &'a str,
        target_ip: &'a str,
        count: u32,
        fwmark: Option<u32>,
    ) -> BoxFuture<'a, Option<PingStats>> {
        let iface = iface.to_string();
        let target_ip = target_ip.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                measure_icmp_stats_on_iface_with_mark(&iface, &target_ip, count, fwmark)
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn discover_pmtu_on_iface<'a>(
        &'a self,
        iface: &'a str,
        target_ip: &'a str,
        max_mtu: u16,
    ) -> BoxFuture<'a, Option<u16>> {
        let iface = iface.to_string();
        let target_ip = target_ip.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                discover_tunnel_pmtu_on_iface(&iface, &target_ip, max_mtu)
            })
            .await
            .ok()
            .flatten()
        })
    }
}
