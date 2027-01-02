//! The outside world a shot needs: the desk from the compositor, the frame from
//! `ext-image-copy-capture-v1` (falling back to `zwlr-screencopy-v1` and
//! `grim`), the clipboard fallback (`wl-copy`), and the `current.png` links.

use anyhow::{Context, Result, anyhow, bail};
use lineside_core::config::CaptureBackend;
use lineside_core::geom::{self, Desk};
use lineside_core::paths;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long the apps hide for: enough for grim, short enough that a title
/// is back before anyone looks for it.
pub const HIDE_MS: u64 = 400;
/// How long to wait for the apps' answers before taking the frame anyway.
pub const HIDE_WAIT: Duration = Duration::from_millis(150);
/// After an answer, a few frames for the bar and the compositor to draw
/// the hidden state.
pub const HIDE_SETTLE: Duration = Duration::from_millis(100);

/// Why a window cannot be picked or cut out.
pub const NO_PLACE: &str =
    "niri does not say where a tiled window is; take a region or the monitor instead";

fn kdl_region_keys(
    kind: bar_anchor::Compositor,
    roadbed_cfg: Option<PathBuf>,
    niri_cfg: Option<PathBuf>,
    config_root: Option<&Path>,
) -> Option<String> {
    let mut candidates = Vec::new();
    let mut push = |p: PathBuf| {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    };
    if kind == bar_anchor::Compositor::Roadbed {
        if let Some(p) = roadbed_cfg {
            push(p);
        }
        if let Some(root) = config_root {
            push(root.join("roadbed/config.kdl"));
        }
        if let Some(p) = niri_cfg {
            push(p);
        }
        if let Some(root) = config_root {
            push(root.join("niri/config.kdl"));
        }
    } else if let Some(p) = niri_cfg {
        push(p);
    } else if let Some(root) = config_root {
        push(root.join("niri/config.kdl"));
    }
    candidates.into_iter().find_map(|file| {
        std::fs::read_to_string(file)
            .ok()
            .and_then(|text| lineside_core::keys::niri_region(&text))
    })
}

/// The keys the compositor takes a region with, when it says.
pub fn region_keys() -> Option<String> {
    use lineside_core::keys;
    if std::env::var_os("LINESIDE_DESK").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    if let Some(kind) = bar_anchor::compositor_kind().filter(|c| c.is_niri_like()) {
        let env_path = |var: &str| {
            std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let cfg_dir = paths::config_dir();
        return kdl_region_keys(
            kind,
            env_path("ROADBED_CONFIG"),
            env_path("NIRI_CONFIG"),
            cfg_dir.parent(),
        );
    }
    bar_anchor::binds().ok()?.into_iter().find_map(|b| {
        let run = b.lua_dispatch.as_deref().unwrap_or(&b.arg);
        let words: Vec<&str> = run
            .split(|c: char| c.is_whitespace() || "()[]\"'".contains(c))
            .filter(|w| !w.is_empty() && *w != "hl.dsp.exec_cmd")
            .collect();
        if !keys::takes_region(&words) {
            return None;
        }
        let held = [(64, "Super"), (4, "Ctrl"), (8, "Alt"), (1, "Shift")];
        let mut parts: Vec<&str> = held
            .iter()
            .filter(|(m, _)| b.modmask & m != 0)
            .map(|(_, n)| *n)
            .collect();
        parts.push(&b.key);
        Some(parts.join("+"))
    })
}

/// Whether stock niri is the compositor (not Roadbed).
pub fn on_niri() -> bool {
    is_stock_niri(bar_anchor::compositor_kind())
}

/// Whether Roadbed is the compositor.
pub fn on_roadbed() -> bool {
    bar_anchor::compositor_kind() == Some(bar_anchor::Compositor::Roadbed)
}

/// Whether niri or a niri-compatible compositor (Roadbed) is running.
pub fn on_niri_like() -> bool {
    bar_anchor::compositor_kind().is_some_and(bar_anchor::Compositor::is_niri_like)
}

pub(crate) fn is_stock_niri(kind: Option<bar_anchor::Compositor>) -> bool {
    kind == Some(bar_anchor::Compositor::Niri)
}

/// The monitors and the windows they show. `LINESIDE_DESK` names a JSON
/// file with `monitors` and `clients` (what `hyprctl -j` prints), for tests
/// and for overrides.
pub fn read_desk() -> Result<Desk> {
    if let Some(file) = std::env::var_os("LINESIDE_DESK").filter(|v| !v.is_empty()) {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", Path::new(&file).display()))?;
        let v: serde_json::Value = serde_json::from_str(&text)?;
        let monitors = geom::parse_monitors(&v["monitors"].to_string());
        if monitors.is_empty() {
            bail!("compositor lists no monitors");
        }
        let windows = geom::parse_windows(&v["clients"].to_string(), &monitors);
        let focused = geom::parse_unplaced(&v["clients"].to_string());
        return Ok(Desk {
            monitors,
            windows,
            focused,
        });
    }
    let monitors: Vec<geom::Monitor> = bar_anchor::monitors()
        .context("asking compositor for monitors")?
        .into_iter()
        .map(to_geom_monitor)
        .collect();
    if monitors.is_empty() {
        bail!("compositor lists no monitors");
    }
    let raw_windows = bar_anchor::windows().context("asking compositor for windows")?;
    let shown = |ws: i64| monitors.iter().any(|m| m.workspaces.contains(&ws));
    // niri places floating windows only; the one with focus still names a
    // shot.
    let focused = raw_windows
        .iter()
        .find(|w| w.focus_history_id == Some(0) && !w.has_geometry)
        .cloned()
        .map(to_geom_window);
    let mut windows: Vec<geom::Window> = raw_windows
        .into_iter()
        .filter(|w| w.mapped && !w.hidden && w.has_geometry && w.width > 0.0 && w.height > 0.0)
        .filter(|w| w.pinned || shown(w.workspace_id))
        .map(to_geom_window)
        .collect();
    windows.sort_by_key(|w| {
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
    Ok(Desk {
        monitors,
        windows,
        focused,
    })
}

/// The monitors and every window that could be shared again, the ones on a
/// hidden workspace and the ones niri gives no position for included.
pub fn read_shareable() -> Result<Desk> {
    if std::env::var_os("LINESIDE_DESK").is_some_and(|v| !v.is_empty()) {
        return read_desk();
    }
    let windows = bar_anchor::windows().context("asking compositor for windows")?;
    Ok(Desk {
        monitors: read_monitors()?,
        windows: windows.into_iter().map(to_geom_window).collect(),
        focused: None,
    })
}

/// The monitors alone (no window list), for callers that do not need windows.
pub fn read_monitors() -> Result<Vec<geom::Monitor>> {
    if let Some(file) = std::env::var_os("LINESIDE_DESK").filter(|v| !v.is_empty()) {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", Path::new(&file).display()))?;
        let v: serde_json::Value = serde_json::from_str(&text)?;
        let monitors = geom::parse_monitors(&v["monitors"].to_string());
        if monitors.is_empty() {
            bail!("compositor lists no monitors");
        }
        return Ok(monitors);
    }
    let monitors: Vec<geom::Monitor> = bar_anchor::monitors()
        .context("asking compositor for monitors")?
        .into_iter()
        .map(to_geom_monitor)
        .collect();
    if monitors.is_empty() {
        bail!("compositor lists no monitors");
    }
    Ok(monitors)
}

fn to_geom_window(w: bar_anchor::Window) -> geom::Window {
    geom::Window {
        address: w.id,
        class: w.app_id,
        title: w.title,
        pid: w.pid.unwrap_or(0),
        rect: geom::Rect::new(
            w.x.round() as i32,
            w.y.round() as i32,
            w.width.round() as i32,
            w.height.round() as i32,
        ),
        workspace: w.workspace_id,
        workspace_name: w.workspace_name,
        floating: w.floating,
        pinned: w.pinned,
        fullscreen: w.fullscreen,
        focus: w.focus_history_id.unwrap_or(i64::MAX),
    }
}

fn to_geom_monitor(m: bar_anchor::Monitor) -> geom::Monitor {
    let mut workspaces = Vec::new();
    let workspace_name = if let Some(active) = m.active_workspace {
        workspaces.push(active.id);
        active.name
    } else {
        String::new()
    };
    if let Some(special) = m.special_workspace
        && special.id != 0
    {
        workspaces.push(special.id);
    }
    geom::Monitor {
        name: m.name,
        rect: geom::Rect::new(
            m.x.round() as i32,
            m.y.round() as i32,
            m.width.round() as i32,
            m.height.round() as i32,
        ),
        scale: if m.scale > 0.0 { m.scale } else { 1.0 },
        focused: m.focused,
        workspaces,
        workspace_name,
    }
}

/// Captures the whole desk into `out` (a binary PPM) using the configured
/// backend: native `ext-image-copy-capture-v1` (falling back to
/// `zwlr-screencopy-v1`, then `grim`) on `Auto`, native capture only on
/// `Builtin`, or always `grim` on `Grim`.
pub fn grab(out: &Path, monitors: &[geom::Monitor], backend: CaptureBackend) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    let _ = monitors;
    let _ = std::fs::remove_file(out);
    match backend {
        CaptureBackend::Grim => grab_grim(out),
        #[cfg(target_os = "linux")]
        CaptureBackend::Builtin => crate::screencopy::grab(out, monitors),
        #[cfg(not(target_os = "linux"))]
        CaptureBackend::Builtin => bail!("built-in screencopy is Linux only"),
        #[cfg(target_os = "linux")]
        CaptureBackend::Auto => match crate::screencopy::try_grab(out, monitors) {
            Ok(true) => Ok(()),
            Ok(false) => grab_grim(out),
            Err(native_err) => {
                eprintln!("lineside: native screencopy failed ({native_err:#}); trying grim");
                grab_grim(out).map_err(|grim_err| {
                    anyhow!(
                        "native screencopy failed ({native_err:#}); grim fallback failed ({grim_err:#})"
                    )
                })
            }
        },
        #[cfg(not(target_os = "linux"))]
        CaptureBackend::Auto => grab_grim(out),
    }
}

fn run_cmd_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
    capture_stderr: bool,
    input: Option<Vec<u8>>,
) -> Result<(std::process::ExitStatus, String)> {
    use std::io::Read;
    if input.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    }
    cmd.stdout(std::process::Stdio::null());
    if capture_stderr {
        cmd.stderr(std::process::Stdio::piped());
    } else {
        cmd.stderr(std::process::Stdio::null());
    }
    let mut child = cmd.spawn()?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let stderr_rx = capture_stderr.then(|| {
        let pipe = child.stderr.take();
        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(p) = pipe {
                let _ = p.take(64 * 1024).read_to_end(&mut buf);
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
        rx
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("command timed out after {} s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stderr = stderr_rx
        .and_then(|rx| rx.recv_timeout(Duration::from_millis(500)).ok())
        .unwrap_or_default();
    Ok((status, stderr))
}

/// Runs grim for the whole desk into `out` (a PPM, fast to write and read).
pub fn grab_grim(out: &Path) -> Result<()> {
    let _ = std::fs::remove_file(out);
    let mut cmd = std::process::Command::new("grim");
    cmd.args(["-t", "ppm"])
        .arg(out)
        .stdin(std::process::Stdio::null());
    let (status, stderr) = run_cmd_timeout(cmd, Duration::from_secs(4), true, None)
        .map_err(|e| anyhow!("cannot run grim: {e}"))?;
    if !status.success() {
        bail!("grim failed: {}", stderr.trim());
    }
    if !out.exists() {
        bail!("grim wrote nothing");
    }
    Ok(())
}

/// An app's socket: `<APP>_RUNTIME_DIR/<app>.sock` when that is set (each
/// Lamproom app honours it), else `$XDG_RUNTIME_DIR/<app>/<app>.sock`.
/// `None` for a name that is not a plain app name.
pub fn app_socket(app: &str) -> Option<PathBuf> {
    Some(app_dir(app)?.join(format!("{app}.sock")))
}

/// The directory an app keeps its socket in.
fn app_dir(app: &str) -> Option<PathBuf> {
    let plain = !app.is_empty()
        && app
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !plain {
        return None;
    }
    let var = format!("{}_RUNTIME_DIR", app.to_ascii_uppercase().replace('-', "_"));
    match std::env::var_os(&var).filter(|v| !v.is_empty()) {
        Some(d) => Some(PathBuf::from(d)),
        None => {
            let run = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?;
            Some(PathBuf::from(run).join(app))
        }
    }
}

/// Asks each app to hide its popups and titles for `ms` milliseconds and
/// waits at most `wait` for their answers. The apps that had something to
/// hide: one that says it did not (`"hidden":false`), is not running, too old to know the request, or slow is left as it
/// is, and the frame is taken anyway.
pub fn hide_for_capture(apps: &[String], ms: u64, wait: Duration) -> Vec<String> {
    let deadline = Instant::now() + wait;
    let asks: Vec<_> = apps
        .iter()
        .filter_map(|a| Some((a.clone(), app_socket(a)?)))
        .map(|(app, sock)| std::thread::spawn(move || ask_hide(&sock, ms, deadline).then_some(app)))
        .collect();
    asks.into_iter()
        .filter_map(|h| h.join().ok().flatten())
        .collect()
}

fn ask_hide(sock: &Path, ms: u64, deadline: Instant) -> bool {
    let left = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    let line = format!("{{\"cmd\":\"hide_for_capture\",\"ms\":{ms}}}\n");
    ask_app(sock, &line, left).unwrap_or(false)
}

/// One request line on an app's socket, and whether it said yes. An error
/// is an app that is not there or did not answer in time.
fn ask_app(sock: &Path, line: &str, wait: Duration) -> std::io::Result<bool> {
    let s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(wait))?;
    s.set_write_timeout(Some(wait))?;
    (&s).write_all(line.as_bytes())?;
    let mut said = String::new();
    BufReader::new(&s).read_line(&mut said)?;
    Ok(serde_json::from_str::<serde_json::Value>(&said)
        .is_ok_and(|v| v["ok"] == true && v["hidden"] != false))
}

/// How long Layover gets to answer.
const LAYOVER_WAIT: Duration = Duration::from_millis(100);

/// The Layover that was told a colour is being picked, until it is told the
/// pick is over.
static TOLD: Mutex<Option<PathBuf>> = Mutex::new(None);

/// While this lives, Layover's night light is off, so the screen shows the
/// colours that are read from it. Costs nothing when Layover is not
/// running, or too old to know the request.
pub struct TrueColours(());

impl TrueColours {
    pub fn ask() -> TrueColours {
        // Layover's socket is not named after it, as the other apps' are.
        let sock = app_dir("layover").map(|d| d.join("daemon.sock"));
        if let Some(sock) = sock.filter(|s| s.exists()) {
            // Told the end too even when no answer comes: it may have heard.
            *TOLD.lock().unwrap_or_else(|e| e.into_inner()) = Some(sock.clone());
            let _ = ask_app(&sock, &picking_line(true), LAYOVER_WAIT);
        }
        TrueColours(())
    }

    /// Gives the night light back, once.
    pub fn done() {
        let told = TOLD.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(sock) = told {
            let _ = ask_app(&sock, &picking_line(false), LAYOVER_WAIT);
        }
    }
}

impl Drop for TrueColours {
    fn drop(&mut self) {
        TrueColours::done();
    }
}

fn picking_line(on: bool) -> String {
    format!("{{\"cmd\":\"picking\",\"on\":{on}}}\n")
}

/// Fallback PNG clipboard copy via `wl-copy` when native Wayland data
/// control is unavailable. `wl-copy` forks to serve after reading stdin, so
/// waiting for its exit status catches launch and display errors.
pub fn wl_copy_image(path: &Path) -> Result<()> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut cmd = std::process::Command::new("wl-copy");
    cmd.args(["--type", "image/png"]).stdin(file);
    let (status, _) = run_cmd_timeout(cmd, Duration::from_secs(3), false, None)
        .map_err(|e| anyhow!("cannot run wl-copy: {e}"))?;
    if !status.success() {
        bail!("wl-copy failed ({status})");
    }
    Ok(())
}

/// Fallback text clipboard copy via `wl-copy` when native Wayland data
/// control or the daemon is unavailable.
pub fn wl_copy_text(text: &str) -> Result<()> {
    let cmd = std::process::Command::new("wl-copy");
    let (status, _) = run_cmd_timeout(
        cmd,
        Duration::from_secs(3),
        false,
        Some(text.as_bytes().to_vec()),
    )
    .map_err(|e| anyhow!("cannot run wl-copy: {e}"))?;
    if !status.success() {
        bail!("wl-copy failed ({status})");
    }
    Ok(())
}

/// Atomically points one shim link (`current.png` or `last.png`) at `to`.
pub fn link_one(dir: &Path, name: &str, to: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.lineside"));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(to, &tmp)?;
    std::fs::rename(&tmp, dir.join(name))
        .with_context(|| format!("linking {}", dir.join(name).display()))?;
    Ok(())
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
    fn app_sockets_are_plain_names_only() {
        assert!(app_socket("../etc").is_none());
        assert!(app_socket("").is_none());
        assert!(app_socket("Telegraph").is_none());
        let p = app_socket("tannoy");
        if let Some(p) = p {
            assert!(p.ends_with("tannoy.sock"));
        }
    }

    #[test]
    fn hiding_asks_each_app_and_skips_the_silent_ones() {
        use std::os::unix::net::UnixListener;
        let d = std::env::temp_dir().join(format!("lineside-hide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // One app answers yes, one says it does not know the request, one
        // never answers.
        let serve = |path: PathBuf, reply: Option<&'static str>| {
            let l = UnixListener::bind(&path).unwrap();
            std::thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&s).read_line(&mut line).unwrap();
                assert_eq!(line, "{\"cmd\":\"hide_for_capture\",\"ms\":400}\n");
                match reply {
                    Some(r) => (&s).write_all(r.as_bytes()).unwrap(),
                    None => std::thread::sleep(Duration::from_secs(2)),
                }
            });
        };
        serve(d.join("yes.sock"), Some("{\"ok\":true}\n"));
        serve(
            d.join("old.sock"),
            Some("{\"ok\":false,\"error\":\"bad request\"}\n"),
        );
        serve(d.join("slow.sock"), None);
        serve(
            d.join("bare.sock"),
            Some("{\"ok\":true,\"hidden\":false}\n"),
        );
        let deadline = Instant::now() + Duration::from_millis(150);
        let t = Instant::now();
        assert!(ask_hide(&d.join("yes.sock"), 400, deadline));
        assert!(!ask_hide(&d.join("old.sock"), 400, deadline));
        assert!(!ask_hide(&d.join("bare.sock"), 400, deadline));
        assert!(!ask_hide(&d.join("slow.sock"), 400, deadline));
        assert!(!ask_hide(&d.join("gone.sock"), 400, deadline));
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "the wait is capped"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn shim_links_follow_the_shots() {
        let d = std::env::temp_dir().join(format!("lineside-shim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        link_one(&d, "current.png", Path::new("/s/1.png")).unwrap();
        assert_eq!(
            std::fs::read_link(d.join("current.png")).unwrap(),
            Path::new("/s/1.png")
        );
        assert!(std::fs::symlink_metadata(d.join("last.png")).is_err());
        link_one(&d, "last.png", Path::new("/s/1.png")).unwrap();
        link_one(&d, "current.png", Path::new("/s/2.png")).unwrap();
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

    #[test]
    fn roadbed_region_keys_fall_back_to_niri_config() {
        use bar_anchor::Compositor;
        let d = std::env::temp_dir().join(format!("lineside-rbkeys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("roadbed")).unwrap();
        std::fs::create_dir_all(d.join("niri")).unwrap();
        let rb_cfg = d.join("roadbed/config.kdl");
        let niri_cfg = d.join("niri/config.kdl");
        let override_rb = d.join("custom-roadbed.kdl");
        let override_niri = d.join("custom-niri.kdl");

        std::fs::write(
            &niri_cfg,
            "Mod+Shift+S { spawn \"lineside\" \"region\"; }\n",
        )
        .unwrap();
        // roadbed/config.kdl includes niri/config.kdl without an inline region bind.
        std::fs::write(&rb_cfg, "include \"../niri/config.kdl\"\n").unwrap();
        assert_eq!(
            kdl_region_keys(Compositor::Roadbed, None, None, Some(&d)).as_deref(),
            Some("Super+Shift+S")
        );

        // An inline bind in roadbed/config.kdl takes priority over niri/config.kdl.
        std::fs::write(&rb_cfg, "Mod+R { spawn \"lineside\" \"region\"; }\n").unwrap();
        assert_eq!(
            kdl_region_keys(Compositor::Roadbed, None, None, Some(&d)).as_deref(),
            Some("Super+R")
        );

        // ROADBED_CONFIG takes priority over roadbed/config.kdl.
        std::fs::write(&override_rb, "Mod+P { spawn \"lineside\" \"region\"; }\n").unwrap();
        assert_eq!(
            kdl_region_keys(
                Compositor::Roadbed,
                Some(override_rb.clone()),
                None,
                Some(&d)
            )
            .as_deref(),
            Some("Super+P")
        );

        // Stock Niri ignores ROADBED_CONFIG and roadbed/config.kdl.
        assert_eq!(
            kdl_region_keys(Compositor::Niri, Some(override_rb), None, Some(&d)).as_deref(),
            Some("Super+Shift+S")
        );
        std::fs::write(&override_niri, "Print { spawn \"lineside\" \"region\"; }\n").unwrap();
        assert_eq!(
            kdl_region_keys(Compositor::Niri, None, Some(override_niri), Some(&d)).as_deref(),
            Some("Print")
        );

        let _ = std::fs::remove_dir_all(&d);
    }
}
