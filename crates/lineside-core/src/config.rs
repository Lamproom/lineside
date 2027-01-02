//! `~/.config/lineside/config.toml`. Every key is optional; an empty or
//! missing file gives a working setup: shots in `~/Pictures/Screenshots`,
//! the `~/Downloads/current.png` and `last.png` links kept up to date, and
//! the screen-share picker asking which monitor to share.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub shots: ShotsConfig,
    pub shim: ShimConfig,
    pub marks: MarksConfig,
    pub lamp: LampConfig,
    pub share: ShareConfig,
    pub edit: EditConfig,
    pub bar: BarConfig,
    pub drawer: DrawerConfig,
    pub theme: ThemeConfig,
    /// `[[tidy]]` rules, first match wins; none by default.
    pub tidy: Vec<TidyRule>,
}

/// Moves or trashes old shots: `app` (any when empty or `*`, else the
/// window class, any case) older than `older_than_days`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TidyRule {
    #[serde(default)]
    pub app: String,
    pub older_than_days: u32,
    pub action: TidyAction,
    /// For `archive`: the folder shots move to, keeping their `YYYY/MM`
    /// folders. Outside the shots folder, or they would join the shelf
    /// again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TidyAction {
    /// Move to `to`.
    Archive,
    /// Move to the desktop's trash (`$XDG_DATA_HOME/Trash`).
    Delete,
}

/// How the whole desk is frozen before a pick.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum CaptureBackend {
    /// Built-in `ext-image-copy-capture-v1` or `zwlr-screencopy-v1` when advertised, else grim.
    #[default]
    Auto,
    /// Require built-in `ext-image-copy-capture-v1` or `zwlr-screencopy-v1`.
    Builtin,
    /// Always run grim.
    Grim,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ShotsConfig {
    /// Where shots are written, as `<dir>/YYYY/MM/DD-HHMM-<app>-<what>.png`.
    /// PNGs already in it (and below it) are put on the shelf at start.
    pub dir: String,
    /// Copy each new shot to the clipboard as a picture.
    pub clipboard: bool,
    /// Lamproom apps asked to hide their popups and titles for the frame
    /// (`hide_for_capture` on `$XDG_RUNTIME_DIR/<app>/<app>.sock`). Empty
    /// turns clean capture off.
    pub hide: Vec<String>,
    /// Read the text in every shot with tesseract, in the background at the
    /// lowest priority, so the drawer's search and `ls --text` find shots by
    /// what they show.
    pub read_text: bool,
    /// Black out detected secrets (token shapes and, when broker answers,
    /// granted secrets) on outgoing copies only, never on the kept shot.
    pub redact: bool,
    /// Which capture backend freezes the screen (`auto`, `builtin`, `grim`).
    #[serde(default)]
    pub capture: CaptureBackend,
}

impl Default for ShotsConfig {
    fn default() -> Self {
        ShotsConfig {
            dir: "~/Pictures/Screenshots".into(),
            clipboard: true,
            hide: vec!["telegraph".into(), "tannoy".into()],
            read_text: true,
            redact: true,
            capture: CaptureBackend::Auto,
        }
    }
}

impl ShotsConfig {
    pub fn path(&self) -> PathBuf {
        if let Some(d) = std::env::var_os("LINESIDE_SHOTS_DIR").filter(|v| !v.is_empty()) {
            return PathBuf::from(d);
        }
        crate::paths::expand(&self.dir)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ShimConfig {
    /// Keep `current.png` (the newest captured shot) and `last.png` (the one
    /// before) as links in `dir`, for prompts and scripts that read them.
    pub enabled: bool,
    pub dir: String,
}

impl Default for ShimConfig {
    fn default() -> Self {
        ShimConfig {
            enabled: true,
            dir: "~/Downloads".into(),
        }
    }
}

impl ShimConfig {
    pub fn path(&self) -> PathBuf {
        if let Some(d) = std::env::var_os("LINESIDE_SHIM_DIR").filter(|v| !v.is_empty()) {
            return PathBuf::from(d);
        }
        crate::paths::expand(&self.dir)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct MarksConfig {
    /// The colour of arrows, circles and lines drawn on a shot, `#rrggbb`.
    #[serde(deserialize_with = "hex_colour")]
    pub color: String,
}

impl Default for MarksConfig {
    fn default() -> Self {
        MarksConfig {
            color: "#ff5a4f".into(),
        }
    }
}

fn hex_colour<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let s = String::deserialize(d)?;
    match crate::colour::parse(&s) {
        Some(_) => Ok(s),
        None => Err(serde::de::Error::custom(format!(
            "`{s}` is not a color such as #ff5a4f"
        ))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LampConfig {
    /// Minutes the lamp stays frost after a shot (opening the drawer ends
    /// it sooner). 0 keeps it quiet.
    pub fresh_minutes: u32,
}

impl Default for LampConfig {
    fn default() -> Self {
        LampConfig { fresh_minutes: 10 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ShareConfig {
    /// Ask which monitor, window or region to share. Off, every share gets
    /// `monitor` without a picker.
    pub ask: bool,
    /// The monitor a share gets without asking: `leftmost`, `focused` or a
    /// connector name such as `DP-3`.
    pub monitor: String,
    /// Seconds a pick answers the next portal request too. Chrome asks
    /// twice per share (its preview, then Share); 0 asks every time.
    pub remember_secs: u32,
    /// When the app asks for it (the portal's `--allow-token`), let the
    /// portal hand it a restore token, so its next share of the same source
    /// starts without the picker.
    pub restore: bool,
}

impl Default for ShareConfig {
    fn default() -> Self {
        ShareConfig {
            ask: true,
            monitor: "leftmost".into(),
            remember_secs: 60,
            restore: true,
        }
    }
}

/// Which editor `e` opens for a shot.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum EditBackend {
    /// Built-in quick annotate unless `[edit] command` is set.
    #[default]
    Auto,
    /// Always open the built-in quick annotate window.
    Builtin,
    /// Always run `[edit] command`, else satty, else swappy.
    External,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct EditConfig {
    /// The editor `e` opens a shot in, as words; `{file}` is the shot. When
    /// unset and `backend` is `external`: satty, else swappy, whichever is
    /// installed. Either writes the edit back over the shot.
    pub command: Option<Vec<String>>,
    /// Editor backend (`auto`, `builtin`, `external`).
    #[serde(default)]
    pub backend: EditBackend,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct BarConfig {
    /// The layer-shell namespace of the bar surface, used to find its edge.
    pub namespace: String,
    /// Show today's shot count (or pending ask count) beside the camera glyph.
    pub show_count: bool,
}

impl Default for BarConfig {
    fn default() -> Self {
        BarConfig {
            namespace: "waybar".into(),
            show_count: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct DrawerConfig {
    /// The panel's width, its most height as a share of the screen, and the
    /// gap it keeps from the bar.
    pub width: f64,
    pub max_height: f64,
    pub gap: f64,
}

impl Default for DrawerConfig {
    fn default() -> Self {
        DrawerConfig {
            width: 460.0,
            max_height: 0.8,
            gap: 8.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    /// The font family for the drawer and the picker; the suite's when
    /// unset.
    pub font: Option<String>,
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        toml::from_str(text).map_err(|e| e.to_string().trim().replace('\n', " "))
    }

    /// The config and, when the file is broken, why (the defaults are used).
    pub fn load() -> (Config, Option<String>) {
        let path = crate::paths::config_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => match Config::parse(&text) {
                Ok(c) => (c, None),
                Err(e) => (Config::default(), Some(format!("{}: {e}", path.display()))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), None),
            Err(e) => (
                Config::default(),
                Some(format!("cannot read {}: {e}", path.display())),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_the_defaults() {
        let c = Config::parse("").unwrap();
        assert_eq!(c, Config::default());
        assert!(c.shim.enabled);
        assert!(c.share.ask);
        assert_eq!(c.share.remember_secs, 60);
    }

    #[test]
    fn the_example_parses() {
        let text = include_str!("../../../packaging/examples/config.toml");
        assert_eq!(Config::parse(text).unwrap().marks, MarksConfig::default());
    }

    #[test]
    fn tidy_rules_parse() {
        let c = Config::parse(
            "[[tidy]]\napp = \"Slack\"\nolder_than_days = 30\naction = \"archive\"\nto = \"~/Archive\"\n\n[[tidy]]\nolder_than_days = 365\naction = \"delete\"\n",
        )
        .unwrap();
        assert_eq!(c.tidy.len(), 2);
        assert_eq!(c.tidy[0].action, TidyAction::Archive);
        assert_eq!(c.tidy[1].app, "");
        assert!(Config::parse("[[tidy]]\nolder_than_days = 1\naction = \"shred\"").is_err());
        assert!(
            Config::parse("[[tidy]]\naction = \"delete\"").is_err(),
            "days are needed"
        );
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(Config::parse("[shots]\nfolder = \"x\"").is_err());
        assert!(Config::parse("[marks]\ncolor = \"red\"").is_err());
        let c = Config::parse("[marks]\ncolor = \"#88c0d0\"").unwrap();
        assert_eq!(c.marks.color, "#88c0d0");
        let c = Config::parse("[share]\nask = false\nmonitor = \"DP-3\"").unwrap();
        assert!(!c.share.ask);
        assert_eq!(c.share.monitor, "DP-3");
        let c = Config::parse("[edit]\ncommand = [\"satty\", \"-f\", \"{file}\"]").unwrap();
        assert_eq!(c.edit.command.unwrap()[2], "{file}");
        assert_eq!(c.shots.capture, CaptureBackend::Auto);
        assert_eq!(c.edit.backend, EditBackend::Auto);
    }

    #[test]
    fn capture_and_edit_backends_parse() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.shots.capture, CaptureBackend::Auto);
        assert_eq!(c.edit.backend, EditBackend::Auto);

        let c = Config::parse("[shots]\ncapture = \"builtin\"\n[edit]\nbackend = \"external\"")
            .unwrap();
        assert_eq!(c.shots.capture, CaptureBackend::Builtin);
        assert_eq!(c.edit.backend, EditBackend::External);

        let c =
            Config::parse("[shots]\ncapture = \"grim\"\n[edit]\nbackend = \"builtin\"").unwrap();
        assert_eq!(c.shots.capture, CaptureBackend::Grim);
        assert_eq!(c.edit.backend, EditBackend::Builtin);

        assert!(Config::parse("[shots]\ncapture = \"slurp\"").is_err());
        assert!(Config::parse("[edit]\nbackend = \"paint\"").is_err());
    }
}
