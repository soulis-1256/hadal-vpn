use std::borrow::Cow;

use gpui::{App, AssetSource, Result, SharedString};

include!(concat!(env!("OUT_DIR"), "/flags_table.rs"));

// Bundled static SIL OFL 1.1 fonts (Plus Jakarta Sans for M3E UI + JetBrains Mono for metrics/IPs).
const FONT_UI_REGULAR: &[u8] = include_bytes!("../assets/fonts/PlusJakartaSans-Regular.ttf");
const FONT_UI_MEDIUM: &[u8] = include_bytes!("../assets/fonts/PlusJakartaSans-Medium.ttf");
const FONT_UI_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/PlusJakartaSans-SemiBold.ttf");
const FONT_UI_BOLD: &[u8] = include_bytes!("../assets/fonts/PlusJakartaSans-Bold.ttf");
const FONT_MONO_REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
const FONT_MONO_MEDIUM: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf");
const FONT_MONO_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-SemiBold.ttf");

/// Registers all bundled OFL fonts with GPUI's text system at startup.
pub fn register_bundled_fonts(cx: &App) {
    let fonts = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/BarlowCondensed-Medium.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/BarlowCondensed-Bold.ttf").as_slice()),
        Cow::Borrowed(
            include_bytes!("../assets/fonts/BarlowCondensed-ExtraBoldItalic.ttf").as_slice(),
        ),
        Cow::Borrowed(FONT_UI_REGULAR),
        Cow::Borrowed(FONT_UI_MEDIUM),
        Cow::Borrowed(FONT_UI_SEMIBOLD),
        Cow::Borrowed(FONT_UI_BOLD),
        Cow::Borrowed(FONT_MONO_REGULAR),
        Cow::Borrowed(FONT_MONO_MEDIUM),
        Cow::Borrowed(FONT_MONO_SEMIBOLD),
    ];
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        tracing::warn!("failed to register bundled OFL fonts: {err}");
    }
}

/// Normalizes an ISO 3166-1 alpha-2 country code for flag lookup (matching `Flag.tsx`).
#[must_use]
pub fn normalize_flag_code(raw: Option<&str>) -> Option<String> {
    let cleaned = raw?.trim().to_ascii_uppercase();
    if cleaned.len() != 2 || !cleaned.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    Some(match cleaned.as_str() {
        "UK" => "GB".to_string(),
        "EL" => "GR".to_string(),
        other => other.to_string(),
    })
}

/// Asset source supplying embedded Lucide 24×24 stroke icons, the canonical Hadal squid
/// brand mark, and all 266 full-color 3×2 country flag SVGs.
#[derive(Debug, Clone, Copy, Default)]
pub struct HadalAssets;

impl AssetSource for HadalAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        // Vertical labels outlined from the bundled Barlow Condensed ExtraBold Italic.
        let label: Option<&[u8]> = match path {
            "rail/home.svg" => Some(include_bytes!("../assets/rail/home.svg")),
            "rail/boost.svg" => Some(include_bytes!("../assets/rail/boost.svg")),
            "rail/split.svg" => Some(include_bytes!("../assets/rail/split.svg")),
            "rail/settings.svg" => Some(include_bytes!("../assets/rail/settings.svg")),
            _ => None,
        };
        if let Some(bytes) = label {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if path == "icons/hadal-mark.svg" {
            return Ok(Some(Cow::Borrowed(HADAL_MARK_SVG)));
        }
        if let Some(name) = path
            .strip_prefix("icons/")
            .and_then(|rest| rest.strip_suffix(".svg"))
            && let Some(bytes) = lucide_icon_bytes(name)
        {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(code) = path
            .strip_prefix("flags/")
            .and_then(|rest| rest.strip_suffix(".svg"))
            && let Some(bytes) = flag_svg_bytes(code)
        {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        Ok(None)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path == "icons" {
            let mut items: Vec<SharedString> = ICON_NAMES
                .iter()
                .map(|n| SharedString::from(format!("icons/{n}.svg")))
                .collect();
            items.push(SharedString::from("icons/hadal-mark.svg"));
            return Ok(items);
        }
        Ok(Vec::new())
    }
}

/// Inner `<path>`/`<g>` geometry for the 32×32 Hadal squid emblem (shared by the in-app
/// `icons/hadal-mark.svg` asset and the dynamic Matugen-synced system tray icon).
pub const HADAL_SQUID_PATHS: &str = concat!(
    r#"<path fill-rule="evenodd" d="M16.05 1L5 11.5L8.5 14.5L11 11L8 19Q8 20 9.500 20.500H16.05ZM10.200 15Q14.200 15.500 15 19.500Q10.400 20 10.200 15Z"/>"#,
    r#"<path d="M16.05 19H10C9.500 23 7 23 4.500 24C2 25.500 1.500 28 2.500 30.500C3.500 27.500 6 27.500 8.500 26.500Q10 26 11 24.500C11 27 7.500 27.500 9 31.500C10 29 14 28 14 23.500H14.500V28L16.05 31.500Z"/>"#,
    r#"<g transform="matrix(-1 0 0 1 32 0)">"#,
    r#"<path fill-rule="evenodd" d="M16.05 1L5 11.5L8.5 14.5L11 11L8 19Q8 20 9.500 20.500H16.05ZM10.200 15Q14.200 15.500 15 19.500Q10.400 20 10.200 15Z"/>"#,
    r#"<path d="M16.05 19H10C9.500 23 7 23 4.500 24C2 25.500 1.500 28 2.500 30.500C3.500 27.500 6 27.500 8.500 26.500Q10 26 11 24.500C11 27 7.500 27.500 9 31.500C10 29 14 28 14 23.500H14.500V28L16.05 31.500Z"/>"#,
    r#"</g>"#,
);

/// Canonical Hadal squid mark (tinted cleanly via GPUI `svg().text_color(...)`).
const HADAL_MARK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32" fill="currentColor"><path fill-rule="evenodd" d="M16.05 1L5 11.5L8.5 14.5L11 11L8 19Q8 20 9.500 20.500H16.05ZM10.200 15Q14.200 15.500 15 19.500Q10.400 20 10.200 15Z"/><path d="M16.05 19H10C9.500 23 7 23 4.500 24C2 25.500 1.500 28 2.500 30.500C3.500 27.500 6 27.500 8.500 26.500Q10 26 11 24.500C11 27 7.500 27.500 9 31.500C10 29 14 28 14 23.500H14.500V28L16.05 31.500Z"/><g transform="matrix(-1 0 0 1 32 0)"><path fill-rule="evenodd" d="M16.05 1L5 11.5L8.5 14.5L11 11L8 19Q8 20 9.500 20.500H16.05ZM10.200 15Q14.200 15.500 15 19.500Q10.400 20 10.200 15Z"/><path d="M16.05 19H10C9.500 23 7 23 4.500 24C2 25.500 1.500 28 2.500 30.500C3.500 27.500 6 27.500 8.500 26.500Q10 26 11 24.500C11 27 7.500 27.500 9 31.500C10 29 14 28 14 23.500H14.500V28L16.05 31.500Z"/></g></svg>"#;

const ICON_NAMES: &[&str] = &[
    "check",
    "close",
    "copy",
    "down",
    "external-link",
    "gamepad-2",
    "git-branch",
    "globe",
    "info",
    "left",
    "lock",
    "log-out",
    "minus",
    "moon",
    "palette",
    "plus",
    "power",
    "power-off",
    "radar",
    "right",
    "search",
    "server",
    "settings",
    "shield",
    "sun",
    "sync",
    "unlock",
    "up",
    "warning",
    "wifi",
    "zap",
];

#[must_use]
pub const fn lucide_icon_bytes(name: &str) -> Option<&'static [u8]> {
    Some(match name.as_bytes() {
        b"check" => include_bytes!("../assets/icons/check.svg"),
        b"close" => include_bytes!("../assets/icons/close.svg"),
        b"copy" => include_bytes!("../assets/icons/copy.svg"),
        b"down" => include_bytes!("../assets/icons/down.svg"),
        b"external-link" => include_bytes!("../assets/icons/external-link.svg"),
        b"gamepad-2" => include_bytes!("../assets/icons/gamepad-2.svg"),
        b"git-branch" => include_bytes!("../assets/icons/git-branch.svg"),
        b"globe" => include_bytes!("../assets/icons/globe.svg"),
        b"info" => include_bytes!("../assets/icons/info.svg"),
        b"left" => include_bytes!("../assets/icons/left.svg"),
        b"lock" => include_bytes!("../assets/icons/lock.svg"),
        b"log-out" => include_bytes!("../assets/icons/log-out.svg"),
        b"minus" => include_bytes!("../assets/icons/minus.svg"),
        b"moon" => include_bytes!("../assets/icons/moon.svg"),
        b"palette" => include_bytes!("../assets/icons/palette.svg"),
        b"plus" => include_bytes!("../assets/icons/plus.svg"),
        b"power" => include_bytes!("../assets/icons/power.svg"),
        b"power-off" => include_bytes!("../assets/icons/power-off.svg"),
        b"radar" => include_bytes!("../assets/icons/radar.svg"),
        b"right" => include_bytes!("../assets/icons/right.svg"),
        b"search" => include_bytes!("../assets/icons/search.svg"),
        b"server" => include_bytes!("../assets/icons/server.svg"),
        b"settings" => include_bytes!("../assets/icons/settings.svg"),
        b"shield" => include_bytes!("../assets/icons/shield.svg"),
        b"sun" => include_bytes!("../assets/icons/sun.svg"),
        b"sync" => include_bytes!("../assets/icons/sync.svg"),
        b"unlock" => include_bytes!("../assets/icons/unlock.svg"),
        b"up" => include_bytes!("../assets/icons/up.svg"),
        b"warning" => include_bytes!("../assets/icons/warning.svg"),
        b"wifi" => include_bytes!("../assets/icons/wifi.svg"),
        b"zap" => include_bytes!("../assets/icons/zap.svg"),
        _ => return None,
    })
}
