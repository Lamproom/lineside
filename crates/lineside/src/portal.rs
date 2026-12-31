//! `lineside portal`: `org.freedesktop.impl.portal.ScreenCast` (version 4)
//! for niri. xdg-desktop-portal calls it when an app shares the screen, the
//! daemon says what to share (the same memory, config and picker as
//! `lineside share-pick`), and niri casts it through its
//! `org.gnome.Mutter.ScreenCast`.
//!
//! D-Bus starts it on the first share. A [`Table`] holds the sessions and
//! nothing about a bus. Each `Start` works on a thread of its own and hears
//! what happens to its session ([`Wake`]) on a channel, so the picker, a
//! cancel and niri's signals all arrive in one place.
//!
//! niri keeps a cast going until it is told to stop, even when whoever
//! asked is gone. So however a session ends (its `Close`, a cancelled
//! request, the frontend leaving the bus, a failure, this process told to
//! quit), whoever takes it out of the table sends niri's `Stop`.

use anyhow::{Context as _, Result, anyhow, bail};
use futures_core::Stream as _;
use lineside_core::paths;
use lineside_core::pick::Mode;
use lineside_core::protocol::{self, Request, Session, ShareAsk};
use lineside_core::share::{self, Source};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};
use zbus::message::{Header, Type as MessageType};
use zbus::{
    Connection, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant, Variant,
    interface,
};

const NAME: &str = "org.freedesktop.impl.portal.desktop.lineside";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SESSION: &str = "org.freedesktop.impl.portal.Session";

const MUTTER: &str = "org.gnome.Mutter.ScreenCast";
const MUTTER_PATH: &str = "/org/gnome/Mutter/ScreenCast";
const MUTTER_SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const MUTTER_STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";

/// How long niri gets to answer a call.
const CALL_WAIT: Duration = Duration::from_secs(5);
/// How long niri gets to have a PipeWire stream ready.
const STREAM_WAIT: Duration = Duration::from_secs(5);

/// How many sessions are kept at once, so a caller that never closes its own
/// cannot grow the table without end.
const MAX_SESSIONS: usize = 64;

/// `AvailableSourceTypes`, and a stream's `source_type`.
const MONITOR: u32 = 1;
const WINDOW: u32 = 2;
/// `AvailableCursorModes`: hidden, embedded and metadata.
const CURSOR_HIDDEN: u32 = 1;
const CURSOR_EMBEDDED: u32 = 2;
const CURSOR_METADATA: u32 = 4;

/// A portal method's response code.
const DONE: u32 = 0;
const CANCELLED: u32 = 1;
const FAILED: u32 = 2;

/// Who wrote a `restore_data`, and in which version of its format.
const VENDOR: &str = "lineside";
const SAVED_VERSION: u32 = 1;

type Vardict = HashMap<String, OwnedVariant>;

// What the app wants

/// `SelectSources`, read.
#[derive(Debug, Clone, PartialEq)]
struct Wanted {
    /// Monitors, windows or both.
    modes: Vec<Mode>,
    /// The portal's cursor mode, one bit.
    cursor: u32,
    /// Whether the app takes several streams. It is given one either way.
    multiple: bool,
    /// 0 not at all, 1 while the app runs, 2 until revoked.
    persist: u32,
    /// What it shared before, from the `restore_data` it was given then.
    restore: Option<Source>,
}

impl Default for Wanted {
    fn default() -> Self {
        Wanted {
            modes: vec![Mode::Monitor],
            cursor: CURSOR_HIDDEN,
            multiple: false,
            persist: 0,
            restore: None,
        }
    }
}

fn uint(options: &Vardict, key: &str) -> Option<u32> {
    match options.get(key).map(|v| &**v) {
        Some(Variant::U32(n)) => Some(*n),
        _ => None,
    }
}

impl Wanted {
    /// `desk` names the compositor's session, see [`Saved`].
    fn parse(options: &Vardict, desk: &str) -> Result<Wanted> {
        let types = uint(options, "types").unwrap_or(MONITOR);
        let modes: Vec<Mode> = [(MONITOR, Mode::Monitor), (WINDOW, Mode::Window)]
            .into_iter()
            .filter_map(|(bit, mode)| (types & bit != 0).then_some(mode))
            .collect();
        if modes.is_empty() {
            bail!("source types {types} have neither monitors nor windows");
        }
        let cursor = uint(options, "cursor_mode").unwrap_or(CURSOR_HIDDEN);
        mutter_cursor(cursor).ok_or_else(|| anyhow!("no such cursor mode: {cursor}"))?;
        Ok(Wanted {
            modes,
            cursor,
            multiple: matches!(
                options.get("multiple").map(|v| &**v),
                Some(Variant::Bool(true))
            ),
            persist: uint(options, "persist_mode").unwrap_or(0).min(2),
            restore: options
                .get("restore_data")
                .and_then(|v| Saved::read(v))
                .and_then(|s| s.source_on(desk)),
        })
    }
}

/// The portal's cursor modes are bits (1, 2, 4); Mutter's count from 0.
fn mutter_cursor(portal: u32) -> Option<u32> {
    match portal {
        CURSOR_HIDDEN => Some(0),
        CURSOR_EMBEDDED => Some(1),
        CURSOR_METADATA => Some(2),
        _ => None,
    }
}

/// What goes in `restore_data`. The frontend keeps it, gives the app a
/// `restore_token` for it, and sends it back when the app shows that token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Saved {
    /// The compositor's session (`ROADBED_SOCKET` or `NIRI_SOCKET`): the next one gives the
    /// same window ids to other windows.
    desk: String,
    source: Source,
}

impl Saved {
    fn read(v: &Variant<'_>) -> Option<Saved> {
        let Variant::Structure(s) = v else {
            return None;
        };
        match s.fields() {
            [
                Variant::Str(vendor),
                Variant::U32(SAVED_VERSION),
                Variant::Variant(data),
            ] if vendor.as_str() == VENDOR => match &**data {
                Variant::Str(json) => serde_json::from_str(json.as_str()).ok(),
                _ => None,
            },
            _ => None,
        }
    }

    /// `(suv)`: the vendor, its version, its data.
    fn variant(&self) -> Variant<'static> {
        let json = serde_json::to_string(self).unwrap_or_default();
        Variant::from((VENDOR.to_string(), SAVED_VERSION, Variant::from(json)))
    }

    fn source_on(self, desk: &str) -> Option<Source> {
        let same = !desk.is_empty() && self.desk == desk;
        (same || matches!(self.source, Source::Screen(_))).then_some(self.source)
    }
}

/// What niri is asked to record.
#[derive(Debug, Clone, PartialEq)]
enum Record {
    Monitor { connector: String, cursor: u32 },
    Window { id: u64, cursor: u32 },
}

impl Record {
    fn new(source: &Source, cursor: u32) -> Result<Record> {
        let cursor =
            mutter_cursor(cursor).ok_or_else(|| anyhow!("no such cursor mode: {cursor}"))?;
        Ok(match source {
            Source::Screen(name) => Record::Monitor {
                connector: name.clone(),
                cursor,
            },
            Source::Window { id, .. } => Record::Window {
                id: source
                    .window_id()
                    .ok_or_else(|| anyhow!("no window id in `{id}`"))?,
                cursor,
            },
        })
    }

    fn properties(&self) -> HashMap<&'static str, Variant<'static>> {
        match self {
            Record::Monitor { cursor, .. } => {
                HashMap::from([("cursor-mode", Variant::U32(*cursor))])
            }
            Record::Window { id, cursor } => HashMap::from([
                ("cursor-mode", Variant::U32(*cursor)),
                ("window-id", Variant::U64(*id)),
            ]),
        }
    }
}

// What the app gets

/// A cast niri has running.
#[derive(Debug, Clone, PartialEq)]
struct Casting {
    node: u32,
    source: Source,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
    mapping: Option<String>,
}

fn owned(v: Variant<'_>) -> Result<OwnedVariant> {
    Ok(OwnedVariant::try_from(v)?)
}

impl Casting {
    /// Takes what niri says of the stream (its `Parameters`).
    fn describe(&mut self, parameters: &Vardict) {
        let pair = |key: &str| match parameters.get(key).map(|v| &**v) {
            Some(Variant::Structure(s)) => match s.fields() {
                [Variant::I32(a), Variant::I32(b)] => Some((*a, *b)),
                _ => None,
            },
            _ => None,
        };
        // Only a monitor has a position. niri calls every window 1 by 1,
        // which would be a lie to pass on.
        if matches!(self.source, Source::Screen(_)) {
            self.position = pair("position");
        }
        self.size = pair("size").filter(|(w, h)| *w > 1 && *h > 1);
        if let Some(Variant::Str(id)) = parameters.get("mapping-id").map(|v| &**v) {
            self.mapping = Some(id.to_string());
        }
    }

    /// `Start`'s results. `persist` is what the app asked for, and `saved`
    /// what it may share again without asking.
    fn results(&self, persist: u32, saved: Option<Saved>) -> Result<Vardict> {
        let kind = match self.source {
            Source::Screen(_) => MONITOR,
            Source::Window { .. } => WINDOW,
        };
        let mut stream: Vardict = HashMap::from([("source_type".to_string(), owned(kind.into())?)]);
        for (key, pair) in [("position", self.position), ("size", self.size)] {
            if let Some(pair) = pair {
                stream.insert(key.into(), owned(Variant::from(pair))?);
            }
        }
        if let Some(id) = &self.mapping {
            stream.insert("mapping_id".into(), owned(Variant::from(id.clone()))?);
        }
        let streams = Variant::from(vec![(self.node, stream)]);
        let mut results: Vardict = HashMap::from([("streams".to_string(), owned(streams)?)]);
        if persist > 0 {
            // 0 tells an app that asked to be remembered that it is not.
            let given = if saved.is_some() { persist } else { 0 };
            results.insert("persist_mode".into(), owned(given.into())?);
            if let Some(saved) = saved {
                results.insert("restore_data".into(), owned(saved.variant())?);
            }
        }
        Ok(results)
    }
}

// The sessions

/// niri's side of a cast: its connection's unique name and the session.
#[derive(Debug, Clone, PartialEq)]
struct Mutter {
    bus: String,
    path: String,
}

/// What a `Start` waits for.
enum Wake {
    /// The daemon said what to share; `None` when the pick was cancelled.
    Answer(Result<Option<Chosen>>),
    /// The PipeWire node is there.
    Added(u32),
    /// The frontend closed the request.
    Cancel,
    /// The session is gone from the table.
    Gone,
}

#[derive(Debug, Clone, PartialEq)]
struct Chosen {
    source: Source,
    /// The app may share it again without asking.
    restorable: bool,
}

struct Entry {
    /// The unique name of the frontend that made the session.
    owner: String,
    wanted: Wanted,
    started: bool,
    wake: Option<mpsc::Sender<Wake>>,
    mutter: Option<Mutter>,
    /// The Mutter stream whose node a `Start` waits for.
    stream: Option<String>,
    /// The daemon's token for the share a `Start` waits on you for.
    share_token: Option<String>,
}

/// What a closed session leaves for its closer to clean up.
#[derive(Debug, Default, PartialEq)]
struct Left {
    /// The cast to stop.
    mutter: Option<Mutter>,
    /// The picker to take off the screen.
    share_token: Option<String>,
}

/// The sessions by handle. Taking the [`Mutter`] or the share token out of an
/// entry makes the taker the one who stops it, so each is stopped once.
#[derive(Default)]
struct Table(HashMap<String, Entry>);

impl Table {
    fn open(&mut self, handle: &str, owner: &str) -> Result<()> {
        if self.0.contains_key(handle) {
            bail!("{handle} is already a session");
        }
        if self.0.len() >= MAX_SESSIONS {
            bail!("no room for {handle}: {MAX_SESSIONS} sessions are open");
        }
        let entry = Entry {
            owner: owner.to_string(),
            wanted: Wanted::default(),
            started: false,
            wake: None,
            mutter: None,
            stream: None,
            share_token: None,
        };
        self.0.insert(handle.to_string(), entry);
        Ok(())
    }

    /// A session not started yet, for the one who made it.
    fn unstarted(&mut self, handle: &str, caller: Option<&str>) -> Option<&mut Entry> {
        let e = self.0.get_mut(handle)?;
        (!e.started && caller == Some(e.owner.as_str())).then_some(e)
    }

    fn select(&mut self, handle: &str, caller: Option<&str>, wanted: Wanted) -> bool {
        match self.unstarted(handle, caller) {
            Some(e) => {
                e.wanted = wanted;
                true
            }
            None => false,
        }
    }

    /// A session starts once.
    fn start(
        &mut self,
        handle: &str,
        caller: Option<&str>,
        wake: mpsc::Sender<Wake>,
    ) -> Option<Wanted> {
        let e = self.unstarted(handle, caller)?;
        e.started = true;
        e.wake = Some(wake);
        Some(e.wanted.clone())
    }

    /// The daemon is about to be asked. False when the session closed
    /// meanwhile: there is nobody to ask for.
    fn asking(&mut self, handle: &str, token: &str) -> bool {
        match self.0.get_mut(handle) {
            Some(e) => {
                e.share_token = Some(token.to_string());
                true
            }
            None => false,
        }
    }

    /// The ask is over. Gives its token, unless the session's closer has it.
    fn asked(&mut self, handle: &str) -> Option<String> {
        self.0.get_mut(handle)?.share_token.take()
    }

    /// False when the session closed meanwhile: the caller stops `mutter`.
    fn casting(&mut self, handle: &str, mutter: &Mutter) -> bool {
        match self.0.get_mut(handle) {
            Some(e) => {
                e.mutter = Some(mutter.clone());
                true
            }
            None => false,
        }
    }

    fn stream(&mut self, handle: &str, stream: &str) {
        if let Some(e) = self.0.get_mut(handle) {
            e.stream = Some(stream.to_string());
        }
    }

    /// A stream's node, for the `Start` that waits for it.
    fn added(&self, bus: &str, stream: &str, node: u32) {
        let waiting = self.0.values().find(|e| {
            e.stream.as_deref() == Some(stream) && e.mutter.as_ref().is_some_and(|m| m.bus == bus)
        });
        if let Some(tx) = waiting.and_then(|e| e.wake.as_ref()) {
            let _ = tx.send(Wake::Added(node));
        }
    }

    /// The `Start` is over. False when the session closed meanwhile.
    fn live(&mut self, handle: &str) -> bool {
        match self.0.get_mut(handle) {
            Some(e) => {
                e.wake = None;
                true
            }
            None => false,
        }
    }

    /// The `Start` failed; the session stays until the frontend closes it.
    fn failed(&mut self, handle: &str) -> Option<Mutter> {
        let e = self.0.get_mut(handle)?;
        e.wake = None;
        e.mutter.take()
    }

    /// Takes a session out, with what the caller then has to clean up.
    fn close(&mut self, handle: &str) -> Option<Left> {
        let e = self.0.remove(handle)?;
        if let Some(tx) = e.wake {
            let _ = tx.send(Wake::Gone);
        }
        Some(Left {
            mutter: e.mutter,
            share_token: e.share_token,
        })
    }

    /// The sessions a frontend made.
    fn owned_by(&self, name: &str) -> Vec<String> {
        self.handles(|e| e.owner == name)
    }

    /// The sessions a compositor casts for: all, or the one at `path`.
    fn cast_by(&self, bus: &str, path: Option<&str>) -> Vec<String> {
        self.handles(|e| {
            e.mutter
                .as_ref()
                .is_some_and(|m| m.bus == bus && path.is_none_or(|p| m.path == p))
        })
    }

    fn handles(&self, want: impl Fn(&Entry) -> bool) -> Vec<String> {
        let found = self.0.iter().filter(|(_, e)| want(e));
        found.map(|(h, _)| h.clone()).collect()
    }
}

// The bus

#[derive(Clone, Default)]
struct Portal(Arc<Mutex<Table>>);

impl Portal {
    fn lock(&self) -> MutexGuard<'_, Table> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends a session: its picker and its cast stop and its object goes. `say` tells the
    /// frontend, when it was not the one who ended it. `stop_mutter` is false
    /// when niri ended the cast or is gone: asking it to stop could only wait.
    async fn end(&self, conn: &Connection, handle: &str, say: bool, stop_mutter: bool) {
        let Some(left) = self.lock().close(handle) else {
            return;
        };
        if let Some(token) = left.share_token {
            // The daemon's socket blocks: not on the thread the bus is read on.
            let (done, ended) = async_channel::bounded(1);
            std::thread::spawn(move || {
                end_share(token);
                let _ = done.send_blocking(());
            });
            let _ = ended.recv().await;
        }
        if let Some(m) = left.mutter.filter(|_| stop_mutter) {
            stop(conn, &m).await;
        }
        if say {
            let _ = conn
                .emit_signal(None::<&str>, handle, SESSION, "Closed", &())
                .await;
        }
        let _ = conn
            .object_server()
            .remove::<SessionObject, _>(handle)
            .await;
    }
}

/// Nobody waits for the pick any more: takes it off the screen.
fn end_share(token: String) {
    let _ = protocol::request_within(&Request::EndShare { token }, Duration::from_secs(1));
}

/// Stops a cast. One that niri already ended is an error nobody needs.
async fn stop(conn: &Connection, m: &Mutter) {
    let _ = conn
        .call_method(
            Some(m.bus.as_str()),
            m.path.as_str(),
            Some(MUTTER_SESSION),
            "Stop",
            &(),
        )
        .await;
}

/// Who sent a call: its unique name, which the bus fills in.
fn caller<'a>(header: &'a Header<'_>) -> Option<&'a str> {
    header.sender().map(|s| s.as_str())
}

/// Any peer on the session bus can call an object here. Only the frontend
/// that made it may close it.
fn only_owner(header: &Header<'_>, owner: &str) -> zbus::fdo::Result<()> {
    if caller(header) == Some(owner) {
        return Ok(());
    }
    Err(zbus::fdo::Error::AccessDenied(
        "only the caller that made it may close it".into(),
    ))
}

fn log(what: impl std::fmt::Display) {
    eprintln!("lineside portal: {what}");
}

fn desk_from(roadbed: Option<String>, niri: Option<String>) -> String {
    roadbed
        .filter(|s| !s.is_empty())
        .or_else(|| niri.filter(|s| !s.is_empty()))
        .unwrap_or_default()
}

/// The compositor's session, which window ids belong to.
fn desk() -> String {
    desk_from(
        std::env::var("ROADBED_SOCKET").ok(),
        std::env::var("NIRI_SOCKET").ok(),
    )
}

#[interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl Portal {
    async fn create_session(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> (u32, Vardict) {
        let handle = session_handle.as_str();
        let Some(owner) = caller(&header) else {
            log(format_args!("nobody to own {handle}"));
            return (FAILED, Vardict::new());
        };
        let opened = self.lock().open(handle, owner);
        if let Err(e) = opened {
            log(format_args!("{e:#}"));
            return (FAILED, Vardict::new());
        }
        let object = SessionObject {
            portal: self.clone(),
            handle: handle.to_string(),
            owner: owner.to_string(),
        };
        match conn.object_server().at(handle, object).await {
            Ok(None) => (DONE, Vardict::new()),
            other => {
                self.lock().close(handle);
                log(format_args!(
                    "cannot serve {handle}: {:?}",
                    other.map(|_| "in use")
                ));
                (FAILED, Vardict::new())
            }
        }
    }

    async fn select_sources(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        options: Vardict,
        #[zbus(header)] header: Header<'_>,
    ) -> (u32, Vardict) {
        let handle = session_handle.as_str();
        let chosen = Wanted::parse(&options, &desk()).and_then(|w| {
            let open = self.lock().select(handle, caller(&header), w);
            open.then_some(())
                .ok_or_else(|| anyhow!("{handle} is no session of the caller's to choose for"))
        });
        match chosen {
            Ok(()) => (DONE, Vardict::new()),
            Err(e) => {
                log(format_args!("{e:#}"));
                (FAILED, Vardict::new())
            }
        }
    }

    // The portal's own arguments, and who sent them.
    #[allow(clippy::too_many_arguments)]
    async fn start(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> (u32, Vardict) {
        let session = session_handle.as_str().to_string();
        let (tx, rx) = mpsc::channel();
        let owner = caller(&header);
        let Some(wanted) = self.lock().start(&session, owner, tx.clone()) else {
            log(format_args!(
                "{session} is no session of the caller's to start"
            ));
            return (FAILED, Vardict::new());
        };
        let request = RequestObject {
            wake: tx.clone(),
            owner: owner.unwrap_or_default().to_string(),
        };
        let exported = matches!(
            conn.object_server().at(handle.as_str(), request).await,
            Ok(None)
        );
        // The picker waits on you: not on the thread the bus is read on.
        let (done, result) = async_channel::bounded(1);
        let start = Start {
            portal: self.clone(),
            conn: conn.clone(),
            session,
            app: app_id,
            wanted,
            tx,
            rx,
        };
        std::thread::spawn(move || {
            let _ = done.send_blocking(start.run());
        });
        let reply = result.recv().await;
        if exported {
            let _ = conn
                .object_server()
                .remove::<RequestObject, _>(handle.as_str())
                .await;
        }
        reply.unwrap_or_else(|_| (FAILED, Vardict::new()))
    }

    #[zbus(property)]
    async fn available_source_types(&self) -> u32 {
        MONITOR | WINDOW
    }

    #[zbus(property)]
    async fn available_cursor_modes(&self) -> u32 {
        CURSOR_HIDDEN | CURSOR_EMBEDDED | CURSOR_METADATA
    }

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        4
    }
}

/// A session's object, at the handle the frontend chose.
struct SessionObject {
    portal: Portal,
    handle: String,
    owner: String,
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl SessionObject {
    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<()> {
        only_owner(&header, &self.owner)?;
        self.portal.end(conn, &self.handle, false, true).await;
        Ok(())
    }

    #[zbus(signal)]
    async fn closed(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        1
    }
}

/// A `Start` under way, for the frontend to cancel.
struct RequestObject {
    wake: mpsc::Sender<Wake>,
    owner: String,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl RequestObject {
    async fn close(&self, #[zbus(header)] header: Header<'_>) -> zbus::fdo::Result<()> {
        only_owner(&header, &self.owner)?;
        let _ = self.wake.send(Wake::Cancel);
        Ok(())
    }
}

// A start

/// Why a `Start` gave no stream.
enum Ended {
    Cancelled,
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Ended {
    fn from(e: E) -> Self {
        Ended::Failed(e.into())
    }
}

struct Start {
    portal: Portal,
    conn: Connection,
    session: String,
    app: String,
    wanted: Wanted,
    tx: mpsc::Sender<Wake>,
    rx: mpsc::Receiver<Wake>,
}

impl Start {
    fn run(self) -> (u32, Vardict) {
        let ended = match self.cast() {
            Ok(results) if self.portal.lock().live(&self.session) => return (DONE, results),
            Ok(_) => Ended::Failed(anyhow!("the session closed")),
            Err(e) => e,
        };
        let mutter = self.portal.lock().failed(&self.session);
        if let Some(m) = mutter {
            zbus::block_on(stop(&self.conn, &m));
        }
        match ended {
            Ended::Cancelled => (CANCELLED, Vardict::new()),
            Ended::Failed(e) => {
                log(format_args!("no share for `{}`: {e:#}", self.app));
                (FAILED, Vardict::new())
            }
        }
    }

    fn cast(&self) -> Result<Vardict, Ended> {
        let chosen = self.choose()?;
        let record = Record::new(&chosen.source, self.wanted.cursor)?;

        let reply = self.call(
            MUTTER,
            MUTTER_PATH,
            MUTTER,
            "CreateSession",
            &(HashMap::<&str, Variant<'_>>::new(),),
        )?;
        let sender = reply.header().sender().map(|s| s.to_string());
        let mutter = Mutter {
            bus: sender.ok_or_else(|| anyhow!("niri's answer has no sender"))?,
            path: object_path(&reply)?,
        };
        if !self.portal.lock().casting(&self.session, &mutter) {
            zbus::block_on(stop(&self.conn, &mutter));
            return Err(anyhow!("the session closed").into());
        }

        let props = record.properties();
        let reply = match &record {
            Record::Monitor { connector, .. } => self.call(
                &mutter.bus,
                &mutter.path,
                MUTTER_SESSION,
                "RecordMonitor",
                &(connector.as_str(), props),
            ),
            Record::Window { .. } => self.call(
                &mutter.bus,
                &mutter.path,
                MUTTER_SESSION,
                "RecordWindow",
                &(props,),
            ),
        }?;
        let stream = object_path(&reply)?;
        // PipeWireStreamAdded can come before Start returns. Its match rule
        // is in place since this process started (`run`), and from here on
        // the table knows whose the stream is.
        self.portal.lock().stream(&self.session, &stream);
        self.call(&mutter.bus, &mutter.path, MUTTER_SESSION, "Start", &())?;
        let mut casting = Casting {
            node: self.node()?,
            source: chosen.source.clone(),
            position: None,
            size: None,
            mapping: None,
        };
        match self.parameters(&mutter, &stream) {
            Ok(p) => casting.describe(&p),
            Err(e) => log(format_args!("niri does not describe {stream}: {e:#}")),
        }
        let saved = chosen.restorable.then(|| Saved {
            desk: desk(),
            source: chosen.source,
        });
        Ok(casting.results(self.wanted.persist, saved)?)
    }

    /// What to share: the daemon's answer, which may wait on you.
    fn choose(&self) -> Result<Chosen, Ended> {
        static ASKS: AtomicU64 = AtomicU64::new(0);
        let token = format!(
            "{}-{}",
            std::process::id(),
            ASKS.fetch_add(1, Ordering::Relaxed)
        );
        let ask = ShareAsk {
            allow_token: self.wanted.persist > 0,
            session: Session::current(),
            modes: self.wanted.modes.clone(),
            app: self.app.clone(),
            restore: self.wanted.restore.clone(),
            token: Some(token.clone()),
            ..Default::default()
        };
        // The table has the token before the daemon does, so whoever closes
        // the session from here on can end the pick.
        if !self.portal.lock().asking(&self.session, &token) {
            return Err(anyhow!("the session closed").into());
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Wake::Answer(ask_daemon(ask)));
        });
        loop {
            match self.rx.recv()? {
                Wake::Answer(a) => {
                    self.portal.lock().asked(&self.session);
                    return a?.ok_or(Ended::Cancelled);
                }
                Wake::Added(_) => {}
                Wake::Cancel => {
                    let token = self.portal.lock().asked(&self.session);
                    if let Some(token) = token {
                        end_share(token);
                    }
                    return Err(Ended::Cancelled);
                }
                // Its closer ends the pick.
                Wake::Gone => return Err(anyhow!("the session closed").into()),
            }
        }
    }

    /// Waits for the stream's PipeWire node.
    fn node(&self) -> Result<u32, Ended> {
        let until = Instant::now() + STREAM_WAIT;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Wake::Added(node)) => return Ok(node),
                Ok(Wake::Cancel) => return Err(Ended::Cancelled),
                Ok(Wake::Gone) => return Err(anyhow!("the session closed").into()),
                Ok(Wake::Answer(_)) => {}
                Err(_) => {
                    let secs = STREAM_WAIT.as_secs();
                    return Err(anyhow!("niri had no stream ready in {secs} s").into());
                }
            }
        }
    }

    fn parameters(&self, mutter: &Mutter, stream: &str) -> Result<Vardict> {
        let reply = self.call(
            &mutter.bus,
            stream,
            "org.freedesktop.DBus.Properties",
            "Get",
            &(MUTTER_STREAM, "Parameters"),
        )?;
        let value: OwnedVariant = reply.body().deserialize()?;
        Ok(Vardict::try_from(value)?)
    }

    fn call<B>(&self, to: &str, path: &str, iface: &str, method: &str, body: &B) -> Result<Message>
    where
        B: Serialize + zbus::DynamicType,
    {
        zbus::block_on(
            self.conn
                .call_method(Some(to), path, Some(iface), method, body),
        )
        .with_context(|| format!("asking the compositor for {iface}.{method}"))
    }
}

fn object_path(reply: &Message) -> Result<String> {
    let path: OwnedObjectPath = reply.body().deserialize()?;
    Ok(path.as_str().to_string())
}

fn ask_daemon(ask: ShareAsk) -> Result<Option<Chosen>> {
    crate::cli::ensure_daemon()?;
    let r = protocol::request_waiting(&Request::Share(ask))?;
    if r.cancelled {
        return Ok(None);
    }
    if let Some(e) = r.error {
        bail!(e);
    }
    let source = r
        .source
        .ok_or_else(|| anyhow!("the daemon named nothing to share"))?;
    Ok(Some(Chosen {
        source,
        restorable: r.line.as_deref().is_some_and(share::is_restorable),
    }))
}

// Running

async fn next(stream: &mut MessageStream) -> Option<Message> {
    loop {
        let m = std::future::poll_fn(|cx| std::pin::Pin::new(&mut *stream).poll_next(cx)).await?;
        if let Ok(m) = m {
            return Some(m);
        }
    }
}

/// niri's signals: a stream's node, and a cast it ended itself (the output
/// went away, or you stopped it).
async fn hear_niri(portal: Portal, conn: Connection, mut signals: MessageStream) {
    while let Some(m) = next(&mut signals).await {
        let h = m.header();
        let (Some(from), Some(path), Some(iface), Some(member)) =
            (h.sender(), h.path(), h.interface(), h.member())
        else {
            continue;
        };
        match (iface.as_str(), member.as_str()) {
            (MUTTER_STREAM, "PipeWireStreamAdded") => {
                if let Ok(node) = m.body().deserialize::<u32>() {
                    portal.lock().added(from.as_str(), path.as_str(), node);
                }
            }
            (MUTTER_SESSION, "Closed") => {
                let ended = portal.lock().cast_by(from.as_str(), Some(path.as_str()));
                for handle in ended {
                    portal.end(&conn, &handle, true, false).await;
                }
            }
            _ => {}
        }
    }
}

/// Names that leave the bus: a frontend takes its sessions with it, and a
/// compositor its casts.
async fn hear_departures(
    portal: Portal,
    shots: ScreenshotPortal,
    conn: Connection,
    mut signals: MessageStream,
) {
    while let Some(m) = next(&mut signals).await {
        let Ok((name, _, _)) = m.body().deserialize::<(String, String, String)>() else {
            continue;
        };
        let (orphans, uncast) = {
            let table = portal.lock();
            (table.owned_by(&name), table.cast_by(&name, None))
        };
        for handle in orphans {
            portal.end(&conn, &handle, false, true).await;
        }
        for handle in uncast {
            portal.end(&conn, &handle, true, false).await;
        }
        shots.cancel_owner(&name);
    }
}

/// `org.freedesktop.impl.portal.Screenshot` (version 3) targets bitmask.
const TARGET_SCREEN: u32 = 1;
const TARGET_WINDOW: u32 = 2;
const TARGET_AREA: u32 = 4;
const TARGET_ACTIVE_WINDOW: u32 = 8;

/// The app's id as a shot's source names it; many send none.
fn named(app_id: String) -> String {
    let plain: String = app_id.chars().filter(|c| !c.is_control()).collect();
    if plain.is_empty() {
        "app".into()
    } else {
        plain
    }
}

/// How long an app has to read the picture it asked for.
const HANDED_OVER: Duration = Duration::from_secs(24 * 60 * 60);

/// A copy of `out` for an app, under the shot's own name. Apps delete or
/// edit what the portal gives them, and the shelf's is the only other one.
fn hand_over(out: &Path, shot: &Path) -> Result<PathBuf> {
    static COPIES: AtomicU64 = AtomicU64::new(0);
    let all = paths::portal_dir();
    paths::private_dir(&all)?;
    for old in std::fs::read_dir(&all)?.flatten() {
        let age = old.metadata().and_then(|m| m.modified()).ok();
        if age.is_some_and(|t| t.elapsed().is_ok_and(|e| e > HANDED_OVER)) {
            let _ = std::fs::remove_dir_all(old.path());
        }
    }
    let dir = all.join(format!(
        "{}-{}-{}",
        lineside_core::now_ms(),
        std::process::id(),
        COPIES.fetch_add(1, Ordering::Relaxed)
    ));
    paths::private_dir(&dir)?;
    let copy = dir.join(shot.file_name().unwrap_or("screenshot.png".as_ref()));
    std::fs::copy(out, &copy).with_context(|| format!("copying {}", out.display()))?;
    Ok(copy)
}

/// Converts a filesystem path into a percent-encoded `file://` URI.
fn file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Parses `#rrggbb` into normalized sRGB `(r, g, b)` in `[0.0, 1.0]`.
fn parse_rgb_tuple(hex: &str) -> Result<(f64, f64, f64)> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        bail!("invalid hex color `{hex}`");
    }
    let v = u32::from_str_radix(clean, 16).with_context(|| format!("invalid hex color `{hex}`"))?;
    let r = ((v >> 16) & 0xff) as f64 / 255.0;
    let g = ((v >> 8) & 0xff) as f64 / 255.0;
    let b = (v & 0xff) as f64 / 255.0;
    Ok((r, g, b))
}

fn screenshot_mode(options: &Vardict) -> Result<(Mode, bool)> {
    let interactive = matches!(
        options.get("interactive").map(|v| &**v),
        Some(Variant::Bool(true))
    );
    match uint(options, "target") {
        Some(TARGET_SCREEN) => Ok((Mode::Monitor, !interactive)),
        Some(TARGET_WINDOW) => Ok((Mode::Window, false)),
        Some(TARGET_AREA) => Ok((Mode::Region, false)),
        Some(TARGET_ACTIVE_WINDOW) => Ok((Mode::Window, true)),
        Some(other) => bail!("unsupported screenshot target: {other}"),
        None if interactive => Ok((Mode::Region, false)),
        None => Ok((Mode::Monitor, true)),
    }
}

enum ShotWake {
    Cancel,
    Done(Result<Option<Vardict>>),
}

struct ShotRequestObject {
    wake: mpsc::Sender<ShotWake>,
    owner: String,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl ShotRequestObject {
    async fn close(&self, #[zbus(header)] header: Header<'_>) -> zbus::fdo::Result<()> {
        only_owner(&header, &self.owner)?;
        let _ = self.wake.send(ShotWake::Cancel);
        Ok(())
    }
}

struct ActiveShot {
    owner: String,
    token: String,
    wake: mpsc::Sender<ShotWake>,
}

#[derive(Clone, Default)]
struct ScreenshotPortal {
    active: Arc<Mutex<HashMap<String, ActiveShot>>>,
}

impl ScreenshotPortal {
    fn cancel_entries(&self, entries: Vec<ActiveShot>) {
        for entry in entries {
            let _ = entry.wake.send(ShotWake::Cancel);
            end_share(entry.token);
        }
    }

    fn cancel_owner(&self, owner: &str) {
        let removed: Vec<ActiveShot> = {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, v)| v.owner == owner)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter().filter_map(|k| guard.remove(&k)).collect()
        };
        self.cancel_entries(removed);
    }

    fn cancel_all(&self) {
        let removed: Vec<ActiveShot> = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, v)| v)
            .collect();
        self.cancel_entries(removed);
    }

    async fn run_capture(
        &self,
        handle: OwnedObjectPath,
        (owner, app): (String, String),
        conn: &Connection,
        mode: Mode,
        now: bool,
        want_colour: bool,
    ) -> (u32, Vardict) {
        static SHOT_ASKS: AtomicU64 = AtomicU64::new(0);
        let handle_str = handle.as_str().to_owned();
        if self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&handle_str)
        {
            return (FAILED, Vardict::new());
        }
        let token = format!(
            "shot-{}-{}",
            std::process::id(),
            SHOT_ASKS.fetch_add(1, Ordering::Relaxed)
        );
        let (tx, rx) = mpsc::channel::<ShotWake>();
        let request = ShotRequestObject {
            wake: tx.clone(),
            owner: owner.clone(),
        };
        if !matches!(
            conn.object_server().at(handle_str.as_str(), request).await,
            Ok(None)
        ) {
            return (FAILED, Vardict::new());
        }
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                handle_str.clone(),
                ActiveShot {
                    owner,
                    token: token.clone(),
                    wake: tx.clone(),
                },
            );

        let token_bg = token.clone();
        std::thread::spawn(move || {
            let res = (|| -> Result<Option<Vardict>> {
                crate::cli::ensure_daemon()?;
                let r = protocol::request_waiting(&Request::Capture {
                    mode,
                    now,
                    delay_ms: 0,
                    answer: None,
                    session: Session::current(),
                    token: Some(token_bg),
                    portal: Some(app),
                })?;
                if r.cancelled {
                    return Ok(None);
                }
                if let Some(e) = r.error {
                    bail!(e);
                }
                let mut results = Vardict::new();
                if want_colour {
                    let hex = r
                        .colour
                        .ok_or_else(|| anyhow!("daemon returned no colour"))?;
                    let rgb = parse_rgb_tuple(&hex)?;
                    results.insert("color".into(), owned(Variant::from(rgb))?);
                } else {
                    let shot = r
                        .shot
                        .ok_or_else(|| anyhow!("daemon returned no screenshot"))?;
                    let out_r = protocol::request_within(
                        &Request::Outgoing {
                            id: shot.id,
                            edited: false,
                            crop: None,
                            base_size: None,
                            base_mtime: None,
                        },
                        protocol::OUTGOING_WAIT,
                    )?;
                    if let Some(e) = out_r.error {
                        bail!(e);
                    }
                    if !out_r.ok {
                        bail!("outgoing screenshot refused");
                    }
                    let out_path = out_r
                        .path
                        .ok_or_else(|| anyhow!("daemon returned no outgoing screenshot path"))?;
                    let copy = hand_over(Path::new(&out_path), &shot.path_buf())?;
                    let uri = file_uri(&copy.display().to_string());
                    results.insert("uri".into(), owned(Variant::from(uri))?);
                }
                Ok(Some(results))
            })();
            let _ = tx.send(ShotWake::Done(res));
        });

        let (done_tx, done_rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let reply = match rx.recv() {
                Ok(ShotWake::Cancel) => {
                    end_share(token);
                    (CANCELLED, Vardict::new())
                }
                Ok(ShotWake::Done(Ok(Some(results)))) => (DONE, results),
                Ok(ShotWake::Done(Ok(None))) => (CANCELLED, Vardict::new()),
                Ok(ShotWake::Done(Err(e))) => {
                    log(format_args!("screenshot portal error: {e:#}"));
                    (FAILED, Vardict::new())
                }
                Err(_) => (FAILED, Vardict::new()),
            };
            let _ = done_tx.send_blocking(reply);
        });

        let reply = done_rx.recv().await;
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle_str);
        let _ = conn
            .object_server()
            .remove::<ShotRequestObject, _>(handle_str.as_str())
            .await;
        reply.unwrap_or_else(|_| (FAILED, Vardict::new()))
    }
}

fn available_targets_for(stock_niri: bool) -> u32 {
    if stock_niri {
        // Stock niri does not say where a tiled window is, so none can be cut out.
        return TARGET_SCREEN | TARGET_AREA;
    }
    TARGET_SCREEN | TARGET_WINDOW | TARGET_AREA | TARGET_ACTIVE_WINDOW
}

#[interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl ScreenshotPortal {
    async fn screenshot(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> (u32, Vardict) {
        let (mode, now) = match screenshot_mode(&options) {
            Ok(m) => m,
            Err(e) => {
                log(format_args!("screenshot options error: {e:#}"));
                return (FAILED, Vardict::new());
            }
        };
        let owner = caller(&header).unwrap_or_default().to_string();
        self.run_capture(handle, (owner, named(app_id)), conn, mode, now, false)
            .await
    }

    async fn pick_color(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: Vardict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> (u32, Vardict) {
        let owner = caller(&header).unwrap_or_default().to_string();
        self.run_capture(
            handle,
            (owner, named(app_id)),
            conn,
            Mode::Colour,
            false,
            true,
        )
        .await
    }

    #[zbus(property)]
    async fn available_targets(&self) -> u32 {
        available_targets_for(crate::capture::on_niri())
    }

    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        3
    }
}

/// `lineside portal`. Runs until the bus goes away.
pub fn run() -> Result<i32> {
    let portal = Portal::default();
    let shots = ScreenshotPortal::default();
    let (conn, niri, departures) = zbus::block_on(async {
        let conn = zbus::connection::Builder::session()
            .method_timeout(CALL_WAIT)
            .serve_at(PATH, portal.clone())
            .serve_at(PATH, shots.clone())
            .build()
            .await?;
        // Before the name is ours, so before any cast can start.
        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .path_namespace(MUTTER_PATH)
            .build()?;
        let niri = MessageStream::for_match_rule(rule, &conn, None).await?;
        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender("org.freedesktop.DBus")
            .interface("org.freedesktop.DBus")
            .member("NameOwnerChanged")
            .arg(2, "")
            .build()?;
        let departures = MessageStream::for_match_rule(rule, &conn, None).await?;
        zbus::Result::Ok((conn, niri, departures))
    })
    .context("connecting to the session bus")?;

    {
        let (portal, shots, conn) = (portal.clone(), shots.clone(), conn.clone());
        crate::signals::when_told_to_quit(move || {
            shots.cancel_all();
            let handles = portal.lock().handles(|_| true);
            zbus::block_on(async {
                for handle in handles {
                    portal.end(&conn, &handle, true, true).await;
                }
                let _ = conn.flush().await;
            });
            std::process::exit(0);
        })?;
    }
    {
        let (portal, shots, conn) = (portal.clone(), shots.clone(), conn.clone());
        std::thread::spawn(move || {
            zbus::block_on(hear_departures(portal, shots, conn, departures))
        });
    }
    let flags = zbus::fdo::RequestNameFlags::DO_NOT_QUEUE;
    match zbus::block_on(conn.request_name_with_flags(NAME, flags)) {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) => {}
        Ok(_) | Err(zbus::Error::NameTaken) => bail!("another process already serves {NAME}"),
        Err(e) => return Err(e).with_context(|| format!("asking for {NAME}")),
    }
    log(format_args!("{} serves {NAME}", lineside_core::version()));
    zbus::block_on(hear_niri(portal, conn, niri));
    log("the session bus closed");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(list: Vec<(&str, Variant<'static>)>) -> Vardict {
        list.into_iter()
            .map(|(k, v)| (k.to_string(), owned(v).unwrap()))
            .collect()
    }

    fn screen(name: &str) -> Source {
        Source::Screen(name.into())
    }

    fn kitty() -> Source {
        Source::Window {
            id: "12".into(),
            class: "kitty".into(),
        }
    }

    #[test]
    fn reads_what_the_app_wants() {
        let w = Wanted::parse(&options(vec![]), "").unwrap();
        assert_eq!(w, Wanted::default());
        let saved = Saved {
            desk: "niri.1".into(),
            source: screen("DP-3"),
        };
        let all = options(vec![
            ("types", 3u32.into()),
            ("cursor_mode", 4u32.into()),
            ("multiple", true.into()),
            ("persist_mode", 2u32.into()),
            ("restore_data", saved.variant()),
        ]);
        let w = Wanted::parse(&all, "niri.2").unwrap();
        assert_eq!(
            w,
            Wanted {
                modes: vec![Mode::Monitor, Mode::Window],
                cursor: 4,
                multiple: true,
                persist: 2,
                restore: Some(screen("DP-3")),
            }
        );
        let one = |key, n: u32| Wanted::parse(&options(vec![(key, n.into())]), "");
        assert_eq!(one("types", 2).unwrap().modes, [Mode::Window]);
        // A virtual monitor alone, no type, two cursor modes at once.
        assert!(one("types", 4).is_err());
        assert!(one("types", 0).is_err());
        assert!(one("cursor_mode", 3).is_err());
        assert_eq!(one("persist_mode", 9).unwrap().persist, 2);
    }

    #[test]
    fn restore_data_is_ours_or_ignored() {
        let restored = |v: Variant<'static>, desk: &str| {
            Wanted::parse(&options(vec![("restore_data", v)]), desk)
                .unwrap()
                .restore
        };
        let saved = Saved {
            desk: "niri.1".into(),
            source: kitty(),
        };
        assert_eq!(saved.variant().value_signature().to_string(), "(suv)");
        assert_eq!(restored(saved.variant(), "niri.1"), Some(kitty()));
        // Window ids start over with the compositor.
        assert_eq!(restored(saved.variant(), "niri.2"), None);
        let nowhere = Saved {
            desk: String::new(),
            source: kitty(),
        };
        assert_eq!(restored(nowhere.variant(), ""), None);
        let json = || Variant::from(serde_json::to_string(&saved).unwrap());
        let gnome = Variant::from(("GNOME".to_string(), 1u32, json()));
        assert_eq!(restored(gnome, "niri.1"), None);
        let newer = Variant::from((VENDOR.to_string(), 2u32, json()));
        assert_eq!(restored(newer, "niri.1"), None);
        let odd = Variant::from((VENDOR.to_string(), 1u32, Variant::from("{")));
        assert_eq!(restored(odd, "niri.1"), None);
        assert_eq!(restored("token".into(), "niri.1"), None);
    }

    #[test]
    fn records_what_was_chosen() {
        let cursors = [
            (1, Some(0)),
            (2, Some(1)),
            (4, Some(2)),
            (0, None),
            (6, None),
        ];
        for (portal, mutter) in cursors {
            assert_eq!(mutter_cursor(portal), mutter, "{portal}");
        }
        let r = Record::new(&screen("DP-3"), CURSOR_EMBEDDED).unwrap();
        assert_eq!(
            r,
            Record::Monitor {
                connector: "DP-3".into(),
                cursor: 1
            }
        );
        assert_eq!(
            r.properties(),
            HashMap::from([("cursor-mode", Variant::U32(1))])
        );
        let r = Record::new(&kitty(), CURSOR_METADATA).unwrap();
        assert_eq!(r, Record::Window { id: 12, cursor: 2 });
        assert_eq!(r.properties()["window-id"], Variant::U64(12));
        let odd = Source::Window {
            id: "kitty".into(),
            class: String::new(),
        };
        assert!(Record::new(&odd, CURSOR_HIDDEN).is_err());
    }

    #[test]
    fn results_have_the_portals_types() {
        let mut c = Casting {
            node: 42,
            source: screen("DP-3"),
            position: None,
            size: None,
            mapping: None,
        };
        c.describe(&options(vec![
            ("position", (0i32, 10i32).into()),
            ("size", (2560i32, 1440i32).into()),
            ("mapping-id", "abc".into()),
        ]));
        assert_eq!(c.position, Some((0, 10)));
        assert_eq!(c.size, Some((2560, 1440)));
        assert_eq!(c.mapping.as_deref(), Some("abc"));
        let saved = Saved {
            desk: String::new(),
            source: c.source.clone(),
        };
        let r = c.results(2, Some(saved)).unwrap();
        assert_eq!(r["streams"].value_signature().to_string(), "a(ua{sv})");
        assert_eq!(r["restore_data"].value_signature().to_string(), "(suv)");
        assert_eq!(*r["persist_mode"], Variant::U32(2));

        // niri's stand-in size for a window is not passed on.
        c.source = kitty();
        (c.position, c.size) = (None, None);
        c.describe(&options(vec![
            ("position", (0i32, 0i32).into()),
            ("size", (1i32, 1i32).into()),
        ]));
        assert_eq!((c.position, c.size), (None, None));
        // Asked to be remembered and not, then never asked.
        let r = c.results(2, None).unwrap();
        assert_eq!(*r["persist_mode"], Variant::U32(0));
        assert!(!r.contains_key("restore_data"));
        assert_eq!(c.results(0, None).unwrap().len(), 1);
    }

    #[test]
    fn only_so_many_sessions_are_open() {
        let mut t = Table::default();
        for n in 0..MAX_SESSIONS {
            t.open(&format!("/s{n}"), ":1.5").unwrap();
        }
        assert!(t.open("/more", ":1.5").is_err());
        assert_eq!(t.0.len(), MAX_SESSIONS);
        assert_eq!(t.close("/s0"), Some(Left::default()));
        t.open("/more", ":1.5").unwrap();
    }

    #[test]
    fn each_cast_is_stopped_once() {
        let mutter = Mutter {
            bus: ":1.9".into(),
            path: "/s/u1".into(),
        };
        let me = Some(":1.5");
        let begin = |t: &mut Table| {
            let (tx, rx) = mpsc::channel();
            t.open("/a", ":1.5").unwrap();
            assert!(t.select("/a", me, Wanted::default()));
            assert!(t.start("/a", me, tx).is_some());
            rx
        };

        // Closed while it starts, before niri's session is known: the start
        // is told, and is the one to stop what it then made.
        let mut t = Table::default();
        let rx = begin(&mut t);
        assert_eq!(t.close("/a"), Some(Left::default()));
        assert!(matches!(rx.try_recv(), Ok(Wake::Gone)));
        assert!(!t.casting("/a", &mutter));
        assert!(!t.live("/a"));
        assert_eq!(t.failed("/a"), None);

        // Closed after that: the closer stops it, and only once.
        let rx = begin(&mut t);
        assert!(t.open("/a", ":1.6").is_err(), "a handle is one session");
        assert!(t.casting("/a", &mutter));
        t.stream("/a", "/t/u1");
        t.added(":1.8", "/t/u1", 1);
        t.added(":1.9", "/t/u2", 2);
        t.added(":1.9", "/t/u1", 3);
        assert!(matches!(rx.try_recv(), Ok(Wake::Added(3))));
        assert!(t.live("/a"));
        let (tx, _rx) = mpsc::channel();
        assert!(t.start("/a", me, tx).is_none(), "a session starts once");
        assert!(!t.select("/a", me, Wanted::default()));
        assert_eq!(t.cast_by(":1.9", Some("/s/u1")), ["/a"]);
        assert_eq!(t.cast_by(":1.9", None), ["/a"]);
        assert!(t.cast_by(":1.9", Some("/s/u2")).is_empty());
        assert_eq!(t.owned_by(":1.5"), ["/a"]);
        assert!(t.owned_by(":1.6").is_empty());
        let left = Left {
            mutter: Some(mutter.clone()),
            share_token: None,
        };
        assert_eq!(t.close("/a"), Some(left));
        assert_eq!(t.close("/a"), None);

        // Cancelled or timed out: the start stops it, and the close that
        // follows has nothing left to stop.
        let _rx = begin(&mut t);
        t.casting("/a", &mutter);
        assert_eq!(t.failed("/a"), Some(mutter));
        assert_eq!(t.close("/a"), Some(Left::default()));
    }

    #[test]
    fn each_pick_is_ended_once() {
        let mut t = Table::default();
        assert!(!t.asking("/a", "1"), "closed before it asked");

        // Closed while it asks: the closer gets the token, the start none.
        t.open("/a", ":1.5").unwrap();
        assert!(t.asking("/a", "1"));
        assert_eq!(t.close("/a").unwrap().share_token.as_deref(), Some("1"));
        assert_eq!(t.asked("/a"), None);

        // Answered or cancelled: the closer has nothing to end.
        t.open("/a", ":1.5").unwrap();
        assert!(t.asking("/a", "2"));
        assert_eq!(t.asked("/a").as_deref(), Some("2"));
        assert_eq!(t.close("/a"), Some(Left::default()));
    }

    #[test]
    fn desk_prefers_non_empty_roadbed_socket() {
        assert_eq!(
            desk_from(Some("rb.sock".into()), Some("niri.sock".into())),
            "rb.sock"
        );
        assert_eq!(
            desk_from(Some(String::new()), Some("niri.sock".into())),
            "niri.sock"
        );
        assert_eq!(desk_from(None, Some("niri.sock".into())), "niri.sock");
        assert_eq!(desk_from(Some(String::new()), Some(String::new())), "");
        assert_eq!(desk_from(None, None), "");
    }

    #[test]
    fn available_targets_unlocks_windows_on_roadbed() {
        use bar_anchor::Compositor;
        let all = TARGET_SCREEN | TARGET_WINDOW | TARGET_AREA | TARGET_ACTIVE_WINDOW;
        assert_eq!(
            available_targets_for(crate::capture::is_stock_niri(Some(Compositor::Niri))),
            TARGET_SCREEN | TARGET_AREA
        );
        for kind in [
            Some(Compositor::Roadbed),
            Some(Compositor::Hyprland),
            Some(Compositor::Sway),
            None,
        ] {
            assert_eq!(
                available_targets_for(crate::capture::is_stock_niri(kind)),
                all,
                "{kind:?}"
            );
        }
    }
}
