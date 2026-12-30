#!/usr/bin/env bash
# Deterministic README screenshot generator for Hadal VPN.
#
# Captures all 3 README composite showcases from offline deterministic demo presets
# (never touching ~/.config/hadal, running hadald, or any live VPN connection):
#   - assets/hadal-slipstream.png      (Home, Gaming Boost, Split Tunneling — Slipstream)
#   - assets/hadal-material.png        (Home, Gaming Boost, Split Tunneling — Material Dark)
#   - assets/hadal-personalization.png (Material Light Settings + Dux Matugen Slipstream Home)
#
# Supports two Wayland capture backends:
#   - headless: isolated headless Sway + grim (+ Mesa Lavapipe software Vulkan when
#               no hardware GPU is present, e.g. GitHub Actions ubuntu-latest)
#   - hyprland: active local Hyprland session via hyprctl + dms/grim
#
# Usage:
#   scripts/capture-screenshots.sh                       # Auto-detect UI changes since last tag
#   scripts/capture-screenshots.sh --screenshots         # Force capture regardless of git diff
#   scripts/capture-screenshots.sh --no-screenshots      # Skip capture cleanly (exit 0)
#   scripts/capture-screenshots.sh --check               # Exit 0 if UI changed since base ref, 1 if not
#   scripts/capture-screenshots.sh --since <git-ref>     # Explicit git ref for UI change detection
#   scripts/capture-screenshots.sh --backend <auto|headless|hyprland>
#   scripts/capture-screenshots.sh --scale <N>           # Headless Wayland scale factor (default: 2)
#   scripts/capture-screenshots.sh --bin <path>          # Explicit hadal-gui binary path
#   scripts/capture-screenshots.sh --out-dir <dir>       # Output directory (default: assets)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$ROOT_DIR"

MODE="auto"       # auto | force | skip | check
BACKEND="auto"    # auto | headless | hyprland
SINCE_REF=""
BIN_PATH=""
OUT_DIR="assets"
HEADLESS_SCALE="${HADAL_SCREENSHOT_SCALE:-2}"
HEADLESS_OUT_W=1400
HEADLESS_OUT_H=1400
POPOVER_W=396
POPOVER_H=560
BG_HEX="#020308"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --screenshots|--force|--ui)
      MODE="force"
      shift
      ;;
    --no-screenshots|--skip)
      MODE="skip"
      shift
      ;;
    --check)
      MODE="check"
      shift
      ;;
    --since)
      SINCE_REF="${2:?--since requires a git ref}"
      shift 2
      ;;
    --backend)
      BACKEND="${2:?--backend requires auto, headless, or hyprland}"
      shift 2
      ;;
    --scale)
      HEADLESS_SCALE="${2:?--scale requires a numeric scale}"
      shift 2
      ;;
    --bin)
      BIN_PATH="${2:?--bin requires a path}"
      shift 2
      ;;
    --out-dir|-o)
      OUT_DIR="${2:?--out-dir requires a path}"
      shift 2
      ;;
    -h|--help)
      sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

case "$BACKEND" in
  auto|headless|hyprland) ;;
  *)
    echo "Error: invalid --backend '$BACKEND' (expected auto, headless, or hyprland)." >&2
    exit 2
    ;;
esac

UI_PATHS=(
  "crates/hadal-gui/src/views"
  "crates/hadal-gui/src/theme.rs"
  "crates/hadal-gui/src/demo.rs"
  "crates/hadal-gui/assets"
  "crates/hadal-gui/icons"
)

resolve_base_ref() {
  if [[ -n "$SINCE_REF" ]]; then
    printf '%s\n' "$SINCE_REF"
    return 0
  fi
  local head_tag
  head_tag="$(git tag --points-at HEAD --list 'v*' | sort -V | tail -n 1 || true)"
  if [[ -n "$head_tag" ]]; then
    git describe --tags --abbrev=0 --match 'v*' HEAD^ 2>/dev/null || true
  else
    git describe --tags --abbrev=0 --match 'v*' 2>/dev/null || true
  fi
}

ui_changed_since_base() {
  local base_ref
  base_ref="$(resolve_base_ref)"
  if [[ -z "$base_ref" ]]; then
    return 0
  fi
  if ! git diff --quiet "$base_ref" -- "${UI_PATHS[@]}"; then
    return 0
  fi
  if [[ -n "$(git ls-files --others --exclude-standard -- "${UI_PATHS[@]}")" ]]; then
    return 0
  fi
  return 1
}

if [[ "$MODE" == "skip" ]]; then
  echo "Skipping screenshot refresh (--no-screenshots)."
  exit 0
fi

if [[ "$MODE" == "check" ]]; then
  if ui_changed_since_base; then
    echo "UI changed since $(resolve_base_ref || echo initial commit) - screenshot refresh recommended."
    exit 0
  else
    echo "No UI changes detected since $(resolve_base_ref || echo initial commit)."
    exit 1
  fi
fi

if [[ "$MODE" == "auto" ]]; then
  if ! ui_changed_since_base; then
    echo "No UI changes since $(resolve_base_ref || echo initial commit) - skipping screenshots (pass --screenshots to force)."
    exit 0
  fi
  echo "UI changes detected since $(resolve_base_ref || echo initial commit) - refreshing screenshots in $OUT_DIR..."
fi

if [[ "$BACKEND" == "auto" ]]; then
  if [[ -z "${CI:-}" && -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]] && command -v hyprctl >/dev/null 2>&1 \
     && (command -v dms >/dev/null 2>&1 || command -v grim >/dev/null 2>&1); then
    BACKEND="hyprland"
  elif command -v sway >/dev/null 2>&1 && command -v swaymsg >/dev/null 2>&1 && command -v grim >/dev/null 2>&1; then
    BACKEND="headless"
  elif command -v hyprctl >/dev/null 2>&1 && (command -v dms >/dev/null 2>&1 || command -v grim >/dev/null 2>&1); then
    BACKEND="hyprland"
  else
    echo "Error: no supported Wayland capture backend found (need sway+swaymsg+grim for headless, or hyprctl+dms/grim for Hyprland)." >&2
    exit 1
  fi
fi

if [[ -z "$BIN_PATH" ]]; then
  if [[ -x "$ROOT_DIR/target/release/hadal-gui" ]]; then
    BIN_PATH="$ROOT_DIR/target/release/hadal-gui"
  elif [[ -x "$ROOT_DIR/target/debug/hadal-gui" ]]; then
    BIN_PATH="$ROOT_DIR/target/debug/hadal-gui"
  else
    echo "Building hadal-gui release binary..."
    cargo build --release -p hadal-gui
    BIN_PATH="$ROOT_DIR/target/release/hadal-gui"
  fi
fi

if [[ ! -x "$BIN_PATH" ]]; then
  echo "Error: hadal-gui binary is not executable: $BIN_PATH" >&2
  exit 1
fi
if ! command -v ffmpeg >/dev/null 2>&1 || ! command -v ffprobe >/dev/null 2>&1; then
  echo "Error: ffmpeg and ffprobe are required to composite screenshots." >&2
  exit 1
fi
if ! command -v python3 >/dev/null 2>&1; then
  echo "Error: python3 is required to composite screenshots cleanly." >&2
  exit 1
fi

CAPTURE_TOOL=""
if [[ "$BACKEND" == "hyprland" ]]; then
  if ! command -v hyprctl >/dev/null 2>&1; then
    echo "Error: hyprctl is required for --backend hyprland." >&2
    exit 1
  fi
  if command -v dms >/dev/null 2>&1; then
    CAPTURE_TOOL="dms"
  elif command -v grim >/dev/null 2>&1; then
    CAPTURE_TOOL="grim"
  else
    echo "Error: either 'dms' or 'grim' is required for Hyprland capture." >&2
    exit 1
  fi
else
  for cmd in sway swaymsg grim; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
      echo "Error: '$cmd' is required for --backend headless." >&2
      exit 1
    fi
  done
fi

TMP_DIR="$(mktemp -d /tmp/hadal-shots.XXXXXX)"
CHILD_PID=""
SWAY_PID=""
cleanup() {
  if [[ -n "$CHILD_PID" ]] && kill -0 "$CHILD_PID" 2>/dev/null; then
    kill "$CHILD_PID" 2>/dev/null || true
    wait "$CHILD_PID" 2>/dev/null || true
  fi
  if [[ -n "$SWAY_PID" ]] && kill -0 "$SWAY_PID" 2>/dev/null; then
    kill "$SWAY_PID" 2>/dev/null || true
    wait "$SWAY_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

ISO_CONFIG="$TMP_DIR/config"
ISO_DATA="$TMP_DIR/data"
ISO_CACHE="$TMP_DIR/cache"
mkdir -p "$ISO_CONFIG" "$ISO_DATA" "$ISO_CACHE/dms"

# Seed a deterministic Dux / Matugen red-and-obsidian palette inside the isolated XDG_CACHE_HOME
# so Material Light Settings shows the Dux Matugen switch and Matugen Slipstream Home renders its
# crimson desktop-synced palette identically in CI and local runs.
cat > "$ISO_CACHE/dms/dms-colors.json" <<'EOF'
{
  "mode": "dark",
  "colors": {
    "dark": {
      "surface": "#1a1110",
      "surface_container": "#261c1b",
      "surface_container_high": "#312625",
      "surface_container_lowest": "#140c0b",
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
}
EOF

# ── Hyprland capture backend ──────────────────────────────────────────────────

capture_preset_hyprland() {
  local preset="$1"
  local out_png="$TMP_DIR/${preset}.png"

  local park_lua
  park_lua="$(hyprctl monitors -j | python3 -c "
import json, sys
mons = json.load(sys.stdin)
m = next((x for x in mons if x.get('focused')), mons[0]) if mons else None
if m:
    print(f'hl.dispatch(hl.dsp.cursor.move({{ x = {m[\"x\"] + 2}, y = {m[\"y\"] + 2} }}))')
" 2>/dev/null || true)"
  if [[ -n "$park_lua" ]]; then
    hyprctl eval "$park_lua" >/dev/null 2>&1 || true
  fi

  XDG_CONFIG_HOME="$ISO_CONFIG" XDG_DATA_HOME="$ISO_DATA" XDG_CACHE_HOME="$ISO_CACHE" \
    "$BIN_PATH" --screenshot-demo "$preset" >"$TMP_DIR/${preset}.log" 2>&1 &
  CHILD_PID=$!

  local win_addr=""
  local win_geom=""
  for _ in $(seq 1 50); do
    win_info="$(hyprctl clients -j | python3 -c "
import json, sys
pid = int(sys.argv[1])
for c in json.load(sys.stdin):
    if c.get('pid') == pid and c.get('size', [0, 0])[0] > 100:
        x, y = c['at']
        w, h = c['size']
        print(f\"{c['address']} {x},{y} {w}x{h}\")
        break
" "$CHILD_PID")"
    if [[ -n "$win_info" ]]; then
      win_addr="${win_info%% *}"
      win_geom="${win_info#* }"
      break
    fi
    sleep 0.1
  done

  if [[ -z "$win_addr" ]]; then
    echo "Error: Hadal window did not appear for preset $preset" >&2
    cat "$TMP_DIR/${preset}.log" >&2 || true
    exit 1
  fi

  hyprctl dispatch focuswindow "address:${win_addr}" >/dev/null 2>&1 || true
  if [[ -n "$park_lua" ]]; then
    hyprctl eval "$park_lua" >/dev/null 2>&1 || true
  fi
  sleep 0.45

  if [[ "$CAPTURE_TOOL" == "dms" ]]; then
    dms screenshot window --no-clipboard --no-notify --cursor=off -d "$TMP_DIR" --filename "${preset}.png" >/dev/null
  else
    grim -g "$win_geom" "$out_png"
  fi

  kill "$CHILD_PID" 2>/dev/null || true
  wait "$CHILD_PID" 2>/dev/null || true
  CHILD_PID=""
  sleep 0.2
}

# ── Headless Wayland (Sway + grim + Lavapipe) capture backend ─────────────────

HEADLESS_XDG=""
HEADLESS_WAYLAND=""
HEADLESS_SWAYSOCK=""

start_headless_sway() {
  HEADLESS_XDG="$TMP_DIR/xdg-runtime"
  mkdir -p "$HEADLESS_XDG"
  chmod 700 "$HEADLESS_XDG"

  cat > "$TMP_DIR/sway.conf" <<EOF
xwayland disable
output * resolution ${HEADLESS_OUT_W}x${HEADLESS_OUT_H} scale ${HEADLESS_SCALE} bg ${BG_HEX} solid_color
default_border none
default_floating_border none
seat * hide_cursor 1
for_window [app_id="hadal-gui"] floating enable, border none, move position 60 40
EOF

  env -u HYPRLAND_INSTANCE_SIGNATURE -u DISPLAY -u WAYLAND_DISPLAY -u SWAYSOCK -u DBUS_SESSION_BUS_ADDRESS \
    XDG_RUNTIME_DIR="$HEADLESS_XDG" \
    WLR_BACKENDS=headless \
    WLR_LIBINPUT_NO_DEVICES=1 \
    WLR_RENDERER=pixman \
    sway --unsupported-gpu -c "$TMP_DIR/sway.conf" >"$TMP_DIR/sway.log" 2>&1 &
  SWAY_PID=$!

  for _ in $(seq 1 100); do
    if ! kill -0 "$SWAY_PID" 2>/dev/null; then
      echo "Error: headless sway exited prematurely:" >&2
      cat "$TMP_DIR/sway.log" >&2 || true
      exit 1
    fi
    local wl_sock sw_sock
    wl_sock="$(find "$HEADLESS_XDG" -maxdepth 1 -type s -name 'wayland-*' ! -name '*.lock' 2>/dev/null | head -n 1 || true)"
    sw_sock="$(find "$HEADLESS_XDG" -maxdepth 1 -type s -name 'sway-ipc.*.sock' 2>/dev/null | head -n 1 || true)"
    if [[ -n "$wl_sock" && -n "$sw_sock" ]]; then
      HEADLESS_WAYLAND="$(basename "$wl_sock")"
      HEADLESS_SWAYSOCK="$sw_sock"
      break
    fi
    sleep 0.1
  done

  if [[ -z "$HEADLESS_WAYLAND" || -z "$HEADLESS_SWAYSOCK" ]]; then
    echo "Error: timed out waiting for headless sway Wayland/IPC sockets." >&2
    cat "$TMP_DIR/sway.log" >&2 || true
    exit 1
  fi

  XDG_RUNTIME_DIR="$HEADLESS_XDG" WAYLAND_DISPLAY="$HEADLESS_WAYLAND" SWAYSOCK="$HEADLESS_SWAYSOCK" \
    swaymsg "output HEADLESS-1 resolution ${HEADLESS_OUT_W}x${HEADLESS_OUT_H} scale ${HEADLESS_SCALE} bg ${BG_HEX} solid_color" >/dev/null 2>&1 || true
  XDG_RUNTIME_DIR="$HEADLESS_XDG" WAYLAND_DISPLAY="$HEADLESS_WAYLAND" SWAYSOCK="$HEADLESS_SWAYSOCK" \
    swaymsg "seat - cursor set 2 2" >/dev/null 2>&1 || true
}

capture_preset_headless() {
  local preset="$1"

  local vk_env=()
  local lvp_icd=""
  for cand in /usr/share/vulkan/icd.d/lvp_icd*.json; do
    if [[ -f "$cand" ]]; then
      lvp_icd="$cand"
      break
    fi
  done
  if [[ -n "$lvp_icd" ]] && { [[ -n "${CI:-}" || "${HADAL_SCREENSHOT_SW_VULKAN:-0}" == "1" ]] || ! compgen -G "/dev/dri/renderD*" >/dev/null; }; then
    vk_env+=(
      "VK_DRIVER_FILES=${lvp_icd}"
      "VK_ICD_FILENAMES=${lvp_icd}"
      "LIBGL_ALWAYS_SOFTWARE=1"
    )
  fi

  env -u HYPRLAND_INSTANCE_SIGNATURE -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
    XDG_RUNTIME_DIR="$HEADLESS_XDG" \
    WAYLAND_DISPLAY="$HEADLESS_WAYLAND" \
    XDG_CONFIG_HOME="$ISO_CONFIG" \
    XDG_DATA_HOME="$ISO_DATA" \
    XDG_CACHE_HOME="$ISO_CACHE" \
    HADAL_NORMAL_WINDOW=1 \
    RUST_LOG="${RUST_LOG:-hadal_gui=info,warn}" \
    "${vk_env[@]}" \
    "$BIN_PATH" --screenshot-demo "$preset" >"$TMP_DIR/${preset}.log" 2>&1 &
  CHILD_PID=$!

  local full_png="$TMP_DIR/${preset}-full.png"
  local prev_crop="$TMP_DIR/${preset}-prev.png"
  local cur_crop="$TMP_DIR/${preset}.png"
  local captured="0"
  local settled_count=0
  local ok_count=0
  local last_bbox="NONE"

  for _ in $(seq 1 45); do
    if ! kill -0 "$CHILD_PID" 2>/dev/null; then
      echo "Error: hadal-gui exited prematurely while capturing $preset:" >&2
      cat "$TMP_DIR/${preset}.log" >&2 || true
      exit 1
    fi

    XDG_RUNTIME_DIR="$HEADLESS_XDG" WAYLAND_DISPLAY="$HEADLESS_WAYLAND" SWAYSOCK="$HEADLESS_SWAYSOCK" \
      swaymsg "seat - cursor set 2 2" >/dev/null 2>&1 || true

    if ! XDG_RUNTIME_DIR="$HEADLESS_XDG" WAYLAND_DISPLAY="$HEADLESS_WAYLAND" \
         grim "$full_png" 2>/dev/null; then
      sleep 0.25
      continue
    fi

    local bbox
    bbox="$(python3 - "$full_png" "$POPOVER_W" "$POPOVER_H" "$HEADLESS_SCALE" "$cur_crop" <<'PY'
import subprocess, sys

in_path, exp_w, exp_h, scale, out_path = (
    sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4]), sys.argv[5]
)

dims = subprocess.check_output(
    ["ffprobe", "-v", "error", "-select_streams", "v:0",
     "-show_entries", "stream=width,height", "-of", "csv=p=0", in_path],
    text=True,
).strip()
w, h = map(int, dims.split(","))
raw = subprocess.check_output(
    ["ffmpeg", "-loglevel", "error", "-i", in_path, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]
)

bg_r, bg_g, bg_b = raw[0], raw[1], raw[2]
min_x, min_y = w, h
max_x, max_y = -1, -1
stride = w * 3
tol = 4
for y in range(0, h, 2):
    row_off = y * stride
    for x in range(0, w, 2):
        idx = row_off + x * 3
        if (abs(raw[idx] - bg_r) > tol or
            abs(raw[idx + 1] - bg_g) > tol or
            abs(raw[idx + 2] - bg_b) > tol):
            if x < min_x: min_x = x
            if x > max_x: max_x = x
            if y < min_y: min_y = y
            if y > max_y: max_y = y

if max_x < 0:
    print("EMPTY")
    sys.exit(0)

rx0, rx1 = max(0, min_x - 3), min(w - 1, max_x + 3)
ry0, ry1 = max(0, min_y - 3), min(h - 1, max_y + 3)
ex0, ey0, ex1, ey1 = w, h, -1, -1
for y in range(ry0, ry1 + 1):
    row_off = y * stride
    for x in range(rx0, rx1 + 1):
        idx = row_off + x * 3
        if (abs(raw[idx] - bg_r) > tol or
            abs(raw[idx + 1] - bg_g) > tol or
            abs(raw[idx + 2] - bg_b) > tol):
            if x < ex0: ex0 = x
            if x > ex1: ex1 = x
            if y < ey0: ey0 = y
            if y > ey1: ey1 = y

bw = ex1 - ex0 + 1
bh = ey1 - ey0 + 1
target_w = round(exp_w * scale)
target_h = round(exp_h * scale)

if bw >= round((exp_w - 20) * scale) and bh >= round((exp_h - 20) * scale):
    cx = ex0 + (bw - target_w) // 2
    cy = ey0 + (bh - target_h) // 2
    cx = max(0, min(w - target_w, cx))
    cy = max(0, min(h - target_h, cy))
    subprocess.run(
        ["ffmpeg", "-loglevel", "error", "-y", "-i", in_path,
         "-vf", f"crop={target_w}:{target_h}:{cx}:{cy}", "-frames:v", "1", out_path],
        check=True,
    )
    print(f"OK {bw} {bh} {cx} {cy}")
else:
    print(f"SMALL {bw} {bh}")
PY
)"

    last_bbox="$bbox"
    if [[ "$bbox" == OK* ]]; then
      ok_count=$((ok_count + 1))
      if [[ -f "$prev_crop" ]] && cmp -s "$prev_crop" "$cur_crop"; then
        settled_count=$((settled_count + 1))
        if [[ "$settled_count" -ge 2 ]]; then
          captured="1"
          break
        fi
      else
        settled_count=0
      fi
      if [[ "$ok_count" -ge 10 ]]; then
        captured="1"
        break
      fi
      cp -f "$cur_crop" "$prev_crop"
      sleep 0.35
    else
      sleep 0.3
    fi
  done

  if [[ "$captured" == "1" ]]; then
    echo "Captured headless ${preset}: ${last_bbox} (ok_count=${ok_count}, settled=${settled_count})"
  fi

  kill "$CHILD_PID" 2>/dev/null || true
  wait "$CHILD_PID" 2>/dev/null || true
  CHILD_PID=""
  sleep 0.2

  if [[ "$captured" != "1" ]]; then
    if [[ -f "$cur_crop" ]]; then
      echo "Warning: $preset pixels were still animating after timeout (${last_bbox}); using latest frame." >&2
    else
      echo "Error: timed out waiting for headless $preset frame to render (last_bbox=${last_bbox})." >&2
      cat "$TMP_DIR/${preset}.log" >&2 || true
      cat "$TMP_DIR/sway.log" >&2 || true
      exit 1
    fi
  fi
}

PRESETS=(
  "slipstream-home"
  "slipstream-boost"
  "slipstream-split"
  "material-home"
  "material-boost"
  "material-split"
  "material-light-settings"
  "matugen-home"
)

echo "Capturing Hadal VPN README screenshots (backend=$BACKEND, scale=$HEADLESS_SCALE)..."

if [[ "$BACKEND" == "hyprland" ]]; then
  for preset in "${PRESETS[@]}"; do
    capture_preset_hyprland "$preset"
  done
else
  start_headless_sway
  for preset in "${PRESETS[@]}"; do
    capture_preset_headless "$preset"
  done
fi

mkdir -p "$OUT_DIR"

# Composite the 3 README PNGs onto clean transparent RGBA canvases with crisp 4x4 supersampled
# masks (Slipstream chamfered polygon / Material 22px rounded frame) and soft Gaussian drop shadows.
python3 - "$TMP_DIR" "$OUT_DIR" "$POPOVER_W" "$POPOVER_H" <<'PY'
import math
import pathlib
import subprocess
import sys

tmp_dir = pathlib.Path(sys.argv[1])
out_dir = pathlib.Path(sys.argv[2])
LOGICAL_W = float(sys.argv[3])
LOGICAL_H = float(sys.argv[4])

# Target per-panel output size (1.5x HiDPI = 594x840, matching existing README dimensions).
TARGET_W = 594
TARGET_H = 840


def decode_scaled_rgba(path: pathlib.Path, tw: int, th: int) -> bytearray:
    raw = subprocess.check_output(
        [
            "ffmpeg", "-loglevel", "error", "-i", str(path),
            "-vf", f"scale={tw}:{th}:flags=lanczos",
            "-f", "rawvideo", "-pix_fmt", "rgba", "-",
        ]
    )
    return bytearray(raw)


def rrect_sdf(px: float, py: float, w: float, h: float, r: float) -> float:
    hx = w * 0.5 - r
    hy = h * 0.5 - r
    qx = abs(px - w * 0.5) - hx
    qy = abs(py - h * 0.5) - hy
    return math.hypot(max(qx, 0.0), max(qy, 0.0)) + min(max(qx, qy), 0.0) - r


def slipstream_inside(px: float, py: float, w: float, h: float) -> bool:
    # Exact Slipstream polygon: (0,0), (w-cut_x,0), (w,cut_y), (w,h), (cut_x,h), (0,h-cut_y)
    # Inset by 0.6px along the two chamfer diagonals so backdrop pixels never bleed onto the cut.
    cut_x = w * 0.06
    cut_y = h * 0.04
    inset = 0.6
    if px < 0.0 or px > w or py < 0.0 or py > h:
        return False
    # Top-right chamfer: line from (w - cut_x, 0) to (w, cut_y)
    # Inside satisfies: (px - (w - cut_x)) / cut_x - py / cut_y <= 0
    if px > w - cut_x - 2.0 and py < cut_y + 2.0:
        if (px - (w - cut_x)) * cut_y - py * cut_x > -inset * math.hypot(cut_x, cut_y):
            return False
    # Bottom-left chamfer: line from (0, h - cut_y) to (cut_x, h)
    # Inside satisfies: (py - (h - cut_y)) / cut_y - px / cut_x <= 0
    if px < cut_x + 2.0 and py > h - cut_y - 2.0:
        if (py - (h - cut_y)) * cut_x - px * cut_y > -inset * math.hypot(cut_x, cut_y):
            return False
    return True


def mask_panel(buf: bytearray, w: int, h: int, shape: str, frame_rgb: tuple[int, int, int] | None) -> bytearray:
    out = bytearray(buf)
    scale = w / LOGICAL_W
    sub = (0.125, 0.375, 0.625, 0.875)

    if shape == "slipstream":
        cut_x = int(math.ceil(w * 0.06)) + 3
        cut_y = int(math.ceil(h * 0.04)) + 3
        for y in range(h):
            in_tr_y = y < cut_y
            in_bl_y = y >= h - cut_y
            if not (in_tr_y or in_bl_y):
                # Interior rows are fully opaque
                base = y * w * 4
                for x in range(w):
                    out[base + x * 4 + 3] = 255
                continue
            for x in range(w):
                idx = (y * w + x) * 4
                if (in_tr_y and x >= w - cut_x) or (in_bl_y and x < cut_x):
                    hits = 0
                    for sy in sub:
                        for sx in sub:
                            if slipstream_inside(x + sx, y + sy, w, h):
                                hits += 1
                    out[idx + 3] = round(255 * hits / 16.0)
                else:
                    out[idx + 3] = 255
        return out

    # Material rounded window (22px logical corner radius + crisp 1px frame border)
    radius = 22.0 * scale
    border_w = max(1.2, 1.0 * scale)
    corner_box = int(math.ceil(radius + border_w + 4.0))
    edge_band = int(math.ceil(border_w + 2.0))
    fr, fg, fb = frame_rgb or (0x41, 0x46, 0x64)

    for y in range(h):
        in_y_edge = y < edge_band or y >= h - edge_band
        in_y_corner = y < corner_box or y >= h - corner_box
        for x in range(w):
            idx = (y * w + x) * 4
            in_x_edge = x < edge_band or x >= w - edge_band
            in_x_corner = x < corner_box or x >= w - corner_box
            if not (in_y_edge or in_x_edge or (in_y_corner and in_x_corner)):
                out[idx + 3] = 255
                continue
            inside = 0
            border = 0
            for sy in sub:
                for sx in sub:
                    d = rrect_sdf(x + sx, y + sy, w, h, radius)
                    if d <= 0.0:
                        inside += 1
                        if d >= -border_w:
                            border += 1
            if inside == 0:
                out[idx] = out[idx + 1] = out[idx + 2] = out[idx + 3] = 0
            elif border == inside:
                out[idx], out[idx + 1], out[idx + 2] = fr, fg, fb
                out[idx + 3] = round(255 * inside / 16.0)
            else:
                if border > 0:
                    bt = border / inside
                    it = 1.0 - bt
                    out[idx] = round(out[idx] * it + fr * bt)
                    out[idx + 1] = round(out[idx + 1] * it + fg * bt)
                    out[idx + 2] = round(out[idx + 2] * it + fb * bt)
                out[idx + 3] = round(255 * inside / 16.0)
    return out


def box_blur_1d(src: list[float], w: int, h: int, radius: int, horizontal: bool) -> list[float]:
    dst = [0.0] * (w * h)
    denom = float(2 * radius + 1)
    if horizontal:
        for y in range(h):
            off = y * w
            acc = src[off] * (radius + 1)
            for k in range(1, radius + 1):
                acc += src[off + min(k, w - 1)]
            for x in range(w):
                dst[off + x] = acc / denom
                add_x = min(w - 1, x + radius + 1)
                sub_x = max(0, x - radius)
                acc += src[off + add_x] - src[off + sub_x]
    else:
        for x in range(w):
            acc = src[x] * (radius + 1)
            for k in range(1, radius + 1):
                acc += src[min(k, h - 1) * w + x]
            for y in range(h):
                dst[y * w + x] = acc / denom
                add_y = min(h - 1, y + radius + 1)
                sub_y = max(0, y - radius)
                acc += src[add_y * w + x] - src[sub_y * w + x]
    return dst


def composite_showcase(
    panels: list[tuple[str, str, tuple[int, int, int] | None]],
    out_path: pathlib.Path,
    pad_x: int,
    pad_y: int,
    gap: int,
) -> None:
    count = len(panels)
    cw = pad_x * 2 + count * TARGET_W + (count - 1) * gap
    ch = pad_y * 2 + TARGET_H
    canvas = bytearray(cw * ch * 4)

    # First build combined shadow alpha map from every panel silhouette (offset down 12px)
    shadow_alpha = [0.0] * (cw * ch)
    masked_panels = []
    for i, (preset, shape, frame_rgb) in enumerate(panels):
        raw = decode_scaled_rgba(tmp_dir / f"{preset}.png", TARGET_W, TARGET_H)
        masked = mask_panel(raw, TARGET_W, TARGET_H, shape, frame_rgb)
        ox = pad_x + i * (TARGET_W + gap)
        oy = pad_y
        masked_panels.append((ox, oy, masked))

        s_oy = oy + 10
        for y in range(TARGET_H):
            dy = s_oy + y
            if not (0 <= dy < ch):
                continue
            row_src = y * TARGET_W * 4
            row_dst = dy * cw
            for x in range(TARGET_W):
                a = masked[row_src + x * 4 + 3]
                if a:
                    shadow_alpha[row_dst + ox + x] = max(shadow_alpha[row_dst + ox + x], a / 255.0)

    # 3-pass separable box blur approximates a smooth Gaussian drop shadow (sigma ~ 16px)
    for r in (14, 14, 10):
        shadow_alpha = box_blur_1d(shadow_alpha, cw, ch, r, True)
        shadow_alpha = box_blur_1d(shadow_alpha, cw, ch, r, False)

    # Paint drop shadow (soft black, 32% peak opacity)
    for idx, sa in enumerate(shadow_alpha):
        if sa > 0.002:
            canvas[idx * 4 + 3] = min(255, round(sa * 0.34 * 255.0))

    # Alpha-composite each masked popover cleanly over the drop shadow
    for ox, oy, masked in masked_panels:
        for y in range(TARGET_H):
            dy = oy + y
            src_row = y * TARGET_W * 4
            dst_row = dy * cw * 4
            for x in range(TARGET_W):
                si = src_row + x * 4
                sa = masked[si + 3] / 255.0
                if sa <= 0.0:
                    continue
                di = dst_row + (ox + x) * 4
                if sa >= 0.999:
                    canvas[di] = masked[si]
                    canvas[di + 1] = masked[si + 1]
                    canvas[di + 2] = masked[si + 2]
                    canvas[di + 3] = 255
                else:
                    da = canvas[di + 3] / 255.0
                    oa = sa + da * (1.0 - sa)
                    if oa > 0.0:
                        canvas[di] = round((masked[si] * sa + canvas[di] * da * (1.0 - sa)) / oa)
                        canvas[di + 1] = round((masked[si + 1] * sa + canvas[di + 1] * da * (1.0 - sa)) / oa)
                        canvas[di + 2] = round((masked[si + 2] * sa + canvas[di + 2] * da * (1.0 - sa)) / oa)
                        canvas[di + 3] = round(oa * 255.0)

    proc = subprocess.Popen(
        [
            "ffmpeg", "-loglevel", "error", "-y",
            "-f", "rawvideo", "-pix_fmt", "rgba", "-s", f"{cw}x{ch}", "-i", "-",
            "-frames:v", "1", "-pix_fmt", "rgba", str(out_path),
        ],
        stdin=subprocess.PIPE,
    )
    proc.communicate(bytes(canvas))
    if proc.returncode != 0:
        raise RuntimeError(f"ffmpeg failed encoding {out_path}")
    print(f"Wrote {out_path} ({cw}x{ch})")


DARK_FRAME = (0x41, 0x46, 0x64)
LIGHT_FRAME = (0xD0, 0xD5, 0xE6)

composite_showcase(
    [
        ("slipstream-home", "slipstream", None),
        ("slipstream-boost", "slipstream", None),
        ("slipstream-split", "slipstream", None),
    ],
    out_dir / "hadal-slipstream.png",
    pad_x=52,
    pad_y=52,
    gap=44,
)

composite_showcase(
    [
        ("material-home", "material", DARK_FRAME),
        ("material-boost", "material", DARK_FRAME),
        ("material-split", "material", DARK_FRAME),
    ],
    out_dir / "hadal-material.png",
    pad_x=52,
    pad_y=52,
    gap=44,
)

composite_showcase(
    [
        ("material-light-settings", "material", LIGHT_FRAME),
        ("matugen-home", "slipstream", None),
    ],
    out_dir / "hadal-personalization.png",
    pad_x=44,
    pad_y=44,
    gap=42,
)
PY

echo "Done capturing Hadal VPN screenshots in $OUT_DIR."
