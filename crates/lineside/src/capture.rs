//! The outside world a shot needs: the desk from Hyprland, the frame from
//! grim, the clipboard from wl-copy, and the `current.png` links.

use anyhow::{Context, Result, anyhow, bail};
use lineside_core::geom::{self, Desk};
use std::path::Path;
use std::time::Duration;

/// The monitors and the windows they show. `LINESIDE_DESK` names a JSON
/// file with `monitors` and `clients` (what `hyprctl -j` prints), for tests
/// and for compositors other than Hyprland.
pub fn read_desk() -> Result<Desk> {
    let (monitors, clients) = match std::env::var_os("LINESIDE_DESK").filter(|v| !v.is_empty()) {
        Some(file) => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", Path::new(&file).display()))?;
            let v: serde_json::Value = serde_json::from_str(&text)?;
            (v["monitors"].to_string(), v["clients"].to_string())
        }
        None => (
            bar_anchor::hypr::query("j/monitors").context("asking Hyprland for monitors")?,
            bar_anchor::hypr::query("j/clients").context("asking Hyprland for windows")?,
        ),
    };
    let monitors = geom::parse_monitors(&monitors);
    if monitors.is_empty() {
        bail!("Hyprland lists no monitors");
    }
    let windows = geom::parse_windows(&clients, &monitors);
    Ok(Desk { monitors, windows })
}

/// Runs grim for the whole desk into `out` (a PPM, fast to write and read).
pub fn grab(out: &Path) -> Result<()> {
    let _ = std::fs::remove_file(out);
    let res = std::process::Command::new("grim")
        .args(["-t", "ppm"])
        .arg(out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| anyhow!("cannot run grim: {e}"))?;
    if !res.status.success() {
        let said = String::from_utf8_lossy(&res.stderr);
        bail!("grim failed: {}", said.trim());
    }
    if !out.exists() {
        bail!("grim wrote nothing");
    }
    Ok(())
}

/// Puts a PNG on the clipboard. wl-copy stays behind to serve it; it is
/// waited for on a thread so it never becomes a zombie.
pub fn to_clipboard(path: &Path) {
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    match std::process::Command::new("wl-copy")
        .args(["--type", "image/png"])
        .stdin(file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("lineside: cannot run wl-copy: {e}"),
    }
}

/// Points `current.png` at the new shot and `last.png` at the one before,
/// each with a rename so a reader never finds the link missing.
pub fn shim(dir: &Path, newest: &Path, previous: Option<&Path>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let link = |name: &str, to: &Path| -> Result<()> {
        let tmp = dir.join(format!(".{name}.lineside"));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(to, &tmp)?;
        std::fs::rename(&tmp, dir.join(name))
            .with_context(|| format!("linking {}", dir.join(name).display()))?;
        Ok(())
    };
    if let Some(p) = previous {
        link("last.png", p)?;
    }
    link("current.png", newest)
}

/// Waits a little for a drawer to close or a delay to pass.
pub fn pause(d: Duration) {
    if !d.is_zero() {
        std::thread::sleep(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_links_follow_the_shots() {
        let d = std::env::temp_dir().join(format!("lineside-shim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        shim(&d, Path::new("/s/1.png"), None).unwrap();
        assert_eq!(
            std::fs::read_link(d.join("current.png")).unwrap(),
            Path::new("/s/1.png")
        );
        assert!(std::fs::symlink_metadata(d.join("last.png")).is_err());
        shim(&d, Path::new("/s/2.png"), Some(Path::new("/s/1.png"))).unwrap();
        assert_eq!(
            std::fs::read_link(d.join("current.png")).unwrap(),
            Path::new("/s/2.png")
        );
        assert_eq!(
            std::fs::read_link(d.join("last.png")).unwrap(),
            Path::new("/s/1.png")
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
