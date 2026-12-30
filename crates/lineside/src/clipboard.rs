//! Native Wayland clipboard owner running on a background thread inside
//! `lineside daemon`.
//!
//! Prefers `ext-data-control-v1` and falls back to `zwlr-data-control-v1` v2.
//! Incoming `send` requests are served on short-lived non-blocking threads
//! with a timeout so a hung reader cannot stall the Wayland event loop.

use anyhow::{Result, anyhow, bail};
use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{wl_callback, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
    ext_data_control_source_v1,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1, zwlr_data_control_manager_v1, zwlr_data_control_offer_v1,
    zwlr_data_control_source_v1,
};

const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_WRITERS: usize = 16;
const SET_WAIT: Duration = Duration::from_secs(2);
/// Offered with everything the daemon copies, so it knows its own offers
/// from another app's when the compositor announces them.
const OWN_MIME: &str = "application/x-lineside";
/// How old a clipboard left by the last daemon may be: a restart takes
/// about two seconds, and one that was stopped is not to surprise you later.
const LEFT_FRESH: Duration = Duration::from_secs(60);

/// One clipboard payload owned by the daemon.
pub struct CopyItem {
    pub mime: String,
    pub data: Vec<u8>,
}

/// A payload by its source's number: its mime type and its bytes.
type Owned = (u64, String, Arc<Vec<u8>>);

/// What the clipboard thread tells the rest of the daemon.
#[derive(Default)]
struct Seen {
    /// Copies made by other apps since the daemon started.
    others: AtomicU64,
    /// What the daemon has on the clipboard now.
    own: Mutex<Option<Owned>>,
}

impl Seen {
    fn own(&self) -> std::sync::MutexGuard<'_, Option<Owned>> {
        self.own.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Writes a payload where the next daemon looks: its mime type on the first
/// line, then the bytes.
fn write_left(dir: &Path, mime: &str, data: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    lineside_core::paths::private_dir(dir)?;
    let part = dir.join(".left.part");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&part)?;
    f.write_all(mime.as_bytes())?;
    f.write_all(b"\n")?;
    f.write_all(data)?;
    std::fs::rename(&part, dir.join("left"))?;
    Ok(())
}

/// Takes what [`write_left`] wrote, once, unless it is old.
fn take_left(dir: &Path) -> Option<CopyItem> {
    let file = dir.join("left");
    let age = std::fs::metadata(&file).ok()?.modified().ok()?.elapsed();
    let bytes = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    let bytes = bytes.ok().filter(|_| age.is_ok_and(|a| a < LEFT_FRESH))?;
    let at = bytes.iter().position(|b| *b == b'\n')?;
    Some(CopyItem {
        mime: String::from_utf8(bytes[..at].to_vec()).ok()?,
        data: bytes[at + 1..].to_vec(),
    })
}

enum Cmd {
    Set {
        item: CopyItem,
        deadline: Instant,
        reply: mpsc::SyncSender<Result<()>>,
    },
}

/// Clonable handle to the daemon's persistent Wayland clipboard owner thread.
#[derive(Clone)]
pub struct Clipboard {
    tx: mpsc::SyncSender<Cmd>,
    wake: Arc<OwnedFd>,
    seen: Arc<Seen>,
}

impl Clipboard {
    /// Starts the background clipboard-owner thread. It puts back what the
    /// last daemon left in `left`, unless something else was copied since.
    pub fn start(left: PathBuf) -> Clipboard {
        let (tx, rx) = mpsc::sync_channel::<Cmd>(16);
        let wake = make_eventfd().expect("eventfd");
        let wake_thread = wake.clone();
        let seen = Arc::new(Seen::default());
        let told = seen.clone();
        std::thread::Builder::new()
            .name("lineside-clipboard".into())
            .spawn(move || run_loop(rx, wake_thread, told, left))
            .expect("spawn clipboard thread");
        Clipboard { tx, wake, seen }
    }

    /// How many copies other apps have made so far.
    pub fn others(&self) -> u64 {
        self.seen.others.load(Ordering::Acquire)
    }

    /// Leaves what the daemon has on the clipboard in `dir` for the next
    /// one: Wayland forgets a copy when its owner exits.
    pub fn leave(&self, dir: &Path) {
        if let Some((_, mime, data)) = self.seen.own().take()
            && let Err(e) = write_left(dir, &mime, &data)
        {
            eprintln!("lineside: keeping the clipboard: {e:#}");
        }
    }

    /// Replaces the current Wayland selection with `item`.
    pub fn set(&self, item: CopyItem) -> Result<()> {
        let deadline = Instant::now() + SET_WAIT;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .try_send(Cmd::Set {
                item,
                deadline,
                reply: reply_tx,
            })
            .map_err(|_| anyhow!("clipboard thread is busy or stopped"))?;
        signal_eventfd(&self.wake);
        reply_rx
            .recv_timeout(SET_WAIT)
            .map_err(|_| anyhow!("clipboard owner did not respond in time"))?
    }
}

fn roundtrip_deadline<T>(
    conn: &Connection,
    queue: &mut EventQueue<T>,
    state: &mut T,
    qh: &QueueHandle<T>,
    deadline: Instant,
) -> Result<()>
where
    T: Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> + 'static,
{
    let done = Arc::new(AtomicBool::new(false));
    let _cb = conn.display().sync(qh, Arc::clone(&done));
    queue
        .dispatch_pending(state)
        .map_err(|e| anyhow!("Wayland dispatch failed: {e}"))?;
    while !done.load(Ordering::Acquire) {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            bail!("Wayland clipboard timed out");
        }
        let need_flush = match conn.flush() {
            Ok(()) => false,
            Err(WaylandError::Io(io)) if io.kind() == std::io::ErrorKind::WouldBlock => true,
            Err(e) => return Err(anyhow!("Wayland flush failed: {e}")),
        };
        let Some(guard) = queue.prepare_read() else {
            queue
                .dispatch_pending(state)
                .map_err(|e| anyhow!("Wayland dispatch failed: {e}"))?;
            continue;
        };
        let mut pfd = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: if need_flush {
                libc::POLLIN | libc::POLLOUT
            } else {
                libc::POLLIN
            },
            revents: 0,
        };
        let wait_ms = rem.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        // SAFETY: polling one valid pollfd owned for the duration of the call.
        let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if rc < 0 {
            drop(guard);
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            bail!("Wayland poll failed: {err}");
        }
        if rc == 0 {
            drop(guard);
            bail!("Wayland clipboard timed out");
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
            && (pfd.revents & libc::POLLIN) == 0
        {
            drop(guard);
            bail!("Wayland connection closed");
        }
        if (pfd.revents & libc::POLLIN) != 0 {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(io)) if io.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(anyhow!("Wayland read failed: {e}")),
            }
        } else {
            drop(guard);
        }
        if (pfd.revents & libc::POLLOUT) != 0
            && let Err(e) = conn.flush()
            && !matches!(&e, WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
        {
            return Err(anyhow!("Wayland flush failed: {e}"));
        }
        queue
            .dispatch_pending(state)
            .map_err(|e| anyhow!("Wayland dispatch failed: {e}"))?;
    }
    Ok(())
}

/// Reports which Wayland data-control protocol the compositor advertises, if any.
pub fn protocol() -> Option<&'static str> {
    let conn = Connection::connect_to_env().ok()?;
    let mut queue = conn.new_event_queue::<ProbeState>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut state = ProbeState::default();
    roundtrip_deadline(
        &conn,
        &mut queue,
        &mut state,
        &qh,
        Instant::now() + SET_WAIT,
    )
    .ok()?;
    let has_seat = state.globals.iter().any(|(_, i, _)| i == "wl_seat");
    if !has_seat {
        return None;
    }
    if state
        .globals
        .iter()
        .any(|(_, i, _)| i == "ext_data_control_manager_v1")
    {
        Some("ext-data-control-v1")
    } else if state
        .globals
        .iter()
        .any(|(_, i, _)| i == "zwlr_data_control_manager_v1")
    {
        Some("zwlr-data-control-v1")
    } else {
        None
    }
}

#[derive(Default)]
struct ProbeState {
    globals: Vec<(u32, String, u32)>,
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for ProbeState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_callback::WlCallback,
        event: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            done.store(true, Ordering::Release);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

fn make_eventfd() -> std::io::Result<Arc<OwnedFd>> {
    // SAFETY: eventfd with CLOEXEC | NONBLOCK returns a new fd or -1.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is uniquely owned.
    Ok(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
}

fn signal_eventfd(fd: &OwnedFd) {
    let one: u64 = 1;
    // SAFETY: writes an 8-byte counter increment to our eventfd.
    unsafe {
        libc::write(fd.as_raw_fd(), (&raw const one).cast(), 8);
    }
}

fn drain_eventfd(fd: &OwnedFd) {
    let mut buf: u64 = 0;
    // SAFETY: non-blocking read of 8 bytes from our eventfd.
    unsafe {
        libc::read(fd.as_raw_fd(), (&raw mut buf).cast(), 8);
    }
}

fn offered_mimes(mime: &str) -> Vec<&str> {
    if mime == "text/plain" {
        vec!["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
    } else {
        vec![mime]
    }
}

fn spawn_writer(fd: OwnedFd, data: Arc<Vec<u8>>, active: Arc<AtomicUsize>) {
    if active.fetch_add(1, Ordering::AcqRel) >= MAX_WRITERS {
        active.fetch_sub(1, Ordering::Release);
        return;
    }
    std::thread::spawn(move || {
        struct Guard(Arc<AtomicUsize>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Release);
            }
        }
        let _guard = Guard(active);
        let raw = fd.as_raw_fd();
        // SAFETY: setting O_NONBLOCK on a pipe fd owned exclusively by this thread.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if flags >= 0 {
            unsafe {
                libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        let mut deadline = Instant::now() + SEND_TIMEOUT;
        let mut off = 0usize;
        while off < data.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let chunk = &data[off..];
            // SAFETY: writing valid slice bytes to our owned fd.
            let n = unsafe { libc::write(raw, chunk.as_ptr().cast(), chunk.len()) };
            if n > 0 {
                off += n as usize;
                // Reset idle timeout whenever forward progress is made.
                deadline = Instant::now() + SEND_TIMEOUT;
                continue;
            }
            if n == 0 {
                break;
            }
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                continue;
            }
            if err != libc::EAGAIN && err != libc::EWOULDBLOCK {
                break;
            }
            let timeout_ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd {
                fd: raw,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: polling a single valid pollfd entry.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc <= 0 || (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                break;
            }
        }
        drop(fd);
    });
}

enum Backend {
    Ext {
        mgr: ext_data_control_manager_v1::ExtDataControlManagerV1,
        dev: ext_data_control_device_v1::ExtDataControlDeviceV1,
    },
    Wlr {
        mgr: zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        dev: zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    },
}

struct Session {
    conn: Connection,
    queue: EventQueue<State>,
    backend: Backend,
    state: State,
}

struct State {
    globals: Vec<(u32, String, u32)>,
    next_id: u64,
    payloads: HashMap<u64, Arc<Vec<u8>>>,
    writers: Arc<AtomicUsize>,
    finished: bool,
    seen: Arc<Seen>,
    /// The selection the compositor announces on connecting is not news.
    settled: bool,
    /// Nothing is on the clipboard.
    empty: bool,
}

/// Whether an offer is one of the daemon's own.
type Own = Arc<AtomicBool>;

impl State {
    fn new(seen: Arc<Seen>) -> Self {
        Self {
            seen,
            settled: false,
            empty: true,
            globals: Vec::new(),
            next_id: 1,
            payloads: HashMap::new(),
            writers: Arc::new(AtomicUsize::new(0)),
            finished: false,
        }
    }

    fn send(&self, id: u64, fd: OwnedFd) {
        if let Some(data) = self.payloads.get(&id).cloned() {
            spawn_writer(fd, data, self.writers.clone());
        }
    }

    fn cancel(&mut self, id: u64) {
        self.payloads.remove(&id);
        let mut own = self.seen.own();
        if own.as_ref().is_some_and(|(o, ..)| *o == id) {
            *own = None;
        }
    }

    fn selected(&mut self, offer: Option<bool>) {
        self.empty = offer.is_none();
        if self.settled && offer == Some(false) {
            self.seen.others.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_callback::WlCallback,
        event: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            done.store(true, Ordering::Release);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &wl_seat::WlSeat,
        _event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_data_control_manager_v1::ExtDataControlManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ext_data_control_manager_v1::ExtDataControlManagerV1,
        _event: ext_data_control_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_data_control_offer_v1::ExtDataControlOfferV1, Own> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ext_data_control_offer_v1::ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        own: &Own,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event
            && mime_type == OWN_MIME
        {
            own.store(true, Ordering::Release);
        }
    }
}

impl Dispatch<ext_data_control_device_v1::ExtDataControlDeviceV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &ext_data_control_device_v1::ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::Selection { id } => {
                state.selected(id.as_ref().map(|offer| {
                    offer
                        .data::<Own>()
                        .is_some_and(|own| own.load(Ordering::Acquire))
                }));
                if let Some(offer) = id {
                    offer.destroy();
                }
            }
            ext_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                offer.destroy();
            }
            ext_data_control_device_v1::Event::Finished => {
                state.finished = true;
            }
            _ => {}
        }
    }

    event_created_child!(
        State,
        ext_data_control_device_v1::ExtDataControlDeviceV1,
        [
            ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE =>
                (ext_data_control_offer_v1::ExtDataControlOfferV1, Own::default()),
        ]
    );
}

impl Dispatch<ext_data_control_source_v1::ExtDataControlSourceV1, u64> for State {
    fn event(
        state: &mut Self,
        proxy: &ext_data_control_source_v1::ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        id: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { fd, .. } => {
                state.send(*id, fd);
            }
            ext_data_control_source_v1::Event::Cancelled => {
                state.cancel(*id);
                proxy.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<zwlr_data_control_manager_v1::ZwlrDataControlManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        _event: zwlr_data_control_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, Own> for State {
    fn event(
        _state: &mut Self,
        _proxy: &zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        own: &Own,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event
            && mime_type == OWN_MIME
        {
            own.store(true, Ordering::Release);
        }
    }
}

impl Dispatch<zwlr_data_control_device_v1::ZwlrDataControlDeviceV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::Selection { id } => {
                state.selected(id.as_ref().map(|offer| {
                    offer
                        .data::<Own>()
                        .is_some_and(|own| own.load(Ordering::Acquire))
                }));
                if let Some(offer) = id {
                    offer.destroy();
                }
            }
            zwlr_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                offer.destroy();
            }
            zwlr_data_control_device_v1::Event::Finished => {
                state.finished = true;
            }
            _ => {}
        }
    }

    event_created_child!(
        State,
        zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        [
            zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE =>
                (zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, Own::default()),
        ]
    );
}

impl Dispatch<zwlr_data_control_source_v1::ZwlrDataControlSourceV1, u64> for State {
    fn event(
        state: &mut Self,
        proxy: &zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        id: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                state.send(*id, fd);
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                state.cancel(*id);
                proxy.destroy();
            }
            _ => {}
        }
    }
}

impl Session {
    fn connect(seen: &Arc<Seen>) -> Result<Session> {
        let deadline = Instant::now() + SET_WAIT;
        let conn = Connection::connect_to_env()
            .map_err(|e| anyhow!("cannot connect to Wayland display: {e}"))?;
        let mut queue = conn.new_event_queue::<State>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = State::new(seen.clone());
        roundtrip_deadline(&conn, &mut queue, &mut state, &qh, deadline)
            .map_err(|e| anyhow!("cannot initialize Wayland registry: {e}"))?;
        let (seat_name, _, seat_ver) = state
            .globals
            .iter()
            .find(|(_, i, _)| i == "wl_seat")
            .cloned()
            .ok_or_else(|| anyhow!("compositor advertises no wl_seat"))?;
        let seat: wl_seat::WlSeat = registry.bind(seat_name, seat_ver.min(9), &qh, ());
        let backend = if let Some((name, _, ver)) = state
            .globals
            .iter()
            .find(|(_, i, _)| i == "ext_data_control_manager_v1")
            .cloned()
        {
            let mgr: ext_data_control_manager_v1::ExtDataControlManagerV1 =
                registry.bind(name, ver.min(1), &qh, ());
            let dev = mgr.get_data_device(&seat, &qh, ());
            Backend::Ext { mgr, dev }
        } else if let Some((name, _, ver)) = state
            .globals
            .iter()
            .find(|(_, i, _)| i == "zwlr_data_control_manager_v1")
            .cloned()
        {
            let mgr: zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 =
                registry.bind(name, ver.min(2), &qh, ());
            let dev = mgr.get_data_device(&seat, &qh, ());
            Backend::Wlr { mgr, dev }
        } else {
            bail!("compositor advertises neither ext-data-control-v1 nor zwlr-data-control-v1");
        };
        roundtrip_deadline(&conn, &mut queue, &mut state, &qh, deadline)
            .map_err(|e| anyhow!("Wayland clipboard roundtrip failed: {e}"))?;
        if state.finished {
            bail!("Wayland data-control device finished immediately");
        }
        state.settled = true;
        Ok(Session {
            conn,
            queue,
            backend,
            state,
        })
    }

    fn set_selection(&mut self, item: CopyItem) -> Result<()> {
        let id = self.state.next_id;
        self.state.next_id = self.state.next_id.wrapping_add(1);
        let data = Arc::new(item.data);
        self.state.payloads.insert(id, data.clone());
        let qh = self.queue.handle();
        let mut mimes = offered_mimes(&item.mime);
        mimes.push(OWN_MIME);
        match &self.backend {
            Backend::Ext { mgr, dev } => {
                let source = mgr.create_data_source(&qh, id);
                for mime in mimes {
                    source.offer(mime.to_string());
                }
                dev.set_selection(Some(&source));
            }
            Backend::Wlr { mgr, dev } => {
                let source = mgr.create_data_source(&qh, id);
                for mime in mimes {
                    source.offer(mime.to_string());
                }
                dev.set_selection(Some(&source));
            }
        }
        if let Err(e) = self.conn.flush()
            && !matches!(&e, WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
        {
            self.state.cancel(id);
            return Err(anyhow!("Wayland clipboard flush failed: {e}"));
        }
        *self.state.seen.own() = Some((id, item.mime, data));
        Ok(())
    }
}

fn handle_cmd(session: &mut Option<Session>, cmd: Cmd, seen: &Arc<Seen>) {
    let Cmd::Set {
        item,
        deadline,
        reply,
    } = cmd;
    if Instant::now() >= deadline {
        let _ = reply.send(Err(anyhow!("clipboard request expired")));
        return;
    }
    if session.is_none() {
        match Session::connect(seen) {
            Ok(s) => *session = Some(s),
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        }
    }
    let res = session.as_mut().expect("connected").set_selection(item);
    if res.is_err() {
        *session = None;
    }
    let _ = reply.send(res);
}

fn run_loop(rx: mpsc::Receiver<Cmd>, wake: Arc<OwnedFd>, seen: Arc<Seen>, left: PathBuf) {
    let mut session = if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        Session::connect(&seen).ok()
    } else {
        None
    };
    if let Some(item) = take_left(&left)
        && let Some(s) = session.as_mut().filter(|s| s.state.empty)
        && let Err(e) = s.set_selection(item)
    {
        eprintln!("lineside: putting the clipboard back: {e:#}");
        session = None;
    }

    loop {
        if session.is_none() {
            let Ok(cmd) = rx.recv() else {
                return;
            };
            drain_eventfd(&wake);
            handle_cmd(&mut session, cmd, &seen);
            continue;
        }

        let drop_session = {
            let s = session.as_mut().expect("session present");
            let flush_res = s.conn.flush();
            let need_flush = matches!(
                &flush_res,
                Err(WaylandError::Io(io)) if io.kind() == std::io::ErrorKind::WouldBlock
            );
            let flush_err = flush_res.is_err() && !need_flush;
            if s.queue.dispatch_pending(&mut s.state).is_err() || s.state.finished || flush_err {
                true
            } else if let Some(guard) = s.queue.prepare_read() {
                let wl_fd = guard.connection_fd().as_raw_fd();
                let mut fds = [
                    libc::pollfd {
                        fd: wl_fd,
                        events: if need_flush {
                            libc::POLLIN | libc::POLLOUT
                        } else {
                            libc::POLLIN
                        },
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: polling two valid fds owned for the duration of the call.
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if rc < 0 {
                    drop(guard);
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    err != libc::EINTR
                } else {
                    let wl_ready =
                        (fds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0;
                    let mut dropped = if wl_ready {
                        match guard.read() {
                            Ok(_) => {
                                s.queue.dispatch_pending(&mut s.state).is_err() || s.state.finished
                            }
                            Err(WaylandError::Io(io))
                                if io.kind() == std::io::ErrorKind::WouldBlock =>
                            {
                                false
                            }
                            Err(_) => true,
                        }
                    } else {
                        drop(guard);
                        false
                    };
                    if !dropped && (fds[0].revents & libc::POLLOUT) != 0 {
                        dropped = matches!(s.conn.flush(), Err(e) if !matches!(&e, WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock));
                    }
                    dropped
                }
            } else {
                s.queue.dispatch_pending(&mut s.state).is_err() || s.state.finished
            }
        };

        if drop_session {
            session = None;
        }

        drain_eventfd(&wake);
        loop {
            match rx.try_recv() {
                Ok(cmd) => handle_cmd(&mut session, cmd, &seen),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_plain_offers_charset_and_utf8_string() {
        assert_eq!(
            offered_mimes("text/plain"),
            vec!["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
        );
        assert_eq!(offered_mimes("image/png"), vec!["image/png"]);
    }

    #[test]
    fn what_a_daemon_leaves_is_taken_once_and_only_fresh() {
        let d = std::env::temp_dir().join(format!("lineside-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(take_left(&d).is_none());
        write_left(&d, "image/png", b"\x89PNG\nrest").unwrap();
        let item = take_left(&d).unwrap();
        assert_eq!(
            (item.mime.as_str(), &item.data[..]),
            ("image/png", &b"\x89PNG\nrest"[..])
        );
        assert!(take_left(&d).is_none(), "only once");
        write_left(&d, "text/plain", b"old").unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(d.join("left"))
            .unwrap();
        f.set_modified(std::time::SystemTime::now() - 2 * LEFT_FRESH)
            .unwrap();
        assert!(take_left(&d).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
