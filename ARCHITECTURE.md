# Hadal VPN Architecture (Linux Flagship)

Hadal VPN is an open-source, Linux-native Surfshark WireGuard client built around a **privileged Rust daemon (`hadald`)**, a **Surfshark API & probing core (`hadal-core`)**, a **terminal controller (`hadal-cli`)**, and a **native GPU-accelerated GPUI desktop tray popover (`hadal-gui`)**.

> **Scope:** Linux-only (`systemd`, kernel WireGuard, `nftables`, `rtnetlink`, `cgroupv2`).

---

## 1. Crate Topology

```text
crates/
├── hadal-core/   # Surfshark API client/auth, cluster & DoH probing, Gaming Mode, IPC schema, cgroupv2 helpers
├── hadald/       # Privileged systemd daemon: kernel WireGuard, rtnetlink routing, nftables killswitch/split, DNS
├── hadal-cli/    # CLI controller talking to hadald over Unix socket (auth, Gaming Mode, split tunneling, install info)
└── hadal-gui/    # Native GPUI + gpui-tray popover talking to hadald over Unix socket
```

---

## 2. Control Plane vs. Data Plane

```text
┌─────────────────────────────┐      ┌──────────────────────────────┐
│  hadal-gui (GPUI Tray)      │      │  hadal-cli (CLI)             │
│  Unprivileged user process  │      │  Unprivileged user process   │
└──────────────┬──────────────┘      └──────────────┬───────────────┘
               └──────────────────┬─────────────────┘
                      Unix Socket IPC (`/run/hadald/hadald.sock`, 0660 root:network)
                                  │
                                  ▼
┌───────────────────────────────────────────────────────────────────┐
│                    hadald (root systemd daemon)                   │
│                                                                   │
│  1. WireGuard (wireguard-control): kernel `hadal-wg` + fwmark     │
│  2. Routing (rtnetlink): table 51839 + priority policy rules      │
│  3. Firewall (nftables `table inet hadal_vpn`):                   │
│       - Airtight Killswitch (`policy drop` outside `hadal-wg`,    │
│         persisted to `/var/lib/hadald/killswitch.json` and armed  │
│         `Before=network-pre.target` via `Type=notify` `READY=1`)  │
│       - DHCPv4 Client Allow (`udp 68 -> 67`) even without LAN     │
│       - IPv6 Leak Lock (rejects non-loopback IPv6 on WAN)         │
│       - DNS Leak Lock (drops non-tunnel UDP/TCP 53 & DoT 853)     │
│       - Split Tunneling (`socket cgroupv2` -> `0xca80` / `0xca81`)│
│       - Forward TCP MSS Clamping (Docker/VM bridges -> `hadal-wg`)│
│  4. DNS (`zbus` -> `systemd-resolved` DoT, or `--dns-mode         │
│     resolv-conf` for isolated netns testing)                      │
│  5. Control Proxy (`CONTROL_FWMARK = 0xca6d`) for WAN probes     │
│     and API reconnects under `KillswitchLocked`                   │
│  6. Process Watcher (`NETLINK_CONNECTOR` `PROC_EVENT_EXEC`/`FORK`)│
│     & `NETLINK_SOCK_DIAG` (`SOCK_DESTROY`) for `<1ms` split       │
│     placement and instant stale-socket reset on tunnel transitions│
└───────────────────────────────────────────────────────────────────┘
```

### Daemon & Backend Dependency Injection
* **`hadald` (`DaemonController`)**: Injects `WireGuardBackend`, `FirewallBackend`, `RoutingBackend`, `DnsBackend`, `SockDiagBackend`, `SplitWatcherBackend`, `ControlBackend`, and `TunnelProber` traits so connect/rollback, killswitch locking, split-tunnel handoff, and IPC framing run deterministically in-memory without root or netns. `VerifyGamingTunnels` executes outside the state mutex so status queries and reconnects never stall.
* **`hadal-gui` (`AppController`)**: Injects `AccountApi`, `DaemonBridge`, `SettingsAndSplitBackend`, `TrayUpdater`, `StatusEmitter`, `NotificationTransport`, `SniWatcherChecker`, and `HyprlandTransport` traits so command orchestration, polling, notifications, and Hyprland popover snapping are unit-testable without a live daemon, compositor, or D-Bus session.

### Surfshark Client Engine (`hadal-core`)
* Sends honest client identification (`User-Agent: hadal-vpn/<version>`) and standard device headers (`x-device-id`, `x-device-type: desktop`, `x-device-platform: linux`, `x-device-version`).
* Handles 6-char Quick Pair authorization (`/v1/account/authorization/create` + `/v1/auth/remote`), proactive/401 JWT refresh (`POST /v1/auth/renew`), `/v5/server/clusters/all`, and persistent single-keypair WireGuard registration (`~/.config/hadal-vpn/wg_key.json` via `/v1/account/users/public-keys`, hourly `/validate` self-healing, expiry rotation, and `DELETE` cleanup on rotation/logout) without touching user passwords or other account keys.

---

## 3. Layer-3 Split Tunneling (`cgroupv2` + `nftables` + `SOCK_DIAG`)

* **App Bypass / VPN-Only:** Applications launch via `systemd-run --user --scope --slice=app-hadal_bypass.slice <app>` or are moved automatically by `hadald`'s `NETLINK_CONNECTOR` (`PROC_EVENT_FORK`/`EXEC`/`EXIT`) process watcher + `ppid` descendant tree reconciliation into `app-hadal_bypass.slice/tracked` / `app-hadal_vpn.slice/tracked` (and back to `app-hadal_default.slice/tracked` when removed), placing newly launched apps into their split slice in `<1ms` before sockets open and keeping child processes (e.g. terminal shells, Proton games) inside the parent's slice. `hadald` loads an atomic `nftables` mangle chain matching `socket cgroupv2` (`0xca80` bypass / `0xca81` only-VPN) and resets stale pre-existing TCP/UDP/QUIC sockets across moved PIDs in-process using `NETLINK_SOCK_DIAG` (`SOCK_DESTROY`).
* **LAN & Tailscale Safety:** Optional `bypass_lan` preserves RFC1918, link-local (`169.254.0.0/16`), multicast (`224.0.0.0/4` for mDNS/SSDP), limited broadcast (`255.255.255.255/32`), and directly-connected `100.64.0.0/10` routes in `main` while pinning private tunnel DNS servers to the WireGuard table (`PREF_DNS_RULE = 5188`) and blocking port `53`/`853` leaks to LAN resolvers.
* **Game-Only Split Routing:** Optional `game_only_cidrs` mode adds only the target game server `/24` prefixes to WireGuard's routing table (`51839`), keeping all other traffic on the direct ISP path.

---

## 4. Dynamic Gaming Mode

1. **Live Match Server Auto-Detection (`DetectGameServer`):** When scanning from `hadal-gui`, `hadald` inspects the selected running game's PIDs (supporting native binaries, Wine/Proton `.exe` command lines, and 15-char Linux `comm` names) via `NETLINK_SOCK_DIAG` and `/proc/net/nf_conntrack` to automatically identify the active match server IP/port without asking the user to pick a region. If a cloud match node drops ICMP, `hadal-core` maps its location to the closest pingable regional probe in the same datacenter while keeping the real live match `/24` in `game_cidrs` for Game-Only Split.
2. **Game Registry:** Pre-seeded process aliases and regional probes for 9 built-in games — **Fortnite**, **Apex Legends**, **PUBG**, **Dead by Daylight**, **FFXIV**, **World of Tanks**, **Counter-Strike 2**, **Rocket League**, and **Overwatch 2** — plus optional manual host/IP overrides.
3. **WAN-Accurate Global Discovery & 2-Pass Verification:**
   * Excludes `static` and `virtual` (geo-spoofed) Surfshark clusters so coordinates reflect physical routing paths.
   * Automatically routes DoH, ICMP baseline, WAN PMTU, and candidate endpoint probes through `hadald`'s `CONTROL_FWMARK` (`0xca6d`) whenever the tunnel is `Protected` or `KillswitchLocked`, while measuring live active-tunnel latency side-by-side when connected.
   * Uses cluster coordinates + parallel `edns_client_subnet`-sharded Cloudflare/Google **DoH resolution** to uncover rotating backend hosting pools behind nearby Surfshark domains in one burst, probes up to `MAX_PROBED_IPS_PER_CLUSTER` (24) IPs per cluster, auto-tunes MTU (`WAN PMTU - 80`, clamped `1280..1420`), and when disconnected runs a **2-pass WireGuard verification tournament** through an ephemeral `hadal-probe` interface (Pass 1: up to 12 city & `/16`-subnet diverse candidates with 4 samples; Pass 2: top 3 finalists with 8 steady-state samples).

---

## 5. Tray-First Desktop UI (`GPUI` + Material 3 Expressive)

* **Tray Integration:** Native Linux `StatusNotifierItem` / `DBusMenu` via `gpui-tray` with dynamic per-state status badges, deferred `StatusNotifierWatcher` boot-race registration, and `org.freedesktop.Notifications` desktop alerts on connection transitions.
* **Popover Window:** Compact `396×560` borderless tray-anchored popover (`Escape` or header `-` minimize button) built in **100% Rust with GPUI (`gpui-pre`, `gpui-component`, `gpui-tray`)**, featuring flat Material 3 Expressive styling, live Dux Shell / Matugen color sync (`~/.cache/dms/dms-colors.json`), direct searchable country/city list on Home, seamless auto-detect Gaming Boost, and `About & Licenses` (`THIRD_PARTY_NOTICES.md`). On Hyprland `0.55+` / `0.57+`, runtime `hyprctl eval` rules (`hl.window_rule` + `hyprbars:no_bar`) and [contrib/hyprland-hadal.lua](contrib/hyprland-hadal.lua) remove titlebars/borders and snap above the tray icon / reserved panel bar (`LayerShell` fallback on other Wayland compositors).

---

## 6. Automated & Leak-Proof Testing

* **Tier 1 (Unprivileged Unit, DI & Backend Integration Tests):**
  * `hadal-core`, `hadal-cli`, `hadald`, and `hadal-gui` verify auth/token renewal, live game-server auto-detection (including Wine/Proton `wineserver` companion resolution & `nf_conntrack` ranking), Gaming Mode math & tournament scoring, split-tunnel policy/cgroup parsing, daemon state machine & rollback invariants via injected mocks, `nft -c` syntax validation in `unshare -Urn`, Dux/Matugen palette parsing, and GPUI controller/tray/Hyprland orchestration.
* **Tier 2 (Real-Kernel `unshare -Urn` + `veth` + Raw Packet Sniffer):**
  * `cargo test -p hadald --test netns_e2e -- --nocapture` runs `scripts/netns_harness.py` inside isolated unprivileged user/mount/network namespaces (`srv` + `cli` wired via `veth`), running the compiled `hadald` binary against a real kernel WireGuard peer + mock DNS + HTTP echo server + `AF_PACKET` sniffer to verify **zero IPv4 leaks, zero DNS/DoT leaks, zero IPv6 leaks, instant killswitch drop on tunnel collapse, and L3 `cgroupv2` + `SOCK_DIAG` split-tunnel handoff**.
