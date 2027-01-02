<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/lineside-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/lineside-light.svg">
    <img alt="Lineside" src="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/lineside-dark.svg" height="64">
  </picture>
</p>

<p align="center">
  <img src="docs/assets/hero.svg" width="100%" alt="A dark desktop under a floating Gantry bar of frosted pills. A Firefox window shows a settings page with a new toggle ringed in amber, and beside it in kitty an agent runs lineside request for the settings page with the new toggle: Lineside's camera in the bar turns amber with 1?. Super+P freezes the screen and the picker dims it, with a banner at the top that reads: An agent in plos-origins asked for: the settings page with the new toggle, then Region, Window and Monitor, the letters A Arrow, B Box, C Circle, D Draw and R Redact, and click one corner, then the other. One click on the panel's top left corner marks it in amber; a second click on its bottom right takes it in a frost frame. The picker closes, kitty prints the shot's path, and the camera turns frost with 4. A click on the camera opens the Lineside drawer out of it: 4 today and 731 kept, tabs for Today, This week and Shelf, and today's shots two to a row as thumbnails, each with its app and what it shows (Firefox, Settings, sent to plos-origins; kitty; Chrome, Switchyard history; Godot, detour-33) and Copy, Path and Edit buttons. A click on This week shows two more from Monday, and a click outside closes the drawer.">
</p>

<!-- docs -->
<p align="center"><a href="https://lamproom.github.io/lineside/"><b>Docs</b></a>: setup, every command and every config key, on one page.</p>
<!-- /docs -->

<p align="center">
  <b>Screenshots that know what they are of.</b><br>
  Freeze the screen, take a region in two clicks, and find it again by the app it shows.<br>
  Agents can ask you for one and wait.
</p>

<p align="center">
  <a href="https://github.com/Lamproom/lineside/releases/latest"><img src="https://img.shields.io/github/v/release/Lamproom/lineside?color=88c0d0&amp;label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/niri%20%2B%20Hyprland-Linux%20%C2%B7%20Wayland-a3be8c" alt="niri and Hyprland; Linux with Wayland">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-b48ead" alt="MIT license"></a>
</p>

Lineside is where you stand to watch the trains go by, and where the
photographers stand. [Switchyard](https://github.com/Lamproom/switchyard)
dispatches your work, [Telegraph](https://github.com/Lamproom/telegraph)
holds your messages, and Lineside keeps the pictures.

## Why

For two years a screenshot on my desk was `grim`, `slurp` and `swappy` glued
together by a shell script, and it went wrong in the same three ways. The
mouse's left switch is worn and drops contact mid-drag, so half my region
drags ended early and took the wrong rectangle. Tooltips and menus vanished
the moment `slurp` grabbed the pointer, so I couldn't take a shot of one.
And the folder filled with `swappy-20261217-083107.png`, 700 of them, none
of which said what was in it. Agents read `~/Downloads/current.png` when I
told them to look, and had no way to ask for a shot themselves.

- **Two clicks, not a drag.** A region is one click per corner. A second
  press near the first corner is the switch bouncing and is ignored, so a
  bad switch can't end the pick early. A drag still works.
- **The screen freezes first.** Lineside grabs the whole desk before the
  picker opens, then you pick on the still frame. The menu you opened with
  `--delay 3` stays open while you pick it.
- **An arrow when you want one.** Press <kbd>A</kbd> before the second click
  and the picker stays open on the region with a pen: click an arrow's tail,
  then its tip, and <kbd>Space</kbd> takes it. <kbd>B</kbd> draws a box,
  <kbd>C</kbd> circles a thing, <kbd>D</kbd> draws and <kbd>R</kbd> redacts
  a box with solid fill. The marked picture is the one that gets copied and sent.
- **Shots with names.** Each shot is named for the window it shows and the
  repo that window's shell is in:
  `~/Pictures/Screenshots/2026/12/17-1432-firefox-settings.png`. The shelf
  keeps the app, the title, the workspace, the repo and its commit, so
  `lineside ls --app kitty --since 2d` finds it.
- **Agents can ask.** `lineside request "the settings page"` turns the lamp
  amber and waits. The next shot you take answers it (or you send an older
  one from the drawer) and the agent gets the path. Declining exits 1.
- **One screen-share picker.** On niri it is the portal, on Hyprland it
  answers xdg-desktop-portal-hyprland. Chrome's two portal requests per share need one pick, or none. Mine
  shares the left monitor without asking.

## What's in the drawer

A click on the camera opens the drawer out of it. **Today**, **This week**
and **Shelf** show shots two to a row as thumbnails, newest first, each with
what it shows, its number, how long ago, its size and who it was sent to.
**Copy** puts the picture on the clipboard, **Path** its path, **Edit**
opens the built-in Quick Annotate editor (or satty/swappy/custom command when
configured) and writes the edit back. Double-click opens
it; drag one into Slack or a browser to attach it. Outgoing copies (Copy,
Path, Pair, drag, agent answers and `current.png`) black out the secret
tokens tesseract can read and, with Signal Box running, the secrets it has
granted. The kept shot is unchanged, and a **redacted N** chip opens a menu to
copy the original on purpose. Very small or faint text can get past it, so
redact by hand (<kbd>R</kbd>) anything that must not leave. An agent waiting on a
shot shows at the top with **Take it**, **Send selected** and **Decline**.

<kbd>h</kbd>/<kbd>j</kbd>/<kbd>k</kbd>/<kbd>l</kbd> or the arrows move,
<kbd>Enter</kbd> copies, <kbd>p</kbd> copies the path, <kbd>e</kbd> edits,
<kbd>o</kbd> opens, <kbd>a</kbd> sends the selected shot to the agent,
<kbd>t</kbd> takes a new one, <kbd>r</kbd> opens the ruler and
<kbd>Esc</kbd> closes.

In the picker, holding <kbd>Shift</kbd> snaps a region's corners to the
nearest window edge, <kbd>Space</kbd> takes the window under the pointer,
<kbd>Tab</kbd> switches between region, window and monitor, right-click or
<kbd>Backspace</kbd> undoes the first corner, a digit takes that monitor and
<kbd>Esc</kbd> cancels. A loupe shows the pixels under the pointer.

To draw on a shot, press a letter any time before the click that would take
it: <kbd>A</kbd> for an arrow (tail, then tip), <kbd>B</kbd> for a box,
<kbd>C</kbd> for a circle (two corners of the thing it goes around),
<kbd>D</kbd> to draw (click to put the pen down, click to lift it) or
<kbd>R</kbd> to redact a box with solid fill. Dragging works for all five. Letters switch
between them, right-click or <kbd>Backspace</kbd> takes back the last one and
<kbd>Space</kbd> takes the shot. Without a letter a region is still two clicks.
Quick Annotate (<kbd>e</kbd> in the drawer) adds cropping and undo over saved
shots.

### The ruler

`lineside ruler` (or `lineside measure`, or **Ruler** in the drawer) freezes
the screen the same way and measures it. Drag, or click two points: a label
shows the size, the diagonal, the ratio and where it sits. <kbd>Shift</kbd>
keeps it level, upright or square. Drag again to measure something else, or
drag the end you let go of to move it. <kbd>Enter</kbd>, or Copy on the label,
copies the size as `1280x720`. <kbd>Esc</kbd> or a right-click closes it. Sizes are in the
same logical pixels as everything else the picker shows, and on a scaled
monitor the label has its real pixels too.

## Commands

```
lineside region [--delay SECS] [--json]           two clicks; prints the shot's path
lineside retake [--json]                          the last region again, paired with it
lineside window [--active] [--delay SECS] [--json]
lineside monitor [--focused] [--delay SECS] [--json]
lineside colour [--notify]                        a pixel's hex and the nearest suite token
lineside ruler [--notify]                         measure the screen, copy the size as WxH
lineside text [--active | --focused] [--notify]   drag over words, copy their text
lineside pin [ID]                                 a shot on screen above everything
lineside keep ID [--off]                          protect a shot from tidy rules
lineside tidy [--dry-run] [--json]                old shots to an archive or the trash
lineside add FILE [--app NAME] [--what TITLE] [--from KIND:REF] [--json]
lineside last [N] [--path | --json] [--original]  the Nth newest outgoing shot (--original: kept)
lineside ls [--since SPAN] [--app NAME] [--text WORDS] [--limit N] [--json]
lineside request WHAT [--timeout SPAN] [--json]   ask for a shot and wait for it
lineside pick [--mode MODE] [--prompt TEXT] [--json]  a selection, no shot (X,Y WxH like slurp)
lineside share-pick [--wlr]                       the screen-share picker for the portal
lineside portal                                   the screen cast and screenshot portal for niri
lineside toggle [--center] | show | hide          the drawer
lineside status [--json]                          today's count, the shelf, waiting asks
lineside doctor [--json]                          check config, daemon, shots, tools, portals
lineside bar                                      the waybar module (JSON lines)
lineside daemon | restart
```

SPAN is `45s`, `30m`, `2h`, `1d` or `2w`. A cancelled pick or a declined
request exits 1 with nothing on stdout, so `lineside region && ...` only
goes on with a shot.

## For agents

Four commands are the whole interface, and none of them needs the drawer:

```sh
lineside last --path                     # the newest shot's outgoing path (--original for kept)
lineside ls --since 1h --json            # recent shots with app, title, repo, from, redacted, outgoing, size
lineside add out.png --app switchyard --what "forge capture" --from yard:forge/123
lineside request "the failing test's output in kitty" --timeout 10m
```

`add` copies an outside PNG onto the shelf (mode `added`) with a `KIND:REF`
source, leaving waiting asks, the clipboard and the `current.png` links alone.
`last`, `ls` and `pin` (without an ID) see added pictures alongside captures,
in shelf order.

When Lineside could not check a shot for secrets, the command that took it
still prints its path and exits 0, with `kept, but not copied or shared` on
stderr. That path is the original, so look before you send it anywhere.

`request` prints the path of the shot that answers it, or exits 1 when it is
declined or times out. It tells you (on stderr) that it is waiting, and the
lamp tells the person at the desk. Ask for one thing per request, say which
window, and give a timeout. Don't take screenshots of your own with `grim`
when someone is at the desk: they can see what you are asking for, and the
shot lands on the shelf with the rest.

When the person drew on the shot, `--json` says where in its `marks`, in the
picture's pixels: an arrow has `from` and `to` (the tip is what it points at),
a box, circle or redact region has `at` and `size`, and a drawn line is a list
of points.

`last` returns the outgoing (redacted when needed) path unless `--original` is
passed; `ls --json` includes `outgoing` on redacted shots, sets
`"unscanned": true` on unscanned or edited shots, and masks redacted tokens as
`[redacted]` in `ls --text --json`.

`~/Downloads/current.png` and `last.png` point at the outgoing copy of the
newest captured shot and the one before (`lineside add` leaves them alone), for
prompts and scripts that read them.

## Install

**On Arch**, add [Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds#install) to your paru config once, then:

```sh
paru -Sy --pkgbuilds && paru -S lamproom-lineside-bin
systemctl --user enable --now lineside.service
```

The package also has the unit, so skip to the keys below.

It runs on niri, which is what I use, on Hyprland, and on sway. niri doesn't
say where its tiled windows are, so there you take regions and monitors and
only floating windows can be picked. Grab a tarball from the
[releases](https://github.com/Lamproom/lineside/releases) (each one also
carries the man page, shell completions, the systemd unit and example
configs) or build from source:

```sh
# Arch: the drawer's libraries (grim, wl-clipboard and swappy are optional)
sudo pacman -S --needed gtk4 gtk4-layer-shell
# optional: lineside text reads words with tesseract
sudo pacman -S --needed tesseract tesseract-data-eng

git clone https://github.com/Lamproom/lineside
cd lineside
cargo build --release
install -Dm755 target/release/lineside target/release/lineside-board -t ~/.local/bin/

mkdir -p ~/.config/systemd/user
sed 's|^ExecStart=.*|ExecStart=%h/.local/bin/lineside daemon|' \
  packaging/systemd/lineside.service > ~/.config/systemd/user/lineside.service
systemctl --user daemon-reload
systemctl --user enable --now lineside.service
```

Then bind the keys. On niri:

```kdl
binds {
    Mod+P { spawn "lineside" "region"; }
    Mod+Shift+P { spawn "lineside" "retake"; }
    Mod+Ctrl+P { spawn "lineside" "monitor" "--focused"; }
}

// Quick Annotate opens at its own size instead of as a column.
window-rule {
    match app-id="^io\\.github\\.nathanielinman\\.Lineside$" title="^Lineside - Edit #"
    open-floating true
}
```

On Hyprland (`packaging/examples/hyprland.lua` has them all:
<kbd>Super</kbd>+<kbd>P</kbd> for a region, with <kbd>Ctrl</kbd> for the
monitor, <kbd>Super</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> to take the last
region again, <kbd>Super</kbd>+<kbd>I</kbd> for a colour, <kbd>Super</kbd>+<kbd>Alt</kbd>+<kbd>T</kbd>
for text), bind the same and point the portal at the share picker:

```
# ~/.config/hypr/xdph.conf
screencopy {
    custom_picker_binary = /home/you/.local/bin/lineside share-pick
}
```

`systemctl --user restart xdg-desktop-portal-hyprland` picks that up. Shots
already in `~/Pictures/Screenshots` join the shelf the first time the daemon
starts; they keep their names.

### Sharing the screen on niri, sway and wlroots

On niri, Lineside is the portal itself, for screen shares and for apps that
take a screenshot. D-Bus starts `lineside portal` when an app asks, and
`[share]` in the config says whether you are asked about a share. niri's own portal list goes first, so name
Lineside in yours (`packaging/examples/niri-portals.conf`):

```ini
# ~/.config/xdg-desktop-portal/niri-portals.conf, beside niri's own lines
org.freedesktop.impl.portal.ScreenCast=lineside;
org.freedesktop.impl.portal.Screenshot=lineside;
```

A source build also needs `packaging/portal/lineside.portal` in
`/usr/share/xdg-desktop-portal/portals/` and
`packaging/dbus/org.freedesktop.impl.portal.desktop.lineside.service` in
`~/.local/share/dbus-1/services/`, with `Exec` set to the binary's full path.
Then `systemctl --user restart xdg-desktop-portal`, and `lineside doctor`
says whether both arrive. An app's screenshot goes on the shelf and to that
app, and nowhere else. The picker offers any
monitor, and the windows niri gives a position for (the floating ones).

On sway and other wlroots compositors, Lineside is the chooser of
xdg-desktop-portal-wlr:

```ini
# ~/.config/xdg-desktop-portal-wlr/config
[screencast]
chooser_type = simple
chooser_cmd = lineside share-pick --wlr
```

### Coming from grim, slurp and swappy

Lineside captures natively with `ext-image-copy-capture-v1` (or
`zwlr-screencopy-v1`), owns clipboard selections
natively with `ext-data-control-v1` (or `zwlr-data-control-v1`), notifies over
session D-Bus, and includes a built-in Quick Annotate editor. `grim`,
`wl-clipboard` and `swappy`/`satty` remain optional fallbacks. Swap your
screenshot binds for `lineside region` and `lineside monitor --focused`, and
`hyprpicker -a` for `lineside colour`. Nothing is uninstalled and nothing in
your screenshot folder moves. To go back, put the old binds back, set
`custom_picker_binary` to what it was (or remove it for
`hyprland-share-picker`) and `systemctl --user disable --now lineside.service`.

## Put it in your bar

```jsonc
"modules-right": ["custom/lineside", "..."],

"custom/lineside": {
  "exec": "~/.local/bin/lineside bar",
  "return-type": "json",
  "restart-interval": 5,
  "on-click": "~/.local/bin/lineside toggle",
  "on-click-right": "~/.local/bin/lineside region",
  "tooltip": true
}
```

The module prints a camera and today's count, and a new line only when
something changes. Its class is `quiet`, `frost` (for ten minutes after a
shot, until you open the drawer) or `amber` (an agent is waiting), plus
`picking` while the picker is open.
[`packaging/examples/waybar-style.css`](packaging/examples/waybar-style.css)
has the colors from the hero. The tooltip shows counts and where an ask came
from, never what a shot shows.

## Config

`~/.config/lineside/config.toml`, and every key is optional.
[`packaging/examples/config.toml`](packaging/examples/config.toml) lists them
with their defaults: where shots go, whether they are copied, whether outgoing
copies redact detected secrets (`[shots] redact`), the
`current.png` links, the color you draw in, how long the lamp stays frost, whether the share picker
asks (and which monitor it shares when it doesn't), the editor, and the
drawer's size.

Restyle every drawer in the suite in `~/.config/bar-anchor/style.css`, or
only Lineside's drawer and picker in `~/.config/lineside/style.css`.

Where things live: the shots in `~/Pictures/Screenshots/YYYY/MM/`, the
shelf's index in `~/.local/state/lineside/shelf.db`, thumbnails in
`~/.cache/lineside/thumbs`, and the logs beside the index.

[docs/design.md](docs/design.md) is the full spec: the socket protocol, the
picker's rules, the shelf, and the portals.

## License

MIT.
