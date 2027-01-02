# Lineside

`docs/design.md` is the spec; the README is the tour. Read the spec section
for whatever you change.

## Crates

- `bar-anchor` is the shared [bar-anchor](https://github.com/Lamproom/bar-anchor)
  crate, pinned by tag in the root `Cargo.toml`. Change it there and move
  the tag; its `Anchor` JSON must stay identical across the apps.
- `lineside-core`: no UI and no processes. The desk from the compositor's
  JSON (`geom.rs`), the picker's rules (`pick.rs`: every input in, a selection
  or nothing out), the marks drawn on a shot (`mark.rs`), the frozen frame and PNG work (`frame.rs`), naming and
  describing a shot (`meta.rs`), the shelf (`store.rs`), the share
  picker's portal formats, rules and memory (`share.rs`), the colour names
  (`colour.rs`), preparing and reading OCR (`ocr.rs`), the secrets it looks
  for (`redact.rs`), the bar line, config, paths and the socket protocol. A new
  rule about what a click picks belongs in `pick.rs` with a test.
- `lineside`: the daemon (`daemon.rs`: the socket, asks, the lamp's clock),
  the capture glue (`capture.rs`; `screencopy.rs` is the native freeze), the
  clipboard owner (`clipboard.rs`), tesseract (`ocr.rs`), Signal Box
  (`broker.rs`), the screen cast and screenshot portal for niri
  (`portal.rs`), the CLI and the waybar
  module (one binary, `lineside`).
- `lineside-board`: the Linux GTK4 layer-shell picker (`picker.rs`) and
  drawer (`drawer.rs`), and what their buttons do (`act.rs`). The drawer
  window, its placement next to the bar and the click outside are
  `bar_anchor::drawer`'s.

## Build and test

Run cargo under `lowprio` on this desktop, one build at a time:
`lowprio cargo build --workspace --locked`,
`lowprio cargo test --workspace --locked` and
`lowprio cargo clippy --workspace --all-targets -- -D warnings`.
`crates/lineside/tests/daemon.rs` runs the real daemon and CLI against a
fake `grim` (a made-up frame), a fake `wl-copy` and a made-up desk
(`LINESIDE_DESK`), and plays the board over the socket, so the tests never
open a window or read the real screen.
`crates/lineside/tests/portal.rs` runs the portal on a private `dbus-daemon`
with a stand-in for niri's `org.gnome.Mutter.ScreenCast`. The pre-push hook runs all of them plus
`cargo deny check` (`deny.toml`); there is no GitHub CI. A release is a `build: X.Y.Z` commit (the workspace version and the
lock) with notes in `docs/releases/X.Y.Z.md`, written for users, then the
tag `vX.Y.Z` and `lamproom-release` (bar-anchor's `tools/release.sh`), which
builds, publishes, updates the package and installs it here. `.githooks/pre-push` is a verbatim copy of bar-anchor's
`tools/pre-push`: change it there and copy it back. Turn it on once per
clone with `git config core.hooksPath .githooks`.

To look at the drawer without a daemon:
`lineside-board --shot out.png snapshot.json [today|week|shelf]` draws it
into a plain window and saves a PNG. `tools/sample.py DIR` writes made-up
shots and a snapshot. The window has the app id
`io.github.nathanielinman.Lineside`. A window on a hidden
workspace never draws, so on Nate's desktop run it under Xvfb instead:
`env -u WAYLAND_DISPLAY DISPLAY=:97 GDK_BACKEND=x11 lineside-board --shot ...`
with `Xvfb :97` running. The picker is a layer-shell overlay and can't be
drawn that way; its rules are tested in `pick.rs`.

## Isolation

The machine you work on runs an installed Lineside. Run a development
build through `tools/isolated.sh DIR COMMAND...`:

```sh
tools/isolated.sh /tmp/ls target/debug/lineside daemon &
tools/isolated.sh /tmp/ls target/debug/lineside monitor --focused --json
```

It gives the build its own directories, a made-up desk and a made-up `grim`,
and takes away the display, the compositor's socket, the session bus and
Signal Box. Private directories alone are not enough: a daemon that still has
`WAYLAND_DISPLAY` captures the real screen and takes over the real
clipboard, and one with the session bus sends real notifications. Never put a real screenshot in the
repo or in a test: draw one (`tools/sample.py`, the fake `grim`).

## Rules

- A cancelled pick or a declined ask prints nothing on stdout and exits 1
  (`share-pick` exits 0 with nothing, which the portal reads as cancel).
  Scripts rely on `lineside region && ...`.
- A shot is never lost to a failure after it was taken: the PNG is written
  (atomically) before anything else, and a failure after the index (the
  thumbnail, the links, the clipboard) is logged, not returned.
- The bar line and the tooltip carry counts and where an ask came from,
  never a shot's title: tooltips end up in screenshots.
- The picker never waits on the daemon to draw, and the daemon never waits
  on the board longer than `BOARD_START` to show it.
- No polling. The bar and the board get lines when something changes; the
  clock thread sleeps until frost ends or the day turns.

## When behavior changes

Update in the same commit:

- `docs/design.md` for a new config key, protocol message or rule.
- The README for anything a new user meets (CLI, keys, install, config),
  and its "For agents" section when an agent-facing command changes.
- `packaging/man/lineside.1` and the three files in `packaging/completions`
  for a new command or flag (`cli::tests::documented` checks).
- `docs/assets/hero.py` when the drawer, the picker or the bar module look
  different, then rewrite `hero.svg` with
  `DOT_FILES=~/Sites/dot-files BAR_APPS=~/Sites python3 docs/assets/hero.py`
  (it draws with the dot-files tour's herokit; never edit the SVG by hand).

Commits are conventional, scoped by area: `core`, `pick`, `store`, `share`,
`daemon`, `cli`, `board`, `packaging`, `docs`, `ci`.

## Platforms

Linux only (`platforms` in `docs/assets/suite.toml`), on niri (Nate's
desktop), Hyprland and sway. The desk comes from the compositor's socket
through `bar_anchor` (`capture::read_desk`), the freeze from
zwlr-screencopy (preferring `ext-image-copy-capture-v1`) with `grim` behind it, and shares through Lineside's own
portal on niri, xdg-desktop-portal-hyprland, or xdg-desktop-portal-wlr
(`--wlr`). niri gives no position for a tiled window, so a rule about
windows needs a case for one it knows of but cannot place
(`Desk.unplaced_in`).

## The installed copy

This desk runs the released package, `lamproom-lineside-bin` from
[Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds), in `/usr/bin`. `lamproom-release`
installs a new one; by hand it is
`paru -Sy --pkgbuilds && paru -S lamproom-lineside-bin`.

Never copy a build into `~/.local/bin`: a shell would find that one and the
bar the other. Test a build from `target/`, isolated as above.
