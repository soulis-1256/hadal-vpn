# Hadal VPN Architecture

Hadal VPN is a Linux-native WireGuard client for Surfshark accounts split into five Rust crates: a shared core library (`hadal-core`), a GitHub Releases self-updater library (`hadal-update`), a privileged network daemon (`hadald`), a terminal controller (`hadal-cli`), and a native GPU-accelerated desktop tray app (`hadal-gui`).

For concrete constants, IPC message schemas, firewall chain ordering, routing priorities, and file paths, see [SPEC.md](SPEC.md).

---

## 1. Crate Topology

```text
crates/
├── hadal-core/   # Surfshark API & Quick Pair auth, WireGuard key lifecycle, Gaming Mode probing,
│                 # cgroupv2 split-tunnel helpers, config/session stores, Unix-socket IPC schema
├── hadal-update/ # GitHub Releases checker, SHA-256 & ELF archive verifier, atomic rollback applier
├── hadald/       # Privileged systemd daemon: kernel WireGuard, rtnetlink routing, nftables
│                 # killswitch/split/MSS clamping, DNS, process watcher, SOCK_DIAG, apply-update
├── hadal-cli/    # CLI controller over Unix socket (auth, connect, Gaming Mode, split, diagnostics)
└── hadal-gui/    # Native GPUI + gpui-tray desktop popover, offline demo presets, pkexec updater
```

---

## 2. Privilege Separation: Control Plane vs. Data Plane

Only `hadald` runs as `root`. Both `hadal-gui` and `hadal-cli` run as normal unprivileged user processes and communicate with `hadald` over a group-restricted Unix domain socket (`/run/hadald/hadald.sock`, `0660 root:network`).

```text
┌─────────────────────────────┐      ┌──────────────────────────────┐
│  hadal-gui (GPUI Tray App)  │      │  hadal-cli (CLI)             │
│  Unprivileged user process  │      │  Unprivileged user process   │
└──────────────┬──────────────┘      └──────────────┬───────────────┘
               └──────────────────┬─────────────────┘
              Newline-delimited JSON IPC (`/run/hadald/hadald.sock`)
                                  │
                                  ▼
┌───────────────────────────────────────────────────────────────────┐
│                    hadald (root systemd daemon)                   │
│                                                                   │
│  1. WireGuard (`wireguard-control`): kernel `hadal-wg` + fwmark   │
│  2. Routing (`rtnetlink`): policy table 51839 + priority rules    │
│  3. Firewall (`nftables`, `table inet hadal_vpn`):                │
│       - Fail-closed killswitch (persisted across reboots and      │
│         armed `Before=network-pre.target` via `Type=notify`)      │
│       - IPv6 & DNS/DoT leak locks + DHCPv4 client allow           │
│       - `socket cgroupv2` split marking + `nat_post` masquerade   │
│       - Forwarded & host-originated TCP MSS clamping              │
│  4. PMTU Guard: `tcp_mtu_probing=1` + post-connect inner-tunnel   │
│     DF probe, dynamic netlink MTU clamp, and socket reset         │
│  5. DNS: `zbus` -> `systemd-resolved` DoT, or `resolv-conf` mode  │
│  6. Control Proxy (`CONTROL_FWMARK`): WAN probes & API reconnects │
│     while `KillswitchLocked`                                      │
│  7. Process Watcher (`NETLINK_CONNECTOR`) & `NETLINK_SOCK_DIAG`   │
│     (`SOCK_DESTROY`) for <1ms split placement and socket handoff  │
└───────────────────────────────────────────────────────────────────┘
```

### Dependency Injection & In-Memory Testability

- **`hadald` (`DaemonController`)** abstracts OS side effects behind `WireGuardBackend`, `FirewallBackend`, `RoutingBackend`, `DnsBackend`, `SockDiagBackend`, `SplitWatcherBackend`, `ControlBackend`, and `TunnelProber`. State transitions, rollback on partial failure, killswitch persistence, inner-tunnel MTU clamping, and IPC framing are all verified in-memory without root or namespaces. Long-running `VerifyGamingTunnels` probes execute outside the daemon state mutex so status queries and reconnects never block.
- **`hadal-gui` (`AppController`)** abstracts external services behind `AccountApi`, `DaemonBridge`, `SettingsAndSplitBackend`, `TrayUpdater`, `StatusEmitter`, `NotificationTransport`, `SniWatcherChecker`, and `HyprlandTransport` so polling, optimistic toggle synchronization, notifications, and window snapping are unit-tested without a live daemon, compositor, or D-Bus session.

---

## 3. Tunnel Lifecycle, PMTU Protection & Killswitch

1. **Pre-connect preparation:** `hadal-core` / `hadald` resolves the target cluster endpoint and (when Auto PMTU is enabled) probes WAN PMTU via DF ICMP binary search (`WAN PMTU - 80`, clamped `1280..1420`).
2. **Safe connect ordering:** `hadald` brings up `hadal-wg`, sets `net.ipv4.tcp_mtu_probing=1` (RFC 4821 PLPMTUD), installs policy routing (`table 51839`), applies `table inet hadal_vpn` atomically, configures DNS, resets stale pre-existing WAN sockets (`NETLINK_SOCK_DIAG`), and starts the cgroup process watcher. Any step failure rolls back cleanly without leaking traffic when killswitch is enabled.
3. **Post-connect inner-tunnel PMTU auto-clamping:** After `hadal-wg` connects, `hadald` runs an inner-tunnel DF PMTU check against the tunnel DNS servers. If a hidden provider-internal bottleneck exists (e.g., an exit-node backbone hop at MTU 1370 behind a 1492 WAN), `hadald` clamps `hadal-wg`'s link MTU via netlink, refreshes nftables host/forwarded MSS clamping rules (`tunnel_mss_out`, `tunnel_mss_in`, `forward_mss`), and resets any tunnel sockets that raced open at the higher MTU.
4. **Boot-to-shutdown killswitch:** When enabled, `hadald` persists the killswitch policy to `/var/lib/hadald/killswitch.json` (`0600`). On boot, `hadald.service` runs `Before=network-pre.target network.target` with `Type=notify`, arming `KillswitchLocked` before signaling `READY=1`. DHCPv4 client traffic (`udp 68 -> 67`) and `hadald`'s own `CONTROL_FWMARK` HTTPS/ICMP control plane remain allowed so the system gets an IP lease and `hadal-gui` / `hadal-cli` can authenticate and reconnect cleanly.
5. **Abrupt link collapse:** A background netlink link monitor detects unexpected `hadal-wg` disappearance and immediately transitions to `KillswitchLocked` (re-applying fail-closed firewall rules) rather than falling open.

---

## 4. Layer-3 Split Tunneling

Hadal implements Layer-3 split tunneling using Linux `cgroupv2` + `nftables` + `NETLINK_SOCK_DIAG`:

- **Dedicated systemd user slices:** `app-hadal_bypass.slice` (bypass VPN), `app-hadal_vpn.slice` (route only selected apps through VPN), and `app-hadal_default.slice` (re-attach apps removed from split rules), each with a `tracked` leaf cgroup so moved processes stay cleanly isolated from unrelated session scopes.
- **Automatic `<1ms` process placement:** `hadald` monitors `NETLINK_CONNECTOR` (`PROC_EVENT_FORK` / `EXEC` / `EXIT`) and reconciles `ppid` descendant trees (keeping shells, Electron helpers, and Proton/Wine child processes in their parent's split slice).
- **Packet marking & NAT:** `mangle_out` matches `socket cgroupv2` paths and marks packets (`0xca80` bypass or `0xca81` VPN-only), mirrors marks to conntrack (`ct mark`) for return-path `rp_filter` validation in `mangle_in`, and applies `nat_post` masquerading so sockets rerouted across interfaces carry the egress interface's source IP.
- **Instant socket handoff:** When an already-running app is moved into or out of a split slice, `hadald` calls `NETLINK_SOCK_DIAG` (`SOCK_DESTROY`) on that app's PIDs so active TCP/UDP/QUIC flows re-establish immediately on the new path.
- **Game-Only CIDR routing:** Optionally restricts WireGuard routing in `table 51839` exclusively to the detected game match server `/24` prefixes while keeping all other traffic direct.

---

## 5. Dynamic Gaming Boost

1. **Live match server auto-detection (`DetectGameServer`):** When scanning from `hadal-gui`, `hadald` inspects the selected game's running PIDs (native executables, Wine/Proton `.exe` command lines + companion `wineserver` processes, and 15-char Linux `comm` names) via `NETLINK_SOCK_DIAG` and `/proc/net/nf_conntrack` to identify the active match server IP and port automatically. If the cloud match host drops ICMP, `hadal-core` tests at most one WireGuard tunnel to confirm unreachability and immediately switches to the nearest pingable probe in the same datacenter while reusing Stage-1 WAN probes and keeping the real match `/24` for Game-Only Split.
2. **Global physical discovery:** Excludes `static` and `virtual` (geo-spoofed) Surfshark clusters, widens the geographic corridor to 20 candidate clusters with `ipwho.is` coordinate fallback for large-country suburbs, routes WAN baseline / DoH / endpoint probes through `hadald`'s `CONTROL_FWMARK` when `Protected` or `KillswitchLocked`, and uses globally balanced `edns_client_subnet`-sharded DoH queries to expose rotating backend hosting pools behind nearby Surfshark domains.
3. **2-pass WireGuard verification with live progress & instant cancel:** Measures actual end-to-end RTT, jitter (`mdev`), and packet loss through an ephemeral `hadal-probe` WireGuard interface (or side-by-side across the active tunnel + isolated `hadal-probe` while already connected) in small progress-reporting batches. Pressing **Cancel Scan** flips the local `ScanControl` flag and sends `DaemonRequest::CancelGamingScan` to abort active probing cleanly and tear down `hadal-probe` without disturbing any live VPN connection.
4. **Direct-vs-VPN comparison & safe auto-connect:** Compares **Direct (No VPN)** as a calm neutral baseline against the best VPN route (yellow/teal when VPN improves latency, pink/red when slower). When Direct beats every VPN relay, `Scan & Connect` stops without connecting; if the user is already on VPN, the action row offers **Disconnect VPN** (prompting if Killswitch is armed), otherwise a full-width **Rescan** while keeping candidate rows clickable.

---

## 6. Self-Updating (`hadal-update` + `pkexec`)

1. **Unprivileged check & staging:** `hadal-gui` checks GitHub Releases on launch and daily (when enabled in **Settings → Updates**), never sending Surfshark credentials or VPN state. On **Install**, it downloads the release `.tar.gz` and `SHA256SUMS` into a `0700` temp directory and verifies the digest plus x86-64 ELF headers for all three binaries (`hadal-cli`, `hadal-gui`, `hadald`) before requesting privilege elevation.
2. **Elevated atomic swap (`pkexec hadald apply-update`):** Only `/usr/local/bin` (`install.sh`) installs allow in-place self-updates; system-packaged `/usr/bin` installs display a release notification and link to GitHub Releases. The elevated `hadald apply-update` subcommand copies the archive to a root-owned `0600` temp file while re-computing SHA-256 (preventing TOCTOU tampering), extracts all three verified binaries alongside `.previous` hard-link backups (rolling back on partial failure), and schedules a non-blocking `hadald.service` restart.
3. **Seamless session handoff:** Before restarting, `hadal-gui` writes a short-lived `pending_update_reconnect.json` marker if a tunnel was `Protected`; the restarted `hadal-gui` consumes it on startup and automatically reconnects to the previous node once `hadald` is ready.

---

## 7. Desktop UI (`hadal-gui`)

- **Pure Rust GPUI popover (`396×560`):** Built with `gpui-pre`, `gpui-component`, and `gpui-tray` (no WebKit, no Electron, no JS runtime). Bundles Barlow Condensed, Plus Jakarta Sans, JetBrains Mono, Lucide SVG icons, country flags, and the Hadal squid brand mark.
- **Dual skins, live theming & dynamic tray icon:** Ships two switchable skins — **Slipstream** (default; chamfered dark palette with vertical navigation rail) and **Material Expressive** (supports Dark and Light palettes) — plus live Dux Shell / Matugen sync (`~/.cache/dms/dms-colors.json`, polled at 1 Hz; hidden in Settings when absent and off). System tray rendering (`StatusNotifierItem` / `DBusMenu` via `gpui-tray`) dynamically tints the Hadal squid SVG from the active theme and status color (`Protected`, `Connecting`, `KillswitchLocked`, `Disconnected`) with deferred `StatusNotifierWatcher` boot-race registration.
- **Navigation, scrolling & confirmations:** Single-window route stack (`Home`, `Gaming`, `Settings`, `SplitTunnel`, `AddApp`, `About`). Forward navigation (`open_route`) resets the destination view's `RetainedScroll` handle and spring generation epoch so new screens always open at the top, while back navigation (`pop_route`) restores the parent screen's exact scroll position. Scrollable panes include custom draggable scrollbars and middle-click auto-scrolling with top/bottom boundary indicators; network-policy changes (Killswitch toggle/unlock, Split Tunneling mode switches, and disconnecting while Killswitch is armed) prompt for confirmation.
- **Compositor integration & CI screenshots:** On Hyprland 0.55+, runtime `hyprctl eval` Lua rules float, enforce fixed window size, remove borders/titlebars, and anchor the popover next to the tray click coordinates, falling back automatically to `hyprctl --batch` (`windowrulev2`) on older Hyprland releases; other Wayland compositors fall back cleanly to `LayerShell`. Offline `--screenshot-demo <preset>` fixtures power headless Sway + `grim` + Mesa Lavapipe README screenshot generation in GitHub Actions.

---

## 8. Automated Testing

- **Tier 1 (Unprivileged Unit, DI & Syntax Tests):** Exercises auth/JWT refresh, WireGuard key lifecycle, live game-server auto-detection, Gaming Mode tournament math, split-tunnel cgroup parsing, `hadald` state machine/rollback/PMTU clamping via mock backends, real `nft -c` syntax validation inside `unshare -Urn`, Dux/Matugen parsing, scroll navigation semantics, and `hadal-gui` controller/tray/Hyprland orchestration.
- **Tier 2 (Real-Kernel Netns E2E):** `cargo test -p hadald --test netns_e2e -- --nocapture` runs [scripts/netns_harness.py](../scripts/netns_harness.py) across isolated `srv` and `cli` namespaces connected by `veth` with a live kernel WireGuard peer, DNS server, HTTP echo server, and `AF_PACKET` wire sniffer. It verifies 8 real-kernel invariants with **0 leaks**:
  1. End-to-end WireGuard tunneling, handshake verification, and `tcp_mtu_probing=1`
  2. DNS leak lock (rogue ISP UDP/53 blocked)
  3. IPv6 leak lock
  4. `cgroupv2` Layer-3 split-tunnel bypass
  5. Live running-PID cgroup move + `ResetAppSockets` handoff without breaking VPN traffic
  6. Live connected `VerifyGamingTunnels` across active tunnel + ephemeral `hadal-probe`
  7. Abrupt tunnel collapse → `KillswitchLocked` drop → clean reconnect
  8. Silent inner-tunnel PMTU bottleneck (`MTU=1370`) auto-clamp and oversized TCP POST recovery
