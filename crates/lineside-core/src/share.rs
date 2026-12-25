//! The screen-share picker for xdg-desktop-portal-hyprland (its
//! `custom_picker_binary`). The portal runs the picker with the windows it
//! can share in `XDPH_WINDOW_SHARING_LIST` and reads one line back:
//! `[SELECTION]<flags>/screen:<output>`, `/window:<handle>` or
//! `/region:<output>@<x>,<y>,<w>,<h>`.
//!
//! Chrome opens two portal sessions per share, one for the preview in its
//! own dialog and one when you press Share, so the portal asks twice.
//! [`Memory`] answers the second ask with the first answer.

use crate::geom::{Desk, Window};
use crate::pick::{Mode, Selection};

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
        Mode::Monitor | Mode::Colour => format!("screen:{}", sel.monitor),
    };
    Some(format!("[SELECTION]/{what}"))
}

/// The monitor a share gets without asking: `leftmost`, `focused` or a
/// connector name (else the leftmost).
pub fn default_monitor(desk: &Desk, want: &str) -> Option<String> {
    let m = match want {
        "focused" => desk.focused_monitor(),
        "leftmost" => desk.leftmost(),
        name => desk.monitor(name).or_else(|| desk.leftmost()),
    }?;
    Some(format!("[SELECTION]/screen:{}", m.name))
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

/// The last answer, for the portal's second ask.
#[derive(Debug, Clone, Default)]
pub struct Memory {
    last: Option<(String, u64)>,
}

impl Memory {
    /// The answer to repeat, if one was given within `secs` and not
    /// repeated yet. Each answer serves at most two asks, so the next share
    /// asks again.
    pub fn recall(&mut self, now: u64, secs: u32) -> Option<String> {
        let (line, at) = self.last.take()?;
        (now.saturating_sub(at) < secs as u64 * 1000).then_some(line)
    }

    pub fn remember(&mut self, line: &str, now: u64) {
        self.last = Some((line.to_string(), now));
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
            default_monitor(&d, "leftmost").unwrap(),
            "[SELECTION]/screen:DP-3"
        );
        assert_eq!(
            default_monitor(&d, "focused").unwrap(),
            "[SELECTION]/screen:DP-2"
        );
        assert_eq!(
            default_monitor(&d, "HDMI-A-9").unwrap(),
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
        assert_eq!(m.recall(0, 60), None);
        m.remember("[SELECTION]/screen:DP-2", 1_000);
        assert_eq!(
            m.recall(30_000, 60).as_deref(),
            Some("[SELECTION]/screen:DP-2")
        );
        // The third ask is a new share.
        assert_eq!(m.recall(31_000, 60), None);
        m.remember("x", 1_000);
        assert_eq!(m.recall(61_001, 60), None);
        m.remember("x", 1_000);
        assert_eq!(m.recall(2_000, 0), None);
    }
}
