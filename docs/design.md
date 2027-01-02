# Lineside design

The spec. The README is the tour; this is what the code promises. Change it
in the same commit as the behavior.

## Pieces

- `lineside daemon` holds the shelf's index, the asks that wait and the
  lamp. It serves a Unix socket, `$XDG_RUNTIME_DIR/lineside/lineside.sock`,
  to everything else. A second daemon finds the lock (`daemon.lock`, flock)
  held and exits 75, which the systemd unit treats as success.
- `lineside-board` is one GTK4 layer-shell process holding the picker
  (one overlay per monitor, namespace `lineside-picker`, exclusive
  keyboard) and the drawer (namespace `lineside`, anchored at the lamp you
  clicked by `bar_anchor::drawer`). The daemon starts it when it has
  something to show and no board is listening.
- `lineside bar` is the waybar module: it subscribes to the socket and
  prints the daemon's lines.
- `lineside portal` is the screen cast and screenshot portal for niri, a
  process of its own that D-Bus starts. It asks the daemon what to share and
  for each shot.
- The CLI talks to the socket and starts the daemon when none runs. A
  daemon whose binary an upgrade replaced is swapped for the new one by
  the next command.

`lineside-core` has the desk, the picker's rules, the frame, naming, the
shelf, the share picker's format, the bar line, config and the protocol. It
runs no processes and has no GTK, so every rule below has a test there.

## A shot

1. **Hide.** If the drawer is open, the daemon closes it and waits 350 ms
   for it to leave the screen. `--delay` waits after that. Then the apps
   in `[shots] hide` (Telegraph and Tannoy by default) get
   `{"cmd":"hide_for_capture","ms":400}` on their sockets
   (`<APP>_RUNTIME_DIR/<app>.sock`, else `$XDG_RUNTIME_DIR/<app>/<app>.sock`):
   Telegraph takes its popups off screen and Tannoy hides its title and
   cover for 400 ms. The daemon waits at most 150 ms for their `{"ok":true}`
   and, when any said yes, 100 ms more for the bar and compositor to draw
   it. One that answers `"hidden":false` had nothing on screen and adds no
   wait. An app that is not running or too old to know the request costs
   nothing and stays in the shot. Hyprland's `no_screen_share` layer rule
   would only black those layers out, so the apps hide themselves.
2. **Read the desk.** Monitors and windows from the compositor's socket,
   through `bar_anchor` (Hyprland, niri or sway), topmost first. niri says
   where a window is only when it floats: a tiled one cannot be picked or
   cut out, and `window --active` on one fails and says to take a region.
   `LINESIDE_DESK` (a file with Hyprland's two lists) stands in for tests.
3. **Freeze.** With `[shots] capture = "auto"` (default), Lineside
   captures every `wl_output` directly via `ext-image-copy-capture-v1`
   when advertised (falling back to `zwlr-screencopy-v1`, handling
   `Y_INVERT`, all eight `wl_output` transforms, and mixed scales) into
   `$XDG_RUNTIME_DIR/lineside/frame.ppm` atomically, falling back to
   `grim -t ppm` if neither Wayland capture protocol is advertised.
   `"builtin"` requires `ext-image-copy-capture-v1` or `zwlr-screencopy-v1`;
   `"grim"` always spawns `grim`. The board
   shows each monitor's slice of it as a texture under the picker, so
   whatever was on screen (menus, tooltips, the cursor's hover) stays while
   you pick.
4. **Pick.** The daemon sends the board a `Pick` with the desk, the frame
   and a prompt, and waits for `Picked`: the selection or nothing. A board
   that does not connect within 6 s fails the shot with "the picker did not
   start; see board.log". A pick open for 10 minutes is cancelled.
   `--active` and `--focused` skip the picker.

   While a colour is picked (from before the freeze until the pick ends)
   Layover's night light is off: the daemon sends
   `{"cmd":"picking","on":true}` to its socket
   (`LAYOVER_RUNTIME_DIR/daemon.sock`, else
   `$XDG_RUNTIME_DIR/layover/daemon.sock`) and `"on":false` when the pick is made, cancelled or failed, or the
   daemon is told to quit. It waits at most 100 ms for each answer, and an
   absent or older Layover changes nothing.
5. **Keep.** The daemon crops the frame, draws the marks on it, writes the PNG (to `.png.part`,
   then renamed), describes it, indexes it, answers an ask, starts the
   frost, makes the thumbnail, moves the links and copies it. Only the
   crop and the PNG can fail the shot.

### The picker's rules

`pick.rs`, a state machine from inputs to an outcome:

| Input | Region | Window | Monitor |
| --- | --- | --- | --- |
| Press | first corner, then the second | the window under it | the monitor under it |
| Press within 6 px of the first corner | ignored (a bouncing switch) | | |
| Drag of more than 6 px, release | the dragged rectangle | | |
| Space | the window under the pointer | | |
| A, B, C, D, R | arm the pen (arrow, box, circle, draw, solid redact); the same letter again puts it away | the same | the same |
| Right-click, Backspace | forget the first corner, else cancel | cancel | cancel |
| Shift held | corners snap to the nearest edge of a window shown on that monitor, or of the monitor, within 12 px, across and down on their own; letting go puts the corner back under the pointer | | |
| Tab | next mode of those offered | | |
| 1 to 9 | that monitor, in the order Hyprland lists them | | |
| Esc | cancel | | |

A region includes both corners and is cut to what the monitors show; one
that falls entirely off them is not a selection and the picker waits.
Colour mode is one press on a pixel. A held key counts once.

### The ruler

`lineside ruler` is a pick in ruler mode, on the frozen frame and with no
other mode to step to. `rule` in `pick.rs` has its rules and `ruler.rs` what it
says about a measurement.

| Input | Ruler |
| --- | --- |
| Press | the first end, then the second |
| Press within 6 px of the first end | ignored (a bouncing switch) |
| Drag of more than 6 px, release | the measurement, from press to release |
| Press within 6 px of the second end, or of where the button let go until the pointer has left | picks that end up again: a drag that dropped carries on. Before the pointer has left, the end stays put for the first 6 px (a bouncing switch) |
| Press anywhere else, once measured | the first end of another |
| Shift held | the second end goes level with the first, straight above or below it, or to a square's corner, whichever is nearest; a square stops at the edge of the desk |
| Enter, or Copy on the label once measured | takes what is shown, measured to the pointer if there is no second end yet |
| Esc, right-click, Backspace | close |

- Both end pixels count, as in a region. Sizes are logical pixels. On a scaled
  monitor the size in its own pixels is given too, with each edge rounded, at
  the scale of the monitor most of the measurement is on.
- A line one pixel thick is as long as its long side. A ratio is written in
  whole numbers up to 32 (`16:9`), else as `2.39:1`.
- The daemon answers `Capture` with `measure {rect, scale, pixels}` and keeps
  nothing. Whoever asked (the CLI or the drawer) copies `WxH`.

### Marks

With the pen armed, whatever would finish the pick (a second corner, a
window, a monitor, Space, a digit) keeps it open on that selection instead,
and these rules take over. `mark.rs` has the marks and `pick.rs` the rules.

| Input | While marking |
| --- | --- |
| Press | the mark's first point, then its second: an arrow's tail and tip, two corners of a box, circle or redaction region, where a drawn line starts and ends |
| Motion | shows the mark; a drawn line gets a point every 3 px |
| Drag of more than 6 px, release | the mark, from press to release |
| A, B, C, D, R | that mark from here on; one half placed is dropped |
| Right-click, Backspace | the half-placed mark, else the last one, else back to picking with the first corner kept |
| Space | takes the shot, once something is drawn |
| Enter | takes the shot, drawn on or not |
| Esc | cancel |

- Points are cut to the selection, and so is what is drawn.
- A press within 6 px of the click that ended the last step (the second
  corner, a mark) is the switch bouncing, until the pointer has moved off it.
  After a dragged line it is a contact that dropped, and the line carries
  on. An arrow or a circle smaller than that is not placed.
- A circle is the ellipse through the corners of the clicked box, so it goes
  around the thing.
- The picker and the PNG draw the same lines (`mark::strokes`): 5 logical
  pixels in `marks.color` over a dark edge, scaled to the frame.
- The pen comes with the pick (`PickSpec.pen`, the color). The share picker,
  `lineside pick` and the colour picker keep no picture, so they send none
  and the letters do nothing.
- The shelf keeps the marks in the shot's own pixels, and `--json` prints
  them as `marks`: `{"arrow": {"from": [x, y], "to": [x, y]}}`,
  `{"box": {"at": [x, y], "size": [w, h]}}`,
  `{"circle": {"at": [x, y], "size": [w, h]}}` (the box, not the ellipse),
  `{"draw": [[x, y], ...]}` and
  `{"redact": {"at": [x, y], "size": [w, h]}}` (irreversible solid fill).

### Naming

`<dir>/YYYY/MM/DD-HHMM-<app>-<what>.png`: the app is the window that covers
at least 30% of the shot (its class, shortened: `google-chrome` is
`chrome`), else the focused window when it is on the shot's workspace but the
compositor gave it no place (tiled on niri), else the mode; what is the repository of the shell in that
window (found through `/proc`, reading `.git` without running git), else
the first four words of its title. A name already taken gets `-2`, `-3`.

The index keeps the path, the time, the size, the mode, the app, the title,
the workspace, the monitor, the shell's directory, the repository and its
commit, every window in the shot with how much of it each covers, the marks
drawn on it, and who the shot was sent to, where an added picture came from, and which
boxes are redacted on outgoing copies.

## Text

`lineside text` is a shot that keeps nothing: the same freeze and picker
(region first, Tab for a window or a monitor; `--active` and `--focused`
skip it), then the crop goes to `tesseract stdin stdout` (one thread each,
`OMP_THREAD_LIMIT=1`) and the reply carries its text, which the CLI prints
and copies. `lineside_core::ocr` prepares the picture: gray, scaled up
bilinearly (3x when small, 2x otherwise, since tesseract misses most text
under 12 px at its own size), with a white margin, sent as an 8-bit PGM. It
is cut into overlapping strips that are read side by side, and a strip with
both light and dark parts is read both ways up, each time with the other part
blanked, since tesseract reads only one of the two; a word read twice is kept
once. Tesseract's answer loses page breaks, trailing spaces and runs
of blank lines. No text exits 1; `--notify` says what was copied or that
nothing was.

## Retakes and pairs

The daemon remembers the last region shot (its rectangle, monitor and
shot number) in `~/.local/state/lineside/last-region.json`, so it outlives
a restart. `lineside retake` (Super+Shift+P) freezes the desk and keeps that
rectangle again with no picker, cut to what the monitors show now; it fails
with a message when there is no last region or it is off every monitor.
The new shot's `pair` is the shot it repeats, and it becomes the last
region's shot, so retakes chain: each pairs with the one before.

A shot with a pair shows in the drawer as both thumbnails side by side,
before on the left, with "after #N". `b` (or its Pair button) copies the
two joined into one PNG, `frame::side_by_side`: before, a 16 px gap,
after, the shorter centred down, on the bar's night colour. The joined
picture is cached in `~/.cache/lineside/pairs/<before>-<after>.png` and
remade when either shot is newer. A pair whose before is gone copies
nothing and says so.

## Pins

`lineside pin [ID]` (the drawer's Pin button, `n`) asks the daemon, which
looks the shot up (the newest without an ID) and sends the board
`Pin {path, monitor}` with the focused monitor, starting the board if it is
not running. The board opens a layer-shell window per pin on the overlay
layer (namespace `lineside-pin`), anchored top left and placed by its
margins, 48 px in from the monitor's top right, each further pin 32 px down
and left. It starts at most 45% of the monitor either way (never larger than
the shot's logical size); the wheel scales it from 10% to 200%. A drag
moves its margins. Its keyboard is on demand: Esc closes it once it has
been clicked, the x always. Pins live in the board process and go when the
daemon quits.

## Tidy

`[[tidy]]` rules in the config take old shots off the shelf: each has
`older_than_days`, an optional `app` (the window class, any case; empty or
`*` for any) and an `action`, `archive` (moved to the rule's `to` folder,
keeping their `YYYY/MM` folders, never over a file there) or `delete`
(moved to the desktop's trash, `$XDG_DATA_HOME/Trash` with a `.trashinfo`,
so a file manager can restore it). A shot goes by the first rule that
matches. A rule with a problem (archive without `to`, `to` inside the
shots folder, zero days) is passed by and named in the daemon's log. There
are no rules by default.

The daemon runs them ten minutes after it starts and then once a day;
`lineside tidy` runs them now, `--dry-run` only lists what would leave.
`lineside keep ID` (or `K` in the drawer, which flips it) marks a shot to
keep (the `keep` column); tidy passes it by and its line says "kept".

## The shelf

`~/.local/state/lineside/shelf.db` (SQLite) indexes the PNGs in
`shots.dir`. When the daemon starts and each time the drawer opens, it syncs
the index with the folder: PNGs it doesn't know join as mode `file` with
their modification time, and rows whose file is gone are dropped. When the
folder itself is missing or cannot be read (a drive not mounted), nothing
is dropped. Lineside never deletes or renames a file you made. A shot's
number is never given out again.

Each shot's text is read once, in the background: a thread in the daemon
takes the newest shot whose `text` is NULL, runs `tesseract` over it at
idle priority (prepared as in Text above, one strip at a time) and stores what it read
(empty for none, or for a file it cannot read). A new shot wakes it, so it
is searchable within seconds; the rest of the shelf, and shots that join
from the folder, follow when nothing else is waiting, and it looks again
every 10 minutes. Without tesseract it says so once an hour and reads
nothing. `[shots] read_text = false` turns it off; `lineside doctor` says
how many shots are read.

A search (the drawer's box, `/` to focus it, and `lineside ls --text`)
keeps shots where every word, any case, is in the text, the title or the
app, newest first, across the whole shelf. The drawer reads it off the GTK
thread; Enter in the box copies the first shot found, Down goes to the
shots, Esc clears it.

Thumbnails (480 by 270, cover) are made by the board on a thread of its own
into `~/.cache/lineside/thumbs/<id>.png` and remade when the shot is newer.
That path is a contract: Switchyard's history shows a run's `lineside add`
picture from it. The drawer keeps the pictures of the page it shows and the
one on either side. Thumbnails, pairs and redacted copies of shots that left
the shelf are deleted when the daemon starts, when a sync finds shots gone
and when tidy takes them.

## Redaction

Before a shot leaves Lineside (clipboard copy, drag out, paired copy, agent
ask answer, `current.png` links, or `Outgoing`), Lineside scans its OCR words
with bounding boxes (`tesseract stdin stdout tsv`, mapped back to original
pixels) against two layers:

1. **Token shapes** (`redact.rs`): OCR-resilient scanning at non-alphanumeric
   boundaries for prefixed tokens (`gh[pousr]_`, `github_pat_`, `glpat-`,
   `sk-ant-`, `sk-`/`sk_live_`/`sk_test_`, `[xX][o0][xX][bpars][a-z]?-`
   including a duplicated leading `X`/`x`, `A[KS][I1l|T]A`, `A[I1l|T]za`),
   JWTs (`eyJ...`), 32+ char hex runs (tolerating minor OCR glitches) and 32+
   char high-entropy base64/base64url runs, plus split same-line spans and
   multi-line wrapped continuations.
2. **Optional Signal Box (`broker`) digest match** (`broker.rs`): when
   `grantd.sock` (or `LINESIDE_BROKER_SOCK`) answers, Lineside requests a
   per-boot HMAC key (`{"op":"digest_key"}` ->
   `{"key":"<hex>","key_id":"...","min_len":8,"fold":"v1","live":true}`),
   sends keyed HMAC-SHA256 digests of `v1` confusable-folded raw and split
   candidate tokens (`rn` -> `m`, `O` -> `0`, `l`/`I`/`|` -> `1`, floor 6)
   in batches of 4096 via `{"op":"match_digests","key_id":"...","digests":[...]}`
   (retrying once on `stale_key`), and blacks out every returned word `index`
   from `matches`. No secret values or OCR text cross the socket. With no
   broker, an older one or one with nothing granted (`live: false`), layer 1
   works alone. A broker that is running but fails or does not answer in 2 s
   may know a secret in the shot, so the shot is withheld.

Hits are filled solid black (not blurred) with a 3 px margin on a
content-addressed cached copy in `~/.cache/lineside/redacted/<id>-<tag>.png`
(tagged by source mtime and sorted boxes); the kept shot on the shelf is never
modified. Redaction covers what tesseract can read: text too small, too
faint or too stylized for it goes out as it is, and so does everything when
`tesseract` is not installed. Redact by hand (`R`) what must not leave.
A scan that fails, or takes longer than 45 s, withholds the shot: it stays
on the shelf, and the clipboard, `current.png` and agent answers do not get
it. The reply says so in `withheld`, which the CLI prints on stderr and sends
as a notification. Redaction is serialized per shot. Detected
boxes persist in the shelf index so redacted shots stay redacted after grants
expire. Editing a shot from the drawer re-scans it and relinks
`current.png`/`last.png`. `lineside last` returns the outgoing path unless
`--original` is passed (starting the daemon to scan if an offline shot is
unscanned or edited). `ls --json` includes `outgoing` on redacted shots,
marks unscanned or edited shots with `"unscanned": true`, and masks redacted
tokens as `[redacted]` in `ls --text --json`. The drawer shows a `redacted N`
chip with a menu (and right-click) to copy the original or its path on purpose.
`[shots] redact = false` turns redaction off.

## Adding outside pictures

`lineside add FILE [--app NAME] [--what TITLE] [--from KIND:REF] [--json]`
sends `Add` to the daemon, which validates the PNG, copies the raw bytes
atomically into `<shots>/YYYY/MM/` (never overwriting an existing name, adding
`-2`, `-3`), records mode `added` with the given app, title and `from` source
(`yard:<task>/<run>`, `logbook:<file>@<seconds>`), builds its thumbnail, and
wakes the background text reader. `from` must match `KIND:REF` with an ASCII
kind (`[A-Za-z0-9_-]+`), a non-empty ref and no control characters. Unlike a capture, `add` never touches pending asks, the clipboard, the
`current.png`/`last.png` links or `last_region` (`last.png` skips `added`
rows when choosing the previous capture). Added pictures join the shelf for
`ls`, `last` and `pin` (without an ID) in shelf order. The drawer shows
`from <source>` in the shot's detail line and `ls --json` includes `from`.

## Asks

`lineside request WHAT` sends `Ask`, and the daemon answers when a shot is
given to it: the next shot taken (`Capture` with no `answer` goes to the
oldest ask), one sent from the drawer (`Answer`), or a decline (`Decline`,
exit 1). An agent that hangs up while it waits (killed, or its terminal
closed) takes its ask with it. `--timeout` (default 10 minutes, at most a day) ends it the same way as a
decline. While any ask waits the lamp is amber, the picker's banner shows
the oldest ask, and the drawer shows each one with Take it, Send selected
and Decline. An ask remembers the asking shell's directory, and the shot
records it as `asked`.

## The lamp

| Level | When | Class | Text |
| --- | --- | --- | --- |
| quiet | otherwise | `quiet` | the camera and today's count |
| frost | `lamp.fresh_minutes` after a shot, until the drawer opens | `frost` | the same |
| amber | an ask waits | `amber` | the camera and `N?` |

`picking` is added while the picker is open, and `offline` is the class
when no daemon answers. With `[bar] show_count = false`, only the camera
glyph is shown. The tooltip says today's count, the shelf's size
and where asks came from, never a title.

## The share picker

`lineside share-pick` is `custom_picker_binary` for
xdg-desktop-portal-hyprland. It reads `XDPH_WINDOW_SHARING_LIST`
(`handle[HC>]class[HT>]title[HE>]address[HA>]` per window) and prints one
line: `[SELECTION]/screen:NAME`, `[SELECTION]/window:HANDLE` or
`[SELECTION]/region:NAME@X,Y,W,H` (relative to that monitor). Nothing
printed is a cancelled share.

With `share.ask = false` it prints `share.monitor` (`leftmost`, `focused`
or a connector name) without opening anything. Otherwise it opens the
picker with window and monitor modes. Either way the line is remembered
for `share.remember_secs` and answers the portal's next request once:
Chrome asks twice per share. A portal that names the app gets it back only
for the same app. When the portal passes `--allow-token` (the
app asked to persist the share) and `share.restore` is on (the default),
the line carries the `r` flag (`[SELECTION]r/screen:DP-3`): the portal
hands the app a restore token, and its next share of the same source
starts without the picker. `share.restore = false` keeps every share
asking.

`lineside share-pick --wlr` is `chooser_cmd` for xdg-desktop-portal-wlr
(`chooser_type = simple`). It offers monitors only and prints the bare
output name (`DP-3`).

## The portal

`lineside portal` owns `org.freedesktop.impl.portal.desktop.lineside` and
serves `org.freedesktop.impl.portal.ScreenCast` version 4 at
`/org/freedesktop/portal/desktop`: monitors and windows, with the cursor
hidden, embedded or as metadata. niri does the casting, through its
`org.gnome.Mutter.ScreenCast`.

- A session and its request belong to the bus name that made them. Any other
  caller's `SelectSources` and `Start` fail, and its `Close` is
  `AccessDenied`. At most 64 sessions are open at once; `CreateSession`
  fails past that.
- `SelectSources` keeps `types`, `cursor_mode`, `multiple` (one stream is
  given either way), `persist_mode` and `restore_data`. A cursor mode is one
  bit for the portal (1, 2, 4) and a number for Mutter (0, 1, 2).
- `Start` sends the daemon `Share` with `modes`, `app`, `restore` and a
  `token`. The daemon answers with a `source`: the last answer again, else
  `share.monitor` with `ask = false`, else what `restore` names if it is
  still there, else the picker with those modes. An app that takes only
  windows is always asked. If the app gives up first, or the session ends any
  other way, `EndShare {token}` takes the picker down.
- Then Mutter's `CreateSession`, `RecordMonitor` or `RecordWindow`, and
  `Start`. niri may announce the PipeWire node (`PipeWireStreamAdded`)
  before its `Start` returns, so one match rule on Mutter's signals is in
  place before the portal owns its name, and the stream is known to the
  session before `Start` is called. A node that is not there in 5 s fails
  the share.
- Restoring: the app holds a `restore_token` that only the frontend knows.
  The portal gives and gets `restore_data`, `(suv)`: `lineside`, 1 and a
  JSON string with the source and `NIRI_SOCKET`. A window is restored only
  in the same niri session and with the same class, since a new session
  gives its ids to other windows. An app that asked to be remembered and is
  not gets `persist_mode` 0 and no `restore_data`.
- niri keeps a cast until it is told to stop. So `Stop` is sent when the
  session or the request is closed, when the start fails, when the frontend
  leaves the bus and when the portal is told to quit. When niri ends the
  cast, or leaves the bus, the session says `Closed`. Either way its object
  is gone; the request's goes when `Start` returns.
- The picker offers the windows that have a position. niri gives one only to
  floating windows.

### Screenshot

It also serves `org.freedesktop.impl.portal.Screenshot` version 3.
`AvailableTargets` is screen, window, area and active window (15), or screen
and area (5) on niri.

- `Screenshot` sends `Capture` with a `token`, so the request's `Close` takes
  the picker down, and `portal` with the app's id (`app` when it sent none).
- That shot joins the shelf with `portal:<app>` as its source and stops
  there: it answers no ask, and leaves the clipboard, `current.png`,
  `last.png` and the region `retake` repeats alone.
- The `uri` is a copy of its own, `~/.cache/lineside/portal/<n>/<name>.png`,
  redacted like anything else that leaves. Apps delete what they are given.
  Copies older than a day go when the next one is made. A withheld shot
  fails the request.
- `PickColor` is a colour pick.

xdg-desktop-portal calls either portal only when the desktop's portals.conf
names Lineside for it. `lineside doctor` says which one is missing.

## Clipboard, notifications and Quick Annotate

- **Clipboard.** `lineside daemon` runs a persistent Wayland clipboard owner
  thread preferring `ext-data-control-v1` (with `zwlr-data-control-v1` v2
  fallback). Transfers are served on short-lived non-blocking threads with a
  5 s timeout so a dead reader cannot hang the event loop. `text/plain`
  items also offer `text/plain;charset=utf-8` and `UTF8_STRING`.
  `CopyImage` caps files at 64 MiB and `CopyText` caps text at 16 MiB.
  `wl-copy` is used only as a fallback when native data control or the
  daemon is unavailable. A shot is copied once it has been scanned; if
  something else was copied in the meantime, that stays. Wayland forgets a
  selection when its owner exits, so a daemon that quits leaves its own in
  `$XDG_RUNTIME_DIR/lineside/clipboard/left` (mode 0600), and one that starts
  within a minute puts it back, unless something else is on the clipboard.
- **Notifications.** `lineside colour --notify`, `lineside ruler --notify` and `lineside text --notify`
  call `org.freedesktop.Notifications.Notify` directly over session D-Bus
  with Lineside's name and icon and the server's own timeout, failing silently
  when no notification server answers. A withheld shot sends one without
  being asked.
- **Quick Annotate.** When `[edit] backend = "builtin"`, or `"auto"` with
  `[edit] command` unset, `e` (or Edit) opens a built-in GTK4 editor with
  Arrow (`a`), Box (`b`), Circle (`c`), Draw (`d`), solid Redact (`r`),
  Crop (`x`), Undo (`Ctrl+Z`), Save & Copy (`Enter` / `Ctrl+S`), Cancel
  (`Esc`), and optional External handoff (`Shift+E`). Saving applies crop
  first (shifting marks), paints marks, writes the PNG atomically over the
  shot, calls `Outgoing` to refresh redaction and shelf dimensions, and
  copies the outgoing image through the daemon. When the daemon quits, the
  board closes everything else and stays until the last edit is saved or
  closed; `KillMode=process` in the unit keeps systemd from ending it.

## Protocol

Newline-delimited JSON over the socket, one request per connection, one
reply line, except `Subscribe`, which keeps the connection and gets events.

Requests: `Ping`, `Snapshot`, `Subscribe {kind: bar|board}`, `Toggle`,
`Show`, `Hide`, `Capture {mode, now, delay_ms, answer, session, token, portal}`,
`Retake {session}`, `Keep {id, on}`, `Tidy {dry_run}`,
`Text {mode, now, session}`,
`Pick {mode, modes, prompt, session}`, `Picked {id, selection}`, `Pin {id, session}`,
`Ask {what, cwd, timeout_ms}`, `Answer {ask, shot}`, `Decline {ask}`,
`Share {windows, allow_token, session, modes, app, restore, token}`, `EndShare {token}`, `Add {path, app, what, from}`, `Outgoing {id, edited, crop, base_size, base_mtime}`, `CopyImage {path}`, `CopyText {text}`, `Presence {open}`, `Quit`.

A selection has its mode, rectangle, monitor, window and `marks` (in layout
coordinates). A reply has `ok` and, as needed, `error`, `snapshot`, `version`, `shot`,
`selection`, `colour`, `measure`, `text`, `line`, `source`, `path`, `redacted`, `withheld`, `tidied`, `cancelled`, `stale`.

Events to the board: `Snapshot`, `Show {anchor}`, `Toggle {anchor}`,
`Hide`, `Pick {spec}`, `EndPick {id}`, `Pin {path, monitor}`, `Quit`. The bar gets its line only.

## Config

`~/.config/lineside/config.toml`, unknown keys refused with the line that
has them. `packaging/examples/config.toml` is every key with its default:
`[shots] dir, clipboard, hide, read_text, redact, capture`, `[shim] enabled, dir`, `[marks] color`,
`[lamp] fresh_minutes`,
`[share] ask, monitor, remember_secs, restore`, `[edit] command, backend`, `[bar] namespace, show_count`,
`[drawer] width, max_height, gap`, `[theme] font`, `[[tidy]] app, older_than_days, action, to`.
