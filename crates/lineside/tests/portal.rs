//! `lineside portal` over D-Bus, end to end: each test starts a private
//! `dbus-daemon` (it knows no services, so nothing can be activated), a
//! stand-in for niri's `org.gnome.Mutter.ScreenCast` on it, the real daemon
//! with a made-up desk and the real portal, and plays xdg-desktop-portal
//! and the board. Nothing here touches the desktop's bus or its screen.

#![cfg(target_os = "linux")]

use lineside_core::geom::Rect;
use lineside_core::pick::{Mode, Selection};
use lineside_core::protocol::{Event, PickSpec, Reply, Request, SubKind};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use zbus::object_server::SignalEmitter;
use zbus::{Connection, ObjectServer, OwnedObjectPath, OwnedVariant, Variant, interface};

const NAME: &str = "org.freedesktop.impl.portal.desktop.lineside";
const PATH: &str = "/org/freedesktop/portal/desktop";
const CAST: &str = "org.freedesktop.impl.portal.ScreenCast";
const SESSION: &str = "org.freedesktop.impl.portal.Session";
const REQUEST: &str = "org.freedesktop.impl.portal.Request";
const WAIT: Duration = Duration::from_secs(10);

const DESK: &str = r#"{
 "monitors": [
  {"name":"LEFT","x":0,"y":0,"width":200,"height":100,"focused":false,"activeWorkspace":{"id":1,"name":"1"}},
  {"name":"RIGHT","x":200,"y":0,"width":200,"height":100,"focused":true,"activeWorkspace":{"id":2,"name":"2"}}
 ],
 "clients": [
  {"address":"16","mapped":true,"at":[210,10],"size":[180,80],"workspace":{"id":2,"name":"2"},"class":"kitty","title":"make test"}
 ]
}"#;

type Vardict = HashMap<String, OwnedVariant>;

// niri, played

/// What niri was asked, and how it behaves.
#[derive(Clone, Default)]
struct Niri {
    log: Arc<Mutex<Vec<String>>>,
    /// Never has a stream ready.
    silent: bool,
}

impl Niri {
    fn say(&self, what: String) {
        self.log.lock().unwrap().push(what);
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn count(&self, what: &str) -> usize {
        self.log().iter().filter(|l| *l == what).count()
    }
}

fn props(p: &Vardict) -> String {
    let mut all: Vec<String> = p
        .iter()
        .map(|(k, v)| match &**v {
            Variant::U32(n) => format!("{k}=u{n}"),
            Variant::U64(n) => format!("{k}=t{n}"),
            v => format!("{k}={v:?}"),
        })
        .collect();
    all.sort();
    all.join(" ")
}

struct NiriCast(Niri);

#[interface(name = "org.gnome.Mutter.ScreenCast")]
impl NiriCast {
    async fn create_session(
        &self,
        _properties: Vardict,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> OwnedObjectPath {
        let n = self
            .0
            .log()
            .iter()
            .filter(|l| l.starts_with("create"))
            .count();
        self.0.say(format!("create {n}"));
        let path = format!("/org/gnome/Mutter/ScreenCast/Session/u{n}");
        let session = NiriSession {
            niri: self.0.clone(),
            stream: format!("/org/gnome/Mutter/ScreenCast/Stream/u{n}"),
        };
        server.at(path.as_str(), session).await.unwrap();
        OwnedObjectPath::try_from(path).unwrap()
    }
}

struct NiriSession {
    niri: Niri,
    stream: String,
}

impl NiriSession {
    async fn record(&self, server: &ObjectServer) -> OwnedObjectPath {
        server.at(self.stream.as_str(), NiriStream).await.unwrap();
        OwnedObjectPath::try_from(self.stream.clone()).unwrap()
    }
}

#[interface(name = "org.gnome.Mutter.ScreenCast.Session")]
impl NiriSession {
    async fn record_monitor(
        &self,
        connector: String,
        properties: Vardict,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> OwnedObjectPath {
        self.niri
            .say(format!("monitor {connector} {}", props(&properties)));
        self.record(server).await
    }

    async fn record_window(
        &self,
        properties: Vardict,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> OwnedObjectPath {
        self.niri.say(format!("window {}", props(&properties)));
        self.record(server).await
    }

    /// The node is announced before this returns: the earliest it can be.
    async fn start(&self, #[zbus(connection)] conn: &Connection) {
        self.niri.say("start".into());
        if !self.niri.silent {
            let stream = SignalEmitter::new(conn, self.stream.as_str()).unwrap();
            NiriStream::pipe_wire_stream_added(&stream, 77)
                .await
                .unwrap();
        }
    }

    async fn stop(&self, #[zbus(signal_emitter)] me: SignalEmitter<'_>) {
        self.niri.say("stop".into());
        NiriSession::closed(&me).await.unwrap();
    }

    #[zbus(signal)]
    async fn closed(me: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct NiriStream;

#[interface(name = "org.gnome.Mutter.ScreenCast.Stream")]
impl NiriStream {
    #[zbus(signal)]
    async fn pipe_wire_stream_added(me: &SignalEmitter<'_>, node: u32) -> zbus::Result<()>;

    #[zbus(property)]
    async fn parameters(&self) -> HashMap<String, OwnedVariant> {
        let pair = |a: i32, b: i32| OwnedVariant::try_from(Variant::from((a, b))).unwrap();
        HashMap::from([
            ("position".into(), pair(0, 0)),
            ("size".into(), pair(200, 100)),
        ])
    }
}

// The rig

struct Rig {
    dir: PathBuf,
    address: String,
    bus: Child,
    daemon: Child,
    portal: Child,
    niri: Niri,
    _niri_conn: Connection,
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(start.elapsed() < WAIT, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn connect(address: &str) -> Connection {
    zbus::block_on(async { zbus::connection::Builder::address(address).build().await }).unwrap()
}

fn start_bus(dir: &std::path::Path) -> (Child, String) {
    let conf = dir.join("bus.conf");
    std::fs::write(
        &conf,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            dir.display()
        ),
    )
    .unwrap();
    let mut bus = Command::new("dbus-daemon")
        .arg(format!("--config-file={}", conf.display()))
        .args(["--nofork", "--nopidfile", "--print-address=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("dbus-daemon is needed for these tests");
    let mut line = String::new();
    BufReader::new(bus.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (bus, line.trim().to_string())
}

impl Rig {
    fn new(name: &str, config: &str, silent: bool) -> Rig {
        // Not under target/: a Unix socket's path must be short.
        let dir = std::env::temp_dir().join(format!("lineside-p-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["bin", "config", "xdg", "shots"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        {
            use std::os::unix::fs::PermissionsExt;
            let grim = dir.join("bin/grim");
            std::fs::write(
                &grim,
                "#!/bin/sh\nout=\"$3\"\n{ printf 'P6\\n400 100\\n255\\n'; i=0; while [ $i -lt 100 ]; do head -c 600 /dev/zero; head -c 600 /dev/zero | tr '\\0' '\\200'; i=$((i+1)); done; } > \"$out\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&grim, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(dir.join("config/config.toml"), config).unwrap();
        std::fs::write(dir.join("desk.json"), DESK).unwrap();
        let (bus, address) = start_bus(&dir);
        let niri = Niri {
            silent,
            ..Default::default()
        };
        let niri_conn = zbus::block_on(async {
            zbus::connection::Builder::address(address.as_str())
                .serve_at("/org/gnome/Mutter/ScreenCast", NiriCast(niri.clone()))
                .name("org.gnome.Mutter.ScreenCast")
                .build()
                .await
        })
        .unwrap();
        let path_env = format!(
            "{}:{}",
            dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let spawn = |what: &str| {
            Command::new(env!("CARGO_BIN_EXE_lineside"))
                .arg(what)
                .env("PATH", &path_env)
                .env("HOME", &dir)
                .env("LINESIDE_CONFIG_DIR", dir.join("config"))
                .env("LINESIDE_STATE_DIR", dir.join("state"))
                .env("LINESIDE_CACHE_DIR", dir.join("cache"))
                .env("LINESIDE_RUNTIME_DIR", dir.join("run"))
                .env("LINESIDE_SHOTS_DIR", dir.join("shots"))
                .env("LINESIDE_SHIM_DIR", dir.join("shim"))
                .env("LINESIDE_DESK", dir.join("desk.json"))
                .env("LINESIDE_NO_BOARD", "1")
                .env("XDG_RUNTIME_DIR", dir.join("xdg"))
                .env("XDG_DATA_HOME", dir.join("data"))
                .env("DBUS_SESSION_BUS_ADDRESS", &address)
                .env("NIRI_SOCKET", dir.join("no-niri.sock"))
                .env_remove("ROADBED_SOCKET")
                .env_remove("ROADBED_SHELL_SOCKET")
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
                .env_remove("SWAYSOCK")
                .env_remove("LAYOVER_RUNTIME_DIR")
                .env_remove("BROKER_HOME")
                .env_remove("LINESIDE_BROKER_SOCK")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        };
        let daemon = spawn("daemon");
        let portal = spawn("portal");
        let rig = Rig {
            dir,
            address,
            bus,
            daemon,
            portal,
            niri,
            _niri_conn: niri_conn,
        };
        until("the daemon", || UnixStream::connect(rig.socket()).ok());
        let conn = connect(&rig.address);
        until("the portal's name", || {
            let m = zbus::block_on(conn.call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(NAME,),
            ))
            .unwrap();
            m.body().deserialize::<bool>().unwrap().then_some(())
        });
        rig
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("run/lineside.sock")
    }

    fn request(&self, req: &Request) -> Reply {
        let mut s = UnixStream::connect(self.socket()).unwrap();
        s.set_read_timeout(Some(WAIT)).unwrap();
        writeln!(s, "{}", serde_json::to_string(req).unwrap()).unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn picking(&self) -> bool {
        self.request(&Request::Snapshot).snapshot.unwrap().picking
    }

    /// Connects as the board: every event the daemon sends it.
    fn board(&self) -> mpsc::Receiver<Event> {
        let mut s = UnixStream::connect(self.socket()).unwrap();
        s.write_all(lineside_core::protocol::subscribe_line(SubKind::Board).as_bytes())
            .unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                if let Ok(e) = serde_json::from_str::<Event>(&line)
                    && tx.send(e).is_err()
                {
                    return;
                }
            }
        });
        rx
    }

    fn frontend(&self) -> Frontend {
        Frontend(connect(&self.address))
    }

    fn stopped(&self, times: usize) {
        until("niri to be told to stop", || {
            (self.niri.count("stop") >= times).then_some(())
        });
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(self.niri.count("stop"), times, "{:?}", self.niri.log());
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for c in [&mut self.portal, &mut self.daemon, &mut self.bus] {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// xdg-desktop-portal, played.
#[derive(Clone)]
struct Frontend(Connection);

fn session(n: u32) -> String {
    format!("{PATH}/session/1_1/s{n}")
}

fn handle(n: u32) -> String {
    format!("{PATH}/request/1_1/r{n}")
}

fn path(p: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(p.to_string()).unwrap()
}

fn options(list: Vec<(&str, Variant<'static>)>) -> Vardict {
    list.into_iter()
        .map(|(k, v)| (k.to_string(), OwnedVariant::try_from(v).unwrap()))
        .collect()
}

impl Frontend {
    fn call<B>(
        &self,
        path: &str,
        iface: &str,
        method: &str,
        body: &B,
    ) -> zbus::Result<zbus::Message>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        zbus::block_on(
            self.0
                .call_method(Some(NAME), path, Some(iface), method, body),
        )
    }

    /// CreateSession and SelectSources.
    fn prepare(&self, n: u32, sources: Vardict) {
        let (h, s) = (path(&handle(n)), path(&session(n)));
        let m = self
            .call(
                PATH,
                CAST,
                "CreateSession",
                &(&h, &s, "app", options(vec![])),
            )
            .unwrap();
        let (code, _): (u32, Vardict) = m.body().deserialize().unwrap();
        assert_eq!(code, 0);
        let m = self
            .call(PATH, CAST, "SelectSources", &(&h, &s, "app", sources))
            .unwrap();
        let (code, _): (u32, Vardict) = m.body().deserialize().unwrap();
        assert_eq!(code, 0);
    }

    fn start(&self, n: u32) -> (u32, Vardict) {
        let (h, s) = (path(&handle(n)), path(&session(n)));
        let m = self
            .call(PATH, CAST, "Start", &(&h, &s, "app", "", options(vec![])))
            .unwrap();
        assert_eq!(m.body().signature().to_string_no_parens(), "ua{sv}");
        m.body().deserialize().unwrap()
    }

    /// `Start` on a thread, for one that waits on the picker.
    fn starting(&self, n: u32) -> std::thread::JoinHandle<(u32, Vardict)> {
        let me = self.clone();
        std::thread::spawn(move || me.start(n))
    }

    fn close(&self, n: u32) {
        self.call(&session(n), SESSION, "Close", &()).unwrap();
    }

    /// Whether closing the object is refused, as it is for anyone but the
    /// frontend that made it.
    fn denied(&self, path: &str, iface: &str) -> bool {
        matches!(
            self.call(path, iface, "Close", &()),
            Err(zbus::Error::FDO(e)) if matches!(*e, zbus::fdo::Error::AccessDenied(_))
        )
    }

    /// The object is served no more.
    fn gone(&self, path: &str, iface: &str) -> bool {
        self.call(path, iface, "Close", &()).is_err()
    }
}

fn next_pick(rx: &mpsc::Receiver<Event>) -> PickSpec {
    until("a pick", || match rx.try_recv() {
        Ok(Event::Pick { pick }) => Some(*pick),
        _ => None,
    })
}

fn picked_kitty(pick: &PickSpec) -> Request {
    Request::Picked {
        id: pick.id,
        selection: Some(Selection {
            mode: Mode::Window,
            rect: Rect::new(210, 10, 180, 80),
            monitor: "RIGHT".into(),
            window: pick.desk.windows.first().cloned(),
            marks: vec![],
        }),
    }
}

fn only_stream(results: &Vardict) -> (u32, Vardict) {
    let streams = results["streams"].try_clone().unwrap();
    assert_eq!(streams.value_signature().to_string(), "a(ua{sv})");
    let mut all: Vec<(u32, Vardict)> = streams.try_into().unwrap();
    assert_eq!(all.len(), 1);
    all.remove(0)
}

const NOASK: &str = "[share]\nask = false\nmonitor = \"leftmost\"\n";
const ASK: &str = "[share]\nask = true\n";

// The tests

#[test]
fn casts_the_configured_monitor_and_cleans_up() {
    let rig = Rig::new("auto", NOASK, false);
    let f = rig.frontend();
    for (name, want) in [
        ("AvailableSourceTypes", 3),
        ("AvailableCursorModes", 7),
        ("version", 4),
    ] {
        let m = f
            .call(
                PATH,
                "org.freedesktop.DBus.Properties",
                "Get",
                &(CAST, name),
            )
            .unwrap();
        let v: OwnedVariant = m.body().deserialize().unwrap();
        assert_eq!(*v, Variant::U32(want), "{name}");
    }

    f.prepare(
        1,
        options(vec![
            ("types", 3u32.into()),
            ("cursor_mode", 2u32.into()),
            ("persist_mode", 2u32.into()),
        ]),
    );
    let (code, results) = f.start(1);
    assert_eq!(code, 0);
    assert_eq!(
        rig.niri.log(),
        ["create 0", "monitor LEFT cursor-mode=u1", "start"]
    );
    let (node, stream) = only_stream(&results);
    assert_eq!(node, 77);
    assert_eq!(*stream["source_type"], Variant::U32(1));
    assert_eq!(*stream["position"], Variant::from((0i32, 0i32)));
    assert_eq!(*stream["size"], Variant::from((200i32, 100i32)));
    assert_eq!(*results["persist_mode"], Variant::U32(2));
    assert_eq!(
        results["restore_data"].value_signature().to_string(),
        "(suv)"
    );
    assert!(f.gone(&handle(1), REQUEST), "the request ends with Start");
    // A session is started once.
    assert_eq!(f.start(1).0, 2);
    assert_eq!(rig.niri.count("stop"), 0);

    f.close(1);
    rig.stopped(1);
    assert!(f.gone(&session(1), SESSION));

    // The frontend leaves without closing anything.
    f.prepare(2, options(vec![]));
    assert_eq!(f.start(2).0, 0);
    zbus::block_on(f.0.clone().close()).unwrap();
    rig.stopped(2);
}

#[test]
fn one_pick_answers_both_asks_and_a_restore_none() {
    let rig = Rig::new("ask", ASK, false);
    let board = rig.board();
    let f = rig.frontend();
    let both = |restore: Option<Variant<'static>>| {
        let mut o = vec![("types", 3u32.into()), ("persist_mode", 1u32.into())];
        o.extend(restore.map(|r| ("restore_data", r)));
        options(o)
    };
    f.prepare(1, both(None));
    let first = f.starting(1);
    let pick = next_pick(&board);
    assert_eq!(pick.modes, [Mode::Monitor, Mode::Window]);
    assert!(pick.prompt.as_ref().unwrap().contains("app"));
    assert!(rig.request(&picked_kitty(&pick)).ok);
    let (code, results) = first.join().unwrap();
    assert_eq!(code, 0);
    let (_, stream) = only_stream(&results);
    assert_eq!(*stream["source_type"], Variant::U32(2));
    assert!(!stream.contains_key("position"));
    let window = "window cursor-mode=u0 window-id=t16";
    assert_eq!(rig.niri.count(window), 1);

    // Chrome's second ask.
    f.prepare(2, both(None));
    assert_eq!(f.start(2).0, 0);
    assert_eq!(rig.niri.count(window), 2);

    // A later share with what the first was given.
    let saved = results["restore_data"].try_clone().unwrap();
    f.prepare(3, both(Some(saved.into())));
    assert_eq!(f.start(3).0, 0);
    assert_eq!(rig.niri.count(window), 3);
}

#[test]
fn a_cancelled_share_takes_the_picker_down() {
    let mut rig = Rig::new("cancel", ASK, false);
    let board = rig.board();
    let f = rig.frontend();

    // You press Esc.
    f.prepare(1, options(vec![]));
    let start = f.starting(1);
    let pick = next_pick(&board);
    assert_eq!(pick.modes, [Mode::Monitor], "the app takes no windows");
    rig.request(&Request::Picked {
        id: pick.id,
        selection: None,
    });
    assert_eq!(start.join().unwrap().0, 1);

    // The app gives the request up.
    f.prepare(2, options(vec![]));
    let start = f.starting(2);
    next_pick(&board);
    f.call(&handle(2), REQUEST, "Close", &()).unwrap();
    assert_eq!(start.join().unwrap().0, 1);
    until("the picker to go", || (!rig.picking()).then_some(()));

    // The app closes the session.
    f.prepare(3, options(vec![]));
    let start = f.starting(3);
    next_pick(&board);
    f.close(3);
    assert_eq!(start.join().unwrap().0, 2);
    until("the picker to go", || (!rig.picking()).then_some(()));

    // The portal is told to quit. Its answer to Start may not make it out.
    f.prepare(4, options(vec![]));
    let me = f.clone();
    std::thread::spawn(move || {
        let (h, s) = (path(&handle(4)), path(&session(4)));
        let _ = me.call(PATH, CAST, "Start", &(&h, &s, "app", "", options(vec![])));
    });
    next_pick(&board);
    // SAFETY: a signal to a child that has not been waited for.
    unsafe { libc::kill(rig.portal.id() as i32, libc::SIGTERM) };
    assert!(rig.portal.wait().unwrap().success());
    assert!(!rig.picking(), "the picker goes before the portal does");
    assert_eq!(rig.niri.log(), Vec::<String>::new(), "nothing was cast");
}

#[test]
fn only_its_frontend_reaches_a_session() {
    let rig = Rig::new("owner", ASK, false);
    let board = rig.board();
    let f = rig.frontend();
    let other = rig.frontend();
    f.prepare(1, options(vec![("types", 2u32.into())]));

    let (h, s) = (path(&handle(9)), path(&session(1)));
    let monitors = options(vec![("types", 1u32.into())]);
    let m = other
        .call(PATH, CAST, "SelectSources", &(&h, &s, "app", monitors))
        .unwrap();
    let (code, _): (u32, Vardict) = m.body().deserialize().unwrap();
    assert_eq!(code, 2);
    assert_eq!(other.start(1).0, 2);
    assert!(other.denied(&session(1), SESSION));

    // None of that changed what the frontend asked for, or used up its start.
    let start = f.starting(1);
    let pick = next_pick(&board);
    assert_eq!(pick.modes, [Mode::Window]);
    assert!(other.denied(&handle(1), REQUEST));
    assert!(other.denied(&session(1), SESSION));
    assert!(rig.picking());
    assert!(rig.request(&picked_kitty(&pick)).ok);
    assert_eq!(start.join().unwrap().0, 0);
    assert!(other.denied(&session(1), SESSION));
    assert_eq!(rig.niri.count("stop"), 0);
    f.close(1);
    rig.stopped(1);

    // The frontend's own cancel still works after someone else's.
    f.prepare(2, options(vec![]));
    let start = f.starting(2);
    next_pick(&board);
    assert!(other.denied(&handle(2), REQUEST));
    f.call(&handle(2), REQUEST, "Close", &()).unwrap();
    assert_eq!(start.join().unwrap().0, 1);
}

#[test]
fn a_cast_niri_ends_closes_the_session() {
    let mut rig = Rig::new("ended", NOASK, false);
    let f = rig.frontend();
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(SESSION)
        .member("Closed")
        .build()
        .unwrap();
    let mut closed = zbus::block_on(zbus::MessageStream::for_match_rule(rule, &f.0, None)).unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        while let Some(Ok(m)) = zbus::block_on(std::future::poll_fn(|cx| {
            use futures_core::Stream as _;
            std::pin::Pin::new(&mut closed).poll_next(cx)
        })) {
            let from = m.header().path().map(|p| p.to_string());
            let _ = tx.send(from.unwrap_or_default());
        }
    });
    f.prepare(1, options(vec![]));
    assert_eq!(f.start(1).0, 0);
    let ended = SignalEmitter::new(&rig._niri_conn, "/org/gnome/Mutter/ScreenCast/Session/u0");
    zbus::block_on(NiriSession::closed(&ended.unwrap())).unwrap();
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), session(1));
    until("the session to go", || {
        f.gone(&session(1), SESSION).then_some(())
    });
    assert_eq!(rig.niri.count("stop"), 0, "niri had ended it already");

    // Told to quit, the portal leaves no cast behind.
    f.prepare(2, options(vec![]));
    assert_eq!(f.start(2).0, 0);
    // SAFETY: a signal to a child that has not been waited for.
    unsafe { libc::kill(rig.portal.id() as i32, libc::SIGTERM) };
    assert!(rig.portal.wait().unwrap().success());
    rig.stopped(1);
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), session(2));
}

#[test]
fn a_stream_that_never_comes_is_given_up() {
    let rig = Rig::new("silent", NOASK, true);
    let f = rig.frontend();
    f.prepare(1, options(vec![]));
    let started = Instant::now();
    assert_eq!(f.start(1).0, 2);
    assert!(started.elapsed() < Duration::from_secs(8));
    rig.stopped(1);
    f.close(1);
    rig.stopped(1);

    // Cancelled while it waits for the stream.
    f.prepare(2, options(vec![]));
    let start = f.starting(2);
    until("the cast to start", || {
        (rig.niri.count("start") == 2).then_some(())
    });
    f.call(&handle(2), REQUEST, "Close", &()).unwrap();
    assert_eq!(start.join().unwrap().0, 1);
    rig.stopped(2);
}

#[test]
fn screenshot_portal_exposes_targets_and_supports_cancel_and_pick_color() {
    let rig = Rig::new("shot", NOASK, false);
    let f = rig.frontend();
    let shot_iface = "org.freedesktop.impl.portal.Screenshot";

    for (name, want) in [("AvailableTargets", 15u32), ("version", 3u32)] {
        let m = f
            .call(
                PATH,
                "org.freedesktop.DBus.Properties",
                "Get",
                &(shot_iface, name),
            )
            .unwrap();
        let v: OwnedVariant = m.body().deserialize().unwrap();
        assert_eq!(*v, Variant::U32(want), "{name}");
    }

    // An agent is waiting for a shot of yours while an app takes its own.
    let mut agent = UnixStream::connect(rig.socket()).unwrap();
    let ask = r#"{"cmd":"ask","what":"the login page","timeout_ms":60000}"#;
    writeln!(agent, "{ask}").unwrap();
    until("the ask", || {
        let snap = rig.request(&Request::Snapshot).snapshot.unwrap();
        (snap.asks.len() == 1).then_some(())
    });

    // Non-interactive Screenshot returns a file:// URI to a saved PNG.
    let h_now = path(&handle(88));
    let m_now = f
        .call(
            PATH,
            shot_iface,
            "Screenshot",
            &(
                &h_now,
                "app",
                "",
                options(vec![("interactive", false.into())]),
            ),
        )
        .unwrap();
    let (now_code, now_res): (u32, Vardict) = m_now.body().deserialize().unwrap();
    assert_eq!(now_code, 0);
    let uri: String = now_res["uri"].try_clone().unwrap().try_into().unwrap();
    assert!(uri.starts_with("file://"), "unexpected uri: {uri}");
    let given = std::path::Path::new(uri.trim_start_matches("file://"));
    assert!(given.is_file());
    // The app's copy is its own: apps delete what they were given.
    let snap = rig.request(&Request::Snapshot).snapshot.unwrap();
    let kept = snap.shots[0].path_buf();
    assert_ne!(given, kept);
    std::fs::remove_file(given).unwrap();
    assert!(kept.is_file());
    // And it is the app's shot, not the answer or your newest.
    assert_eq!(snap.asks.len(), 1);
    assert!(!rig.dir.join("shim/current.png").exists());

    // PickColor returns normalized (ddd) sRGB tuple from the grey right half (0x80).
    let board = rig.board();
    let f_col = f.clone();
    let col_t = std::thread::spawn(move || {
        let h = path(&handle(89));
        let m = f_col
            .call(
                PATH,
                shot_iface,
                "PickColor",
                &(&h, "app", "", options(vec![])),
            )
            .unwrap();
        m.body().deserialize::<(u32, Vardict)>().unwrap()
    });
    let col_pick = next_pick(&board);
    assert!(
        rig.request(&Request::Picked {
            id: col_pick.id,
            selection: Some(Selection {
                mode: Mode::Colour,
                rect: Rect::new(250, 20, 1, 1),
                monitor: "RIGHT".into(),
                window: None,
                marks: vec![],
            }),
        })
        .ok
    );
    let (col_code, col_res) = col_t.join().unwrap();
    assert_eq!(col_code, 0);
    let (r, g, b): (f64, f64, f64) = col_res["color"].try_clone().unwrap().try_into().unwrap();
    assert!((r - 128.0 / 255.0).abs() < 0.01, "r={r}");
    assert!((g - 128.0 / 255.0).abs() < 0.01, "g={g}");
    assert!((b - 128.0 / 255.0).abs() < 0.01, "b={b}");

    // Cancel an interactive screenshot request via Request.Close.
    let f_bg = f.clone();
    let handle_t = std::thread::spawn(move || {
        let h = path(&handle(90));
        let m = f_bg
            .call(
                PATH,
                shot_iface,
                "Screenshot",
                &(&h, "app", "", options(vec![("interactive", true.into())])),
            )
            .unwrap();
        m.body().deserialize::<(u32, Vardict)>().unwrap()
    });
    let _pick = next_pick(&board);
    f.call(&handle(90), REQUEST, "Close", &()).unwrap();
    assert_eq!(handle_t.join().unwrap().0, 1);
}
