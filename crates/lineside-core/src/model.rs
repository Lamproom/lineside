//! What Lineside knows: shots on the shelf, asks from agents waiting for
//! one, and the snapshot the bar and the drawer draw.

use serde::{Deserialize, Serialize};

/// A window a shot shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Seen {
    pub class: String,
    pub title: String,
}

/// One shot on the shelf.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Shot {
    /// Its number: 1 is the oldest on the shelf.
    pub id: u64,
    pub path: String,
    /// When it was taken, Unix milliseconds.
    pub at: u64,
    pub width: u32,
    pub height: u32,
    /// `region`, `window`, `monitor`, `added` for an outside PNG handed to
    /// `lineside add`, or `file` for one Lineside found in the folder (taken
    /// by something else).
    pub mode: String,
    /// The window most of it shows: its class and title.
    pub app: String,
    pub title: String,
    pub workspace: String,
    pub monitor: String,
    /// For a terminal: the folder its shell was in, and the git repository
    /// and commit that folder belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Every window it shows, most of it first.
    pub windows: Vec<Seen>,
    /// The arrows, circles and lines drawn on it, in its own pixels.
    pub marks: Vec<crate::mark::Mark>,
    /// The ask it answered, if an agent asked for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
    /// For a retake: the shot of the same region it repeats, the "before"
    /// to this "after".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair: Option<u64>,
    /// Marked to keep (`lineside keep`, `K` in the drawer): tidy rules pass
    /// it by.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// Where an added shot came from (`yard:<task>/<run>`,
    /// `logbook:<file>@<seconds>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Secrets blacked out on outgoing copies of this shot.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub redacted: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The last region shot: where it was, and the shot, so a retake takes the
/// same rectangle and pairs with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastRegion {
    pub rect: crate::geom::Rect,
    pub monitor: String,
    pub shot: u64,
}

impl Shot {
    /// `kitty · plos-origins`, `Chrome · Docs`: what it was of, short.
    pub fn caption(&self) -> String {
        let app = if self.app.is_empty() {
            self.mode.clone()
        } else {
            short_app(&self.app)
        };
        let what = self
            .repo
            .as_deref()
            .and_then(|r| r.rsplit('/').next())
            .map(String::from)
            .unwrap_or_else(|| self.title.clone());
        if what.is_empty() {
            app
        } else {
            format!("{app} \u{b7} {what}")
        }
    }

    pub fn path_buf(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(&self.path)
    }
}

/// `org.gnome.Nautilus` to `Nautilus`, `google-chrome` to `Chrome`.
pub fn short_app(class: &str) -> String {
    let last = class.rsplit('.').next().unwrap_or(class);
    match last.to_lowercase().as_str() {
        "google-chrome" | "chromium" => "Chrome".into(),
        "firefox" => "Firefox".into(),
        _ => last.to_string(),
    }
}

/// An agent waiting for a shot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Ask {
    pub id: u64,
    /// What it wants a picture of, in its own words.
    pub what: String,
    /// Where it asked from: the folder it runs in, shown by its last part.
    pub cwd: String,
    pub at: u64,
    /// When it stops waiting.
    pub until: u64,
}

impl Ask {
    /// `liner-notes`, from `~/Sites/liner-notes`.
    pub fn place(&self) -> String {
        std::path::Path::new(&self.cwd)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "a shell".into())
    }
}

/// The lamp, from quietest to most urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Nothing new.
    #[default]
    Quiet,
    /// A shot was just taken.
    Frost,
    /// An agent asked for a shot.
    Amber,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Quiet => "quiet",
            Level::Frost => "frost",
            Level::Amber => "amber",
        }
    }
}

/// Everything the bar and the drawer draw, as the daemon sees it now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Snapshot {
    pub level: Level,
    /// Shots taken today, and on the shelf in all.
    pub today: u32,
    pub kept: u64,
    /// The last week's shots, newest first, at most [`RECENT`].
    pub shots: Vec<Shot>,
    pub asks: Vec<Ask>,
    /// A pick is on screen.
    pub picking: bool,
    pub now: u64,
    /// The keys the compositor takes a region with (`Super+P`), when its
    /// config says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region_keys: Option<String>,
}

impl Snapshot {
    /// What takes a region, in words: its keys, else the command.
    pub fn keys(&self) -> &str {
        self.region_keys.as_deref().unwrap_or("lineside region")
    }
}

/// Most shots a snapshot carries.
pub const RECENT: usize = 200;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions() {
        let s = Shot {
            app: "kitty".into(),
            title: "nvim".into(),
            repo: Some("/home/n/Sites/plos-origins".into()),
            ..Default::default()
        };
        assert_eq!(s.caption(), "kitty \u{b7} plos-origins");
        let s = Shot {
            app: "google-chrome".into(),
            title: "Docs".into(),
            ..Default::default()
        };
        assert_eq!(s.caption(), "Chrome \u{b7} Docs");
        let s = Shot {
            mode: "region".into(),
            ..Default::default()
        };
        assert_eq!(s.caption(), "region");
        assert_eq!(short_app("org.gnome.Nautilus"), "Nautilus");
        let a = Ask {
            cwd: "/home/n/Sites/liner-notes".into(),
            ..Default::default()
        };
        assert_eq!(a.place(), "liner-notes");
    }
}
