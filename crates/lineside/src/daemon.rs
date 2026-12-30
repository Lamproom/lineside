//! The daemon: the socket the bar, the drawer, the CLI and agents use, the
//! shelf index, and the one pick at a time.
//!
//! - A shot: read the desk from the compositor, freeze it, hand the
//!   frame to the board's picker, crop what comes back, draw the marks on
//!   it, write the PNG, put
//!   it on the shelf, move the `current.png` links, answer the agent that
//!   asked.
//! - A pick (Logbook, a share portal): the same picker on the live
//!   screen, and the selection back.
//! - An ask: an agent waits on its socket until a shot answers it, you
//!   decline it, or its time runs out. The lamp is amber meanwhile.
//! - The clock thread wakes when the lamp's frost ends and at midnight,
//!   when today's count starts again. Nothing polls.

use crate::capture;
use anyhow::{Result, anyhow};
use lineside_core::config::Config;
use lineside_core::config::TidyAction;
use lineside_core::frame;
use lineside_core::geom::Desk;
use lineside_core::mark::Mark;
use lineside_core::model::{Ask, LastRegion, Level, RECENT, Shot, Snapshot};
use lineside_core::pick::{Mode, Selection};
use lineside_core::protocol::{Event, PickSpec, Reply, Request, Session, ShareAsk, SubKind};
use lineside_core::redact::{self, RedactBox};
use lineside_core::ruler::Measure;
use lineside_core::share::{self, Answer, Memory, Source};
use lineside_core::store::{Query, Store};
use lineside_core::tidy::Tidied;
use lineside_core::transport::{Listener, Stream};
use lineside_core::{meta, now_ms, paths, time};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How an ask ends, apart from running out of time.
enum AskEnd {
    Shot(Box<Shot>),
    Declined,
    /// The agent that asked is gone.
    HungUp,
}

struct Waiting {
    ask: Ask,
    tx: mpsc::Sender<AskEnd>,
}

pub struct State {
    cfg: Config,
    store: Store,
    bars: Vec<Sub>,
    boards: Vec<Sub>,
    /// Events for a board that is still starting: a show, a pick.
    pending: Vec<Event>,
    board_started: Option<Instant>,
    /// The session the last click came from, to start the board in.
    session: Option<Session>,
    last_bar: String,
    next_sub: u64,
    next_id: u64,
    asks: Vec<Waiting>,
    /// The pick on screen and where its answer goes.
    pick: Option<(u64, mpsc::Sender<Option<Selection>>)>,
    /// A shot or pick is under way, from the first step to the last.
    busy: bool,
    fresh_until: u64,
    drawer_open: bool,
    share: Memory,
    /// The token of the share whose pick is on screen, so its portal can
    /// close it.
    share_token: Option<String>,
    /// Shares their portal gave up before their pick was on screen.
    ended_shares: VecDeque<String>,
    /// The last region shot, for a retake.
    last_region: Option<LastRegion>,
    last_sync: Option<Instant>,
    syncing: bool,
    /// The keys that take a region, for the tooltip and the drawer.
    region_keys: Option<String>,
}

/// How a capture chooses what it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// The picker.
    Pick,
    /// The active window or the focused monitor, no picker.
    Now,
    /// The last region again, paired with its shot.
    Retake,
}

pub struct Daemon {
    state: Mutex<State>,
    /// Per-shot serialization across OCR scan, render and DB write.
    scan_locks: Mutex<HashMap<u64, Arc<Mutex<()>>>>,
    /// Serializes shim (`current.png`/`last.png`) writes.
    /// Lock order: `shot_lock(id) -> publish_lock -> state`.
    publish_lock: Mutex<()>,
    /// Serializes clipboard copies so an older shot cannot overwrite a newer one.
    /// Lock order: `clipboard_lock -> state` (never held with `publish_lock`).
    clipboard_lock: Mutex<()>,
    /// Wakes the clock thread when the lamp's next change moves.
    clock: crate::clock::Clock,
    /// Wakes the text reader: a new shot, or shots that joined the shelf.
    reader: Condvar,
    /// Starts `lineside-board`; off in tests (`LINESIDE_NO_BOARD=1`).
    board: bool,
    /// Persistent native Wayland clipboard owner thread.
    #[cfg(target_os = "linux")]
    clipboard: crate::clipboard::Clipboard,
}

pub type Shared = Arc<Daemon>;

impl Daemon {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn shot_lock(&self, id: u64) -> Arc<Mutex<()>> {
        let mut map = self.scan_locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(id)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}

fn send_line(s: &mut Stream, line: &str) -> bool {
    s.write_all(line.as_bytes())
        .and_then(|_| s.write_all(b"\n"))
        .and_then(|_| s.flush())
        .is_ok()
}

/// Lines a subscriber may fall behind by before it counts as stuck.
const SUB_QUEUE: usize = 64;

/// A bar or board subscription, written by its own thread, so a reader
/// that stops reading never holds up the lock.
struct Sub {
    id: u64,
    tx: mpsc::SyncSender<String>,
}

impl Sub {
    fn new(id: u64, mut s: Stream) -> Sub {
        let (tx, rx) = mpsc::sync_channel::<String>(SUB_QUEUE);
        std::thread::spawn(move || {
            for line in rx {
                if !send_line(&mut s, &line) {
                    break;
                }
            }
            let _ = s.shutdown(std::net::Shutdown::Both);
        });
        Sub { id, tx }
    }

    fn send(&self, line: &str) -> bool {
        self.tx.try_send(line.to_string()).is_ok()
    }
}

fn broadcast(subs: &mut Vec<Sub>, line: &str) -> usize {
    subs.retain(|s| s.send(line));
    subs.len()
}

fn event_line(e: &Event) -> String {
    serde_json::to_string(e).unwrap_or_default()
}

/// How far back the drawer's shelf reaches.
const WEEK: u64 = 7 * 86_400_000;
/// The longest a pick may stay on screen.
const PICK_LIMIT: Duration = Duration::from_secs(600);
/// How long a board has to start before a pick gives up on it.
const BOARD_START: Duration = Duration::from_secs(6);
/// Minimum interval between folder sync walks triggered by opening the drawer.
const SYNC_DEBOUNCE: Duration = Duration::from_secs(30);
/// How many given-up shares are remembered until their ask arrives.
const ENDED_SHARES: usize = 16;
/// Maximum file size accepted by `Request::CopyImage` (64 MiB).
const MAX_COPY_IMAGE: u64 = 64 * 1024 * 1024;
/// Maximum payload size accepted by `Request::CopyText` (16 MiB).
const MAX_COPY_TEXT: usize = 16 * 1024 * 1024;

/// Copies a PNG file to the clipboard through the daemon's native Wayland
/// owner, falling back to `wl-copy` when native data control is unavailable.
/// Validation failures are prefixed with `"invalid: "` and clipboard backend
/// failures with `"clipboard: "`.
fn copy_image(d: &Shared, path: &Path) -> Result<()> {
    // Open with O_NONBLOCK so a FIFO fails fast on is_file() instead of
    // blocking the request thread; do not pass O_NOFOLLOW because current.png
    // is a symlink.
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let f = opts
        .open(path)
        .map_err(|e| anyhow!("invalid: cannot open {}: {e}", path.display()))?;
    let meta = f
        .metadata()
        .map_err(|e| anyhow!("invalid: cannot stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(anyhow!("invalid: not a regular file: {}", path.display()));
    }
    if meta.len() > MAX_COPY_IMAGE {
        return Err(anyhow!(
            "invalid: image exceeds {} MiB limit: {}",
            MAX_COPY_IMAGE / (1024 * 1024),
            path.display()
        ));
    }
    let mut data = Vec::with_capacity(meta.len().min(MAX_COPY_IMAGE) as usize);
    f.take(MAX_COPY_IMAGE + 1)
        .read_to_end(&mut data)
        .map_err(|e| anyhow!("invalid: cannot read {}: {e}", path.display()))?;
    if data.len() as u64 > MAX_COPY_IMAGE {
        return Err(anyhow!(
            "invalid: image exceeds {} MiB limit: {}",
            MAX_COPY_IMAGE / (1024 * 1024),
            path.display()
        ));
    }
    #[cfg(target_os = "linux")]
    if d.clipboard
        .set(crate::clipboard::CopyItem {
            mime: "image/png".into(),
            data,
        })
        .is_ok()
    {
        return Ok(());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (d, data);
    capture::wl_copy_image(path).map_err(|e| anyhow!("clipboard: {e:#}"))
}

/// Copies UTF-8 text to the clipboard through the daemon's native Wayland
/// owner, falling back to `wl-copy` when native data control is unavailable.
/// Validation failures are prefixed with `"invalid: "` and clipboard backend
/// failures with `"clipboard: "`.
fn copy_text(d: &Shared, text: &str) -> Result<()> {
    if text.len() > MAX_COPY_TEXT {
        return Err(anyhow!(
            "invalid: text exceeds {} MiB limit",
            MAX_COPY_TEXT / (1024 * 1024)
        ));
    }
    #[cfg(target_os = "linux")]
    if d.clipboard
        .set(crate::clipboard::CopyItem {
            mime: "text/plain".into(),
            data: text.as_bytes().to_vec(),
        })
        .is_ok()
    {
        return Ok(());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = d;
    capture::wl_copy_text(text).map_err(|e| anyhow!("clipboard: {e:#}"))
}

struct TempFile(std::path::PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn snapshot(st: &State) -> Snapshot {
    let now = now_ms();
    let today = st.store.count_since(time::start_of_day(now)).unwrap_or(0);
    let kept = st.store.count().unwrap_or(0);
    let shots = st
        .store
        .query(&Query {
            since: Some(now.saturating_sub(WEEK)),
            limit: RECENT,
            ..Default::default()
        })
        .unwrap_or_default();
    let level = if !st.asks.is_empty() {
        Level::Amber
    } else if now < st.fresh_until {
        Level::Frost
    } else {
        Level::Quiet
    };
    Snapshot {
        level,
        today,
        kept,
        shots,
        asks: st.asks.iter().map(|w| w.ask.clone()).collect(),
        picking: st.pick.is_some(),
        now,
        region_keys: st.region_keys.clone(),
    }
}

/// Sends the bar its line (when it changed) and the board a snapshot, and
/// lets the clock see the lamp's next change.
fn refresh(d: &Shared, st: &mut State) {
    let snap = snapshot(st);
    let line =
        serde_json::to_string(&lineside_core::bar::line(&snap, &st.cfg.bar)).unwrap_or_default();
    if line != st.last_bar {
        broadcast(&mut st.bars, &line);
        st.last_bar = line;
    }
    broadcast(
        &mut st.boards,
        &event_line(&Event::Snapshot {
            snapshot: Box::new(snap),
        }),
    );
    d.clock.changed();
}

/// Starts `lineside-board`, preferring the one installed next to
/// `lineside`, at most every 5 seconds.
fn start_board(d: &Shared, st: &mut State) {
    if !d.board
        || st
            .board_started
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    {
        return;
    }
    st.board_started = Some(Instant::now());
    let bin = paths::sibling("lineside-board");
    let mut cmd = std::process::Command::new(&bin);
    cmd.stdin(std::process::Stdio::null());
    for (var, value) in st.session.as_ref().map(Session::vars).into_iter().flatten() {
        match value {
            Some(v) => cmd.env(var, v),
            None => cmd.env_remove(var),
        };
    }
    // A development daemon's drawer leaves the installed ones alone.
    if let Some(dir) = std::env::var_os("LINESIDE_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        cmd.env(
            "BAR_ANCHOR_RUNTIME_DIR",
            std::path::PathBuf::from(dir).join("bar-anchor"),
        );
    }
    if let Ok(f) = paths::open_log(&paths::board_log())
        && let Ok(f2) = f.try_clone()
    {
        cmd.stdout(f).stderr(f2);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("lineside: cannot start {}: {e}", bin.to_string_lossy()),
    }
}

/// Delivers an event to the board, starting it when none is connected.
fn to_board(d: &Shared, st: &mut State, ev: Event) {
    if broadcast(&mut st.boards, &event_line(&ev)) > 0 {
        return;
    }
    let ev = match ev {
        Event::Toggle { anchor } => Event::Show { anchor },
        Event::Hide | Event::EndPick { .. } => return,
        other => other,
    };
    st.pending.push(ev);
    // A click is worth starting it now, however recent the last try.
    st.board_started = None;
    start_board(d, st);
}

fn subscribe(d: &Shared, kind: SubKind, w: Stream) -> Option<u64> {
    let mut st = d.lock();
    st.next_sub += 1;
    let id = st.next_sub;
    let sub = Sub::new(id, w);
    match kind {
        SubKind::Board => {
            let mut ok = sub.send(&event_line(&Event::Snapshot {
                snapshot: Box::new(snapshot(&st)),
            }));
            for p in std::mem::take(&mut st.pending) {
                ok &= sub.send(&event_line(&p));
            }
            ok.then(|| st.boards.push(sub))?;
        }
        SubKind::Bar => {
            let line =
                serde_json::to_string(&lineside_core::bar::line(&snapshot(&st), &st.cfg.bar))
                    .unwrap_or_default();
            sub.send(&line).then(|| st.bars.push(sub))?;
        }
    }
    Some(id)
}

/// A subscriber's connection ended. A board that goes takes its pick with
/// it: the pick is cancelled rather than left waiting.
fn unsubscribe(d: &Shared, id: u64) {
    let mut st = d.lock();
    st.bars.retain(|s| s.id != id);
    let had = st.boards.len();
    st.boards.retain(|s| s.id != id);
    if st.boards.len() < had && st.boards.is_empty() {
        st.drawer_open = false;
        if let Some((_, tx)) = st.pick.take() {
            let _ = tx.send(None);
        }
    }
}

/// Puts `busy` back when a shot or pick ends, however it ends.
struct Busy<'a>(&'a Shared);

impl Busy<'_> {
    fn claim(d: &Shared) -> Result<Busy<'_>> {
        let mut st = d.lock();
        if st.busy {
            return Err(anyhow!("a shot or pick is already on screen"));
        }
        st.busy = true;
        Ok(Busy(d))
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.busy = false;
        refresh(self.0, &mut st);
    }
}

/// Shows the picker and waits for its answer: `None` when it was
/// cancelled.
fn pick(d: &Shared, mut spec: PickSpec, token: Option<&str>) -> Result<Option<Selection>> {
    let (tx, rx) = mpsc::channel();
    let id = {
        let mut st = d.lock();
        if let Some(i) = st
            .ended_shares
            .iter()
            .position(|t| Some(t.as_str()) == token)
        {
            st.ended_shares.remove(i);
            return Ok(None);
        }
        st.share_token = token.map(String::from);
        st.next_id += 1;
        let id = st.next_id;
        spec.id = id;
        st.pick = Some((id, tx));
        to_board(
            d,
            &mut st,
            Event::Pick {
                pick: Box::new(spec),
            },
        );
        refresh(d, &mut st);
        id
    };
    let end = |d: &Shared| {
        let mut st = d.lock();
        if st.pick.as_ref().is_some_and(|(p, _)| *p == id) {
            st.pick = None;
        }
        st.share_token = None;
        st.pending.retain(|e| !matches!(e, Event::Pick { .. }));
        broadcast(&mut st.boards, &event_line(&Event::EndPick { id }));
        refresh(d, &mut st);
    };
    // The board may still be starting; give up if it never comes.
    let started = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(sel) => {
                end(d);
                return Ok(sel);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                end(d);
                return Ok(None);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !d.lock().boards.is_empty() {
            break;
        }
        if started.elapsed() > BOARD_START {
            end(d);
            return Err(anyhow!(
                "the picker did not start; see {}",
                paths::board_log().display()
            ));
        }
    }
    let r = rx.recv_timeout(PICK_LIMIT);
    end(d);
    match r {
        Ok(sel) => Ok(sel),
        Err(mpsc::RecvTimeoutError::Disconnected) => Ok(None),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(anyhow!("the picker was left open too long")),
    }
}

/// The picker's top line while an agent waits: who asked and for what.
fn ask_prompt(st: &State) -> Option<String> {
    let w = st.asks.first()?;
    Some(format!(
        "An agent in {} asked for: {}",
        w.ask.place(),
        w.ask.what
    ))
}

/// Result of resolving an outgoing shot path, failing closed when secrets are
/// known (or previously known on an edited shot) and cannot be rendered, or
/// when an installed tesseract fails on a shot.
enum Outgoing {
    Clean(std::path::PathBuf),
    Redacted {
        path: std::path::PathBuf,
        count: u32,
    },
    Refused(anyhow::Error),
}

/// Ensures the content-addressed redacted copy for `(id, mtime_ms, boxes)`
/// exists on disk, pruning superseded copies for `id`. Returns `(path, painted)`
/// where `painted` is `false` on a cache hit and `true` when freshly written.
fn render_redacted(
    id: u64,
    shot_path: &std::path::Path,
    img: Option<&frame::Image>,
    mtime_ms: u64,
    boxes: &[RedactBox],
) -> Result<(std::path::PathBuf, bool)> {
    paths::private_dir(&paths::redacted_dir())?;
    let tag = redact::boxes_tag(mtime_ms, boxes);
    let out = paths::redacted_tagged_path(id, &tag);
    if out.exists() {
        return Ok((out, false));
    }
    let mut copy = match img {
        Some(i) => i.clone(),
        None => {
            let loaded = frame::load_png(shot_path)?;
            if mtime_ms > 0 && paths::file_mtime_ms(shot_path) != mtime_ms {
                return Err(anyhow!(
                    "shot #{id} changed on disk while preparing redacted copy; retry"
                ));
            }
            loaded
        }
    };
    redact::paint(&mut copy, boxes);
    frame::save_png(&copy, &out)?;
    paths::remove_redacted(id, Some(&out));
    Ok((out, true))
}

/// Keeps `current.png` and `last.png` in sync when a linked shot is edited or
/// re-scanned (clearing a stale link if redaction fails closed).
fn relink_shim_if_linked(d: &Shared, shot_id: u64, out: &Outgoing) {
    let _pub_guard = d.publish_lock.lock().unwrap_or_else(|e| e.into_inner());
    let target_name = {
        let st = d.lock();
        if !st.cfg.shim.enabled {
            return;
        }
        let dir = st.cfg.shim.path();
        let latest = st.store.previous_capture(0).ok().flatten();
        let prev = latest
            .as_ref()
            .and_then(|l| st.store.previous_capture(l.id).ok().flatten());
        if latest.as_ref().is_some_and(|l| l.id == shot_id) {
            Some((dir, "current.png"))
        } else if prev.as_ref().is_some_and(|p| p.id == shot_id) {
            Some((dir, "last.png"))
        } else {
            None
        }
    };
    let Some((dir, name)) = target_name else {
        return;
    };
    match out {
        Outgoing::Clean(p) | Outgoing::Redacted { path: p, .. } => {
            if let Err(e) = capture::link_one(&dir, name, p) {
                eprintln!("lineside: shim {name}: {e:#}");
            }
        }
        Outgoing::Refused(_) => {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
}

/// Signal Box is there and did not say whether the words are its secrets.
/// Nothing is recorded, so the next try asks it again.
fn unchecked(d: &Shared, id: u64, e: anyhow::Error) -> Outgoing {
    let refused = Outgoing::Refused(e);
    relink_shim_if_linked(d, id, &refused);
    refused
}

/// Computes and caches the outgoing path for `shot`: the redacted copy when
/// token shapes or broker digests match, otherwise the original shot path.
/// Serialized per shot and fail-closed when secrets cannot be painted or an
/// installed tesseract fails.
#[allow(clippy::too_many_arguments)]
fn prepare_outgoing(
    d: &Shared,
    shot: &Shot,
    loaded: Option<&frame::Image>,
    edited: bool,
    crop: Option<lineside_core::geom::Rect>,
    base_size: Option<(u32, u32)>,
    base_mtime: Option<u64>,
) -> Result<Outgoing> {
    let redact_on = d.lock().cfg.shots.redact;
    let shot_mutex = d.shot_lock(shot.id);
    let _guard = shot_mutex.lock().unwrap_or_else(|e| e.into_inner());
    let fresh_shot = d.lock().store.get(shot.id).ok().flatten();
    let shot = fresh_shot.as_ref().unwrap_or(shot);
    let old_size = (shot.width, shot.height);
    let orig = shot.path_buf();
    let cur_mtime = paths::file_mtime_ms(&orig);
    let scan = d.lock().store.scan_state(shot.id)?;
    let (cached_words, cached_mtime, existing) = match scan {
        Some(sc) => (sc.words, sc.mtime, sc.boxes),
        None => (None, 0, vec![]),
    };
    let dims = match loaded {
        Some(img) => Some((img.width, img.height)),
        None => frame::png_dimensions(&orig).ok(),
    };
    let mtime_changed = cached_mtime > 0 && cur_mtime != cached_mtime;
    let dims_changed = dims.is_some_and(|(w, h)| w != shot.width || h != shot.height);
    let force_rescan = mtime_changed || (edited && cached_mtime == 0);
    if !redact_on {
        if force_rescan {
            let (w, h) = dims.unwrap_or((shot.width, shot.height));
            let mut st = d.lock();
            if let Err(e) = st.store.mark_edited(shot.id, w, h, true) {
                eprintln!("lineside: mark edited #{}: {e:#}", shot.id);
            } else {
                refresh(d, &mut st);
            }
            drop(st);
            paths::remove_redacted(shot.id, None);
            d.reader.notify_all();
            let out = Outgoing::Clean(orig);
            relink_shim_if_linked(d, shot.id, &out);
            return Ok(out);
        } else if dims_changed {
            let (w, h) = dims.unwrap_or((shot.width, shot.height));
            let mut st = d.lock();
            if let Err(e) = st.store.set_size(shot.id, w, h) {
                eprintln!("lineside: resize #{}: {e:#}", shot.id);
            } else {
                refresh(d, &mut st);
            }
        }
        return Ok(Outgoing::Clean(orig));
    }

    if cached_words.is_none() && cached_mtime == 0 && !existing.is_empty() {
        paths::remove_redacted(shot.id, None);
        let refused = Outgoing::Refused(anyhow!(
            "shot #{} has unresolved persisted redactions without scan metadata; take a fresh shot",
            shot.id
        ));
        relink_shim_if_linked(d, shot.id, &refused);
        return Ok(refused);
    }

    if !force_rescan
        && let Some(words) = cached_words
        && cached_mtime == cur_mtime
        && cur_mtime > 0
    {
        if dims_changed {
            let (w, h) = dims.unwrap_or((shot.width, shot.height));
            let mut st = d.lock();
            if let Err(e) = st.store.set_size(shot.id, w, h) {
                eprintln!("lineside: resize #{}: {e:#}", shot.id);
            } else {
                refresh(d, &mut st);
            }
        }
        let granted = match crate::broker::match_words(&words) {
            Ok(b) => b,
            Err(e) => return Ok(unchecked(d, shot.id, e)),
        };
        let fresh = redact::merge_boxes(&redact::shape_matches(&words), &granted);
        let boxes = redact::merge_boxes(&existing, &fresh);
        let grew = boxes != existing;
        if boxes.is_empty() {
            paths::remove_redacted(shot.id, None);
            return Ok(Outgoing::Clean(orig));
        }
        let (out, painted) = match render_redacted(shot.id, &orig, loaded, cur_mtime, &boxes) {
            Ok((p, painted)) => (
                Outgoing::Redacted {
                    path: p,
                    count: boxes.len() as u32,
                },
                painted,
            ),
            Err(e) => {
                if grew {
                    let mut st = d.lock();
                    let _ = st.store.set_redactions(shot.id, &boxes);
                    refresh(d, &mut st);
                }
                let refused = Outgoing::Refused(e);
                relink_shim_if_linked(d, shot.id, &refused);
                return Ok(refused);
            }
        };
        if grew {
            let mut st = d.lock();
            if let Err(e) = st.store.set_redactions(shot.id, &boxes) {
                eprintln!("lineside: redact: {e:#}");
            }
            refresh(d, &mut st);
            drop(st);
        }
        if grew || painted {
            relink_shim_if_linked(d, shot.id, &out);
        }
        return Ok(out);
    }

    if force_rescan {
        paths::remove_redacted(shot.id, None);
    }
    let owned = match loaded {
        Some(_) => None,
        None => {
            let img = frame::load_png(&orig)?;
            if cur_mtime > 0 && paths::file_mtime_ms(&orig) != cur_mtime {
                let refused = Outgoing::Refused(anyhow!(
                    "shot #{} changed on disk while scanning; retry",
                    shot.id
                ));
                relink_shim_if_linked(d, shot.id, &refused);
                return Ok(refused);
            }
            Some(img)
        }
    };
    let img = loaded.or(owned.as_ref()).expect("image available");
    let unresolved_boxes = !existing.is_empty() && !(cached_mtime == cur_mtime && cur_mtime > 0);
    let carried = if (force_rescan || unresolved_boxes) && !existing.is_empty() {
        if let Some(c) = crop {
            let crop_matches_img =
                !c.is_empty() && (c.w as u32, c.h as u32) == (img.width, img.height);
            let base_matches = base_size == Some(old_size)
                && (cached_mtime == 0 || base_mtime == Some(cached_mtime));
            if crop_matches_img && base_matches {
                redact::shift_boxes(&existing, &c)
            } else {
                let refused = Outgoing::Refused(anyhow!(
                    "edited shot #{} crop does not match the last scanned image while holding persisted secret redactions; undo the crop or take a fresh shot",
                    shot.id
                ));
                relink_shim_if_linked(d, shot.id, &refused);
                return Ok(refused);
            }
        } else if (img.width, img.height) == old_size {
            existing.clone()
        } else {
            let refused = Outgoing::Refused(anyhow!(
                "edited shot #{} changed size from {}x{} to {}x{} while holding persisted secret redactions; undo the resize or take a fresh shot",
                shot.id,
                old_size.0,
                old_size.1,
                img.width,
                img.height
            ));
            relink_shim_if_linked(d, shot.id, &refused);
            return Ok(refused);
        }
    } else {
        vec![]
    };
    let (text, words) = match crate::ocr::read_words(img, false) {
        Ok(res) => res,
        Err(e) => {
            if !existing.is_empty() {
                let res = if !force_rescan && cached_mtime == cur_mtime && cur_mtime > 0 {
                    match render_redacted(shot.id, &orig, Some(img), cur_mtime, &existing) {
                        Ok((p, _)) => Outgoing::Redacted {
                            path: p,
                            count: existing.len() as u32,
                        },
                        Err(re) => Outgoing::Refused(re),
                    }
                } else {
                    Outgoing::Refused(anyhow!(
                        "cannot rescan edited shot #{} that previously had secrets: {e:#}",
                        shot.id
                    ))
                };
                if matches!(res, Outgoing::Refused(_)) {
                    relink_shim_if_linked(d, shot.id, &res);
                }
                return Ok(res);
            }
            if crate::ocr::missing(&e) {
                if force_rescan {
                    let mut st = d.lock();
                    if let Err(me) = st.store.mark_edited(shot.id, img.width, img.height, true) {
                        eprintln!("lineside: mark edited #{}: {me:#}", shot.id);
                    } else {
                        refresh(d, &mut st);
                    }
                    drop(st);
                    let out = Outgoing::Clean(orig);
                    relink_shim_if_linked(d, shot.id, &out);
                    return Ok(out);
                }
                if img.width != shot.width || img.height != shot.height {
                    let mut st = d.lock();
                    if let Err(se) = st.store.set_size(shot.id, img.width, img.height) {
                        eprintln!("lineside: resize #{}: {se:#}", shot.id);
                    } else {
                        refresh(d, &mut st);
                    }
                }
                return Ok(Outgoing::Clean(orig));
            }
            eprintln!("lineside: redact {}: {e:#}", paths::tilde(&orig));
            let refused = Outgoing::Refused(anyhow!(
                "OCR failed while scanning #{} for secrets: {e:#}",
                shot.id
            ));
            relink_shim_if_linked(d, shot.id, &refused);
            return Ok(refused);
        }
    };
    if loaded.is_none() && cur_mtime > 0 && paths::file_mtime_ms(&orig) != cur_mtime {
        let refused = Outgoing::Refused(anyhow!(
            "shot #{} changed on disk while scanning; retry",
            shot.id
        ));
        relink_shim_if_linked(d, shot.id, &refused);
        return Ok(refused);
    }
    let granted = match crate::broker::match_words(&words) {
        Ok(b) => b,
        Err(e) => return Ok(unchecked(d, shot.id, e)),
    };
    let fresh = redact::merge_boxes(&redact::shape_matches(&words), &granted);
    let boxes = if !force_rescan && cached_mtime == cur_mtime && cur_mtime > 0 {
        redact::merge_boxes(&existing, &fresh)
    } else {
        redact::merge_boxes(&carried, &fresh)
    };
    let meta_changed = force_rescan
        || img.width != shot.width
        || img.height != shot.height
        || boxes.len() as u32 != shot.redacted;
    if boxes.is_empty() {
        let mut st = d.lock();
        if let Err(e) = st.store.set_scan_full(
            shot.id,
            img.width,
            img.height,
            force_rescan,
            &text,
            &words,
            cur_mtime,
            &boxes,
        ) {
            eprintln!("lineside: redact: {e:#}");
        }
        if meta_changed {
            refresh(d, &mut st);
        }
        drop(st);
        paths::remove_redacted(shot.id, None);
        let out = Outgoing::Clean(orig);
        if cached_mtime != cur_mtime || shot.redacted > 0 {
            relink_shim_if_linked(d, shot.id, &out);
        }
        return Ok(out);
    }
    let out = match render_redacted(shot.id, &orig, Some(img), cur_mtime, &boxes) {
        Ok((p, _)) => Outgoing::Redacted {
            path: p,
            count: boxes.len() as u32,
        },
        Err(e) => {
            let mut st = d.lock();
            let _ = st.store.set_scan_full(
                shot.id,
                img.width,
                img.height,
                force_rescan,
                &text,
                &words,
                cur_mtime,
                &boxes,
            );
            refresh(d, &mut st);
            drop(st);
            let refused = Outgoing::Refused(e);
            relink_shim_if_linked(d, shot.id, &refused);
            return Ok(refused);
        }
    };
    {
        let mut st = d.lock();
        if let Err(e) = st.store.set_scan_full(
            shot.id,
            img.width,
            img.height,
            force_rescan,
            &text,
            &words,
            cur_mtime,
            &boxes,
        ) {
            eprintln!("lineside: redact: {e:#}");
        }
        if meta_changed {
            refresh(d, &mut st);
        }
    }
    relink_shim_if_linked(d, shot.id, &out);
    Ok(out)
}

/// Gives a shot to an ask (`which`, else the oldest), handing the agent
/// `outgoing_path` while the shelf keeps the original. Returns where it asked
/// from.
fn answer_ask(
    st: &mut State,
    which: Option<u64>,
    shot: &Shot,
    outgoing_path: &std::path::Path,
) -> Option<String> {
    let i = match which {
        Some(id) => st.asks.iter().position(|w| w.ask.id == id)?,
        None if st.asks.is_empty() => return None,
        None => 0,
    };
    let w = st.asks.remove(i);
    let place = w.ask.place();
    let _ = st.store.set_asked(shot.id, &place);
    let mut sent = shot.clone();
    sent.path = outgoing_path.display().to_string();
    sent.asked = Some(place.clone());
    let _ = w.tx.send(AskEnd::Shot(Box::new(sent)));
    Some(place)
}

#[allow(clippy::too_many_arguments)]
fn capture(
    d: &Shared,
    mode: Mode,
    how: How,
    delay: Duration,
    answer: Option<u64>,
    session: Option<Session>,
    read: bool,
    token: Option<String>,
    portal: Option<String>,
) -> Result<Reply> {
    let _busy = Busy::claim(d)?;
    let last = d.lock().last_region.clone();
    if how == How::Retake && last.is_none() {
        return Err(anyhow!(
            "no region to take again yet: take one first (lineside region)"
        ));
    }
    // The drawer is not in the picture: close it and let it go.
    let (wait, prompt, pen, hide, capture_backend) = {
        let mut st = d.lock();
        if session.is_some() {
            st.session = session;
        }
        let open = st.drawer_open;
        broadcast(&mut st.boards, &event_line(&Event::Hide));
        let prompt = if read {
            Some("Text: drag over the words to copy them".into())
        } else if let Some(app) = &portal {
            Some(match app.as_str() {
                "app" => "An app wants a screenshot".into(),
                app => format!(
                    "{} wants a screenshot",
                    lineside_core::model::short_app(app)
                ),
            })
        } else if matches!(mode, Mode::Colour | Mode::Ruler) {
            None
        } else {
            ask_prompt(&st)
        };
        (
            if open {
                Duration::from_millis(350)
            } else {
                Duration::ZERO
            },
            prompt,
            st.cfg.marks.color.clone(),
            st.cfg.shots.hide.clone(),
            st.cfg.shots.capture,
        )
    };
    capture::pause(wait + delay);
    // The night light steps aside while a colour is picked, so the screen
    // shows the colours that are read. It comes back when this ends.
    let _true_colours = (mode == Mode::Colour).then(capture::TrueColours::ask);
    // Clean capture: other apps' popups and titles leave the frame while we
    // read the desk.
    let desk = if hide.is_empty() {
        capture::read_desk()?
    } else {
        let desk_thread = std::thread::spawn(capture::read_desk);
        if !capture::hide_for_capture(&hide, capture::HIDE_MS, capture::HIDE_WAIT).is_empty() {
            capture::pause(capture::HIDE_SETTLE);
        }
        desk_thread
            .join()
            .map_err(|_| anyhow!("reading desk panicked"))??
    };
    // A window pick needs to know where a window is.
    let placed = !desk.windows.is_empty() || desk.focused.is_none();
    if mode == Mode::Window && !placed && how != How::Retake {
        return Err(anyhow!(capture::NO_PLACE));
    }
    let frame_file = paths::frame_path();
    paths::private_dir(&paths::runtime_dir())?;
    let frame_guard = TempFile(frame_file.clone());
    capture::grab(&frame_file, &desk.monitors, capture_backend)?;
    let sel = if how == How::Retake {
        let last = last.as_ref().expect("checked above");
        let rect = desk.visible(&last.rect);
        if rect.is_empty() {
            return Err(anyhow!(
                "the last region ({}) is off every monitor now",
                last.rect.geometry()
            ));
        }
        Some(Selection {
            mode: Mode::Region,
            rect,
            monitor: last.monitor.clone(),
            window: None,
            marks: vec![],
        })
    } else if how == How::Now {
        Some(at_once(&desk, mode)?)
    } else {
        let modes = if matches!(mode, Mode::Colour | Mode::Ruler) {
            vec![mode]
        } else if placed {
            vec![Mode::Region, Mode::Window, Mode::Monitor]
        } else {
            vec![Mode::Region, Mode::Monitor]
        };
        pick(
            d,
            PickSpec {
                id: 0,
                mode,
                modes,
                desk: desk.clone(),
                frame: Some(frame_file.display().to_string()),
                prompt,
                pen: (!matches!(mode, Mode::Colour | Mode::Ruler) && !read).then(|| pen.clone()),
            },
            token.as_deref(),
        )?
    };
    let Some(sel) = sel else {
        return Ok(Reply::cancelled("cancelled"));
    };
    if sel.mode == Mode::Colour {
        let c = frame::colour_ppm_file(&frame_file, desk.bounds(), sel.rect.x, sel.rect.y)?
            .ok_or_else(|| anyhow!("that point is outside the screen"))?;
        return Ok(Reply {
            colour: Some(lineside_core::colour::hex(c)),
            ..Reply::ok()
        });
    }
    if sel.mode == Mode::Ruler {
        return Ok(Reply {
            measure: Some(Measure::of(&desk, sel.rect)),
            ..Reply::ok()
        });
    }
    let bounds = desk.bounds();
    let (mut img, scale) = frame::crop_ppm_file(&frame_file, bounds, &sel.rect)?;
    drop(frame_guard);
    drop(_busy);
    if read {
        return Ok(Reply {
            text: Some(crate::ocr::read(img)?),
            ..Reply::ok()
        });
    }
    let marks: Vec<Mark> = sel
        .marks
        .iter()
        .map(|m| m.in_shot(&sel.rect, (bounds.x, bounds.y), scale))
        .collect();
    let ink = lineside_core::colour::parse(&pen).unwrap_or(lineside_core::mark::INK);
    lineside_core::mark::paint(&mut img, &marks, ink, scale);
    let pair = (how == How::Retake).then(|| last.map(|l| l.shot)).flatten();
    let (shot, withheld) = keep(
        d,
        &desk,
        &sel,
        &img,
        marks,
        For {
            answer,
            pair,
            portal,
            #[cfg(target_os = "linux")]
            clipboard_then: d.clipboard.others(),
        },
    )?;
    Ok(Reply {
        shot: Some(Box::new(shot)),
        withheld,
        ..Reply::ok()
    })
}

/// The active window or the focused monitor, without the picker.
fn at_once(desk: &Desk, mode: Mode) -> Result<Selection> {
    match mode {
        Mode::Window => {
            let w = desk.active_window().ok_or_else(|| {
                anyhow!(match desk.focused {
                    Some(_) => capture::NO_PLACE,
                    None => "no window has focus",
                })
            })?;
            let rect = desk.visible(&w.rect);
            Ok(Selection {
                mode,
                rect,
                monitor: desk
                    .main_monitor(&rect)
                    .map(|m| m.name.clone())
                    .unwrap_or_default(),
                window: Some(w.clone()),
                marks: vec![],
            })
        }
        Mode::Monitor => {
            let m = desk
                .focused_monitor()
                .ok_or_else(|| anyhow!("no monitor"))?;
            Ok(Selection {
                mode,
                rect: m.rect,
                monitor: m.name.clone(),
                window: None,
                marks: vec![],
            })
        }
        _ => Err(anyhow!(
            "a {} needs the picker; leave out --active and --focused",
            mode.as_str()
        )),
    }
}

/// What a shot was taken for, apart from the shelf.
struct For {
    answer: Option<u64>,
    /// The shot a retake repeats.
    pair: Option<u64>,
    /// The app that took it through the Screenshot portal. It gets the shot
    /// and nobody else does: no ask, no clipboard, no links, no retake.
    portal: Option<String>,
    /// [`Clipboard::others`](crate::clipboard::Clipboard::others) once the
    /// shot was picked: a copy made since then is newer than the shot.
    #[cfg(target_os = "linux")]
    clipboard_then: u64,
}

/// Writes a shot, puts it on the shelf and tells everyone who cares.
/// Returns why it went no further than the shelf, when it did not.
fn keep(
    d: &Shared,
    desk: &Desk,
    sel: &Selection,
    img: &frame::Image,
    marks: Vec<Mark>,
    to: For,
) -> Result<(Shot, Option<String>)> {
    let mut shot = meta::describe(desk, &sel.rect, sel.mode.as_str());
    shot.pair = to.pair;
    shot.from = to.portal.as_ref().map(|app| format!("portal:{app}"));
    let own = to.portal.is_none();
    if let Some(w) = &sel.window {
        shot.app = w.class.clone();
        shot.title = w.title.clone();
        shot.workspace = w.workspace_name.clone();
    }
    shot.at = now_ms();
    shot.width = img.width;
    shot.height = img.height;
    shot.marks = marks;
    let (dir, shim, clipboard, fresh) = {
        let st = d.lock();
        (
            st.cfg.shots.path(),
            (own && st.cfg.shim.enabled).then(|| st.cfg.shim.path()),
            own && st.cfg.shots.clipboard,
            st.cfg.lamp.fresh_minutes,
        )
    };
    let path = meta::file_name(&dir, &shot);
    frame::save_png(img, &path)?;
    shot.path = path.display().to_string();
    let (prev_shot, target_ask, redact_on) = {
        let mut st = d.lock();
        shot.id = st.store.insert(&shot)?;
        if own && sel.mode == Mode::Region {
            let last = LastRegion {
                rect: sel.rect,
                monitor: sel.monitor.clone(),
                shot: shot.id,
            };
            if let Err(e) = save_last_region(&last) {
                eprintln!("lineside: {e:#}");
            }
            st.last_region = Some(last);
        }
        let prev_shot = st.store.previous_capture(shot.id).ok().flatten();
        let target_ask = to
            .answer
            .or_else(|| st.asks.first().map(|w| w.ask.id))
            .filter(|_| own);
        let redact_on = st.cfg.shots.redact;
        st.fresh_until = if fresh > 0 {
            shot.at + fresh as u64 * 60_000
        } else {
            0
        };
        refresh(d, &mut st);
        (prev_shot, target_ask, redact_on)
    };
    // Before the scan, so the drawer has the picture while it runs.
    let thumb = frame::thumbnail(img, frame::THUMB.0, frame::THUMB.1);
    if let Err(e) = frame::save_cached_png(&thumb, &frame::thumb_path(shot.id)) {
        eprintln!("lineside: thumbnail: {e:#}");
    }
    let mut scanned = false;
    let outgoing = if redact_on && (clipboard || target_ask.is_some() || shim.is_some()) {
        scanned = true;
        match prepare_outgoing(d, &shot, Some(img), false, None, None, None) {
            Ok(out) => {
                if let Outgoing::Redacted { count, .. } = out {
                    shot.redacted = count;
                }
                out
            }
            Err(e) => Outgoing::Refused(e),
        }
    } else {
        Outgoing::Clean(path.clone())
    };
    let had_prev = prev_shot.is_some();
    let prev_outgoing = if shim.is_some() && !redact_on {
        // Nothing to check it for, and the background reader may be at it.
        prev_shot.map(|p| p.path_buf()).filter(|p| p.exists())
    } else if shim.is_some() {
        prev_shot.and_then(
            |p| match prepare_outgoing(d, &p, None, false, None, None, None) {
                Ok(Outgoing::Clean(path)) | Ok(Outgoing::Redacted { path, .. }) => Some(path),
                Ok(Outgoing::Refused(e)) => {
                    eprintln!("lineside: redact previous #{}: {e:#}", p.id);
                    None
                }
                Err(e) => {
                    eprintln!("lineside: redact previous #{}: {e:#}", p.id);
                    None
                }
            },
        )
    } else {
        None
    };
    let mut withheld = None;
    match &outgoing {
        Outgoing::Clean(out_path) | Outgoing::Redacted { path: out_path, .. } => {
            if let Some(ask_id) = target_ask {
                let mut st = d.lock();
                if let Some(place) = answer_ask(&mut st, Some(ask_id), &shot, out_path) {
                    shot.asked = Some(place);
                }
                refresh(d, &mut st);
            }
        }
        Outgoing::Refused(e) => {
            eprintln!(
                "lineside: redact #{}: {e:#}; withholding outgoing copy",
                shot.id
            );
            withheld = Some(format!("{e:#}"));
        }
    }
    if shim.is_some() || clipboard {
        let copy_path = {
            let _pub_guard = d.publish_lock.lock().unwrap_or_else(|e| e.into_inner());
            let (is_latest, is_second) = {
                let st = d.lock();
                let latest = st.store.previous_capture(0).ok().flatten();
                let second = latest
                    .as_ref()
                    .and_then(|l| st.store.previous_capture(l.id).ok().flatten());
                (
                    latest.as_ref().is_some_and(|l| l.id == shot.id),
                    second.as_ref().is_some_and(|s| s.id == shot.id),
                )
            };
            if let Some(dir) = shim {
                if is_latest {
                    match &outgoing {
                        Outgoing::Clean(out_path) | Outgoing::Redacted { path: out_path, .. } => {
                            if let Some(prev) = prev_outgoing.as_deref() {
                                if let Err(e) = capture::link_one(&dir, "last.png", prev) {
                                    eprintln!("lineside: shim last.png: {e:#}");
                                }
                            } else if had_prev {
                                let _ = std::fs::remove_file(dir.join("last.png"));
                            }
                            if let Err(e) = capture::link_one(&dir, "current.png", out_path) {
                                eprintln!("lineside: shim current.png: {e:#}");
                            }
                        }
                        Outgoing::Refused(_) => {
                            if let Some(prev) = prev_outgoing.as_deref() {
                                let _ = capture::link_one(&dir, "last.png", prev);
                            } else if had_prev {
                                let _ = std::fs::remove_file(dir.join("last.png"));
                            }
                            let _ = std::fs::remove_file(dir.join("current.png"));
                        }
                    }
                } else if is_second {
                    match &outgoing {
                        Outgoing::Clean(out_path) | Outgoing::Redacted { path: out_path, .. } => {
                            if let Err(e) = capture::link_one(&dir, "last.png", out_path) {
                                eprintln!("lineside: shim last.png: {e:#}");
                            }
                        }
                        Outgoing::Refused(_) => {
                            let _ = std::fs::remove_file(dir.join("last.png"));
                        }
                    }
                }
            }
            if clipboard
                && is_latest
                && let Outgoing::Clean(out_path) | Outgoing::Redacted { path: out_path, .. } =
                    &outgoing
            {
                Some(out_path.clone())
            } else {
                None
            }
        };
        if let Some(out_path) = copy_path {
            let _clip_guard = d.clipboard_lock.lock().unwrap_or_else(|e| e.into_inner());
            let still_latest = d
                .lock()
                .store
                .previous_capture(0)
                .ok()
                .flatten()
                .is_some_and(|l| l.id == shot.id);
            // Something copied while the shot was read is what you want pasted.
            #[cfg(target_os = "linux")]
            let still_latest = still_latest && d.clipboard.others() == to.clipboard_then;
            if still_latest && let Err(e) = copy_image(d, &out_path) {
                eprintln!("lineside: clipboard: {e:#}");
            }
        }
    }
    // The board redraws with the thumbnail in place.
    let mut st = d.lock();
    refresh(d, &mut st);
    if !scanned {
        d.reader.notify_all();
    }
    Ok((shot, withheld))
}

/// A selection on the live screen, for Logbook and the share portal.
fn live_pick(
    d: &Shared,
    mode: Mode,
    modes: Vec<Mode>,
    prompt: Option<String>,
    session: Option<Session>,
    token: Option<&str>,
) -> Result<(Desk, Option<Selection>)> {
    let _busy = Busy::claim(d)?;
    {
        let mut st = d.lock();
        if session.is_some() {
            st.session = session;
        }
        broadcast(&mut st.boards, &event_line(&Event::Hide));
    }
    let desk = capture::read_desk()?;
    let sel = pick(
        d,
        PickSpec {
            id: 0,
            mode,
            modes,
            desk: desk.clone(),
            frame: None,
            prompt,
            pen: None,
        },
        token,
    )?;
    Ok((desk, sel))
}

/// What a portal's share gets: the last answer again, the configured
/// monitor, what the app shared before, or what is picked.
fn share_answer(d: &Shared, ask: ShareAsk) -> Result<Reply> {
    let (cfg, again) = {
        let mut st = d.lock();
        let cfg = st.cfg.share.clone();
        let again = st
            .share
            .recall(now_ms(), cfg.remember_secs, &ask.app, &ask.modes);
        (cfg, again)
    };
    let reply = |a: Answer| Reply {
        line: Some(share::restorable(&a.line, ask.allow_token && cfg.restore)),
        source: a.source,
        ..Reply::ok()
    };
    if let Some(a) = again {
        return Ok(reply(a));
    }
    let known = if ask.restore.is_some() {
        capture::read_shareable()?
    } else if !cfg.ask {
        Desk {
            monitors: capture::read_monitors()?,
            ..Default::default()
        }
    } else {
        Desk::default()
    };
    let answer = match share::at_once(&cfg, &known, &ask.modes, ask.restore.as_ref()) {
        Some(a) => a,
        None => match share_pick(d, &ask)? {
            Some(a) => a,
            None => return Ok(Reply::cancelled("cancelled")),
        },
    };
    if cfg.remember_secs > 0 {
        d.lock().share.remember(&answer, &ask.app, now_ms());
    }
    Ok(reply(answer))
}

/// The picker for a share; `None` when it was cancelled.
fn share_pick(d: &Shared, ask: &ShareAsk) -> Result<Option<Answer>> {
    let modes = if ask.modes.is_empty() {
        vec![Mode::Monitor, Mode::Window, Mode::Region]
    } else {
        ask.modes.clone()
    };
    let (desk, sel) = live_pick(
        d,
        modes[0],
        modes.clone(),
        Some(share::prompt(&modes, &ask.app)),
        ask.session.clone(),
        ask.token.as_deref(),
    )?;
    let Some(sel) = sel else {
        return Ok(None);
    };
    let source = Source::of(&sel);
    if ask.token.is_some() {
        let source = source.ok_or_else(|| anyhow!("the portal cannot share a region"))?;
        return Ok(Some(Answer::of(source)));
    }
    let line = share::line(&sel, &desk, &share::parse_windows(&ask.windows))
        .ok_or_else(|| anyhow!("the portal does not list that window"))?;
    Ok(Some(Answer { line, source }))
}

/// The portal gave a share up: its pick closes, or never opens.
fn end_share(d: &Shared, token: String) {
    let mut st = d.lock();
    if st.share_token.as_ref() == Some(&token) {
        if let Some((_, tx)) = st.pick.take() {
            let _ = tx.send(None);
        }
        return;
    }
    if st.ended_shares.len() == ENDED_SHARES {
        st.ended_shares.pop_front();
    }
    st.ended_shares.push_back(token);
}

fn ask(d: &Shared, what: String, cwd: String, timeout: Duration, from: &Stream) -> Reply {
    let (tx, rx) = mpsc::channel();
    // An agent that is killed while it waits must not keep the lamp amber,
    // or take the next shot.
    if let Ok(from) = from.try_clone() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            lineside_core::transport::wait_hung_up(&from);
            let _ = tx.send(AskEnd::HungUp);
        });
    }
    let id = {
        let mut st = d.lock();
        st.next_id += 1;
        let id = st.next_id;
        let now = now_ms();
        st.asks.push(Waiting {
            ask: Ask {
                id,
                what,
                cwd,
                at: now,
                until: now + timeout.as_millis() as u64,
            },
            tx,
        });
        refresh(d, &mut st);
        id
    };
    let r = rx.recv_timeout(timeout);
    let mut st = d.lock();
    st.asks.retain(|w| w.ask.id != id);
    refresh(d, &mut st);
    match r {
        Ok(AskEnd::Shot(shot)) => Reply {
            shot: Some(shot),
            ..Reply::ok()
        },
        Ok(AskEnd::Declined) => Reply::cancelled("declined"),
        Ok(AskEnd::HungUp) => Reply::cancelled("the agent is gone"),
        Err(_) => Reply::cancelled("nobody answered in time"),
    }
}

fn retire(d: &Shared) -> ! {
    let mut st = d.lock();
    // Exiting drops nothing, and a colour may be being picked.
    capture::TrueColours::done();
    broadcast(&mut st.boards, &event_line(&Event::Quit));
    #[cfg(target_os = "linux")]
    d.clipboard.leave(&paths::clipboard_dir());
    std::thread::sleep(Duration::from_millis(200));
    std::process::exit(0);
}

fn reply_of(r: Result<Reply>) -> Reply {
    r.unwrap_or_else(|e| Reply::err(format!("{e:#}")))
}

/// Sequence number for unique temp files created by `add`.
static ADD_SEQ: AtomicU64 = AtomicU64::new(0);

/// Copies an existing PNG into `<shots>/YYYY/MM/` and indexes it with the
/// given app, title and source, without touching pending asks, the clipboard,
/// the `current.png` links or `last_region`.
fn add(d: &Shared, path: String, app: String, what: String, from: Option<String>) -> Result<Reply> {
    if let Some(ref f) = from
        && !meta::valid_source(f)
    {
        return Err(anyhow!(
            "invalid source `{f}`: expected KIND:REF such as yard:forge/123"
        ));
    }
    let src = std::path::Path::new(&path);
    if !src.is_file() {
        return Err(anyhow!("not a file: {}", src.display()));
    }
    let bytes = std::fs::read(src)?;
    let img = frame::load_png_bytes(&bytes)?;
    if img.width == 0 || img.height == 0 {
        return Err(anyhow!("PNG has empty dimensions: {}", src.display()));
    }
    let mut shot = Shot {
        at: now_ms(),
        width: img.width,
        height: img.height,
        mode: "added".into(),
        app: app.trim().into(),
        title: what.trim().into(),
        from,
        ..Default::default()
    };
    let (dir, fresh) = {
        let st = d.lock();
        (st.cfg.shots.path(), st.cfg.lamp.fresh_minutes)
    };
    let (folder, stem) = meta::file_stem(&dir, &shot);
    std::fs::create_dir_all(&folder)?;
    let seq = ADD_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = folder.join(format!(".add-{}-{seq}.png.part", std::process::id()));
    let _tmp_guard = TempFile(tmp.clone());
    std::fs::write(&tmp, &bytes)?;
    let mut dest = folder.join(format!("{stem}.png"));
    let mut n = 2u32;
    loop {
        match std::fs::hard_link(&tmp, &dest) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                dest = folder.join(format!("{stem}-{n}.png"));
                n += 1;
            }
            Err(e) => {
                if !dest.exists() {
                    std::fs::rename(&tmp, &dest)?;
                    break;
                }
                return Err(e.into());
            }
        }
    }
    drop(_tmp_guard);
    shot.path = dest.display().to_string();
    {
        let mut st = d.lock();
        shot.id = st.store.insert(&shot)?;
        st.fresh_until = if fresh > 0 {
            shot.at + fresh as u64 * 60_000
        } else {
            0
        };
        refresh(d, &mut st);
    }
    let thumb = frame::thumbnail(&img, frame::THUMB.0, frame::THUMB.1);
    if let Err(e) = frame::save_cached_png(&thumb, &frame::thumb_path(shot.id)) {
        eprintln!("lineside: thumbnail: {e:#}");
    }
    let mut st = d.lock();
    refresh(d, &mut st);
    d.reader.notify_all();
    Ok(Reply {
        shot: Some(Box::new(shot)),
        ..Reply::ok()
    })
}

fn handle(d: Shared, stream: Stream) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut writer = stream;
    let mut lines = BufReader::new(read_half).lines();
    while let Some(Ok(line)) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let _ = send_line(
                    &mut writer,
                    &serde_json::to_string(&Reply::err(format!("bad request: {e}")))
                        .unwrap_or_default(),
                );
                continue;
            }
        };
        let reply = match req {
            Request::Ping => Reply {
                version: Some(lineside_core::version()),
                stale: paths::exe_replaced(),
                ..Reply::ok()
            },
            Request::Quit => {
                let _ = send_line(
                    &mut writer,
                    &serde_json::to_string(&Reply::ok()).unwrap_or_default(),
                );
                retire(&d);
            }
            Request::Snapshot => Reply {
                snapshot: Some(Box::new(snapshot(&d.lock()))),
                ..Reply::ok()
            },
            Request::Subscribe { kind, .. } => {
                let _ = writer.set_write_timeout(Some(Duration::from_secs(2)));
                let Some(id) = subscribe(&d, kind, writer) else {
                    return;
                };
                // A bar sends nothing more; this is how its end is noticed.
                // A board's later requests come on connections of their own.
                while let Some(Ok(_)) = lines.next() {}
                unsubscribe(&d, id);
                return;
            }
            Request::Toggle { anchor, session } => {
                open(&d, Event::Toggle { anchor }, session);
                Reply::ok()
            }
            Request::Show { anchor, session } => {
                open(&d, Event::Show { anchor }, session);
                Reply::ok()
            }
            Request::Hide => {
                let mut st = d.lock();
                st.pending.retain(|e| !matches!(e, Event::Show { .. }));
                broadcast(&mut st.boards, &event_line(&Event::Hide));
                Reply::ok()
            }
            Request::Presence { open } => {
                d.lock().drawer_open = open;
                Reply::ok()
            }
            Request::Retake { session } => reply_of(capture(
                &d,
                Mode::Region,
                How::Retake,
                Duration::ZERO,
                None,
                session,
                false,
                None,
                None,
            )),
            Request::Pin { id, session } => reply_of(pin(&d, id, session)),
            Request::Keep { id, on } => {
                let mut st = d.lock();
                match st.store.set_keep(id, on) {
                    Ok(true) => {
                        refresh(&d, &mut st);
                        Reply::ok()
                    }
                    Ok(false) => Reply::err(format!("no shot #{id} on the shelf")),
                    Err(e) => Reply::err(format!("{e:#}")),
                }
            }
            Request::Tidy { dry_run } => reply_of(tidy(&d, dry_run).map(|done| Reply {
                tidied: Some(done),
                ..Reply::ok()
            })),
            Request::Capture {
                mode,
                now,
                delay_ms,
                answer,
                session,
                token,
                portal,
            } => reply_of(capture(
                &d,
                mode,
                if now { How::Now } else { How::Pick },
                Duration::from_millis(delay_ms.min(60_000)),
                answer,
                session,
                false,
                token,
                portal,
            )),
            Request::Text { mode, now, session } => reply_of(capture(
                &d,
                mode,
                if now { How::Now } else { How::Pick },
                Duration::ZERO,
                None,
                session,
                true,
                None,
                None,
            )),
            Request::Pick {
                mode,
                modes,
                prompt,
                session,
            } => reply_of(live_pick(&d, mode, modes, prompt, session, None).map(
                |(_, sel)| match sel {
                    Some(sel) => Reply {
                        selection: Some(sel),
                        ..Reply::ok()
                    },
                    None => Reply::cancelled("cancelled"),
                },
            )),
            Request::Picked { id, selection } => {
                let mut st = d.lock();
                match st.pick.take() {
                    Some((p, tx)) if p == id => {
                        let _ = tx.send(selection);
                        Reply::ok()
                    }
                    other => {
                        st.pick = other;
                        Reply::err("that pick is over")
                    }
                }
            }
            Request::Ask {
                what,
                cwd,
                timeout_ms,
            } => ask(
                &d,
                what,
                cwd,
                Duration::from_millis(timeout_ms.clamp(1_000, 24 * 3_600_000)),
                &writer,
            ),
            Request::Answer { ask, shot } => {
                let found = d.lock().store.get(shot);
                match found {
                    Ok(Some(mut s)) => {
                        match prepare_outgoing(&d, &s, None, false, None, None, None) {
                            Ok(Outgoing::Clean(outgoing_path)) => {
                                let mut st = d.lock();
                                match answer_ask(&mut st, Some(ask), &s, &outgoing_path) {
                                    Some(_) => {
                                        refresh(&d, &mut st);
                                        Reply::ok()
                                    }
                                    None => Reply::err("that ask is over"),
                                }
                            }
                            Ok(Outgoing::Redacted {
                                path: outgoing_path,
                                count,
                            }) => {
                                s.redacted = count;
                                let mut st = d.lock();
                                match answer_ask(&mut st, Some(ask), &s, &outgoing_path) {
                                    Some(_) => {
                                        refresh(&d, &mut st);
                                        Reply::ok()
                                    }
                                    None => Reply::err("that ask is over"),
                                }
                            }
                            Ok(Outgoing::Refused(e)) => {
                                Reply::err(format!("cannot redact #{}: {e:#}", s.id))
                            }
                            Err(e) => Reply::err(format!("cannot redact #{}: {e:#}", s.id)),
                        }
                    }
                    Ok(None) => Reply::err(format!("no shot {shot}")),
                    Err(e) => Reply::err(format!("{e:#}")),
                }
            }
            Request::Decline { ask } => {
                let mut st = d.lock();
                match st.asks.iter().position(|w| w.ask.id == ask) {
                    Some(i) => {
                        let w = st.asks.remove(i);
                        let _ = w.tx.send(AskEnd::Declined);
                        refresh(&d, &mut st);
                        Reply::ok()
                    }
                    None => Reply::err("that ask is over"),
                }
            }
            Request::Share(ask) => reply_of(share_answer(&d, ask)),
            Request::EndShare { token } => {
                end_share(&d, token);
                Reply::ok()
            }
            Request::Add {
                path,
                app,
                what,
                from,
            } => reply_of(add(&d, path, app, what, from)),
            Request::Outgoing {
                id,
                edited,
                crop,
                base_size,
                base_mtime,
            } => reply_of((|| -> Result<Reply> {
                let shot = d
                    .lock()
                    .store
                    .get(id)?
                    .ok_or_else(|| anyhow!("no shot #{id} on the shelf"))?;
                if !shot.path_buf().exists() {
                    return Err(anyhow!("#{} is gone from {}", shot.id, shot.path));
                }
                match prepare_outgoing(&d, &shot, None, edited, crop, base_size, base_mtime)? {
                    Outgoing::Clean(out) => Ok(Reply {
                        path: Some(out.display().to_string()),
                        redacted: 0,
                        ..Reply::ok()
                    }),
                    Outgoing::Redacted { path: out, count } => Ok(Reply {
                        path: Some(out.display().to_string()),
                        redacted: count,
                        ..Reply::ok()
                    }),
                    Outgoing::Refused(e) => Err(anyhow!("cannot redact #{}: {e:#}", shot.id)),
                }
            })()),
            Request::CopyImage { path } => {
                reply_of(copy_image(&d, Path::new(&path)).map(|()| Reply::ok()))
            }
            Request::CopyText { text } => reply_of(copy_text(&d, &text).map(|()| Reply::ok())),
        };
        if !send_line(
            &mut writer,
            &serde_json::to_string(&reply).unwrap_or_default(),
        ) {
            return;
        }
    }
}

/// A click on the lamp: the drawer opens, the lamp's frost ends, and the
/// shelf catches up with the folder.
/// Sends a shot to the board to pin, on the focused monitor.
fn pin(d: &Shared, id: Option<u64>, session: Option<Session>) -> Result<Reply> {
    let shot = {
        let st = d.lock();
        match id {
            Some(id) => st.store.get(id)?,
            None => st.store.nth_latest(1)?,
        }
    };
    let shot = shot.ok_or_else(|| match id {
        Some(id) => anyhow!("no shot #{id} on the shelf"),
        None => anyhow!("the shelf is empty"),
    })?;
    if !shot.path_buf().exists() {
        return Err(anyhow!("#{} is gone from {}", shot.id, shot.path));
    }
    let monitor = capture::read_monitors().ok().and_then(|monitors| {
        Desk {
            monitors,
            ..Default::default()
        }
        .focused_monitor()
        .map(|m| m.name.clone())
    });
    let mut st = d.lock();
    if session.is_some() {
        st.session = session;
    }
    to_board(
        d,
        &mut st,
        Event::Pin {
            path: shot.path.clone(),
            monitor,
        },
    );
    Ok(Reply {
        shot: Some(Box::new(shot)),
        ..Reply::ok()
    })
}

/// Runs the tidy rules: plans under the lock, moves files without it, then
/// takes the moved shots off the shelf. A dry run only plans.
fn tidy(d: &Shared, dry_run: bool) -> Result<Vec<Tidied>> {
    let plan = {
        let st = d.lock();
        let dir = st.cfg.shots.path();
        let rules = &st.cfg.tidy;
        if let Some(problem) = lineside_core::tidy::problems(rules, &dir).first() {
            eprintln!("lineside: {problem}");
        }
        let now = now_ms();
        match lineside_core::tidy::horizon(rules, now) {
            Some(at) => lineside_core::tidy::plan(rules, &st.store.tidy_candidates(at)?, now, &dir),
            None => vec![],
        }
    };
    if dry_run || plan.is_empty() {
        return Ok(plan);
    }
    let mut done = vec![];
    for t in plan {
        let path = std::path::Path::new(&t.path);
        let moved = if !path.exists() {
            // Gone already: only the index has to learn it.
            Ok(None)
        } else {
            match (t.action, &t.to) {
                (TidyAction::Archive, Some(to)) => {
                    crate::tidy::archive(path, std::path::Path::new(to)).map(Some)
                }
                _ => crate::tidy::trash(path).map(Some),
            }
        };
        match moved {
            Ok(dest) => {
                if let Err(e) = d.lock().store.remove(t.id) {
                    eprintln!("lineside: tidy: {e:#}");
                }
                done.push(Tidied {
                    to: dest.map(|p| p.display().to_string()).or(t.to.clone()),
                    ..t
                });
            }
            Err(e) => eprintln!("lineside: tidy: {}: {e:#}", paths::tilde(path)),
        }
    }
    let mut st = d.lock();
    prune(&st.store);
    refresh(d, &mut st);
    Ok(done)
}

/// Takes the cached pictures of shots that left the shelf with them.
fn prune(store: &Store) {
    match store.paths() {
        Ok(rows) => {
            let known: std::collections::HashSet<u64> =
                rows.into_iter().map(|(id, _)| id).collect();
            let upto = store.last_id().unwrap_or(0);
            paths::prune_caches(&known, upto);
        }
        Err(e) => eprintln!("lineside: caches: {e:#}"),
    }
}

/// Runs the tidy rules ten minutes after the start and then once a day.
fn tidy_daily(d: Shared) {
    const FIRST: Duration = Duration::from_secs(600);
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    std::thread::sleep(FIRST);
    loop {
        if !d.lock().cfg.tidy.is_empty() {
            match tidy(&d, false) {
                Ok(done) if !done.is_empty() => {
                    eprintln!("lineside: tidy took {} shots off the shelf", done.len())
                }
                Ok(_) => {}
                Err(e) => eprintln!("lineside: tidy: {e:#}"),
            }
        }
        std::thread::sleep(DAY);
    }
}

fn open(d: &Shared, ev: Event, session: Option<Session>) {
    let should_sync = {
        let mut st = d.lock();
        if session.is_some() {
            st.session = session;
        }
        st.fresh_until = 0;
        st.region_keys = capture::region_keys();
        let closing = matches!(ev, Event::Toggle { .. }) && st.drawer_open;
        to_board(d, &mut st, ev);
        refresh(d, &mut st);
        let due = st.last_sync.is_none_or(|t| t.elapsed() >= SYNC_DEBOUNCE);
        if !closing && !st.syncing && due {
            st.syncing = true;
            true
        } else {
            false
        }
    };
    if should_sync {
        let d = d.clone();
        std::thread::spawn(move || {
            let (dir, rows) = {
                let st = d.lock();
                (st.cfg.shots.path(), st.store.paths())
            };
            if let Ok(rows) = rows {
                let plan = lineside_core::store::scan_sync(rows, &dir);
                let mut st = d.lock();
                st.syncing = false;
                st.last_sync = Some(Instant::now());
                if let Ok((added, gone)) = st.store.apply_sync(&plan)
                    && added + gone > 0
                {
                    if gone > 0 {
                        prune(&st.store);
                    }
                    refresh(&d, &mut st);
                }
            } else {
                let mut st = d.lock();
                st.syncing = false;
                st.last_sync = Some(Instant::now());
            }
        });
    }
}

/// Sleeps until the lamp's frost ends or the day turns, and redraws.
fn clock(d: Shared) {
    let mut st = d.lock();
    loop {
        let now = now_ms();
        let mut next = time::next_midnight(now);
        if st.fresh_until > now {
            next = next.min(st.fresh_until);
        }
        drop(st);
        let due = d.clock.wait_until(next + 20);
        st = d.lock();
        if due {
            refresh(&d, &mut st);
        }
    }
}

/// `lineside daemon`.
/// Reads the text in shots that have none yet, newest first, one at a time
/// at the lowest priority: a new shot within seconds, the rest of the shelf
/// when the machine has nothing better to do.
fn read_texts(d: Shared) {
    // How long to wait before looking again when there is nothing to read
    // (shots that join from the folder do not wake it), and after
    // tesseract could not be run.
    const IDLE: Duration = Duration::from_secs(600);
    const MISSING: Duration = Duration::from_secs(3600);
    loop {
        let next = {
            let st = d.lock();
            if st.cfg.shots.read_text {
                st.store
                    .unread_text()
                    .unwrap_or_else(|e| {
                        eprintln!("lineside: text: {e:#}");
                        None
                    })
                    .map(|(id, path)| (id, path, st.cfg.shots.redact))
            } else {
                None
            }
        };
        let Some((id, path, redact_on)) = next else {
            let st = d.lock();
            let _ = d.reader.wait_timeout(st, IDLE);
            continue;
        };
        let src = std::path::Path::new(&path);
        let shot_mutex = d.shot_lock(id);
        let _guard = shot_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let cur_mtime = paths::file_mtime_ms(src);
        let (old_shot, scan) = {
            let st = d.lock();
            (
                st.store.get(id).ok().flatten(),
                st.store.scan_state(id).ok().flatten(),
            )
        };
        if scan
            .as_ref()
            .is_some_and(|sc| sc.words.is_some() && sc.mtime == cur_mtime && cur_mtime > 0)
        {
            continue;
        }
        if redact_on
            && scan
                .as_ref()
                .is_some_and(|sc| sc.words.is_none() && sc.mtime == 0 && !sc.boxes.is_empty())
        {
            eprintln!("lineside: keeping unresolved persisted redactions for shot #{id}");
            let r = d.lock().store.set_text(id, "");
            if let Err(e) = r {
                eprintln!("lineside: text: {e:#}");
                drop(_guard);
                std::thread::sleep(IDLE);
            }
            continue;
        }
        let same_mtime = scan
            .as_ref()
            .is_some_and(|sc| sc.mtime == cur_mtime && cur_mtime > 0);
        let existing = scan.as_ref().map(|sc| sc.boxes.clone()).unwrap_or_default();
        let scanned = match frame::load_png(src) {
            Ok(img) => {
                if cur_mtime > 0 && paths::file_mtime_ms(src) != cur_mtime {
                    continue;
                }
                match crate::ocr::read_words(&img, true) {
                    Ok((t, words)) => Some((img, t, words)),
                    Err(e) if crate::ocr::missing(&e) => {
                        eprintln!("lineside: not reading text in shots: {e:#}");
                        drop(_guard);
                        let st = d.lock();
                        let _ = d.reader.wait_timeout(st, MISSING);
                        continue;
                    }
                    Err(e) => {
                        eprintln!("lineside: text of {}: {e:#}", paths::tilde(src));
                        None
                    }
                }
            }
            // Gone or not a PNG we read: nothing to find in it.
            Err(_) => None,
        };
        match scanned {
            Some((img, text, words)) => {
                if cur_mtime > 0 && paths::file_mtime_ms(src) != cur_mtime {
                    continue;
                }
                let fresh = if redact_on {
                    // A Signal Box that does not answer is asked again, with
                    // these words, before the shot goes anywhere.
                    redact::merge_boxes(
                        &redact::shape_matches(&words),
                        &crate::broker::match_words(&words).unwrap_or_default(),
                    )
                } else {
                    vec![]
                };
                let boxes = if same_mtime {
                    redact::merge_boxes(&existing, &fresh)
                } else if redact_on && !existing.is_empty() {
                    if old_shot
                        .as_ref()
                        .is_some_and(|s| s.width == img.width && s.height == img.height)
                    {
                        redact::merge_boxes(&existing, &fresh)
                    } else {
                        eprintln!("lineside: keeping persisted redactions for resized shot #{id}");
                        let r = d.lock().store.set_text(id, "");
                        if let Err(e) = r {
                            eprintln!("lineside: text: {e:#}");
                            drop(_guard);
                            std::thread::sleep(IDLE);
                        }
                        continue;
                    }
                } else {
                    fresh
                };
                if !boxes.is_empty()
                    && let Err(e) = render_redacted(id, src, Some(&img), cur_mtime, &boxes)
                {
                    eprintln!("lineside: redact {}: {e:#}", paths::tilde(src));
                }
                let saved = {
                    let mut st = d.lock();
                    let r = st.store.set_scan_full(
                        id, img.width, img.height, false, &text, &words, cur_mtime, &boxes,
                    );
                    if r.is_ok() && !boxes.is_empty() {
                        refresh(&d, &mut st);
                    }
                    r
                };
                if let Err(e) = saved {
                    eprintln!("lineside: text: {e:#}");
                    drop(_guard);
                    std::thread::sleep(IDLE);
                }
            }
            None => {
                let r = d.lock().store.set_text(id, "");
                if let Err(e) = r {
                    eprintln!("lineside: text: {e:#}");
                    drop(_guard);
                    std::thread::sleep(IDLE);
                }
            }
        }
    }
}

fn load_last_region() -> Option<LastRegion> {
    let text = std::fs::read_to_string(paths::last_region_file()).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_last_region(last: &LastRegion) -> Result<()> {
    let path = paths::last_region_file();
    let tmp = path.with_extension("json.part");
    std::fs::write(&tmp, serde_json::to_string(last)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn run() -> Result<i32> {
    let (cfg, cfg_error) = Config::load();
    if let Some(e) = cfg_error {
        eprintln!("lineside: {e}; using the defaults");
    }
    let Some(lock) = Listener::lock()? else {
        eprintln!(
            "lineside: {}",
            lineside_core::transport::AlreadyRunning(paths::socket_path())
        );
        return Ok(lineside_core::transport::ALREADY_RUNNING);
    };
    let store = Store::open(&paths::db_file())?;
    let dir = cfg.shots.path();
    match store.sync(&dir) {
        Ok((added, gone)) if added + gone > 0 => eprintln!(
            "lineside: {} joined the shelf from {}, {} left it",
            added,
            paths::tilde(&dir),
            gone
        ),
        Ok(_) => {}
        Err(e) => eprintln!("lineside: reading {}: {e:#}", dir.display()),
    }
    prune(&store);
    let board = std::env::var_os("LINESIDE_NO_BOARD").is_none_or(|v| v.is_empty() || v == "0");
    let d: Shared = Arc::new(Daemon {
        state: Mutex::new(State {
            cfg,
            store,
            bars: vec![],
            boards: vec![],
            pending: vec![],
            board_started: None,
            session: Session::current(),
            last_bar: String::new(),
            next_sub: 0,
            next_id: 0,
            asks: vec![],
            pick: None,
            busy: false,
            fresh_until: 0,
            drawer_open: false,
            share: Memory::default(),
            share_token: None,
            ended_shares: VecDeque::new(),
            last_region: load_last_region(),
            last_sync: Some(Instant::now()),
            syncing: false,
            region_keys: capture::region_keys(),
        }),
        scan_locks: Mutex::new(HashMap::new()),
        publish_lock: Mutex::new(()),
        clipboard_lock: Mutex::new(()),
        clock: crate::clock::Clock::new()?,
        reader: Condvar::new(),
        board,
        #[cfg(target_os = "linux")]
        clipboard: crate::clipboard::Clipboard::start(paths::clipboard_dir()),
    });
    {
        let d = d.clone();
        crate::signals::when_told_to_quit(move || retire(&d))?;
    }
    let listener = Listener::bind_locked(lock)?;
    eprintln!(
        "lineside: {} keeps {} (index {})",
        lineside_core::version(),
        paths::tilde(&dir),
        paths::tilde(&paths::db_file())
    );
    {
        let d = d.clone();
        std::thread::spawn(move || clock(d));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || read_texts(d));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || tidy_daily(d));
    }
    // The picker needs the board; start it now inside a Wayland session, so
    // the first pick does not wait for GTK. A board left idle for ten
    // minutes gives its memory back, and the next pick starts one (about
    // 0.3 s, on a screen already frozen).
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let mut st = d.lock();
        start_board(&d, &mut st);
    }
    loop {
        match listener.accept() {
            Ok(stream) => {
                let d = d.clone();
                std::thread::spawn(move || handle(d, stream));
            }
            Err(e) => {
                eprintln!("lineside: accept: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}
