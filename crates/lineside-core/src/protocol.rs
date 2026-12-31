//! The daemon socket: newline-delimited JSON, one request per line, the
//! same shapes as the other Lamproom daemons (`{"cmd":"toggle","anchor":
//! {...}}`, `{"event":"show",...}`).

use crate::Anchor;
use crate::geom::Desk;
use crate::model::{Shot, Snapshot};
use crate::pick::{Mode, Selection};
use crate::ruler::Measure;
use crate::share::Source;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SubKind {
    /// Snapshots, show/hide and picks, for the drawer and the picker.
    Board,
    /// Waybar JSON lines, already formatted.
    Bar,
}

/// The longest tesseract gets to read a shot before it is withheld: a 5120 by
/// 1440 screen full of small text takes 10 s on a busy machine.
pub const READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(45);
/// How long to wait for [`Request::Outgoing`], which may read the shot first.
pub const OUTGOING_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Snapshot,
    Subscribe {
        kind: SubKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    Toggle {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    Show {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    Hide,
    /// Reads the text in a selection (`lineside text`): the same picker as
    /// a shot, but nothing is kept; the reply carries the text.
    Text {
        mode: Mode,
        #[serde(default)]
        now: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    /// Marks a shot to keep (`lineside keep`), or not (`on: false`): tidy
    /// rules pass a kept shot by.
    Keep {
        id: u64,
        #[serde(default = "yes")]
        on: bool,
    },
    /// Runs the `[[tidy]]` rules now (`lineside tidy`); `dry_run` only
    /// says what they would do.
    Tidy {
        #[serde(default)]
        dry_run: bool,
    },
    /// Takes the last region again, with no picker (`lineside retake`); the
    /// shot pairs with the one it repeats.
    Retake {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    /// Pins a shot on screen above everything (`lineside pin`): the newest
    /// when `id` is left out.
    Pin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    /// Takes a shot (or, in colour mode, a colour, and in ruler mode, a
    /// measurement, which keep nothing) and answers when it is on the shelf.
    /// The reply waits for the pick.
    Capture {
        mode: Mode,
        /// No picker: the active window, or the focused monitor.
        #[serde(default)]
        now: bool,
        #[serde(default)]
        delay_ms: u64,
        /// The ask this shot answers; else it answers the oldest one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
        /// Names this capture for [`Request::EndShare`] cancellation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
        /// Taken for an app, through the Screenshot portal (its app id, or
        /// `app`): the shot joins the shelf and goes nowhere else.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        portal: Option<String>,
    },
    /// A selection on the live screen, no shot: for Logbook's screen
    /// recording and the share picker.
    Pick {
        mode: Mode,
        #[serde(default)]
        modes: Vec<Mode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    /// The board's answer to a pick: `None` when it was cancelled.
    Picked {
        id: u64,
        #[serde(default)]
        selection: Option<Selection>,
    },
    /// An agent asks for a shot; the reply waits for it.
    Ask {
        what: String,
        #[serde(default)]
        cwd: String,
        timeout_ms: u64,
    },
    /// Answers an ask with a shot already on the shelf.
    Answer {
        ask: u64,
        shot: u64,
    },
    Decline {
        ask: u64,
    },
    /// A portal asks what to share.
    Share(ShareAsk),
    /// The portal gave up on the share with this token: its picker closes.
    EndShare {
        token: String,
    },
    /// The drawer says whether it is open: a shot waits for it to close
    /// first, so it is not in the picture.
    Presence {
        open: bool,
    },
    /// Stops the daemon, for `lineside restart`.
    Quit,
    /// Copies an existing PNG onto the shelf with its app, title and source
    /// (`lineside add`), for Switchyard runs and Logbook frame grabs.
    Add {
        path: String,
        #[serde(default)]
        app: String,
        #[serde(default)]
        what: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    /// Resolves the outgoing path for a shot (redacted copy when secrets were
    /// detected, otherwise the kept shot).
    Outgoing {
        id: u64,
        #[serde(default)]
        edited: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        crop: Option<crate::geom::Rect>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_size: Option<(u32, u32)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_mtime: Option<u64>,
    },
    /// Copies a PNG file to the clipboard through the daemon's Wayland owner.
    CopyImage {
        path: String,
    },
    /// Copies UTF-8 text to the clipboard through the daemon's Wayland owner.
    CopyText {
        text: String,
    },
}

/// What a portal asks for a share. The reply has the selection line, and
/// the source it names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct ShareAsk {
    /// `XDPH_WINDOW_SHARING_LIST`, to name a window the way
    /// xdg-desktop-portal-hyprland knows it.
    pub windows: String,
    pub allow_token: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<Session>,
    /// What the portal can cast; every mode when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<Mode>,
    /// The app that shares, when the portal says.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app: String,
    /// What the app shared before and may share again without asking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore: Option<Source>,
    /// Names this ask for [`Request::EndShare`]. A portal that sends one
    /// knows windows by the compositor's id, not from `windows`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// The desktop session a click came from, for starting the drawer in it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Session {
    pub wayland_display: Option<String>,
    pub hyprland: Option<String>,
    pub sway: Option<String>,
    pub niri: Option<String>,
    #[serde(default)]
    pub roadbed: Option<String>,
    #[serde(default)]
    pub roadbed_shell: Option<String>,
}

impl Session {
    const VARS: [&'static str; 6] = [
        "WAYLAND_DISPLAY",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "SWAYSOCK",
        "NIRI_SOCKET",
        "ROADBED_SOCKET",
        "ROADBED_SHELL_SOCKET",
    ];

    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Option<Session> {
        let [w, h, s, n, r, rs] = Self::VARS.map(|v| get(v).filter(|v| !v.is_empty()));
        w.is_some().then_some(Session {
            wayland_display: w,
            hyprland: h,
            sway: s,
            niri: n,
            roadbed: r,
            roadbed_shell: rs,
        })
    }

    /// This process's session, or `None` outside a Wayland one.
    pub fn current() -> Option<Session> {
        Self::from_lookup(|v| std::env::var(v).ok())
    }

    /// The variables to set (or, with `None`, unset) to run something in it.
    pub fn vars(&self) -> [(&'static str, Option<&str>); 6] {
        let values = [
            self.wayland_display.as_deref(),
            self.hyprland.as_deref(),
            self.sway.as_deref(),
            self.niri.as_deref(),
            self.roadbed.as_deref(),
            self.roadbed_shell.as_deref(),
        ];
        std::array::from_fn(|i| (Self::VARS[i], values[i]))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Box<Snapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shot: Option<Box<Shot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Selection>,
    /// `#rrggbb`, from a colour pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    /// What the ruler measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure: Option<Measure>,
    /// The text read out of a selection; empty when it had none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// What a tidy moved or trashed (or, in a dry run, would).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tidied: Option<Vec<crate::tidy::Tidied>>,
    /// The share picker's line for the portal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// What that line shares, unless it is a region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// The pick was cancelled (Esc), or the ask declined: not a failure of
    /// Lineside's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    /// In a `ping` reply: the daemon's binary was replaced by an upgrade.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// Outgoing file path (redacted copy when `redacted > 0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Why a shot that was kept was not copied, linked or sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
    /// Number of secret boxes blacked out on the outgoing copy.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub redacted: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn yes() -> bool {
    true
}

impl Reply {
    pub fn ok() -> Reply {
        Reply {
            ok: true,
            ..Default::default()
        }
    }

    pub fn err(e: impl ToString) -> Reply {
        Reply {
            ok: false,
            error: Some(e.to_string()),
            ..Default::default()
        }
    }

    pub fn cancelled(why: &str) -> Reply {
        Reply {
            cancelled: true,
            ..Reply::err(why)
        }
    }
}

/// What the board is asked to show for a pick.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PickSpec {
    pub id: u64,
    pub mode: Mode,
    pub modes: Vec<Mode>,
    pub desk: Desk,
    /// The frozen desk (a PPM) to draw under the picker; none picks on the
    /// live screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<String>,
    /// A line at the top: who asked, what for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The colour (`#rrggbb`) marks are drawn in; none when no picture
    /// comes of the pick, so nothing can be drawn on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pen: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Snapshot {
        snapshot: Box<Snapshot>,
    },
    Show {
        #[serde(default)]
        anchor: Option<Anchor>,
    },
    Toggle {
        #[serde(default)]
        anchor: Option<Anchor>,
    },
    Hide,
    /// Opens the picker.
    Pick {
        pick: Box<PickSpec>,
    },
    /// Closes the picker: the pick was answered or given up.
    EndPick {
        id: u64,
    },
    /// Pins a shot on screen: its path, and the monitor to put it on
    /// (the focused one).
    Pin {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
    },
    /// The daemon is going away for good: the board exits too.
    Quit,
}

/// Sends one request and reads one reply, waiting at most `timeout`.
pub fn request_within(req: &Request, timeout: Duration) -> Result<Reply> {
    let path = crate::paths::socket_path();
    exchange(crate::transport::connect_to(&path, Some(timeout))?, req)
}

/// Sends one request and reads one reply, with the friendly error when the
/// daemon is not running.
pub fn request(req: &Request) -> Result<Reply> {
    let s = crate::transport::connect()?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    exchange(s, req)
}

/// Sends a request that waits on you (a pick, an ask) and reads its reply
/// whenever it comes.
pub fn request_waiting(req: &Request) -> Result<Reply> {
    let s = crate::transport::connect()?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    exchange(s, req)
}

fn exchange(mut s: crate::transport::Stream, req: &Request) -> Result<Reply> {
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut reader = BufReader::new(s);
    let mut out = String::new();
    reader.read_line(&mut out).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            anyhow!("the daemon did not answer")
        }
        _ => e.into(),
    })?;
    serde_json::from_str(&out).map_err(|e| anyhow!("bad reply from daemon: {e}"))
}

/// The request that subscribes, as one line with its newline.
pub fn subscribe_line(kind: SubKind) -> String {
    let mut line = serde_json::to_string(&Request::Subscribe {
        kind,
        version: Some(crate::version()),
    })
    .expect("a request always serializes");
    line.push('\n');
    line
}

/// Subscribes and yields raw lines until the daemon goes away.
pub fn subscribe_raw(kind: SubKind) -> Result<impl Iterator<Item = std::io::Result<String>>> {
    let mut s = crate::transport::connect()?;
    s.write_all(subscribe_line(kind).as_bytes())?;
    Ok(BufReader::new(s).lines())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shapes() {
        let r: Request = serde_json::from_str(r#"{"cmd":"toggle"}"#).unwrap();
        assert_eq!(
            r,
            Request::Toggle {
                anchor: None,
                session: None
            }
        );
        let r: Request = serde_json::from_str(r#"{"cmd":"capture","mode":"region"}"#).unwrap();
        assert_eq!(
            r,
            Request::Capture {
                mode: Mode::Region,
                now: false,
                delay_ms: 0,
                answer: None,
                session: None,
                token: None,
                portal: None,
            }
        );
        // What a share-pick of 0.6 sends, and what the portal does.
        let r: Request =
            serde_json::from_str(r#"{"cmd":"share","windows":"","allow_token":true}"#).unwrap();
        let ask = ShareAsk {
            allow_token: true,
            ..Default::default()
        };
        assert_eq!(r, Request::Share(ask));
        let ask = Request::Share(ShareAsk {
            modes: vec![Mode::Monitor],
            restore: Some(Source::Screen("DP-3".into())),
            token: Some("7-0".into()),
            ..Default::default()
        });
        let s = serde_json::to_string(&ask).unwrap();
        assert_eq!(
            s,
            r#"{"cmd":"share","windows":"","allow_token":false,"modes":["monitor"],"restore":{"screen":"DP-3"},"token":"7-0"}"#
        );
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), ask);
        let s = serde_json::to_string(&Request::Decline { ask: 4 }).unwrap();
        assert_eq!(s, r#"{"cmd":"decline","ask":4}"#);
        let r: Request = serde_json::from_str(r#"{"cmd":"picked","id":2}"#).unwrap();
        assert_eq!(
            r,
            Request::Picked {
                id: 2,
                selection: None
            }
        );
        let r: Request = serde_json::from_str(
            r#"{"cmd":"add","path":"/tmp/x.png","app":"switchyard","what":"forge capture","from":"yard:forge/123"}"#,
        )
        .unwrap();
        assert_eq!(
            r,
            Request::Add {
                path: "/tmp/x.png".into(),
                app: "switchyard".into(),
                what: "forge capture".into(),
                from: Some("yard:forge/123".into()),
            }
        );
        let ci = Request::CopyImage {
            path: "/tmp/shot.png".into(),
        };
        let s = serde_json::to_string(&ci).unwrap();
        assert_eq!(s, r#"{"cmd":"copy_image","path":"/tmp/shot.png"}"#);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), ci);
        let ct = Request::CopyText {
            text: "#88c0d0".into(),
        };
        let s = serde_json::to_string(&ct).unwrap();
        assert_eq!(s, r##"{"cmd":"copy_text","text":"#88c0d0"}"##);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), ct);
        let r: Request = serde_json::from_str(r#"{"cmd":"outgoing","id":1}"#).unwrap();
        assert_eq!(
            r,
            Request::Outgoing {
                id: 1,
                edited: false,
                crop: None,
                base_size: None,
                base_mtime: None,
            }
        );
        let out = Request::Outgoing {
            id: 7,
            edited: true,
            crop: Some(crate::geom::Rect::new(5, 6, 100, 80)),
            base_size: Some((200, 100)),
            base_mtime: Some(42_000),
        };
        let s = serde_json::to_string(&out).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), out);
    }

    #[test]
    fn event_shapes() {
        assert_eq!(
            serde_json::to_string(&Event::Hide).unwrap(),
            r#"{"event":"hide"}"#
        );
        assert_eq!(
            serde_json::to_string(&Reply::ok()).unwrap(),
            r#"{"ok":true}"#
        );
        let c = Reply::cancelled("cancelled");
        assert!(
            serde_json::to_string(&c)
                .unwrap()
                .contains(r#""cancelled":true"#)
        );
    }

    #[test]
    fn session_shapes_and_vars() {
        let legacy: Session = serde_json::from_str(
            r#"{"wayland_display":"wayland-1","hyprland":null,"sway":null,"niri":"/run/user/1000/niri.sock"}"#,
        )
        .unwrap();
        assert_eq!(legacy.wayland_display.as_deref(), Some("wayland-1"));
        assert_eq!(legacy.niri.as_deref(), Some("/run/user/1000/niri.sock"));
        assert_eq!(legacy.roadbed, None);
        assert_eq!(legacy.roadbed_shell, None);
        assert_eq!(
            legacy.vars(),
            [
                ("WAYLAND_DISPLAY", Some("wayland-1")),
                ("HYPRLAND_INSTANCE_SIGNATURE", None),
                ("SWAYSOCK", None),
                ("NIRI_SOCKET", Some("/run/user/1000/niri.sock")),
                ("ROADBED_SOCKET", None),
                ("ROADBED_SHELL_SOCKET", None),
            ]
        );

        let rb = Session {
            wayland_display: Some("wayland-1".into()),
            hyprland: None,
            sway: None,
            niri: None,
            roadbed: Some("/run/user/1000/roadbed.sock".into()),
            roadbed_shell: Some("/run/user/1000/roadbed-shell.sock".into()),
        };
        let encoded = serde_json::to_string(&rb).unwrap();
        assert_eq!(serde_json::from_str::<Session>(&encoded).unwrap(), rb);
        assert_eq!(
            rb.vars(),
            [
                ("WAYLAND_DISPLAY", Some("wayland-1")),
                ("HYPRLAND_INSTANCE_SIGNATURE", None),
                ("SWAYSOCK", None),
                ("NIRI_SOCKET", None),
                ("ROADBED_SOCKET", Some("/run/user/1000/roadbed.sock")),
                (
                    "ROADBED_SHELL_SOCKET",
                    Some("/run/user/1000/roadbed-shell.sock")
                ),
            ]
        );

        assert_eq!(Session::from_lookup(|_| None), None);
        assert_eq!(
            Session::from_lookup(|v| (v == "WAYLAND_DISPLAY").then(String::new)),
            None
        );
        let parsed = Session::from_lookup(|v| match v {
            "WAYLAND_DISPLAY" => Some("wayland-0".into()),
            "NIRI_SOCKET" => Some(String::new()),
            "ROADBED_SOCKET" => Some("/tmp/rb.sock".into()),
            "ROADBED_SHELL_SOCKET" => Some("/tmp/rb-shell.sock".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(parsed.niri, None);
        assert_eq!(parsed.roadbed.as_deref(), Some("/tmp/rb.sock"));
        assert_eq!(parsed.roadbed_shell.as_deref(), Some("/tmp/rb-shell.sock"));
    }
}
