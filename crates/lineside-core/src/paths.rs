//! Where Lineside keeps things. Every location can be moved with an
//! environment variable, which tests and development builds use to stay
//! away from an installed copy and from your real screenshots.

use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn xdg_config() -> PathBuf {
    env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
}

pub fn config_dir() -> PathBuf {
    env_dir("LINESIDE_CONFIG_DIR").unwrap_or_else(|| xdg_config().join("lineside"))
}

/// The shelf index and the logs.
pub fn state_dir() -> PathBuf {
    if let Some(d) = env_dir("LINESIDE_STATE_DIR") {
        return d;
    }
    env_dir("XDG_STATE_HOME")
        .unwrap_or_else(|| home().join(".local/state"))
        .join("lineside")
}

/// Thumbnails for the drawer.
pub fn cache_dir() -> PathBuf {
    if let Some(d) = env_dir("LINESIDE_CACHE_DIR") {
        return d;
    }
    env_dir("XDG_CACHE_HOME")
        .unwrap_or_else(|| home().join(".cache"))
        .join("lineside")
}

pub fn thumbs_dir() -> PathBuf {
    cache_dir().join("thumbs")
}

/// Before-and-after pairs joined into one picture, for copying.
pub fn pairs_dir() -> PathBuf {
    cache_dir().join("pairs")
}

/// Redacted outgoing copies, never replacing the kept shot on the shelf.
pub fn redacted_dir() -> PathBuf {
    cache_dir().join("redacted")
}

/// Content-addressed redacted copy for `id` with tag `tag`.
pub fn redacted_tagged_path(id: u64, tag: &str) -> PathBuf {
    redacted_dir().join(format!("{id}-{tag}.png"))
}

/// Newest cached redacted copy for `id`, if one exists on disk (used for
/// offline fallback and `ls --json` hints).
pub fn redacted_latest(id: u64) -> Option<PathBuf> {
    let prefix = format!("{id}-");
    let legacy = format!("{id}.png");
    let entries = std::fs::read_dir(redacted_dir()).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let matches = (name.starts_with(&prefix) && name.ends_with(".png")) || name == legacy;
        if !matches {
            continue;
        }
        let mtime = e
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| mtime >= *t) {
            best = Some((mtime, e.path()));
        }
    }
    best.map(|(_, p)| p)
}

/// Removes cached redacted copies for `id`, optionally keeping `keep`.
pub fn remove_redacted(id: u64, keep: Option<&Path>) {
    let prefix = format!("{id}-");
    let legacy = format!("{id}.png");
    let Ok(entries) = std::fs::read_dir(redacted_dir()) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let matches = (name.starts_with(&prefix) && name.ends_with(".png")) || name == legacy;
        if !matches {
            continue;
        }
        let p = e.path();
        if keep.is_some_and(|k| k == p) {
            continue;
        }
        let _ = std::fs::remove_file(p);
    }
}

/// Removes cached pictures (thumbnails, redacted copies, joined pairs) of
/// shots that are not among `known`. Numbers above `upto`, the highest when
/// `known` was read, are newer shots and left alone.
pub fn prune_caches(known: &std::collections::HashSet<u64>, upto: u64) {
    let gone = |part: &str| {
        part.parse::<u64>()
            .is_ok_and(|id| id <= upto && !known.contains(&id))
    };
    // `<id>.png`, `<id>-<tag>.png`, and `<before>-<after>[-...].png`.
    for (dir, ids) in [(thumbs_dir(), 1), (redacted_dir(), 1), (pairs_dir(), 2)] {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name
                .strip_suffix(".png")
                .is_some_and(|stem| stem.split('-').take(ids).any(gone))
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Where a daemon that quits leaves what it had on the clipboard, for the
/// next one to put back. In the runtime folder: memory, and only yours.
pub fn clipboard_dir() -> PathBuf {
    runtime_dir().join("clipboard")
}

/// Copies of shots handed to apps through the Screenshot portal: theirs to
/// keep, change or delete.
pub fn portal_dir() -> PathBuf {
    cache_dir().join("portal")
}

/// Signal Box (`credential-broker`) grant-agent socket, mirroring
/// `credential-broker/internal/paths/paths.go` `Resolve` + `GrantSocket`.
pub fn broker_socket() -> PathBuf {
    if let Some(s) = env_dir("LINESIDE_BROKER_SOCK") {
        return s;
    }
    let run = match env_dir("BROKER_HOME").filter(|p| p.is_absolute()) {
        Some(root) => root.join("run"),
        None => match env_dir("XDG_RUNTIME_DIR").filter(|p| p.is_absolute()) {
            Some(rt) => rt.join("broker"),
            None => env_dir("XDG_STATE_HOME")
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home().join(".local/state"))
                .join("broker"),
        },
    };
    let sock = run.join("grantd.sock");
    if sock.as_os_str().len() <= 100 {
        return sock;
    }
    let sum = crate::redact::sha256(run.as_os_str().as_encoded_bytes());
    let hex = crate::redact::hex_encode(&sum);
    std::env::temp_dir().join(format!("broker-{}.sock", &hex[..16]))
}

/// Modified time of `path` in Unix milliseconds, or `0` if unavailable.
pub fn file_mtime_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The last region shot, which `lineside retake` takes again.
pub fn last_region_file() -> PathBuf {
    state_dir().join("last-region.json")
}

/// The socket the daemon, the bar module, the drawer and the CLI share, and
/// the frozen frame a pick shows.
pub fn runtime_dir() -> PathBuf {
    if let Some(d) = env_dir("LINESIDE_RUNTIME_DIR") {
        return d;
    }
    if let Some(d) = env_dir("XDG_RUNTIME_DIR") {
        return d.join("lineside");
    }
    let base = env_dir("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join(format!("lineside-{}", unsafe { libc::getuid() }))
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("lineside.sock")
}

/// Held (flock) by the running daemon.
pub fn lock_path() -> PathBuf {
    runtime_dir().join("daemon.lock")
}

/// The whole desk, captured the moment a pick starts.
pub fn frame_path() -> PathBuf {
    runtime_dir().join("frame.ppm")
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

/// The user's stylesheet for the drawer and the picker, loaded over the
/// suite's look and `~/.config/bar-anchor/style.css`.
pub fn style_file() -> PathBuf {
    config_dir().join("style.css")
}

/// The shelf index: one row per shot.
pub fn db_file() -> PathBuf {
    state_dir().join("shelf.db")
}

pub fn daemon_log() -> PathBuf {
    state_dir().join("daemon.log")
}

pub fn board_log() -> PathBuf {
    state_dir().join("board.log")
}

/// `~` and `$HOME` at the start of a configured path.
pub fn expand(p: &str) -> PathBuf {
    if p == "~" {
        return home();
    }
    if let Some(rest) = p.strip_prefix("~/") {
        return home().join(rest);
    }
    if let Some(rest) = p.strip_prefix("$HOME/") {
        return home().join(rest);
    }
    PathBuf::from(p)
}

/// Creates a directory only this user can look into.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// A log past this size is rolled over to `<name>.1` when it is opened.
pub const LOG_MAX: u64 = 1024 * 1024;

/// Opens a log for appending, first moving it to `<name>.1` when it is over
/// [`LOG_MAX`], so logs never grow without bound.
pub fn open_log(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        private_dir(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        std::fs::rename(path, old)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

/// Waybar's config directory.
pub fn waybar_dir() -> PathBuf {
    xdg_config().join("waybar")
}

/// Shows a path under the home directory as `~/...`.
pub fn tilde(p: &Path) -> String {
    match p.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// Linux names a running program's replaced binary `<path> (deleted)`.
const DELETED: &str = " (deleted)";

/// A program path as `/proc/self/exe` reports it, without the ` (deleted)`
/// Linux adds once the file was replaced, and whether it was.
pub fn split_deleted(p: &Path) -> (PathBuf, bool) {
    let s = p.to_string_lossy();
    match s.strip_suffix(DELETED) {
        Some(rest) => (PathBuf::from(rest), true),
        None => (p.to_path_buf(), false),
    }
}

/// This program's installed path, still right after an upgrade replaced
/// the file.
pub fn exe() -> Option<PathBuf> {
    std::env::current_exe().ok().map(|p| split_deleted(&p).0)
}

/// The binary this process runs was replaced on disk: an upgrade installed
/// a new one, and this process is the old code.
pub fn exe_replaced() -> bool {
    std::fs::read_link("/proc/self/exe").is_ok_and(|p| split_deleted(&p).1)
}

/// A sibling program installed next to this one (`lineside-board` beside
/// `lineside`), else its bare name for `PATH`.
pub fn sibling(name: &str) -> std::ffi::OsString {
    exe()
        .as_ref()
        .and_then(|e| e.parent())
        .map(|dir| dir.join(name))
        .filter(|p| p.exists())
        .map(|p| p.into_os_string())
        .unwrap_or_else(|| name.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_binaries() {
        assert_eq!(
            split_deleted(Path::new("/home/n/.local/bin/lineside (deleted)")),
            (PathBuf::from("/home/n/.local/bin/lineside"), true)
        );
        assert_eq!(
            split_deleted(Path::new("/usr/bin/lineside")),
            (PathBuf::from("/usr/bin/lineside"), false)
        );
    }

    #[test]
    fn expands_home() {
        let h = home();
        assert_eq!(expand("~/Pictures"), h.join("Pictures"));
        assert_eq!(expand("$HOME/x"), h.join("x"));
        assert_eq!(expand("/srv/shots"), PathBuf::from("/srv/shots"));
    }

    #[test]
    fn logs_roll_over() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("lineside-log-{}", std::process::id()));
        let log = dir.join("daemon.log");
        open_log(&log).unwrap().write_all(b"small\n").unwrap();
        std::fs::write(&log, vec![b'x'; LOG_MAX as usize + 1]).unwrap();
        open_log(&log).unwrap().write_all(b"fresh\n").unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "fresh\n");
        assert!(dir.join("daemon.log.1").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
