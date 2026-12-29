//! Built-in Quick Annotate editor: a lightweight GTK4 window for marking up
//! an existing shelf shot (Arrow, Box, Circle, Draw, solid Redact, Crop,
//! Undo, Save & Copy, optional handoff to an external editor).

use crate::act::{self, EditGuard, Errors, Toasts, describe, set_class};
use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use lineside_core::config::Config;
use lineside_core::frame::{self, Image};
use lineside_core::geom::Rect;
use lineside_core::mark::{self, Mark};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTool {
    Arrow,
    Box,
    Circle,
    Draw,
    Redact,
    Crop,
}

impl ActiveTool {
    const ALL: [(ActiveTool, &str, &str, char); 6] = [
        (ActiveTool::Arrow, "Arrow", "Arrow (a)", 'a'),
        (ActiveTool::Box, "Box", "Box (b)", 'b'),
        (ActiveTool::Circle, "Circle", "Circle (c)", 'c'),
        (ActiveTool::Draw, "Draw", "Draw (d)", 'd'),
        (ActiveTool::Redact, "Redact", "Solid redact (r)", 'r'),
        (ActiveTool::Crop, "Crop", "Crop (x)", 'x'),
    ];
}

enum HistoryEntry {
    Mark,
    Crop(Option<Rect>),
}

struct EditorState {
    tool: ActiveTool,
    marks: Vec<Mark>,
    crop: Option<Rect>,
    history: Vec<HistoryEntry>,
    drag_start: Option<(i32, i32)>,
    drag_now: Option<(i32, i32)>,
    drag_points: Vec<(i32, i32)>,
    saving: bool,
    saved_edits: bool,
    did_write: bool,
    written_crop: Option<Rect>,
    written_base_size: Option<(u32, u32)>,
    open_mtime: Option<SystemTime>,
    open_mtime_ms: Option<u64>,
}

impl EditorState {
    fn new(open_mtime: Option<SystemTime>) -> Self {
        let open_mtime_ms = open_mtime
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .filter(|&m| m > 0);
        Self {
            tool: ActiveTool::Arrow,
            marks: Vec::new(),
            crop: None,
            history: Vec::new(),
            drag_start: None,
            drag_now: None,
            drag_points: Vec::new(),
            saving: false,
            saved_edits: false,
            did_write: false,
            written_crop: None,
            written_base_size: None,
            open_mtime,
            open_mtime_ms,
        }
    }

    fn preview_mark(&self) -> Option<Mark> {
        let (a, b) = (self.drag_start?, self.drag_now?);
        match self.tool {
            ActiveTool::Arrow => Some(Mark::Arrow { from: a, to: b }),
            ActiveTool::Box => Some(Mark::rect_box(a, b)),
            ActiveTool::Circle => Some(Mark::circle(a, b)),
            ActiveTool::Redact => Some(Mark::redact(a, b)),
            ActiveTool::Draw => {
                (self.drag_points.len() >= 2).then(|| Mark::Draw(self.drag_points.clone()))
            }
            ActiveTool::Crop => None,
        }
    }

    fn preview_crop(&self) -> Option<Rect> {
        if self.tool != ActiveTool::Crop {
            return None;
        }
        let (a, b) = (self.drag_start?, self.drag_now?);
        Some(Rect::from_corners(a, b))
    }

    fn undo(&mut self) -> bool {
        match self.history.pop() {
            Some(HistoryEntry::Mark) => {
                self.marks.pop();
                true
            }
            Some(HistoryEntry::Crop(prev)) => {
                self.crop = prev;
                true
            }
            None => false,
        }
    }
}

#[derive(Clone, Copy)]
struct Fit {
    ox: f64,
    oy: f64,
    scale: f64,
    sw: f64,
    sh: f64,
}

fn compute_fit(alloc_w: f64, alloc_h: f64, img_w: u32, img_h: u32) -> Fit {
    let iw = img_w.max(1) as f64;
    let ih = img_h.max(1) as f64;
    let pad = 16.0;
    let avail_w = (alloc_w - pad * 2.0).max(1.0);
    let avail_h = (alloc_h - pad * 2.0).max(1.0);
    let scale = (avail_w / iw).min(avail_h / ih).clamp(0.05, 2.0);
    let sw = iw * scale;
    let sh = ih * scale;
    let ox = ((alloc_w - sw) / 2.0).round();
    let oy = ((alloc_h - sh) / 2.0).round();
    Fit {
        ox,
        oy,
        scale,
        sw,
        sh,
    }
}

fn to_image_px(fit: Fit, x: f64, y: f64, img_w: u32, img_h: u32) -> (i32, i32) {
    let ix = ((x - fit.ox) / fit.scale).floor() as i32;
    let iy = ((y - fit.oy) / fit.scale).floor() as i32;
    (
        ix.clamp(0, img_w.saturating_sub(1) as i32),
        iy.clamp(0, img_h.saturating_sub(1) as i32),
    )
}

fn image_surface(img: &Image) -> Result<cairo::ImageSurface, String> {
    let mut surf =
        cairo::ImageSurface::create(cairo::Format::Rgb24, img.width as i32, img.height as i32)
            .map_err(|e| format!("cannot create image surface: {e}"))?;
    let stride = surf.stride() as usize;
    let mut data = surf
        .data()
        .map_err(|e| format!("cannot lock image surface: {e}"))?;
    let src_stride = img.width as usize * 3;
    for y in 0..img.height as usize {
        let src_row = &img.rgb[y * src_stride..(y + 1) * src_stride];
        let dst_row = &mut data[y * stride..y * stride + img.width as usize * 4];
        for (s, d) in src_row
            .as_chunks::<3>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
        {
            // Little-endian Cairo RGB24 is [B, G, R, unused].
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 0xff;
        }
    }
    drop(data);
    Ok(surf)
}

fn draw_redact_preview(
    cr: &cairo::Context,
    base: &Image,
    at: (i32, i32),
    size: (i32, i32),
    dashed: bool,
) {
    if size.0 <= 0 || size.1 <= 0 || base.width == 0 || base.height == 0 {
        return;
    }
    let w = base.width as i32;
    let h = base.height as i32;
    let x0 = at.0.clamp(0, w) as u32;
    let y0 = at.1.clamp(0, h) as u32;
    let x1 = at.0.saturating_add(size.0).clamp(0, w) as u32;
    let y1 = at.1.saturating_add(size.1).clamp(0, h) as u32;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    cr.set_source_rgb(
        f64::from(mark::REDACT_FILL[0]) / 255.0,
        f64::from(mark::REDACT_FILL[1]) / 255.0,
        f64::from(mark::REDACT_FILL[2]) / 255.0,
    );
    cr.rectangle(
        f64::from(x0),
        f64::from(y0),
        f64::from(x1 - x0),
        f64::from(y1 - y0),
    );
    let _ = cr.fill();
    if dashed {
        cr.set_source_rgba(
            0x88 as f64 / 255.0,
            0xc0 as f64 / 255.0,
            0xd0 as f64 / 255.0,
            0.9,
        );
        cr.set_line_width(1.5);
        cr.set_dash(&[4.0, 4.0], 0.0);
        cr.rectangle(
            f64::from(x0),
            f64::from(y0),
            f64::from(x1 - x0),
            f64::from(y1 - y0),
        );
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);
    }
}

fn draw_mark_cairo(cr: &cairo::Context, m: &Mark, base: &Image, ink: (u8, u8, u8), dashed: bool) {
    if let Mark::Redact { at, size } = m {
        draw_redact_preview(cr, base, *at, *size, dashed);
        return;
    }
    let part = |v: u8| f64::from(v) / 255.0;
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    for (c, alpha, width) in [
        (mark::EDGE, mark::EDGE_ALPHA, mark::EDGE_WIDTH),
        (ink, 1.0, mark::WIDTH),
    ] {
        for line in mark::strokes(m, 1.0) {
            cr.new_sub_path();
            for (x, y) in line {
                cr.line_to(x, y);
            }
        }
        cr.set_source_rgba(part(c.0), part(c.1), part(c.2), alpha);
        cr.set_line_width(width);
        let _ = cr.stroke();
    }
}

fn draw_crop_overlay(cr: &cairo::Context, img_w: u32, img_h: u32, r: Rect) {
    let bounds = Rect::new(0, 0, img_w as i32, img_h as i32);
    let c = r.intersect(&bounds);
    if c.is_empty() {
        return;
    }
    let (iw, ih) = (f64::from(img_w), f64::from(img_h));
    let (x0, y0) = (f64::from(c.x), f64::from(c.y));
    let (x1, y1) = (f64::from(c.right()), f64::from(c.bottom()));
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    cr.rectangle(0.0, 0.0, iw, y0);
    cr.rectangle(0.0, y1, iw, ih - y1);
    cr.rectangle(0.0, y0, x0, f64::from(c.h));
    cr.rectangle(x1, y0, iw - x1, f64::from(c.h));
    let _ = cr.fill();

    cr.set_source_rgba(
        0x88 as f64 / 255.0,
        0xc0 as f64 / 255.0,
        0xd0 as f64 / 255.0,
        0.95,
    );
    cr.set_line_width(2.0);
    cr.rectangle(x0, y0, f64::from(c.w), f64::from(c.h));
    let _ = cr.stroke();
}

pub struct Annotator {
    app: gtk::Application,
    windows: RefCell<HashMap<u64, gtk::ApplicationWindow>>,
}

impl Annotator {
    pub fn new(app: &gtk::Application) -> Rc<Annotator> {
        Rc::new(Annotator {
            app: app.clone(),
            windows: RefCell::new(HashMap::new()),
        })
    }

    pub fn has_any(&self) -> bool {
        !self.windows.borrow().is_empty()
    }

    pub fn close_all(&self) {
        let wins: Vec<_> = self.windows.borrow_mut().drain().map(|(_, w)| w).collect();
        for w in wins {
            w.destroy();
        }
    }

    fn forget(&self, shot_id: u64) {
        self.windows.borrow_mut().remove(&shot_id);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open(
        self: &Rc<Self>,
        shot_id: u64,
        shot_path: PathBuf,
        cfg: &Config,
        errors: &Errors,
        toasts: &Toasts,
        editing: &Arc<AtomicUsize>,
    ) -> Result<(), String> {
        if let Some(existing) = self.windows.borrow().get(&shot_id) {
            existing.present();
            return Ok(());
        }
        let open_mtime = std::fs::metadata(&shot_path)
            .and_then(|m| m.modified())
            .ok();
        let base =
            frame::load_png_over(&shot_path, [255, 255, 255]).map_err(|e| format!("{e:#}"))?;
        if base.width == 0 || base.height == 0 {
            return Err("shot has empty dimensions".into());
        }
        let surface = image_surface(&base)?;
        let ink = lineside_core::colour::parse(&cfg.marks.color).unwrap_or(mark::INK);
        let has_external = act::editor(cfg, &shot_path).is_some();
        let cfg_clone = cfg.clone();

        let (mon_w, mon_h) = gdk::Display::default()
            .and_then(|d| d.monitors().item(0))
            .and_then(|o| o.downcast::<gdk::Monitor>().ok())
            .map(|m| {
                let g = m.geometry();
                (g.width(), g.height())
            })
            .unwrap_or((1280, 800));
        let win_w = ((base.width as i32) + 48).clamp(620, (mon_w * 9 / 10).max(620));
        let win_h = ((base.height as i32) + 128).clamp(420, (mon_h * 9 / 10).max(420));

        let win = gtk::ApplicationWindow::new(&self.app);
        win.set_title(Some(&format!("Lineside - Edit #{shot_id}")));
        win.set_default_size(win_w, win_h);
        win.add_css_class("drawer");
        win.add_css_class("lineside-annotate");

        editing.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let win_guard = Rc::new(RefCell::new(Some(EditGuard(editing.clone()))));

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("annotate-shell");

        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        toolbar.add_css_class("annotate-bar");
        toolbar.add_css_class("actions");

        let tool_btns: Vec<(ActiveTool, gtk::Button)> = ActiveTool::ALL
            .into_iter()
            .map(|(tool, label, tip, _)| {
                let btn = gtk::Button::with_label(label);
                btn.set_focus_on_click(false);
                describe(&btn, tip);
                toolbar.append(&btn);
                (tool, btn)
            })
            .collect();

        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        toolbar.append(&spacer);

        let undo_btn = gtk::Button::with_label("Undo");
        undo_btn.set_focus_on_click(false);
        describe(&undo_btn, "Undo last mark or crop (Ctrl+Z)");
        toolbar.append(&undo_btn);

        let ext_btn = gtk::Button::with_label("External");
        ext_btn.set_focus_on_click(false);
        ext_btn.set_visible(has_external);
        ext_btn.set_sensitive(has_external);
        describe(&ext_btn, "Open in external editor (Shift+E)");
        toolbar.append(&ext_btn);

        let cancel_btn = gtk::Button::with_label("Cancel");
        cancel_btn.set_focus_on_click(false);
        describe(&cancel_btn, "Discard edits and close (Esc)");
        toolbar.append(&cancel_btn);

        let save_btn = gtk::Button::with_label("Save & Copy");
        save_btn.add_css_class("primary");
        save_btn.set_focus_on_click(false);
        describe(
            &save_btn,
            "Save over shot and copy outgoing copy (Enter / Ctrl+S)",
        );
        toolbar.append(&save_btn);

        let err_label = gtk::Label::new(None);
        err_label.add_css_class("annotate-error");
        err_label.set_xalign(0.0);
        err_label.set_visible(false);
        err_label.set_wrap(true);

        let area = gtk::DrawingArea::new();
        area.add_css_class("annotate-canvas");
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_cursor_from_name(Some("crosshair"));

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        footer.add_css_class("footer");
        let dims = gtk::Label::new(Some(&format!("{}x{}", base.width, base.height)));
        dims.add_css_class("dim");
        let hints = gtk::Label::new(Some(
            "a/b/c/d/r/x tool  Ctrl+Z undo  Enter/Ctrl+S save & copy  Esc cancel",
        ));
        hints.set_hexpand(true);
        hints.set_xalign(1.0);
        hints.set_ellipsize(gtk::pango::EllipsizeMode::End);
        footer.append(&dims);
        footer.append(&hints);

        root.append(&toolbar);
        root.append(&err_label);
        root.append(&area);
        root.append(&footer);
        win.set_child(Some(&root));

        let state = Rc::new(RefCell::new(EditorState::new(open_mtime)));
        let base_rc = Rc::new(base);
        let surf_rc = Rc::new(surface);
        let tool_btns_rc = Rc::new(tool_btns);

        let sync_ui = {
            let state = state.clone();
            let tool_btns: Vec<(ActiveTool, glib::WeakRef<gtk::Button>)> = tool_btns_rc
                .iter()
                .map(|(t, b)| (*t, b.downgrade()))
                .collect();
            let dims = dims.downgrade();
            let base = base_rc.clone();
            let undo_btn = undo_btn.downgrade();
            let save_btn = save_btn.downgrade();
            let ext_btn = ext_btn.downgrade();
            let cancel_btn = cancel_btn.downgrade();
            let area = area.downgrade();
            Rc::new(move || {
                let st = state.borrow();
                let locked = st.saving || st.saved_edits;
                for (t, btn_w) in &tool_btns {
                    if let Some(btn) = btn_w.upgrade() {
                        set_class(&btn, "active", *t == st.tool);
                        btn.set_sensitive(!locked);
                    }
                }
                if let Some(undo_btn) = undo_btn.upgrade() {
                    undo_btn.set_sensitive(!locked && !st.history.is_empty());
                }
                if let Some(save_btn) = save_btn.upgrade() {
                    save_btn.set_sensitive(!st.saving);
                    save_btn.set_label(if st.saved_edits {
                        "Retry Copy"
                    } else {
                        "Save & Copy"
                    });
                }
                if let Some(ext_btn) = ext_btn.upgrade() {
                    ext_btn.set_sensitive(!locked && has_external);
                }
                if let Some(cancel_btn) = cancel_btn.upgrade() {
                    cancel_btn.set_sensitive(!st.saving);
                }
                if let Some(dims) = dims.upgrade() {
                    let crop_shown = st.preview_crop().or(st.crop);
                    if let Some(c) = crop_shown {
                        let bounds = Rect::new(0, 0, base.width as i32, base.height as i32);
                        let clipped = c.intersect(&bounds);
                        dims.set_text(&format!(
                            "{}x{} -> {}x{}",
                            base.width, base.height, clipped.w, clipped.h
                        ));
                    } else {
                        dims.set_text(&format!("{}x{}", base.width, base.height));
                    }
                }
                if let Some(area) = area.upgrade() {
                    area.queue_draw();
                }
            })
        };
        sync_ui();

        for (tool, btn) in tool_btns_rc.iter() {
            let tool = *tool;
            let state = state.clone();
            let sync_ui = sync_ui.clone();
            btn.connect_clicked(move |_| {
                let mut st = state.borrow_mut();
                if st.saving || st.saved_edits {
                    return;
                }
                st.tool = tool;
                drop(st);
                sync_ui();
            });
        }

        let do_undo = {
            let state = state.clone();
            let sync_ui = sync_ui.clone();
            Rc::new(move || {
                let changed = {
                    let mut st = state.borrow_mut();
                    if st.saving || st.saved_edits {
                        false
                    } else {
                        st.undo()
                    }
                };
                if changed {
                    sync_ui();
                }
            })
        };
        {
            let do_undo = do_undo.clone();
            undo_btn.connect_clicked(move |_| do_undo());
        }

        let cleanup = {
            let me = Rc::downgrade(self);
            let guard = win_guard.clone();
            Rc::new(move || {
                if guard.borrow_mut().take().is_some()
                    && let Some(a) = me.upgrade()
                {
                    a.forget(shot_id);
                }
            })
        };

        let close_win = {
            let win_weak = win.downgrade();
            let cleanup = cleanup.clone();
            Rc::new(move || {
                cleanup();
                if let Some(w) = win_weak.upgrade() {
                    w.destroy();
                }
            })
        };

        let do_cancel = {
            let state = state.clone();
            let close_win = close_win.clone();
            Rc::new(move || {
                if state.borrow().saving {
                    return;
                }
                close_win();
            })
        };
        {
            let do_cancel = do_cancel.clone();
            cancel_btn.connect_clicked(move |_| do_cancel());
        }

        let do_external = {
            let state = state.clone();
            let err_label = err_label.downgrade();
            let errors = errors.clone();
            let cfg_clone = cfg_clone.clone();
            let editing = editing.clone();
            let shot_path = shot_path.clone();
            let do_cancel = do_cancel.clone();
            Rc::new(move || {
                let (saving, saved_edits, dirty) = {
                    let st = state.borrow();
                    (st.saving, st.saved_edits, !st.history.is_empty())
                };
                if saving || saved_edits {
                    return;
                }
                if dirty {
                    if let Some(err_label) = err_label.upgrade() {
                        err_label.set_text("Save or undo edits before opening an external editor");
                        err_label.set_visible(true);
                    }
                    return;
                }
                if act::editor(&cfg_clone, &shot_path).is_some() {
                    act::edit(&errors, &cfg_clone, &editing, shot_id, &shot_path);
                    do_cancel();
                }
            })
        };
        {
            let do_external = do_external.clone();
            ext_btn.connect_clicked(move |_| do_external());
        }

        let do_save = {
            let state = state.clone();
            let sync_ui = sync_ui.clone();
            let err_label = err_label.downgrade();
            let shot_path = shot_path.clone();
            let toasts = toasts.clone();
            let editing = editing.clone();
            let close_win = close_win.clone();
            Rc::new(move || {
                let (
                    marks,
                    crop,
                    expected_mtime,
                    open_mtime_ms,
                    already_saved,
                    previously_wrote,
                    previously_crop,
                    previously_base_size,
                ) = {
                    let mut st = state.borrow_mut();
                    if st.saving {
                        return;
                    }
                    st.saving = true;
                    (
                        st.marks.clone(),
                        st.crop,
                        st.open_mtime,
                        st.open_mtime_ms,
                        st.saved_edits,
                        st.did_write,
                        st.written_crop,
                        st.written_base_size,
                    )
                };
                if let Some(err_label) = err_label.upgrade() {
                    err_label.set_visible(false);
                }
                sync_ui();

                enum SaveOutcome {
                    Copied,
                    SavedNotCopied {
                        msg: String,
                        wrote: bool,
                        crop: Option<Rect>,
                        base_size: Option<(u32, u32)>,
                    },
                    Failed(String),
                }

                let (tx, rx) = async_channel::bounded::<SaveOutcome>(1);
                let shot_path = shot_path.clone();
                let toasts = toasts.clone();
                let has_edits = !marks.is_empty() || crop.is_some();
                editing.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let save_guard = EditGuard(editing.clone());
                std::thread::spawn(move || {
                    let _guard = save_guard;
                    let write_now = !already_saved && has_edits;
                    let mut crop_for_req = previously_crop;
                    let mut base_size_for_req = previously_base_size;
                    if write_now {
                        let save_res = (|| -> Result<(Option<Rect>, (u32, u32)), String> {
                            let cur_mtime = std::fs::metadata(&shot_path)
                                .and_then(|m| m.modified())
                                .ok();
                            if expected_mtime.is_some() && cur_mtime != expected_mtime {
                                return Err(
                                    "shot changed on disk since opened; close and reopen to edit"
                                        .into(),
                                );
                            }
                            let full = frame::load_png_over(&shot_path, [255, 255, 255])
                                .map_err(|e| format!("{e:#}"))?;
                            let base_sz = (full.width, full.height);
                            let applied_crop = crop
                                .map(|r| {
                                    r.intersect(&Rect::new(
                                        0,
                                        0,
                                        full.width as i32,
                                        full.height as i32,
                                    ))
                                })
                                .filter(|r| !r.is_empty());
                            let edited =
                                mark::apply_edits(&full, applied_crop.as_ref(), &marks, ink, 1.0);
                            frame::save_png_if_mtime(&edited, &shot_path, expected_mtime)
                                .map_err(|e| format!("{e:#}"))?;
                            Ok((applied_crop, base_sz))
                        })();
                        match save_res {
                            Ok((applied_crop, base_sz)) => {
                                crop_for_req = applied_crop;
                                base_size_for_req = Some(base_sz);
                            }
                            Err(e) => {
                                let _ = tx.send_blocking(SaveOutcome::Failed(e));
                                return;
                            }
                        }
                    }
                    let wrote = previously_wrote || write_now;
                    let outgoing_res = if wrote {
                        act::outgoing_edited(
                            shot_id,
                            crop_for_req,
                            base_size_for_req,
                            open_mtime_ms,
                        )
                    } else {
                        act::outgoing(shot_id)
                    };
                    match outgoing_res {
                        Ok((out_path, redacted)) => match act::copy_image_res(&out_path) {
                            Ok(()) => {
                                let verb = if wrote { "Saved & copied" } else { "Copied" };
                                let msg = if redacted > 0 {
                                    format!("{verb} #{shot_id} (redacted {redacted})")
                                } else {
                                    format!("{verb} #{shot_id}")
                                };
                                let _ = toasts.send_blocking(msg);
                                let _ = tx.send_blocking(SaveOutcome::Copied);
                            }
                            Err(e) => {
                                let _ = tx.send_blocking(SaveOutcome::SavedNotCopied {
                                    msg: e,
                                    wrote,
                                    crop: crop_for_req,
                                    base_size: base_size_for_req,
                                });
                            }
                        },
                        Err(e) => {
                            let _ = tx.send_blocking(SaveOutcome::SavedNotCopied {
                                msg: e,
                                wrote,
                                crop: crop_for_req,
                                base_size: base_size_for_req,
                            });
                        }
                    }
                });

                let state = state.clone();
                let sync_ui = sync_ui.clone();
                let err_label = err_label.clone();
                let close_win = close_win.clone();
                glib::spawn_future_local(async move {
                    match rx.recv().await {
                        Ok(SaveOutcome::Copied) => {
                            state.borrow_mut().saving = false;
                            close_win();
                        }
                        Ok(SaveOutcome::SavedNotCopied {
                            msg,
                            wrote,
                            crop,
                            base_size,
                        }) => {
                            let mut st = state.borrow_mut();
                            st.saving = false;
                            st.did_write = wrote;
                            st.saved_edits = wrote;
                            st.written_crop = crop;
                            st.written_base_size = base_size;
                            drop(st);
                            if let Some(err_label) = err_label.upgrade() {
                                let prefix = if wrote {
                                    "Saved, but not copied"
                                } else {
                                    "Not copied"
                                };
                                err_label.set_text(&format!("{prefix}: {msg}"));
                                err_label.set_visible(true);
                            }
                            sync_ui();
                        }
                        Ok(SaveOutcome::Failed(e)) => {
                            state.borrow_mut().saving = false;
                            if let Some(err_label) = err_label.upgrade() {
                                err_label.set_text(&format!("Save failed: {e}"));
                                err_label.set_visible(true);
                            }
                            sync_ui();
                        }
                        Err(_) => {
                            state.borrow_mut().saving = false;
                            if let Some(err_label) = err_label.upgrade() {
                                err_label.set_text("Save failed: worker exited unexpectedly");
                                err_label.set_visible(true);
                            }
                            sync_ui();
                        }
                    }
                });
            })
        };
        {
            let do_save = do_save.clone();
            save_btn.connect_clicked(move |_| do_save());
        }

        // Drawing callback.
        {
            let state = state.clone();
            let base = base_rc.clone();
            let surf = surf_rc.clone();
            area.set_draw_func(move |_, cr, width, height| {
                cr.set_source_rgb(
                    0x1e as f64 / 255.0,
                    0x20 as f64 / 255.0,
                    0x24 as f64 / 255.0,
                );
                let _ = cr.paint();

                let fit = compute_fit(f64::from(width), f64::from(height), base.width, base.height);
                let _ = cr.save();
                cr.translate(fit.ox, fit.oy);
                cr.scale(fit.scale, fit.scale);
                cr.rectangle(0.0, 0.0, f64::from(base.width), f64::from(base.height));
                cr.clip();

                let _ = cr.set_source_surface(&*surf, 0.0, 0.0);
                let _ = cr.paint();

                let st = state.borrow();
                for m in &st.marks {
                    draw_mark_cairo(cr, m, &base, ink, false);
                }
                if let Some(preview) = st.preview_mark() {
                    draw_mark_cairo(cr, &preview, &base, ink, true);
                }
                if let Some(c) = st.preview_crop().or(st.crop) {
                    draw_crop_overlay(cr, base.width, base.height, c);
                }
                let _ = cr.restore();

                cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
                cr.set_line_width(1.0);
                cr.rectangle(fit.ox - 0.5, fit.oy - 0.5, fit.sw + 1.0, fit.sh + 1.0);
                let _ = cr.stroke();
            });
        }

        // Pointer drag controller.
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        {
            let state = state.clone();
            let base = base_rc.clone();
            let area = area.downgrade();
            let sync_ui = sync_ui.clone();
            drag.connect_drag_begin(move |_, x, y| {
                let Some(area) = area.upgrade() else {
                    return;
                };
                let mut st = state.borrow_mut();
                if st.saving || st.saved_edits {
                    return;
                }
                let fit = compute_fit(
                    f64::from(area.width()),
                    f64::from(area.height()),
                    base.width,
                    base.height,
                );
                let p = to_image_px(fit, x, y, base.width, base.height);
                st.drag_start = Some(p);
                st.drag_now = Some(p);
                st.drag_points.clear();
                if st.tool == ActiveTool::Draw {
                    st.drag_points.push(p);
                }
                drop(st);
                sync_ui();
            });
        }
        {
            let state = state.clone();
            let base = base_rc.clone();
            let area = area.downgrade();
            let sync_ui = sync_ui.clone();
            drag.connect_drag_update(move |g, dx, dy| {
                let Some(area) = area.upgrade() else {
                    return;
                };
                let Some((sx, sy)) = g.start_point() else {
                    return;
                };
                let mut st = state.borrow_mut();
                if st.saving || st.saved_edits || st.drag_start.is_none() {
                    return;
                }
                let fit = compute_fit(
                    f64::from(area.width()),
                    f64::from(area.height()),
                    base.width,
                    base.height,
                );
                let p = to_image_px(fit, sx + dx, sy + dy, base.width, base.height);
                st.drag_now = Some(p);
                if st.tool == ActiveTool::Draw
                    && st
                        .drag_points
                        .last()
                        .is_none_or(|l| (l.0 - p.0).abs().max((l.1 - p.1).abs()) >= 3)
                {
                    st.drag_points.push(p);
                }
                drop(st);
                sync_ui();
            });
        }
        {
            let state = state.clone();
            let base = base_rc.clone();
            let area = area.downgrade();
            let sync_ui = sync_ui.clone();
            drag.connect_drag_end(move |g, dx, dy| {
                let mut st = state.borrow_mut();
                let Some(start) = st.drag_start.take() else {
                    return;
                };
                let end = area
                    .upgrade()
                    .zip(g.start_point())
                    .map(|(area, (sx, sy))| {
                        let fit = compute_fit(
                            f64::from(area.width()),
                            f64::from(area.height()),
                            base.width,
                            base.height,
                        );
                        to_image_px(fit, sx + dx, sy + dy, base.width, base.height)
                    })
                    .or(st.drag_now)
                    .unwrap_or(start);
                st.drag_now = None;
                let dist = (end.0 - start.0).abs().max((end.1 - start.1).abs());
                let points = std::mem::take(&mut st.drag_points);
                if st.saving || st.saved_edits {
                    return;
                }
                match st.tool {
                    ActiveTool::Arrow if dist >= 4 => {
                        st.marks.push(Mark::Arrow {
                            from: start,
                            to: end,
                        });
                        st.history.push(HistoryEntry::Mark);
                    }
                    ActiveTool::Box if dist >= 4 => {
                        st.marks.push(Mark::rect_box(start, end));
                        st.history.push(HistoryEntry::Mark);
                    }
                    ActiveTool::Circle if dist >= 4 => {
                        st.marks.push(Mark::circle(start, end));
                        st.history.push(HistoryEntry::Mark);
                    }
                    ActiveTool::Redact if dist >= 4 => {
                        st.marks.push(Mark::redact(start, end));
                        st.history.push(HistoryEntry::Mark);
                    }
                    ActiveTool::Draw if points.len() >= 2 => {
                        let mut pts = points;
                        if pts.last() != Some(&end) {
                            pts.push(end);
                        }
                        st.marks.push(Mark::Draw(pts));
                        st.history.push(HistoryEntry::Mark);
                    }
                    ActiveTool::Crop if dist >= 4 => {
                        let prev = st.crop;
                        st.crop = Some(Rect::from_corners(start, end));
                        st.history.push(HistoryEntry::Crop(prev));
                    }
                    _ => {}
                }
                drop(st);
                sync_ui();
            });
        }
        area.add_controller(drag);

        // Keyboard controller runs in Capture phase so Enter triggers Save & Copy
        // instead of clicking whichever toolbar button GTK focused initially.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let state = state.clone();
            let sync_ui = sync_ui.clone();
            let do_undo = do_undo.clone();
            let do_save = do_save.clone();
            let do_cancel = do_cancel.clone();
            let do_external = do_external.clone();
            keys.connect_key_pressed(move |_, key, _, mods| {
                let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
                let alt = mods.contains(gdk::ModifierType::ALT_MASK);
                let super_mod = mods.contains(gdk::ModifierType::SUPER_MASK);
                if ctrl && matches!(key, gdk::Key::z | gdk::Key::Z) {
                    do_undo();
                    return glib::Propagation::Stop;
                }
                if ctrl && matches!(key, gdk::Key::s | gdk::Key::S) {
                    do_save();
                    return glib::Propagation::Stop;
                }
                if shift && !ctrl && !alt && matches!(key, gdk::Key::E | gdk::Key::e) {
                    if has_external {
                        do_external();
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
                if matches!(key, gdk::Key::Escape) {
                    if !state.borrow().saving {
                        do_cancel();
                    }
                    return glib::Propagation::Stop;
                }
                if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) {
                    do_save();
                    return glib::Propagation::Stop;
                }
                if !ctrl
                    && !alt
                    && !super_mod
                    && let Some(c) = key.to_unicode().map(|c| c.to_ascii_lowercase())
                    && let Some((tool, _, _, _)) = ActiveTool::ALL.iter().find(|t| t.3 == c)
                {
                    let mut st = state.borrow_mut();
                    if !st.saving && !st.saved_edits {
                        st.tool = *tool;
                        drop(st);
                        sync_ui();
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        win.add_controller(keys);

        {
            let state = state.clone();
            let cleanup = cleanup.clone();
            win.connect_close_request(move |_| {
                if state.borrow().saving {
                    return glib::Propagation::Stop;
                }
                cleanup();
                glib::Propagation::Proceed
            });
        }
        {
            let cleanup = cleanup.clone();
            win.connect_destroy(move |_| {
                cleanup();
            });
        }

        win.present();
        self.windows.borrow_mut().insert(shot_id, win);
        Ok(())
    }
}
