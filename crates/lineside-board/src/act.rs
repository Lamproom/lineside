//! What the drawer does with a shot outside itself: the daemon, the
//! clipboard, the editor and the image viewer. Each runs off the GTK
//! thread, and a failure comes back on `errors` so a button that cannot
//! work says why.

use gtk::prelude::*;
use lineside_core::config::Config;
use lineside_core::protocol::Request;
use std::io::Write;
use std::path::{Path, PathBuf};

pub type Errors = async_channel::Sender<String>;

/// Sends a request off the GTK thread.
pub fn send(errors: &Errors, req: Request) {
    let errors = errors.clone();
    std::thread::spawn(move || {
        let error = match lineside_core::protocol::request(&req) {
            Ok(r) => r.error.filter(|_| !r.cancelled),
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

pub fn copy_image(errors: &Errors, path: &Path) {
    let errors = errors.clone();
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                let _ = errors.send_blocking(format!("{}: {e}", path.display()));
                return;
            }
        };
        let res = std::process::Command::new("wl-copy")
            .args(["--type", "image/png"])
            .stdin(file)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let error = match res {
            Ok(s) if s.success() => None,
            Ok(s) => Some(format!("wl-copy failed ({s})")),
            Err(e) => Some(format!("cannot run wl-copy: {e}")),
        };
        if let Some(e) = error {
            let _ = errors.send_blocking(e);
        }
    });
}

pub fn copy_text(errors: &Errors, text: &str) {
    run(
        errors,
        "wl-copy",
        std::process::Command::new("wl-copy"),
        Some(text.as_bytes().to_vec()),
    );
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

pub fn edit(errors: &Errors, cfg: &Config, file: &Path) {
    let Some(words) = editor(cfg, file) else {
        let _ = errors
            .send_blocking("no editor: install satty or swappy, or set [edit] command".into());
        return;
    };
    let mut cmd = std::process::Command::new(&words[0]);
    cmd.args(&words[1..]);
    run(errors, &words[0], cmd, None);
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

/// A file to drag out of the drawer.
pub fn drag_source(file: PathBuf) -> gtk::DragSource {
    let src = gtk::DragSource::new();
    src.set_actions(gtk::gdk::DragAction::COPY);
    src.connect_prepare(move |_, _, _| {
        let f = gtk::gio::File::for_path(&file);
        let list = gtk::gdk::FileList::from_array(&[f]);
        Some(gtk::gdk::ContentProvider::for_value(&list.to_value()))
    });
    src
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
    }
}
