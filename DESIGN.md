# Hadal VPN Design System (`DESIGN.md`)

> **Aesthetic:** Material 3 Expressive — flat tonal surfaces (zero gradients), rounded pill controls, spring-morphed switches and filter chips, live Dux Shell / Matugen color sync, and calm guided clarity on a `396 × 560` native GPU-accelerated GPUI tray popover.
> Built in **100% pure Rust with GPUI (`gpui-pre` + `gpui-component` + `gpui-tray`)** — zero WebKit2GTK, zero Node/Bun, zero 3D shaders.

![Hadal VPN — Material 3 Expressive GPUI Popover: Locations, Gaming Boost, Split Tunneling, and Settings](assets/hadal-preview.png)

---

## 1. Palette & Live Dux / Matugen Sync (`crates/hadal-gui/src/theme.rs`)

- **Default Light & Dark Palettes:** Aligned directly with LightNote's Material 3 Expressive tonal hierarchy (`surface`, `panel`, `soft`, `select`, `ink`, `muted`, `line`, `accent`, `on_accent`).
- **Dux Matugen Sync:** Toggling **Settings → Appearance → Dux Matugen** reads `$XDG_CACHE_HOME/dms/dms-colors.json` and polls every second so wallpaper, accent, and light/dark switches update Hadal instantaneously without restarting.
- **Semantic Tunnel Signals:** Protected (`ok`), Connecting (`link`), Offline/Warning (`warn`), and Killswitch Locked (`danger`) maintain clear contrast on both light and dark Matugen palettes.

![Hadal VPN — Material 3 Expressive Dark, Light, and live Dux Matugen themes](assets/hadal-themes.png)

---

## 2. Typography & Popover Architecture (`396 × 560`)

- **UI & Display (`FONT_UI`, `FONT_DISPLAY`):** `"Plus Jakarta Sans"` (bundled SIL OFL-1.1 — Regular, Medium, SemiBold, Bold).
- **Technical Mono (`FONT_MONO`):** `"JetBrains Mono"` (bundled SIL OFL-1.1 — Regular, Medium, SemiBold) — public IPs, ping RTT (`ms`), MTU, endpoint hosts, and Quick Pair codes.
- **Single-Window Popover (`views/mod.rs`):**
  1. **Persistent 58px Header:** Draggable (`window.start_window_move()`), showing the Hadal orbital mark, live public exit IP (or ISP IP + status tag when disconnected/syncing/locked/offline), and circular spring-morphed quick actions (`Gaming Boost`, `Settings`, `Minimize`). Sub-pages swap the left slot to a Back button + title without shifting layout.
  2. **`HomeView` (`views/home.rs`):** Search bar + spinning refresh + spring filter chips (`All` / `Low Load` / `Static IP`), scrollable country & city accordion list (`ExpressiveCard` spring corners, persistent scroll position), and the Matugen-harmonized active connection card docked cleanly at the bottom.
  3. **`GamingView` (`views/gaming.rs`):** Streamlined seamless UX — **region dropdown hidden**. Pick your game (reversible `Transition` dropdown) and click **Scan** or **Connect Best**: `hadald` inspects the running game's live sockets on demand (`NETLINK_SOCK_DIAG` + `/proc/net/nf_conntrack`, including companion `wineserver` daemons for Wine/Proton), displays the M3E wavy progress indicator while testing WireGuard routes, shows the detected server + Without/With VPN ping strip + staggered candidate cards, and tucks an optional *Manual server / IP override* cleanly behind a collapsed disclosure.
  4. **`SettingsView`, `SplitTunnelView`, `AddAppView`, `AboutView`, `AuthView`:** Grouped rounded M3E cards with spring switches, spring policy chips, persistent scroll positions per view, live split-slice PID indicators, 6-character Quick Pair login, and GPLv3 notices.

---

## 3. Tray Icon & Hyprland Rules (`crates/hadal-gui/src/{tray.rs,hyprland.rs,windows.rs}`)

- **Tray Badge (`64 × 64` RGBA via `gpui-tray`):** Orbital Hadal crescent + depth-core squircle with live per-state status beacon dot (`Protected`, `Connecting`, `KillswitchLocked`, `Disconnected`) and deferred `StatusNotifierWatcher` boot-race registration.
- **Hyprland Floating Rules:** `396 × 560`, `float = true`, `pin = true`, `border_size = 0`, `rounding = 23`, `opaque = true`, `no_blur = true`, `hyprbars:no_bar = true`, snapped above the tray bar edge (`LayerShell` fallback on non-Hyprland Wayland compositors).
