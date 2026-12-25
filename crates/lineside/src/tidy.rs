//! Carrying out tidy rules: moving shots to an archive folder or to the
//! desktop's trash (the freedesktop.org layout, so the file manager can
//! put them back).

use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};

/// `$XDG_DATA_HOME/Trash`, else `~/.local/share/Trash`.
fn trash_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| lineside_core::paths::home().join(".local/share"))
        .join("Trash")
}

/// Moves a file to the trash with its `.trashinfo`, so "Restore" in a file
/// manager puts it back where it was.
pub fn trash(path: &Path) -> Result<PathBuf> {
    let dir = trash_dir();
    let (files, info) = (dir.join("files"), dir.join("info"));
    std::fs::create_dir_all(&files).with_context(|| format!("making {}", files.display()))?;
    std::fs::create_dir_all(&info).with_context(|| format!("making {}", info.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("{} has no file name", path.display()))?
        .to_string_lossy()
        .into_owned();
    let abs = std::path::absolute(path)?;
    // The info file is made first and exclusively: it claims the name.
    for n in 0..1000 {
        let base = if n == 0 {
            name.clone()
        } else {
            match name.rsplit_once('.') {
                Some((stem, ext)) => format!("{stem}.{n}.{ext}"),
                None => format!("{name}.{n}"),
            }
        };
        let info_path = info.join(format!("{base}.trashinfo"));
        let Ok(mut f) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        else {
            continue;
        };
        use std::io::Write;
        let l = lineside_core::time::local(lineside_core::now_ms());
        writeln!(
            f,
            "[Trash Info]\nPath={}\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            encode(&abs.to_string_lossy()),
            l.year,
            l.month,
            l.day,
            l.hour,
            l.minute,
            l.second
        )?;
        let dest = files.join(&base);
        if let Err(e) = move_file(path, &dest) {
            let _ = std::fs::remove_file(&info_path);
            return Err(e);
        }
        return Ok(dest);
    }
    Err(anyhow!("no free name in {} for {name}", files.display()))
}

/// Percent-encodes a path for a `.trashinfo`, keeping `/` and the
/// unreserved characters.
fn encode(p: &str) -> String {
    p.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Moves a shot into an archive folder, never over a file already there.
pub fn archive(path: &Path, to: &Path) -> Result<PathBuf> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    }
    let mut dest = to.to_path_buf();
    let mut n = 1;
    while dest.exists() {
        let stem = to.file_stem().unwrap_or_default().to_string_lossy();
        let ext = to.extension().map(|e| format!(".{}", e.to_string_lossy()));
        dest = to.with_file_name(format!("{stem}.{n}{}", ext.unwrap_or_default()));
        n += 1;
    }
    move_file(path, &dest)?;
    Ok(dest)
}

/// A rename, or a copy and remove across file systems.
fn move_file(from: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)
        .with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
    std::fs::remove_file(from).with_context(|| format!("removing {}", from.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trash_info_paths_are_encoded() {
        assert_eq!(encode("/home/a b/x%.png"), "/home/a%20b/x%25.png");
    }

    #[test]
    fn archive_never_overwrites() {
        let d = std::env::temp_dir().join(format!("lineside-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for (name, body) in [("a.png", "one"), ("b.png", "two")] {
            std::fs::write(d.join(name), body).unwrap();
        }
        let to = d.join("old/2026/x.png");
        assert_eq!(archive(&d.join("a.png"), &to).unwrap(), to);
        let second = archive(&d.join("b.png"), &to).unwrap();
        assert_eq!(second, d.join("old/2026/x.1.png"));
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "two");
        let _ = std::fs::remove_dir_all(&d);
    }
}
