#!/usr/bin/env python3
"""Writes docs/assets/hero.svg: the README's animated hero.

A 13 second loop on the suite's desk, the same Tuesday afternoon every
Lamproom hero shows, under the real waybar. An agent in kitty runs
`lineside request` for the settings page it just changed: Lineside's camera
turns amber. Super+P freezes the screen and the picker dims it, with the
agent's ask at the top. Two clicks, one per corner, take the settings panel:
the shot is answered back to the agent, which prints its path, and the
camera turns frost with 4 today. A click on the camera opens the shelf out
of it: today's shots two to a row, each named for the app it shows, the new
one marked as sent to the agent. A click on This week shows more, and a
click outside closes the drawer.

The bar, the drawer's look and the desk come from dot-files' herokit
(docs/bar/herokit, beside this checkout; DOT_FILES=<dir> points elsewhere):
the bar is drawn from the real waybar config, the drawer's sizes and colors
from bar-anchor's look.css and palette.rs and from this repo's
crates/lineside-board/src/style.css. The drawer below is built widget for
widget the way crates/lineside-board/src/drawer.rs builds it, so the hero
and the board change together. dot-files' desktop tour runs the part above
the panel mark to show this drawer in its own hero.

Every screenshot in it is drawn here from shapes: no real screen is in this
repo.

Pure CSS animation inside the SVG, so GitHub plays it in an <img>. With
reduced motion it is a still of the open drawer.

    python3 docs/assets/hero.py
"""

import os
import sys
from dataclasses import dataclass, replace
from pathlib import Path

sys.dont_write_bytecode = True  # leave no __pycache__ in dot-files
if "herokit" not in sys.modules:  # dot-files' build.py has it loaded already
    sys.path[:0] = [p for p in [os.environ.get("HEROKIT") or os.path.expanduser("~/Sites/herokit"), os.path.join(os.environ.get("DOT_FILES", os.path.expanduser("~/Sites/dot-files")), "docs/bar")] if os.path.isdir(p)]
import herokit as kit  # noqa: E402
from herokit.ui import Widget  # noqa: E402

APP = Path(__file__).resolve().parents[2]

# ---------------------------------------------------------------- the drawer
# crates/lineside-board, widget for widget. The look is bar-anchor's with
# Lineside's own stylesheet on top, as the board loads it.

LOOK = kit.Look(app_css=APP / "crates/lineside-board/src/style.css")
DRAWER_W = 460  # drawer.width, as config.rs ships it
MAX_H = round(0.8 * 1080)  # drawer.max_height of the desk's 1080 px
THUMB_W, THUMB_H = 200, 112  # drawer.rs
CAMERA = "\U000f0100"  # lineside-core bar.rs

# The screens the shots show, drawn from shapes. (x, y, w, h) in a 160 by
# 90 box, scaled to wherever they are drawn.
BG, PANEL, LINE, DIM, FG = "#2e3440", "#3b4252", "#4c566a", "#7b88a1", "#d8dee9"
FROST, GREEN, AMBER, RED, PURPLE = "#88c0d0", "#a3be8c", "#ebcb8b", "#bf616a", "#b48ead"


def _settings():
    out = [("rect", 0, 0, 160, 90, BG), ("rect", 0, 0, 38, 90, PANEL)]
    for i in range(5):
        out.append(("rect", 6, 8 + i * 10, 24 - (i % 2) * 6, 3, FG if i == 1 else DIM))
    out.append(("rect", 46, 7, 34, 5, FG))
    for i, on in enumerate((True, False, True, True)):
        y = 22 + i * 16
        out.append(("rect", 46, y, 60 - (i % 3) * 10, 3.5, FG))
        out.append(("rect", 46, y + 6, 40, 2.5, DIM))
        out.append(("pill", 132, y - 1, 16, 8, FROST if on else LINE, i == 2))
    return out


def _terminal():
    out = [("rect", 0, 0, 160, 90, "#1d2024")]
    widths = (70, 120, 96, 104, 60, 128, 84, 40)
    for i, w in enumerate(widths):
        out.append(("rect", 6, 6 + i * 10, w, 3.5, GREEN if i in (1, 5) else (FROST if i == 0 else DIM)))
    return out


def _chart():
    out = [("rect", 0, 0, 160, 90, BG), ("rect", 8, 8, 60, 4, FG)]
    for i, h in enumerate((30, 44, 26, 52, 60, 38, 66, 48)):
        out.append(("rect", 12 + i * 18, 82 - h, 11, h, FROST if i != 6 else AMBER))
    return out


def _game():
    out = [("rect", 0, 0, 160, 90, "#4c6a88"), ("rect", 0, 58, 160, 32, "#5e7a4f"),
           ("rect", 0, 54, 160, 6, "#a3be8c")]
    for x, h in ((18, 18), (70, 26), (122, 14)):
        out.append(("rect", x, 54 - h, 14, h, "#3b4252"))
    out.append(("rect", 52, 44, 8, 10, AMBER))
    out.append(("rect", 6, 6, 30, 4, FG))
    return out


def _chat():
    out = [("rect", 0, 0, 160, 90, "#1a1d21"), ("rect", 0, 0, 34, 90, "#3f0e40")]
    for i in range(4):
        out.append(("rect", 5, 10 + i * 9, 22, 3, DIM))
    for i, (w, c) in enumerate(((90, FG), (60, DIM), (110, FG), (74, DIM), (96, FG))):
        y = 10 + i * 15
        out.append(("rect", 42, y, 8, 8, PURPLE if i % 2 else FROST))
        out.append(("rect", 54, y + 1, w, 3, c))
    return out


def _editor():
    out = [("rect", 0, 0, 160, 90, "#242933")]
    rows = ((8, 40, PURPLE), (8, 92, FG), (16, 70, FROST), (16, 104, FG), (24, 56, GREEN), (16, 80, FG),
            (8, 20, PURPLE), (8, 64, DIM), (8, 96, FG))
    for i, (x, w, c) in enumerate(rows):
        out.append(("rect", 10 + x, 6 + i * 9, w, 3.5, c))
    return out


SCENES = {"settings": _settings, "terminal": _terminal, "chart": _chart, "game": _game, "chat": _chat,
          "editor": _editor}


def small(w: float, h: float) -> float:
    """Bars and buttons get round ends; backgrounds stay square."""
    return 0.0 if min(w, h) > 24 else min(w, h) * 0.3


def scene(kind: str, x: float, y: float, w: float, h: float) -> str:
    """One made-up screen, scaled into (x, y, w, h)."""
    sx, sy = w / 160, h / 90
    out = []
    for s in SCENES[kind]():
        if s[0] == "rect":
            _, rx, ry, rw, rh, c = s
            out.append(f'<rect x="{x + rx * sx:.1f}" y="{y + ry * sy:.1f}" width="{rw * sx:.1f}" '
                       f'height="{rh * sy:.1f}" rx="{small(rw * sx, rh * sy):.1f}" fill="{c}"/>')
        elif s[0] == "pill":
            _, rx, ry, rw, rh, c, new = s
            px, py, pw, ph = x + rx * sx, y + ry * sy, rw * sx, rh * sy
            out.append(f'<rect x="{px:.1f}" y="{py:.1f}" width="{pw:.1f}" height="{ph:.1f}" rx="{ph / 2:.1f}" '
                       f'fill="{c}"/>')
            knob = px + pw - ph / 2 if c == FROST else px + ph / 2
            out.append(f'<circle cx="{knob:.1f}" cy="{py + ph / 2:.1f}" r="{ph * 0.38:.1f}" fill="{BG}"/>')
            if new:
                out.append(f'<rect x="{px - 3 * sx:.1f}" y="{py - 3 * sy:.1f}" width="{pw + 6 * sx:.1f}" '
                           f'height="{ph + 6 * sy:.1f}" rx="{ph / 2 + 3 * sy:.1f}" fill="none" stroke="{AMBER}" '
                           f'stroke-width="{max(1.0, sx * 0.8):.1f}"/>')
    return "".join(out)


_clip = [0]


class Thumb(Widget):
    """drawer.rs tile(): a gtk::Picture in `.thumb`, kept at 200:112 by its
    AspectFrame whatever the shot's own shape, the shot covering it."""
    node = "picture"

    def __init__(self, kind: str, **kw):
        super().__init__("thumb", size=(THUMB_W, THUMB_H), **kw)
        self.kind = kind

    def content_nat(self, ctx, path):
        return THUMB_W

    def content_min(self, ctx, path):
        return 0.0

    def content_h(self, ctx, path, w):
        return round(w * THUMB_H / THUMB_W)

    def draw_content(self, ctx, path, x, y, w, h):
        r = ctx.look.style(*path).radius
        _clip[0] += 1
        cid = f"lsthumb{_clip[0]}"
        ctx.out.append(f'<clipPath id="{cid}"><rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" '
                       f'rx="{r:g}"/></clipPath><g clip-path="url(#{cid})">{scene(self.kind, x, y, w, h)}</g>')


@dataclass(frozen=True)
class Shot:
    """A shot, as the snapshot carries it (model.rs Shot)."""
    id: int
    caption: str  # Shot::caption: the app, then the repo or the title
    ago: str  # time::ago
    size: str  # width x height
    kind: str  # which made-up screen it shows
    asked: str = ""  # where the agent it was sent to asked from


NEW = Shot(214, "Firefox \u00b7 Settings", "now", "960\u00d7540", "settings", "plos-origins")
TODAY = (
    Shot(213, "kitty \u00b7 lineside", "18m", "1280\u00d7720", "terminal"),
    Shot(212, "Chrome \u00b7 Switchyard history", "1h", "1600\u00d7900", "chart"),
    Shot(211, "Godot \u00b7 detour-33", "3h", "1920\u00d71080", "game"),
)
WEEK = TODAY + (
    Shot(205, "Slack \u00b7 #studio", "Mon 16:40", "1440\u00d7810", "chat"),
    Shot(198, "Neovide \u00b7 plos-origins", "Mon 10:12", "1600\u00d7900", "editor", "plos-origins"),
)


@dataclass(frozen=True)
class Ask:
    what: str
    place: str
    ago: str


ASK = Ask("the settings page with the new toggle", "plos-origins", "now")


@dataclass(frozen=True)
class Desk:
    """What the drawer shows (a Snapshot and the tab)."""
    level: str  # header tone: "caution", "frost", "idle"
    chip: str
    today: int
    kept: int
    tab: str
    shots: tuple
    asks: tuple = ()


OPEN = Desk("idle", "quiet", 4, 731, "Today", (NEW,) + TODAY)
WEEKLY = replace(OPEN, tab="This week", shots=(NEW,) + WEEK)
ASKING = Desk("caution", "agent waiting", 3, 730, "Today", TODAY, (ASK,))


def ask_card(a: Ask):
    """drawer.rs ask_card()."""
    head = kit.HBox([kit.Label(f"An agent in {a.place} asked for a shot", "name", ellipsize=True, hexpand=True),
                     kit.Label(a.ago, ["sub", "time"])], 6)
    row = kit.actions([kit.Button(kit.Label("Take it  Super+P"), "primary"), kit.Button(kit.Label("Send selected")),
                       kit.Button(kit.Label("Decline"))])
    return kit.Box("v", [head, kit.Label(a.what, ["sub", "what"], wrap=True, lines=3), row], 6,
                   ["tile", "caution", "ask"])


def tile(s: Shot, asking: bool, k: int):
    """drawer.rs tile()."""
    sub = f"#{s.id} \u00b7 {s.ago} \u00b7 {s.size}" + (f" \u00b7 sent to {s.asked}" if s.asked else "")
    buttons = [kit.Button(kit.Label(t), spot=f"{t.lower()}:{s.id}") for t in ("Copy", "Path", "Edit")]
    if asking:
        buttons.append(kit.Button(kit.Label("Send"), "primary", spot=f"send:{s.id}"))
    return kit.Box("v", [Thumb(s.kind), kit.Label(s.caption, "name", ellipsize=True, xalign=0.0),
                         kit.Label(sub, "sub", ellipsize=True, xalign=0.0), kit.HBox(buttons, 4, "actions")], 5,
                   ["tile", "shot"], spot=f"shot:{k}")


def panel(d: Desk) -> kit.Drawn:
    header = kit.header("LINESIDE", sub=f"{d.today} today \u00b7 {d.kept} kept", status=d.level, chip=d.chip)
    header.children[0] = kit.Label(CAMERA, ["lamp", d.level], valign="center")
    body = [header]
    if d.asks:
        body.append(kit.VBox([ask_card(a) for a in d.asks], 6, "asks"))
    today = sum(1 for s in d.shots if s.ago == "now" or s.ago.endswith(("m", "h")))
    body.append(kit.tabs([("Today", today or None, False), "This week", "Shelf"], d.tab))
    n = len(d.shots)
    count = kit.Label(f"{n} shots" if n != 1 else "1 shot", ["dim", "count"], ellipsize=True, hexpand=True)
    body.append(kit.HBox([count, kit.actions([kit.Button(kit.Label("Take a shot")), kit.Button(kit.Label("Ruler"))])], 8))
    tiles = [tile(s, bool(d.asks), k) for k, s in enumerate(d.shots)]
    rows = [kit.HBox(tiles[i:i + 2] + ([kit.Space()] if len(tiles[i:i + 2]) == 1 else []), 8, homogeneous=True)
            for i in range(0, len(tiles), 2)]
    body.append(kit.VBox(rows, 8, "shots"))
    body.append(kit.footer([("\u23ce", "copy"), ("p", "path"), ("e", "edit"), ("o", "open"), ("t", "take"),
                            ("Esc", "")]))
    return kit.Panel(LOOK, "lineside", DRAWER_W, body, spacing=10, max_h=MAX_H).draw()


# Each look by name, for `preview.py --panel lineside open` in dot-files.
PANELS = {"open": lambda: panel(OPEN), "week": lambda: panel(WEEKLY), "asking": lambda: panel(ASKING)}


def draw_drawer(d: Desk):
    """One state of the drawer, for dot-files' tour: (svg, height, spots),
    spots as (x, y, w, h) in the drawer's own coordinates: shot:<i> (the
    tiles, top down), copy:<id>, path:<id>, edit:<id> and send:<id> (their
    buttons), tab:today, tab:this week and tab:shelf."""
    p = panel(d)
    return p.svg, p.h, p.spots


def center(spot):
    x, y, w, h = spot
    return x + w / 2, y + h / 2


# ---- end of the panel ----
# dot-files' bar hero (docs/bar/apps.py) runs everything above this line
# to draw the panel in its own tour, so keep the panel's code above it and
# the story below it.

from svgkit import CUT, Svg, esc, shown, visible_points  # noqa: E402

T = 13.0  # loop seconds
ASK_AT = 0.6  # the agent runs `lineside request`
FREEZE = 1.7  # Super+P: the picker freezes and dims the screen
CORNER_1, CORNER_2 = 2.6, 3.6
SHOT = 3.75  # the picker closes and the shot is kept
CLICK_LAMP, OPEN_AT = 5.4, 5.48
CLICK_WEEK = 7.6
CLICK_OUT = 10.2
RESET = 12.4  # the desk goes back to how the loop starts
STILL = 6.6  # reduced motion: the drawer open on today's shots

ALT = (
    "A dark desktop under a floating Gantry bar of frosted pills. A Firefox window shows a settings page with a new "
    "toggle ringed in amber, and beside it in kitty an agent runs lineside request for the settings page with the "
    "new toggle: Lineside's camera in the bar turns amber with 1?. Super+P freezes the screen and the picker dims "
    "it, with a banner at the top that reads: An agent in plos-origins asked for: the settings page with the new "
    "toggle, then Region, Window and Monitor, the letters A Arrow, B Box, C Circle, D Draw and R Redact, and click one "
    "corner, then the other. One click on the panel's top "
    "left corner marks it in amber; a second click on its bottom right takes it in a frost frame. The picker "
    "closes, kitty prints the shot's path, and the camera turns frost with 4. A click on the camera opens the "
    "Lineside drawer out of it: 4 today and 731 kept, tabs for Today, This week and Shelf, and today's shots two "
    "to a row as thumbnails, each with its app and what it shows (Firefox, Settings, sent to plos-origins; kitty; "
    "Chrome, Switchyard history; Godot, detour-33) and Copy, Path and Edit buttons. A click on This week shows "
    "two more from Monday, and a click outside closes the drawer."
)

hero = kit.Hero(T, STILL, ALT, changes={
    # Nothing is playing, so Tannoy's pill is away.
    "custom/tannoy": [(0.0, "stopped")],
    "custom/lineside": [(0.0, "quiet"), (ASK_AT + 0.1, "amber"), (SHOT + 0.05, "frost"), (OPEN_AT, "seen"),
                        (RESET, "quiet")],
})
W, H = 1920, 1080
view = kit.View(W - 1200, H - 1200 * kit.CANVAS_H / kit.CANVAS_W, 1200)
hero.view(view)
svg: Svg = hero.svg
VX, VY = view.x, view.y

# The desk: Firefox on the settings page, kitty beside it.
FX, FY, FW, FH = VX + 24, VY + 24, 700, 520
KX, KY, KW, KH = FX + FW + 20, FY, 1200 - 24 * 2 - FW - 20, 520
hero.window(FX, FY, FW, FH, "Firefox \u00b7 localhost:5173/settings")
hero.window(KX, KY, KW, KH, "kitty \u00b7 ~/Sites/plos-origins")
# The page: the panel the shot takes, inset in the window.
PX, PY, PW, PH = FX + 40, FY + 70, FW - 80, round((FW - 80) * 90 / 160)
svg.add(scene("settings", PX, PY, PW, PH))


def words(x, y, s, size=14, fill=FG, bold=False, anchor="middle") -> str:
    """A <text> in the hero's embedded font (svgkit's Svg.text, as a string)."""
    s = shown(s)
    svg.chars["bold" if bold else "bar"].update(s)
    fam = "barb" if bold else "bar"
    return (f'<text x="{x:.1f}" y="{y:.1f}" font-family="{fam}" font-size="{size}" fill="{fill}" '
            f'text-anchor="{anchor}">{esc(s)}</text>')


def text(x, y, s, size=14, color=FG, start=0.0, end=None):
    """A line of text in kitty, shown from `start` to `end`."""
    body = words(x, y, s, size, color, anchor="start")
    if start <= 0 and end is None:
        svg.add(body)
        return
    stop = end if end is not None else RESET
    vis = svg.keyframes("opacity", visible_points([(start, stop)], fade=0.12, loop=T))
    on = 1 if start <= STILL < stop else 0
    svg.add(f'<g class="a" style="animation-name:{vis}" opacity="{on}">{body}</g>')


tx, ty = KX + 16, KY + 64
text(tx, ty, "$ lowprio cargo test", 13, DIM)
text(tx, ty + 22, "test result: ok. 61 passed", 13, GREEN)
text(tx, ty + 56, "$ lineside request \\", 13, FG, ASK_AT)
text(tx, ty + 78, '  "the settings page with', 13, FG, ASK_AT)
text(tx, ty + 100, '   the new toggle"', 13, FG, ASK_AT)
text(tx, ty + 126, "waiting for a shot \u00b7", 13, AMBER, ASK_AT + 0.15, SHOT)
text(tx, ty + 148, "the lamp is amber", 13, AMBER, ASK_AT + 0.15, SHOT)
text(tx, ty + 126, "~/Pictures/Screenshots/", 13, FROST, SHOT + 0.12)
text(tx, ty + 148, "2026/12/17-1432-firefox-", 13, FROST, SHOT + 0.12)
text(tx, ty + 170, "settings.png", 13, FROST, SHOT + 0.12)

# The picker: the frozen screen dimmed, the banner, then the corners.
A = (PX - 6, PY - 6)
B = (PX + PW + 6, PY + PH + 6)


def over(body: str, start: float, end: float, fade=0.1, leave=None):
    """Something over the desk from `start` to `end`, fading in over `fade`
    and out over `leave` (the same, unless given)."""
    vis = svg.keyframes("opacity", [(0.0, "0"), (start, "0"), (start + fade, "1"), (end, "1"),
                                    (end + (fade if leave is None else leave), "0")])
    on = 1 if start <= STILL < end else 0
    hero.over.append(f'<g class="a" style="animation-name:{vis}" opacity="{on}">{body}</g>')


over(f'<rect x="0" y="0" width="{W}" height="{H}" fill="#0b0d10" fill-opacity=".45"/>', FREEZE, CORNER_2, leave=CUT)
# The selection after both corners: the dim lifts inside it. One dim cuts to
# the other; fading, the two would stack and the screen blink darker.
sel = (f'<path fill-rule="evenodd" fill="#0b0d10" fill-opacity=".45" d="M0,0 H{W} V{H} H0 Z '
       f'M{A[0]},{A[1]} V{B[1]} H{B[0]} V{A[1]} Z"/>'
       f'<rect x="{A[0]}" y="{A[1]}" width="{B[0] - A[0]}" height="{B[1] - A[1]}" fill="none" stroke="{FROST}" '
       f'stroke-width="2"/>')
over(sel, CORNER_2, SHOT, fade=CUT, leave=0.05)
BW = 860
bx, by = VX + (1200 - BW) / 2, VY + 40
banner = (f'<rect x="{bx}" y="{by}" width="{BW}" height="86" rx="12" fill="#1d2024" '
          f'stroke="{LINE}"/>')
banner += words(bx + BW / 2, by + 26, "An agent in plos-origins asked for: the settings page with the new toggle",
                14, AMBER)
for dx, name, color in ((-354, "Region", FROST), (-274, "Window", DIM), (-190, "Monitor", DIM), (-134, "|", LINE),
                        (-78, "A Arrow", DIM), (10, "B Box", DIM), (94, "C Circle", DIM), (186, "D Draw", DIM),
                        (286, "R Redact", DIM)):
    banner += words(bx + BW / 2 + dx, by + 51, name, 15, color, bold=name == "Region")
banner += words(bx + BW / 2, by + 72, "click one corner, then the other \u00b7 Space window \u00b7 right-click undo "
                "\u00b7 Tab mode \u00b7 Esc cancel", 12, "#9ea6b2")
# The first corner: amber, with hairlines to the edges of the screen.
first = (f'<path d="M{A[0]},0 V{H} M0,{A[1]} H{W}" stroke="{AMBER}" stroke-opacity=".35" stroke-width="1"/>'
         f'<circle cx="{A[0]}" cy="{A[1]}" r="5" fill="{AMBER}"/>')
over(first, CORNER_1, CORNER_2, fade=0.05)
# The banner lies over the hairlines, as the picker's overlay does. It snaps,
# as the freeze does: half faded, the page reads through its words.
over(banner, FREEZE, SHOT, fade=CUT)
label = (f'<rect x="{B[0] - 160}" y="{B[1] + 10}" width="160" height="26" rx="7" fill="#1d2024" '
         f'fill-opacity=".9"/>' + words(B[0] - 80, B[1] + 28, "960 \u00d7 540 \u00b7 Firefox", 13, FG))
over(label, CORNER_2, SHOT, fade=0.05)
# The shot: a short flash over what was taken.
over(f'<rect x="{A[0]}" y="{A[1]}" width="{B[0] - A[0]}" height="{B[1] - A[1]}" fill="#fff" fill-opacity=".35"/>',
     SHOT, SHOT + 0.25, fade=0.08)

# Super+P, shown as the keys are pressed.
keys = (f'<rect x="{VX + 24}" y="{VY + 560}" width="120" height="34" rx="9" fill="#1d2024" fill-opacity=".85" '
        f'stroke="{LINE}"/>' + words(VX + 84, VY + 582, "Super + P", 15, FG))
over(keys, FREEZE - 0.35, FREEZE + 0.6)

# The drawer: today's shots, then this week's.
opened, weekly = panel(OPEN), panel(WEEKLY)
drawer = hero.panel("custom/lineside", [(0.0, opened), (CLICK_WEEK + 0.1, weekly)], OPEN_AT, CLICK_OUT + 0.05)
hero.click(CORNER_1, A)
hero.click(CORNER_2, B)
hero.click(CLICK_LAMP, "custom/lineside")
hero.click(CLICK_WEEK, drawer.point("tab:this week", CLICK_WEEK))
hero.press(drawer, "tab:this week", CLICK_WEEK)
hero.click(CLICK_OUT, (FX + 200, FY + 300))
hero.rest = hero.to_canvas((FX + 300, FY + 400), 0)

out = hero.render()
Path(__file__).with_name("hero.svg").write_text(out, encoding="utf-8")
print(f"wrote hero.svg ({len(out) // 1024} KB); drawer {DRAWER_W}x{opened.h:.0f} at ({drawer.x:.0f}, "
      f"{drawer.bottom - opened.h:.0f})")
