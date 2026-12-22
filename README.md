<p align="center">
  <img src="assets/hadal-logo.svg" width="96" height="96" alt="Hadal VPN Logo" />
</p>

<h1 align="center">Hadal VPN</h1>

<p align="center">
  A Linux-native, open-source WireGuard VPN client built for Surfshark accounts around a privileged Rust network daemon (<code>hadald</code>), a terminal controller (<code>hadal-cli</code>), and a native GPU-accelerated GPUI desktop tray popover (<code>hadal-gui</code>) with Material 3 Expressive styling and live Dux Shell / Matugen color sync.
</p>

![Hadal VPN — Material 3 Expressive GPUI Popover: Locations, Gaming Boost, cgroupv2 Split Tunneling, and Settings](assets/hadal-preview.png)

> **Unofficial Client:** Hadal VPN is an independent, community-developed open-source project. It is not affiliated with, endorsed by, or sponsored by Surfshark B.V.
>
> **Platform scope:** Linux only (`systemd`, kernel WireGuard, `nftables`, `rtnetlink`, `cgroupv2`).

## Architecture Overview

- **`hadal-core`**: Surfshark API auth (6-char Quick Pair code + automatic JWT refresh, no password handling), cluster discovery, Gaming Mode DoH/ICMP probing, XDG `.desktop` + `cgroupv2` split-tunnel helpers, and Unix-socket IPC schema.
- **`hadald`**: Privileged `systemd` daemon running as `root` and listening on `/run/hadald/hadald.sock` (`0660 root:network`). Manages kernel WireGuard (`hadal-wg`), policy routing (`table 51839`) with RFC 4821 TCP PLPMTUD (`tcp_mtu_probing`), inner-tunnel PMTU auto-clamping, `nftables` killswitch / IPv6 / DNS leak locks & host/forwarded MSS clamping, `systemd-resolved` D-Bus DNS-over-TLS, `NETLINK_SOCK_DIAG` socket handoff, and `CONTROL_FWMARK` (`0xca6d`) control-plane probes.
- **`hadal-cli`**: Fast CLI for login, connection management, Gaming Mode scans, `cgroupv2` split tunneling, and diagnostics.
- **`hadal-gui`**: Compact `396×560` native GPUI tray-resident popover (`StatusNotifierItem` via `gpui-tray`) with Material 3 Expressive styling, Light/Dark & live Dux / Matugen theme sync (including dynamic SVG tray icon tinting), direct searchable country/city list, auto-detected Gaming Boost, and optional Hyprland Lua snapping (`contrib/hyprland-hadal.lua`).

See [ARCHITECTURE.md](ARCHITECTURE.md) and [DESIGN.md](DESIGN.md) for deep-dive technical and UI documentation.

---

## Prerequisites

### Runtime Requirements
- Linux kernel with WireGuard (`CONFIG_WIREGUARD`) and `cgroupv2` unified hierarchy
- `systemd` and `systemd-resolved` (or `resolv.conf` fallback via `--dns-mode resolv-conf`)
- `nftables` (`nft` binary) and `iputils` (`ping` with `-M do` and `-m` fwmark support)
- For `hadal-gui`: Vulkan driver + `wayland`/`libxcb`, `libxkbcommon`, `fontconfig`, and a `StatusNotifierItem` system tray host (e.g. Waybar, Quickshell/DMS, KDE, GNOME AppIndicator)

### Build Dependencies
- **Rust toolchain** (`cargo`, `rustc`) + `lld`
- System dev packages:
  - **Arch / CachyOS:** `base-devel lld pkgconf wayland libxcb libxkbcommon libxkbcommon-x11 fontconfig freetype2 vulkan-headers openssl nftables iputils`
  - **Debian / Ubuntu (22.04+):** `build-essential lld pkg-config libwayland-dev libxcb1-dev libxcb-xkb-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libfreetype-dev libvulkan-dev libudev-dev libdbus-1-dev libssl-dev nftables iputils-ping`
  - **Fedora:** `gcc lld pkgconf wayland-devel libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel fontconfig-devel freetype-devel vulkan-loader-devel dbus-devel openssl-devel nftables iputils`

---

## Install Prebuilt Release (Linux x86_64)

Download the latest release artifact from **GitHub Releases** (`soulis-1256/hadal-vpn`):

- **Debian / Ubuntu:** `sudo apt install ./hadal-vpn_*_amd64.deb`
- **Fedora / RHEL:** `sudo dnf install ./hadal-vpn-*.x86_64.rpm`
- **Arch / CachyOS:** `sudo pacman -U ./hadal-vpn-*.pkg.tar.zst`
- **Any systemd distro (release installer):**
  ```bash
  # Uses `gh release download` when authenticated (works for private repos), or curl for public repos:
  bash scripts/install.sh --from-release
  ```

After installing a `.deb`/`.rpm`/`.pkg.tar.zst` package, add your user to the `network` group (re-login once) and enable the tray service:

```bash
sudo usermod -aG network "$USER"
systemctl --user enable --now hadal-gui.service
```

---

## Build & Install from Source

1. One-command build, install, and service restart:

```bash
./scripts/install.sh              # builds release binaries, installs, restarts hadald & hadal-gui
./scripts/install.sh --reconnect  # same, and reconnects to your previous VPN node after hadald restarts
./scripts/install.sh --ui-only    # rebuild & restart only hadal-gui + hadal-cli (keeps VPN connected)
```

2. Fast local development without restarting `hadald`:

```bash
./scripts/dev.sh gui              # runs `cargo run -p hadal-gui -- --show` against the live hadald
./scripts/dev.sh cli status       # runs `cargo run -p hadal-cli` against the live hadald
```

3. *(Optional)* Hyprland `0.55+` / `0.57+` popover rules:
`hadal-gui` registers its floating/borderless rules automatically via `hyprctl eval` on launch. You can also load [contrib/hyprland-hadal.lua](contrib/hyprland-hadal.lua) in your Hyprland Lua config.

---

## Quick Usage

### CLI (`hadal-cli`)

```bash
# Authenticate (6-character Quick Pair code via Surfshark web/app; no password stored)
hadal-cli code

# Connect / inspect status / disconnect
hadal-cli connect --server de-fra
hadal-cli status
hadal-cli disconnect                # add --keep-killswitch to stay fail-closed

# Gaming Mode: probe DoH pools & WAN PMTU, then connect to best physical route
hadal-cli gaming --game fortnite --region eu-de --connect
hadal-cli gaming --game fortnite --region eu-de --connect --game-only

# Layer-3 cgroupv2 split tunneling
hadal-cli split mode bypass         # or only-vpn / off
hadal-cli split launch discord
hadal-cli split move steam
hadal-cli split status
```

### Desktop Tray App (`hadal-gui`)
Launch `hadal-gui` from your app launcher or terminal (`Escape` or `-` minimizes to the tray). Switch between **Material 3 Expressive Dark**, **Light**, or live **Dux Matugen** desktop color sync from **Settings → Appearance**:

![Hadal VPN — Material 3 Expressive Dark, Light, and live Dux Matugen color sync](assets/hadal-themes.png)

---

## Testing

```bash
# Tier 1: Rust unit & DI tests + unprivileged nftables syntax validation (`unshare -Urn`)
cargo test --workspace --exclude hadald
cargo test -p hadald --lib --test daemon_tests

# Tier 2: Full kernel netns + veth + WireGuard + AF_PACKET leak & split-tunnel E2E suite
cargo test -p hadald --test netns_e2e -- --nocapture
```

---

## License

Licensed under the [GNU General Public License v3.0 or later](LICENSE) (`GPL-3.0-or-later`).
