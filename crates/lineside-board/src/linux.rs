//! Startup: the application, the daemon subscription, and a watch that
//! rereads Lineside's config when it changes. bar-anchor's `boot` and
//! `link` do the parts every drawer shares.

use crate::drawer::{Board, Msg, View};
use bar_anchor::{boot, link};
use gtk::glib;
use gtk::prelude::*;
use lineside_core::model::Snapshot;
use lineside_core::protocol::{Event, SubKind};

pub fn main() -> glib::ExitCode {
    if boot::version_flag("lineside-board", &lineside_core::version()) {
        return glib::ExitCode::SUCCESS;
    }
    let app = boot::application("io.github.nathanielinman.Lineside");
    // `--shot <png> <snapshot.json> [today|week|shelf] [search words]`
    // (the search reads the shelf index under LINESIDE_STATE_DIR): draws the drawer
    // for a saved snapshot into a PNG and exits, in a plain window, without
    // the daemon.
    let args: Vec<String> = std::env::args().collect();
    let shot = args
        .iter()
        .position(|a| a == "--shot")
        .map(|i| args[i + 1..].to_vec());
    boot::on_activate_once(&app, move |app| {
        if shot.is_none() && !bar_anchor::drawer::layer_shell_available() {
            eprintln!("lineside-board: this compositor does not support wlr-layer-shell");
        }
        // The picker's windows have no panel of their own to style.
        let css = gtk::CssProvider::new();
        css.load_from_string(PICKER_CSS);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let board = Board::new(app, tx.clone(), shot.is_none());
        if let Some(a) = &shot {
            let out = a
                .first()
                .cloned()
                .unwrap_or_else(|| "lineside-board.png".into());
            let snap: Option<Snapshot> = a
                .get(1)
                .and_then(|f| std::fs::read_to_string(f).ok())
                .and_then(|t| serde_json::from_str(&t).ok());
            let Some(snap) = snap else {
                eprintln!("lineside-board: --shot <png> <snapshot.json> [today|week|shelf]");
                app.quit();
                return;
            };
            let what = a.get(2).map(String::as_str).unwrap_or("today");
            board.load(snap);
            board.set_view(View::parse(what).unwrap_or(View::Today));
            board.show(None);
            if let Some(words) = a.get(3) {
                board.search_for(words);
            }
            board.shoot(out.into(), app.clone());
            let keep = board.clone();
            boot::run_loop(rx, (), move |msg| keep.handle(msg));
            return;
        }
        // One drawer open at a time across the apps: another app's drawer
        // opening closes this one.
        let drawers = boot::join_drawers_when("lineside", board.drawer.open_flag(), &tx, || {
            Msg::OtherDrawerOpened
        });
        {
            let picker = board.picker.clone();
            let pins = board.pins.clone();
            let annotator = board.annotator.clone();
            let editing = board.editing.clone();
            board
                .drawer
                .enable_idle_exit(app, std::time::Duration::from_secs(600), move || {
                    !picker.is_open()
                        && !pins.has_any()
                        && !annotator.has_any()
                        && editing.load(std::sync::atomic::Ordering::Acquire) == 0
                });
        }
        boot::on_terminate({
            let (drawer, picker, annotator, app) = (
                board.drawer.clone(),
                board.picker.clone(),
                board.annotator.clone(),
                app.clone(),
            );
            move || {
                picker.end_any();
                annotator.close_all();
                drawer.quit(&app)
            }
        });
        let watches = {
            let tx = tx.clone();
            boot::watch_files([lineside_core::paths::config_file()], move || {
                let _ = tx.send_blocking(Msg::ConfigChanged);
            })
        };
        let sock = lineside_core::paths::socket_path();
        let hello = lineside_core::protocol::subscribe_line(SubKind::Board);
        link::follow(
            "lineside-board",
            move || link::connect_unix(&sock, &hello),
            |line| serde_json::from_str::<Event>(line).ok(),
            // Told to quit, it does not come back: only an edit keeps it.
            move |l| {
                let quit = matches!(l, link::Link::Event(Event::Quit));
                tx.send_blocking(Msg::Link(l)).is_ok() && !quit
            },
        );
        boot::run_loop(rx, (drawers, watches), move |msg| board.handle(msg));
    });
    app.run_with_args::<&str>(&[])
}

/// The picker's windows: see-through, with a banner at the top.
const PICKER_CSS: &str = "
window.lineside-picker { background: transparent; }
window.lineside-picker .banner {
  background: alpha(@ba_panel, 0.94);
  color: @ba_fg;
  border: 1px solid @ba_border;
  border-radius: 12px;
  padding: 8px 16px;
}
";
