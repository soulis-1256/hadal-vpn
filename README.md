<p align="center">
  <img src="assets/hadal-logo.svg" width="96" height="96" alt="Hadal VPN Logo" />
</p>

<h1 align="center">Hadal VPN</h1>

<p align="center">
  A fast, native Linux WireGuard client for Surfshark — with a desktop tray app, CLI, persistent killswitch, per-app split tunneling, and automatic gaming route optimization.
</p>

![Hadal VPN (Slipstream) — Home, Gaming Boost, and Split Tunneling](assets/hadal-slipstream.png)

> **Unofficial Client:** Hadal VPN is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Surfshark B.V.
>
> **Linux only:** Built around `systemd`, kernel WireGuard, and `nftables`.

---

## Features

- **Native kernel WireGuard** — fast, low-overhead tunnels with automatic MTU tuning so connections don't stall on PPPoE or constrained networks.
- **Persistent killswitch & leak protection** — blocks non-VPN IPv4, IPv6, and DNS traffic if the tunnel drops, arms before your network comes online on boot, and keeps local LAN / DHCP working when enabled.
- **Per-app split tunneling** — choose apps to bypass the VPN (or route exclusively through it), automatically tracking newly launched apps and their child processes.
- **Gaming Boost** — detects your live game match server, benchmarks nearby WireGuard servers against it, and connects to the lowest-latency route (with optional game-only routing).
- **Tray app & CLI** — lightweight Rust desktop popover (`hadal-gui`) with **Slipstream** and **Material Expressive** skins, dark/light modes, and live Dux / Matugen theme sync, backed by a full terminal client (`hadal-cli`) and background service (`hadald`).
- **Passwordless login** — authenticates using Surfshark's 6-character Quick Pair code; your Surfshark password is never entered or stored.

---

## Skins & Personalization

**Slipstream** (shown above) is the default on fresh installs, combining chamfered geometry, condensed typography, and a vertical navigation rail in Hadal's blue and yellow palette. You can switch anytime in **Settings → Appearance → Skin** to **Material Expressive** (preserved automatically for existing installs):

![Hadal VPN (Material Expressive) — Home, Gaming Boost, and Split Tunneling](assets/hadal-material.png)

### Personalization

Material Expressive supports both dark and light modes, and both skins can follow your desktop colors live via **Dux / Matugen** sync:

<p align="center">
  <img src="assets/hadal-personalization.png" width="66%" alt="Hadal VPN Personalization — Material Light Settings and Dux Matugen-synced Slipstream Home" />
</p>

---

## Install

### Prebuilt Packages (Linux x86_64)

Download the latest release from [GitHub Releases](https://github.com/soulis-1256/hadal-vpn/releases):

- **Arch / CachyOS:** `sudo pacman -U ./hadal-vpn-*.pkg.tar.zst`
- **Debian / Ubuntu:** `sudo apt install ./hadal-vpn_*_amd64.deb`
- **Fedora / RHEL:** `sudo dnf install ./hadal-vpn-*.x86_64.rpm`
- **Any systemd distro:** `bash scripts/install.sh --from-release`

Then add your user to the `network` group (re-login once) and enable the tray service:

```bash
sudo usermod -aG network "$USER"
systemctl --user enable --now hadal-gui.service
```

### Build from Source

Requires Rust (`cargo`, `rustc`), `lld`, `nftables`, `iputils`, and standard desktop graphics headers:

- **Arch / CachyOS:** `base-devel lld pkgconf wayland libxcb libxkbcommon libxkbcommon-x11 fontconfig freetype2 vulkan-headers openssl nftables iputils`
- **Debian / Ubuntu (22.04+):** `build-essential lld pkg-config libwayland-dev libxcb1-dev libxcb-xkb-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libfreetype-dev libvulkan-dev libudev-dev libdbus-1-dev libssl-dev nftables iputils-ping`
- **Fedora:** `gcc lld pkgconf wayland-devel libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel fontconfig-devel freetype-devel vulkan-loader-devel dbus-devel openssl-devel nftables iputils`

Build, install, and start the services:

```bash
./scripts/install.sh              # build, install, and restart hadald & hadal-gui
./scripts/install.sh --reconnect  # same, and reconnect to your previous VPN server
./scripts/install.sh --ui-only    # rebuild & restart only the GUI and CLI (keeps VPN up)
```

For local development against a running `hadald`:

```bash
./scripts/dev.sh gui              # launch hadal-gui directly
./scripts/dev.sh cli status       # run hadal-cli against the live daemon
```

---

## Quick Usage

### Desktop App

Launch **Hadal VPN** from your app launcher or click the system tray icon (`Esc` or `-` minimizes back to the tray).

Choose a skin from **Settings → Appearance → Skin**. **Slipstream** is the default for fresh installs, while existing settings keep **Material Expressive**. Dux Matugen follows your desktop colors in both skins and controls Material’s Dark mode. Turn sync off to switch Material between light and dark manually. **Slipstream** always uses its dark palette, with blue and yellow as its defaults when sync is off.

Both skins show live ping beside the IP on Home. Hadal probes `1.1.1.1` about once a second using the active VPN interface when connected and the normal route when disconnected. The reading disappears while locked or when a probe fails.

**Connect** uses the displayed server, even while locked. The separate **Killswitch** control shares the **Killswitch + DNS Lock** setting. Hadal asks for confirmation before turning the lock on or off, including when you unlock from the tray. When enabled, **Disconnect** keeps non-VPN traffic blocked.

Expand a country to choose a city. Both skins remember the same open countries. Search automatically expands matches. Slipstream shows the city count and lowest load for each country. A fresh **Boost** scan ranks the matching servers for your game. A `~` marks an estimate. Use **Connect Best** in Boost for game-only routing.

Scrollable lists show a draggable scrollbar. Middle-click and move up or down to scroll automatically. Move farther to scroll faster. Click again or press Esc to stop. You can also hold the middle button as you move and release it to stop.

In **Split Tunneling**, the app list scrolls independently of the policy controls and **Add Application**. Changing the mode requires confirmation. Cancel or press Esc to keep the current mode.

On Hyprland, the app applies floating, fixed-size and tray-snapping rules at startup. You can also include [contrib/hyprland-hadal.lua](contrib/hyprland-hadal.lua) directly in your config.

### CLI

```bash
# Sign in with a 6-character Surfshark Quick Pair code
hadal-cli code

# Connect, check status, or disconnect
hadal-cli connect --server de-fra
hadal-cli status
hadal-cli disconnect                  # add --keep-killswitch to stay locked

# Gaming Boost: find and connect to the lowest-latency route
hadal-cli gaming --game fortnite --region eu-de --connect
hadal-cli gaming --game fortnite --region eu-de --connect --game-only

# Per-app split tunneling
hadal-cli split mode bypass           # bypass | only-vpn | off
hadal-cli split launch discord
hadal-cli split move steam
hadal-cli split status
```

---

## Documentation & Testing

Deep technical details live in [`docs/`](docs/):

- [**Architecture Overview**](docs/ARCHITECTURE.md) — crate structure, privilege separation, routing/firewall design, Gaming Boost pipeline, and UI architecture.
- [**Technical Specification**](docs/SPEC.md) — IPC schema, routing tables, fwmarks, nftables chains, PMTU/MSS math, cgroupv2 slice layout, DNS/killswitch invariants, and file paths.

Run the test suites:

```bash
# Unit, integration, and unprivileged nftables syntax tests
cargo test --workspace --exclude hadald
cargo test -p hadald --lib --test daemon_tests

# Real-kernel netns leak, split-tunnel, PMTU, and live-probe E2E suite
cargo test -p hadald --test netns_e2e -- --nocapture
```

---

## License

Licensed under the [GNU General Public License v3.0 or later](LICENSE) (`GPL-3.0-or-later`).
