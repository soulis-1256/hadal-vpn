# Hadal VPN Technical Specification

Authoritative reference for Hadal VPN's runtime paths, IPC protocol, network constants, firewall ruleset invariants, PMTU/MSS math, split-tunneling layout, Surfshark API lifecycle, and Gaming Boost parameters.

---

## 1. Filesystem, Runtime & Systemd Layout

| Path | Owner / Mode | Purpose |
| --- | --- | --- |
| `/usr/bin/hadald`, `/usr/bin/hadal-cli`, `/usr/bin/hadal-gui` | `root:root 0755` | Installed binaries (source `install.sh` uses `/usr/local/bin`) |
| `/run/hadald/hadald.sock` | `root:network 0660` | Unix-socket IPC endpoint (`HADALD_SOCKET` / `HADAL_SOCKET`) |
| `/run/hadald/` | `root:root 0755` | Ephemeral daemon runtime directory (`HADALD_STATE_DIR`) |
| `/var/lib/hadald/killswitch.json` | `root:root 0600` | Persisted boot-time killswitch policy (`HADALD_PERSISTENT_STATE_DIR`) |
| `~/.config/hadal-vpn/settings.json` | user | Persisted `AppSettings` (theme, killswitch, MTU, split tunnel, gaming prefs) |
| `~/.config/hadal-vpn/session.json` | user `0600` | Surfshark JWT access & renew tokens |
| `~/.config/hadal-vpn/wg_key.json` | user `0600` | Persistent WireGuard keypair + Surfshark registration metadata |
| `~/.config/hadal-vpn/pending_update_reconnect.json` | user | Short-lived (≤ 180s) pre-update VPN reconnect marker consumed on post-update restart |
| `~/.cache/dms/dms-colors.json` | user | Optional Dux Shell / Matugen live palette input (`$XDG_CACHE_HOME/dms/dms-colors.json`) |
| `/usr/share/applications/hadal-vpn.desktop` | `root:root 0644` | Desktop launcher (`Exec=hadal-gui`, `StartupWMClass=hadal-gui`, `Icon=hadal-vpn`) |
| `/usr/share/icons/hicolor/{scalable,128x128}/apps/hadal-vpn.{svg,png}` | `root:root 0644` | Standard freedesktop launcher & taskbar icons |

### Systemd Units

- **`hadald.service`** (system unit): `Type=notify`, `Wants=network-pre.target`, `Before=network-pre.target network.target`, `After=systemd-resolved.service`. Arms persisted boot-time killswitch before signaling `READY=1`.
- **`hadal-gui.service`** (user unit): `Type=simple`, `PartOf=graphical-session.target`, `After=graphical-session.target`.

### Daemon Flags & Environment Variables (`hadald`)

| Flag | Env Var | Default |
| --- | --- | --- |
| `--socket` | `HADALD_SOCKET` | `/run/hadald/hadald.sock` |
| `--state-dir` | `HADALD_STATE_DIR` | `/run/hadald` |
| `--persistent-state-dir` | `HADALD_PERSISTENT_STATE_DIR` | `None` (`/var/lib/hadald` in service unit) |
| `--iface` | `HADALD_IFACE` | `hadal-wg` |
| `--dns-mode` | `HADALD_DNS_MODE` | `auto` (`auto` \| `resolved` \| `resolv-conf`) |
| `--resolv-conf` | `HADALD_RESOLV_CONF` | `/etc/resolv.conf` |
| `--group` | `HADALD_GROUP` | `network` |

Subcommands:
- `hadald apply-update --archive <path> --tag <vX.Y.Z> --sha256 <hex> --bin-dir <dir> [--no-restart]` — root-only self-update applier invoked via `pkexec` for `/usr/local/bin` installs; re-verifies SHA-256 and x86-64 ELF binaries, preserves `.previous` backups, rolls back on error, and schedules `systemctl restart --no-block hadald.service`.

---

## 2. IPC Protocol (`/run/hadald/hadald.sock`)

- **Framing:** Newline-delimited JSON (`\n` terminated request and response per connection).
- **Access control:** Socket created `0660 root:<HADALD_GROUP>` (default `network`).

### `TunnelState` State Machine

| State (`snake_case`) | Meaning |
| --- | --- |
| `disconnected` | No active WireGuard tunnel; firewall cleared unless killswitch is explicitly locked |
| `connecting` | Tunnel setup in progress (fail-closed if killswitch enabled) |
| `protected` | `hadal-wg` active, routing + DNS + firewall applied |
| `killswitch_locked` | Tunnel absent or dropped with killswitch armed; non-VPN egress dropped, DHCPv4 + `CONTROL_FWMARK` allowed |

### `DaemonRequest` Operations (`{"op": "...", "data": ...}`)

| `op` | Purpose | Response (`status`) |
| --- | --- | --- |
| `status` | Query current `DaemonStatus` snapshot (state, endpoint, MTU, shields, split mode, byte counters, handshake epoch) | `status` |
| `connect` | Bring up `hadal-wg` with `ConnectSpec`, apply routing/firewall/DNS, probe inner PMTU, reset stale sockets | `status` |
| `disconnect` | Tear down `hadal-wg`; if `keep_killswitch=true`, transition to `killswitch_locked`, else clear firewall | `status` |
| `set_killswitch` | Update `enabled`, `ipv6_block`, `bypass_lan` live and persist/clear `killswitch.json` | `status` |
| `update_split_tunnel` | Update `SplitTunnelConfig` (mode, cgroup paths, app aliases, game CIDRs), refresh firewall/routing & watcher | `status` |
| `reset_app_sockets` | Invoke `NETLINK_SOCK_DIAG` `SOCK_DESTROY` for specified `pids` | `ok` |
| `control_http` | Proxy HTTPS request over `CONTROL_FWMARK` while `killswitch_locked` | `http` |
| `prepare_endpoint` | Resolve cluster domain and optionally probe WAN PMTU over `CONTROL_FWMARK` | `prepared` |
| `probe_wan_gaming` | Resolve game target IP, measure direct baseline RTT, probe WAN PMTU & candidate endpoints over `CONTROL_FWMARK` | `wan_gaming_probed` |
| `verify_gaming_tunnels` | Benchmark candidate WG endpoints through active tunnel and/or ephemeral `hadal-probe` | `gaming_tunnels_verified` |
| `cancel_gaming_scan` | Abort any in-flight `verify_gaming_tunnels` probe loop immediately and tear down `hadal-probe` | `ok` |
| `detect_game_server` | Inspect running PIDs matching `aliases` via `SOCK_DIAG` + `nf_conntrack` for active match server | `game_server_detected` |
| `shutdown` | Clean daemon shutdown (preserves `killswitch.json` if enabled) | `ok` |

Errors return `{"status": "error", "data": {"message": "..."}}`.

---

## 3. Network Plane Constants

### Interfaces, Routing Tables & Marks

| Name | Value | Role |
| --- | --- | --- |
| `DEFAULT_WG_IFACE` | `hadal-wg` | Primary kernel WireGuard interface |
| `DEFAULT_WG_PORT` | `51820` | Default WireGuard UDP port |
| `PROBE_IFACE` | `hadal-probe` | Ephemeral WireGuard interface for gaming verification |
| `NFT_TABLE_NAME` | `hadal_vpn` | Dedicated `inet` nftables table (`table inet hadal_vpn`) |
| `HADAL_RT_TABLE` | `51839` | Policy routing table directing traffic into `hadal-wg` |
| `HADAL_PROBE_RT_TABLE` | `51840` | Policy routing table for `hadal-probe` verification |
| `WG_FWMARK` | `0xca7f` | WireGuard encrypted outer UDP packets (bypasses `hadal-wg`) |
| `CONTROL_FWMARK` | `0xca6d` | `hadald` control-plane HTTPS/ICMP/probe handshakes on WAN |
| `PROBE_INNER_FWMARK` | `0xca6e` | Inner ICMP probes routed through `hadal-probe` |
| `BYPASS_FWMARK` | `0xca80` | Packets from `app-hadal_bypass.slice` (routed via `main`) |
| `ONLY_VPN_FWMARK` | `0xca81` | Packets from `app-hadal_vpn.slice` (routed via `51839`) |

### Policy Rule Priorities (`ip rule`)

Evaluated lowest priority number first:

| Priority | Constant | Purpose |
| --- | --- | --- |
| `5181` | `PREF_PROBE_RULE` | `fwmark 0xca6e` → table `51840` (`hadal-probe`) |
| `5182` | `PREF_CONTROL_RULE` | `fwmark 0xca6d` → table `main` (`hadald` WAN control plane) |
| `5185` | `PREF_BYPASS_RULE` | `fwmark 0xca80` → table `main` (`SplitMode::Bypass` apps) |
| `5188` | `PREF_DNS_RULE` | Private tunnel DNS `/32` destinations → table `51839` (overrides LAN bypass) |
| `5190` | `PREF_LAN_SUPPRESS_RULE` | `table main suppress_prefixlength 0` (preserves directly-connected LAN/Tailscale routes) |
| `5192` | `PREF_LAN_BYPASS_RULE` | RFC1918 / link-local / CGNAT / multicast / broadcast → table `main` (when `bypass_lan=true`) |
| `5200` | `PREF_TUNNEL_RULE` | Default catch-all (or `fwmark 0xca81` in `OnlyVpn`, or non-`WG_FWMARK`) → table `51839` |
| `32766` | `RT_RULE_PREF_MAIN` | Kernel default `main` routing table |

### LAN Bypass CIDRs (`bypass_lan = true`)

- `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` (RFC 1918)
- `100.64.0.0/10` (CGNAT / Tailscale)
- `169.254.0.0/16` (IPv4 link-local)
- `224.0.0.0/4` (Multicast: mDNS / SSDP)
- `255.255.255.255/32` (Limited broadcast)

---

## 4. Firewall Ruleset (`table inet hadal_vpn`)

`hadald` updates its table atomically (`table inet hadal_vpn; delete table inet hadal_vpn; table inet hadal_vpn { ... }`) and never flushes unrelated user firewall tables.

| Chain | Hook / Type / Priority | Role |
| --- | --- | --- |
| `mangle_in` | `prerouting`, `filter`, `mangle` | Marks returning active WG (`0xca7f`), `hadal-probe` inner (`0xca6e`) & outer (`0xca6d`), and restores split `ct mark` before `rp_filter` |
| `mangle_out` | `output`, `route`, `mangle` | Matches `socket cgroupv2 level <N> "<path>"`, sets `0xca80`/`0xca81`, saves `ct mark`, triggers kernel reroute |
| `nat_post` | `postrouting`, `nat`, `srcnat` | IPv4 masquerade for `0xca80` (`oifname != "lo"`) or `0xca81` (`oifname "hadal-wg"`) |
| `forward_mss` | `forward`, `filter`, `mangle` | Clamps forwarded/bridged (Docker/VM) SYNs (`rt mtu`) and incoming SYN-ACKs (`wg_mtu - 40` / `- 60`) |
| `tunnel_mss_out` | `postrouting`, `filter`, `mangle` | Runs after `mangle_out`; clamps host/OnlyVpn egress SYNs on `hadal-wg` to `wg_mtu - 40` (v4) / `wg_mtu - 60` (v6) |
| `tunnel_mss_in` | `input`, `filter`, `mangle` | Shrink-clamps incoming SYN-ACK MSS on `hadal-wg` so cached routes never exceed `wg_mtu` |
| `filter_out` | `output`, `filter`, `filter` | Killswitch (`policy drop` when enabled, else `accept`), IPv6 lock, DNS/DoT lock |

### Security & Ordering Invariants in `filter_out`

1. `oifname "lo" accept` always comes first.
2. When `ipv6_block=true`, `meta nfproto ipv6 reject with icmpv6 type admin-prohibited` executes **before** `ct state established,related accept` so pre-existing ISP IPv6 sockets cannot continue leaking after tunnel activation.
3. Encrypted WG packets (`meta mark 0xca7f`) are permitted **only** to the exact active `endpoint_ip:endpoint_port`.
4. Under `killswitch=true`, `meta mark 0xca6d` is restricted to IPv4 TCP `:443`, IPv4 ICMP, and scoped in-flight `hadal-probe` UDP endpoints; DHCPv4 client traffic (`udp sport 68 udp dport 67`) is always allowed even when `bypass_lan=false`.
5. Non-tunnel DNS/DoT (`udp dport 53`, `tcp dport { 53, 853 }`) is dropped before LAN bypass, `OnlyVpn`, and `game_only_cidrs` allow rules.

---

## 5. MTU, PLPMTUD & MSS Math

- **WAN PMTU discovery:** DF (`-M do`) ICMP binary search over payload sizes `1252..1472` bytes (`1280..1500` byte IPv4 MTU; `ICMP payload = MTU - 28`).
- **Initial WireGuard MTU:** `clamp(WAN_PMTU - 80, 1280, 1420)` (e.g., `1500 -> 1420`, PPPoE `1492 -> 1412`).
- **Kernel PLPMTUD:** `hadald` sets `net.ipv4.tcp_mtu_probing = 1` on connect (RFC 4821).
- **Post-connect inner-tunnel PMTU probe:** Tests DF ICMP inside `hadal-wg` against tunnel DNS servers across `1280..effective_mtu`. Unreachable/ICMP-blocked targets return `None` (never falsely shrinking MTU); if small-packet reachability (`1280`) succeeds while `effective_mtu` drops, binary search finds the exact passable MTU, clamps `hadal-wg` via netlink, re-renders nftables MSS chains, and resets open tunnel sockets via `SOCK_DESTROY`.
- **TCP MSS clamping:** `mss_v4 = wg_mtu - 40`, `mss_v6 = wg_mtu - 60` (for `wg_mtu >= 576`).

---

## 6. DNS Management

- **`--dns-mode auto` (default):** Uses `systemd-resolved` via D-Bus (`org.freedesktop.resolve1`) when available, configuring `hadal-wg` with routing domain `~.` and DNS-over-TLS with automatic retry; falls back to `resolv.conf` management if `systemd-resolved` is absent.
- **`--dns-mode resolved` / `resolv-conf`:** Forces the respective backend (`resolv-conf` supports `--resolv-conf <path>` for isolated netns testing).
- Private tunnel DNS server IPs are explicitly pinned to `HADAL_RT_TABLE` (`51839`) at `PREF_DNS_RULE = 5188` so enabling `bypass_lan` never misroutes DNS onto the local network.

---

## 7. Split Tunneling & Cgroupv2 Layout

- **User slices:** `app-hadal_bypass.slice`, `app-hadal_vpn.slice`, `app-hadal_default.slice` under the user's systemd `app.slice`.
- **Tracked leaf:** `tracked` (processes moved by `hadald` live in `<slice>/tracked` to separate daemon-managed PIDs from systemd `.scope` units).
- **Modes (`SplitMode`):** `off` (default on fresh installs), `bypass`, `only_vpn`. Bypass and VPN-only app lists start empty and are stored independently in `settings.json`.
- **Process matching:** Desktop entry discovery extracts binary names, `StartupWMClass`, and Flatpak app IDs; `hadald` matches `PROC_EVENT_FORK`/`EXEC` events against resolved aliases and maintains descendant trees.

---

## 8. Surfshark API & WireGuard Key Lifecycle

- **API base:** `https://ext2.surfshark.com` (user location: `https://api.surfshark.com/v1/server/user`).
- **Endpoints:**
  - Quick Pair: `/v1/account/authorization/create` + `/v1/auth/remote`
  - Token refresh: `POST /v1/auth/renew` (proactive + coalesced 401 retry; transient network errors preserve `session.json`, hard `401` clears it)
  - Server clusters: `/v5/server/clusters/all` (filtered to clusters carrying a WireGuard `pubKey`)
  - Key management: `/v1/account/users/public-keys` and `/v1/account/users/public-keys/validate`
- **Key lifecycle:** Single persistent keypair in `wg_key.json` (`0600`), hourly `/validate` self-healing (`3600s`), `12h` pre-expiry rotation margin (`43200s`), `24h` fallback TTL (`86400s`), and explicit `DELETE` of Hadal's own key on rotation and logout.
- **Control-plane fallback:** When `hadald` is `killswitch_locked`, cluster fetches, user-location checks, and token renewals route automatically through `DaemonRequest::ControlHttp`.

---

## 9. Gaming Boost Specification

- **Built-in game registry (9 profiles):** Fortnite, Apex Legends, PUBG, Dead by Daylight, FFXIV, World of Tanks, Counter-Strike 2, Rocket League, Overwatch 2 — each carrying native + Wine/Proton process aliases and verified regional probes.
- **Discovery limits:**
  - `CANDIDATE_CLUSTER_LIMIT = 20` (geographic corridor pool)
  - `MAX_PROBED_IPS_PER_CLUSTER = 24` (via globally balanced parallel ECS-sharded Cloudflare/Google DoH)
  - `MAX_PROBE_WORKERS = 16`
  - `MAX_CONCURRENT_WAN_PROBES = 24`
- **Filtering, fallback & scoring:** Excludes `static` and `virtual` clusters; resolves `favorite_game_region = "auto"` to the nearest global region via player coordinates (`ipwho.is` fallback for large-country suburbs); fast-fails ICMP-blocked live match servers after 1 probe tunnel and reuses Stage-1 WAN probes on datacenter fallback; ranks candidates by verified end-to-end RTT with penalties for packet loss and jitter (`mdev`), preferring distinct `/16` hosting subnets in Pass 1 before Pass 2 steady-state finalist verification.
- **Direct-wins & GUI cache key:** `GamingScanReport::direct_beats_best_vpn()` prevents `Scan & Connect` and `hadal-cli gaming --connect` from connecting when every tested VPN route is slower than Direct. Normalized `(game_id.to_ascii_lowercase(), Option<manual_host>)` invalidates cached **Connect Best** back to **Scan & Connect** on game/manual-host changes.
