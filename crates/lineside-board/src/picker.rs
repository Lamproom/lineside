//! The picker: one layer-shell window over each monitor, drawing the frozen
//! desk (or nothing, on the live screen) with the selection, a loupe and
//! the pointer's coordinates, then the marks drawn on what was picked. The
//! rules of what a click or key does are
//! `lineside_core::pick`'s; this file only turns GTK events into its inputs
//! and draws its state.

use crate::act::send;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{cairo, gdk, glib, graphene, gsk, pango};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use lineside_core::geom::{Monitor, Rect};
use lineside_core::mark::{self, Mark, Tool};
use lineside_core::pick::{Input, Mode, Outcome, Picker as Rules};
use lineside_core::protocol::{PickSpec, Request};
use lineside_core::ruler::Measure;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type SnapshotFn = Box<dyn Fn(&gtk::Snapshot, i32, i32, &mut OverlayCache)>;

#[derive(Default)]
struct OverlayCache {
    layout: Option<pango::Layout>,
    layout_key: (String, Option<Accent>),
    /// The keys under a measurement, which never change.
    keys: Option<pango::Layout>,
    loupe: Option<((i32, i32), gdk::MemoryTexture)>,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PickerOverlay {
        pub(super) draw: RefCell<Option<SnapshotFn>>,
        pub(super) cache: RefCell<OverlayCache>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PickerOverlay {
        const NAME: &'static str = "LinesidePickerOverlay";
        type Type = super::PickerOverlay;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PickerOverlay {}

    impl WidgetImpl for PickerOverlay {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width(), obj.height());
            if w <= 0 || h <= 0 {
                return;
            }
            if let Some(f) = self.draw.borrow().as_ref() {
                let mut cache = self.cache.borrow_mut();
                f(snapshot, w, h, &mut cache);
            }
        }
    }
}

glib::wrapper! {
    pub struct PickerOverlay(ObjectSubclass<imp::PickerOverlay>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PickerOverlay {
    fn new(draw: impl Fn(&gtk::Snapshot, i32, i32, &mut OverlayCache) + 'static) -> PickerOverlay {
        let obj: PickerOverlay = glib::Object::new();
        obj.set_hexpand(true);
        obj.set_vexpand(true);
        obj.set_can_target(false);
        *obj.imp().draw.borrow_mut() = Some(Box::new(draw));
        obj
    }
}

/// The frozen desk: grim's PPM, cut once per monitor into packed 32-bit pixels.
struct Frozen {
    data: Vec<u8>,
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
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(3))?;
        if data.len() < at.checked_add(len)? {
            return None;
        }
        Some(Frozen {
            data,
            width,
            height,
            at,
            origin: (bounds.x, bounds.y),
            scale: width as f64 / bounds.w.max(1) as f64,
        })
    }

    /// The part a monitor shows, tightly packed into 32-bit RGBX so GSK skips
    /// strided 24-bit RGB to RGBA conversion.
    fn texture(&self, m: &Monitor) -> Option<gdk::MemoryTexture> {
        let px = ((m.rect.x - self.origin.0) as f64 * self.scale).round() as i64;
        let py = ((m.rect.y - self.origin.1) as f64 * self.scale).round() as i64;
        let pw = (m.rect.w as f64 * self.scale).round() as i64;
        let ph = (m.rect.h as f64 * self.scale).round() as i64;
        if px < 0
            || py < 0
            || pw <= 0
            || ph <= 0
            || px + pw > self.width as i64
            || py + ph > self.height as i64
        {
            return None;
        }
        let src_stride = self.width as usize * 3;
        let dst_stride = pw as usize * 4;
        let mut rgbx = vec![255u8; dst_stride * ph as usize];
        let row_src_len = pw as usize * 3;
        for row in 0..ph as usize {
            let src_start = self.at + (py as usize + row) * src_stride + px as usize * 3;
            let src = &self.data[src_start..src_start + row_src_len];
            let dst = &mut rgbx[row * dst_stride..(row + 1) * dst_stride];
            for (s, d) in src
                .as_chunks::<3>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<4>().0.iter_mut())
            {
                d[0] = s[0];
                d[1] = s[1];
                d[2] = s[2];
            }
        }
        Some(gdk::MemoryTexture::new(
            pw as i32,
            ph as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(rgbx),
            dst_stride,
        ))
    }

    fn pixel(&self, x: i32, y: i32) -> Option<(u8, u8, u8)> {
        let px = ((x - self.origin.0) as f64 * self.scale).floor() as i64;
        let py = ((y - self.origin.1) as f64 * self.scale).floor() as i64;
        if px < 0 || py < 0 || px >= self.width as i64 || py >= self.height as i64 {
            return None;
        }
        let i = self.at + (py as usize * self.width as usize + px as usize) * 3;
        let b = &self.data[i..i + 3];
        Some((b[0], b[1], b[2]))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct MonitorState {
    shown: bool,
    pointer_here: Option<(i32, i32)>,
    hover_here: Option<Rect>,
    first_here: Option<(i32, i32)>,
    marking: bool,
    marking_rev: u64,
    mode: Option<Mode>,
    tool: Option<Tool>,
    snapping: bool,
    /// The ruler's ends, and whether they are both down.
    ruled: (Option<Ends>, bool),
}

type Ends = ((i32, i32), (i32, i32));

/// The part of the label drawn in a colour, by its bytes; `big` for a
/// measurement's size.
#[derive(Clone, Copy, PartialEq)]
struct Accent {
    from: usize,
    to: usize,
    colour: Rgb,
    big: bool,
}

/// What a click on the ruler's Copy does, as its label says it.
const COPY: &str = "Enter copy";

struct MonitorView {
    rect: Rect,
    win: gtk::ApplicationWindow,
    overlay: PickerOverlay,
    banner: gtk::Label,
    last: Cell<MonitorState>,
    /// Where Copy is drawn under a finished measurement.
    copy: Cell<Option<graphene::Rect>>,
}

struct Active {
    id: u64,
    rules: Rules,
    monitors: Vec<MonitorView>,
    frozen: Option<Frozen>,
    prompt: Option<String>,
    /// The colour marks are drawn in.
    ink: (u8, u8, u8),
    inks: Inks,
    /// Bumped whenever an input could alter marks or preview while marking.
    rev: u64,
}

pub struct Picker {
    app: gtk::Application,
    errors: async_channel::Sender<String>,
    active: RefCell<Option<Active>>,
    /// The key held down, so its repeats are not presses: a letter held a
    /// moment would arm and disarm the pen.
    down: Cell<Option<u32>>,
}

/// The suite theme's colours, as the picker draws with them. Read when a
/// pick opens, so a theme changed since the last one shows.
#[derive(Clone, Copy)]
struct Inks {
    frost: Rgb,
    amber: Rgb,
    dim: Rgb,
    panel: Rgb,
    fg: Rgb,
}

type Rgb = (u8, u8, u8);

impl Inks {
    fn active() -> Inks {
        let p = bar_anchor::palette::active();
        Inks {
            frost: p.frost,
            amber: p.caution,
            dim: p.dim,
            panel: p.panel,
            fg: p.fg,
        }
    }
}

fn rgba(c: Rgb, alpha: f32) -> gdk::RGBA {
    let part = |v: u8| f32::from(v) / 255.0;
    gdk::RGBA::new(part(c.0), part(c.1), part(c.2), alpha)
}

fn ink_with(cr: &cairo::Context, c: Rgb, alpha: f64) {
    let part = |v: u8| f64::from(v) / 255.0;
    cr.set_source_rgba(part(c.0), part(c.1), part(c.2), alpha);
}

/// The size of the picker's text: 13 px at the desktop's usual text size,
/// larger when that is.
fn text_px() -> f64 {
    let dpi = gtk::Settings::default().map_or(-1, |s| s.gtk_xft_dpi());
    let scale = if dpi > 0 {
        f64::from(dpi) / 1024.0 / 96.0
    } else {
        1.0
    };
    13.0 * scale.clamp(1.0, 3.0)
}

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
        let mut monitors = vec![];
        for m in &spec.desk.monitors {
            let Some(gm) = bar_anchor::drawer::find_monitor(&m.name) else {
                continue;
            };
            monitors.push(self.window(m, &gm, frozen.as_ref()));
        }
        if monitors.is_empty() {
            send(
                &self.errors,
                Request::Picked {
                    id: spec.id,
                    selection: None,
                },
            );
            let _ = self.errors.send_blocking(
                "no monitor to pick on: GTK and the compositor name none in common".into(),
            );
            return;
        }
        let windows: Vec<gtk::ApplicationWindow> = monitors.iter().map(|m| m.win.clone()).collect();
        *self.active.borrow_mut() = Some(Active {
            id: spec.id,
            rules,
            monitors,
            frozen,
            prompt: spec.prompt,
            ink,
            inks: Inks::active(),
            rev: 0,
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
            for m in a.monitors {
                m.win.destroy();
            }
        }
    }

    fn window(
        self: &Rc<Self>,
        m: &Monitor,
        gm: &gdk::Monitor,
        frozen: Option<&Frozen>,
    ) -> MonitorView {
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
        let w = Rc::downgrade(self);
        let origin = (m.rect.x, m.rect.y);
        let layer = PickerOverlay::new(move |snapshot, width, height, cache| {
            if let Some(p) = w.upgrade() {
                p.draw_snapshot(snapshot, origin, width, height, cache);
            }
        });
        overlay.add_overlay(&layer);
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
                p.input(Input::Motion(at(origin.0, x), at(origin.1, y)));
            }
        });
        win.add_controller(motion);

        let click = gtk::GestureClick::new();
        click.set_button(0);
        let w = Rc::downgrade(self);
        click.connect_pressed(move |g, _, x, y| {
            let Some(p) = w.upgrade() else { return };
            let copy = p.over_copy(origin, x, y);
            let (x, y) = (at(origin.0, x), at(origin.1, y));
            p.shift(g.current_event_state());
            match g.current_button() {
                1 if copy => p.input(Input::Enter),
                1 => p.input(Input::Press(x, y)),
                3 => p.input(Input::Back),
                _ => {}
            }
        });
        let w = Rc::downgrade(self);
        click.connect_released(move |g, _, x, y| {
            let Some(p) = w.upgrade() else { return };
            if g.current_button() == 1 {
                p.input(Input::Release(at(origin.0, x), at(origin.1, y)));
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
        MonitorView {
            rect: m.rect,
            win,
            overlay: layer,
            banner,
            last: Cell::new(MonitorState::default()),
            copy: Cell::new(None),
        }
    }

    /// A point on the window at `origin` is on the ruler's Copy.
    fn over_copy(&self, origin: (i32, i32), x: f64, y: f64) -> bool {
        self.active.borrow().as_ref().is_some_and(|a| {
            a.rules.ruled()
                && a.monitors
                    .iter()
                    .filter(|m| (m.rect.x, m.rect.y) == origin)
                    .filter_map(|m| m.copy.get())
                    .any(|r| r.contains_point(&graphene::Point::new(x as f32, y as f32)))
        })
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
            let shown = |r: &Rules| {
                (
                    r.mode(),
                    r.tool(),
                    r.marking().is_some(),
                    r.snapping(),
                    r.ruled(),
                )
            };
            let before = shown(&a.rules);
            let o = a.rules.input(i);
            if a.rules.marking().is_some() {
                a.rev = a.rev.wrapping_add(1);
            }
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
        let a = self.active.borrow();
        let Some(a) = a.as_ref() else {
            return;
        };
        let hover = a.rules.hover();
        let pointer = a.rules.pointer();
        let first = a.rules.first_corner();
        let marking = a.rules.marking().is_some();
        let mode = a.rules.mode();
        let tool = a.rules.tool();
        let snapping = a.rules.snapping();
        let ruled = a.rules.ruled();
        let ends = a.rules.ends();
        let label = label_at(&a.rules);
        for m in &a.monitors {
            let padded = Rect::new(m.rect.x - 2, m.rect.y - 2, m.rect.w + 4, m.rect.h + 4);
            let hover_here = hover
                .map(|h| h.intersect(&padded))
                .filter(|r| !r.is_empty());
            // A finished measurement does not follow the pointer.
            let pointer_here = pointer.filter(|(x, y)| !ruled && m.rect.contains(*x, *y));
            let ends_here = ends.filter(|(from, to)| {
                let part = ruler_part(*from, *to).intersect(&m.rect);
                !part.is_empty() || label.is_some_and(|(x, y)| m.rect.contains(x, y))
            });
            let first_here = first.filter(|(x, y)| m.rect.contains(*x, *y));
            let next = MonitorState {
                shown: true,
                pointer_here,
                hover_here,
                first_here,
                marking,
                marking_rev: if marking && hover_here.is_some() {
                    a.rev
                } else {
                    0
                },
                mode: Some(mode),
                tool,
                snapping,
                ruled: (ends_here, ruled),
            };
            if m.last.replace(next) != next {
                m.overlay.queue_draw();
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
        let (names, hint) = banner(&a.rules, a.ink, a.inks);
        text.push_str(&format!(
            "{names}\n<span size=\"small\" foreground=\"#9ea6b2\">{hint}</span>"
        ));
        for m in &a.monitors {
            m.banner.set_markup(&text);
        }
    }

    fn draw_snapshot(
        &self,
        snapshot: &gtk::Snapshot,
        origin: (i32, i32),
        width: i32,
        height: i32,
        cache: &mut OverlayCache,
    ) {
        let a = self.active.borrow();
        let Some(a) = a.as_ref() else { return };
        let here = Rect::new(origin.0, origin.1, width, height);
        let hover = a.rules.hover().filter(|_| a.rules.mode() != Mode::Colour);
        let marking = a.rules.marking().is_some();
        let ruler = a.rules.mode() == Mode::Ruler;
        let dim = match (&a.frozen, marking) {
            // What is around a measurement matters as much as what is in it.
            _ if ruler => 0.15,
            (_, true) => 0.52,
            (Some(_), false) => 0.30,
            (None, false) => 0.12,
        };
        let scrim = gdk::RGBA::new(0.0, 0.0, 0.0, dim as f32);
        let append_rect = |x: i32, y: i32, w: i32, h: i32| {
            if w > 0 && h > 0 {
                snapshot.append_color(
                    &scrim,
                    &graphene::Rect::new(x as f32, y as f32, w as f32, h as f32),
                );
            }
        };
        // Dim everything outside the selection with up to four non-overlapping rects.
        if let Some(part) = hover.map(|h| h.intersect(&here)).filter(|p| !p.is_empty()) {
            let x0 = part.x - origin.0;
            let y0 = part.y - origin.1;
            let x1 = x0 + part.w;
            let y1 = y0 + part.h;
            append_rect(0, 0, width, y0);
            append_rect(0, y1, width, height - y1);
            append_rect(0, y0, x0, part.h);
            append_rect(x1, y0, width - x1, part.h);
        } else {
            append_rect(0, 0, width, height);
        }
        if let Some(h) = hover {
            let padded = Rect::new(here.x - 2, here.y - 2, here.w + 4, here.h + 4);
            if !h.intersect(&padded).is_empty() {
                let outline = gsk::RoundedRect::from_rect(
                    graphene::Rect::new(
                        (h.x - origin.0) as f32 - 2.0,
                        (h.y - origin.1) as f32 - 2.0,
                        h.w as f32 + 4.0,
                        h.h as f32 + 4.0,
                    ),
                    0.0,
                );
                let frost = rgba(a.inks.frost, 0.95);
                snapshot.append_border(&outline, &[2.0; 4], &[frost; 4]);
            }
        }
        if let Some(sel) = a.rules.marking() {
            let part = sel.rect.intersect(&here);
            if !part.is_empty() {
                let bounds = graphene::Rect::new(
                    (part.x - origin.0) as f32,
                    (part.y - origin.1) as f32,
                    part.w as f32,
                    part.h as f32,
                );
                let cr = snapshot.append_cairo(&bounds);
                self.draw_marks(&cr, a, &sel.rect, origin);
            }
            return;
        }
        if let Some((fx, fy)) = a.rules.first_corner()
            && !ruler
            && here.contains(fx, fy)
        {
            let cx = (fx - origin.0) as f32 + 0.5;
            let cy = (fy - origin.1) as f32 + 0.5;
            let dot = graphene::Rect::new(cx - 4.0, cy - 4.0, 8.0, 8.0);
            let amber = rgba(a.inks.amber, 1.0);
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(dot, 4.0));
            snapshot.append_color(&amber, &dot);
            snapshot.pop();
        }
        let ends = a.rules.ends();
        if let Some(ends) = ends {
            draw_ruler(snapshot, ends, origin, &here, a.inks);
        }
        let ruled = a.rules.ruled();
        let Some((px, py)) = label_at(&a.rules) else {
            return;
        };
        let view = a.monitors.iter().find(|m| (m.rect.x, m.rect.y) == origin);
        if let Some(m) = view {
            m.copy.set(None);
        }
        if !here.contains(px, py) {
            return;
        }
        let (lx, ly) = ((px - origin.0) as f32, (py - origin.1) as f32);
        let aims = matches!(a.rules.mode(), Mode::Region | Mode::Colour | Mode::Ruler) && !ruled;
        if aims {
            let line_col = rgba(a.inks.frost, 0.45);
            snapshot.append_color(&line_col, &graphene::Rect::new(0.0, ly, width as f32, 1.0));
            snapshot.append_color(&line_col, &graphene::Rect::new(lx, 0.0, 1.0, height as f32));
        }
        // The loupe and the label sit below right of the pointer, flipped
        // near the edges.
        let loupe = a
            .frozen
            .as_ref()
            .filter(|_| aims)
            .map(|f| (f, (LOUPE_REACH * 2 + 1) as f32 * LOUPE_ZOOM as f32));
        let size = loupe.as_ref().map(|(_, s)| *s).unwrap_or(0.0);
        let label = self.label(a);
        let text = label.join("\n");
        let accent = if ends.is_some() {
            Some(Accent {
                from: 0,
                to: label.first().map_or(0, String::len),
                colour: a.inks.frost,
                big: true,
            })
        } else {
            a.rules.tool().and(label.last()).map(|l| Accent {
                from: text.len() - l.len(),
                to: text.len(),
                colour: a.ink,
                big: false,
            })
        };
        let layout = self.cached_layout(cache, a, &text, accent).clone();
        let (tw, th) = layout.pixel_size();
        let keys = ends.map(|_| self.keys_layout(cache, a).clone());
        let (kw, kh) = keys.as_ref().map_or((0, 0), |k| k.pixel_size());
        let keys_h = if keys.is_some() {
            kh as f32 + 14.0
        } else {
            0.0
        };
        let box_w = size.max(tw.max(kw + 16) as f32 + 16.0);
        let box_h = size + th as f32 + 12.0 + keys_h;
        // The label goes on from the way a measurement was made, so it does
        // not cover it.
        let (right, down) = ends.map_or((true, true), |((fx, fy), _)| (px >= fx, py >= fy));
        let beside = |at: f32, len: f32, room: f32, onward: bool| {
            let (after, before) = (at + 24.0, at - 24.0 - len);
            let fits = |v: f32| v >= 8.0 && v + len <= room - 8.0;
            let (first, second) = if onward {
                (after, before)
            } else {
                (before, after)
            };
            if fits(first) {
                first
            } else if fits(second) {
                second
            } else {
                first.min(room - 8.0 - len).max(8.0)
            }
        };
        let bx = beside(lx, box_w, width as f32, right);
        let by = beside(ly, box_h, height as f32, down);
        let pill_rect = graphene::Rect::new(bx, by, box_w, box_h);
        let pill_bg = rgba(a.inks.panel, 0.94);
        snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(pill_rect, 8.0));
        snapshot.append_color(&pill_bg, &pill_rect);
        snapshot.pop();
        if let Some((f, s)) = loupe {
            let at = (bx + (box_w - s) / 2.0, by);
            self.draw_loupe(snapshot, cache, f, (px, py), at, s, a.inks.frost);
        }
        let fg = rgba(a.inks.fg, 1.0);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(bx + 8.0, by + size + 6.0));
        snapshot.append_layout(&layout, &fg);
        snapshot.restore();
        if let Some(keys) = keys {
            let (x, y) = (bx + 16.0, by + size + th as f32 + 15.0);
            let copy_w = keys.index_to_pos(COPY.len() as i32).x() as f32 / pango::SCALE as f32;
            let copy = graphene::Rect::new(x - 8.0, y - 3.0, copy_w + 16.0, kh as f32 + 6.0);
            let shape = gsk::RoundedRect::from_rect(copy, 6.0);
            snapshot.push_rounded_clip(&shape);
            snapshot.append_color(&rgba(a.inks.frost, 0.16), &copy);
            snapshot.pop();
            snapshot.append_border(&shape, &[1.0; 4], &[rgba(a.inks.frost, 0.6); 4]);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(x, y));
            snapshot.append_layout(&keys, &rgba(a.inks.dim, 1.0));
            snapshot.restore();
            if let Some(m) = view {
                m.copy.set(ruled.then_some(copy));
            }
        }
    }

    fn new_layout(&self, a: &Active) -> pango::Layout {
        let layout = a
            .monitors
            .first()
            .map(|m| m.overlay.create_pango_layout(None))
            .expect("at least one monitor");
        let mut desc = pango::FontDescription::from_string("monospace");
        desc.set_absolute_size(text_px() * f64::from(pango::SCALE));
        layout.set_font_description(Some(&desc));
        layout.set_spacing(3 * pango::SCALE);
        layout
    }

    /// Copy and its key, and the key that closes.
    fn keys_layout<'c>(&self, cache: &'c mut OverlayCache, a: &Active) -> &'c pango::Layout {
        cache.keys.get_or_insert_with(|| {
            let layout = self.new_layout(a);
            layout.set_text(&format!("{COPY}   Esc close"));
            let attrs = pango::AttrList::new();
            let mut col = foreground(a.inks.frost);
            col.set_end_index(COPY.len() as u32);
            attrs.insert(col);
            layout.set_attributes(Some(&attrs));
            layout
        })
    }

    fn cached_layout<'c>(
        &self,
        cache: &'c mut OverlayCache,
        a: &Active,
        text: &str,
        accent: Option<Accent>,
    ) -> &'c pango::Layout {
        let layout = cache.layout.get_or_insert_with(|| self.new_layout(a));
        let key = (text.to_string(), accent);
        if cache.layout_key != key {
            layout.set_text(text);
            if let Some(acc) = accent {
                let attrs = pango::AttrList::new();
                let add = |mut at: pango::Attribute| {
                    at.set_start_index(acc.from as u32);
                    at.set_end_index(acc.to as u32);
                    attrs.insert(at);
                };
                add(foreground(acc.colour).upcast());
                if acc.big {
                    add(pango::AttrFloat::new_scale(1.35).upcast());
                    add(pango::AttrInt::new_weight(pango::Weight::Bold).upcast());
                }
                layout.set_attributes(Some(&attrs));
            } else {
                layout.set_attributes(None);
            }
            cache.layout_key = key;
        }
        layout
    }

    /// What is drawn on the selection so far, cut to it as the picture will
    /// be, and where the mark being placed began.
    fn draw_marks(&self, cr: &cairo::Context, a: &Active, sel: &Rect, origin: (i32, i32)) {
        let _ = cr.save();
        cr.translate(-origin.0 as f64, -origin.1 as f64);
        cr.rectangle(sel.x as f64, sel.y as f64, sel.w as f64, sel.h as f64);
        cr.clip();
        for m in a.rules.marks() {
            draw_mark(cr, m, a.ink, None);
        }
        if let Some(m) = a.rules.preview() {
            draw_mark(cr, &m, a.ink, Some(a.inks.frost));
        }
        if let Some((x, y)) = a.rules.placing().and_then(|p| p.points.first()) {
            first_click(cr, (*x as f64, *y as f64), a.inks.amber);
        }
        let _ = cr.restore();
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_loupe(
        &self,
        snapshot: &gtk::Snapshot,
        cache: &mut OverlayCache,
        f: &Frozen,
        (px, py): (i32, i32),
        (x, y): (f32, f32),
        size: f32,
        edge: Rgb,
    ) {
        let n = LOUPE_REACH * 2 + 1;
        let tex = match &cache.loupe {
            Some((at, tex)) if *at == (px, py) => tex.clone(),
            _ => {
                let mut rgba = vec![0u8; (n * n * 4) as usize];
                for j in 0..n {
                    for i in 0..n {
                        let (r, g, b) = f
                            .pixel(px - LOUPE_REACH + i, py - LOUPE_REACH + j)
                            .unwrap_or((0, 0, 0));
                        let o = ((j * n + i) * 4) as usize;
                        rgba[o] = r;
                        rgba[o + 1] = g;
                        rgba[o + 2] = b;
                        rgba[o + 3] = 255;
                    }
                }
                let tex = gdk::MemoryTexture::new(
                    n,
                    n,
                    gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from_owned(rgba),
                    (n * 4) as usize,
                );
                cache.loupe = Some(((px, py), tex.clone()));
                tex
            }
        };
        let bounds = graphene::Rect::new(x, y, size, size);
        snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, 8.0));
        snapshot.append_scaled_texture(&tex, gsk::ScalingFilter::Nearest, &bounds);
        snapshot.pop();
        // The pixel under the pointer.
        let c = LOUPE_REACH as f32 * LOUPE_ZOOM as f32;
        let z = LOUPE_ZOOM as f32;
        let outline = gsk::RoundedRect::from_rect(graphene::Rect::new(x + c, y + c, z, z), 0.0);
        let frost = rgba(edge, 1.0);
        snapshot.append_border(&outline, &[1.5; 4], &[frost; 4]);
    }

    /// The lines under the loupe: where the pointer is and what a click
    /// would take.
    fn label(&self, a: &Active) -> Vec<String> {
        let Some((x, y)) = a.rules.pointer() else {
            return vec![];
        };
        if let Some(r) = a.rules.hover().filter(|_| a.rules.mode() == Mode::Ruler) {
            return measured(&Measure::of(&a.rules.desk, r));
        }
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
            Mode::Ruler => out.push("drag to measure".into()),
        }
        out.extend(then);
        out
    }
}

/// A window's coordinate as a layout one: the pixel it is in, also left of
/// or above the window, where a drag can go.
fn at(origin: i32, v: f64) -> i32 {
    origin + v.floor() as i32
}

fn foreground(c: Rgb) -> pango::AttrColor {
    let part = |v: u8| u16::from(v) * 257;
    pango::AttrColor::new_foreground(part(c.0), part(c.1), part(c.2))
}

/// The ruler's label: the size, a scaled monitor's own size, then the rest.
fn measured(m: &Measure) -> Vec<String> {
    let mut out = vec![format!("{} \u{d7} {} px", m.rect.w, m.rect.h)];
    out.extend(m.physical());
    out.push(format!("diagonal {:.1} px", m.diagonal()));
    out.push(format!("ratio {}", m.ratio()));
    out.push(format!("({}, {})", m.rect.x, m.rect.y));
    out
}

/// Where the label goes: by the pointer, or by a measurement's far end, which
/// Shift can put where no monitor is. The label then stays on the monitor that
/// shows most of the measurement.
fn label_at(rules: &Rules) -> Option<(i32, i32)> {
    let Some((from, to)) = rules.ends() else {
        return rules.pointer();
    };
    if rules.desk.monitor_at(to.0, to.1).is_some() {
        return Some(to);
    }
    let on = rules
        .desk
        .main_monitor(&Rect::from_corners(from, to))
        .map(|m| m.rect)
        .filter(|r| !r.is_empty())?;
    Some((
        to.0.clamp(on.x, on.right() - 1),
        to.1.clamp(on.y, on.bottom() - 1),
    ))
}

/// What a measurement is drawn over, with room for the dots, which reach past
/// its ends.
fn ruler_part(from: (i32, i32), to: (i32, i32)) -> Rect {
    let r = Rect::from_corners(from, to);
    Rect::new(r.x - 6, r.y - 6, r.w + 12, r.h + 12)
}

/// The line between the ruler's ends, and its ends: amber where it
/// started.
fn draw_ruler(
    snapshot: &gtk::Snapshot,
    (from, to): Ends,
    origin: (i32, i32),
    here: &Rect,
    inks: Inks,
) {
    let all = Rect::from_corners(from, to);
    let part = ruler_part(from, to).intersect(here);
    if part.is_empty() {
        return;
    }
    let cr = snapshot.append_cairo(&graphene::Rect::new(
        (part.x - origin.0) as f32,
        (part.y - origin.1) as f32,
        part.w as f32,
        part.h as f32,
    ));
    let on = |p: (i32, i32)| {
        (
            f64::from(p.0 - origin.0) + 0.5,
            f64::from(p.1 - origin.1) + 0.5,
        )
    };
    let (a, b) = (on(from), on(to));
    // A straight line is the selection itself; a second one would hide it.
    if all.w > 1 && all.h > 1 {
        ink_with(&cr, inks.frost, 0.8);
        cr.set_line_width(1.0);
        cr.set_dash(&[5.0, 4.0], 0.0);
        cr.move_to(a.0, a.1);
        cr.line_to(b.0, b.1);
        let _ = cr.stroke();
    }
    for (p, c) in [(a, inks.amber), (b, inks.frost)] {
        ink_with(&cr, c, 1.0);
        cr.arc(p.0, p.1, 3.0, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    }
}

/// The amber dot on a first click.
fn first_click(cr: &cairo::Context, (x, y): (f64, f64), amber: Rgb) {
    ink_with(cr, amber, 1.0);
    cr.arc(x + 0.5, y + 0.5, 4.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
}

/// The banner's two lines, as markup: the modes and the marks' letters with
/// the ones in use lit, and what a click does now.
fn banner(rules: &Rules, ink: Rgb, inks: Inks) -> (String, String) {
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
            Some(Tool::Box) => "click two corners of the box",
            Some(Tool::Circle) => "click two corners of the thing",
            Some(Tool::Draw) => "click to put the pen down, click to lift it",
            Some(Tool::Redact) => "click two corners to redact",
            None => "press a letter to draw",
        };
        let hint = format!("{how} \u{b7} Space takes it \u{b7} right-click undo \u{b7} Esc cancel");
        return (tools, hint);
    }
    let mode = rules.mode();
    let frost = bar_anchor::palette::hex(inks.frost);
    let dim = bar_anchor::palette::hex(inks.dim);
    let modes: Vec<String> = rules
        .modes()
        .iter()
        .map(|m| lit(*m == mode, &frost, m.label()))
        .collect();
    let mut names = modes.join("   ");
    if rules.has_pen() {
        names.push_str(&format!("   <span foreground=\"{dim}\">|</span>   {tools}"));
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
        (Mode::Ruler, _) if rules.ruled() => {
            "Enter or Copy takes the size \u{b7} drag to measure again"
        }
        (Mode::Ruler, _) if rules.snapping() => {
            "straight or square \u{b7} let go of Shift to measure freely"
        }
        (Mode::Ruler, _) => {
            "drag, or click two points \u{b7} Shift straight or square \u{b7} Enter copy"
        }
    };
    let leave = if mode == Mode::Ruler {
        "close"
    } else {
        "cancel"
    };
    let tab = if rules.modes().len() > 1 {
        " \u{b7} Tab mode"
    } else {
        ""
    };
    (names, format!("{hint}{tab} \u{b7} Esc {leave}"))
}

/// One mark over the screen: solid redaction for `Mark::Redact`, otherwise its
/// dark edge and line, matching [`mark::paint`].
fn draw_mark(cr: &cairo::Context, m: &Mark, ink: (u8, u8, u8), preview: Option<Rgb>) {
    if let Mark::Redact { at, size } = m {
        if size.0 <= 0 || size.1 <= 0 {
            return;
        }
        let x0 = at.0;
        let y0 = at.1;
        cr.set_source_rgb(
            f64::from(mark::REDACT_FILL[0]) / 255.0,
            f64::from(mark::REDACT_FILL[1]) / 255.0,
            f64::from(mark::REDACT_FILL[2]) / 255.0,
        );
        cr.rectangle(
            f64::from(x0),
            f64::from(y0),
            f64::from(size.0),
            f64::from(size.1),
        );
        let _ = cr.fill();
        if let Some(edge) = preview {
            ink_with(cr, edge, 0.9);
            cr.set_line_width(1.5);
            cr.set_dash(&[4.0, 4.0], 0.0);
            cr.rectangle(
                f64::from(x0),
                f64::from(y0),
                f64::from(size.0),
                f64::from(size.1),
            );
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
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
