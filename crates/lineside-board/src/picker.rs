//! The picker: one layer-shell window over each monitor, drawing the frozen
//! desk (or nothing, on the live screen) with the selection, a loupe and
//! the pointer's coordinates, then the marks drawn on what was picked. The
//! rules of what a click or key does are
//! `lineside_core::pick`'s; this file only turns GTK events into its inputs
//! and draws its state.

use crate::act::send;
use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use lineside_core::geom::{Monitor, Rect};
use lineside_core::mark::{self, Mark, Tool};
use lineside_core::pick::{Input, Mode, Outcome, Picker as Rules};
use lineside_core::protocol::{PickSpec, Request};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The frozen desk: grim's PPM, uploaded once, cut per monitor.
struct Frozen {
    bytes: glib::Bytes,
    width: u32,
    height: u32,
    at: usize,
    origin: (i32, i32),
    scale: f64,
}

impl Frozen {
    fn load(path: &str, bounds: Rect) -> Option<Frozen> {
        let data = std::fs::read(path).ok()?;
        let (width, height, at) = lineside_core::frame::ppm_header(&data).ok()?;
        if data.len() < at + (width * height * 3) as usize {
            return None;
        }
        Some(Frozen {
            bytes: glib::Bytes::from_owned(data),
            width,
            height,
            at,
            origin: (bounds.x, bounds.y),
            scale: width as f64 / bounds.w.max(1) as f64,
        })
    }

    /// The part a monitor shows, as a texture straight from the bytes.
    fn texture(&self, m: &Monitor) -> Option<gdk::MemoryTexture> {
        let px = ((m.rect.x - self.origin.0) as f64 * self.scale).round() as i64;
        let py = ((m.rect.y - self.origin.1) as f64 * self.scale).round() as i64;
        let pw = (m.rect.w as f64 * self.scale).round() as i64;
        let ph = (m.rect.h as f64 * self.scale).round() as i64;
        if px < 0 || py < 0 || px + pw > self.width as i64 || py + ph > self.height as i64 {
            return None;
        }
        let stride = self.width as usize * 3;
        let start = self.at + py as usize * stride + px as usize * 3;
        let slice = glib::Bytes::from_bytes(&self.bytes, start..self.bytes.len());
        Some(gdk::MemoryTexture::new(
            pw as i32,
            ph as i32,
            gdk::MemoryFormat::R8g8b8,
            &slice,
            stride,
        ))
    }

    fn pixel(&self, x: i32, y: i32) -> Option<(u8, u8, u8)> {
        let px = ((x - self.origin.0) as f64 * self.scale).floor() as i64;
        let py = ((y - self.origin.1) as f64 * self.scale).floor() as i64;
        if px < 0 || py < 0 || px >= self.width as i64 || py >= self.height as i64 {
            return None;
        }
        let i = self.at + (py as usize * self.width as usize + px as usize) * 3;
        let b = &self.bytes[i..i + 3];
        Some((b[0], b[1], b[2]))
    }
}

struct Active {
    id: u64,
    rules: Rules,
    windows: Vec<gtk::ApplicationWindow>,
    areas: Vec<gtk::DrawingArea>,
    banners: Vec<gtk::Label>,
    frozen: Option<Frozen>,
    prompt: Option<String>,
    /// The colour marks are drawn in.
    ink: (u8, u8, u8),
}

pub struct Picker {
    app: gtk::Application,
    errors: async_channel::Sender<String>,
    active: RefCell<Option<Active>>,
    /// The key held down, so its repeats are not presses: a letter held a
    /// moment would arm and disarm the pen.
    down: Cell<Option<u32>>,
}

const FROST: (f64, f64, f64) = (
    0x88 as f64 / 255.0,
    0xc0 as f64 / 255.0,
    0xd0 as f64 / 255.0,
);
const AMBER: (f64, f64, f64) = (
    0xeb as f64 / 255.0,
    0xcb as f64 / 255.0,
    0x8b as f64 / 255.0,
);
/// Pixels each way around the pointer the loupe shows, and how big each is.
const LOUPE_REACH: i32 = 7;
const LOUPE_ZOOM: f64 = 9.0;

impl Picker {
    pub fn new(app: &gtk::Application, errors: async_channel::Sender<String>) -> Rc<Picker> {
        Rc::new(Picker {
            app: app.clone(),
            errors,
            active: RefCell::new(None),
            down: Cell::new(None),
        })
    }

    pub fn is_open(&self) -> bool {
        self.active.borrow().is_some()
    }

    /// Opens the picker for a pick, closing any other first.
    pub fn open(self: &Rc<Self>, spec: PickSpec) {
        self.close_windows();
        let frozen = spec
            .frame
            .as_deref()
            .and_then(|f| Frozen::load(f, spec.desk.bounds()));
        if spec.frame.is_some() && frozen.is_none() {
            let _ = self.errors.send_blocking(
                "the frozen screen could not be read; picking on the live one".into(),
            );
        }
        let rules = Rules::new(spec.desk.clone(), spec.mode, &spec.modes)
            .with_pen(spec.pen.is_some() && frozen.is_some());
        let ink = spec
            .pen
            .as_deref()
            .and_then(lineside_core::colour::parse)
            .unwrap_or(mark::INK);
        let mut windows = vec![];
        let mut areas = vec![];
        let mut banners = vec![];
        for m in &spec.desk.monitors {
            let Some(gm) = bar_anchor::drawer::find_monitor(&m.name) else {
                continue;
            };
            let (win, area, banner) = self.window(m, &gm, frozen.as_ref());
            windows.push(win);
            areas.push(area);
            banners.push(banner);
        }
        if windows.is_empty() {
            send(
                &self.errors,
                Request::Picked {
                    id: spec.id,
                    selection: None,
                },
            );
            let _ = self
                .errors
                .send_blocking("no monitor to pick on: GTK and Hyprland disagree".into());
            return;
        }
        *self.active.borrow_mut() = Some(Active {
            id: spec.id,
            rules,
            windows: windows.clone(),
            areas,
            banners,
            frozen,
            prompt: spec.prompt,
            ink,
        });
        self.down.set(None);
        self.update_banners();
        for w in &windows {
            w.present();
        }
    }

    /// The daemon ended the pick (its answer came another way, or it gave
    /// up): the windows go, nothing is sent.
    pub fn end(&self, id: u64) {
        if self.active.borrow().as_ref().is_some_and(|a| a.id == id) {
            self.close_windows();
        }
    }

    /// Closes whatever pick is open, sending nothing (the daemon is gone).
    pub fn end_any(&self) {
        self.close_windows();
    }

    fn close_windows(&self) {
        if let Some(a) = self.active.borrow_mut().take() {
            for w in a.windows {
                w.destroy();
            }
        }
    }

    fn window(
        self: &Rc<Self>,
        m: &Monitor,
        gm: &gdk::Monitor,
        frozen: Option<&Frozen>,
    ) -> (gtk::ApplicationWindow, gtk::DrawingArea, gtk::Label) {
        let win = gtk::ApplicationWindow::new(&self.app);
        win.set_decorated(false);
        win.set_title(Some("Lineside picker"));
        win.add_css_class("lineside-picker");
        win.init_layer_shell();
        win.set_layer(Layer::Overlay);
        win.set_namespace(Some("lineside-picker"));
        win.set_monitor(Some(gm));
        for e in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            win.set_anchor(e, true);
        }
        win.set_exclusive_zone(-1);
        win.set_keyboard_mode(KeyboardMode::Exclusive);
        win.set_cursor_from_name(Some("crosshair"));

        let overlay = gtk::Overlay::new();
        if let Some(tex) = frozen.and_then(|f| f.texture(m)) {
            let pic = gtk::Picture::for_paintable(&tex);
            pic.set_content_fit(gtk::ContentFit::Fill);
            pic.set_can_shrink(true);
            overlay.set_child(Some(&pic));
        } else {
            overlay.set_child(Some(&gtk::Box::new(gtk::Orientation::Vertical, 0)));
        }
        let area = gtk::DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        let w = Rc::downgrade(self);
        let origin = (m.rect.x, m.rect.y);
        area.set_draw_func(move |_, cr, width, height| {
            if let Some(p) = w.upgrade() {
                p.draw(cr, origin, width, height);
            }
        });
        overlay.add_overlay(&area);
        let banner = gtk::Label::new(None);
        banner.add_css_class("banner");
        banner.set_halign(gtk::Align::Center);
        banner.set_valign(gtk::Align::Start);
        banner.set_margin_top(18);
        banner.set_use_markup(true);
        banner.set_can_target(false);
        overlay.add_overlay(&banner);
        win.set_child(Some(&overlay));

        let motion = gtk::EventControllerMotion::new();
        let w = Rc::downgrade(self);
        motion.connect_motion(move |c, x, y| {
            if let Some(p) = w.upgrade() {
                p.shift(c.current_event_state());
                p.input(Input::Motion(origin.0 + x as i32, origin.1 + y as i32));
            }
        });
        win.add_controller(motion);

        let click = gtk::GestureClick::new();
        click.set_button(0);
        let w = Rc::downgrade(self);
        click.connect_pressed(move |g, _, x, y| {
            let Some(p) = w.upgrade() else { return };
            let (x, y) = (origin.0 + x as i32, origin.1 + y as i32);
            p.shift(g.current_event_state());
            match g.current_button() {
                1 => p.input(Input::Press(x, y)),
                3 => p.input(Input::Back),
                _ => {}
            }
        });
        let w = Rc::downgrade(self);
        click.connect_released(move |g, _, x, y| {
            let Some(p) = w.upgrade() else { return };
            if g.current_button() == 1 {
                p.input(Input::Release(origin.0 + x as i32, origin.1 + y as i32));
            }
        });
        win.add_controller(click);

        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, code, mods| {
            let Some(p) = w.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if p.down.replace(Some(code)) == Some(code) {
                return glib::Propagation::Stop;
            }
            let input = match key {
                gdk::Key::Shift_L | gdk::Key::Shift_R => Input::Snap(true),
                gdk::Key::Escape => Input::Cancel,
                gdk::Key::Tab | gdk::Key::ISO_Left_Tab => Input::NextMode(
                    key == gdk::Key::ISO_Left_Tab || mods.contains(gdk::ModifierType::SHIFT_MASK),
                ),
                gdk::Key::space => Input::SnapWindow,
                gdk::Key::Return | gdk::Key::KP_Enter => Input::Enter,
                gdk::Key::BackSpace => Input::Back,
                k => {
                    let c = k.to_unicode();
                    let digit = c.and_then(|c| c.to_digit(10));
                    match (digit, c.and_then(Tool::from_key)) {
                        (Some(n), _) => Input::Number(n as usize),
                        (_, Some(tool)) => Input::Tool(tool),
                        _ => return glib::Propagation::Proceed,
                    }
                }
            };
            p.input(input);
            glib::Propagation::Stop
        });
        let w = Rc::downgrade(self);
        keys.connect_key_released(move |_, key, code, _| {
            let Some(p) = w.upgrade() else { return };
            if p.down.get() == Some(code) {
                p.down.set(None);
            }
            if matches!(key, gdk::Key::Shift_L | gdk::Key::Shift_R) {
                p.input(Input::Snap(false));
            }
        });
        win.add_controller(keys);
        (win, area, banner)
    }

    /// Follows Shift from a pointer event's modifiers, for a Shift pressed
    /// before the picker had the keyboard.
    fn shift(self: &Rc<Self>, mods: gdk::ModifierType) {
        let on = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let now = self.active.borrow().as_ref().map(|a| a.rules.snapping());
        if now.is_some_and(|s| s != on) {
            self.input(Input::Snap(on));
        }
    }

    fn input(self: &Rc<Self>, i: Input) {
        let (outcome, changed) = {
            let mut guard = self.active.borrow_mut();
            let Some(a) = guard.as_mut() else { return };
            let shown = |r: &Rules| (r.mode(), r.tool(), r.marking().is_some(), r.snapping());
            let before = shown(&a.rules);
            let o = a.rules.input(i);
            (o, shown(&a.rules) != before)
        };
        if changed {
            self.update_banners();
        }
        self.after(outcome);
    }

    fn after(self: &Rc<Self>, o: Outcome) {
        let selection = match o {
            Outcome::Pending => {
                self.redraw();
                return;
            }
            Outcome::Done(sel) => Some(*sel),
            Outcome::Cancelled => None,
        };
        let Some(id) = self.active.borrow().as_ref().map(|a| a.id) else {
            return;
        };
        self.close_windows();
        send(&self.errors, Request::Picked { id, selection });
    }

    fn redraw(&self) {
        if let Some(a) = self.active.borrow().as_ref() {
            for area in &a.areas {
                area.queue_draw();
            }
        }
    }

    fn update_banners(&self) {
        let a = self.active.borrow();
        let Some(a) = a.as_ref() else { return };
        let mut text = String::new();
        if let Some(p) = &a.prompt {
            text.push_str(&format!(
                "<span foreground=\"#ebcb8b\">{}</span>\n",
                glib::markup_escape_text(p)
            ));
        }
        let (names, hint) = banner(&a.rules, a.ink);
        text.push_str(&format!(
            "{names}\n<span size=\"small\" foreground=\"#9ea6b2\">{hint}</span>"
        ));
        for b in &a.banners {
            b.set_markup(&text);
        }
    }

    fn draw(&self, cr: &cairo::Context, origin: (i32, i32), width: i32, height: i32) {
        let a = self.active.borrow();
        let Some(a) = a.as_ref() else { return };
        let here = Rect::new(origin.0, origin.1, width, height);
        let local = |r: &Rect| {
            (
                (r.x - origin.0) as f64,
                (r.y - origin.1) as f64,
                r.w as f64,
                r.h as f64,
            )
        };
        let hover = a.rules.hover();
        let marking = a.rules.marking().is_some();
        let dim = match (&a.frozen, marking) {
            (_, true) => 0.52,
            (Some(_), false) => 0.30,
            (None, false) => 0.12,
        };
        // Dim everything but what would be taken.
        cr.set_source_rgba(0.0, 0.0, 0.0, dim);
        cr.rectangle(0.0, 0.0, width as f64, height as f64);
        if let Some(h) = hover.filter(|_| a.rules.mode() != Mode::Colour) {
            let part = h.intersect(&here);
            if !part.is_empty() {
                let (x, y, w, hh) = local(&part);
                cr.rectangle(x, y, w, hh);
                cr.set_fill_rule(cairo::FillRule::EvenOdd);
            }
        }
        let _ = cr.fill();
        cr.set_fill_rule(cairo::FillRule::Winding);
        if let Some(h) = hover.filter(|_| a.rules.mode() != Mode::Colour) {
            let (x, y, w, hh) = local(&h);
            cr.set_source_rgba(FROST.0, FROST.1, FROST.2, 0.95);
            cr.set_line_width(2.0);
            cr.rectangle(x - 1.0, y - 1.0, w + 2.0, hh + 2.0);
            let _ = cr.stroke();
        }
        if let Some(sel) = a.rules.marking() {
            self.draw_marks(cr, a, &sel.rect, origin);
            return;
        }
        if let Some((fx, fy)) = a.rules.first_corner()
            && here.contains(fx, fy)
        {
            first_click(cr, ((fx - origin.0) as f64, (fy - origin.1) as f64));
        }
        let Some((px, py)) = a.rules.pointer() else {
            return;
        };
        if !here.contains(px, py) {
            return;
        }
        let (lx, ly) = ((px - origin.0) as f64, (py - origin.1) as f64);
        if matches!(a.rules.mode(), Mode::Region | Mode::Colour) {
            // Hairlines through the pointer, to line a corner up.
            cr.set_source_rgba(FROST.0, FROST.1, FROST.2, 0.45);
            cr.set_line_width(1.0);
            cr.move_to(0.0, ly + 0.5);
            cr.line_to(width as f64, ly + 0.5);
            cr.move_to(lx + 0.5, 0.0);
            cr.line_to(lx + 0.5, height as f64);
            let _ = cr.stroke();
        }
        // The loupe and the label sit below right of the pointer, flipped
        // near the edges.
        let loupe = a
            .frozen
            .as_ref()
            .filter(|_| matches!(a.rules.mode(), Mode::Region | Mode::Colour))
            .map(|f| (f, (LOUPE_REACH * 2 + 1) as f64 * LOUPE_ZOOM));
        let size = loupe.as_ref().map(|(_, s)| *s).unwrap_or(0.0);
        let label = self.label(a);
        cr.select_font_face(
            "monospace",
            cairo::FontSlant::Normal,
            cairo::FontWeight::Normal,
        );
        cr.set_font_size(13.0);
        let tw = label
            .iter()
            .filter_map(|l| cr.text_extents(l).ok())
            .map(|e| e.x_advance())
            .fold(0.0, f64::max);
        let box_w = size.max(tw + 16.0);
        let box_h = size + label.len() as f64 * 18.0 + 10.0;
        let mut bx = lx + 24.0;
        let mut by = ly + 24.0;
        if bx + box_w > width as f64 - 8.0 {
            bx = lx - 24.0 - box_w;
        }
        if by + box_h > height as f64 - 8.0 {
            by = ly - 24.0 - box_h;
        }
        cr.set_source_rgba(0.118, 0.125, 0.141, 0.94);
        rounded(cr, bx, by, box_w, box_h, 8.0);
        let _ = cr.fill();
        if let Some((f, s)) = loupe {
            self.draw_loupe(cr, f, (px, py), bx + (box_w - s) / 2.0, by);
        }
        cr.set_source_rgba(0.925, 0.933, 0.929, 1.0);
        for (i, l) in label.iter().enumerate() {
            // The last line, with a pen armed, is what comes after the pick.
            if i + 1 == label.len() && a.rules.tool().is_some() {
                let part = |v: u8| f64::from(v) / 255.0;
                cr.set_source_rgba(part(a.ink.0), part(a.ink.1), part(a.ink.2), 1.0);
            }
            cr.move_to(bx + 8.0, by + size + 18.0 + i as f64 * 18.0);
            let _ = cr.show_text(l);
        }
    }

    /// What is drawn on the selection so far, cut to it as the picture will
    /// be, and where the mark being placed began.
    fn draw_marks(&self, cr: &cairo::Context, a: &Active, sel: &Rect, origin: (i32, i32)) {
        let _ = cr.save();
        cr.translate(-origin.0 as f64, -origin.1 as f64);
        cr.rectangle(sel.x as f64, sel.y as f64, sel.w as f64, sel.h as f64);
        cr.clip();
        for m in a.rules.marks().iter().chain(a.rules.preview().iter()) {
            draw_mark(cr, m, a.ink);
        }
        if let Some((x, y)) = a.rules.placing().and_then(|p| p.points.first()) {
            first_click(cr, (*x as f64, *y as f64));
        }
        let _ = cr.restore();
    }

    fn draw_loupe(&self, cr: &cairo::Context, f: &Frozen, (px, py): (i32, i32), x: f64, y: f64) {
        let n = LOUPE_REACH * 2 + 1;
        let Ok(mut surf) = cairo::ImageSurface::create(cairo::Format::Rgb24, n, n) else {
            return;
        };
        let stride = surf.stride() as usize;
        {
            let Ok(mut data) = surf.data() else { return };
            for j in 0..n {
                for i in 0..n {
                    let (r, g, b) = f
                        .pixel(px - LOUPE_REACH + i, py - LOUPE_REACH + j)
                        .unwrap_or((0, 0, 0));
                    let o = j as usize * stride + i as usize * 4;
                    // Cairo's RGB24 is native-endian 0xXXRRGGBB.
                    let v = u32::from_ne_bytes([0, 0, 0, 0])
                        | (r as u32) << 16
                        | (g as u32) << 8
                        | b as u32;
                    data[o..o + 4].copy_from_slice(&v.to_ne_bytes());
                }
            }
        }
        let _ = cr.save();
        rounded(cr, x, y, n as f64 * LOUPE_ZOOM, n as f64 * LOUPE_ZOOM, 8.0);
        cr.clip();
        cr.translate(x, y);
        cr.scale(LOUPE_ZOOM, LOUPE_ZOOM);
        let _ = cr.set_source_surface(&surf, 0.0, 0.0);
        cr.source().set_filter(cairo::Filter::Nearest);
        let _ = cr.paint();
        let _ = cr.restore();
        // The pixel under the pointer.
        let c = LOUPE_REACH as f64 * LOUPE_ZOOM;
        cr.set_source_rgba(FROST.0, FROST.1, FROST.2, 1.0);
        cr.set_line_width(1.5);
        cr.rectangle(x + c, y + c, LOUPE_ZOOM, LOUPE_ZOOM);
        let _ = cr.stroke();
    }

    /// The lines under the loupe: where the pointer is and what a click
    /// would take.
    fn label(&self, a: &Active) -> Vec<String> {
        let Some((x, y)) = a.rules.pointer() else {
            return vec![];
        };
        let mut out = vec![format!("x {x} \u{b7} y {y}")];
        let then = a
            .rules
            .tool()
            .map(|t| format!("then {}", t.label().to_lowercase()));
        match a.rules.mode() {
            Mode::Region => match a.rules.hover() {
                Some(r) => out.push(format!("corner 2 of 2 \u{b7} {} \u{d7} {}", r.w, r.h)),
                None => out.push("corner 1 of 2".into()),
            },
            Mode::Window => match a.rules.hover_window() {
                Some(w) => {
                    let mut t = format!(
                        "{} \u{b7} {}",
                        lineside_core::model::short_app(&w.class),
                        w.title
                    );
                    if t.chars().count() > 42 {
                        t = t.chars().take(41).collect::<String>() + "\u{2026}";
                    }
                    out.push(t);
                }
                None => out.push("no window here".into()),
            },
            Mode::Monitor => {
                if let Some(m) = a.rules.desk.monitor_at(x, y) {
                    out.push(format!(
                        "{} \u{b7} {} \u{d7} {}",
                        m.name, m.rect.w, m.rect.h
                    ));
                }
            }
            Mode::Colour => {
                if let Some(c) = a.frozen.as_ref().and_then(|f| f.pixel(x, y)) {
                    out.push(lineside_core::colour::hex(c));
                }
            }
        }
        out.extend(then);
        out
    }
}

/// The amber dot on a first click.
fn first_click(cr: &cairo::Context, (x, y): (f64, f64)) {
    cr.set_source_rgba(AMBER.0, AMBER.1, AMBER.2, 1.0);
    cr.arc(x + 0.5, y + 0.5, 4.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
}

/// The banner's two lines, as markup: the modes and the marks' letters with
/// the ones in use lit, and what a click does now.
fn banner(rules: &Rules, ink: (u8, u8, u8)) -> (String, String) {
    let lit = |on: bool, color: &str, label: &str| {
        if on {
            format!("<b><span foreground=\"{color}\">{label}</span></b>")
        } else {
            label.to_string()
        }
    };
    let ink = lineside_core::colour::hex(ink);
    let tools: Vec<String> = Tool::ALL
        .into_iter()
        .map(|t| {
            let label = format!("{} {}", t.key().to_ascii_uppercase(), t.label());
            lit(rules.tool() == Some(t), &ink, &label)
        })
        .collect();
    let tools = tools.join("   ");
    if rules.marking().is_some() {
        let how = match rules.tool() {
            Some(Tool::Arrow) => "click the tail, then the tip",
            Some(Tool::Circle) => "click two corners of the thing",
            Some(Tool::Draw) => "click to put the pen down, click to lift it",
            None => "press a letter to draw",
        };
        let hint = format!("{how} \u{b7} Space takes it \u{b7} right-click undo \u{b7} Esc cancel");
        return (tools, hint);
    }
    let mode = rules.mode();
    let modes: Vec<String> = rules
        .modes()
        .iter()
        .map(|m| lit(*m == mode, "#88c0d0", m.label()))
        .collect();
    let mut names = modes.join("   ");
    if rules.has_pen() {
        names.push_str(&format!(
            "   <span foreground=\"#4c566a\">|</span>   {tools}"
        ));
    }
    let hint = match (mode, rules.tool()) {
        (Mode::Region, None) if rules.snapping() => {
            "corners snap to window edges \u{b7} let go of Shift to place freely"
        }
        (Mode::Region, None) => {
            "click one corner, then the other \u{b7} Shift snaps \u{b7} Space window \u{b7} right-click undo"
        }
        (Mode::Region, Some(_)) => "click one corner, then the other, then draw on it",
        (Mode::Window, None) => "click a window",
        (Mode::Window, Some(_)) => "click a window, then draw on it",
        (Mode::Monitor, None) => "click a monitor, or press its number",
        (Mode::Monitor, Some(_)) => "click a monitor, or press its number, then draw on it",
        (Mode::Colour, _) => "click a pixel",
    };
    let tab = if rules.modes().len() > 1 {
        " \u{b7} Tab mode"
    } else {
        ""
    };
    (names, format!("{hint}{tab} \u{b7} Esc cancel"))
}

/// One mark over the screen: its dark edge, then its line, the way
/// [`mark::paint`] puts it in the picture.
fn draw_mark(cr: &cairo::Context, m: &Mark, ink: (u8, u8, u8)) {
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

fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::{FRAC_PI_2, PI};
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}
