//! Pinned shots: a shot on screen above every window (the overlay layer)
//! until you close it. Each pin is its own layer-shell window anchored to a
//! monitor's top left; dragging it moves its margins, the wheel resizes it,
//! and its x or Esc (once it has been clicked) closes it.

use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

/// A new pin is at most this share of its monitor, either way.
const MOST: f64 = 0.45;
/// Smallest and largest a pin may be scaled by the wheel, as a share of its
/// shot's size.
const SMALLEST: f64 = 0.1;
const LARGEST: f64 = 2.0;
/// How far from the monitor's top right a new pin sits, with each further
/// pin stepped down and left so none hides another.
const INSET: i32 = 48;
const STEP: i32 = 32;

struct Pin {
    win: gtk::ApplicationWindow,
}

pub struct Pins {
    app: gtk::Application,
    pins: RefCell<Vec<Pin>>,
}

impl Pins {
    pub fn new(app: &gtk::Application) -> Rc<Pins> {
        Rc::new(Pins {
            app: app.clone(),
            pins: RefCell::new(vec![]),
        })
    }

    /// Pins the shot at `path` on `monitor` (its connector name), or on the
    /// first monitor GTK knows.
    pub fn open(self: &Rc<Self>, path: &Path, monitor: Option<&str>) -> Result<(), String> {
        let texture = gdk::Texture::from_filename(path)
            .map_err(|e| format!("cannot pin {}: {e}", path.display()))?;
        let gm = monitor
            .and_then(bar_anchor::drawer::find_monitor)
            .or_else(|| {
                gdk::Display::default()?
                    .monitors()
                    .item(0)?
                    .downcast::<gdk::Monitor>()
                    .ok()
            })
            .ok_or("no monitor to pin on")?;
        let geo = gm.geometry();
        // A shot is in device pixels; the monitor in logical ones.
        let scale = gm.scale_factor().max(1) as f64;
        let (sw, sh) = (
            texture.width() as f64 / scale,
            texture.height() as f64 / scale,
        );
        let fit = (geo.width() as f64 * MOST / sw)
            .min(geo.height() as f64 * MOST / sh)
            .min(1.0);
        let size = Rc::new(Cell::new(fit));
        let (w, h) = (
            (sw * fit).round().max(1.0) as i32,
            (sh * fit).round().max(1.0) as i32,
        );

        let win = gtk::ApplicationWindow::new(&self.app);
        win.set_decorated(false);
        win.set_title(Some("Lineside pin"));
        win.add_css_class("lineside-pin");
        win.set_default_size(w, h);
        win.init_layer_shell();
        win.set_layer(Layer::Overlay);
        win.set_namespace(Some("lineside-pin"));
        win.set_monitor(Some(&gm));
        win.set_anchor(Edge::Top, true);
        win.set_anchor(Edge::Left, true);
        win.set_exclusive_zone(-1);
        // Esc reaches it once it has been clicked, never before.
        win.set_keyboard_mode(KeyboardMode::OnDemand);
        let n = self.pins.borrow().len() as i32;
        let at = Rc::new(Cell::new((
            (geo.width() - w - INSET - n * STEP).max(0),
            (INSET + n * STEP).min((geo.height() - h).max(0)),
        )));
        win.set_margin(Edge::Left, at.get().0);
        win.set_margin(Edge::Top, at.get().1);

        let pic = gtk::Picture::for_paintable(&texture);
        pic.set_content_fit(gtk::ContentFit::Fill);
        pic.set_can_shrink(true);
        pic.set_size_request(w, h);
        pic.add_css_class("pinned");
        pic.set_cursor_from_name(Some("grab"));
        pic.set_tooltip_text(Some("Drag to move, scroll to resize, Esc or x to close"));
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&pic));
        let close = gtk::Button::with_label("\u{d7}");
        close.add_css_class("close");
        close.set_halign(gtk::Align::End);
        close.set_valign(gtk::Align::Start);
        close.set_focus_on_click(false);
        close.update_property(&[gtk::accessible::Property::Label("Unpin")]);
        overlay.add_overlay(&close);
        win.set_child(Some(&overlay));

        // Drag: the margins follow the pointer.
        let drag = gtk::GestureDrag::new();
        {
            let (win, at) = (win.clone(), at.clone());
            let start = Rc::new(Cell::new((0, 0)));
            let s = start.clone();
            let a = at.clone();
            drag.connect_drag_begin(move |_, _, _| s.set(a.get()));
            drag.connect_drag_update(move |_, dx, dy| {
                let (x, y) = start.get();
                let next = (
                    (x + dx as i32).clamp(0, (geo.width() - 40).max(0)),
                    (y + dy as i32).clamp(0, (geo.height() - 40).max(0)),
                );
                at.set(next);
                win.set_margin(Edge::Left, next.0);
                win.set_margin(Edge::Top, next.1);
            });
        }
        pic.add_controller(drag);

        // The wheel: a tenth bigger or smaller a notch.
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        {
            let (pic, size) = (pic.clone(), size.clone());
            wheel.connect_scroll(move |_, _, dy| {
                let next =
                    (size.get() * if dy < 0.0 { 1.1 } else { 1.0 / 1.1 }).clamp(SMALLEST, LARGEST);
                size.set(next);
                let (nw, nh) = (
                    (sw * next).round().max(1.0) as i32,
                    (sh * next).round().max(1.0) as i32,
                );
                pic.set_size_request(nw, nh);
                if let Some(w) = pic.root().and_downcast::<gtk::Window>() {
                    w.set_default_size(nw, nh);
                }
                glib::Propagation::Stop
            });
        }
        pic.add_controller(wheel);

        let keys = gtk::EventControllerKey::new();
        {
            let me = Rc::downgrade(self);
            let w = win.clone();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    if let Some(p) = me.upgrade() {
                        p.close(&w);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        win.add_controller(keys);
        {
            let me = Rc::downgrade(self);
            let w = win.clone();
            close.connect_clicked(move |_| {
                if let Some(p) = me.upgrade() {
                    p.close(&w);
                }
            });
        }
        win.present();
        self.pins.borrow_mut().push(Pin { win });
        Ok(())
    }

    fn close(&self, win: &gtk::ApplicationWindow) {
        self.pins.borrow_mut().retain(|p| &p.win != win);
        win.destroy();
    }

    pub fn has_any(&self) -> bool {
        !self.pins.borrow().is_empty()
    }

    /// Unpins everything: the daemon is going away.
    pub fn close_all(&self) {
        for p in self.pins.borrow_mut().drain(..) {
            p.win.destroy();
        }
    }
}
