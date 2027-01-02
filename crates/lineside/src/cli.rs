//! Command-line entry points.

use anyhow::{Result, anyhow};
use lineside_core::config::{Config, TidyAction};
use lineside_core::model::Shot;
use lineside_core::pick::Mode;
use lineside_core::protocol::{Reply, Request, Session, ShareAsk, SubKind};
use lineside_core::store::{Query, Store};
use lineside_core::{now_ms, paths, time};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const HELP: &str = "\
lineside: screenshots for waybar, with a lamp, a picker and a shelf

Usage:
  lineside region [--delay SECS] [--json]  pick a region with two clicks (Space: the
                                    window under the pointer, Tab: window or monitor
                                    mode, Esc: cancel) and keep it; prints its path.
                                    A, B, C, D or R before the second click: draw an
                                    arrow, a box, a circle, a line or redact, then Space
  lineside retake [--json]          the last region again, no picker; the shot pairs
                                    with the one it repeats (before and after)
  lineside window [--active] [--delay SECS] [--json]
                                    one click on a window; --active takes the window
                                    with focus without asking
  lineside monitor [--focused] [--delay SECS] [--json]
                                    one click on a monitor; --focused takes the one
                                    with focus without asking
  lineside colour [--notify]        pick a pixel: its hex (copied) and the nearest
                                    suite token
  lineside ruler [--notify]         measure the screen: drag, or click two points,
                                    then Enter copies the size as WxH and prints it
                                    with the diagonal, ratio and place (Shift:
                                    straight or square; also `lineside measure`)
  lineside text [--active | --focused] [--notify]
                                    drag over words: their text is copied and
                                    printed (read by tesseract); --notify says
                                    what was copied
  lineside pin [ID]                 pin a shot on screen above everything (the newest
                                    when ID is left out): drag to move, scroll to
                                    resize, Esc or its x to close
  lineside keep ID [--off]          mark a shot to keep: tidy rules pass it by
                                    (--off: unmark it)
  lineside tidy [--dry-run] [--json]
                                    run the [[tidy]] rules now: old shots move to
                                    their archive or the trash (--dry-run: only
                                    list them)
  lineside last [N] [--path | --json] [--original]
                                    the Nth newest shot (1, the default, is the last);
                                    returns the outgoing redacted path unless --original
  lineside add FILE [--app NAME] [--what TITLE] [--from KIND:REF] [--json]
                                    copy an outside PNG onto the shelf with its source
  lineside ls [--since SPAN] [--app NAME] [--text WORDS] [--limit N] [--json]
                                    the shelf, newest first; SPAN is 45s, 30m, 2h,
                                    1d or 2w; WORDS must each be in a shot's text
                                    (read by tesseract), title or app
  lineside request WHAT [--timeout SPAN] [--json]
                                    ask for a shot and wait: the lamp turns amber,
                                    the next shot (or one sent from the drawer)
                                    answers, and its path is printed
  lineside pick [--mode MODE] [--prompt TEXT] [--json]
                                    a selection on the live screen, no shot: prints
                                    X,Y WxH like slurp (MODE: region, window, monitor);
                                    TEXT tops the picker's banner
  lineside share-pick [--allow-token | --wlr]
                                    the screen-share picker for
                                    xdg-desktop-portal-hyprland (custom_picker_binary);
                                    --wlr: for xdg-desktop-portal-wlr (chooser_cmd),
                                    monitors only, prints the bare output name
  lineside portal                   the screen cast and screenshot portal for niri,
                                    which D-Bus starts when an app asks
  lineside toggle [--center]        open or close the drawer from the clicked lamp
  lineside show [--center] | hide   open or close the drawer
  lineside status [--json]          today's count, the shelf and waiting asks
  lineside doctor [--json]          check config, daemon, shots, tools and portals
  lineside bar                      the waybar module (prints JSON lines)
  lineside daemon                   run the daemon in the foreground
  lineside restart                  restart the daemon and the board
  lineside --version

A cancelled pick or a declined request exits 1 with nothing on stdout.
Config: ~/.config/lineside/config.toml
Shelf: ~/Pictures/Screenshots, indexed in ~/.local/state/lineside/shelf.db
";

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// The value after `--name` (or in `--name=value`).
fn option<'a>(args: &'a [String], name: &str) -> Result<Option<&'a str>> {
    for (i, a) in args.iter().enumerate() {
        if a == name {
            return args
                .get(i + 1)
                .map(|v| Some(v.as_str()))
                .ok_or_else(|| anyhow!("{name} needs a value"));
        }
        if let Some(v) = a.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// Words that are not flags or flag values.
fn positional<'a>(args: &'a [String], valued: &[&str]) -> Vec<&'a str> {
    let mut out = vec![];
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if valued.contains(&a.as_str()) {
            skip = true;
            continue;
        }
        if a.starts_with("--") {
            continue;
        }
        out.push(a.as_str());
    }
    out
}

pub fn run(args: &[String]) -> Result<i32> {
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        None | Some("help" | "-h" | "--help") => {
            print!("{HELP}");
            Ok(0)
        }
        Some("-V" | "--version" | "version") => {
            println!("lineside {}", lineside_core::version());
            Ok(0)
        }
        Some("daemon") => crate::daemon::run(),
        Some("restart") => restart(),
        Some("bar") => bar(),
        Some(cmd @ ("region" | "window" | "monitor")) => {
            shoot(Mode::parse(cmd).unwrap_or_default(), rest)
        }
        Some("retake") => retake(flag(rest, "--json")),
        Some("colour" | "color") => colour(flag(rest, "--notify")),
        Some("ruler" | "measure") => ruler(flag(rest, "--notify")),
        Some("text") => text(rest),
        Some("pin") => pin(rest),
        Some("keep") => keep(rest),
        Some("tidy") => tidy(flag(rest, "--dry-run"), flag(rest, "--json")),
        Some("last") => last(rest),
        Some("add") => add(rest),
        Some("ls" | "list") => ls(rest),
        Some("request") => request(rest),
        Some("pick") => pick(rest),
        Some("share-pick") => share_pick(flag(rest, "--allow-token"), flag(rest, "--wlr")),
        #[cfg(target_os = "linux")]
        Some("portal") => crate::portal::run(),
        Some(cmd @ ("toggle" | "show")) => open(cmd == "toggle", rest),
        Some("hide") => {
            if lineside_core::transport::daemon_alive() {
                send(&Request::Hide)?;
            }
            Ok(0)
        }
        Some("status") => status(flag(rest, "--json")),
        Some("doctor") => doctor(flag(rest, "--json")),
        Some(other) => Err(anyhow!("unknown command `{other}` (try `lineside --help`)")),
    }
}

fn send(req: &Request) -> Result<Reply> {
    let r = lineside_core::protocol::request(req)?;
    match r.error {
        Some(e) => Err(anyhow!(e)),
        None => Ok(r),
    }
}

/// Sends a request that waits on you. `Ok(None)` when you cancelled it or
/// declined.
fn send_waiting(req: &Request) -> Result<Option<Reply>> {
    ensure_daemon()?;
    let r = lineside_core::protocol::request_waiting(req)?;
    if r.cancelled {
        eprintln!("lineside: {}", r.error.as_deref().unwrap_or("cancelled"));
        return Ok(None);
    }
    match r.error {
        Some(e) => Err(anyhow!(e)),
        None => Ok(Some(r)),
    }
}

/// Says so when a shot was kept but went nowhere: from a key binding, the
/// clipboard still holding the last copy looks like this shot.
fn tell_withheld(r: &Reply) {
    if let Some(why) = &r.withheld {
        eprintln!("lineside: kept, but not copied or shared: {why}");
        send_notification("Shot kept, not copied", &format!("{why}."));
    }
}

/// A shot for scripts and agents: every field, with the time as RFC 3339.
pub fn shot_json(s: &Shot) -> serde_json::Value {
    let mut v = serde_json::to_value(s).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        o.insert("time".into(), time::rfc3339(s.at).into());
    }
    v
}

fn delay(args: &[String]) -> Result<u64> {
    match option(args, "--delay")? {
        Some(s) => {
            let secs: f64 = s
                .trim_end_matches('s')
                .parse()
                .map_err(|_| anyhow!("--delay takes seconds, not `{s}`"))?;
            Ok((secs.clamp(0.0, 60.0) * 1000.0) as u64)
        }
        None => Ok(0),
    }
}

fn shoot(mode: Mode, args: &[String]) -> Result<i32> {
    let now = flag(args, "--active") || flag(args, "--focused");
    let req = Request::Capture {
        mode,
        now,
        delay_ms: delay(args)?,
        answer: None,
        session: Session::current(),
        token: None,
        portal: None,
    };
    let Some(r) = send_waiting(&req)? else {
        return Ok(1);
    };
    tell_withheld(&r);
    let shot = r.shot.ok_or_else(|| anyhow!("the daemon kept no shot"))?;
    print_shot(&shot, flag(args, "--json"))?;
    Ok(0)
}

fn retake(json: bool) -> Result<i32> {
    let req = Request::Retake {
        session: Session::current(),
    };
    let Some(r) = send_waiting(&req)? else {
        return Ok(1);
    };
    tell_withheld(&r);
    let shot = r.shot.ok_or_else(|| anyhow!("the daemon kept no shot"))?;
    print_shot(&shot, json)?;
    Ok(0)
}

fn pin(args: &[String]) -> Result<i32> {
    let id = match positional(args, &[]).first() {
        Some(s) => Some(
            s.trim_start_matches('#')
                .parse::<u64>()
                .map_err(|_| anyhow!("`lineside pin ID` takes a shot number, not `{s}`"))?,
        ),
        None => None,
    };
    ensure_daemon()?;
    let r = send(&Request::Pin {
        id,
        session: Session::current(),
    })?;
    if let Some(shot) = r.shot {
        println!("{}", shot.path);
    }
    Ok(0)
}

fn keep(args: &[String]) -> Result<i32> {
    let Some(s) = positional(args, &[]).first().copied() else {
        return Err(anyhow!("`lineside keep` takes a shot number"));
    };
    let id = s
        .trim_start_matches('#')
        .parse::<u64>()
        .map_err(|_| anyhow!("`lineside keep ID` takes a shot number, not `{s}`"))?;
    let on = !flag(args, "--off");
    ensure_daemon()?;
    send(&Request::Keep { id, on })?;
    if on {
        println!("#{id} is kept: tidy rules pass it by");
    } else {
        println!("#{id} is no longer kept");
    }
    Ok(0)
}

fn tidy(dry_run: bool, json: bool) -> Result<i32> {
    ensure_daemon()?;
    let r = send(&Request::Tidy { dry_run })?;
    let done = r.tidied.unwrap_or_default();
    if json {
        println!("{}", serde_json::to_string_pretty(&done)?);
        return Ok(0);
    }
    if done.is_empty() {
        println!("nothing to tidy");
        return Ok(0);
    }
    for t in &done {
        let what = match (&t.action, &t.to) {
            (TidyAction::Archive, Some(to)) => {
                format!("archive to {}", paths::tilde(Path::new(to)))
            }
            (TidyAction::Archive, None) => "archive".to_string(),
            (TidyAction::Delete, _) => "trash".to_string(),
        };
        println!(
            "#{:<5} {}  {}  {}",
            t.id,
            time::rfc3339(t.at).get(..10).unwrap_or(""),
            paths::tilde(Path::new(&t.path)),
            what
        );
    }
    let verb = if dry_run { "would leave" } else { "left" };
    println!("{} shots {verb} the shelf", done.len());
    Ok(0)
}

fn print_shot(shot: &Shot, json: bool) -> Result<()> {
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&shot_json(shot))?)?;
    } else {
        writeln!(out, "{}", shot.path)?;
    }
    Ok(())
}

fn colour(notify: bool) -> Result<i32> {
    let req = Request::Capture {
        mode: Mode::Colour,
        now: false,
        delay_ms: 0,
        answer: None,
        session: Session::current(),
        token: None,
        portal: None,
    };
    let Some(r) = send_waiting(&req)? else {
        return Ok(1);
    };
    let hex = r
        .colour
        .ok_or_else(|| anyhow!("the daemon sent no colour"))?;
    let rgb = u32::from_str_radix(hex.trim_start_matches('#'), 16)?;
    let c = ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
    let said = lineside_core::colour::describe(c);
    println!("{said}");
    copy_text(&hex);
    if notify {
        send_notification(&hex, &said);
    }
    Ok(0)
}

/// `lineside ruler`: the size between two points, on the clipboard.
fn ruler(notify: bool) -> Result<i32> {
    let req = Request::Capture {
        mode: Mode::Ruler,
        now: false,
        delay_ms: 0,
        answer: None,
        session: Session::current(),
        token: None,
        portal: None,
    };
    let Some(r) = send_waiting(&req)? else {
        return Ok(1);
    };
    let m = r
        .measure
        .ok_or_else(|| anyhow!("the daemon sent no measurement"))?;
    let said = m.describe();
    println!("{said}");
    copy_text(&m.size());
    if notify {
        send_notification(&m.size(), &said);
    }
    Ok(0)
}

/// `lineside text`: the words in a selection, on the clipboard.
fn text(args: &[String]) -> Result<i32> {
    let (mode, now) = if flag(args, "--active") {
        (Mode::Window, true)
    } else if flag(args, "--focused") {
        (Mode::Monitor, true)
    } else {
        (Mode::Region, false)
    };
    let req = Request::Text {
        mode,
        now,
        session: Session::current(),
    };
    let notify = flag(args, "--notify");
    let say = |title: &str, body: &str| {
        if notify {
            send_notification(title, body);
        }
    };
    let r = match send_waiting(&req) {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(1),
        Err(e) => {
            say("Could not read the text", &format!("{e:#}"));
            return Err(e);
        }
    };
    let text = r.text.unwrap_or_default();
    if text.is_empty() {
        eprintln!("lineside: no text found there");
        say("No text found", "Nothing was copied.");
        return Ok(1);
    }
    println!("{text}");
    copy_text(&text);
    let lines = text.lines().count();
    let first = text.lines().next().unwrap_or_default();
    say(
        &if lines == 1 {
            "Copied 1 line".to_string()
        } else {
            format!("Copied {lines} lines")
        },
        &first
            .chars()
            .take(80)
            .collect::<String>()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"),
    );
    Ok(0)
}

/// Sends a desktop notification over session D-Bus (`org.freedesktop.Notifications.Notify`).
/// Silently ignored when the bus or notification server is unavailable.
#[cfg(target_os = "linux")]
fn send_notification(summary: &str, body: &str) {
    use std::collections::HashMap;
    let _ = zbus::block_on(async {
        let conn = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(2))
            .build()
            .await?;
        let actions: &[&str] = &[];
        let hints = HashMap::from([(
            "desktop-entry",
            zbus::Variant::from("io.github.nathanielinman.Lineside"),
        )]);
        conn.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "Lineside",
                0u32,
                "lamproom-lineside",
                summary,
                body,
                actions,
                hints,
                -1i32,
            ),
        )
        .await
    });
}

#[cfg(not(target_os = "linux"))]
fn send_notification(_summary: &str, _body: &str) {}

fn copy_text(text: &str) {
    if let Ok(r) = lineside_core::protocol::request(&Request::CopyText {
        text: text.to_string(),
    }) && r.ok
    {
        return;
    }
    let _ = crate::capture::wl_copy_text(text);
}

fn open_store() -> Result<Option<Store>> {
    Store::open_read(&paths::db_file())
}

/// `lineside last [N]`: returns the outgoing (redacted when needed) path
/// unless `--original` is passed.
fn last(args: &[String]) -> Result<i32> {
    let original = flag(args, "--original");
    let n = match positional(args, &[]).first() {
        Some(s) => s
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| anyhow!("`lineside last N` takes a number from 1, not `{s}`"))?,
        None => 1,
    };
    let store = open_store()?;
    let mut shot = match &store {
        Some(s) => s.nth_latest(n)?,
        None => None,
    };
    let Some(mut shot) = shot.take() else {
        eprintln!("lineside: the shelf has fewer than {n} shots");
        return Ok(1);
    };
    if !original {
        match lineside_core::protocol::request_within(
            &Request::Outgoing {
                id: shot.id,
                edited: false,
                crop: None,
                base_size: None,
                base_mtime: None,
            },
            lineside_core::protocol::OUTGOING_WAIT,
        ) {
            Ok(r) => {
                if let Some(e) = r.error {
                    return Err(anyhow!(e));
                }
                if let Some(path) = r.path {
                    shot.path = path;
                    shot.redacted = r.redacted;
                }
            }
            Err(_) if !lineside_core::transport::daemon_alive() => {
                let (cfg, _) = Config::load();
                if cfg.shots.redact {
                    let mtime = paths::file_mtime_ms(&shot.path_buf());
                    let scan = store
                        .as_ref()
                        .and_then(|s| s.scan_state(shot.id).ok().flatten());
                    let cached = match &scan {
                        Some(sc) if sc.words.is_some() && sc.mtime == mtime && mtime > 0 => {
                            let words = sc.words.as_deref().unwrap_or(&[]);
                            let boxes = lineside_core::redact::merge_boxes(
                                &sc.boxes,
                                &lineside_core::redact::shape_matches(words),
                            );
                            if boxes.is_empty() {
                                Some((shot.path.clone(), 0u32))
                            } else {
                                let tag = lineside_core::redact::boxes_tag(mtime, &boxes);
                                let red = paths::redacted_tagged_path(shot.id, &tag);
                                red.exists()
                                    .then(|| (red.display().to_string(), boxes.len() as u32))
                            }
                        }
                        _ => None,
                    };
                    if let Some((path, count)) = cached {
                        shot.path = path;
                        shot.redacted = count;
                    } else {
                        ensure_daemon()?;
                        let r = lineside_core::protocol::request_within(
                            &Request::Outgoing {
                                id: shot.id,
                                edited: false,
                                crop: None,
                                base_size: None,
                                base_mtime: None,
                            },
                            lineside_core::protocol::OUTGOING_WAIT,
                        )?;
                        if let Some(e) = r.error {
                            return Err(anyhow!(e));
                        }
                        shot.path = r
                            .path
                            .ok_or_else(|| anyhow!("the daemon sent no outgoing path"))?;
                        shot.redacted = r.redacted;
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    if flag(args, "--path") {
        println!("{}", shot.path);
    } else if flag(args, "--json") {
        print_shot(&shot, true)?;
    } else {
        println!("{}", row(&shot, now_ms()));
        println!("{}", shot.path);
    }
    Ok(0)
}

fn add(args: &[String]) -> Result<i32> {
    let files = positional(args, &["--app", "--what", "--from"]);
    let [file] = files.as_slice() else {
        return Err(anyhow!(
            "usage: lineside add FILE [--app NAME] [--what TITLE] [--from KIND:REF] [--json]"
        ));
    };
    let p = Path::new(file);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()?.join(p)
    };
    if !abs.is_file() {
        return Err(anyhow!("not a file: {}", abs.display()));
    }
    let app = option(args, "--app")?.unwrap_or_default().to_string();
    let what = option(args, "--what")?.unwrap_or_default().to_string();
    let from = option(args, "--from")?.map(String::from);
    if let Some(ref f) = from
        && !lineside_core::meta::valid_source(f)
    {
        return Err(anyhow!(
            "invalid source `{f}`: expected KIND:REF such as yard:forge/123"
        ));
    }
    ensure_daemon()?;
    let r = send(&Request::Add {
        path: abs.display().to_string(),
        app,
        what,
        from,
    })?;
    let shot = r.shot.ok_or_else(|| anyhow!("the daemon kept no shot"))?;
    print_shot(&shot, flag(args, "--json"))?;
    Ok(0)
}

fn row(s: &Shot, now: u64) -> String {
    format!(
        "#{:<5} {:<17} {:>11}  {}",
        s.id,
        time::stamp(now, s.at),
        format!("{}x{}", s.width, s.height),
        s.caption()
    )
}

fn ls(args: &[String]) -> Result<i32> {
    let json = flag(args, "--json");
    let since = match option(args, "--since")? {
        Some(s) => Some(
            now_ms().saturating_sub(
                time::parse_span(s)
                    .ok_or_else(|| anyhow!("`{s}` is not a span such as 30m, 2h or 1d"))?,
            ),
        ),
        None => None,
    };
    let limit = match option(args, "--limit")? {
        Some(n) => n
            .parse()
            .map_err(|_| anyhow!("--limit takes a number, not `{n}`"))?,
        None if json => 100,
        None => 30,
    };
    let q = Query {
        since,
        app: option(args, "--app")?.map(String::from),
        text: option(args, "--text")?.map(String::from),
        limit,
    };
    let store = open_store()?;
    let shots = match &store {
        Some(s) => s.query(&q)?,
        None => vec![],
    };
    let mut out = std::io::stdout().lock();
    if json {
        let redact_on = Config::load().0.shots.redact;
        let list: Vec<serde_json::Value> = shots
            .iter()
            .map(|s| {
                let mut v = shot_json(s);
                let mtime = paths::file_mtime_ms(&s.path_buf());
                let scan = store
                    .as_ref()
                    .and_then(|st| st.scan_state(s.id).ok().flatten());
                let fresh = scan
                    .as_ref()
                    .is_some_and(|sc| sc.words.is_some() && sc.mtime == mtime && mtime > 0);
                if redact_on {
                    if !fresh {
                        v["unscanned"] = true.into();
                    } else if let Some(sc) = &scan {
                        let words = sc.words.as_deref().unwrap_or(&[]);
                        let boxes = lineside_core::redact::merge_boxes(
                            &sc.boxes,
                            &lineside_core::redact::shape_matches(words),
                        );
                        if !boxes.is_empty() {
                            let tag = lineside_core::redact::boxes_tag(mtime, &boxes);
                            let red = paths::redacted_tagged_path(s.id, &tag);
                            if red.exists() {
                                v["outgoing"] = red.display().to_string().into();
                            } else {
                                v["unscanned"] = true.into();
                            }
                        }
                    }
                }
                // A search says what each shot reads, so the match can be seen.
                if q.text.is_some()
                    && let Some(t) = store.as_ref().and_then(|st| st.text(s.id).ok().flatten())
                {
                    let shown = if redact_on {
                        if let Some(sc) = &scan
                            && let Some(words) = &sc.words
                            && !words.is_empty()
                        {
                            lineside_core::redact::mask_words(words, &sc.boxes)
                        } else {
                            lineside_core::redact::mask_text(&t)
                        }
                    } else {
                        t
                    };
                    v["text"] = shown.into();
                }
                v
            })
            .collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&list)?)?;
        return Ok(0);
    }
    if shots.is_empty() {
        writeln!(out, "No shots.")?;
        return Ok(0);
    }
    let now = now_ms();
    for s in &shots {
        writeln!(out, "{}  {}", row(s, now), paths::tilde(&s.path_buf()))?;
    }
    Ok(0)
}

fn request(args: &[String]) -> Result<i32> {
    let words = positional(args, &["--timeout"]);
    if words.is_empty() {
        return Err(anyhow!(
            "say what you want a shot of: lineside request \"the drawer after the fix\""
        ));
    }
    let what = words.join(" ");
    let timeout = match option(args, "--timeout")? {
        Some(s) => time::parse_span(s)
            .ok_or_else(|| anyhow!("`{s}` is not a span such as 30m, 2h or 1d"))?,
        None => 10 * 60_000,
    };
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    eprintln!("lineside: waiting for a shot of {what} \u{b7} the lamp is amber");
    let Some(r) = send_waiting(&Request::Ask {
        what,
        cwd,
        timeout_ms: timeout,
    })?
    else {
        return Ok(1);
    };
    let shot = r.shot.ok_or_else(|| anyhow!("the daemon sent no shot"))?;
    print_shot(&shot, flag(args, "--json"))?;
    Ok(0)
}

fn pick(args: &[String]) -> Result<i32> {
    let mode = match option(args, "--mode")? {
        Some(m) => Mode::parse(m)
            .filter(|m| !matches!(m, Mode::Colour | Mode::Ruler))
            .ok_or_else(|| anyhow!("--mode is region, window or monitor, not `{m}`"))?,
        None => Mode::Region,
    };
    let Some(r) = send_waiting(&Request::Pick {
        mode,
        modes: vec![Mode::Region, Mode::Window, Mode::Monitor],
        prompt: option(args, "--prompt")?.map(String::from),
        session: Session::current(),
    })?
    else {
        return Ok(1);
    };
    let sel = r
        .selection
        .ok_or_else(|| anyhow!("the daemon sent no selection"))?;
    if flag(args, "--json") {
        let mut v = serde_json::json!({
            "mode": sel.mode.as_str(),
            "x": sel.rect.x,
            "y": sel.rect.y,
            "width": sel.rect.w,
            "height": sel.rect.h,
            "monitor": sel.monitor,
            "geometry": sel.rect.geometry(),
        });
        if let Some(w) = &sel.window {
            v["window"] = serde_json::json!({
                "address": w.address,
                "class": w.class,
                "title": w.title,
            });
        }
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!("{}", sel.rect.geometry());
    }
    Ok(0)
}

/// The portal's picker: prints its selection line, or nothing when you
/// cancel (the portal then cancels the share).
fn share_pick(allow_token: bool, wlr: bool) -> Result<i32> {
    ensure_daemon()?;
    let r = lineside_core::protocol::request_waiting(&Request::Share(ShareAsk {
        windows: std::env::var("XDPH_WINDOW_SHARING_LIST").unwrap_or_default(),
        allow_token,
        session: Session::current(),
        modes: if wlr { vec![Mode::Monitor] } else { vec![] },
        ..Default::default()
    }))?;
    if r.cancelled {
        return Ok(0);
    }
    if let Some(e) = r.error {
        return Err(anyhow!(e));
    }
    let Some(line) = r.line else {
        return Ok(0);
    };
    if wlr {
        let name = lineside_core::share::wlr(&line)
            .ok_or_else(|| anyhow!("that is not a whole monitor: {line}"))?;
        println!("{name}");
    } else {
        println!("{line}");
    }
    Ok(0)
}

fn status(json: bool) -> Result<i32> {
    let s = match send(&Request::Snapshot) {
        Ok(r) => r.snapshot.unwrap_or_default(),
        Err(_) if !lineside_core::transport::daemon_alive() => {
            if json {
                println!("null");
            } else {
                println!("The Lineside daemon is not running.");
            }
            return Ok(1);
        }
        Err(e) => return Err(e),
    };
    if json {
        let v = serde_json::json!({
            "level": s.level.as_str(),
            "today": s.today,
            "kept": s.kept,
            "picking": s.picking,
            "asks": s.asks,
            "last": s.shots.first().map(shot_json),
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(0);
    }
    println!("{:<10}{}", "lamp", s.level.as_str());
    println!("{:<10}{}", "today", s.today);
    println!("{:<10}{}", "kept", s.kept);
    for a in &s.asks {
        println!(
            "{:<10}{} asked {}: {}",
            "waiting",
            a.place(),
            time::ago(s.now, a.at),
            a.what
        );
    }
    if let Some(shot) = s.shots.first() {
        println!("{:<10}{}", "last", shot.path);
    }
    Ok(0)
}

fn installed(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

fn doctor(json: bool) -> Result<i32> {
    use lineside_core::config::{CaptureBackend, EditBackend};
    let mut checks = Vec::new();
    let cfg_path = paths::config_file();
    let (cfg, cfg_err) = Config::load();
    if cfg_path.exists() {
        match cfg_err {
            None => checks.push(("config", "ok", cfg_path.display().to_string())),
            Some(e) => checks.push(("config", "fail", e)),
        }
    } else {
        checks.push(("config", "info", "no config file, using defaults".into()));
    }
    if !cfg.tidy.is_empty() {
        let problems = lineside_core::tidy::problems(&cfg.tidy, &cfg.shots.path());
        checks.push(if problems.is_empty() {
            ("tidy", "ok", format!("{} rules, run daily", cfg.tidy.len()))
        } else {
            ("tidy", "fail", problems.join("; "))
        });
    }
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let has_grim = installed("grim");
    #[cfg(target_os = "linux")]
    let capture_proto = if has_wayland {
        crate::screencopy::protocol()
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let capture_proto: Option<&'static str> = None;
    checks.push(match cfg.shots.capture {
        CaptureBackend::Builtin => {
            if let Some(proto) = capture_proto {
                ("capture", "ok", format!("native {proto}"))
            } else if !has_wayland {
                (
                    "capture",
                    "info",
                    "no WAYLAND_DISPLAY to probe native capture".into(),
                )
            } else {
                (
                    "capture",
                    "fail",
                    "neither ext-image-copy-capture-v1 nor zwlr-screencopy-v1 is advertised by this compositor".into(),
                )
            }
        }
        CaptureBackend::Grim => {
            if has_grim {
                ("capture", "ok", "grim".into())
            } else {
                (
                    "capture",
                    "fail",
                    "capture = \"grim\", but grim is not installed".into(),
                )
            }
        }
        CaptureBackend::Auto => {
            if let Some(proto) = capture_proto {
                ("capture", "ok", format!("native {proto}"))
            } else if has_grim {
                ("capture", "ok", "grim fallback".into())
            } else if !has_wayland {
                (
                    "capture",
                    "info",
                    "no WAYLAND_DISPLAY to probe native capture".into(),
                )
            } else {
                (
                    "capture",
                    "fail",
                    "neither ext-image-copy-capture-v1, zwlr-screencopy-v1, nor grim is available".into(),
                )
            }
        }
    });

    #[cfg(target_os = "linux")]
    let clip_proto = if has_wayland {
        crate::clipboard::protocol()
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let clip_proto: Option<&'static str> = None;
    let has_wl_copy = installed("wl-copy");
    checks.push(if let Some(proto) = clip_proto {
        ("clipboard", "ok", format!("native {proto}"))
    } else if has_wl_copy {
        ("clipboard", "ok", "wl-copy fallback".into())
    } else if !has_wayland {
        (
            "clipboard",
            "info",
            "no WAYLAND_DISPLAY to probe data-control clipboard".into(),
        )
    } else {
        (
            "clipboard",
            "info",
            "no data-control protocol or wl-copy found".into(),
        )
    });

    let external_editor = cfg
        .edit
        .command
        .as_ref()
        .and_then(|c| c.first().map(String::as_str))
        .or_else(|| installed("satty").then_some("satty"))
        .or_else(|| installed("swappy").then_some("swappy"));
    let builtin_editor = cfg.edit.backend == EditBackend::Builtin
        || (cfg.edit.backend == EditBackend::Auto && cfg.edit.command.is_none());
    checks.push(if builtin_editor {
        match external_editor {
            Some(ext) => (
                "editor",
                "ok",
                format!("built-in quick annotate (external: {ext})"),
            ),
            None => ("editor", "ok", "built-in quick annotate".into()),
        }
    } else if let Some(ext) = external_editor {
        ("editor", "ok", format!("external: {ext}"))
    } else {
        (
            "editor",
            "fail",
            "external editor requested, but none is configured or installed".into(),
        )
    });
    if crate::capture::on_niri_like() {
        checks.push(portal_routes());
    }
    match send(&Request::Snapshot) {
        Ok(r) => {
            let s = r.snapshot.unwrap_or_default();
            checks.push((
                "daemon",
                "ok",
                format!(
                    "running (lamp={}, today={}, kept={})",
                    s.level.as_str(),
                    s.today,
                    s.kept
                ),
            ));
        }
        Err(_) if !lineside_core::transport::daemon_alive() => {
            checks.push(("daemon", "fail", "not running".into()));
        }
        Err(e) => checks.push(("daemon", "fail", format!("unreachable: {e}"))),
    }
    match open_store() {
        Ok(Some(store)) => {
            let (read, all) = store.read_count().unwrap_or((0, 0));
            let tool = std::process::Command::new("tesseract")
                .arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            checks.push(if tool {
                ("text", "ok", format!("read in {read} of {all} shots"))
            } else {
                (
                    "text",
                    "info",
                    "tesseract is not installed: no text search, no lineside text".into(),
                )
            });
        }
        Ok(None) => {}
        Err(e) => checks.push(("shelf", "fail", format!("{e:#}"))),
    }
    let ok = !checks.iter().any(|(_, lvl, _)| *lvl == "fail");
    if json {
        let items: Vec<_> = checks
            .iter()
            .map(|(n, l, d)| serde_json::json!({ "name": n, "level": l, "detail": d }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "ok": ok, "checks": items }))?
        );
    } else {
        for (n, l, d) in &checks {
            println!("{l:<4} {n}: {d}");
        }
    }
    Ok(if ok { 0 } else { 1 })
}

/// The portals Lineside answers on niri and Roadbed.
const PORTALS: [&str; 2] = ["ScreenCast", "Screenshot"];

fn portal_conf_names(desktops: &str, on_roadbed: bool) -> Vec<String> {
    let mut names: Vec<String> = desktops
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| format!("{}-portals.conf", d.to_ascii_lowercase()))
        .collect();
    let preferred = if on_roadbed {
        "roadbed-portals.conf"
    } else {
        "niri-portals.conf"
    };
    if !names.iter().any(|n| n == preferred) {
        names.insert(0, preferred.into());
    }
    names.push("portals.conf".into());
    names
}

/// Whether xdg-desktop-portal is told to send Lineside its two portals.
fn portal_routes() -> (&'static str, &'static str, String) {
    let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let names = portal_conf_names(&desktops, crate::capture::on_roadbed());
    let list = |var: &str, or: &str| {
        let v = std::env::var(var).unwrap_or_default();
        let v = if v.is_empty() { or.to_string() } else { v };
        v.split(':').map(PathBuf::from).collect::<Vec<_>>()
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs = list("XDG_CONFIG_HOME", &format!("{home}/.config"));
    dirs.extend(list("XDG_CONFIG_DIRS", "/etc/xdg"));
    dirs.push("/etc".into());
    dirs.extend(list("XDG_DATA_HOME", &format!("{home}/.local/share")));
    dirs.extend(list("XDG_DATA_DIRS", "/usr/local/share:/usr/share"));
    // The first file found is the only one read.
    let found = dirs.iter().find_map(|d| {
        names.iter().find_map(|n| {
            let f = d.join("xdg-desktop-portal").join(n);
            std::fs::read_to_string(&f).ok().map(|text| (f, text))
        })
    });
    let Some((file, text)) = found else {
        return (
            "portal",
            "info",
            "no portals.conf, so apps' screen shares and screenshots do not come to Lineside"
                .into(),
        );
    };
    let missing = unrouted(&text);
    let file = paths::tilde(&file);
    if missing.is_empty() {
        (
            "portal",
            "ok",
            format!("{} in {file}", PORTALS.join(" and ")),
        )
    } else {
        let lines: Vec<String> = missing
            .iter()
            .map(|p| format!("org.freedesktop.impl.portal.{p}=lineside;"))
            .collect();
        (
            "portal",
            "info",
            format!("{file} sends these elsewhere; add {}", lines.join(" and ")),
        )
    }
}

/// The portals of Lineside's that a portals.conf gives to something else.
fn unrouted(conf: &str) -> Vec<&'static str> {
    let value = |key: &str| {
        conf.lines().rev().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == key).then(|| v.trim().to_string())
        })
    };
    PORTALS
        .into_iter()
        .filter(|p| {
            value(&format!("org.freedesktop.impl.portal.{p}"))
                .or_else(|| value("default"))
                .is_none_or(|v| v.split(';').next().map(str::trim) != Some("lineside"))
        })
        .collect()
}

/// Asks the daemon to quit and waits until it is gone.
fn stop_daemon() -> bool {
    use std::io::{BufRead, BufReader};
    let Ok(mut s) =
        lineside_core::transport::connect_to(&paths::socket_path(), Some(Duration::from_secs(2)))
    else {
        return true;
    };
    let line = serde_json::to_string(&Request::Quit).unwrap_or_default();
    if writeln!(s, "{line}").is_err() {
        return true;
    }
    let mut lines = BufReader::new(s).lines();
    let ok = match lines.next() {
        Some(Ok(reply)) => serde_json::from_str::<Reply>(&reply).is_ok_and(|r| r.ok),
        _ => true,
    };
    ok && lines.all(|l| l.is_ok())
}

/// The daemon runs under systemd when its unit is active.
fn under_systemd() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "--quiet", "is-active", "lineside.service"])
        .status()
        .is_ok_and(|s| s.success())
}

fn restart() -> Result<i32> {
    if under_systemd() {
        let ok = std::process::Command::new("systemctl")
            .args(["--user", "restart", "lineside.service"])
            .status()?
            .success();
        if !ok {
            return Err(anyhow!("systemctl --user restart lineside.service failed"));
        }
        println!("lineside: restarted lineside.service");
        return Ok(0);
    }
    if lineside_core::transport::daemon_alive() && !stop_daemon() {
        return Err(anyhow!("the running daemon did not quit"));
    }
    start_daemon()?;
    println!("lineside: daemon restarted");
    Ok(0)
}

/// Starts the daemon in the background when it is not running. One whose
/// binary an upgrade replaced is swapped for the new one first.
pub fn ensure_daemon() -> Result<()> {
    if let Ok(r) = lineside_core::protocol::request_within(&Request::Ping, Duration::from_secs(1))
        && (!r.stale || !stop_daemon())
    {
        return Ok(());
    }
    start_daemon()
}

fn daemon_answers() -> bool {
    lineside_core::protocol::request_within(&Request::Ping, Duration::from_millis(500)).is_ok()
}

/// Starts a daemon in its own session and waits until one answers.
fn start_daemon() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = paths::exe().ok_or_else(|| anyhow!("cannot find the lineside binary"))?;
    let log = paths::daemon_log();
    let spawn = || -> Result<std::process::Child> {
        let out = paths::open_log(&log)?;
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out);
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        Ok(cmd.spawn()?)
    };
    let mut child = spawn()?;
    let mut tries = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        if daemon_answers() {
            std::thread::spawn(move || child.wait());
            return Ok(());
        }
        // Another daemon held the lock as it quit: try again, a few times.
        if let Ok(Some(status)) = child.try_wait() {
            tries += 1;
            if status.code() != Some(lineside_core::transport::ALREADY_RUNNING) || tries > 3 {
                break;
            }
            child = spawn()?;
        }
    }
    Err(anyhow!("the daemon did not start; see {}", log.display()))
}

fn open(toggle: bool, args: &[String]) -> Result<i32> {
    let (cfg, _) = Config::load();
    // Ask the compositor first: the cursor is still on the lamp.
    let hint = lineside_core::waybar::load_layout()
        .unwrap_or_default()
        .hint();
    let anchor = bar_anchor::anchor(&cfg.bar.namespace, hint, flag(args, "--center"));
    let session = Session::current();
    ensure_daemon()?;
    send(&if toggle {
        Request::Toggle { anchor, session }
    } else {
        Request::Show { anchor, session }
    })?;
    Ok(0)
}

/// Runs the new `lineside bar` in this process after an upgrade replaced
/// the binary.
fn reexec_bar() {
    use std::os::unix::process::CommandExt;
    if let Some(exe) = paths::exe() {
        let err = std::process::Command::new(exe).arg("bar").exec();
        eprintln!("lineside: cannot restart the bar module: {err}");
    }
}

/// The waybar module: a JSON line per change, straight from the daemon.
fn bar() -> Result<i32> {
    let offline = serde_json::to_string(&lineside_core::bar::offline())?;
    let mut out = std::io::stdout().lock();
    let mut last = String::new();
    let mut started: Option<std::time::Instant> = None;
    loop {
        if paths::exe_replaced() {
            reexec_bar();
        }
        match lineside_core::protocol::subscribe_raw(SubKind::Bar) {
            Ok(lines) => {
                for line in lines {
                    let Ok(line) = line else { break };
                    if line != last {
                        writeln!(out, "{line}")?;
                        out.flush()?;
                        last = line;
                    }
                }
            }
            Err(_) if started.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) => {
                started = Some(std::time::Instant::now());
                let _ = ensure_daemon();
                continue;
            }
            Err(_) => {}
        }
        if last != offline {
            writeln!(out, "{offline}")?;
            out.flush()?;
            last = offline.clone();
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options() {
        let a = words(&["--app", "godot", "--since=2h", "--json"]);
        assert_eq!(option(&a, "--app").unwrap(), Some("godot"));
        assert_eq!(option(&a, "--since").unwrap(), Some("2h"));
        assert_eq!(
            option(&words(&["--text", "cargo test"]), "--text").unwrap(),
            Some("cargo test")
        );
        assert_eq!(option(&a, "--limit").unwrap(), None);
        assert!(flag(&a, "--json"));
        assert!(option(&words(&["--app"]), "--app").is_err());
        let r = words(&["the", "drawer", "--timeout", "10m", "after", "--json"]);
        assert_eq!(positional(&r, &["--timeout"]), ["the", "drawer", "after"]);
        assert_eq!(delay(&words(&["--delay", "3"])).unwrap(), 3000);
        assert_eq!(delay(&words(&["--delay=0.5s"])).unwrap(), 500);
        assert!(delay(&words(&["--delay", "soon"])).is_err());
    }

    #[test]
    fn shots_as_json_carry_the_time() {
        let v = shot_json(&Shot {
            id: 3,
            path: "/s/a.png".into(),
            at: 1_797_500_000_000,
            ..Default::default()
        });
        assert_eq!(v["id"], 3);
        assert_eq!(v["path"], "/s/a.png");
        assert!(v["time"].as_str().unwrap().contains('T'));
    }

    /// Every command and flag is in the man page and the completions.
    #[test]
    fn documented() {
        // Every command in the help, so a new one cannot be left out.
        let commands = HELP.lines().filter_map(|l| {
            l.strip_prefix("  lineside ")?
                .split_whitespace()
                .next()
                .filter(|w| !w.starts_with('-'))
        });
        let man = include_str!("../../../packaging/man/lineside.1");
        let bash = include_str!("../../../packaging/completions/lineside.bash");
        let zsh = include_str!("../../../packaging/completions/_lineside");
        let fish = include_str!("../../../packaging/completions/lineside.fish");
        for word in commands.chain([
            "region",
            "window",
            "monitor",
            "colour",
            "ruler",
            "measure",
            "last",
            "--original",
            "add",
            "--what",
            "--from",
            "ls",
            "request",
            "pick",
            "share-pick",
            "toggle",
            "show",
            "hide",
            "status",
            "retake",
            "pin",
            "keep",
            "tidy",
            "--off",
            "--dry-run",
            "bar",
            "daemon",
            "restart",
            "--delay",
            "--json",
            "--active",
            "--focused",
            "--notify",
            "--path",
            "--since",
            "--app",
            "--text",
            "--limit",
            "--timeout",
            "--mode",
            "--allow-token",
            "--wlr",
            "portal",
            "--center",
            "--prompt",
        ]) {
            assert!(HELP.contains(word), "help lacks {word}");
            for (name, text) in [("man", man), ("bash", bash), ("zsh", zsh), ("fish", fish)] {
                // roff writes a hyphen as \-.
                let text = text.replace("\\-", "-");
                let w = word.trim_start_matches('-');
                assert!(text.contains(w), "{name} lacks {word}");
            }
        }
    }

    #[test]
    fn portal_conf_names_match_compositor() {
        assert_eq!(
            portal_conf_names("", true),
            vec!["roadbed-portals.conf", "portals.conf"]
        );
        assert_eq!(
            portal_conf_names("roadbed", true),
            vec!["roadbed-portals.conf", "portals.conf"]
        );
        assert_eq!(
            portal_conf_names("Roadbed:niri", true),
            vec!["roadbed-portals.conf", "niri-portals.conf", "portals.conf"]
        );
        assert_eq!(
            portal_conf_names("niri", true),
            vec!["roadbed-portals.conf", "niri-portals.conf", "portals.conf"]
        );
        assert_eq!(
            portal_conf_names("", false),
            vec!["niri-portals.conf", "portals.conf"]
        );
        assert_eq!(
            portal_conf_names("niri", false),
            vec!["niri-portals.conf", "portals.conf"]
        );
        assert_eq!(
            portal_conf_names("custom:niri", false),
            vec!["custom-portals.conf", "niri-portals.conf", "portals.conf"]
        );
    }
}
