//! The daemon: the socket the bar, the drawer, the CLI and agents use, the
//! shelf index, and the one pick at a time.
//!
//! - A shot: read the desk from Hyprland, freeze it with grim, hand the
//!   frame to the board's picker, crop what comes back, draw the marks on
//!   it, write the PNG, put
//!   it on the shelf, move the `current.png` links, answer the agent that
//!   asked.
//! - A pick (Logbook, the share portal): the same picker on the live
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
use lineside_core::protocol::{Event, PickSpec, Reply, Request, Session, SubKind};
use lineside_core::share::{self, Memory};
use lineside_core::store::{Query, Store};
use lineside_core::tidy::Tidied;
use lineside_core::transport::{Listener, Stream};
use lineside_core::{meta, now_ms, paths, time};
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How an ask ends, apart from running out of time.
enum AskEnd {
    Shot(Box<Shot>),
    Declined,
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
    /// The last region shot, for a retake.
    last_region: Option<LastRegion>,
    last_sync: Option<Instant>,
    syncing: bool,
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
    /// Wakes the clock thread when the lamp's next change moves.
    cv: Condvar,
    /// Wakes the text reader: a new shot, or shots that joined the shelf.
    reader: Condvar,
    /// Starts `lineside-board`; off in tests (`LINESIDE_NO_BOARD=1`).
    board: bool,
}

pub type Shared = Arc<Daemon>;

impl Daemon {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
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
    d.cv.notify_all();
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
fn pick(d: &Shared, mut spec: PickSpec) -> Result<Option<Selection>> {
    let (tx, rx) = mpsc::channel();
    let id = {
        let mut st = d.lock();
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

/// Gives a shot to an ask (`which`, else the oldest). Returns where it
/// asked from.
fn answer_ask(st: &mut State, which: Option<u64>, shot: &Shot) -> Option<String> {
    let i = match which {
        Some(id) => st.asks.iter().position(|w| w.ask.id == id)?,
        None if st.asks.is_empty() => return None,
        None => 0,
    };
    let w = st.asks.remove(i);
    let place = w.ask.place();
    let _ = st.store.set_asked(shot.id, &place);
    let mut shot = shot.clone();
    shot.asked = Some(place.clone());
    let _ = w.tx.send(AskEnd::Shot(Box::new(shot)));
    Some(place)
}

fn capture(
    d: &Shared,
    mode: Mode,
    how: How,
    delay: Duration,
    answer: Option<u64>,
    session: Option<Session>,
    read: bool,
) -> Result<Reply> {
    let _busy = Busy::claim(d)?;
    let last = d.lock().last_region.clone();
    if how == How::Retake && last.is_none() {
        return Err(anyhow!(
            "no region to take again yet: take one first (lineside region)"
        ));
    }
    // The drawer is not in the picture: close it and let it go.
    let (wait, prompt, pen, hide) = {
        let mut st = d.lock();
        if session.is_some() {
            st.session = session;
        }
        let open = st.drawer_open;
        broadcast(&mut st.boards, &event_line(&Event::Hide));
        let prompt = if read {
            Some("Text: drag over the words to copy them".into())
        } else if mode == Mode::Colour {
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
        )
    };
    capture::pause(wait + delay);
    // Clean capture: other apps' popups and titles leave the frame while we
    // read the desk from Hyprland.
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
    let frame_file = paths::frame_path();
    paths::private_dir(&paths::runtime_dir())?;
    let frame_guard = TempFile(frame_file.clone());
    capture::grab(&frame_file)?;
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
        let modes = if mode == Mode::Colour {
            vec![Mode::Colour]
        } else {
            vec![Mode::Region, Mode::Window, Mode::Monitor]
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
                pen: (mode != Mode::Colour && !read).then(|| pen.clone()),
            },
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
    let (mut img, scale) = frame::crop_ppm_file(&frame_file, desk.bounds(), &sel.rect)?;
    drop(frame_guard);
    if read {
        return Ok(Reply {
            text: Some(crate::ocr::read(img, false)?),
            ..Reply::ok()
        });
    }
    let marks: Vec<Mark> = sel
        .marks
        .iter()
        .map(|m| m.in_shot(&sel.rect, scale))
        .collect();
    let ink = lineside_core::colour::parse(&pen).unwrap_or(lineside_core::mark::INK);
    lineside_core::mark::paint(&mut img, &marks, ink, scale);
    let pair = (how == How::Retake).then(|| last.map(|l| l.shot)).flatten();
    let shot = keep(d, &desk, &sel, &img, marks, answer, pair)?;
    Ok(Reply {
        shot: Some(Box::new(shot)),
        ..Reply::ok()
    })
}

/// The active window or the focused monitor, without the picker.
fn at_once(desk: &Desk, mode: Mode) -> Result<Selection> {
    match mode {
        Mode::Window => {
            let w = desk
                .active_window()
                .ok_or_else(|| anyhow!("no window has focus"))?;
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

/// Writes a shot, puts it on the shelf and tells everyone who cares.
fn keep(
    d: &Shared,
    desk: &Desk,
    sel: &Selection,
    img: &frame::Image,
    marks: Vec<Mark>,
    answer: Option<u64>,
    pair: Option<u64>,
) -> Result<Shot> {
    let mut shot = meta::describe(desk, &sel.rect, sel.mode.as_str());
    shot.pair = pair;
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
            st.cfg.shim.enabled.then(|| st.cfg.shim.path()),
            st.cfg.shots.clipboard,
            st.cfg.lamp.fresh_minutes,
        )
    };
    let path = meta::file_name(&dir, &shot);
    frame::save_png(img, &path)?;
    shot.path = path.display().to_string();
    let previous = {
        let mut st = d.lock();
        shot.id = st.store.insert(&shot)?;
        if sel.mode == Mode::Region {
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
        let previous = st
            .store
            .previous_capture(shot.id)
            .ok()
            .flatten()
            .map(|s| s.path);
        if let Some(place) = answer_ask(&mut st, answer, &shot) {
            shot.asked = Some(place);
        }
        st.fresh_until = if fresh > 0 {
            shot.at + fresh as u64 * 60_000
        } else {
            0
        };
        refresh(d, &mut st);
        previous
    };
    let thumb = frame::thumbnail(img, frame::THUMB.0, frame::THUMB.1);
    if let Err(e) = frame::save_cached_png(&thumb, &frame::thumb_path(shot.id)) {
        eprintln!("lineside: thumbnail: {e:#}");
    }
    if let Some(dir) = shim
        && let Err(e) = capture::shim(&dir, &path, previous.as_deref().map(std::path::Path::new))
    {
        eprintln!("lineside: {e:#}");
    }
    if clipboard {
        capture::to_clipboard(&path);
    }
    // The board redraws with the thumbnail in place.
    let mut st = d.lock();
    refresh(d, &mut st);
    d.reader.notify_all();
    Ok(shot)
}

/// A selection on the live screen, for Logbook and the share portal.
fn live_pick(
    d: &Shared,
    mode: Mode,
    modes: Vec<Mode>,
    prompt: Option<String>,
    session: Option<Session>,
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
    )?;
    Ok((desk, sel))
}

fn share_line(
    d: &Shared,
    windows: &str,
    allow_token: bool,
    session: Option<Session>,
) -> Result<Reply> {
    let (remember, ask, want, restore) = {
        let mut st = d.lock();
        let secs = st.cfg.share.remember_secs;
        let restore = allow_token && st.cfg.share.restore;
        if let Some(line) = st.share.recall(now_ms(), secs) {
            return Ok(Reply {
                line: Some(share::restorable(&line, restore)),
                ..Reply::ok()
            });
        }
        (
            secs,
            st.cfg.share.ask,
            st.cfg.share.monitor.clone(),
            restore,
        )
    };
    let line = if ask {
        let (desk, sel) = live_pick(
            d,
            Mode::Monitor,
            vec![Mode::Monitor, Mode::Window, Mode::Region],
            Some("Share: click a monitor, or Tab for a window or a region".into()),
            session,
        )?;
        let Some(sel) = sel else {
            return Ok(Reply::cancelled("cancelled"));
        };
        let list = share::parse_windows(windows);
        share::line(&sel, &desk, &list)
            .ok_or_else(|| anyhow!("the portal does not list that window"))?
    } else {
        let desk = Desk {
            monitors: capture::read_monitors()?,
            windows: vec![],
        };
        share::default_monitor(&desk, &want).ok_or_else(|| anyhow!("no monitor to share"))?
    };
    if remember > 0 {
        d.lock().share.remember(&line, now_ms());
    }
    Ok(Reply {
        line: Some(share::restorable(&line, restore)),
        ..Reply::ok()
    })
}

fn ask(d: &Shared, what: String, cwd: String, timeout: Duration) -> Reply {
    let (tx, rx) = mpsc::channel();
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
        Err(_) => Reply::cancelled("nobody answered in time"),
    }
}

fn retire(st: &mut State) -> ! {
    broadcast(&mut st.boards, &event_line(&Event::Quit));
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
                retire(&mut d.lock());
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
            } => reply_of(capture(
                &d,
                mode,
                if now { How::Now } else { How::Pick },
                Duration::from_millis(delay_ms.min(60_000)),
                answer,
                session,
                false,
            )),
            Request::Text { mode, now, session } => reply_of(capture(
                &d,
                mode,
                if now { How::Now } else { How::Pick },
                Duration::ZERO,
                None,
                session,
                true,
            )),
            Request::Pick {
                mode,
                modes,
                prompt,
                session,
            } => reply_of(
                live_pick(&d, mode, modes, prompt, session).map(|(_, sel)| match sel {
                    Some(sel) => Reply {
                        selection: Some(sel),
                        ..Reply::ok()
                    },
                    None => Reply::cancelled("cancelled"),
                }),
            ),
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
            ),
            Request::Answer { ask, shot } => {
                let mut st = d.lock();
                match st.store.get(shot) {
                    Ok(Some(s)) => match answer_ask(&mut st, Some(ask), &s) {
                        Some(_) => {
                            refresh(&d, &mut st);
                            Reply::ok()
                        }
                        None => Reply::err("that ask is over"),
                    },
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
            Request::Share {
                windows,
                allow_token,
                session,
            } => reply_of(share_line(&d, &windows, allow_token, session)),
            Request::Add {
                path,
                app,
                what,
                from,
            } => reply_of(add(&d, path, app, what, from)),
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
            windows: vec![],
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
    refresh(d, &mut st);
    Ok(done)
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
        let wait = Duration::from_millis(next.saturating_sub(now).max(50) + 20);
        let (g, timeout) =
            d.cv.wait_timeout(st, wait)
                .unwrap_or_else(|e| e.into_inner());
        st = g;
        if timeout.timed_out() {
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
                st.store.unread_text().unwrap_or_else(|e| {
                    eprintln!("lineside: text: {e:#}");
                    None
                })
            } else {
                None
            }
        };
        let Some((id, path)) = next else {
            let st = d.lock();
            let _ = d.reader.wait_timeout(st, IDLE);
            continue;
        };
        let text = match frame::load_png(std::path::Path::new(&path)) {
            Ok(img) => match crate::ocr::read(img, true) {
                Ok(t) => t,
                Err(e) if crate::ocr::missing(&e) => {
                    eprintln!("lineside: not reading text in shots: {e:#}");
                    let st = d.lock();
                    let _ = d.reader.wait_timeout(st, MISSING);
                    continue;
                }
                Err(e) => {
                    eprintln!(
                        "lineside: text of {}: {e:#}",
                        paths::tilde(std::path::Path::new(&path))
                    );
                    String::new()
                }
            },
            // Gone or not a PNG we read: nothing to find in it.
            Err(_) => String::new(),
        };
        if let Err(e) = d.lock().store.set_text(id, &text) {
            eprintln!("lineside: text: {e:#}");
            std::thread::sleep(IDLE);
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
            last_region: load_last_region(),
            last_sync: Some(Instant::now()),
            syncing: false,
        }),
        cv: Condvar::new(),
        reader: Condvar::new(),
        board,
    });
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
    // The picker needs the board; start it now inside a Wayland session,
    // so the first Super+P does not wait for GTK.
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
