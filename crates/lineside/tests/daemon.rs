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
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .env_remove("XDPH_WINDOW_SHARING_LIST");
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
