use gpui::{App, Hsla, SharedString, rgb, rgba};
use gpui_component::theme::{Theme, ThemeMode};
use hadal_core::{Skin, TunnelState};

pub const FONT_SLIPSTREAM: &str = "Barlow Condensed";

/// Bundled SIL OFL 1.1 font families (`Plus Jakarta Sans` for crisp M3E UI + `JetBrains Mono` for IPs/metrics).
pub const FONT_DISPLAY: &str = "Plus Jakarta Sans";
pub const FONT_UI: &str = "Plus Jakarta Sans";
pub const FONT_MONO: &str = "JetBrains Mono";

/// Material 3 Expressive flat palette tokens inspired by LightNote's Orbit palette,
/// synchronized seamlessly with Dux Shell / Matugen (`~/.cache/dms/dms-colors.json`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HadalTheme {
    pub skin: Skin,
    pub dark: bool,
    pub surface: Hsla,
    pub panel: Hsla,
    pub soft: Hsla,
    pub select: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub line: Hsla,
    pub frame: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub on_accent: Hsla,
    pub hover: Hsla,
    pub scrim: Hsla,
    // Semantic tunnel state & feedback signals (remain legible under any Matugen wallpaper)
    pub ok: Hsla,
    pub ok_bg: Hsla,
    pub ok_fg: Hsla,
    pub link: Hsla,
    pub link_bg: Hsla,
    pub warn: Hsla,
    pub warn_bg: Hsla,
    pub danger: Hsla,
    pub danger_hover: Hsla,
    pub danger_bg: Hsla,
    pub on_danger: Hsla,
}

impl HadalTheme {
    pub fn is_slipstream(&self) -> bool {
        self.skin == Skin::Slipstream
    }

    /// Calm neutral baseline color for "Direct (No VPN)" in Gaming Boost comparisons
    /// so Direct never competes visually with semantic good (accent/ok) or bad (danger) colors.
    #[must_use]
    pub fn direct_baseline(&self) -> Hsla {
        self.muted
    }

    pub fn font(&self) -> &'static str {
        if self.is_slipstream() {
            FONT_SLIPSTREAM
        } else {
            FONT_UI
        }
    }

    pub fn radius(&self, material: f32) -> gpui::Pixels {
        gpui::px(if self.is_slipstream() { 0.0 } else { material })
    }

    pub fn slipstream() -> Self {
        let yellow = rgb(0xffd60a).into();
        let navy = rgb(0x0d1056).into();
        let pink = rgb(0xff3d8b).into();
        Self {
            skin: Skin::Slipstream,
            dark: true,
            surface: rgb(0x171c8f).into(),
            panel: rgb(0x222aad).into(),
            soft: rgb(0x303bc5).into(),
            select: rgb(0x3b45d6).into(),
            ink: rgb(0xffffff).into(),
            muted: rgb(0xb4baff).into(),
            line: rgb(0x3b45d6).into(),
            frame: navy,
            accent: yellow,
            accent_hover: rgb(0xffe75c).into(),
            on_accent: navy,
            hover: rgba(0xffffff20).into(),
            scrim: rgba(0x0d1056ac).into(),
            ok: yellow,
            ok_bg: navy,
            ok_fg: yellow,
            link: yellow,
            link_bg: navy,
            warn: yellow,
            warn_bg: navy,
            danger: pink,
            danger_hover: rgb(0xff71a9).into(),
            danger_bg: navy,
            on_danger: navy,
        }
    }

    #[must_use]
    pub fn resolve(dark: bool) -> Self {
        if dark {
            Self::dark()
        } else {
            Self::light()
        }
    }

    /// Material 3 Expressive Light palette (aligned with LightNote).
    #[must_use]
    pub fn light() -> Self {
        Self {
            skin: Skin::MaterialExpressive,
            dark: false,
            surface: rgb(0x00fd_fdff).into(),
            panel: rgb(0x00ed_f0fb).into(),
            soft: rgb(0x00e6_e9f8).into(),
            select: rgb(0x00db_e0ff).into(),
            ink: rgb(0x0017_1b36).into(),
            muted: rgb(0x0062_6985).into(),
            line: rgb(0x00dc_e0ef).into(),
            frame: rgb(0x00d0_d5e6).into(),
            accent: rgb(0x0035_45d8).into(),
            accent_hover: rgb(0x002c_3bc2).into(),
            on_accent: rgb(0x00ff_ffff).into(),
            hover: rgba(0x171b_3612).into(),
            scrim: rgba(0x1112_2266).into(),
            ok: rgb(0x000f_765a).into(),
            ok_bg: rgb(0x00d7_f3e8).into(),
            ok_fg: rgb(0x0009_4f3c).into(),
            link: rgb(0x0024_52c8).into(),
            link_bg: rgb(0x00df_e8ff).into(),
            warn: rgb(0x009a_5506).into(),
            warn_bg: rgb(0x00ff_f0d6).into(),
            danger: rgb(0x00c2_2542).into(),
            danger_hover: rgb(0x00a8_1d37).into(),
            danger_bg: rgb(0x00ff_e2e8).into(),
            on_danger: rgb(0x00ff_ffff).into(),
        }
    }

    /// Material 3 Expressive Dark palette (aligned with LightNote).
    #[must_use]
    pub fn dark() -> Self {
        Self {
            skin: Skin::MaterialExpressive,
            dark: true,
            surface: rgb(0x0018_1a2b).into(),
            panel: rgb(0x0020_2338).into(),
            soft: rgb(0x002b_304b).into(),
            select: rgb(0x0036_3d76).into(),
            ink: rgb(0x00ef_f1ff).into(),
            muted: rgb(0x00a7_b0cf).into(),
            line: rgb(0x0034_3956).into(),
            frame: rgb(0x0041_4664).into(),
            accent: rgb(0x00a9_b3ff).into(),
            accent_hover: rgb(0x00be_c6ff).into(),
            on_accent: rgb(0x0014_193e).into(),
            hover: rgba(0xeff1_ff14).into(),
            scrim: rgba(0x0607_10a1).into(),
            ok: rgb(0x0048_e2b8).into(),
            ok_bg: rgb(0x001a_3d37).into(),
            ok_fg: rgb(0x00a9_f8df).into(),
            link: rgb(0x008f_b3ff).into(),
            link_bg: rgb(0x0022_3154).into(),
            warn: rgb(0x00f6_bd68).into(),
            warn_bg: rgb(0x003d_2f1c).into(),
            danger: rgb(0x00ff_6b86).into(),
            danger_hover: rgb(0x00ff_859c).into(),
            danger_bg: rgb(0x0046_202b).into(),
            on_danger: rgb(0x0025_060d).into(),
        }
    }

    /// Returns `(dot_color, pill_bg, pill_fg)` for a given `TunnelState` + daemon reachability.
    #[must_use]
    pub fn tunnel_signal(&self, reachable: bool, state: TunnelState) -> (Hsla, Hsla, Hsla) {
        if !reachable {
            return (self.warn, self.warn_bg, self.warn);
        }
        match state {
            TunnelState::Protected => (self.ok, self.ok_bg, self.ok_fg),
            TunnelState::Connecting => (self.link, self.link_bg, self.link),
            TunnelState::KillswitchLocked => (self.danger, self.danger_bg, self.danger),
            TunnelState::Disconnected => (self.muted, self.soft, self.muted),
        }
    }
}

/// Synchronizes `gpui-component`'s global `Theme` tokens so `Input` widgets match `HadalTheme`.
pub fn apply_palette(dark: bool, pal: &HadalTheme, cx: &mut App) {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);

    let theme = Theme::global_mut(cx);
    theme.font_family = SharedString::from(pal.font());
    theme.mono_font_family = SharedString::from(FONT_MONO);
    theme.window_radius = gpui::px(0.);
    theme.colors.window_border = gpui::transparent_black();
    theme.colors.background = pal.surface;
    theme.colors.foreground = pal.ink;
    theme.colors.muted = pal.panel;
    theme.colors.muted_foreground = pal.muted;
    theme.colors.border = pal.line;
    theme.colors.input = pal.line;
    theme.colors.ring = pal.accent;
    theme.colors.caret = pal.accent;
    theme.colors.primary = pal.accent;
    theme.colors.primary_foreground = pal.on_accent;
    theme.colors.secondary = pal.panel;
    theme.colors.secondary_foreground = pal.ink;
    theme.colors.accent = pal.select;
    theme.colors.accent_foreground = pal.ink;
    theme.colors.selection = {
        let mut s = pal.accent;
        s.a = 0.28;
        s
    };
    theme.colors.popover = pal.surface;
    theme.colors.popover_foreground = pal.ink;
}

/// Returns `true` when Dux Shell / Matugen's live palette cache file exists on disk.
#[must_use]
pub fn dux_palette_available() -> bool {
    let Some(dir) = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".cache"))
        })
    else {
        return false;
    };
    dir.join("dms/dms-colors.json").is_file()
}

/// Reads the live Dux Shell / Matugen palette from `$XDG_CACHE_HOME/dms/dms-colors.json`
/// using the exact same mapping strategy as LightNote.
pub fn dux_palette(skin: Skin) -> Option<(bool, HadalTheme)> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".cache"))
        })?;
    let raw = std::fs::read(dir.join("dms/dms-colors.json")).ok()?;
    parse_palette(&raw, skin)
}

pub fn parse_dux_palette_bytes(raw: &[u8]) -> Option<(bool, HadalTheme)> {
    parse_palette(raw, Skin::MaterialExpressive)
}

fn parse_palette(raw: &[u8], skin: Skin) -> Option<(bool, HadalTheme)> {
    let data: serde_json::Value = serde_json::from_slice(raw).ok()?;
    // Follow wallpaper changes but never switch Slipstream to a light surface.
    let mode = match skin {
        Skin::Slipstream => "dark",
        Skin::MaterialExpressive => data["mode"].as_str()?,
    };
    let colors = &data["colors"][mode];
    let color = |name: &str| -> Option<Hsla> {
        let hex = colors[name].as_str()?.strip_prefix('#')?;
        if hex.len() != 6 {
            return None;
        }
        Some(rgb(u32::from_str_radix(hex, 16).ok()?).into())
    };
    let dark = mode == "dark";
    let mut theme = HadalTheme::resolve(dark);
    theme.surface = color("surface")?;
    theme.panel = color("surface_container")?;
    theme.soft = color("surface_container_high")?;
    theme.select = color("primary_container")?;
    theme.ink = color("on_surface")?;
    theme.muted = color("on_surface_variant")?;
    theme.line = color("outline_variant")?;
    theme.frame = theme.line;
    theme.accent = color("primary")?;
    theme.on_accent = color("on_primary")?;
    theme.accent_hover = theme.accent;
    theme.accent_hover.l = if dark {
        (theme.accent.l * 1.08).min(0.95)
    } else {
        (theme.accent.l * 0.90).max(0.05)
    };
    if let Some(err) = color("error") {
        theme.danger = err;
        theme.danger_hover = err;
        theme.danger_hover.l = if dark {
            (err.l * 1.06).min(0.95)
        } else {
            (err.l * 0.90).max(0.05)
        };
    }
    if let Some(err_bg) = color("error_container") {
        theme.danger_bg = err_bg;
    }
    if let Some(on_err) = color("on_error") {
        theme.on_danger = on_err;
    }
    if skin == Skin::Slipstream {
        theme.skin = skin;
        theme.frame = color("surface_container_lowest").unwrap_or_else(|| {
            let mut frame = theme.surface;
            frame.l *= 0.65;
            frame
        });
        theme.ok = theme.accent;
        theme.ok_fg = theme.accent;
        theme.ok_bg = theme.frame;
        theme.link = theme.accent;
        theme.link_bg = theme.frame;
        theme.warn = theme.accent;
        theme.warn_bg = theme.frame;
    }
    Some((dark, theme))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dms_colors_json_dark_and_light() {
        let sample = br##"{
            "mode": "dark",
            "colors": {
                "dark": {
                    "surface": "#1a1110",
                    "surface_container": "#261c1b",
                    "surface_container_high": "#312625",
                    "primary_container": "#4a0e0e",
                    "on_surface": "#f1dedc",
                    "on_surface_variant": "#d8c2be",
                    "outline_variant": "#534341",
                    "primary": "#f44336",
                    "on_primary": "#000000",
                    "error": "#f2b8b5",
                    "error_container": "#8c1d18",
                    "on_error": "#601410"
                }
            }
        }"##;
        let (dark, theme) = parse_dux_palette_bytes(sample).expect("valid dux palette");
        assert!(dark);
        assert_eq!(theme.surface, Hsla::from(rgb(0x001a_1110)));
        assert_eq!(theme.accent, Hsla::from(rgb(0x00f4_4336)));
        assert_eq!(theme.select, Hsla::from(rgb(0x004a_0e0e)));

        let mut data: serde_json::Value = serde_json::from_slice(sample).unwrap();
        data["mode"] = "light".into();
        data["colors"]["light"] = data["colors"]["dark"].clone();
        data["colors"]["light"]["surface"] = "#ffffff".into();
        let light = serde_json::to_vec(&data).unwrap();
        let (dark, material) = parse_dux_palette_bytes(&light).unwrap();
        assert!(!dark);
        assert_eq!(material.surface, Hsla::from(rgb(0xffffff)));
        let (dark, slip) = parse_palette(&light, Skin::Slipstream).unwrap();
        assert!(dark && slip.dark && slip.is_slipstream());
        assert_eq!(slip.surface, theme.surface);
        assert_eq!(slip.accent, theme.accent);
        assert_eq!(slip.ok, slip.accent);
        assert!(slip.frame.l < slip.surface.l);
    }
}
