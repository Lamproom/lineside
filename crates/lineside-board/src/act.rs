//! What the drawer does with a shot outside itself: the daemon, the
//! clipboard, the editor and the image viewer. Each runs off the GTK
//! thread, and a failure comes back on `errors` so a button that cannot
//! work says why.

use gtk::prelude::*;
use lineside_core::config::Config;
use lineside_core::pick::Mode;
use lineside_core::protocol::Request;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub type Errors = async_channel::Sender<String>;
pub type Toasts = async_channel::Sender<String>;

/// Resolves the outgoing path (redacted copy when secrets were detected) for
/// `id` through the daemon.
pub fn outgoing(id: u64) -> Result<(PathBuf, u32), String> {
    outgoing_req(id, false, None, None, None)
}

/// Resolves the outgoing path after an in-place edit, forwarding the applied
/// crop rect and pre-edit image metadata so persisted broker redactions can
/// shift accurately.
pub fn outgoing_edited(
    id: u64,
    crop: Option<lineside_core::geom::Rect>,
    base_size: Option<(u32, u32)>,
    base_mtime: Option<u64>,
) -> Result<(PathBuf, u32), String> {
    outgoing_req(id, true, crop, base_size, base_mtime)
}

fn outgoing_req(
    id: u64,
    edited: bool,
    crop: Option<lineside_core::geom::Rect>,
    base_size: Option<(u32, u32)>,
    base_mtime: Option<u64>,
) -> Result<(PathBuf, u32), String> {
    let r = lineside_core::protocol::request_within(
        &Request::Outgoing {
            id,
            edited,
            crop,
            base_size,
            base_mtime,
        },
        lineside_core::protocol::OUTGOING_WAIT,
    )
    .map_err(|e| format!("{e:#}"))?;
    if let Some(e) = r.error {
        return Err(e);
    }
    let path = r
        .path
        .ok_or_else(|| "the daemon sent no outgoing path".to_string())?;
    Ok((PathBuf::from(path), r.redacted))
}

/// Copies the outgoing (redacted when needed) image for shot `id`.
pub fn copy_outgoing(errors: &Errors, toasts: &Toasts, id: u64) {
    let errors = errors.clone();
    let toasts = toasts.clone();
    std::thread::spawn(move || match outgoing(id) {
        Ok((path, redacted)) => {
            if copy_image_sync(&errors, &path) {
                let msg = if redacted > 0 {
                    format!("Copied #{id} (redacted {redacted})")
                } else {
                    format!("Copied #{id}")
                };
                let _ = toasts.send_blocking(msg);
            }
        }
        Err(e) => {
            let _ = errors.send_blocking(e);
        }
    });
}

/// Copies the outgoing (redacted when needed) path for shot `id`.
pub fn copy_outgoing_path(errors: &Errors, toasts: &Toasts, id: u64) {
    let errors = errors.clone();
    let toasts = toasts.clone();
    std::thread::spawn(move || match outgoing(id) {
        Ok((path, redacted)) => {
            copy_text(&errors, &path.display().to_string());
            let shown = lineside_core::paths::tilde(&path);
            let msg = if redacted > 0 {
                format!("Copied {shown} (redacted {redacted})")
            } else {
                format!("Copied {shown}")
            };
            let _ = toasts.send_blocking(msg);
        }
        Err(e) => {
            let _ = errors.send_blocking(e);
        }
    });
}

/// Sends a request off the GTK thread.
pub fn send(errors: &Errors, req: Request) {
    let errors = errors.clone();
    std::thread::spawn(move || {
        let error = match lineside_core::protocol::request(&req) {
            Ok(r) => {
                let kept = r
                    .withheld
                    .map(|why| format!("The shot is kept, but not copied or shared: {why}"));
                r.error.filter(|_| !r.cancelled).or(kept)
            }
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(e) = error {
            let _ = errors.send_blocking(e);
        }
    });
}

/// Sends a request that waits on you (a shot), off the GTK thread.
pub fn send_waiting(errors: &Errors, req: Request) {
    let errors = errors.clone();
    std::thread::spawn(move || {
        let error = match lineside_core::protocol::request_waiting(&req) {
            Ok(r) => r.error.filter(|_| !r.cancelled),
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(e) = error {
            let _ = errors.send_blocking(e);
        }
    });
}

/// Opens the ruler and copies what it measured.
pub fn measure(errors: &Errors) {
    let errors = errors.clone();
    std::thread::spawn(move || {
        let req = Request::Capture {
            mode: Mode::Ruler,
            now: false,
            delay_ms: 0,
            answer: None,
            session: lineside_core::protocol::Session::current(),
            token: None,
            portal: None,
        };
        match lineside_core::protocol::request_waiting(&req) {
            Ok(r) if r.cancelled => {}
            Ok(r) => match (r.measure, r.error) {
                (Some(m), _) => copy_text(&errors, &m.size()),
                (None, e) => {
                    let _ =
                        errors.send_blocking(e.unwrap_or("the daemon sent no measurement".into()));
                }
            },
            Err(e) => {
                let _ = errors.send_blocking(format!("{e:#}"));
            }
        }
    });
}

fn run(errors: &Errors, what: &str, mut cmd: std::process::Command, input: Option<Vec<u8>>) {
    let errors = errors.clone();
    let what = what.to_string();
    std::thread::spawn(move || {
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if input.is_some() {
            cmd.stdin(std::process::Stdio::piped());
        } else {
            cmd.stdin(std::process::Stdio::null());
        }
        let res = cmd.spawn().and_then(|mut child| {
            if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
                stdin.write_all(&data)?;
            }
            child.wait()
        });
        let error = match res {
            Ok(s) if s.success() => None,
            Ok(s) => Some(format!("{what} failed ({s})")),
            Err(e) => Some(format!("cannot run {what}: {e}")),
        };
        if let Some(e) = error {
            let _ = errors.send_blocking(e);
        }
    });
}

fn run_cmd_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
    input: Option<Vec<u8>>,
) -> Result<std::process::ExitStatus, String> {
    if input.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    }
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("cannot run: {e}"))?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Ok(s),
            Ok(None) => {}
            Err(e) => return Err(format!("wait failed: {e}")),
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out after {} s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn copy_image_res(path: &Path) -> Result<(), String> {
    let req = Request::CopyImage {
        path: path.display().to_string(),
    };
    let mut daemon_err: Option<String> = None;
    match lineside_core::protocol::request_within(&req, Duration::from_secs(5)) {
        Ok(r) if r.ok => return Ok(()),
        Ok(r) => {
            if let Some(e) = r.error {
                if e.starts_with("invalid:") {
                    return Err(e);
                }
                daemon_err = Some(e);
            }
        }
        Err(e) => {
            daemon_err = Some(format!("{e:#}"));
        }
    }
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            return Err(format!("{}: {e}", path.display()));
        }
    };
    let mut cmd = std::process::Command::new("wl-copy");
    cmd.args(["--type", "image/png"]).stdin(file);
    match run_cmd_timeout(cmd, Duration::from_secs(3), None) {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(match daemon_err {
            Some(de) => format!("{de}; wl-copy failed ({s})"),
            None => format!("wl-copy failed ({s})"),
        }),
        Err(e) => Err(match daemon_err {
            Some(de) => format!("{de}; wl-copy {e}"),
            None => format!("wl-copy {e}"),
        }),
    }
}

pub(crate) fn copy_image_sync(errors: &Errors, path: &Path) -> bool {
    match copy_image_res(path) {
        Ok(()) => true,
        Err(e) => {
            let _ = errors.send_blocking(e);
            false
        }
    }
}

pub fn copy_image(errors: &Errors, path: &Path) {
    let errors = errors.clone();
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        copy_image_sync(&errors, &path);
    });
}

pub fn copy_text(errors: &Errors, text: &str) {
    let errors = errors.clone();
    let text = text.to_string();
    std::thread::spawn(move || {
        let req = Request::CopyText { text: text.clone() };
        match lineside_core::protocol::request_within(&req, Duration::from_secs(5)) {
            Ok(r) if r.ok => return,
            Ok(r) => {
                if let Some(e) = r.error
                    && e.starts_with("invalid:")
                {
                    let _ = errors.send_blocking(e);
                    return;
                }
            }
            Err(_) => {}
        }
        match run_cmd_timeout(
            std::process::Command::new("wl-copy"),
            Duration::from_secs(3),
            Some(text.into_bytes()),
        ) {
            Ok(s) if s.success() => {}
            Ok(s) => {
                let _ = errors.send_blocking(format!("wl-copy failed ({s})"));
            }
            Err(e) => {
                let _ = errors.send_blocking(format!("wl-copy {e}"));
            }
        }
    });
}

fn installed(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// The editor's command for a shot: the config's, else satty, else swappy,
/// each writing the edit back over the shot.
pub fn editor(cfg: &Config, file: &Path) -> Option<Vec<String>> {
    let f = file.display().to_string();
    if let Some(words) = &cfg.edit.command {
        return Some(words.iter().map(|w| w.replace("{file}", &f)).collect());
    }
    if installed("satty") {
        return Some(vec![
            "satty".into(),
            "--filename".into(),
            f.clone(),
            "--output-filename".into(),
            f,
        ]);
    }
    if installed("swappy") {
        return Some(vec![
            "swappy".into(),
            "-f".into(),
            f.clone(),
            "-o".into(),
            f,
        ]);
    }
    None
}

/// Returns `true` when `e` should open the built-in Quick Annotate window.
pub fn use_builtin(cfg: &Config) -> bool {
    match cfg.edit.backend {
        lineside_core::config::EditBackend::Builtin => true,
        lineside_core::config::EditBackend::External => false,
        lineside_core::config::EditBackend::Auto => cfg.edit.command.is_none(),
    }
}

/// Set once the daemon has quit: the end of the last edit ends the board.
pub(crate) static LEAVING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Counts a shot being edited, or its edit being saved, until it drops.
pub(crate) struct EditGuard(pub(crate) std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for EditGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.0.fetch_sub(1, SeqCst) == 1 && LEAVING.load(SeqCst) {
            gtk::glib::idle_add_once(|| std::process::exit(0));
        }
    }
}

pub fn edit(
    errors: &Errors,
    cfg: &Config,
    editing: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    id: u64,
    file: &Path,
) {
    let Some(words) = editor(cfg, file) else {
        let _ = errors
            .send_blocking("no editor: install satty or swappy, or set [edit] command".into());
        return;
    };
    let errors = errors.clone();
    let mut cmd = std::process::Command::new(&words[0]);
    cmd.args(&words[1..]);
    let what = words[0].clone();
    let before_mtime = file_mtime(file);
    let file_owned = file.to_path_buf();
    editing.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let guard = EditGuard(editing.clone());
    std::thread::spawn(move || {
        let _guard = guard;
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        match cmd.status() {
            Ok(s) if s.success() => {
                // Re-scan only when the file actually changed; an editor that
                // exits cleanly without saving must keep persisted redactions.
                let res = if file_mtime(&file_owned) != before_mtime {
                    outgoing_edited(id, None, None, None)
                } else {
                    outgoing(id)
                };
                if let Err(e) = res {
                    let _ = errors.send_blocking(e);
                }
            }
            Ok(s) => {
                let _ = errors.send_blocking(format!("{what} failed ({s})"));
            }
            Err(e) => {
                let _ = errors.send_blocking(format!("cannot run {what}: {e}"));
            }
        }
    });
}

pub fn open_file(errors: &Errors, file: &Path) {
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(file);
    run(errors, "xdg-open", cmd, None);
}

/// The tooltip, and the name a screen reader reads.
pub fn describe(w: &impl IsA<gtk::Widget>, tip: &str) {
    w.set_tooltip_text(Some(tip));
    w.upcast_ref::<gtk::Widget>()
        .update_property(&[gtk::accessible::Property::Label(tip)]);
}

pub fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        w.add_css_class(class);
    } else {
        w.remove_css_class(class);
    }
}

fn file_mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

#[derive(Clone)]
enum DragState {
    Idle,
    Loading,
    Ready {
        path: PathBuf,
        source_mtime: Option<std::time::SystemTime>,
    },
    Failed(String),
}

/// Attaches a non-blocking drag source to `target`: hovers and presses warm
/// `Outgoing` off the GTK thread so `prepare` never freezes the drawer.
pub fn attach_drag(
    errors: &Errors,
    target: &impl IsA<gtk::Widget>,
    id: u64,
    fallback: PathBuf,
    known_redacted: u32,
) {
    use std::cell::RefCell;
    use std::rc::Rc;

    let state = Rc::new(RefCell::new(DragState::Idle));
    let (tx, rx) =
        async_channel::unbounded::<(Option<std::time::SystemTime>, Result<PathBuf, String>)>();
    let st_rx = state.clone();
    gtk::glib::spawn_future_local(async move {
        while let Ok((source_mtime, res)) = rx.recv().await {
            *st_rx.borrow_mut() = match res {
                Ok(path) => DragState::Ready { path, source_mtime },
                Err(e) => DragState::Failed(e),
            };
        }
    });

    let warm = {
        let state = state.clone();
        let tx = tx.clone();
        let fallback = fallback.clone();
        Rc::new(move || {
            let cur_mtime = file_mtime(&fallback);
            let mut st = state.borrow_mut();
            match &*st {
                DragState::Loading => return,
                DragState::Ready { path, source_mtime }
                    if *source_mtime == cur_mtime && path.exists() =>
                {
                    return;
                }
                _ => {}
            }
            *st = DragState::Loading;
            drop(st);
            let tx = tx.clone();
            let fallback = fallback.clone();
            std::thread::spawn(move || {
                let mtime = file_mtime(&fallback);
                let res = outgoing(id).map(|(p, _)| p);
                let _ = tx.send_blocking((mtime, res));
            });
        })
    };

    let motion = gtk::EventControllerMotion::new();
    let warm_enter = warm.clone();
    motion.connect_enter(move |_, _, _| warm_enter());
    target.add_controller(motion);

    let press = gtk::GestureClick::new();
    let warm_press = warm.clone();
    press.connect_pressed(move |_, _, _, _| warm_press());
    target.add_controller(press);

    let src = gtk::DragSource::new();
    src.set_actions(gtk::gdk::DragAction::COPY);
    let errors = errors.clone();
    src.connect_prepare(move |_, _, _| {
        let cur = state.borrow().clone();
        let target = match cur {
            DragState::Ready { path, source_mtime }
                if source_mtime == file_mtime(&fallback) && path.exists() =>
            {
                Some(path)
            }
            DragState::Failed(e) => {
                let _ = errors.send_blocking(e);
                *state.borrow_mut() = DragState::Idle;
                None
            }
            DragState::Idle | DragState::Loading | DragState::Ready { .. } => {
                if matches!(cur, DragState::Ready { .. }) {
                    *state.borrow_mut() = DragState::Idle;
                }
                warm();
                if known_redacted > 0 {
                    if let Some(red) = lineside_core::paths::redacted_latest(id) {
                        Some(red)
                    } else {
                        let _ = errors.send_blocking(format!(
                            "Checking #{id} for secrets; drag again in a moment"
                        ));
                        None
                    }
                } else if !lineside_core::paths::socket_path().exists() {
                    Some(fallback.clone())
                } else {
                    let _ = errors.send_blocking(format!(
                        "Checking #{id} for secrets; drag again in a moment"
                    ));
                    None
                }
            }
        }?;
        let f = gtk::gio::File::for_path(&target);
        let list = gtk::gdk::FileList::from_array(&[f]);
        Some(gtk::gdk::ContentProvider::for_value(&list.to_value()))
    });
    target.add_controller(src);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configured_editor_gets_the_file() {
        let cfg = Config::parse("[edit]\ncommand = [\"pinta\", \"{file}\"]").unwrap();
        assert_eq!(
            editor(&cfg, Path::new("/s/a.png")).unwrap(),
            ["pinta", "/s/a.png"]
        );
        assert!(!use_builtin(&cfg));
        assert!(use_builtin(&Config::default()));
        assert!(use_builtin(
            &Config::parse("[edit]\nbackend = \"builtin\"\ncommand = [\"pinta\", \"{file}\"]")
                .unwrap()
        ));
        assert!(!use_builtin(
            &Config::parse("[edit]\nbackend = \"external\"").unwrap()
        ));
    }
}
