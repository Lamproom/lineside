//! The waybar line: one JSON object per change, for a `custom` module with
//! `"return-type": "json"`. The lamp is quiet most of the day: it shows how
//! many shots you took today, turns frost for a while after a new one and
//! amber while an agent waits for one. Nothing a shot shows reaches the bar:
//! the tooltip names the place an agent asked from, never what it asked.

use crate::model::{Level, Snapshot};
use serde::{Deserialize, Serialize};

/// What waybar reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BarLine {
    pub text: String,
    /// The level (`quiet`, `frost`, `amber`), then `picking` while the
    /// picker is on screen.
    pub class: Vec<String>,
    /// The level, for `format-icons`.
    pub alt: String,
    pub tooltip: String,
}

/// A camera.
pub const CAMERA: &str = "\u{f0100}";

pub fn line(s: &Snapshot, cfg: &crate::config::BarConfig) -> BarLine {
    let text = if !cfg.show_count {
        CAMERA.to_string()
    } else {
        match (s.asks.len(), s.today) {
            (0, 0) => CAMERA.to_string(),
            (0, n) => format!("{CAMERA} {n}"),
            // While an agent waits, the count is of the agents.
            (n, _) => format!("{CAMERA} {n}?"),
        }
    };
    let mut class = vec![s.level.as_str().to_string()];
    if s.picking {
        class.push("picking".into());
    }
    BarLine {
        text,
        class,
        alt: s.level.as_str().to_string(),
        tooltip: tooltip(s),
    }
}

fn tooltip(s: &Snapshot) -> String {
    let mut lines = vec![format!(
        "Lineside \u{b7} {} today \u{b7} {} kept",
        s.today, s.kept
    )];
    match s.asks.as_slice() {
        [] => {}
        [a] => lines.push(format!(
            "An agent in {} asked for a shot: {} takes it",
            escape(&a.place()),
            s.keys()
        )),
        many => lines.push(format!(
            "{} agents asked for shots: {} answers the first",
            many.len(),
            s.keys()
        )),
    }
    if s.level == Level::Frost
        && let Some(shot) = s.shots.first()
    {
        lines.push(format!(
            "Last: {} at {}",
            escape(&crate::model::short_app(if shot.app.is_empty() {
                &shot.mode
            } else {
                &shot.app
            })),
            crate::time::clock(shot.at)
        ));
    }
    lines.join("\n")
}

/// Waybar reads tooltips as Pango markup.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// What the bar shows while the daemon is gone.
pub fn offline() -> BarLine {
    BarLine {
        text: CAMERA.into(),
        class: vec!["offline".into()],
        alt: "offline".into(),
        tooltip: "Lineside is not running".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Ask, Shot};

    #[test]
    fn quiet() {
        let l = line(&Snapshot::default(), &crate::config::BarConfig::default());
        assert_eq!(l.text, CAMERA);
        assert_eq!(l.class, vec!["quiet"]);
        assert_eq!(l.tooltip, "Lineside \u{b7} 0 today \u{b7} 0 kept");
    }

    #[test]
    fn counts_and_asks() {
        let cfg = crate::config::BarConfig::default();
        let hidden = crate::config::BarConfig {
            show_count: false,
            ..cfg.clone()
        };
        let mut s = Snapshot {
            level: Level::Frost,
            today: 4,
            kept: 732,
            shots: vec![Shot {
                app: "kitty".into(),
                title: "secret title".into(),
                at: 1_797_500_000_000,
                ..Default::default()
            }],
            ..Default::default()
        };
        let l = line(&s, &cfg);
        assert_eq!(l.text, format!("{CAMERA} 4"));
        assert_eq!(l.class, vec!["frost"]);
        assert!(l.tooltip.contains("Last: kitty at"));
        assert!(!l.tooltip.contains("secret"));
        assert_eq!(line(&s, &hidden).text, CAMERA);
        s.level = Level::Amber;
        s.picking = true;
        s.asks = vec![Ask {
            what: "the private thing".into(),
            cwd: "/home/n/Sites/a<b".into(),
            ..Default::default()
        }];
        let l = line(&s, &cfg);
        assert_eq!(l.text, format!("{CAMERA} 1?"));
        assert_eq!(l.class, vec!["amber", "picking"]);
        assert!(l.tooltip.contains("An agent in a&lt;b asked"));
        assert!(!l.tooltip.contains("private"));
        assert_eq!(line(&s, &hidden).text, CAMERA);
    }
}
