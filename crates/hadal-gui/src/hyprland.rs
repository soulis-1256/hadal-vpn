use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;

pub const POPOVER_APP_ID: &str = "hadal-gui";
pub const POPOVER_W: i32 = 396;
pub const POPOVER_H: i32 = 560;
const EDGE_GAP: i32 = 10;
const BAR_BAND: i32 = 56;

/// Computed tray popover placement result (matching LightNote's deterministic tray anchoring).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopoverPlacement {
    /// Target top-left `(x, y)` in Hyprland logical monitor coordinates.
    pub pos: (i32, i32),
    /// Exact tray click coordinate when opened from the tray icon or bar edge, remembered
    /// so subsequent non-tray opens return to the exact same tray icon.
    pub tray_click_pos: Option<(i32, i32)>,
}

/// Abstraction over Hyprland IPC/CLI interactions for unit-testing popover placement & rule syncing.
pub trait HyprlandTransport: Send + Sync {
    fn is_hyprland(&self) -> bool;
    fn query_raw_json(&self, subcmd: &str) -> Option<String>;
    fn eval_lua(&self, lua: &str);
    fn current_pid(&self) -> u32;
    fn socket2_path(&self) -> Option<PathBuf>;
}

/// Real `hyprctl` + environment Hyprland transport.
pub struct SystemHyprlandTransport;

impl HyprlandTransport for SystemHyprlandTransport {
    fn is_hyprland(&self) -> bool {
        is_hyprland()
    }

    fn query_raw_json(&self, subcmd: &str) -> Option<String> {
        let out = Command::new("hyprctl").args([subcmd, "-j"]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8(out.stdout).ok()
    }

    fn eval_lua(&self, lua: &str) {
        let lua_ok = Command::new("hyprctl")
            .args(["eval", lua])
            .output()
            .is_ok_and(|out| {
                if !out.status.success() {
                    return false;
                }
                let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
                !text.contains("unknown request") && !text.contains("invalid")
            });
        if !lua_ok && let Some(batch) = legacy_batch_fallback_for_lua(lua) {
            let _ = Command::new("hyprctl").args(["--batch", &batch]).output();
        }
    }

    fn current_pid(&self) -> u32 {
        std::process::id()
    }

    fn socket2_path(&self) -> Option<PathBuf> {
        hyprland_socket2_path()
    }
}

#[derive(Debug, Deserialize)]
struct HyprMonitor {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: f64,
    #[serde(default)]
    transform: i32,
    #[serde(default)]
    reserved: [i32; 4], // [left, top, right, bottom]
    #[serde(default)]
    focused: bool,
}

#[derive(Debug, Deserialize)]
struct HyprCursor {
    x: i32,
    y: i32,
}

#[derive(Debug, Deserialize)]
struct HyprClient {
    address: String,
    pid: u32,
    #[serde(default)]
    mapped: bool,
    #[serde(default)]
    tags: Vec<String>,
}

pub fn is_hyprland() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
}

fn logical_size(m: &HyprMonitor) -> (i32, i32) {
    let scale = if m.scale > 0.05 { m.scale } else { 1.0 };
    let (w, h) = if m.transform % 2 == 1 {
        (m.height, m.width)
    } else {
        (m.width, m.height)
    };
    (
        ((w as f64) / scale).round() as i32,
        ((h as f64) / scale).round() as i32,
    )
}

#[derive(Debug, PartialEq, Eq)]
pub enum Socket2Action {
    ConfigReloaded,
    HadalWindowOpened,
    Ignore,
}

pub fn classify_socket2_event(line: &str) -> Socket2Action {
    let trimmed = line.trim();
    if trimmed == "configreloaded" || trimmed.starts_with("configreloaded>>") {
        return Socket2Action::ConfigReloaded;
    }
    if let Some(rest) = trimmed.strip_prefix("openwindow>>") {
        let mut parts = rest.splitn(4, ',');
        let _addr = parts.next();
        let _ws = parts.next();
        if let Some(class) = parts.next()
            && matches!(class, "hadal-gui" | "Hadal-gui" | "com.hadalvpn.app")
        {
            return Socket2Action::HadalWindowOpened;
        }
    }
    Socket2Action::Ignore
}

pub fn build_popover_rule_lua(initial_pos: Option<(i32, i32)>) -> String {
    let move_field = match initial_pos {
        Some((x, y)) => format!(", move = \"{x} {y}\""),
        None => String::new(),
    };
    format!(
        "local rule = {{ \
            name = \"hadal-vpn-popover\", \
            match = {{ class = \"^(hadal-gui|Hadal-gui|com\\\\.hadalvpn\\\\.app)$\" }}, \
            float = true, \
            pin = true, \
            border_size = 0, \
            rounding = 0, \
            opaque = false, \
            no_shadow = true, \
            no_blur = true, \
            tag = \"+nobar\", \
            min_size = {{ {POPOVER_W}, {POPOVER_H} }}, \
            max_size = {{ {POPOVER_W}, {POPOVER_H} }}, \
            size = {{ {POPOVER_W}, {POPOVER_H} }}{move_field} \
        }} \
        if hl.plugin and hl.plugin.hyprbars then \
            rule[\"hyprbars:no_bar\"] = true \
        end \
        hl.window_rule(rule)"
    )
}

/// Fallback `hyprctl --batch` command sequence for older Hyprland releases (< 0.55) that do not
/// support `hyprctl eval` Lua scripting.
pub fn build_legacy_popover_rules_batch(initial_pos: Option<(i32, i32)>) -> String {
    let cls = "^(hadal-gui|Hadal-gui|com\\.hadalvpn\\.app)$";
    let mut cmds = vec![
        format!("keyword windowrulev2 float,class:{cls}"),
        format!("keyword windowrulev2 pin,class:{cls}"),
        format!("keyword windowrulev2 noborder,class:{cls}"),
        format!("keyword windowrulev2 rounding 0,class:{cls}"),
        format!("keyword windowrulev2 noshadow,class:{cls}"),
        format!("keyword windowrulev2 noblur,class:{cls}"),
        format!("keyword windowrulev2 size {POPOVER_W} {POPOVER_H},class:{cls}"),
        format!("keyword windowrulev2 minsize {POPOVER_W} {POPOVER_H},class:{cls}"),
        format!("keyword windowrulev2 maxsize {POPOVER_W} {POPOVER_H},class:{cls}"),
    ];
    if let Some((x, y)) = initial_pos {
        cmds.push(format!("keyword windowrulev2 move {x} {y},class:{cls}"));
    }
    cmds.join(" ; ")
}

fn legacy_batch_fallback_for_lua(lua: &str) -> Option<String> {
    if lua.contains("hl.window_rule") {
        let pos = lua
            .split("move = \"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .and_then(|coords| {
                let mut it = coords.split_whitespace();
                Some((it.next()?.parse::<i32>().ok()?, it.next()?.parse::<i32>().ok()?))
            });
        return Some(build_legacy_popover_rules_batch(pos));
    }
    if let Some(addr_part) = lua.split("address:").nth(1)
        && let Some(addr) = addr_part.split('"').next()
        && lua.contains("hl.dsp.window.move")
    {
        let coords = lua
            .split("hl.dsp.window.move({ x = ")
            .nth(1)
            .and_then(|s| {
                let x = s.split(',').next()?.trim().parse::<i32>().ok()?;
                let y = s
                    .split("y = ")
                    .nth(1)?
                    .split(',')
                    .next()?
                    .trim()
                    .parse::<i32>()
                    .ok()?;
                Some((x, y))
            });
        if let Some((x, y)) = coords {
            return Some(format!(
                "dispatch resizewindowpixel exact {POPOVER_W} {POPOVER_H},address:{addr} ; \
                 dispatch movewindowpixel exact {x} {y},address:{addr} ; \
                 dispatch focuswindow address:{addr}"
            ));
        }
    }
    None
}

fn build_reapply_window_lua(address: &str) -> String {
    format!(
        "local w = hl.get_window(\"address:{address}\") \
         if w then \
           pcall(function() hl.dispatch(hl.dsp.window.tag({{ tag = \"+nobar\", window = w }})) end) \
           pcall(function() hl.dispatch(hl.dsp.window.tag({{ tag = \"+hadalreapply\", window = w }})) end) \
           pcall(function() hl.dispatch(hl.dsp.window.tag({{ tag = \"-hadalreapply\", window = w }})) end) \
         end"
    )
}

fn point_in_monitor(pt: (i32, i32), m: &HyprMonitor) -> bool {
    let (lw, lh) = logical_size(m);
    pt.0 >= m.x && pt.0 < m.x + lw && pt.1 >= m.y && pt.1 < m.y + lh
}

fn point_near_reserved_bar(pt: (i32, i32), m: &HyprMonitor) -> bool {
    let (lw, lh) = logical_size(m);
    let [r_left, r_top, r_right, r_bottom] = m.reserved;
    let (px, py) = pt;
    (r_top > 0 && py <= m.y + r_top + BAR_BAND)
        || (r_bottom > 0 && py >= m.y + lh - r_bottom - BAR_BAND)
        || (r_left > 0 && px <= m.x + r_left + BAR_BAND)
        || (r_right > 0 && px >= m.x + lw - r_right - BAR_BAND)
}

/// Anchors the popover cleanly beside an exact tray coordinate `(ax, ay)` on `mon`,
/// handling top, bottom, left, right, and floating/auto-hide bars without overlapping the icon
/// (exact port of LightNote's `place_beside_tray_point`).
fn place_beside_tray_point(pt: (i32, i32), mon: &HyprMonitor) -> (i32, i32) {
    let (lw, lh) = logical_size(mon);
    let [r_left, r_top, r_right, r_bottom] = mon.reserved;
    let min_x = mon.x + r_left + EDGE_GAP;
    let max_x = (mon.x + lw - r_right - POPOVER_W - EDGE_GAP).max(min_x);
    let min_y = mon.y + r_top + EDGE_GAP;
    let max_y = (mon.y + lh - r_bottom - POPOVER_H - EDGE_GAP).max(min_y);
    let (ax, ay) = pt;

    // 1. Prefer the monitor's reserved panel edge when the tray click lies on/near it.
    if r_top > 0 && ay <= mon.y + r_top + BAR_BAND {
        return ((ax - POPOVER_W / 2).clamp(min_x, max_x), min_y);
    }
    if r_bottom > 0 && ay >= mon.y + lh - r_bottom - BAR_BAND {
        return ((ax - POPOVER_W / 2).clamp(min_x, max_x), max_y);
    }
    if r_left > 0 && ax <= mon.x + r_left + BAR_BAND {
        return (min_x, (ay - POPOVER_H / 2).clamp(min_y, max_y));
    }
    if r_right > 0 && ax >= mon.x + lw - r_right - BAR_BAND {
        return (max_x, (ay - POPOVER_H / 2).clamp(min_y, max_y));
    }

    // 2. Floating / auto-hide / overlay bar (no reserved strut): open beside the nearest screen edge.
    let d_top = (ay - mon.y).max(0);
    let d_bottom = (mon.y + lh - ay).max(0);
    let d_left = (ax - mon.x).max(0);
    let d_right = (mon.x + lw - ax).max(0);
    let min_edge = d_top.min(d_bottom).min(d_left).min(d_right);

    if min_edge == d_top {
        (
            (ax - POPOVER_W / 2).clamp(min_x, max_x),
            (ay + EDGE_GAP).clamp(min_y, max_y),
        )
    } else if min_edge == d_bottom {
        (
            (ax - POPOVER_W / 2).clamp(min_x, max_x),
            (ay - POPOVER_H - EDGE_GAP).clamp(min_y, max_y),
        )
    } else if min_edge == d_left {
        (
            (ax + EDGE_GAP).clamp(min_x, max_x),
            (ay - POPOVER_H / 2).clamp(min_y, max_y),
        )
    } else {
        (
            (ax - POPOVER_W - EDGE_GAP).clamp(min_x, max_x),
            (ay - POPOVER_H / 2).clamp(min_y, max_y),
        )
    }
}

/// Pure deterministic placement calculator shared by live Hyprland queries and unit tests
/// (exact port of LightNote's `compute_placement_from_data`).
fn compute_placement_from_data(
    monitors: &[HyprMonitor],
    cursor: Option<(i32, i32)>,
    remembered_tray: Option<(i32, i32)>,
    from_tray: bool,
) -> Option<PopoverPlacement> {
    if monitors.is_empty() {
        return None;
    }

    // When opened directly from a tray icon click, the live cursor IS the tray icon!
    if from_tray
        && let Some(pt) = cursor
        && let Some(mon) = monitors.iter().find(|m| point_in_monitor(pt, m))
    {
        return Some(PopoverPlacement {
            pos: place_beside_tray_point(pt, mon),
            tray_click_pos: Some(pt),
        });
    }

    // If the cursor is currently on a reserved bar edge, track that bar position too.
    if let Some(pt) = cursor
        && let Some(mon) = monitors.iter().find(|m| point_in_monitor(pt, m))
        && point_near_reserved_bar(pt, mon)
    {
        return Some(PopoverPlacement {
            pos: place_beside_tray_point(pt, mon),
            tray_click_pos: Some(pt),
        });
    }

    // Otherwise reuse the last remembered tray icon position if still inside an active monitor.
    if let Some(pt) = remembered_tray
        && let Some(mon) = monitors.iter().find(|m| point_in_monitor(pt, m))
    {
        return Some(PopoverPlacement {
            pos: place_beside_tray_point(pt, mon),
            tray_click_pos: None,
        });
    }

    // Cold-start fallback (e.g. CLI `--show` before first tray click): deterministically align
    // to the system bar's standard tray corner on the active/focused monitor.
    let mon = cursor
        .and_then(|pt| monitors.iter().find(|m| point_in_monitor(pt, m)))
        .or_else(|| monitors.iter().find(|m| m.focused))
        .unwrap_or(&monitors[0]);

    let (lw, lh) = logical_size(mon);
    let [r_left, r_top, r_right, r_bottom] = mon.reserved;
    let min_x = mon.x + r_left + EDGE_GAP;
    let max_x = (mon.x + lw - r_right - POPOVER_W - EDGE_GAP).max(min_x);
    let min_y = mon.y + r_top + EDGE_GAP;
    let max_y = (mon.y + lh - r_bottom - POPOVER_H - EDGE_GAP).max(min_y);

    let pos = if r_top > 0 && r_bottom == 0 {
        (max_x, min_y)
    } else if r_bottom > 0 && r_top == 0 {
        (max_x, max_y)
    } else if r_left > 0 && r_right == 0 {
        (min_x, max_y)
    } else {
        (max_x, max_y)
    };

    Some(PopoverPlacement {
        pos,
        tray_click_pos: None,
    })
}

/// Injectable Hyprland popover layout & rule controller.
pub struct HyprlandController {
    transport: Arc<dyn HyprlandTransport>,
}

impl HyprlandController {
    pub fn new(transport: Arc<dyn HyprlandTransport>) -> Self {
        Self { transport }
    }

    fn query_json<T: for<'de> Deserialize<'de>>(&self, subcmd: &str) -> Option<T> {
        let raw = self.transport.query_raw_json(subcmd)?;
        serde_json::from_str(&raw).ok()
    }

    /// Computes exact tray-anchored popover placement (exact LightNote placement logic).
    pub fn compute_tray_placement(
        &self,
        remembered_tray: Option<(i32, i32)>,
        from_tray: bool,
    ) -> Option<PopoverPlacement> {
        if !self.transport.is_hyprland() {
            return None;
        }
        let monitors: Vec<HyprMonitor> = self.query_json("monitors")?;
        let cursor = self
            .query_json::<HyprCursor>("cursorpos")
            .map(|c| (c.x, c.y));
        compute_placement_from_data(&monitors, cursor, remembered_tray, from_tray)
    }

    pub fn compute_tray_popover_pos(&self, click_hint: Option<(i32, i32)>) -> Option<(i32, i32)> {
        if !self.transport.is_hyprland() {
            return None;
        }
        let monitors: Vec<HyprMonitor> = self.query_json("monitors")?;
        let hint = click_hint.filter(|&(x, y)| x > 0 || y > 0);
        let cursor = hint.or_else(|| {
            self.query_json::<HyprCursor>("cursorpos")
                .map(|c| (c.x, c.y))
        });
        compute_placement_from_data(&monitors, cursor, None, hint.is_some()).map(|p| p.pos)
    }

    pub fn install_popover_rule(&self, initial_pos: Option<(i32, i32)>) {
        if !self.transport.is_hyprland() {
            return;
        }
        let lua = build_popover_rule_lua(initial_pos);
        self.transport.eval_lua(&lua);
    }

    pub fn reapply_popover_to_open_windows(&self) {
        if !self.transport.is_hyprland() {
            return;
        }
        let my_pid = self.transport.current_pid();
        let Some(clients) = self.query_json::<Vec<HyprClient>>("clients") else {
            return;
        };
        for win in clients.into_iter().filter(|c| c.pid == my_pid && c.mapped) {
            self.transport.eval_lua(&build_reapply_window_lua(&win.address));
        }
    }

    /// Snaps the newly mapped popover directly to the already-computed `pos` (exact LightNote flow,
    /// never feeding `pos` back as a cursor coordinate).
    pub fn snap_window_to_pos_with_attempts(
        &self,
        pos: (i32, i32),
        attempts: usize,
        poll_delay: Duration,
    ) -> bool {
        if !self.transport.is_hyprland() {
            return false;
        }
        let (nx, ny) = pos;
        let my_pid = self.transport.current_pid();

        for _ in 0..attempts {
            if let Some(clients) = self.query_json::<Vec<HyprClient>>("clients")
                && let Some(win) = clients.into_iter().find(|c| c.pid == my_pid && c.mapped)
            {
                let needs_reapply = !win.tags.iter().any(|t| t.trim_end_matches('*') == "nobar");
                if needs_reapply {
                    self.install_popover_rule(Some((nx, ny)));
                }
                let reapply_prefix = if needs_reapply {
                    "pcall(function() hl.dispatch(hl.dsp.window.tag({ tag = \"+nobar\", window = w })) end) \
                     pcall(function() hl.dispatch(hl.dsp.window.tag({ tag = \"+hadalreapply\", window = w })) end) \
                     pcall(function() hl.dispatch(hl.dsp.window.tag({ tag = \"-hadalreapply\", window = w })) end) "
                } else {
                    ""
                };
                let lua = format!(
                    "local w = hl.get_window(\"address:{}\") \
                     if w then \
                       {reapply_prefix}\
                       pcall(function() hl.dispatch(hl.dsp.window.resize({{ x = {POPOVER_W}, y = {POPOVER_H}, window = w }})) end) \
                       pcall(function() hl.dispatch(hl.dsp.window.move({{ x = {nx}, y = {ny}, window = w }})) end) \
                       pcall(function() hl.dispatch(hl.dsp.focus({{ window = w }})) end) \
                     end",
                    win.address
                );
                self.transport.eval_lua(&lua);
                return true;
            }
            if !poll_delay.is_zero() {
                std::thread::sleep(poll_delay);
            }
        }
        false
    }

    pub fn snap_window_to_tray_with_attempts(
        &self,
        click_hint: Option<(i32, i32)>,
        attempts: usize,
        poll_delay: Duration,
    ) -> bool {
        let Some(pos) = self.compute_tray_popover_pos(click_hint) else {
            return false;
        };
        self.snap_window_to_pos_with_attempts(pos, attempts, poll_delay)
    }

    pub fn handle_socket2_event(&self, line: &str) {
        match classify_socket2_event(line) {
            Socket2Action::ConfigReloaded => {
                self.install_popover_rule(None);
                self.reapply_popover_to_open_windows();
            }
            Socket2Action::HadalWindowOpened => {
                let my_pid = self.transport.current_pid();
                if let Some(clients) = self.query_json::<Vec<HyprClient>>("clients") {
                    for win in clients.into_iter().filter(|c| c.pid == my_pid && c.mapped) {
                        if !win.tags.iter().any(|t| t.trim_end_matches('*') == "nobar") {
                            self.install_popover_rule(None);
                            self.transport.eval_lua(&build_reapply_window_lua(&win.address));
                        }
                    }
                }
            }
            Socket2Action::Ignore => {}
        }
    }
}

pub fn compute_tray_placement(
    remembered_tray: Option<(i32, i32)>,
    from_tray: bool,
) -> Option<PopoverPlacement> {
    HyprlandController::new(Arc::new(SystemHyprlandTransport))
        .compute_tray_placement(remembered_tray, from_tray)
}

pub fn compute_tray_popover_pos(click_hint: Option<(i32, i32)>) -> Option<(i32, i32)> {
    HyprlandController::new(Arc::new(SystemHyprlandTransport)).compute_tray_popover_pos(click_hint)
}

pub fn install_popover_rule(initial_pos: Option<(i32, i32)>) {
    HyprlandController::new(Arc::new(SystemHyprlandTransport)).install_popover_rule(initial_pos);
}

/// A forced Hyprland resize can change the layout box even after GPUI
/// restores its buffer. Only correct our own floating window, without moving
/// it to the tray or stealing focus.
pub(crate) fn restore_popover_size() {
    let pid = std::process::id();
    SystemHyprlandTransport.eval_lua(&format!(
        "local w = hl.get_window('pid:{pid}') \
         if w and w.mapped and w.floating and w.class == '{POPOVER_APP_ID}' \
            and (w.size.x ~= {POPOVER_W} or w.size.y ~= {POPOVER_H}) then \
           hl.dispatch(hl.dsp.window.resize({{ x = {POPOVER_W}, y = {POPOVER_H}, relative = false, window = w }})) \
         end"
    ));
}

/// Polls briefly after mapping `hadal-gui` and snaps its exact size, tray coordinates,
/// `+nobar` tag, and focus via Hyprland Lua dispatch (matching LightNote's `snap_popover_window_async`).
pub fn snap_popover_window_async(pos: (i32, i32), tokio: &tokio::runtime::Handle) {
    if !is_hyprland() {
        return;
    }
    tokio.spawn_blocking(move || {
        let _ = HyprlandController::new(Arc::new(SystemHyprlandTransport))
            .snap_window_to_pos_with_attempts(pos, 35, Duration::from_millis(20));
    });
}

fn hyprland_socket2_path() -> Option<PathBuf> {
    let sig = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime =
        dirs::runtime_dir().or_else(|| std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from))?;
    Some(runtime.join("hypr").join(sig).join(".socket2.sock"))
}

/// Keep the Hyprland popover rule installed across config reloads so Hyprbars never attaches.
pub fn spawn_rule_watcher(tokio: &tokio::runtime::Handle) {
    let transport: Arc<dyn HyprlandTransport> = Arc::new(SystemHyprlandTransport);
    if !transport.is_hyprland() {
        return;
    }

    tokio.spawn(async move {
        let controller = Arc::new(HyprlandController::new(transport.clone()));
        let init_ctrl = controller.clone();
        let _ = tokio::task::spawn_blocking(move || {
            init_ctrl.install_popover_rule(None);
            init_ctrl.reapply_popover_to_open_windows();
        })
        .await;

        let Some(sock_path) = transport.socket2_path() else {
            return;
        };

        loop {
            match UnixStream::connect(&sock_path).await {
                Ok(stream) => {
                    let mut lines = BufReader::new(stream).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let c = controller.clone();
                        let _ = tokio::task::spawn_blocking(move || c.handle_socket2_event(&line))
                            .await;
                    }
                }
                Err(_) => {
                    if !transport.is_hyprland() {
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeHyprland {
        active: bool,
        monitors_json: String,
        cursor_json: String,
        clients_json: String,
        evals: Mutex<Vec<String>>,
    }

    impl HyprlandTransport for FakeHyprland {
        fn is_hyprland(&self) -> bool {
            self.active
        }
        fn query_raw_json(&self, subcmd: &str) -> Option<String> {
            match subcmd {
                "monitors" => Some(self.monitors_json.clone()),
                "cursorpos" => Some(self.cursor_json.clone()),
                "clients" => Some(self.clients_json.clone()),
                _ => None,
            }
        }
        fn eval_lua(&self, lua: &str) {
            self.evals.lock().unwrap().push(lua.to_string());
        }
        fn current_pid(&self) -> u32 {
            4242
        }
        fn socket2_path(&self) -> Option<PathBuf> {
            None
        }
    }

    #[test]
    fn rule_lua_guards_hyprbars_plugin_and_matches_classes() {
        let lua = build_popover_rule_lua(Some((100, 200)));
        assert!(lua.contains("if hl.plugin and hl.plugin.hyprbars then"));
        assert!(lua.contains("rule[\"hyprbars:no_bar\"] = true"));
        for rule in [lua.as_str(), include_str!("../../../contrib/hyprland-hadal.lua")] {
            for key in ["min_size", "max_size"] {
                assert!(rule.contains(&format!("{key} = {{ {POPOVER_W}, {POPOVER_H} }}")));
            }
            assert!(rule.contains("rounding = 0"));
            assert!(rule.contains("opaque = false"));
            assert!(rule.contains("no_shadow = true"));
            assert!(rule.contains("no_blur = true"));
        }
        assert!(lua.contains("tag = \"+nobar\""));
        assert!(lua.contains("move = \"100 200\""));
        assert!(lua.contains("hadal-gui|Hadal-gui|com\\\\.hadalvpn\\\\.app"));
    }

    #[test]
    fn classifies_socket2_reload_and_hadal_openwindow() {
        assert_eq!(
            classify_socket2_event("configreloaded>>"),
            Socket2Action::ConfigReloaded
        );
        assert_eq!(
            classify_socket2_event("openwindow>>55e11,2,hadal-gui,Hadal VPN"),
            Socket2Action::HadalWindowOpened
        );
        assert_eq!(
            classify_socket2_event("openwindow>>55e11,2,com.hadalvpn.app,Hadal VPN"),
            Socket2Action::HadalWindowOpened
        );
        assert_eq!(
            classify_socket2_event("openwindow>>55e11,1,ghostty,Terminal"),
            Socket2Action::Ignore
        );
    }

    #[test]
    fn computes_scaled_popover_pos_above_bottom_bar_and_snaps_window() {
        let fake = Arc::new(FakeHyprland {
            active: true,
            monitors_json: r#"[{"x":0,"y":0,"width":2560,"height":1440,"scale":1.0,"transform":0,"reserved":[0,0,0,40],"focused":true}]"#.into(),
            cursor_json: r#"{"x":2400,"y":1420}"#.into(),
            clients_json: r#"[{"address":"0xabc","pid":4242,"mapped":true,"tags":[]}]"#.into(),
            evals: Mutex::new(Vec::new()),
        });
        let ctrl = HyprlandController::new(fake.clone());
        let pos = ctrl.compute_tray_popover_pos(Some((2400, 1420))).unwrap();
        // Max x = 2560 - 0 - POPOVER_W - 10; y = 1440 - 40 - POPOVER_H - 10
        assert_eq!(pos, (2560 - POPOVER_W - 10, 1440 - 40 - POPOVER_H - 10));

        assert!(ctrl.snap_window_to_tray_with_attempts(Some((2400, 1420)), 2, Duration::ZERO));
        let evals = fake.evals.lock().unwrap();
        assert_eq!(evals.len(), 2); // install_popover_rule + snap move/focus
        assert!(evals[1].contains(&format!("x = {}, y = {}", pos.0, pos.1)));
        assert!(evals[1].contains("+nobar"));
    }

    #[test]
    fn centers_directly_above_tray_icon_and_remembers_position_across_reopens() {
        let fake = Arc::new(FakeHyprland {
            active: true,
            monitors_json: r#"[{"x":1080,"y":429,"width":2560,"height":1440,"scale":1.0,"transform":0,"reserved":[0,0,0,50],"focused":true}]"#.into(),
            cursor_json: r#"{"x":3000,"y":1845}"#.into(),
            clients_json: r#"[{"address":"0xabc","pid":4242,"mapped":true,"tags":["nobar*"]}]"#.into(),
            evals: Mutex::new(Vec::new()),
        });
        let ctrl = HyprlandController::new(fake.clone());
        let placed = ctrl.compute_tray_placement(None, true).unwrap();
        // Centered right above cursor x=3000 (3000 - 396/2 = 2802), NOT hardcoded right edge (3234)!
        let expected_y = 429 + 1440 - 50 - POPOVER_H - EDGE_GAP;
        assert_eq!(placed.pos, (3000 - POPOVER_W / 2, expected_y));
        assert_eq!(placed.tray_click_pos, Some((3000, 1845)));

        // Reopening with cursor away from the bar reuses remembered tray icon position.
        let fake_away = Arc::new(FakeHyprland {
            active: true,
            monitors_json: fake.monitors_json.clone(),
            cursor_json: r#"{"x":2000,"y":900}"#.into(),
            clients_json: fake.clients_json.clone(),
            evals: Mutex::new(Vec::new()),
        });
        let ctrl_away = HyprlandController::new(fake_away);
        let reopened = ctrl_away
            .compute_tray_placement(placed.tray_click_pos, false)
            .unwrap();
        assert_eq!(reopened.pos, placed.pos);

        // Snapping directly to `placed.pos` moves to `placed.pos` without recomputing or re-tagging `nobar*`.
        assert!(ctrl.snap_window_to_pos_with_attempts(placed.pos, 2, Duration::ZERO));
        let evals = fake.evals.lock().unwrap();
        assert_eq!(evals.len(), 1);
        assert!(evals[0].contains(&format!("x = {}, y = {}", placed.pos.0, placed.pos.1)));
        assert!(!evals[0].contains("+hadalreapply"));
    }

    #[test]
    fn legacy_batch_fallback_handles_rules_and_window_snap() {
        let lua_rule = build_popover_rule_lua(Some((1200, 820)));
        let batch = legacy_batch_fallback_for_lua(&lua_rule).expect("legacy rule batch");
        assert!(batch.contains("keyword windowrulev2 float,class:"));
        assert!(batch.contains(&format!("size {POPOVER_W} {POPOVER_H}")));
        assert!(batch.contains("move 1200 820"));

        let snap_lua = r#"
            hl.dispatch(hl.dsp.window.move({ x = 1200, y = 820, window = "address:0xabc" }))
        "#;
        let snap_batch = legacy_batch_fallback_for_lua(snap_lua).expect("legacy snap batch");
        assert!(snap_batch.contains("dispatch movewindowpixel exact 1200 820,address:0xabc"));
        assert!(snap_batch.contains("dispatch focuswindow address:0xabc"));
    }
}
