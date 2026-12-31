#!/usr/bin/env bash
# Runs a command of a development build where it cannot reach this desktop:
# its own directories under DIR, a made-up desk of one 640 by 360 monitor
# and a grim that draws it, and no display, compositor, session bus,
# clipboard or Signal Box. See Isolation in AGENTS.md.
#
#   tools/isolated.sh DIR COMMAND [ARGS...]
#
# A DIR/frame.ppm of that size is what the made-up screen shows.
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "usage: tools/isolated.sh DIR COMMAND [ARGS...]" >&2
  exit 2
fi
mkdir -p "$1"
dir=$(realpath "$1")
shift
mkdir -p "$dir"/{bin,home,config,state,cache,run,shots,shim,xdg,data}
chmod 700 "$dir/xdg"

if [[ ! -e $dir/desk.json ]]; then
  cat > "$dir/desk.json" << 'EOF'
{"monitors": [{"name": "FAKE-1", "x": 0, "y": 0, "width": 640, "height": 360, "scale": 1.0,
  "transform": 0, "focused": true, "activeWorkspace": {"id": 1, "name": "1"},
  "specialWorkspace": {"id": 0, "name": ""}}],
 "clients": [{"address": "0x10", "mapped": true, "hidden": false, "at": [20, 20], "size": [600, 320],
  "workspace": {"id": 1, "name": "1"}, "floating": false, "pinned": false, "fullscreen": 0,
  "class": "kitty", "title": "made up", "pid": 0, "focusHistoryID": 0}]}
EOF
fi
cat > "$dir/bin/grim" << EOF
#!/bin/sh
[ -e '$dir/frame.ppm' ] && exec cp '$dir/frame.ppm' "\$3"
{ printf 'P6\n640 360\n255\n'; head -c 691200 /dev/zero | tr '\0' '\200'; } > "\$3"
EOF
cat > "$dir/bin/wl-copy" << EOF
#!/bin/sh
exec cat > '$dir/clipboard'
EOF
chmod +x "$dir/bin/grim" "$dir/bin/wl-copy"

exec env \
  -u WAYLAND_DISPLAY -u DISPLAY -u NIRI_SOCKET -u ROADBED_SOCKET -u ROADBED_SHELL_SOCKET -u SWAYSOCK -u HYPRLAND_INSTANCE_SIGNATURE \
  -u TELEGRAPH_RUNTIME_DIR -u TANNOY_RUNTIME_DIR -u LAYOVER_RUNTIME_DIR -u BROKER_HOME \
  PATH="$dir/bin:$PATH" HOME="$dir/home" \
  XDG_RUNTIME_DIR="$dir/xdg" XDG_DATA_HOME="$dir/data" \
  DBUS_SESSION_BUS_ADDRESS=disabled: \
  LINESIDE_CONFIG_DIR="$dir/config" LINESIDE_STATE_DIR="$dir/state" \
  LINESIDE_CACHE_DIR="$dir/cache" LINESIDE_RUNTIME_DIR="$dir/run" \
  LINESIDE_SHOTS_DIR="$dir/shots" LINESIDE_SHIM_DIR="$dir/shim" \
  LINESIDE_DESK="$dir/desk.json" LINESIDE_NO_BOARD=1 \
  LINESIDE_BROKER_SOCK="$dir/no-broker.sock" BAR_ANCHOR_RUNTIME_DIR="$dir/run/bar-anchor" \
  "$@"
