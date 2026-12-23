-- Hyprland 0.55+/0.57+ Lua rules for Hadal VPN GPUI tray popover
-- Note: hadal-gui also installs these dynamically via `hyprctl eval` on launch.

local rule = {
	name = "hadal-vpn-popover",
	match = { class = "^(hadal-gui|Hadal-gui|com\\.hadalvpn\\.app)$" },
	float = true,
	pin = true,
	border_size = 0,
	rounding = 0,
	opaque = false,
	no_shadow = true,
	no_blur = true,
	tag = "+nobar",
	size = { 396, 560 },
	min_size = { 396, 560 },
	max_size = { 396, 560 },
}
if hl.plugin and hl.plugin.hyprbars then
	rule["hyprbars:no_bar"] = true
end
hl.window_rule(rule)
