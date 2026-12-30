//! What a screen share gets, for each portal that asks:
//! xdg-desktop-portal-hyprland (its `custom_picker_binary`),
//! xdg-desktop-portal-wlr (its `chooser_cmd`) and Lineside's own portal for
//! niri (`lineside portal`).
//!
//! xdg-desktop-portal-hyprland runs the picker with the windows it
//! can share in `XDPH_WINDOW_SHARING_LIST` and reads one line back:
//! `[SELECTION]<flags>/screen:<output>`, `/window:<handle>` or
//! `/region:<output>@<x>,<y>,<w>,<h>`.
//!
//! Chrome opens two portal sessions per share, one for the preview in its
//! own dialog and one when you press Share, so the portal asks twice.
//! [`Memory`] answers the second ask with the first answer.

use crate::config::ShareConfig;
use crate::geom::{Desk, Window};
use crate::pick::{Mode, Selection};
use serde::{Deserialize, Serialize};

/// A window as the portal lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shareable {
    pub handle: u64,
    pub class: String,
    pub title: String,
    /// Hyprland's address for it, when the portal says (xdph 1.3 and
    /// newer).
    pub address: Option<u64>,
}

/// What a share shows, apart from any portal's way to say it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// An output, by connector name.
    Screen(String),
    /// A window, by the compositor's id for it. The class tells a window
    /// from a later one that was given the same id.
    Window { id: String, class: String },
}

impl Source {
    /// What a selection shares; none for a region, which only
    /// xdg-desktop-portal-hyprland can cast.
    pub fn of(sel: &Selection) -> Option<Source> {
        match sel.mode {
            Mode::Window => sel.window.as_ref().map(|w| Source::Window {
                id: w.address.clone(),
                class: w.class.clone(),
            }),
            Mode::Monitor => Some(Source::Screen(sel.monitor.clone())),
            Mode::Region | Mode::Colour | Mode::Ruler => None,
        }
    }

    pub fn mode(&self) -> Mode {
        match self {
            Source::Screen(_) => Mode::Monitor,
            Source::Window { .. } => Mode::Window,
        }
    }

    /// Whether it is still on the desk to be shared.
    pub fn on(&self, desk: &Desk) -> bool {
        match self {
            Source::Screen(name) => desk.monitor(name).is_some(),
            Source::Window { id, class } => desk
                .windows
                .iter()
                .any(|w| w.address == *id && w.class == *class),
        }
    }

    /// The window's id as a number, which niri's `RecordWindow` takes.
    pub fn window_id(&self) -> Option<u64> {
        match self {
            Source::Window { id, .. } => number(id),
            Source::Screen(_) => None,
        }
    }
}

/// An answer to a portal: the line its picker prints, and what it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub line: String,
    pub source: Option<Source>,
}

impl Answer {
    pub fn screen(name: &str) -> Answer {
        Answer {
            line: format!("[SELECTION]/screen:{name}"),
            source: Some(Source::Screen(name.to_string())),
        }
    }

    /// The answer in a portal that knows windows by the compositor's id.
    pub fn of(source: Source) -> Answer {
        match &source {
            Source::Screen(name) => Answer::screen(name),
            Source::Window { id, .. } => Answer {
                line: format!("[SELECTION]/window:{id}"),
                source: Some(source),
            },
        }
    }

    /// Whether a portal that can only cast `modes` can use it. An empty
    /// list is every mode.
    pub fn fits(&self, modes: &[Mode]) -> bool {
        modes.is_empty()
            || self
                .source
                .as_ref()
                .is_some_and(|s| modes.contains(&s.mode()))
    }
}

/// What a share gets without the picker, if anything: with `ask` off the
/// configured monitor, else what the app shared before (`restore`) when the
/// config allows it and it is still on the desk. `None` asks, as it does
/// when the app only takes windows.
pub fn at_once(
    cfg: &ShareConfig,
    desk: &Desk,
    modes: &[Mode],
    restore: Option<&Source>,
) -> Option<Answer> {
    if !cfg.ask
        && let Some(a) = default_monitor(desk, &cfg.monitor)
        && a.fits(modes)
    {
        return Some(a);
    }
    let again = restore.filter(|s| cfg.restore && s.on(desk))?;
    Some(Answer::of(again.clone())).filter(|a| a.fits(modes))
}

/// The picker's banner for a share.
pub fn prompt(modes: &[Mode], app: &str) -> String {
    let who = if app.is_empty() {
        "Share".to_string()
    } else {
        format!("Share with {app}")
    };
    let has = |m| modes.is_empty() || modes.contains(&m);
    let how = match (has(Mode::Monitor), has(Mode::Window), has(Mode::Region)) {
        (true, true, true) => "click a monitor, or Tab for a window or a region",
        (true, true, false) => "click a monitor, or Tab for a window",
        (false, _, _) => "click a window",
        (true, false, _) => "click a monitor",
    };
    format!("{who}: {how}")
}

/// The bare output name xdg-desktop-portal-wlr's simple chooser reads, from
/// a line for a whole screen.
pub fn wlr(line: &str) -> Option<&str> {
    let (_, what) = line.strip_prefix("[SELECTION]")?.split_once('/')?;
    what.strip_prefix("screen:").filter(|n| !n.is_empty())
}

fn number(s: &str) -> Option<u64> {
    let s = s.trim();
    match s.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}

/// Reads `XDPH_WINDOW_SHARING_LIST`: `handle[HC>]class[HT>]title[HE>]address[HA>]`
/// per window (older portals end each at `[HE>]` with no address).
pub fn parse_windows(list: &str) -> Vec<Shareable> {
    let (records, with_address): (Vec<&str>, bool) = if list.contains("[HA>]") {
        (list.split("[HA>]").collect(), true)
    } else {
        (list.split("[HE>]").collect(), false)
    };
    records
        .into_iter()
        .filter_map(|r| {
            let (handle, rest) = r.split_once("[HC>]")?;
            let (class, rest) = rest.split_once("[HT>]")?;
            let (title, address) = if with_address {
                let (t, a) = rest.split_once("[HE>]")?;
                (t, number(a))
            } else {
                (rest, None)
            };
            Some(Shareable {
                handle: number(handle)?,
                class: class.to_string(),
                title: title.to_string(),
                address,
            })
        })
        .collect()
}

/// The portal's handle for a Hyprland window: by address, else by class
/// and title.
pub fn handle_for(w: &Window, list: &[Shareable]) -> Option<u64> {
    let addr = number(&w.address);
    list.iter()
        .find(|s| s.address.is_some() && s.address == addr)
        .or_else(|| {
            list.iter()
                .find(|s| s.class == w.class && s.title == w.title)
        })
        .map(|s| s.handle)
}

/// The line the portal reads for a selection.
pub fn line(sel: &Selection, desk: &Desk, list: &[Shareable]) -> Option<String> {
    let what = match sel.mode {
        Mode::Window => format!("window:{}", handle_for(sel.window.as_ref()?, list)?),
        Mode::Region => {
            let m = desk.monitor(&sel.monitor)?;
            let r = sel.rect.intersect(&m.rect);
            format!(
                "region:{}@{},{},{},{}",
                m.name,
                r.x - m.rect.x,
                r.y - m.rect.y,
                r.w,
                r.h
            )
        }
        Mode::Monitor | Mode::Colour | Mode::Ruler => format!("screen:{}", sel.monitor),
    };
    Some(format!("[SELECTION]/{what}"))
}

/// The monitor a share gets without asking: `leftmost`, `focused` or a
/// connector name (else the leftmost).
pub fn default_monitor(desk: &Desk, want: &str) -> Option<Answer> {
    let m = match want {
        "focused" => desk.focused_monitor(),
        "leftmost" => desk.leftmost(),
        name => desk.monitor(name).or_else(|| desk.leftmost()),
    }?;
    Some(Answer::screen(&m.name))
}

/// The line with the restore flag (`[SELECTION]r/...`) when `restore`:
/// the portal then gives the app a restore token, and the app's next share
/// of the same source starts without asking.
pub fn restorable(line: &str, restore: bool) -> String {
    match line.strip_prefix("[SELECTION]/") {
        Some(rest) if restore => format!("[SELECTION]r/{rest}"),
        _ => line.to_string(),
    }
}

/// Whether a line carries the restore flag.
pub fn is_restorable(line: &str) -> bool {
    line.starts_with("[SELECTION]r/")
}

/// The last answer, for the portal's second ask.
#[derive(Debug, Clone, Default)]
pub struct Memory {
    last: Option<Remembered>,
}

#[derive(Debug, Clone)]
struct Remembered {
    answer: Answer,
    app: String,
    at: u64,
}

impl Memory {
    /// The answer to repeat, if one was given to `app` within `secs` and
    /// not repeated yet. Each answer serves at most two asks, so the next
    /// share asks again. One given to another app, or that `modes` rules
    /// out, is left for the ask it belongs to.
    pub fn recall(&mut self, now: u64, secs: u32, app: &str, modes: &[Mode]) -> Option<Answer> {
        let last = self.last.as_ref()?;
        if now.saturating_sub(last.at) >= secs as u64 * 1000 {
            self.last = None;
            return None;
        }
        if last.app != app || !last.answer.fits(modes) {
            return None;
        }
        self.last.take().map(|l| l.answer)
    }

    /// `app` is empty when the portal does not say who asks.
    pub fn remember(&mut self, answer: &Answer, app: &str, now: u64) {
        self.last = Some(Remembered {
            answer: answer.clone(),
            app: app.to_string(),
            at: now,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;
    use crate::geom::tests::desk;

    #[test]
    fn reads_the_portal_list() {
        let list =
            "12[HC>]kitty[HT>]make test[HE>]187[HA>]13[HC>]Slack[HT>]Slack | dev[HE>]221[HA>]";
        let w = parse_windows(list);
        assert_eq!(w.len(), 2);
        assert_eq!(w[1].class, "Slack");
        assert_eq!(w[1].title, "Slack | dev");
        assert_eq!(w[0].address, Some(187));
        let old = parse_windows("5[HC>]kitty[HT>]vim[HE>]6[HC>]foot[HT>]sh[HE>]");
        assert_eq!(old.len(), 2);
        assert_eq!(old[1].handle, 6);
        assert_eq!(old[1].address, None);
        assert!(parse_windows("").is_empty());
    }

    #[test]
    fn lines_for_each_kind() {
        let d = desk();
        let kitty = d
            .windows
            .iter()
            .find(|w| w.class == "kitty")
            .unwrap()
            .clone();
        let list = parse_windows(&format!(
            "40[HC>]kitty[HT>]other[HE>]{}[HA>]41[HC>]Slack[HT>]Slack[HE>]9[HA>]",
            0xaaa
        ));
        let sel = Selection {
            mode: Mode::Window,
            rect: kitty.rect,
            monitor: "DP-2".into(),
            window: Some(kitty),
            marks: vec![],
        };
        assert_eq!(line(&sel, &d, &list).unwrap(), "[SELECTION]/window:40");
        let region = Selection {
            mode: Mode::Region,
            rect: Rect::new(2600, 10, 300, 200),
            monitor: "DP-2".into(),
            window: None,
            marks: vec![],
        };
        assert_eq!(
            line(&region, &d, &list).unwrap(),
            "[SELECTION]/region:DP-2@40,10,300,200"
        );
        let mon = Selection {
            mode: Mode::Monitor,
            rect: Rect::new(0, 0, 2560, 1440),
            monitor: "DP-3".into(),
            window: None,
            marks: vec![],
        };
        assert_eq!(line(&mon, &d, &list).unwrap(), "[SELECTION]/screen:DP-3");
        assert_eq!(
            default_monitor(&d, "leftmost").unwrap().line,
            "[SELECTION]/screen:DP-3"
        );
        assert_eq!(
            default_monitor(&d, "focused").unwrap().line,
            "[SELECTION]/screen:DP-2"
        );
        assert_eq!(
            default_monitor(&d, "HDMI-A-9").unwrap().line,
            "[SELECTION]/screen:DP-3"
        );
    }

    #[test]
    fn the_restore_flag_goes_before_the_slash() {
        assert_eq!(
            restorable("[SELECTION]/screen:DP-2", true),
            "[SELECTION]r/screen:DP-2"
        );
        assert_eq!(
            restorable("[SELECTION]/window:7", false),
            "[SELECTION]/window:7"
        );
        assert_eq!(restorable("odd", true), "odd");
    }

    #[test]
    fn the_second_ask_gets_the_first_answer_once() {
        let mut m = Memory::default();
        let dp2 = Answer::screen("DP-2");
        assert_eq!(m.recall(0, 60, "", &[]), None);
        m.remember(&dp2, "", 1_000);
        assert_eq!(m.recall(30_000, 60, "", &[]), Some(dp2.clone()));
        // The third ask is a new share.
        assert_eq!(m.recall(31_000, 60, "", &[]), None);
        m.remember(&dp2, "", 1_000);
        assert_eq!(m.recall(61_001, 60, "", &[]), None);
        m.remember(&dp2, "", 1_000);
        assert_eq!(m.recall(2_000, 0, "", &[]), None);
    }

    #[test]
    fn an_answer_is_not_given_to_another_app_or_kind() {
        let mut m = Memory::default();
        let kitty = Answer::of(Source::Window {
            id: "12".into(),
            class: "kitty".into(),
        });
        m.remember(&kitty, "chrome", 1_000);
        assert_eq!(m.recall(2_000, 60, "zoom", &[]), None);
        assert_eq!(m.recall(2_000, 60, "chrome", &[Mode::Monitor]), None);
        // Neither ask used it up.
        let both = [Mode::Monitor, Mode::Window];
        assert_eq!(m.recall(3_000, 60, "chrome", &both), Some(kitty));
        // A region is no source, so only a portal that takes any line has it.
        let region = Answer {
            line: "[SELECTION]/region:DP-2@1,2,3,4".into(),
            source: None,
        };
        m.remember(&region, "", 1_000);
        assert_eq!(m.recall(2_000, 60, "", &both), None);
        assert_eq!(m.recall(2_000, 60, "", &[]), Some(region));
    }

    #[test]
    fn what_a_share_gets_without_asking() {
        let d = desk();
        let ask = ShareConfig::default();
        let auto = ShareConfig {
            ask: false,
            ..ShareConfig::default()
        };
        let named = ShareConfig {
            ask: false,
            monitor: "DP-2".into(),
            ..ShareConfig::default()
        };
        let both = [Mode::Monitor, Mode::Window];
        let screen = |n: &str| Source::Screen(n.into());
        let got = |cfg: &ShareConfig, modes: &[Mode], restore: Option<&Source>| {
            at_once(cfg, &d, modes, restore).and_then(|a| a.source)
        };
        assert_eq!(got(&auto, &both, None), Some(screen("DP-3")));
        assert_eq!(got(&named, &both, None), Some(screen("DP-2")));
        assert_eq!(got(&ask, &both, None), None);
        // An app that only takes windows cannot be given a monitor.
        assert_eq!(got(&auto, &[Mode::Window], None), None);
        // Restored while it is still there and the config allows it.
        let dp2 = screen("DP-2");
        assert_eq!(got(&ask, &both, Some(&dp2)), Some(dp2.clone()));
        assert_eq!(got(&ask, &both, Some(&screen("HDMI-A-9"))), None);
        assert_eq!(got(&ask, &[Mode::Window], Some(&dp2)), None);
        let never = ShareConfig {
            restore: false,
            ..ShareConfig::default()
        };
        assert_eq!(got(&never, &both, Some(&dp2)), None);
        let kitty = d.windows.iter().find(|w| w.class == "kitty").unwrap();
        let mut window = Source::Window {
            id: kitty.address.clone(),
            class: "kitty".into(),
        };
        assert_eq!(got(&ask, &both, Some(&window)), Some(window.clone()));
        // The id now belongs to another app's window.
        if let Source::Window { class, .. } = &mut window {
            *class = "Slack".into();
        }
        assert_eq!(got(&ask, &both, Some(&window)), None);
    }

    #[test]
    fn wlr_gets_the_bare_output_name() {
        assert_eq!(wlr("[SELECTION]/screen:DP-3"), Some("DP-3"));
        assert_eq!(wlr("[SELECTION]r/screen:DP-3"), Some("DP-3"));
        assert_eq!(wlr("[SELECTION]/window:7"), None);
        assert_eq!(wlr("[SELECTION]/region:DP-3@0,0,5,5"), None);
        assert_eq!(wlr("[SELECTION]/screen:"), None);
        assert_eq!(wlr("DP-3"), None);
    }
}
