-- Lineside's keys for a Lua Hyprland config (binds.lua). The picker is a
-- layer-shell overlay, so no window rule is needed.
hl.bind("SUPER + P", hl.dsp.exec_cmd("lineside region"))
hl.bind("SUPER + CTRL + P", hl.dsp.exec_cmd("lineside monitor --focused"))
hl.bind("SUPER + SHIFT + P", hl.dsp.exec_cmd("lineside retake"))
hl.bind("SUPER + I", hl.dsp.exec_cmd("lineside colour --notify"))
hl.bind("SUPER + ALT + M", hl.dsp.exec_cmd("lineside ruler --notify"))
hl.bind("SUPER + ALT + T", hl.dsp.exec_cmd("lineside text --notify"))

-- The drawer and the picker blur like the bar does.
hl.layer_rule({ name = "lineside-blur", match = { namespace = "^(lineside|lineside-picker)$" }, blur = true })
hl.layer_rule({ name = "lineside-picker-still", match = { namespace = "^lineside-picker$" }, no_anim = true })
