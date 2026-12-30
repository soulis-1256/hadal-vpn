//! Only probe the current route while signed-in Home is visible.
use std::time::Duration;

use crate::store::{HadalStore, Route as Page};
use gpui::{App, Context, Entity, Task, Window};
use hadal_core::{TunnelState, measure_icmp_stats, measure_icmp_stats_on_iface};

pub(super) const HOST: &str = "1.1.1.1";

#[derive(Clone, Debug, Eq, PartialEq)]
enum Route {
    Direct,
    Tunnel {
        interface: String,
        cluster: Option<String>,
        endpoint: Option<String>,
    },
}

fn route(state: &HadalStore) -> Option<Route> {
    let status = &state.daemon.status;
    if state.logged_in != Some(true)
        || state.current_route() != Page::Home
        || !state.daemon.reachable
        || state.tunnel_busy
    {
        return None;
    }
    match status.state {
        TunnelState::Disconnected => Some(Route::Direct),
        TunnelState::Protected if !status.interface.is_empty() => Some(Route::Tunnel {
            interface: status.interface.clone(),
            cluster: status.cluster_id.clone(),
            endpoint: status.endpoint.clone(),
        }),
        _ => None,
    }
}

#[derive(Default)]
struct Probe {
    latest: Option<(Route, f32)>,
    _poll: Option<Task<()>>,
}

impl Probe {
    fn reading(&self, current: Option<Route>) -> Option<f32> {
        let (path, ms) = self.latest.as_ref()?;
        (Some(path) == current.as_ref()).then_some(*ms)
    }

    fn start(store: Entity<HadalStore>, cx: &mut Context<Self>) -> Self {
        let runtime = store.read(cx).tokio.clone();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let active = store.read_with(cx, |s, _| route(s));
                if let Some(path) = active {
                    let target = path.clone();
                    let sample = runtime
                        .spawn_blocking(move || match target {
                            Route::Direct => measure_icmp_stats(HOST, 1),
                            Route::Tunnel { interface, .. } => {
                                measure_icmp_stats_on_iface(&interface, HOST, 1)
                            }
                        })
                        .await
                        .ok()
                        .flatten()
                        .map(|stats| stats.avg_ms as f32);
                    // Ignore a late reply if the connection changed during the probe.
                    if store.read_with(cx, |s, _| route(s)).as_ref() == Some(&path)
                        && this
                            .update(cx, |probe, cx| {
                                probe.latest = sample.map(|ms| (path, ms));
                                cx.notify();
                            })
                            .is_err()
                    {
                        break;
                    }
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        });
        Self {
            _poll: Some(poll),
            ..Self::default()
        }
    }
}

// The window drops this task when Home leaves the render tree.
pub(super) fn live(store: &Entity<HadalStore>, window: &mut Window, cx: &mut App) -> Option<f32> {
    if let Some(ms) = store.read(cx).demo_live_ping_ms {
        return Some(ms);
    }
    let probe = window.use_keyed_state("home-latency", cx, |_, cx| Probe::start(store.clone(), cx));
    probe.read(cx).reading(route(store.read(cx)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ping_belongs_to_the_current_route_only() {
        let tunnel = |id: &str| Route::Tunnel {
            interface: "wg0".into(),
            cluster: Some(id.into()),
            endpoint: None,
        };
        let probe = Probe {
            latest: Some((tunnel("a"), 12.)),
            _poll: None,
        };
        assert_eq!(probe.reading(Some(tunnel("a"))), Some(12.));
        assert_eq!(probe.reading(Some(tunnel("b"))), None);
        assert_eq!(probe.reading(Some(Route::Direct)), None);
        assert_eq!(probe.reading(None), None);
    }
}
