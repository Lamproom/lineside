//! The real daemon and CLI, end to end, without a screen: a fake `grim`
//! writes a black desk, `LINESIDE_DESK` describes it, `wl-copy` and
//! `notify-send` are stand-ins, and the test plays the board, answering
//! each pick the way a click would. Every path is private to the test, so
//! nothing touches real screenshots, the clipboard or a running Lineside.

#![cfg(target_os = "linux")]

use lineside_core::geom::Rect;
use lineside_core::mark::Mark;
use lineside_core::pick::{Mode, Selection};
use lineside_core::protocol::{Event, PickSpec, Request};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const DESK: &str = r#"{
 "monitors": [
  {"name":"LEFT","x":0,"y":0,"width":200,"height":100,"scale":1.0,"transform":0,"focused":false,
   "activeWorkspace":{"id":1,"name":"1"},"specialWorkspace":{"id":0,"name":""}},
  {"name":"RIGHT","x":200,"y":0,"width":200,"height":100,"scale":1.0,"transform":0,"focused":true,
   "activeWorkspace":{"id":2,"name":"2"},"specialWorkspace":{"id":0,"name":""}}
 ],
 "clients": [
  {"address":"0x10","mapped":true,"hidden":false,"at":[210,10],"size":[180,80],"workspace":{"id":2,"name":"2"},
   "floating":false,"pinned":false,"fullscreen":0,"class":"kitty","title":"make test","pid":0,"focusHistoryID":0},
  {"address":"0x20","mapped":true,"hidden":false,"at":[10,10],"size":[180,80],"workspace":{"id":1,"name":"1"},
   "floating":false,"pinned":false,"fullscreen":0,"class":"Slack","title":"Slack","pid":0,"focusHistoryID":1}
 ]
}"#;

struct Rig {
    root: PathBuf,
    daemon: Option<Child>,
}

fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Rig {
    fn new(name: &str, config: &str) -> Rig {
        let root = std::env::temp_dir().join(format!("lineside-e2e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in [
            "bin",
            "config",
            "state",
            "cache",
            "run",
            "shots",
            "downloads",
            "home",
            "xdg",
            "data",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("config/config.toml"), config).unwrap();
        std::fs::write(root.join("desk.json"), DESK).unwrap();
        // A 400 by 100 desk; the left half black, the right half grey.
        script(
            &root.join("bin/grim"),
            "#!/bin/sh\nout=\"$3\"\n{ printf 'P6\\n400 100\\n255\\n'; i=0; while [ $i -lt 100 ]; do head -c 600 /dev/zero; head -c 600 /dev/zero | tr '\\0' '\\200'; i=$((i+1)); done; } > \"$out\"\n",
        );
        let copied = root.join("clipboard");
        script(
            &root.join("bin/wl-copy"),
            // Written whole, then renamed: a reader never sees half of it.
            &format!(
                "#!/bin/sh\ncat > '{0}.part' && mv '{0}.part' '{0}'\n",
                copied.display()
            ),
        );
        script(&root.join("bin/notify-send"), "#!/bin/sh\nexit 0\n");
        Rig { root, daemon: None }
    }

    fn env(&self, cmd: &mut Command) {
        let r = &self.root;
        let path = format!(
            "{}:{}",
            r.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        cmd.env("PATH", path)
            .env("HOME", r.join("home"))
            .env("LINESIDE_CONFIG_DIR", r.join("config"))
            .env("LINESIDE_STATE_DIR", r.join("state"))
            .env("LINESIDE_CACHE_DIR", r.join("cache"))
            .env("LINESIDE_RUNTIME_DIR", r.join("run"))
            .env("LINESIDE_SHOTS_DIR", r.join("shots"))
            .env("LINESIDE_SHIM_DIR", r.join("downloads"))
            .env("LINESIDE_DESK", r.join("desk.json"))
            .env("LINESIDE_NO_BOARD", "1")
            // Clean capture must never reach the desktop's Telegraph or Tannoy.
            .env("XDG_RUNTIME_DIR", r.join("xdg"))
            // Tidy's trash is the rig's, never the desktop's.
            .env("XDG_DATA_HOME", r.join("data"))
            .env_remove("TELEGRAPH_RUNTIME_DIR")
            .env_remove("TANNOY_RUNTIME_DIR")
            .env_remove("LAYOVER_RUNTIME_DIR")
            // Nor its notifications: a withheld shot sends one.
            .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
            .env_remove("NIRI_SOCKET")
            .env_remove("ROADBED_SOCKET")
            .env_remove("ROADBED_SHELL_SOCKET")
            .env_remove("SWAYSOCK")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .env_remove("XDPH_WINDOW_SHARING_LIST")
            .env_remove("BROKER_HOME")
            .env_remove("LINESIDE_BROKER_SOCK");
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lineside"));
        cmd.args(args);
        self.env(&mut cmd);
        cmd.stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn spawn(&self, args: &[&str]) -> Child {
        self.command(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn up(&mut self) {
        let mut cmd = self.command(&["daemon"]);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        self.daemon = Some(cmd.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if UnixStream::connect(self.root.join("run/lineside.sock")).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        panic!("the daemon did not start");
    }

    /// Connects as the board: every event the daemon sends it.
    fn board(&self) -> mpsc::Receiver<Event> {
        let mut s = UnixStream::connect(self.root.join("run/lineside.sock")).unwrap();
        s.write_all(
            lineside_core::protocol::subscribe_line(lineside_core::protocol::SubKind::Board)
                .as_bytes(),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { return };
                if let Ok(e) = serde_json::from_str::<Event>(&line)
                    && tx.send(e).is_err()
                {
                    return;
                }
            }
        });
        rx
    }

    fn request(&self, req: &Request) -> lineside_core::protocol::Reply {
        let mut s = UnixStream::connect(self.root.join("run/lineside.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(s, "{}", serde_json::to_string(req).unwrap()).unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn snapshot(&self) -> lineside_core::model::Snapshot {
        *self.request(&Request::Snapshot).snapshot.unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            let _ = d.kill();
            let _ = d.wait();
        } else if self.root.join("run/lineside.sock").exists()
            && let Ok(mut s) = UnixStream::connect(self.root.join("run/lineside.sock"))
        {
            let _ = writeln!(s, "{}", serde_json::to_string(&Request::Quit).unwrap());
            let mut line = String::new();
            let _ = BufReader::new(s).read_line(&mut line);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The next pick the board is asked for.
fn next_pick(rx: &mpsc::Receiver<Event>) -> PickSpec {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(Event::Pick { pick }) = rx.recv_timeout(Duration::from_millis(200)) {
            return *pick;
        }
    }
    panic!("no pick came");
}

fn select(mode: Mode, rect: Rect, monitor: &str) -> Option<Selection> {
    Some(Selection {
        mode,
        rect,
        monitor: monitor.into(),
        window: None,
        marks: vec![],
    })
}

fn done(child: Child) -> (Option<i32>, String, String) {
    let o = child.wait_with_output().unwrap();
    (
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).trim().to_string(),
        String::from_utf8_lossy(&o.stderr).trim().to_string(),
    )
}

fn png_size(p: &Path) -> (u32, u32) {
    lineside_core::frame::png_size(p).unwrap()
}

#[test]
fn shots_go_on_the_shelf_and_answer_asks() {
    let mut r = Rig::new("shots", "");
    // Two shots from another tool are already in the folder.
    let img = lineside_core::frame::Image {
        width: 2,
        height: 2,
        rgb: vec![0; 12],
    };
    lineside_core::frame::save_png(&img, &r.root.join("shots/swappy-1.png")).unwrap();
    r.up();
    assert_eq!(r.snapshot().kept, 1);
    let board = r.board();

    // A region: the board is shown the frozen desk and answers.
    let shot = r.spawn(&["region"]);
    let pick = next_pick(&board);
    assert_eq!(pick.mode, Mode::Region);
    assert_eq!(pick.desk.monitors.len(), 2);
    let frame = PathBuf::from(pick.frame.clone().unwrap());
    assert!(frame.exists());
    assert!(r.snapshot().picking);
    let sel = select(Mode::Region, Rect::new(215, 20, 50, 30), "RIGHT");
    let reply = r.request(&Request::Picked {
        id: pick.id,
        selection: sel,
    });
    assert!(reply.ok, "{reply:?}");
    let (code, out, err) = done(shot);
    assert_eq!(code, Some(0), "{err}");
    let path = PathBuf::from(&out);
    assert!(path.starts_with(r.root.join("shots")), "{out}");
    assert!(out.ends_with("-kitty-make-test.png"), "{out}");
    assert_eq!(png_size(&path), (50, 30));
    assert!(!frame.exists(), "the frozen frame is removed");
    // The picture is the grey half, the links moved, the clipboard has it.
    let kept = lineside_core::frame::load_png(&path).unwrap();
    assert_eq!(kept.pixel(0, 0), Some((128, 128, 128)));
    assert_eq!(
        std::fs::read_link(r.root.join("downloads/current.png")).unwrap(),
        path
    );
    assert_eq!(
        std::fs::read_link(r.root.join("downloads/last.png")).unwrap(),
        r.root.join("shots/swappy-1.png")
    );
    // wl-copy runs detached; give it a moment.
    assert!(clipboard(&r, |c| c.starts_with(b"\x89PNG")));
    let snap = r.snapshot();
    // The other tool's shot was written today too.
    assert_eq!((snap.today, snap.kept), (2, 2));
    assert_eq!(snap.level, lineside_core::model::Level::Frost);
    assert!(!snap.picking);

    // Agents read it back by number and as JSON.
    let last = r.run(&["last", "--path"]);
    assert_eq!(String::from_utf8_lossy(&last.stdout).trim(), out);
    let ls = r.run(&["ls", "--json", "--since", "1h"]);
    let list: serde_json::Value = serde_json::from_slice(&ls.stdout).unwrap();
    assert_eq!(list[0]["path"], out.as_str());
    assert_eq!(list[0]["app"], "kitty");
    assert_eq!(list[0]["windows"][0]["class"], "kitty");
    assert!(list[0]["time"].as_str().unwrap().contains('T'));
    let second = r.run(&["last", "2", "--path"]);
    assert!(String::from_utf8_lossy(&second.stdout).contains("swappy-1.png"));
    assert_eq!(r.run(&["last", "9"]).status.code(), Some(1));

    // Drawn on before it is taken: the marks are in the picture and, in its
    // own pixels, on the shelf.
    assert_eq!(list[0]["marks"], serde_json::json!([]));
    let shot = r.spawn(&["region", "--json"]);
    let pick = next_pick(&board);
    assert_eq!(pick.pen.as_deref(), Some("#ff5a4f"));
    let mut sel = select(Mode::Region, Rect::new(215, 20, 100, 60), "RIGHT").unwrap();
    sel.marks = vec![Mark::Arrow {
        from: (225, 50),
        to: (295, 50),
    }];
    r.request(&Request::Picked {
        id: pick.id,
        selection: Some(sel),
    });
    let (code, out, err) = done(shot);
    assert_eq!(code, Some(0), "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let marks = serde_json::json!([{"arrow": {"from": [10, 30], "to": [80, 30]}}]);
    assert_eq!(v["marks"], marks);
    let path = PathBuf::from(v["path"].as_str().unwrap());
    let kept = lineside_core::frame::load_png(&path).unwrap();
    assert_eq!(kept.pixel(40, 30), Some((0xff, 0x5a, 0x4f)));
    assert_eq!(kept.pixel(40, 50), Some((128, 128, 128)));
    // The clipboard got the marked picture, not the plain one.
    let png = std::fs::read(&path).unwrap();
    assert!(clipboard(&r, |c| c == png));
    let last = r.run(&["last", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&last.stdout).unwrap();
    assert_eq!(v["marks"], marks);

    // Esc in the picker: nothing kept, exit 1, nothing on stdout.
    let shot = r.spawn(&["window"]);
    let pick = next_pick(&board);
    assert_eq!(pick.mode, Mode::Window);
    r.request(&Request::Picked {
        id: pick.id,
        selection: None,
    });
    let (code, out, _) = done(shot);
    assert_eq!((code, out.as_str()), (Some(1), ""));
    assert_eq!(r.snapshot().kept, 3);

    // The focused window without the picker.
    let o = r.run(&["window", "--active", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        (v["width"].as_u64(), v["height"].as_u64()),
        (Some(180), Some(80))
    );
    assert_eq!(v["mode"], "window");

    // An agent asks: the lamp turns amber, the next shot answers it.
    let ask = r.spawn(&["request", "the", "drawer", "--timeout", "1m"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.snapshot().asks.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(30));
    }
    let snap = r.snapshot();
    assert_eq!(snap.level, lineside_core::model::Level::Amber);
    assert_eq!(snap.asks[0].what, "the drawer");
    let shot = r.spawn(&["monitor"]);
    let pick = next_pick(&board);
    assert!(pick.prompt.unwrap().contains("the drawer"));
    r.request(&Request::Picked {
        id: pick.id,
        selection: select(Mode::Monitor, Rect::new(0, 0, 200, 100), "LEFT"),
    });
    let (code, shot_path, _) = done(shot);
    assert_eq!(code, Some(0));
    let (code, asked_path, err) = done(ask);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(asked_path, shot_path);
    assert!(err.contains("lamp is amber"), "{err}");
    let snap = r.snapshot();
    assert!(snap.asks.is_empty());
    assert!(snap.shots[0].asked.is_some());

    // An agent answered from the shelf, and one declined.
    let ask = r.spawn(&["request", "anything", "--json"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.snapshot().asks.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(30));
    }
    let id = r.snapshot().asks[0].id;
    assert!(r.request(&Request::Answer { ask: id, shot: 1 }).ok);
    let (code, out, _) = done(ask);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["id"], 1);
    let ask = r.spawn(&["request", "nothing"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.snapshot().asks.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(30));
    }
    let id = r.snapshot().asks[0].id;
    assert!(r.request(&Request::Decline { ask: id }).ok);
    let (code, out, err) = done(ask);
    assert_eq!((code, out.as_str()), (Some(1), ""));
    assert!(err.contains("declined"), "{err}");

    // A colour: the hex of the pixel, copied as text.
    let colour = r.spawn(&["colour"]);
    let pick = next_pick(&board);
    assert_eq!(pick.modes, vec![Mode::Colour]);
    assert!(pick.pen.is_none());
    r.request(&Request::Picked {
        id: pick.id,
        selection: select(Mode::Colour, Rect::new(300, 50, 1, 1), "RIGHT"),
    });
    let (code, out, _) = done(colour);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("#808080"), "{out}");
    assert!(clipboard(&r, |c| c == b"#808080"));

    // The ruler: the size is copied, everything is printed, nothing is kept.
    let kept = r.snapshot().kept;
    let ruler = r.spawn(&["measure"]);
    let pick = next_pick(&board);
    assert_eq!(
        (pick.mode, &pick.modes[..]),
        (Mode::Ruler, &[Mode::Ruler][..])
    );
    assert!(pick.frame.is_some() && pick.pen.is_none());
    r.request(&Request::Picked {
        id: pick.id,
        selection: select(Mode::Ruler, Rect::new(210, 10, 160, 90), "RIGHT"),
    });
    let (code, out, err) = done(ruler);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(
        out,
        "160x90 px \u{b7} diagonal 183.6 px \u{b7} 16:9 \u{b7} at (210, 10)"
    );
    assert!(clipboard(&r, |c| c == b"160x90"));
    assert_eq!(r.snapshot().kept, kept);

    // The bar line follows.
    let status = r.run(&["status", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(v["today"], 5);
}

#[test]
fn picks_for_logbook_and_the_share_portal() {
    let mut r = Rig::new("picks", "[share]\nask = true\nremember_secs = 60\n");
    r.up();
    let board = r.board();

    // Logbook's screen recording: a selection on the live screen.
    let p = r.spawn(&["pick", "--json"]);
    let pick = next_pick(&board);
    assert!(pick.frame.is_none());
    assert!(pick.pen.is_none(), "nothing is kept, so nothing is drawn");
    r.request(&Request::Picked {
        id: pick.id,
        selection: select(Mode::Region, Rect::new(5, 6, 70, 40), "LEFT"),
    });
    let (code, out, _) = done(p);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["geometry"], "5,6 70x40");
    assert_eq!(v["monitor"], "LEFT");
    let p = r.spawn(&["pick"]);
    let pick = next_pick(&board);
    r.request(&Request::Picked {
        id: pick.id,
        selection: None,
    });
    assert_eq!(done(p).0, Some(1));
    assert_eq!(r.snapshot().kept, 0, "a pick keeps no shot");

    // The portal asks twice per share: one pick answers both, and the
    // third ask is a new share.
    let list = "7[HC>]kitty[HT>]make test[HE>]16[HA>]";
    let share = |r: &Rig| {
        let mut c = r.command(&["share-pick", "--allow-token"]);
        c.env("XDPH_WINDOW_SHARING_LIST", list)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c.spawn().unwrap()
    };
    let first = share(&r);
    let pick = next_pick(&board);
    assert_eq!(pick.mode, Mode::Monitor);
    let kitty = pick
        .desk
        .windows
        .iter()
        .find(|w| w.class == "kitty")
        .unwrap()
        .clone();
    r.request(&Request::Picked {
        id: pick.id,
        selection: Some(Selection {
            mode: Mode::Window,
            rect: kitty.rect,
            monitor: "RIGHT".into(),
            window: Some(kitty),
            marks: vec![],
        }),
    });
    // The portal allowed a restore token: the line carries the r flag.
    assert_eq!(done(first).1, "[SELECTION]r/window:7");
    let second = done(share(&r));
    assert_eq!(second.1, "[SELECTION]r/window:7");
    let third = share(&r);
    let pick = next_pick(&board);
    r.request(&Request::Picked {
        id: pick.id,
        selection: None,
    });
    // Cancelled: the portal gets nothing and cancels the share.
    assert_eq!(done(third), (Some(0), String::new(), String::new()));
}

#[test]
fn shares_without_asking_when_told() {
    let mut r = Rig::new("noask", "[share]\nask = false\nmonitor = \"leftmost\"\n");
    r.up();
    let o = r.run(&["share-pick"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(),
        "[SELECTION]/screen:LEFT"
    );
    let o = r.run(&["share-pick"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).trim(),
        "[SELECTION]/screen:LEFT"
    );
}

#[test]
fn a_wlroots_share_is_a_bare_output_name() {
    let mut r = Rig::new("wlr", "[share]\nask = true\n");
    r.up();
    let board = r.board();
    let share = r.spawn(&["share-pick", "--wlr"]);
    let pick = next_pick(&board);
    assert_eq!(pick.modes, [Mode::Monitor], "it casts whole monitors only");
    r.request(&Request::Picked {
        id: pick.id,
        selection: select(Mode::Monitor, Rect::new(200, 0, 200, 100), "RIGHT"),
    });
    assert_eq!(done(share).1, "RIGHT");
}

/// Layover's night light is off for as long as a colour is picked, however
/// the pick ends.
#[test]
fn the_night_light_steps_aside_for_a_colour() {
    let mut r = Rig::new("layover", "");
    std::fs::create_dir_all(r.root.join("xdg/layover")).unwrap();
    let layover =
        std::os::unix::net::UnixListener::bind(r.root.join("xdg/layover/daemon.sock")).unwrap();
    let (tx, heard) = mpsc::channel();
    std::thread::spawn(move || {
        for s in layover.incoming().flatten() {
            let mut line = String::new();
            let _ = BufReader::new(&s).read_line(&mut line);
            let _ = tx.send(line);
            // It answers with its lamp.
            let _ =
                (&s).write_all(b"{\"text\":\"\",\"alt\":\"\",\"class\":\"\",\"tooltip\":\"\"}\n");
        }
    });
    let on = "{\"cmd\":\"picking\",\"on\":true}\n";
    let off = "{\"cmd\":\"picking\",\"on\":false}\n";
    let hear = || heard.recv_timeout(Duration::from_secs(5)).unwrap();
    r.up();
    let board = r.board();
    for (selection, code) in [
        (select(Mode::Colour, Rect::new(300, 5, 1, 1), "RIGHT"), 0),
        (None, 1),
    ] {
        let c = r.spawn(&["colour"]);
        let pick = next_pick(&board);
        assert_eq!(hear(), on);
        assert!(heard.try_recv().is_err(), "still off while picking");
        r.request(&Request::Picked {
            id: pick.id,
            selection,
        });
        assert_eq!(done(c).0, Some(code));
        assert_eq!(hear(), off);
    }
    // The daemon is told to quit in the middle of a pick.
    let c = r.spawn(&["colour"]);
    next_pick(&board);
    assert_eq!(hear(), on);
    let mut s = UnixStream::connect(r.root.join("run/lineside.sock")).unwrap();
    writeln!(s, "{}", serde_json::to_string(&Request::Quit).unwrap()).unwrap();
    assert_eq!(hear(), off);
    done(c);
    // A region leaves it alone: a shot is meant to look like the screen.
    let _ = r.daemon.take().map(|mut d| d.wait());
    r.up();
    assert_eq!(r.run(&["monitor", "--focused"]).status.code(), Some(0));
    assert!(heard.try_recv().is_err());
}

#[test]
fn a_pick_with_no_board_gives_up() {
    let mut r = Rig::new("noboard", "");
    r.up();
    let started = Instant::now();
    let o = r.run(&["region"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("picker did not start"));
    assert!(started.elapsed() < Duration::from_secs(15));
    // And the daemon is free for the next one.
    assert!(!r.snapshot().picking);
    let o = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn a_capture_asks_the_apps_to_hide_first() {
    use std::os::unix::net::UnixListener;
    let mut r = Rig::new("clean", "");
    // grim notes whether the popups were hidden when it ran.
    let marker = r.root.join("hidden");
    let seen = r.root.join("grim-saw-hidden");
    let grim = std::fs::read_to_string(r.root.join("bin/grim")).unwrap();
    script(
        &r.root.join("bin/grim"),
        &grim.replacen(
            "#!/bin/sh\n",
            &format!(
                "#!/bin/sh\n[ -e '{}' ] && touch '{}'\n",
                marker.display(),
                seen.display()
            ),
            1,
        ),
    );
    // A Telegraph that says yes and remembers being asked.
    std::fs::create_dir_all(r.root.join("xdg/telegraph")).unwrap();
    let l = UnixListener::bind(r.root.join("xdg/telegraph/telegraph.sock")).unwrap();
    let asked = std::thread::spawn({
        let marker = marker.clone();
        move || {
            let (s, _) = l.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            std::fs::write(&marker, "").unwrap();
            (&s).write_all(b"{\"ok\":true}\n").unwrap();
            line
        }
    });
    r.up();
    let o = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(
        asked.join().unwrap(),
        "{\"cmd\":\"hide_for_capture\",\"ms\":400}\n"
    );
    assert!(seen.exists(), "grim ran after Telegraph hid its popups");

    // With the list empty nobody is asked.
    let mut r = Rig::new("unclean", "[shots]\nhide = []\n");
    std::fs::create_dir_all(r.root.join("xdg/telegraph")).unwrap();
    let l = UnixListener::bind(r.root.join("xdg/telegraph/telegraph.sock")).unwrap();
    l.set_nonblocking(true).unwrap();
    r.up();
    let o = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(l.accept().is_err(), "hide = [] asks no app");
}

#[test]
fn text_is_read_and_copied_not_kept() {
    let mut r = Rig::new("text", "");
    // A tesseract that checks it got a PGM and says two lines.
    script(
        &r.root.join("bin/tesseract"),
        "#!/bin/sh\n[ \"$1 $2\" = 'stdin stdout' ] || exit 2\nhead -c 2 | grep -q P5 || exit 3\ncat > /dev/null\nprintf 'cargo test  \\n\\n\\n\\nok\\n\\f'\n",
    );
    r.up();
    let kept = r.snapshot().kept;
    let o = r.run(&["text", "--focused"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "cargo test\n\nok\n");
    assert!(clipboard(&r, |c| c == b"cargo test\n\nok"));
    assert_eq!(r.snapshot().kept, kept, "nothing goes on the shelf");

    // Nothing read: exit 1, nothing printed.
    script(
        &r.root.join("bin/tesseract"),
        "#!/bin/sh\ncat > /dev/null\nprintf '  \\n\\f'\n",
    );
    let o = r.run(&["text", "--focused"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(o.stdout.is_empty());
}

#[test]
fn an_agent_that_dies_waiting_stops_asking() {
    let mut r = Rig::new("hangup", "");
    r.up();
    let asks = |n: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while r.snapshot().asks.len() != n {
            assert!(Instant::now() < deadline, "never {n} asks");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let mut agent = r.spawn(&["request", "the login page"]);
    asks(1);
    agent.kill().unwrap();
    agent.wait().unwrap();
    asks(0);
}

#[test]
fn a_shot_that_cannot_be_read_is_kept_and_says_it_was_not_copied() {
    let mut r = Rig::new("withheld", "");
    script(&r.root.join("bin/tesseract"), "#!/bin/sh\nexit 1\n");
    r.up();
    let o = r.run(&["monitor", "--focused"]);
    let said = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{said}");
    assert!(said.contains("kept, but not copied"), "{said}");
    assert_eq!(r.snapshot().kept, 1);
    assert!(!r.root.join("clipboard").exists());
}

/// Waits up to 3 s for the fake clipboard to hold what `ok` wants.
fn clipboard(r: &Rig, ok: impl Fn(&[u8]) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if std::fs::read(r.root.join("clipboard")).is_ok_and(|c| ok(&c)) {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn tidy_archives_and_trashes_old_shots_but_not_kept_ones() {
    let root = std::env::temp_dir().join(format!("lineside-e2e-tidy-{}", std::process::id()));
    let archive = root.join("archive");
    let config = format!(
        "[shots]\nread_text = false\n\n[[tidy]]\napp = \"\"\nolder_than_days = 400\naction = \"delete\"\n\n[[tidy]]\nolder_than_days = 30\naction = \"archive\"\nto = \"{}\"\n",
        archive.display()
    );
    let mut r = Rig::new("tidy", &config);
    let shots = r.root.join("shots");
    std::fs::create_dir_all(shots.join("2024/01")).unwrap();
    for (name, age) in [
        ("2024/01/ancient.png", "500 days ago"),
        ("2024/01/kept.png", "500 days ago"),
        ("2024/01/month.png", "60 days ago"),
        ("today.png", "1 hour ago"),
    ] {
        let p = shots.join(name);
        std::fs::write(&p, name).unwrap();
        let ok = Command::new("touch")
            .args(["-d", age])
            .arg(&p)
            .status()
            .unwrap()
            .success();
        assert!(ok, "touch -d {age}");
    }
    r.up();
    let ls = |r: &Rig| -> Vec<serde_json::Value> {
        let o = r.run(&["ls", "--json"]);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&o.stderr)
        );
        serde_json::from_slice(&o.stdout).unwrap()
    };
    let shelf = ls(&r);
    assert_eq!(shelf.len(), 4, "{shelf:?}");
    let kept = shelf
        .iter()
        .find(|s| s["path"].as_str().unwrap().ends_with("kept.png"))
        .unwrap()["id"]
        .to_string();
    let o = r.run(&["keep", &kept]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(ls(&r).iter().any(|s| s["keep"] == true), "the mark shows");
    assert_ne!(
        r.run(&["keep", "999"]).status.code(),
        Some(0),
        "no such shot"
    );

    let o = r.run(&["tidy", "--dry-run", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let plan: Vec<lineside_core::tidy::Tidied> = serde_json::from_slice(&o.stdout).unwrap();
    let names: Vec<(&str, lineside_core::config::TidyAction)> = plan
        .iter()
        .map(|t| (t.path.rsplit('/').next().unwrap(), t.action))
        .collect();
    use lineside_core::config::TidyAction::{Archive, Delete};
    assert_eq!(names, vec![("ancient.png", Delete), ("month.png", Archive)]);
    assert!(
        shots.join("2024/01/ancient.png").exists(),
        "a dry run moves nothing"
    );

    let o = r.run(&["tidy"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(String::from_utf8_lossy(&o.stdout).contains("2 shots left the shelf"));
    assert!(!shots.join("2024/01/ancient.png").exists());
    let trashed = r.root.join("data/Trash/files/ancient.png");
    assert_eq!(
        std::fs::read_to_string(&trashed).unwrap(),
        "2024/01/ancient.png"
    );
    let info =
        std::fs::read_to_string(r.root.join("data/Trash/info/ancient.png.trashinfo")).unwrap();
    assert!(
        info.contains("Path=/") && info.contains("/shots/2024/01/ancient.png"),
        "{info}"
    );
    assert!(
        archive.join("2024/01/month.png").exists(),
        "archived in its dated folder"
    );
    assert!(shots.join("2024/01/kept.png").exists() && shots.join("today.png").exists());
    assert_eq!(ls(&r).len(), 2, "two shots left the shelf");

    let o = r.run(&["tidy"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("nothing to tidy"));
    let o = r.run(&["keep", &kept, "--off"]);
    assert_eq!(o.status.code(), Some(0));
    let o = r.run(&["tidy", "--dry-run", "--json"]);
    let plan: Vec<lineside_core::tidy::Tidied> = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(plan.len(), 1, "unkept, it is old enough to go");
}

#[test]
fn adds_outside_pngs_with_a_source() {
    let mut r = Rig::new("add", "[shots]\nread_text = false\n");
    let src = r.root.join("outside.png");
    let img = lineside_core::frame::Image {
        width: 4,
        height: 3,
        rgb: vec![42; 36],
    };
    lineside_core::frame::save_png(&img, &src).unwrap();
    let orig_bytes = std::fs::read(&src).unwrap();
    r.up();

    // Put a waiting ask on the daemon so we prove `add` never hijacks it.
    let mut ask = r.spawn(&["request", "something", "--timeout", "60s"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.snapshot().asks.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(r.snapshot().asks.len(), 1);

    let o = r.run(&[
        "add",
        src.to_str().unwrap(),
        "--app",
        "switchyard",
        "--what",
        "forge capture",
        "--from",
        "yard:forge/123",
        "--json",
    ]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let dest = PathBuf::from(v["path"].as_str().unwrap());
    assert!(dest.starts_with(r.root.join("shots")), "{v}");
    assert!(
        dest.to_string_lossy()
            .ends_with("-switchyard-forge-capture.png"),
        "{v}"
    );
    assert_eq!(v["mode"], "added");
    assert_eq!(v["app"], "switchyard");
    assert_eq!(v["title"], "forge capture");
    assert_eq!(v["from"], "yard:forge/123");
    assert_eq!(
        (v["width"].as_u64(), v["height"].as_u64()),
        (Some(4), Some(3))
    );
    assert_eq!(
        std::fs::read(&dest).unwrap(),
        orig_bytes,
        "raw PNG preserved"
    );
    assert!(src.exists(), "original outside file stays untouched");
    assert_eq!(r.snapshot().asks.len(), 1, "add does not answer asks");
    assert!(
        !r.root.join("clipboard").exists(),
        "add does not touch clipboard"
    );
    assert!(
        !r.root.join("downloads/current.png").exists(),
        "add does not touch current.png"
    );

    // ls --json carries `from`.
    let ls = r.run(&["ls", "--json"]);
    let list: serde_json::Value = serde_json::from_slice(&ls.stdout).unwrap();
    assert_eq!(list[0]["from"], "yard:forge/123");

    // Adding again in the same minute gets -2.png and keeps both files.
    let o2 = r.run(&[
        "add",
        src.to_str().unwrap(),
        "--app",
        "switchyard",
        "--what",
        "forge capture",
        "--from",
        "yard:forge/124",
        "--json",
    ]);
    assert_eq!(o2.status.code(), Some(0));
    let v2: serde_json::Value = serde_json::from_slice(&o2.stdout).unwrap();
    let dest2 = PathBuf::from(v2["path"].as_str().unwrap());
    assert_ne!(dest, dest2);
    assert!(
        dest2
            .to_string_lossy()
            .ends_with("-switchyard-forge-capture-2.png"),
        "{v2}"
    );
    assert!(dest.exists() && dest2.exists());

    // Read-only source file is written with writable permissions on the shelf.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro = r.root.join("readonly.png");
        std::fs::write(&ro, &orig_bytes).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o400)).unwrap();
        let o3 = r.run(&[
            "add",
            ro.to_str().unwrap(),
            "--app",
            "logbook",
            "--what",
            "frame",
            "--from",
            "logbook:rec.mp4@12",
            "--json",
        ]);
        assert_eq!(o3.status.code(), Some(0));
        let v3: serde_json::Value = serde_json::from_slice(&o3.stdout).unwrap();
        let dest3 = PathBuf::from(v3["path"].as_str().unwrap());
        let mode = std::fs::metadata(&dest3).unwrap().permissions().mode();
        assert_ne!(
            mode & 0o200,
            0,
            "added shelf PNG must be writable: {mode:o}"
        );
    }

    // Invalid source and non-PNG fail with exit 1.
    assert_eq!(
        r.run(&["add", src.to_str().unwrap(), "--from", "badsource"])
            .status
            .code(),
        Some(1)
    );
    let bad = r.root.join("not.png");
    std::fs::write(&bad, b"not a png").unwrap();
    assert_eq!(
        r.run(&["add", bad.to_str().unwrap()]).status.code(),
        Some(1)
    );

    let ask_id = r.snapshot().asks[0].id;
    let _ = r.request(&Request::Decline { ask: ask_id });
    let _ = ask.wait();

    // Capture A, add X, capture B: current.png points at B and last.png at A (not X).
    let cap_a = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(cap_a.status.code(), Some(0));
    let path_a = PathBuf::from(
        serde_json::from_slice::<serde_json::Value>(&cap_a.stdout).unwrap()["path"]
            .as_str()
            .unwrap(),
    );
    let added_mid = r.run(&[
        "add",
        src.to_str().unwrap(),
        "--app",
        "switchyard",
        "--what",
        "between",
        "--from",
        "yard:forge/125",
        "--json",
    ]);
    assert_eq!(added_mid.status.code(), Some(0));
    let path_x = PathBuf::from(
        serde_json::from_slice::<serde_json::Value>(&added_mid.stdout).unwrap()["path"]
            .as_str()
            .unwrap(),
    );
    let cap_b = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(cap_b.status.code(), Some(0));
    let path_b = PathBuf::from(
        serde_json::from_slice::<serde_json::Value>(&cap_b.stdout).unwrap()["path"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(
        std::fs::read_link(r.root.join("downloads/current.png")).unwrap(),
        path_b
    );
    let last_link = std::fs::read_link(r.root.join("downloads/last.png")).unwrap();
    assert_eq!(
        last_link, path_a,
        "last.png skips added shot X ({path_x:?})"
    );
    assert_ne!(last_link, path_x);
}

#[test]
fn redacts_secrets_on_outgoing_copies_never_the_kept_shot() {
    use std::os::unix::net::UnixListener;
    let mut r = Rig::new("redact", "");
    let secret = "0lm_custom_grant";
    let key = vec![0x5a_u8; 32];
    let folded_secret = lineside_core::redact::fold_confusables(secret);
    let want = lineside_core::redact::hex_encode(&lineside_core::redact::hmac_sha256(
        &key,
        folded_secret.as_bytes(),
    ));
    let key_hex = lineside_core::redact::hex_encode(&key);

    // Fake tesseract TSV returning three words on a 200x100 frame (factor = 3, margin = 30):
    // - token shape at orig (10,10,60,10) -> prepped (60,60,180,30)
    // - broker secret with OCR confusables at orig (10,40,60,10) -> prepped (60,150,180,30)
    // - benign word at orig (10,75,40,10) -> prepped (60,255,120,30)
    script(
        &r.root.join("bin/tesseract"),
        "#!/bin/sh\ncat > /dev/null\nprintf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n\
5\\t1\\t1\\t1\\t1\\t1\\t60\\t60\\t180\\t30\\t95\\tghp_1234567890abcdefghijklmnopqrstuvwx12\\n\
5\\t1\\t1\\t1\\t2\\t1\\t60\\t150\\t180\\t30\\t95\\tTOKEN=O1rn_custom_grant\\n\
5\\t1\\t1\\t1\\t3\\t1\\t60\\t255\\t120\\t30\\t95\\thello\\n'\n",
    );

    // Fake broker speaking the real credential-broker v1 protocol.
    let sock = r.root.join("broker.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_srv = stop.clone();
    listener.set_nonblocking(true).unwrap();
    let srv = std::thread::spawn(move || {
        while !stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut line = String::new();
                    if BufReader::new(&s).read_line(&mut line).is_ok() {
                        let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let reply = match req["op"].as_str() {
                            Some("digest_key") => serde_json::json!({
                                "key": key_hex,
                                "key_id": "k1",
                                "min_len": 8,
                                "fold": "v1",
                                "live": true,
                            }),
                            Some("match_digests") => {
                                let matches: Vec<_> = req["digests"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, d)| d.as_str() == Some(want.as_str()))
                                    .map(|(i, _)| {
                                        serde_json::json!({"index": i, "names": ["GRANTED"]})
                                    })
                                    .collect();
                                serde_json::json!({"matches": matches})
                            }
                            _ => serde_json::json!({"error": "unknown op"}),
                        };
                        let _ = writeln!(s, "{reply}");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // Start daemon with fake broker socket configured.
    let mut cmd = r.command(&["daemon"]);
    cmd.env("LINESIDE_BROKER_SOCK", &sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    r.daemon = Some(cmd.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if UnixStream::connect(r.root.join("run/lineside.sock")).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }

    let o = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let shot: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let id = shot["id"].as_u64().unwrap();
    let kept_path = PathBuf::from(shot["path"].as_str().unwrap());
    assert_eq!(shot["redacted"], 2, "{shot}");

    // 1. Kept shot on the shelf is untouched (all grey 128).
    let kept = lineside_core::frame::load_png(&kept_path).unwrap();
    assert_eq!(kept.pixel(30, 15), Some((128, 128, 128)));
    assert_eq!(kept.pixel(30, 45), Some((128, 128, 128)));
    assert_eq!(kept.pixel(30, 80), Some((128, 128, 128)));

    // 2. Clipboard PNG has solid black at both secret boxes and grey at normal word.
    assert!(clipboard(&r, |c| c.starts_with(b"\x89PNG")));
    let clip_img =
        lineside_core::frame::load_png_bytes(&std::fs::read(r.root.join("clipboard")).unwrap())
            .unwrap();
    assert_eq!(clip_img.pixel(30, 15), Some((0, 0, 0)));
    assert_eq!(clip_img.pixel(30, 45), Some((0, 0, 0)));
    assert_eq!(clip_img.pixel(30, 80), Some((128, 128, 128)));

    // 3. ls --json shows redacted: 2 and outgoing path; last --path returns redacted, --original kept.
    let ls = r.run(&["ls", "--json"]);
    let list: serde_json::Value = serde_json::from_slice(&ls.stdout).unwrap();
    assert_eq!(list[0]["redacted"], 2);
    let out_reply = r.request(&Request::Outgoing {
        id,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(out_reply.ok);
    assert_eq!(out_reply.redacted, 2);
    let red_path = PathBuf::from(out_reply.path.unwrap());
    assert!(red_path.starts_with(r.root.join("cache/redacted")));
    assert_ne!(red_path, kept_path);
    assert_eq!(
        PathBuf::from(list[0]["outgoing"].as_str().unwrap()),
        red_path
    );
    let last_out = r.run(&["last", "--path"]);
    assert_eq!(
        PathBuf::from(String::from_utf8_lossy(&last_out.stdout).trim()),
        red_path
    );
    let last_orig = r.run(&["last", "--path", "--original"]);
    assert_eq!(
        PathBuf::from(String::from_utf8_lossy(&last_orig.stdout).trim()),
        kept_path
    );

    // 5. current.png links to the redacted copy.
    assert_eq!(
        std::fs::read_link(r.root.join("downloads/current.png")).unwrap(),
        red_path
    );

    // 6. Answering an agent request hands the agent the redacted PNG path.
    let ask = r.spawn(&["request", "check this", "--timeout", "60s", "--json"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.snapshot().asks.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(30));
    }
    let ask_id = r.snapshot().asks[0].id;
    assert!(
        r.request(&Request::Answer {
            ask: ask_id,
            shot: id
        })
        .ok
    );
    let (code, ask_out, ask_err) = done(ask);
    assert_eq!(code, Some(0), "{ask_err}");
    let ask_json: serde_json::Value = serde_json::from_str(&ask_out).unwrap();
    assert_eq!(PathBuf::from(ask_json["path"].as_str().unwrap()), red_path);

    // 7. After broker stops (grant expires), persisted redactions stay active.
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = srv.join();
    let _ = std::fs::remove_file(&sock);
    let out_after = r.request(&Request::Outgoing {
        id,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(out_after.ok);
    assert_eq!(out_after.redacted, 2);
    assert_eq!(PathBuf::from(out_after.path.unwrap()), red_path);

    // 8. Second shot with no broker still catches token shapes cleanly.
    let o2 = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(o2.status.code(), Some(0));
    let shot2: serde_json::Value = serde_json::from_slice(&o2.stdout).unwrap();
    assert_eq!(shot2["redacted"], 1, "{shot2}");
    let kept2 = lineside_core::frame::load_png(Path::new(shot2["path"].as_str().unwrap())).unwrap();
    assert_eq!(kept2.pixel(30, 15), Some((128, 128, 128)));
    assert!(clipboard(&r, |c| {
        lineside_core::frame::load_png_bytes(c).is_ok_and(|img| {
            img.pixel(30, 15) == Some((0, 0, 0)) && img.pixel(30, 45) == Some((128, 128, 128))
        })
    }));

    // 9. Post-edit relink: cropping shot2 to exclude the token updates current.png on next Outgoing.
    let id2 = shot2["id"].as_u64().unwrap();
    let kept2_path = PathBuf::from(shot2["path"].as_str().unwrap());
    let m2 = lineside_core::paths::file_mtime_ms(&kept2_path);
    std::thread::sleep(Duration::from_millis(20));
    let clean_img = lineside_core::frame::Image {
        width: 80,
        height: 50,
        rgb: vec![99; 80 * 50 * 3],
    };
    lineside_core::frame::save_png(&clean_img, &kept2_path).unwrap();
    script(
        &r.root.join("bin/tesseract"),
        "#!/bin/sh\ncat > /dev/null\nprintf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n\
5\\t1\\t1\\t1\\t1\\t1\\t60\\t255\\t120\\t30\\t95\\tclean\\n'\n",
    );
    let edited_reply = r.request(&Request::Outgoing {
        id: id2,
        edited: true,
        crop: Some(Rect::new(110, 40, 80, 50)),
        base_size: Some((200, 100)),
        base_mtime: Some(m2),
    });
    assert!(edited_reply.ok);
    assert_eq!(edited_reply.redacted, 0);
    assert_eq!(
        PathBuf::from(edited_reply.path.unwrap()),
        kept2_path,
        "clean edit returns kept path"
    );
    assert_eq!(
        std::fs::read_link(r.root.join("downloads/current.png")).unwrap(),
        kept2_path,
        "current.png relinks after edit"
    );

    // 10. ls --text --json masks detected secrets (both shape and broker hits).
    let ls_text = r.run(&["ls", "--text", "hello", "--json"]);
    assert_eq!(ls_text.status.code(), Some(0));
    let text_rows: serde_json::Value = serde_json::from_slice(&ls_text.stdout).unwrap();
    let masked_text = text_rows[0]["text"].as_str().unwrap();
    assert!(masked_text.contains("[redacted]"), "{masked_text}");
    assert!(masked_text.contains("hello"), "{masked_text}");
    assert!(!masked_text.contains("ghp_"), "{masked_text}");
    assert!(!masked_text.contains("custom_grant"), "{masked_text}");

    // 11. Fail closed: if cache/redacted cannot be written, withhold outgoing copy instead of leaking.
    script(
        &r.root.join("bin/tesseract"),
        "#!/bin/sh\ncat > /dev/null\nprintf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n\
5\\t1\\t1\\t1\\t1\\t1\\t60\\t60\\t180\\t30\\t95\\tghp_1234567890abcdefghijklmnopqrstuvwx12\\n'\n",
    );
    let red_dir = r.root.join("cache/redacted");
    std::fs::create_dir_all(&red_dir).unwrap();
    let red_bak = r.root.join("cache/redacted.bak");
    std::fs::rename(&red_dir, &red_bak).unwrap();
    std::fs::write(&red_dir, b"not-a-dir").unwrap();
    let _ = std::fs::remove_file(r.root.join("clipboard"));
    let o3 = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(o3.status.code(), Some(0));
    let shot3: serde_json::Value = serde_json::from_slice(&o3.stdout).unwrap();
    let id3 = shot3["id"].as_u64().unwrap();
    let kept3 = PathBuf::from(shot3["path"].as_str().unwrap());
    assert!(kept3.exists(), "kept shot is still saved");
    assert!(
        !r.root.join("clipboard").exists(),
        "clipboard must stay empty when redaction fails"
    );
    assert!(
        std::fs::read_link(r.root.join("downloads/current.png")).is_err(),
        "current.png must not link to unredacted original"
    );
    let out3 = r.request(&Request::Outgoing {
        id: id3,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(!out3.ok, "Outgoing must fail closed: {out3:?}");
    let _ = std::fs::remove_file(&red_dir);
    std::fs::rename(&red_bak, &red_dir).unwrap();
    // R6: once painting succeeds again, Outgoing restores current.png.
    let out3_ok = r.request(&Request::Outgoing {
        id: id3,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(
        out3_ok.ok,
        "Outgoing must recover after cache restored: {out3_ok:?}"
    );
    let red3 = PathBuf::from(out3_ok.path.unwrap());
    assert_eq!(
        std::fs::read_link(r.root.join("downloads/current.png")).unwrap(),
        red3,
        "current.png must be restored after paint failure clears"
    );

    // 12. Fail closed when installed tesseract crashes on a never-scanned shot.
    script(
        &r.root.join("bin/tesseract"),
        "#!/bin/sh\ncat > /dev/null\nexit 1\n",
    );
    let _ = std::fs::remove_file(r.root.join("clipboard"));
    let o4 = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(o4.status.code(), Some(0));
    let shot4: serde_json::Value = serde_json::from_slice(&o4.stdout).unwrap();
    let id4 = shot4["id"].as_u64().unwrap();
    assert!(PathBuf::from(shot4["path"].as_str().unwrap()).exists());
    assert!(
        !r.root.join("clipboard").exists(),
        "clipboard must stay empty when OCR crashes"
    );
    assert!(
        std::fs::read_link(r.root.join("downloads/current.png")).is_err(),
        "current.png must be removed when OCR crashes"
    );
    let out4 = r.request(&Request::Outgoing {
        id: id4,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(!out4.ok, "Outgoing must refuse after OCR crash: {out4:?}");

    // 13. Offline `last --path` on an unscanned shot starts the daemon and redacts it.
    let _ = r.request(&Request::Quit);
    if let Some(mut d) = r.daemon.take() {
        let _ = d.wait();
    }
    let ls_offline = r.run(&["ls", "--json"]);
    let offline_rows: serde_json::Value = serde_json::from_slice(&ls_offline.stdout).unwrap();
    assert_eq!(offline_rows[0]["unscanned"], true, "{offline_rows}");
    script(
        &r.root.join("bin/tesseract"),
        "#!/bin/sh\ncat > /dev/null\nprintf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n\
5\\t1\\t1\\t1\\t1\\t1\\t60\\t60\\t180\\t30\\t95\\tghp_1234567890abcdefghijklmnopqrstuvwx12\\n'\n",
    );
    let last_rescan = r.run(&["last", "--path"]);
    assert_eq!(
        last_rescan.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&last_rescan.stderr)
    );
    let rescanned = PathBuf::from(String::from_utf8_lossy(&last_rescan.stdout).trim());
    assert!(
        rescanned.starts_with(r.root.join("cache/redacted")),
        "expected redacted copy from auto-started daemon, got {rescanned:?}"
    );
    let _ = r.request(&Request::Quit);
    let stop_deadline = Instant::now() + Duration::from_secs(5);
    while UnixStream::connect(r.root.join("run/lineside.sock")).is_ok()
        && Instant::now() < stop_deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }

    // 14. R3: turning redact on while daemon is down still catches shots whose
    // words were cached under redact = false (empty boxes).
    std::fs::write(
        r.root.join("config/config.toml"),
        "[shots]\nredact = false\n",
    )
    .unwrap();
    r.up();
    let o5 = r.run(&["monitor", "--focused", "--json"]);
    assert_eq!(o5.status.code(), Some(0));
    let shot5: serde_json::Value = serde_json::from_slice(&o5.stdout).unwrap();
    let id5 = shot5["id"].as_u64().unwrap();
    let mut cached_unredacted = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let store = lineside_core::store::Store::open_read(&r.root.join("state/shelf.db"))
            .unwrap()
            .unwrap();
        if let Some(sc) = store.scan_state(id5).unwrap()
            && sc.words.is_some()
            && sc.mtime > 0
        {
            assert!(sc.boxes.is_empty());
            cached_unredacted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(
        cached_unredacted,
        "read_texts should cache words even when redact = false"
    );
    let _ = r.request(&Request::Quit);
    if let Some(mut d) = r.daemon.take() {
        let _ = d.wait();
    }
    std::fs::write(r.root.join("config/config.toml"), "").unwrap();
    let ls_r3 = r.run(&["ls", "--json"]);
    let r3_rows: serde_json::Value = serde_json::from_slice(&ls_r3.stdout).unwrap();
    assert_eq!(r3_rows[0]["unscanned"], true, "{r3_rows}");
    assert!(r3_rows[0].get("outgoing").is_none(), "{r3_rows}");
    let last_r3 = r.run(&["last", "--path"]);
    assert_eq!(
        last_r3.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&last_r3.stderr)
    );
    let r3_path = PathBuf::from(String::from_utf8_lossy(&last_r3.stdout).trim());
    assert!(
        r3_path.starts_with(r.root.join("cache/redacted")),
        "expected redacted copy after enabling redact, got {r3_path:?}"
    );
    let _ = r.request(&Request::Quit);
}

#[test]
fn copy_requests_validate_and_fallback_to_wl_copy() {
    let mut r = Rig::new("copy", "[shots]\nread_text = false\n");
    let shot = r.root.join("sample.png");
    let img = lineside_core::frame::Image {
        width: 2,
        height: 2,
        rgb: vec![10; 12],
    };
    lineside_core::frame::save_png(&img, &shot).unwrap();
    r.up();

    // Missing file and directory are rejected.
    let missing = r.request(&Request::CopyImage {
        path: r.root.join("nope.png").display().to_string(),
    });
    assert!(!missing.ok, "missing file should fail: {missing:?}");
    let dir = r.request(&Request::CopyImage {
        path: r.root.join("shots").display().to_string(),
    });
    assert!(!dir.ok, "directory should fail: {dir:?}");

    // Valid PNG falls back to fake wl-copy when headless.
    let ok_img = r.request(&Request::CopyImage {
        path: shot.display().to_string(),
    });
    assert!(ok_img.ok, "{ok_img:?}");
    let want = std::fs::read(&shot).unwrap();
    assert!(clipboard(&r, |c| c == want));

    // Oversized text (>16 MiB) is rejected; normal text succeeds.
    let too_big = r.request(&Request::CopyText {
        text: "a".repeat(16 * 1024 * 1024 + 1),
    });
    assert!(!too_big.ok, "oversized text should fail: {too_big:?}");
    let ok_txt = r.request(&Request::CopyText {
        text: "hello lineside".into(),
    });
    assert!(ok_txt.ok, "{ok_txt:?}");
    assert!(clipboard(&r, |c| c == b"hello lineside"));
}

#[test]
fn doctor_exits_zero_without_external_clis() {
    let mut r = Rig::new("doctor", "[shots]\nread_text = false\n");
    let empty_bin = r.root.join("empty-bin");
    std::fs::create_dir_all(&empty_bin).unwrap();
    r.up();

    let mut cmd = r.command(&["doctor", "--json"]);
    cmd.env("PATH", &empty_bin);
    let o = cmd.output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    let names: Vec<&str> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["name"].as_str())
        .collect();
    for expected in ["capture", "clipboard", "editor", "daemon"] {
        assert!(
            names.contains(&expected),
            "missing doctor check {expected}: {v}"
        );
    }
}

#[test]
fn outgoing_stale_dimensions_preserves_saved_redactions_and_edited_clears_metadata() {
    use lineside_core::mark::Mark;
    use lineside_core::model::Shot;
    use lineside_core::redact::RedactBox;
    use lineside_core::store::Store;

    // 1. redact = true: stale width/height with matching words_mtime must update
    //    size without wiping saved broker redactions when no broker is reachable.
    let mut r = Rig::new("stale-dims", "[shots]\nredact = true\nread_text = false\n");
    let ocr_fail_flag = r.root.join("ocr-fail");
    script(
        &r.root.join("bin/tesseract"),
        &format!(
            "#!/bin/sh\ncat > /dev/null\nif [ -f '{}' ]; then exit 1; fi\nprintf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n'\n",
            ocr_fail_flag.display()
        ),
    );
    let shot_path = r.root.join("shots/broker.png");
    std::fs::create_dir_all(shot_path.parent().unwrap()).unwrap();
    let img = lineside_core::frame::Image {
        width: 200,
        height: 100,
        rgb: vec![128; 200 * 100 * 3],
    };
    lineside_core::frame::save_png(&img, &shot_path).unwrap();
    let mtime = lineside_core::paths::file_mtime_ms(&shot_path);
    let store = Store::open(&r.root.join("state/shelf.db")).unwrap();
    let shot = Shot {
        path: shot_path.display().to_string(),
        at: mtime,
        width: 150, // stale width (actual PNG is 200x100)
        height: 100,
        mode: "region".into(),
        ..Default::default()
    };
    let id = store.insert(&shot).unwrap();
    let box1 = RedactBox {
        x: 10,
        y: 10,
        w: 40,
        h: 20,
    };
    store
        .set_scan(id, "custom_grant", &[], mtime, &[box1])
        .unwrap();
    drop(store);

    r.up();
    let first = r.request(&Request::Outgoing {
        id,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(first.ok, "{first:?}");
    assert_eq!(first.redacted, 1, "{first:?}");
    let second = r.request(&Request::Outgoing {
        id,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(second.ok, "{second:?}");
    assert_eq!(second.redacted, 1, "{second:?}");
    // An editor exiting cleanly without changing the file must keep saved redactions.
    let noop_edit = r.request(&Request::Outgoing {
        id,
        edited: true,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(noop_edit.ok, "{noop_edit:?}");
    assert_eq!(noop_edit.redacted, 1, "{noop_edit:?}");
    assert_ne!(
        PathBuf::from(noop_edit.path.unwrap()),
        shot_path,
        "unchanged edited=true must not return unredacted original"
    );
    let checked = Store::open_read(&r.root.join("state/shelf.db"))
        .unwrap()
        .unwrap()
        .get(id)
        .unwrap()
        .unwrap();
    assert_eq!(checked.width, 200);
    assert_eq!(checked.height, 100);

    // Same-size rewrite with expired/absent broker keeps persisted broker box.
    std::thread::sleep(Duration::from_millis(20));
    let same_size = lineside_core::frame::Image {
        width: 200,
        height: 100,
        rgb: vec![180; 200 * 100 * 3],
    };
    lineside_core::frame::save_png(&same_size, &shot_path).unwrap();
    let same_edit = r.request(&Request::Outgoing {
        id,
        edited: true,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(same_edit.ok, "{same_edit:?}");
    assert_eq!(same_edit.redacted, 1, "{same_edit:?}");
    let same_out = PathBuf::from(same_edit.path.unwrap());
    assert_ne!(same_out, shot_path);
    assert_eq!(
        lineside_core::frame::load_png(&same_out)
            .unwrap()
            .pixel(10, 10),
        Some((0, 0, 0))
    );

    // Built-in crop shifts persisted broker box accurately when base matches.
    let same_mtime = lineside_core::paths::file_mtime_ms(&shot_path);
    std::thread::sleep(Duration::from_millis(20));
    let cropped = lineside_core::frame::Image {
        width: 100,
        height: 80,
        rgb: vec![190; 100 * 80 * 3],
    };
    lineside_core::frame::save_png(&cropped, &shot_path).unwrap();
    let crop_rect = lineside_core::geom::Rect::new(5, 5, 100, 80);
    let crop_edit = r.request(&Request::Outgoing {
        id,
        edited: true,
        crop: Some(crop_rect),
        base_size: Some((200, 100)),
        base_mtime: Some(same_mtime),
    });
    assert!(crop_edit.ok, "{crop_edit:?}");
    assert_eq!(crop_edit.redacted, 1, "{crop_edit:?}");
    let crop_out = PathBuf::from(crop_edit.path.unwrap());
    assert_eq!(
        lineside_core::frame::load_png(&crop_out)
            .unwrap()
            .pixel(5, 5),
        Some((0, 0, 0))
    );

    // External unknown resize while holding persisted broker box refuses fail-closed
    // on the first AND subsequent requests, leaving old metadata intact.
    std::thread::sleep(Duration::from_millis(20));
    let resized = lineside_core::frame::Image {
        width: 80,
        height: 60,
        rgb: vec![200; 80 * 60 * 3],
    };
    lineside_core::frame::save_png(&resized, &shot_path).unwrap();
    let unknown_resize = r.request(&Request::Outgoing {
        id,
        edited: true,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(
        !unknown_resize.ok,
        "unknown resize with persisted secret boxes must refuse: {unknown_resize:?}"
    );
    let repeat_false = r.request(&Request::Outgoing {
        id,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(
        !repeat_false.ok,
        "repeat edited=false after unknown resize must still refuse: {repeat_false:?}"
    );
    let repeat_true = r.request(&Request::Outgoing {
        id,
        edited: true,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(
        !repeat_true.ok,
        "repeat edited=true after unknown resize must still refuse: {repeat_true:?}"
    );
    let ro = Store::open_read(&r.root.join("state/shelf.db"))
        .unwrap()
        .unwrap();
    let kept_row = ro.get(id).unwrap().unwrap();
    assert_eq!(kept_row.width, 100);
    assert_eq!(kept_row.height, 80);
    let kept_scan = ro.scan_state(id).unwrap().unwrap();
    assert_eq!(kept_scan.boxes.len(), 1);
    assert!(kept_scan.mtime > 0);
    assert!(kept_scan.words.is_some());
    drop(ro);

    // Same-size edit: OCR failure refuses without mutating DB, recovery keeps redaction.
    let p_same = r.root.join("shots/same-ocr-recover.png");
    lineside_core::frame::save_png(&img, &p_same).unwrap();
    let m0 = lineside_core::paths::file_mtime_ms(&p_same);
    let store_rw = Store::open(&r.root.join("state/shelf.db")).unwrap();
    let id_same = store_rw
        .insert(&Shot {
            path: p_same.display().to_string(),
            at: m0,
            width: 200,
            height: 100,
            mode: "region".into(),
            ..Default::default()
        })
        .unwrap();
    store_rw
        .set_scan(id_same, "custom_grant", &[], m0, &[box1])
        .unwrap();
    std::fs::write(&ocr_fail_flag, b"1").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    lineside_core::frame::save_png(&same_size, &p_same).unwrap();
    let same_fail = r.request(&Request::Outgoing {
        id: id_same,
        edited: true,
        crop: None,
        base_size: Some((200, 100)),
        base_mtime: Some(m0),
    });
    assert!(!same_fail.ok, "OCR failure must refuse: {same_fail:?}");
    let _ = std::fs::remove_file(&ocr_fail_flag);
    let same_recover = r.request(&Request::Outgoing {
        id: id_same,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(same_recover.ok, "{same_recover:?}");
    assert_eq!(same_recover.redacted, 1, "{same_recover:?}");
    let same_rec_out = PathBuf::from(same_recover.path.unwrap());
    assert_ne!(same_rec_out, p_same);
    assert_eq!(
        lineside_core::frame::load_png(&same_rec_out)
            .unwrap()
            .pixel(10, 10),
        Some((0, 0, 0))
    );

    // Built-in crop: OCR failure keeps old metadata, rejects mismatched base,
    // and succeeds when Retry Copy forwards the original base size and mtime.
    let p_crop = r.root.join("shots/crop-ocr-recover.png");
    lineside_core::frame::save_png(&img, &p_crop).unwrap();
    let c0 = lineside_core::paths::file_mtime_ms(&p_crop);
    let id_crop = store_rw
        .insert(&Shot {
            path: p_crop.display().to_string(),
            at: c0,
            width: 200,
            height: 100,
            mode: "region".into(),
            ..Default::default()
        })
        .unwrap();
    store_rw
        .set_scan(id_crop, "custom_grant", &[], c0, &[box1])
        .unwrap();
    std::fs::write(&ocr_fail_flag, b"1").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    lineside_core::frame::save_png(&cropped, &p_crop).unwrap();
    let c1 = lineside_core::paths::file_mtime_ms(&p_crop);
    let crop_fail = r.request(&Request::Outgoing {
        id: id_crop,
        edited: true,
        crop: Some(crop_rect),
        base_size: Some((200, 100)),
        base_mtime: Some(c0),
    });
    assert!(!crop_fail.ok, "crop OCR failure must refuse: {crop_fail:?}");
    let _ = std::fs::remove_file(&ocr_fail_flag);
    let crop_repeat_plain = r.request(&Request::Outgoing {
        id: id_crop,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(
        !crop_repeat_plain.ok,
        "plain outgoing after failed crop must still refuse: {crop_repeat_plain:?}"
    );
    let crop_bad_size = r.request(&Request::Outgoing {
        id: id_crop,
        edited: true,
        crop: Some(crop_rect),
        base_size: Some((100, 80)),
        base_mtime: Some(c1),
    });
    assert!(
        !crop_bad_size.ok,
        "crop with wrong base_size must refuse: {crop_bad_size:?}"
    );
    let crop_bad_mtime = r.request(&Request::Outgoing {
        id: id_crop,
        edited: true,
        crop: Some(crop_rect),
        base_size: Some((200, 100)),
        base_mtime: Some(c0 + 1),
    });
    assert!(
        !crop_bad_mtime.ok,
        "crop with wrong base_mtime must refuse: {crop_bad_mtime:?}"
    );
    let crop_retry = r.request(&Request::Outgoing {
        id: id_crop,
        edited: true,
        crop: Some(crop_rect),
        base_size: Some((200, 100)),
        base_mtime: Some(c0),
    });
    assert!(crop_retry.ok, "{crop_retry:?}");
    assert_eq!(crop_retry.redacted, 1, "{crop_retry:?}");
    let crop_retry_out = PathBuf::from(crop_retry.path.unwrap());
    assert_eq!(
        lineside_core::frame::load_png(&crop_retry_out)
            .unwrap()
            .pixel(5, 5),
        Some((0, 0, 0))
    );

    // Unresolved safeguard: words=NULL, words_mtime=0, !boxes.is_empty() refuses fail-closed.
    let p_unres = r.root.join("shots/unresolved.png");
    lineside_core::frame::save_png(&img, &p_unres).unwrap();
    let u0 = lineside_core::paths::file_mtime_ms(&p_unres);
    let id_unres = store_rw
        .insert(&Shot {
            path: p_unres.display().to_string(),
            at: u0,
            width: 200,
            height: 100,
            mode: "region".into(),
            ..Default::default()
        })
        .unwrap();
    store_rw
        .set_scan(id_unres, "custom_grant", &[], u0, &[box1])
        .unwrap();
    store_rw.mark_edited(id_unres, 200, 100, false).unwrap();
    drop(store_rw);
    let unres = r.request(&Request::Outgoing {
        id: id_unres,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(!unres.ok, "unresolved row must refuse: {unres:?}");
    let ro_unres = Store::open_read(&r.root.join("state/shelf.db"))
        .unwrap()
        .unwrap();
    assert_eq!(
        ro_unres.scan_state(id_unres).unwrap().unwrap().boxes.len(),
        1
    );
    drop(ro_unres);

    // 2. redact = false: edited = true clears text and marks even when words_mtime == 0.
    let mut r2 = Rig::new(
        "edited-no-mtime",
        "[shots]\nredact = false\nread_text = false\n",
    );
    let p2 = r2.root.join("shots/legacy.png");
    std::fs::create_dir_all(p2.parent().unwrap()).unwrap();
    lineside_core::frame::save_png(&img, &p2).unwrap();
    let store2 = Store::open(&r2.root.join("state/shelf.db")).unwrap();
    let id2 = store2
        .insert(&Shot {
            path: p2.display().to_string(),
            at: 1000,
            width: 200,
            height: 100,
            mode: "region".into(),
            marks: vec![Mark::Arrow {
                from: (1, 1),
                to: (10, 10),
            }],
            ..Default::default()
        })
        .unwrap();
    store2.set_text(id2, "secret text").unwrap();
    drop(store2);

    r2.up();
    let res = r2.request(&Request::Outgoing {
        id: id2,
        edited: true,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(res.ok, "{res:?}");
    let s2 = Store::open_read(&r2.root.join("state/shelf.db"))
        .unwrap()
        .unwrap();
    assert_eq!(s2.text(id2).unwrap(), None);
    assert!(s2.get(id2).unwrap().unwrap().marks.is_empty());
}

#[test]
fn annotated_shape_secret_keeps_redaction_when_ocr_drops_it() {
    use lineside_core::model::Shot;
    use lineside_core::store::Store;

    let mut r = Rig::new(
        "annotated-shape",
        "[shots]\nredact = true\nread_text = false\n",
    );
    let ocr_fail_flag = r.root.join("ocr-fail");
    let ocr_empty_flag = r.root.join("ocr-empty");
    // On a 200x100 frame (factor = 3, margin = 30), orig (10,10,60,10) maps to prepped (60,60,180,30).
    script(
        &r.root.join("bin/tesseract"),
        &format!(
            "#!/bin/sh\ncat > /dev/null\n\
if [ -f '{}' ]; then exit 1; fi\n\
printf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n'\n\
if [ -f '{}' ]; then exit 0; fi\n\
printf '5\\t1\\t1\\t1\\t1\\t1\\t60\\t60\\t180\\t30\\t95\\tghp_1234567890abcdefghijklmnopqrstuvwx12\\n'\n",
            ocr_fail_flag.display(),
            ocr_empty_flag.display()
        ),
    );
    let img = lineside_core::frame::Image {
        width: 200,
        height: 100,
        rgb: vec![160; 200 * 100 * 3],
    };
    let p1 = r.root.join("shots/tok1.png");
    std::fs::create_dir_all(p1.parent().unwrap()).unwrap();
    lineside_core::frame::save_png(&img, &p1).unwrap();
    let m0 = lineside_core::paths::file_mtime_ms(&p1);
    let store = Store::open(&r.root.join("state/shelf.db")).unwrap();
    let id1 = store
        .insert(&Shot {
            path: p1.display().to_string(),
            at: m0,
            width: 200,
            height: 100,
            mode: "region".into(),
            ..Default::default()
        })
        .unwrap();
    let p2 = r.root.join("shots/tok2.png");
    lineside_core::frame::save_png(&img, &p2).unwrap();
    let m2_init = lineside_core::paths::file_mtime_ms(&p2);
    let id2 = store
        .insert(&Shot {
            path: p2.display().to_string(),
            at: m2_init,
            width: 200,
            height: 100,
            mode: "region".into(),
            ..Default::default()
        })
        .unwrap();
    drop(store);

    r.up();
    let init1 = r.request(&Request::Outgoing {
        id: id1,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(init1.ok, "{init1:?}");
    assert_eq!(init1.redacted, 1, "{init1:?}");

    // 1. Same-size built-in annotation save keeps shape box when OCR drops the token.
    std::fs::write(&ocr_empty_flag, b"1").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let annotated = lineside_core::frame::Image {
        width: 200,
        height: 100,
        rgb: vec![170; 200 * 100 * 3],
    };
    lineside_core::frame::save_png(&annotated, &p1).unwrap();
    let builtin_save = r.request(&Request::Outgoing {
        id: id1,
        edited: true,
        crop: None,
        base_size: Some((200, 100)),
        base_mtime: Some(m0),
    });
    assert!(builtin_save.ok, "{builtin_save:?}");
    assert_eq!(builtin_save.redacted, 1, "{builtin_save:?}");
    let out1 = PathBuf::from(builtin_save.path.unwrap());
    assert_ne!(out1, p1);
    assert_eq!(
        lineside_core::frame::load_png(&out1).unwrap().pixel(10, 10),
        Some((0, 0, 0))
    );

    // 2. Same-size external save keeps shape box when OCR drops the token.
    std::thread::sleep(Duration::from_millis(20));
    let ext_save = lineside_core::frame::Image {
        width: 200,
        height: 100,
        rgb: vec![180; 200 * 100 * 3],
    };
    lineside_core::frame::save_png(&ext_save, &p1).unwrap();
    let ext_res = r.request(&Request::Outgoing {
        id: id1,
        edited: true,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(ext_res.ok, "{ext_res:?}");
    assert_eq!(ext_res.redacted, 1, "{ext_res:?}");
    let out2 = PathBuf::from(ext_res.path.unwrap());
    assert_eq!(
        lineside_core::frame::load_png(&out2).unwrap().pixel(10, 10),
        Some((0, 0, 0))
    );

    // 3. Built-in crop cutting off prefix shifts and keeps the shape box.
    let m_before = lineside_core::paths::file_mtime_ms(&p1);
    std::thread::sleep(Duration::from_millis(20));
    let cropped = lineside_core::frame::Image {
        width: 150,
        height: 80,
        rgb: vec![190; 150 * 80 * 3],
    };
    lineside_core::frame::save_png(&cropped, &p1).unwrap();
    let crop_res = r.request(&Request::Outgoing {
        id: id1,
        edited: true,
        crop: Some(Rect::new(5, 5, 150, 80)),
        base_size: Some((200, 100)),
        base_mtime: Some(m_before),
    });
    assert!(crop_res.ok, "{crop_res:?}");
    assert_eq!(crop_res.redacted, 1, "{crop_res:?}");
    let out3 = PathBuf::from(crop_res.path.unwrap());
    assert_eq!(
        lineside_core::frame::load_png(&out3).unwrap().pixel(5, 5),
        Some((0, 0, 0))
    );

    // 4. Built-in crop excluding the token completely drops its redaction cleanly.
    let _ = std::fs::remove_file(&ocr_empty_flag);
    let init2 = r.request(&Request::Outgoing {
        id: id2,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(init2.ok, "{init2:?}");
    assert_eq!(init2.redacted, 1, "{init2:?}");
    std::fs::write(&ocr_empty_flag, b"1").unwrap();
    let m2 = lineside_core::paths::file_mtime_ms(&p2);
    std::thread::sleep(Duration::from_millis(20));
    let excl = lineside_core::frame::Image {
        width: 80,
        height: 50,
        rgb: vec![200; 80 * 50 * 3],
    };
    lineside_core::frame::save_png(&excl, &p2).unwrap();
    let excl_res = r.request(&Request::Outgoing {
        id: id2,
        edited: true,
        crop: Some(Rect::new(110, 40, 80, 50)),
        base_size: Some((200, 100)),
        base_mtime: Some(m2),
    });
    assert!(excl_res.ok, "{excl_res:?}");
    assert_eq!(excl_res.redacted, 0, "{excl_res:?}");

    let insert_shape_shot = |name: &str| -> (u64, PathBuf, u64) {
        let p = r.root.join(format!("shots/{name}.png"));
        lineside_core::frame::save_png(&img, &p).unwrap();
        let m = lineside_core::paths::file_mtime_ms(&p);
        let st = Store::open(&r.root.join("state/shelf.db")).unwrap();
        let id = st
            .insert(&Shot {
                path: p.display().to_string(),
                at: m,
                width: 200,
                height: 100,
                mode: "region".into(),
                ..Default::default()
            })
            .unwrap();
        drop(st);
        let _ = std::fs::remove_file(&ocr_fail_flag);
        let _ = std::fs::remove_file(&ocr_empty_flag);
        let init = r.request(&Request::Outgoing {
            id,
            edited: false,
            crop: None,
            base_size: None,
            base_mtime: None,
        });
        assert!(init.ok, "{init:?}");
        assert_eq!(init.redacted, 1, "{init:?}");
        (id, p, m)
    };

    // 5. Trace A: OCR fails after built-in save, later plain edited=false keeps shape box.
    let (id_a, p_a, m_a) = insert_shape_shot("trace-a");
    std::fs::write(&ocr_fail_flag, b"1").unwrap();
    std::fs::write(&ocr_empty_flag, b"1").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    lineside_core::frame::save_png(&annotated, &p_a).unwrap();
    let fail_a = r.request(&Request::Outgoing {
        id: id_a,
        edited: true,
        crop: None,
        base_size: Some((200, 100)),
        base_mtime: Some(m_a),
    });
    assert!(!fail_a.ok, "Trace A OCR failure must refuse: {fail_a:?}");
    let _ = std::fs::remove_file(&ocr_fail_flag);
    let plain_a = r.request(&Request::Outgoing {
        id: id_a,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(plain_a.ok, "{plain_a:?}");
    assert_eq!(plain_a.redacted, 1, "{plain_a:?}");
    let out_a = PathBuf::from(plain_a.path.unwrap());
    assert_ne!(out_a, p_a);
    assert_eq!(
        lineside_core::frame::load_png(&out_a)
            .unwrap()
            .pixel(10, 10),
        Some((0, 0, 0))
    );

    // 6. Trace B: crop refused on wrong base_mtime, plain edited=false still refuses, retry succeeds.
    let (id_b, p_b, m_b) = insert_shape_shot("trace-b");
    std::fs::write(&ocr_empty_flag, b"1").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    lineside_core::frame::save_png(&cropped, &p_b).unwrap();
    let crop_b = Rect::new(5, 5, 150, 80);
    let bad_b = r.request(&Request::Outgoing {
        id: id_b,
        edited: true,
        crop: Some(crop_b),
        base_size: Some((200, 100)),
        base_mtime: Some(m_b + 1),
    });
    assert!(
        !bad_b.ok,
        "Trace B mismatched base_mtime must refuse: {bad_b:?}"
    );
    let plain_b = r.request(&Request::Outgoing {
        id: id_b,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(
        !plain_b.ok,
        "Trace B plain request after refused crop must still refuse: {plain_b:?}"
    );
    let retry_b = r.request(&Request::Outgoing {
        id: id_b,
        edited: true,
        crop: Some(crop_b),
        base_size: Some((200, 100)),
        base_mtime: Some(m_b),
    });
    assert!(retry_b.ok, "{retry_b:?}");
    assert_eq!(retry_b.redacted, 1, "{retry_b:?}");
    let out_b = PathBuf::from(retry_b.path.unwrap());
    assert_eq!(
        lineside_core::frame::load_png(&out_b).unwrap().pixel(5, 5),
        Some((0, 0, 0))
    );

    // 7. Trace C: external editor saved same-size while still open; plain edited=false keeps shape box.
    let (id_c, p_c, _) = insert_shape_shot("trace-c");
    std::fs::write(&ocr_empty_flag, b"1").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    lineside_core::frame::save_png(&annotated, &p_c).unwrap();
    let plain_c = r.request(&Request::Outgoing {
        id: id_c,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(plain_c.ok, "{plain_c:?}");
    assert_eq!(plain_c.redacted, 1, "{plain_c:?}");
    let out_c = PathBuf::from(plain_c.path.unwrap());
    assert_ne!(out_c, p_c);
    assert_eq!(
        lineside_core::frame::load_png(&out_c)
            .unwrap()
            .pixel(10, 10),
        Some((0, 0, 0))
    );

    // 8. R7-S2: external crop of shape-only shot refuses on edited=true and repeat edited=false.
    let (id_s2, p_s2, _) = insert_shape_shot("trace-s2");
    std::fs::write(&ocr_empty_flag, b"1").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    lineside_core::frame::save_png(&cropped, &p_s2).unwrap();
    let s2_true = r.request(&Request::Outgoing {
        id: id_s2,
        edited: true,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(
        !s2_true.ok,
        "R7-S2 external crop of shape-only shot must refuse (edited=true): {s2_true:?}"
    );
    let s2_false = r.request(&Request::Outgoing {
        id: id_s2,
        edited: false,
        crop: None,
        base_size: None,
        base_mtime: None,
    });
    assert!(
        !s2_false.ok,
        "R7-S2 external crop of shape-only shot must refuse (edited=false): {s2_false:?}"
    );
}
