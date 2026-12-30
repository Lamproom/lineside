//! The desk as the compositor describes it: monitors and windows in layout
//! coordinates (logical pixels, the same space `grim -g` takes), and the
//! questions a pick asks of it: which monitor is under a point, which window
//! is on top there, which windows a rectangle shows.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    /// The rectangle two opposite corners span, both corners included: two
    /// clicks on the same pixel make a 1 by 1 shot.
    pub fn from_corners(a: (i32, i32), b: (i32, i32)) -> Rect {
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
        Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1)
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn area(&self) -> i64 {
        if self.is_empty() {
            0
        } else {
            self.w as i64 * self.h as i64
        }
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        Rect::new(x, y, (r - x).max(0), (b - y).max(0))
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(
            x,
            y,
            self.right().max(o.right()) - x,
            self.bottom().max(o.bottom()) - y,
        )
    }

    /// `X,Y WxH`, what grim, slurp and wf-recorder take.
    pub fn geometry(&self) -> String {
        format!("{},{} {}x{}", self.x, self.y, self.w, self.h)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Monitor {
    pub name: String,
    /// Where it sits in the layout and its logical size.
    pub rect: Rect,
    pub scale: f64,
    pub focused: bool,
    /// The workspaces it shows: the active one and an open special one.
    pub workspaces: Vec<i64>,
    /// The workspace's name, for a shot's record.
    pub workspace_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Window {
    /// Hyprland's address, `0x...`.
    pub address: String,
    pub class: String,
    pub title: String,
    pub pid: i64,
    pub rect: Rect,
    pub workspace: i64,
    pub workspace_name: String,
    pub floating: bool,
    pub pinned: bool,
    pub fullscreen: bool,
    /// 0 is the window with focus; higher went longer without it.
    pub focus: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Desk {
    pub monitors: Vec<Monitor>,
    /// Every mapped window on a workspace some monitor shows, topmost first.
    pub windows: Vec<Window>,
    /// The window with focus when the compositor does not say where it is,
    /// as niri does not for tiled ones: a shot can be named after it, but
    /// not cut to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<Window>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HyprWorkspaceRef {
    id: i64,
    name: String,
}

#[derive(Deserialize)]
#[serde(default)]
struct HyprMonitor {
    name: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: f64,
    transform: i64,
    focused: bool,
    disabled: bool,
    #[serde(rename = "activeWorkspace")]
    active: HyprWorkspaceRef,
    #[serde(rename = "specialWorkspace")]
    special: HyprWorkspaceRef,
}

impl Default for HyprMonitor {
    fn default() -> Self {
        HyprMonitor {
            name: String::new(),
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            scale: 1.0,
            transform: 0,
            focused: false,
            disabled: false,
            active: HyprWorkspaceRef::default(),
            special: HyprWorkspaceRef::default(),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HyprClient {
    address: String,
    mapped: bool,
    hidden: bool,
    at: [i32; 2],
    size: [i32; 2],
    workspace: HyprWorkspaceRef,
    floating: bool,
    pinned: bool,
    fullscreen: serde_json::Value,
    class: String,
    title: String,
    pid: i64,
    #[serde(rename = "focusHistoryID")]
    focus: i64,
}

/// Monitors from `hyprctl monitors -j`, enabled ones only.
pub fn parse_monitors(json: &str) -> Vec<Monitor> {
    let list: Vec<HyprMonitor> = serde_json::from_str(json).unwrap_or_default();
    list.into_iter()
        .filter(|m| !m.disabled && m.width > 0 && m.height > 0)
        .map(|m| {
            let scale = if m.scale > 0.0 { m.scale } else { 1.0 };
            // Rotated a quarter turn either way, the long side stands up.
            let (pw, ph) = if m.transform % 2 == 1 {
                (m.height, m.width)
            } else {
                (m.width, m.height)
            };
            let mut workspaces = vec![m.active.id];
            if m.special.id != 0 {
                workspaces.push(m.special.id);
            }
            Monitor {
                name: m.name,
                rect: Rect::new(
                    m.x,
                    m.y,
                    (pw as f64 / scale).round() as i32,
                    (ph as f64 / scale).round() as i32,
                ),
                scale,
                focused: m.focused,
                workspaces,
                workspace_name: m.active.name,
            }
        })
        .collect()
}

/// The windows from `hyprctl clients -j` that the monitors show, topmost
/// first: pinned, then fullscreen, then floating, then tiled, each by how
/// recently it had focus.
pub fn parse_windows(json: &str, monitors: &[Monitor]) -> Vec<Window> {
    let list: Vec<HyprClient> = serde_json::from_str(json).unwrap_or_default();
    let shown = |ws: i64| monitors.iter().any(|m| m.workspaces.contains(&ws));
    let mut out: Vec<Window> = list
        .into_iter()
        .filter(|c| c.mapped && !c.hidden && c.size[0] > 0 && c.size[1] > 0)
        .filter(|c| c.pinned || shown(c.workspace.id))
        .map(|c| Window {
            address: c.address,
            class: c.class,
            title: c.title,
            pid: c.pid,
            rect: Rect::new(c.at[0], c.at[1], c.size[0], c.size[1]),
            workspace: c.workspace.id,
            workspace_name: c.workspace.name,
            floating: c.floating,
            pinned: c.pinned,
            fullscreen: match &c.fullscreen {
                serde_json::Value::Bool(b) => *b,
                serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) > 0,
                _ => false,
            },
            focus: c.focus,
        })
        .collect();
    out.sort_by_key(|w| {
        let band = if w.pinned {
            0
        } else if w.fullscreen {
            1
        } else if w.floating {
            2
        } else {
            3
        };
        (band, w.focus)
    });
    out
}

/// The window with focus in `hyprctl clients -j` when it has no size, the
/// way [`Desk::focused`] stands for one niri gives no position.
pub fn parse_unplaced(json: &str) -> Option<Window> {
    let list: Vec<HyprClient> = serde_json::from_str(json).unwrap_or_default();
    list.into_iter()
        .find(|c| c.mapped && !c.hidden && c.focus == 0 && c.size == [0, 0])
        .map(|c| Window {
            address: c.address,
            class: c.class,
            title: c.title,
            pid: c.pid,
            workspace: c.workspace.id,
            workspace_name: c.workspace.name,
            ..Default::default()
        })
}

impl Desk {
    /// The window with focus on the monitor `rect` is mostly on, when the
    /// compositor does not say where on it the window is.
    pub fn unplaced_in(&self, rect: &Rect) -> Option<&Window> {
        let monitor = self.main_monitor(rect)?;
        self.focused
            .as_ref()
            .filter(|w| monitor.workspaces.contains(&w.workspace))
    }

    /// Everything the monitors cover.
    pub fn bounds(&self) -> Rect {
        self.monitors
            .iter()
            .fold(Rect::default(), |acc, m| acc.union(&m.rect))
    }

    pub fn monitor_at(&self, x: i32, y: i32) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.rect.contains(x, y))
    }

    pub fn monitor(&self, name: &str) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.name == name)
    }

    pub fn focused_monitor(&self) -> Option<&Monitor> {
        self.monitors
            .iter()
            .find(|m| m.focused)
            .or(self.monitors.first())
    }

    pub fn leftmost(&self) -> Option<&Monitor> {
        self.monitors.iter().min_by_key(|m| (m.rect.x, m.rect.y))
    }

    /// The window on top at a point, on the monitor that shows that point.
    pub fn window_at(&self, x: i32, y: i32) -> Option<&Window> {
        let mon = self.monitor_at(x, y)?;
        self.windows
            .iter()
            .find(|w| w.rect.contains(x, y) && (w.pinned || mon.workspaces.contains(&w.workspace)))
    }

    pub fn window(&self, address: &str) -> Option<&Window> {
        self.windows.iter().find(|w| w.address == address)
    }

    /// The window with focus, if a monitor shows it.
    pub fn active_window(&self) -> Option<&Window> {
        self.windows.iter().find(|w| w.focus == 0)
    }

    /// A window's rectangle cut to the monitors (a window partly off screen
    /// is shot as far as it shows).
    pub fn visible(&self, r: &Rect) -> Rect {
        self.monitors
            .iter()
            .map(|m| m.rect.intersect(r))
            .fold(Rect::default(), |acc, part| acc.union(&part))
    }

    /// The monitor most of a rectangle sits on.
    pub fn main_monitor(&self, r: &Rect) -> Option<&Monitor> {
        self.monitors
            .iter()
            .max_by_key(|m| m.rect.intersect(r).area())
            .filter(|m| m.rect.intersect(r).area() > 0)
    }

    /// The windows a rectangle shows, most of it first, with the share of
    /// the rectangle each one covers where nothing sits above it.
    pub fn windows_in(&self, r: &Rect) -> Vec<(&Window, f64)> {
        let total = r.area().max(1) as f64;
        let mut seen: Vec<Rect> = vec![];
        let mut out: Vec<(&Window, f64)> = vec![];
        for w in &self.windows {
            let part = w.rect.intersect(r);
            if part.is_empty() {
                continue;
            }
            // Rough cover: what is not already under a window above. Exact
            // for the usual tiled desk, close enough for overlaps.
            let hidden: i64 = seen.iter().map(|s| s.intersect(&part).area()).sum();
            let showing = (part.area() - hidden).max(0);
            seen.push(part);
            if showing > 0 {
                out.push((w, showing as f64 / total));
            }
        }
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const MONITORS: &str = r#"[
 {"id":1,"name":"DP-2","x":2560,"y":0,"width":2560,"height":1440,"scale":1.0,"transform":0,"focused":true,"disabled":false,
  "activeWorkspace":{"id":2,"name":"2"},"specialWorkspace":{"id":0,"name":""}},
 {"id":0,"name":"DP-3","x":0,"y":0,"width":2560,"height":1440,"scale":1.0,"transform":0,"focused":false,"disabled":false,
  "activeWorkspace":{"id":1,"name":"1"},"specialWorkspace":{"id":0,"name":""}},
 {"id":2,"name":"HDMI-A-1","x":0,"y":0,"width":1920,"height":1080,"scale":1.0,"disabled":true}
]"#;

    pub const CLIENTS: &str = r#"[
 {"address":"0xaaa","mapped":true,"hidden":false,"at":[2570,50],"size":[1260,1380],"workspace":{"id":2,"name":"2"},
  "floating":false,"pinned":false,"fullscreen":0,"class":"kitty","title":"make test","pid":100,"focusHistoryID":0},
 {"address":"0xbbb","mapped":true,"hidden":false,"at":[3840,50],"size":[1270,1380],"workspace":{"id":2,"name":"2"},
  "floating":false,"pinned":false,"fullscreen":0,"class":"google-chrome","title":"Docs","pid":200,"focusHistoryID":2},
 {"address":"0xccc","mapped":true,"hidden":false,"at":[3000,300],"size":[600,400],"workspace":{"id":2,"name":"2"},
  "floating":true,"pinned":false,"fullscreen":0,"class":"pavucontrol","title":"Volume","pid":300,"focusHistoryID":3},
 {"address":"0xddd","mapped":true,"hidden":false,"at":[10,50],"size":[2540,1380],"workspace":{"id":1,"name":"1"},
  "floating":false,"pinned":false,"fullscreen":0,"class":"Slack","title":"Slack","pid":400,"focusHistoryID":1},
 {"address":"0xeee","mapped":true,"hidden":false,"at":[10,50],"size":[2540,1380],"workspace":{"id":5,"name":"5"},
  "floating":false,"pinned":false,"fullscreen":0,"class":"steam","title":"Steam","pid":500,"focusHistoryID":4}
]"#;

    pub fn desk() -> Desk {
        let monitors = parse_monitors(MONITORS);
        let windows = parse_windows(CLIENTS, &monitors);
        Desk {
            monitors,
            windows,
            focused: None,
        }
    }

    #[test]
    fn corners_make_a_rect_either_way() {
        assert_eq!(
            Rect::from_corners((10, 20), (30, 5)),
            Rect::new(10, 5, 21, 16)
        );
        assert_eq!(Rect::from_corners((4, 4), (4, 4)), Rect::new(4, 4, 1, 1));
        assert_eq!(Rect::new(1, 2, 3, 4).geometry(), "1,2 3x4");
    }

    #[test]
    fn monitors_skip_disabled_and_scale() {
        let m = parse_monitors(MONITORS);
        assert_eq!(m.len(), 2);
        let scaled = parse_monitors(
            r#"[{"name":"eDP-1","x":0,"y":0,"width":2880,"height":1800,"scale":2.0,"transform":1,
                 "activeWorkspace":{"id":1,"name":"1"},"specialWorkspace":{"id":-98,"name":"special:x"}}]"#,
        );
        assert_eq!(scaled[0].rect, Rect::new(0, 0, 900, 1440));
        assert_eq!(scaled[0].workspaces, vec![1, -98]);
    }

    #[test]
    fn windows_on_shown_workspaces_topmost_first() {
        let d = desk();
        let classes: Vec<&str> = d.windows.iter().map(|w| w.class.as_str()).collect();
        assert_eq!(classes, ["pavucontrol", "kitty", "Slack", "google-chrome"]);
        assert_eq!(d.window_at(3100, 400).unwrap().class, "pavucontrol");
        assert_eq!(d.window_at(2600, 100).unwrap().class, "kitty");
        assert_eq!(d.window_at(100, 100).unwrap().class, "Slack");
        assert!(d.window_at(2565, 10).is_none());
        assert_eq!(d.active_window().unwrap().class, "kitty");
        assert_eq!(d.leftmost().unwrap().name, "DP-3");
        assert_eq!(d.focused_monitor().unwrap().name, "DP-2");
        assert_eq!(d.bounds(), Rect::new(0, 0, 5120, 1440));
    }

    #[test]
    fn what_a_rect_shows() {
        let d = desk();
        let r = Rect::new(2600, 100, 600, 300);
        let w = d.windows_in(&r);
        assert_eq!(w[0].0.class, "kitty");
        assert!(w.iter().any(|(w, _)| w.class == "pavucontrol"));
        assert_eq!(d.main_monitor(&r).unwrap().name, "DP-2");
        let off = Rect::new(5000, 1400, 400, 400);
        assert_eq!(d.visible(&off), Rect::new(5000, 1400, 120, 40));
    }
}
