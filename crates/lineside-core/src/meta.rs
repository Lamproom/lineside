//! What a shot was of: the windows in its frame, the workspace and monitor,
//! and for a terminal the folder, repository and commit its shell was at.
//! Also the shot's file name, which says the same in a few words.

use crate::geom::{Desk, Rect};
use crate::model::{Seen, Shot};
use std::path::{Path, PathBuf};

/// Terminals whose shell's folder is worth recording.
const TERMINALS: [&str; 6] = [
    "kitty",
    "Alacritty",
    "foot",
    "org.wezfurlong.wezterm",
    "com.mitchellh.ghostty",
    "neovide",
];

/// Fills in what the desk says about the frame `rect`, with `mode`.
pub fn describe(desk: &Desk, rect: &Rect, mode: &str) -> Shot {
    let windows = desk.windows_in(rect);
    // The window the shot is of: the one that fills most of it, if it
    // fills a fair part.
    let main = windows
        .first()
        .filter(|(_, share)| *share >= 0.3)
        .map(|(w, _)| *w)
        // On niri: the window with focus, the best there is to go by.
        .or_else(|| desk.unplaced_in(rect));
    let monitor = desk.main_monitor(rect);
    let mut shot = Shot {
        mode: mode.into(),
        width: rect.w.max(0) as u32,
        height: rect.h.max(0) as u32,
        monitor: monitor.map(|m| m.name.clone()).unwrap_or_default(),
        workspace: main
            .map(|w| w.workspace_name.clone())
            .or_else(|| monitor.map(|m| m.workspace_name.clone()))
            .unwrap_or_default(),
        windows: windows
            .iter()
            .map(|(w, _)| Seen {
                class: w.class.clone(),
                title: w.title.clone(),
            })
            .collect(),
        ..Default::default()
    };
    if let Some(w) = main {
        shot.app = w.class.clone();
        shot.title = w.title.clone();
        if TERMINALS.contains(&w.class.as_str())
            && let Some(cwd) = shell_dir(w.pid)
        {
            if let Some((repo, commit)) = repository(&cwd) {
                shot.repo = Some(repo.display().to_string());
                shot.commit = commit;
            }
            shot.cwd = Some(cwd.display().to_string());
        }
    }
    shot
}

/// The folder a terminal's shell is in: the newest process under the
/// terminal's that is not the terminal itself. A terminal with several
/// windows in one process (kitty's single instance) gives the newest shell,
/// which is usually the window you are looking at.
pub fn shell_dir(pid: i64) -> Option<PathBuf> {
    if pid <= 0 {
        return None;
    }
    let mut best: Option<(u64, i64)> = None;
    let mut queue = vec![pid];
    let mut seen = 0;
    while let Some(p) = queue.pop() {
        seen += 1;
        if seen > 256 {
            break;
        }
        for child in children(p) {
            if let Some(start) = start_time(child)
                && best.is_none_or(|(s, _)| start > s)
            {
                best = Some((start, child));
            }
            queue.push(child);
        }
    }
    let (_, pid) = best?;
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

fn children(pid: i64) -> Vec<i64> {
    let mut out = vec![];
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return out;
    };
    for t in tasks.flatten() {
        if let Ok(text) = std::fs::read_to_string(t.path().join("children")) {
            out.extend(
                text.split_whitespace()
                    .filter_map(|n| n.parse::<i64>().ok()),
            );
        }
    }
    out
}

/// A process's start time in clock ticks since boot (field 22 of stat).
fn start_time(pid: i64) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may hold spaces and parentheses; fields follow the
    // last ')'.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// The repository a folder is in, and its commit (short), read from the
/// files under `.git` without running git.
pub fn repository(dir: &Path) -> Option<(PathBuf, Option<String>)> {
    let mut d = Some(dir);
    while let Some(here) = d {
        let dot = here.join(".git");
        if dot.is_dir() {
            return Some((here.to_path_buf(), head_commit(&dot)));
        }
        if dot.is_file() {
            // A worktree or submodule: `gitdir: <path>`.
            let text = std::fs::read_to_string(&dot).ok()?;
            let gitdir = text.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = here.join(gitdir);
            return Some((here.to_path_buf(), head_commit(&gitdir)));
        }
        d = here.parent();
    }
    None
}

fn head_commit(gitdir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
    let head = head.trim();
    let full = match head.strip_prefix("ref:") {
        None => head.to_string(),
        Some(r) => {
            let r = r.trim();
            // A worktree keeps its refs in the main repository.
            let common = std::fs::read_to_string(gitdir.join("commondir"))
                .ok()
                .map(|c| gitdir.join(c.trim()))
                .unwrap_or_else(|| gitdir.to_path_buf());
            std::fs::read_to_string(common.join(r))
                .ok()
                .map(|s| s.trim().to_string())
                .or_else(|| {
                    let packed = std::fs::read_to_string(common.join("packed-refs")).ok()?;
                    packed.lines().find_map(|l| {
                        let (sha, name) = l.split_once(' ')?;
                        (name == r).then(|| sha.to_string())
                    })
                })?
        }
    };
    (full.len() >= 7 && full.chars().all(|c| c.is_ascii_hexdigit())).then(|| full[..7].to_string())
}

/// Lower case letters, digits and single hyphens, at most `max` long.
pub fn slug(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= max {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

/// Checks that an added shot's source has the form `KIND:REF` with an ASCII
/// kind (`[A-Za-z0-9_-]+`), a non-empty ref and no control characters.
pub fn valid_source(s: &str) -> bool {
    let Some((kind, rest)) = s.split_once(':') else {
        return false;
    };
    !kind.is_empty()
        && kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !rest.is_empty()
        && !s.chars().any(char::is_control)
}

/// The dated folder (`<dir>/YYYY/MM`) and filename stem for `shot`.
pub fn file_stem(dir: &Path, shot: &Shot) -> (PathBuf, String) {
    let l = crate::time::local(shot.at);
    let folder = dir
        .join(format!("{:04}", l.year))
        .join(format!("{:02}", l.month));
    let app = slug(&crate::model::short_app(&shot.app), 16);
    let what = shot
        .repo
        .as_deref()
        .and_then(|r| r.rsplit('/').next())
        .map(|r| slug(r, 28))
        .unwrap_or_else(|| {
            let words: Vec<&str> = shot.title.split_whitespace().take(4).collect();
            slug(&words.join(" "), 28)
        });
    let mut parts = vec![format!("{:02}-{:02}{:02}", l.day, l.hour, l.minute)];
    if app.is_empty() {
        parts.push(shot.mode.clone());
    } else {
        parts.push(app.clone());
    }
    if !what.is_empty() && what != app {
        parts.push(what);
    }
    (folder, parts.join("-"))
}

/// `<dir>/2026/12/17-0904-kitty-plos-origins.png`: the day and time, the
/// app and what it showed (the repository, else the title's first words).
/// A name already taken gets `-2`, `-3`.
pub fn file_name(dir: &Path, shot: &Shot) -> PathBuf {
    let (folder, stem) = file_stem(dir, shot);
    let mut path = folder.join(format!("{stem}.png"));
    let mut n = 2;
    while path.exists() {
        path = folder.join(format!("{stem}-{n}.png"));
        n += 1;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::tests::desk;

    #[test]
    fn describes_what_is_in_the_frame() {
        let d = desk();
        let s = describe(&d, &Rect::new(2600, 100, 600, 300), "region");
        assert_eq!(s.app, "kitty");
        assert_eq!(s.title, "make test");
        assert_eq!(s.workspace, "2");
        assert_eq!(s.monitor, "DP-2");
        assert_eq!(s.windows[0].class, "kitty");
        // The whole desk: four windows, and Slack fills half of it.
        let s = describe(&d, &Rect::new(0, 0, 5120, 1440), "monitor");
        assert_eq!(s.windows.len(), 4);
        assert_eq!(s.app, "Slack");
        // The gap above the windows shows none.
        let s = describe(&d, &Rect::new(0, 0, 400, 40), "region");
        assert_eq!((s.app.as_str(), s.monitor.as_str()), ("", "DP-3"));
    }

    /// niri gives tiled windows no position, and every shot there was
    /// `region` with no app (2026-12-27 to 30).
    #[test]
    fn a_window_with_focus_but_no_position_names_the_shot() {
        let mut d = desk();
        let w = crate::geom::Window {
            class: "kitty".into(),
            title: "make test".into(),
            ..d.windows.iter().find(|w| w.focus == 0).unwrap().clone()
        };
        d.windows.clear();
        let on = d
            .monitors
            .iter()
            .find(|m| m.workspaces.contains(&w.workspace))
            .unwrap()
            .rect;
        let off = d.monitors.iter().find(|m| m.rect != on).unwrap().rect;
        d.focused = Some(w);
        let s = describe(&d, &on, "region");
        assert_eq!((s.app.as_str(), s.title.as_str()), ("kitty", "make test"));
        assert!(s.windows.is_empty(), "nobody saw it in the frame");
        assert_eq!(describe(&d, &off, "region").app, "");
    }

    #[test]
    fn finds_the_repository_and_commit() {
        let root = std::env::temp_dir().join(format!("lineside-repo-{}", std::process::id()));
        let git = root.join(".git");
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(git.join("refs/heads/main"), "4f1c2e9aabbccdd\n").unwrap();
        let (repo, commit) = repository(&root.join("src/deep")).unwrap();
        assert_eq!(repo, root);
        assert_eq!(commit.as_deref(), Some("4f1c2e9"));
        std::fs::remove_file(git.join("refs/heads/main")).unwrap();
        std::fs::write(
            git.join("packed-refs"),
            "# pack\n1234567890ab refs/heads/main\n",
        )
        .unwrap();
        assert_eq!(repository(&root).unwrap().1.as_deref(), Some("1234567"));
        assert!(repository(Path::new("/")).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn names_say_when_and_what() {
        let dir = std::env::temp_dir().join(format!("lineside-names-{}", std::process::id()));
        let at = 1_797_500_000_000;
        let l = crate::time::local(at);
        let shot = Shot {
            at,
            app: "kitty".into(),
            title: "nvim".into(),
            repo: Some("/home/n/Sites/plos-origins".into()),
            ..Default::default()
        };
        let p = file_name(&dir, &shot);
        let stem = format!(
            "{:02}-{:02}{:02}-kitty-plos-origins.png",
            l.day, l.hour, l.minute
        );
        assert_eq!(p, dir.join(format!("{:04}/{:02}/{stem}", l.year, l.month)));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"x").unwrap();
        assert!(
            file_name(&dir, &shot)
                .to_string_lossy()
                .ends_with("plos-origins-2.png")
        );
        let bare = Shot {
            at,
            mode: "region".into(),
            ..Default::default()
        };
        assert!(
            file_name(&dir, &bare)
                .to_string_lossy()
                .ends_with(&format!("{:02}{:02}-region.png", l.hour, l.minute))
        );
        let chrome = Shot {
            at,
            app: "google-chrome".into(),
            title: "Pull request #12 \u{b7} Lamproom/lineside".into(),
            ..Default::default()
        };
        assert!(
            file_name(&dir, &chrome)
                .to_string_lossy()
                .ends_with("-chrome-pull-request-12.png"),
            "{}",
            file_name(&dir, &chrome).display()
        );
        assert_eq!(slug("  Hello, World!! ", 40), "hello-world");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_sources() {
        assert!(valid_source("yard:forge/123"));
        assert!(valid_source("logbook:rec.mp4@12"));
        assert!(valid_source("my-app_1:a:b"));
        for bad in [
            "",
            "yard:",
            ":123",
            "bare",
            "yard:a\nb",
            "bad kind:123",
            "yard:a\0b",
        ] {
            assert!(!valid_source(bad), "expected invalid: {bad:?}");
        }
    }
}
