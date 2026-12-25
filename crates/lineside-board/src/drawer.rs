//! The drawer: the shelf out of the lamp. Agents waiting for a shot first,
//! then today's shots as thumbnails, two to a row, each with Copy, Path,
//! Edit and (while an agent waits) Send. Today, This week and Shelf (the
//! whole index, read here off the GTK thread) are the views. A shot drags
//! out as a file.
//!
//! The keys are bar-anchor's convention plus the arrows or h, j, k and l to
//! move, Enter to copy the picture, p for its path, e to edit, o to open,
//! a to send it to the agent that asked and t to take a new one.

use crate::act::{self, Errors, describe, set_class};
use crate::picker::Picker;
use crate::pin::Pins;
use bar_anchor::Anchor;
use bar_anchor::drawer::{Close, Drawer, Opening, Options, Presence, ToggleAction};
use bar_anchor::keys::{self, Nav, NavKeys, Press};
use bar_anchor::link::Link;
use bar_anchor::widgets::{self, Footer, Header, Notice, Status, Tabs, Tone, label, wrapped};
use gtk::prelude::*;
use gtk::{gdk, glib};
use lineside_core::bar::CAMERA;
use lineside_core::config::Config;
use lineside_core::model::{Ask, Level, Shot, Snapshot};
use lineside_core::pick::Mode;
use lineside_core::protocol::{Event, Request};
use lineside_core::time;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

pub enum Msg {
    /// Another app's drawer opened: close this one.
    OtherDrawerOpened,
    /// The daemon's subscription: up again, an event, or gone.
    Link(Link<Event>),
    ConfigChanged,
    /// A command failed; say why.
    Error(String),
    /// A thumbnail is ready.
    Thumb {
        id: u64,
        path: PathBuf,
    },
    /// A before and after joined into one picture, ready to copy.
    Paired {
        after: u64,
        result: Result<PathBuf, String>,
    },
    /// The whole shelf, read off the GTK thread.
    Shelf {
        kept: u64,
        shots: Vec<Shot>,
    },
    /// The shots a search finds, read off the GTK thread.
    Found {
        query: String,
        shots: Vec<Shot>,
    },
}

/// Lineside's own widgets, over bar-anchor's look.
pub const APP_CSS: &str = include_str!("style.css");

/// Most shots the Shelf view lists.
const SHELF_ROWS: usize = 240;
/// A thumbnail's size in the drawer.
pub const THUMB_W: i32 = 200;
pub const THUMB_H: i32 = 112;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Today,
    Week,
    Shelf,
}

impl View {
    const ALL: [View; 3] = [View::Today, View::Week, View::Shelf];

    fn label(self) -> &'static str {
        match self {
            View::Today => "Today",
            View::Week => "This week",
            View::Shelf => "Shelf",
        }
    }

    pub fn parse(s: &str) -> Option<View> {
        match s {
            "today" => Some(View::Today),
            "week" => Some(View::Week),
            "shelf" => Some(View::Shelf),
            _ => None,
        }
    }
}

/// What a tile's button does with its shot.
type ShotAction = dyn Fn(&Rc<Board>, &Shot);

struct Tile {
    id: u64,
    root: gtk::Box,
    pic: gtk::Picture,
    /// For a retake: the shot it repeats and its thumbnail, on the left.
    before: Option<(u64, gtk::Picture)>,
}

pub struct Board {
    pub drawer: Rc<Drawer>,
    pub picker: Rc<Picker>,
    pins: Rc<Pins>,
    tx: async_channel::Sender<Msg>,
    errors: Errors,
    snap: RefCell<Option<Snapshot>>,
    cfg: RefCell<Config>,
    online: Cell<bool>,

    header: Header,
    notice: Notice,
    asks: gtk::Box,
    tabs: Tabs<View>,
    view: Cell<View>,
    search: gtk::SearchEntry,
    /// The search typed, trimmed; empty shows the tab.
    query: RefCell<String>,
    /// What the last search found, and the search it answers.
    found: RefCell<(String, Vec<Shot>)>,
    count: gtk::Label,
    take: gtk::Button,
    scroll: gtk::ScrolledWindow,
    grid: gtk::FlowBox,
    footer: Footer,

    tiles: RefCell<Vec<Tile>>,
    selected: Cell<Option<u64>>,
    /// What the grid was last drawn from, so a snapshot that changes
    /// nothing shown leaves it (and its scroll) alone.
    rendered: RefCell<String>,
    shelf: RefCell<Vec<Shot>>,
    /// The `kept` count the shelf was read at; another means read again.
    shelf_at: Cell<Option<u64>>,
    thumbs: std::sync::mpsc::Sender<(u64, PathBuf)>,
    queued: RefCell<HashSet<u64>>,
    /// Drawing a screenshot: no daemon, no thumbnails made.
    shooting: Cell<bool>,
}

impl Board {
    /// `layer` false draws into plain windows, for screenshots.
    pub fn new(app: &gtk::Application, tx: async_channel::Sender<Msg>, layer: bool) -> Rc<Board> {
        let (cfg, cfg_error) = Config::load();
        let (etx, erx) = async_channel::unbounded::<String>();
        {
            let tx = tx.clone();
            glib::spawn_future_local(async move {
                while let Ok(e) = erx.recv().await {
                    if tx.send(Msg::Error(e)).await.is_err() {
                        return;
                    }
                }
            });
        }
        // Thumbnails are made one at a time on a thread of their own.
        let (ttx, trx) = std::sync::mpsc::channel::<(u64, PathBuf)>();
        {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for (id, path) in trx {
                    match lineside_core::frame::ensure_thumb(id, &path) {
                        Ok(p) => {
                            let _ = tx.send_blocking(Msg::Thumb { id, path: p });
                        }
                        Err(e) => eprintln!("lineside-board: thumbnail {id}: {e:#}"),
                    }
                }
            });
        }

        let header = Header::new("LINESIDE");
        header.lamp.set_text(CAMERA);
        header.set_tone(Status::Idle, "quiet");
        let notice = Notice::new();
        notice
            .widget()
            .set_accessible_role(gtk::AccessibleRole::Alert);
        if let Some(e) = cfg_error {
            notice.set_standing(Some((
                &format!("Config problem, using defaults: {e}"),
                Tone::Error,
            )));
        }

        let asks = gtk::Box::new(gtk::Orientation::Vertical, 6);
        asks.add_css_class("asks");

        let items: Vec<(View, &str)> = View::ALL.iter().map(|v| (*v, v.label())).collect();
        let tabs = Tabs::new(&items, false);
        tabs.select(View::Today);

        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search the shelf by the words in shots"));
        search.add_css_class("search");
        search.set_hexpand(true);
        search.update_property(&[gtk::accessible::Property::Label("Search")]);

        let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let count = label("", &["dim", "count"]);
        count.set_hexpand(true);
        count.set_ellipsize(gtk::pango::EllipsizeMode::End);
        line.append(&count);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.add_css_class("actions");
        let take = gtk::Button::with_label("Take a shot");
        take.set_focus_on_click(false);
        describe(&take, "Close the drawer and pick a region (t, or Super+P)");
        buttons.append(&take);
        line.append(&buttons);

        let grid = gtk::FlowBox::new();
        grid.set_selection_mode(gtk::SelectionMode::None);
        grid.set_homogeneous(true);
        grid.set_min_children_per_line(2);
        grid.set_max_children_per_line(2);
        grid.set_row_spacing(8);
        grid.set_column_spacing(8);
        grid.set_valign(gtk::Align::Start);
        grid.add_css_class("shots");
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroll.set_propagate_natural_height(true);
        scroll.set_child(Some(&grid));

        let footer = Footer::new();
        footer.set_hints(&[
            ("\u{23ce}", "copy"),
            ("p", "path"),
            ("e", "edit"),
            ("o", "open"),
            ("/", "search"),
            ("Esc", ""),
        ]);

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
        panel.add_css_class("panel");
        panel.append(&header.root);
        panel.append(notice.widget());
        panel.append(&asks);
        panel.append(tabs.widget());
        panel.append(&search);
        panel.append(&line);
        panel.append(&scroll);
        panel.append(footer.widget());

        let mut options = Options::new("lineside", "Lineside");
        options.layer &= layer;
        options.join_drawers = layer;
        options.plain_size = (cfg.drawer.width as i32 + 48, 900);
        options.width = cfg.drawer.width;
        options.max_height = cfg.drawer.max_height;
        options.gap = cfg.drawer.gap;
        let drawer = Drawer::new(app, &panel, options);
        bar_anchor::look::install(
            drawer.window(),
            "lineside",
            APP_CSS,
            Some(lineside_core::paths::style_file()),
        );
        bar_anchor::look::set_font(cfg.theme.font.as_deref());
        if layer {
            drawer.set_presence(Presence::new(|open| {
                let _ = lineside_core::protocol::request(&Request::Presence { open });
            }));
        }
        let picker = Picker::new(app, etx.clone());
        let pins = Pins::new(app);

        let b = Rc::new(Board {
            drawer,
            picker,
            pins,
            tx,
            errors: etx,
            snap: RefCell::new(None),
            cfg: RefCell::new(cfg),
            online: Cell::new(false),
            header,
            notice,
            asks,
            tabs,
            view: Cell::new(View::Today),
            search,
            query: RefCell::new(String::new()),
            found: RefCell::new((String::new(), vec![])),
            count,
            take,
            scroll,
            grid,
            footer,
            tiles: RefCell::new(vec![]),
            selected: Cell::new(None),
            rendered: RefCell::new(String::new()),
            shelf: RefCell::new(vec![]),
            shelf_at: Cell::new(None),
            thumbs: ttx,
            queued: RefCell::new(HashSet::new()),
            shooting: Cell::new(!layer),
        });
        b.connect();
        b
    }

    fn connect(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        self.tabs.connect_selected(move |v| {
            if let Some(b) = w.upgrade() {
                b.set_view(v);
            }
        });
        let w = Rc::downgrade(self);
        self.search.connect_search_changed(move |e| {
            if let Some(b) = w.upgrade() {
                b.set_query(e.text().trim().to_string());
            }
        });
        let w = Rc::downgrade(self);
        self.search.connect_stop_search(move |e| {
            e.set_text("");
            if let Some(b) = w.upgrade() {
                GtkWindowExt::set_focus(b.drawer.window(), None::<&gtk::Widget>);
            }
        });
        // Enter in the search copies the first shot it found.
        let w = Rc::downgrade(self);
        self.search.connect_activate(move |_| {
            if let Some(b) = w.upgrade()
                && let Some(s) = b.selected_shot()
            {
                b.copy(&s);
            }
        });
        let w = Rc::downgrade(self);
        self.take.connect_clicked(move |_| {
            if let Some(b) = w.upgrade() {
                b.take_shot(None);
            }
        });
        let w = Rc::downgrade(self);
        keys::attach(self.drawer.window(), move |press| match w.upgrade() {
            Some(b) => b.key(press),
            None => glib::Propagation::Proceed,
        });
    }

    pub fn handle(self: &Rc<Self>, msg: Msg) {
        match msg {
            Msg::OtherDrawerOpened => {
                self.drawer.close(Close::OtherDrawer);
            }
            Msg::Link(Link::Up) => {
                self.drawer.reconnected();
            }
            Msg::Link(Link::Down) => {
                self.online.set(false);
                self.notice.set_offline(Some(
                    "Lineside's daemon is not running. Super+P starts it again.",
                ));
                // A pick needs the daemon to answer it.
                if self.picker.is_open() {
                    self.picker.end_any();
                }
            }
            Msg::Link(Link::Event(e)) => self.event(e),
            Msg::ConfigChanged => {
                let cfg = match Config::load() {
                    (cfg, None) => {
                        self.notice.set_standing(None);
                        cfg
                    }
                    (_, Some(e)) => {
                        self.notice.set_standing(Some((
                            &format!("Config problem, not applied: {e}"),
                            Tone::Error,
                        )));
                        self.cfg.borrow().clone()
                    }
                };
                bar_anchor::look::set_font(cfg.theme.font.as_deref());
                self.drawer
                    .set_geometry(cfg.drawer.width, cfg.drawer.max_height, cfg.drawer.gap);
                *self.cfg.borrow_mut() = cfg;
            }
            Msg::Error(e) => self.notice.flash(&e, Tone::Error, Tone::Error.lasts()),
            Msg::Thumb { id, path } => {
                self.queued.borrow_mut().remove(&id);
                for t in self.tiles.borrow().iter() {
                    if t.id == id {
                        t.pic.set_filename(Some(&path));
                    }
                    if let Some((b, pic)) = &t.before
                        && *b == id
                    {
                        pic.set_filename(Some(&path));
                    }
                }
            }
            Msg::Found { query, shots } => {
                if query == *self.query.borrow() {
                    *self.found.borrow_mut() = (query, shots);
                    self.selected.set(None);
                    self.render();
                }
            }
            Msg::Paired { after, result } => match result {
                Ok(path) => {
                    act::copy_image(&self.errors, &path);
                    self.footer.toast(
                        &format!("Copied #{after} with its before"),
                        Tone::Info,
                        widgets::TOAST,
                    );
                }
                Err(e) => self.notice.flash(&e, Tone::Error, Tone::Error.lasts()),
            },
            Msg::Shelf { kept, shots } => {
                self.shelf_at.set(Some(kept));
                *self.shelf.borrow_mut() = shots;
                if self.view.get() == View::Shelf {
                    self.rendered.borrow_mut().clear();
                    self.render();
                }
            }
        }
    }

    fn event(self: &Rc<Self>, e: Event) {
        match e {
            Event::Snapshot { snapshot } => self.load(*snapshot),
            Event::Show { anchor } => self.show(anchor),
            Event::Toggle { anchor } => match self.drawer.toggle(true) {
                ToggleAction::Hide => self.hide(),
                ToggleAction::Open | ToggleAction::Switch => self.show(anchor),
                ToggleAction::Ignore => {}
            },
            Event::Hide => self.hide(),
            Event::Pick { pick } => {
                self.drawer.close(Close::Asked);
                self.picker.open(*pick);
            }
            Event::EndPick { id } => self.picker.end(id),
            // The daemon is going away: so does everything it drew.
            Event::Pin { path, monitor } => {
                if let Err(e) = self
                    .pins
                    .open(std::path::Path::new(&path), monitor.as_deref())
                {
                    self.notice.flash(&e, Tone::Error, Tone::Error.lasts());
                }
            }
            Event::Quit => {
                self.picker.end_any();
                self.pins.close_all();
                self.drawer.exit(0);
            }
        }
    }

    pub fn load(self: &Rc<Self>, s: Snapshot) {
        if !self.online.replace(true) {
            self.notice.set_offline(None);
        }
        *self.snap.borrow_mut() = Some(s);
        if self.drawer.is_open() {
            self.render();
        }
    }

    pub fn show(self: &Rc<Self>, anchor: Option<Anchor>) {
        let w = Rc::downgrade(self);
        let opening = self.drawer.open(anchor, move |_| {
            if let Some(b) = w.upgrade() {
                b.render();
            }
        });
        if opening == Opening::Fresh {
            self.selected.set(None);
            self.scroll.vadjustment().set_value(0.0);
            self.rendered.borrow_mut().clear();
            self.render();
        }
    }

    fn hide(self: &Rc<Self>) {
        self.drawer.close(Close::Asked);
    }

    pub fn set_view(self: &Rc<Self>, v: View) {
        self.view.set(v);
        self.tabs.select(v);
        self.selected.set(None);
        self.scroll.vadjustment().set_value(0.0);
        self.render();
    }

    /// A new search: the whole shelf is read for it off the GTK thread.
    fn set_query(self: &Rc<Self>, query: String) {
        if *self.query.borrow() == query {
            return;
        }
        *self.query.borrow_mut() = query.clone();
        self.selected.set(None);
        self.scroll.vadjustment().set_value(0.0);
        if query.is_empty() {
            self.render();
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let shots =
                match lineside_core::store::Store::open_read(&lineside_core::paths::db_file()) {
                    Ok(Some(store)) => store
                        .query(&lineside_core::store::Query {
                            text: Some(query.clone()),
                            limit: SHELF_ROWS,
                            ..Default::default()
                        })
                        .unwrap_or_default(),
                    _ => vec![],
                };
            let _ = tx.send_blocking(Msg::Found { query, shots });
        });
    }

    /// Types `words` into the search, for screenshots.
    pub fn search_for(&self, words: &str) {
        self.search.set_text(words);
    }

    fn search_active(&self) -> bool {
        self.search.has_focus() || !self.search.text().is_empty()
    }

    /// The shots the current view shows, newest first: a search's, while
    /// one is typed.
    fn shown(&self) -> Vec<Shot> {
        let query = self.query.borrow().clone();
        if !query.is_empty() {
            let found = self.found.borrow();
            return if found.0 == query {
                found.1.clone()
            } else {
                vec![]
            };
        }
        let snap = self.snap.borrow();
        let Some(s) = snap.as_ref() else {
            return vec![];
        };
        match self.view.get() {
            View::Today => {
                let start = time::start_of_day(s.now);
                s.shots.iter().filter(|x| x.at >= start).cloned().collect()
            }
            View::Week => s.shots.clone(),
            View::Shelf => self.shelf.borrow().clone(),
        }
    }

    /// Reads the whole shelf when it changed since the last read.
    fn want_shelf(&self) {
        let kept = self.snap.borrow().as_ref().map(|s| s.kept).unwrap_or(0);
        if self.shooting.get() || self.shelf_at.get() == Some(kept) {
            if self.shooting.get() {
                *self.shelf.borrow_mut() = self
                    .snap
                    .borrow()
                    .as_ref()
                    .map(|s| s.shots.clone())
                    .unwrap_or_default();
            }
            return;
        }
        self.shelf_at.set(Some(kept));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let shots =
                match lineside_core::store::Store::open_read(&lineside_core::paths::db_file()) {
                    Ok(Some(store)) => store
                        .query(&lineside_core::store::Query {
                            limit: SHELF_ROWS,
                            ..Default::default()
                        })
                        .unwrap_or_default(),
                    _ => vec![],
                };
            let _ = tx.send_blocking(Msg::Shelf { kept, shots });
        });
    }

    fn render(self: &Rc<Self>) {
        let snap = self.snap.borrow().clone();
        let Some(s) = snap else {
            self.header.set_sub("waiting for the daemon");
            return;
        };
        if self.view.get() == View::Shelf {
            self.want_shelf();
        }
        self.render_header(&s);
        self.render_asks(&s);
        let today = s
            .shots
            .iter()
            .filter(|x| x.at >= time::start_of_day(s.now))
            .count() as u32;
        self.tabs
            .set_badge(View::Today, (today > 0).then_some(today), false);
        let shown = self.shown();
        let query = self.query.borrow().clone();
        let searched = !query.is_empty() && self.found.borrow().0 == query;
        let quoted = format!("\u{201c}{query}\u{201d}");
        self.count.set_text(&match (self.view.get(), shown.len()) {
            (_, 0) if searched => format!("No shot shows {quoted}"),
            (_, 0) if !query.is_empty() => "Searching\u{2026}".into(),
            (_, 1) if searched => format!("1 shot shows {quoted}"),
            (_, n) if searched && n >= SHELF_ROWS => {
                format!("The newest {n} shots showing {quoted}")
            }
            (_, n) if searched => format!("{n} shots show {quoted}"),
            (_, 0) => String::new(),
            (View::Shelf, n) if (n as u64) < s.kept => format!("The newest {n} of {}", s.kept),
            (_, 1) => "1 shot".into(),
            (_, n) => format!("{n} shots"),
        });
        let mut sig = format!("{:?}|{}|{}|", self.view.get(), s.asks.len(), query);
        for x in &shown {
            sig.push_str(&format!(
                "{}:{}:{:?}:{}:{:?},",
                x.id, x.at, x.asked, x.keep, x.pair
            ));
        }
        if *self.rendered.borrow() != sig {
            *self.rendered.borrow_mut() = sig;
            self.build_grid(&shown, !s.asks.is_empty());
        }
        if let Some(id) = self.selected.get()
            && !shown.iter().any(|x| x.id == id)
        {
            self.selected.set(None);
        }
        self.mark_selected();
    }

    fn render_header(&self, s: &Snapshot) {
        let (status, chip) = match s.level {
            Level::Amber => (Status::Caution, "agent waiting"),
            Level::Frost => (Status::Frost, "new shot"),
            Level::Quiet => (Status::Idle, "quiet"),
        };
        let (status, chip) = if s.picking {
            (Status::Frost, "picking")
        } else {
            (status, chip)
        };
        self.header.set_tone(status, chip);
        self.header
            .set_sub(&format!("{} today \u{b7} {} kept", s.today, s.kept));
    }

    fn render_asks(self: &Rc<Self>, s: &Snapshot) {
        widgets::clear(&self.asks);
        self.asks.set_visible(!s.asks.is_empty());
        for a in &s.asks {
            self.asks.append(&self.ask_card(a, s.now));
        }
    }

    fn ask_card(self: &Rc<Self>, a: &Ask, now: u64) -> gtk::Box {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("tile");
        root.add_css_class("caution");
        root.add_css_class("ask");
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let who = label(
            &format!("An agent in {} asked for a shot", a.place()),
            &["name"],
        );
        who.set_hexpand(true);
        who.set_ellipsize(gtk::pango::EllipsizeMode::End);
        head.append(&who);
        head.append(&label(&time::ago(now, a.at), &["sub", "time"]));
        root.append(&head);
        root.append(&wrapped(&a.what, &["sub", "what"], Some(3)));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.add_css_class("actions");
        let take = gtk::Button::with_label("Take it  Super+P");
        take.add_css_class("primary");
        take.set_focus_on_click(false);
        describe(&take, "Close the drawer and pick a region for this ask (t)");
        let (w, id) = (Rc::downgrade(self), a.id);
        take.connect_clicked(move |_| {
            if let Some(b) = w.upgrade() {
                b.take_shot(Some(id));
            }
        });
        let pick = gtk::Button::with_label("Send selected");
        pick.set_focus_on_click(false);
        describe(&pick, "Send the selected shot from the shelf (a)");
        let (w, id) = (Rc::downgrade(self), a.id);
        pick.connect_clicked(move |_| {
            if let Some(b) = w.upgrade() {
                b.send_to(Some(id));
            }
        });
        let decline = gtk::Button::with_label("Decline");
        decline.set_focus_on_click(false);
        describe(&decline, "Tell the agent no shot is coming");
        let (errors, id) = (self.errors.clone(), a.id);
        decline.connect_clicked(move |_| act::send(&errors, Request::Decline { ask: id }));
        row.append(&take);
        row.append(&pick);
        row.append(&decline);
        root.append(&row);
        root
    }

    fn build_grid(self: &Rc<Self>, shown: &[Shot], asking: bool) {
        while let Some(c) = self.grid.first_child() {
            self.grid.remove(&c);
        }
        self.tiles.borrow_mut().clear();
        if shown.is_empty() {
            let text = match self.view.get() {
                View::Today => "No shots yet today. Super+P takes one.",
                View::Week => "No shots this week.",
                View::Shelf => "The shelf is empty.",
            };
            let child = gtk::FlowBoxChild::new();
            child.set_focusable(false);
            child.set_child(Some(&widgets::empty(text)));
            self.grid.set_min_children_per_line(1);
            self.grid.insert(&child, -1);
            return;
        }
        self.grid.set_min_children_per_line(2);
        let now = self.snap.borrow().as_ref().map(|s| s.now).unwrap_or(0);
        for s in shown {
            let (root, pic, before) = self.tile(s, now, asking);
            let child = gtk::FlowBoxChild::new();
            child.set_focusable(false);
            child.set_child(Some(&root));
            self.grid.insert(&child, -1);
            self.tiles.borrow_mut().push(Tile {
                id: s.id,
                root,
                pic,
                before,
            });
        }
    }

    fn tile(
        self: &Rc<Self>,
        s: &Shot,
        now: u64,
        asking: bool,
    ) -> (gtk::Box, gtk::Picture, Option<(u64, gtk::Picture)>) {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 5);
        root.add_css_class("tile");
        root.add_css_class("shot");
        let picture = |w: i32| {
            let pic = gtk::Picture::new();
            pic.set_content_fit(gtk::ContentFit::Cover);
            pic.set_size_request(w, THUMB_H);
            pic.set_can_shrink(true);
            pic.set_hexpand(true);
            pic.add_css_class("thumb");
            pic
        };
        // A retake shows the shot it repeats beside it, half and half.
        let before = s.pair.map(|id| {
            let pic = picture(THUMB_W / 2);
            pic.add_css_class("before");
            pic.set_alternative_text(Some(&format!("Before: #{id}")));
            self.set_before_thumb(id, &pic);
            (id, pic)
        });
        let pic = picture(if before.is_some() {
            THUMB_W / 2
        } else {
            THUMB_W
        });
        pic.set_alternative_text(Some(&s.caption()));
        self.set_thumb(s, &pic);
        // Every thumbnail the same shape, whatever the shot's.
        let frame = gtk::AspectFrame::new(0.5, 0.5, THUMB_W as f32 / THUMB_H as f32, false);
        match &before {
            Some((_, b)) => {
                let both = gtk::Box::new(gtk::Orientation::Horizontal, 2);
                both.set_homogeneous(true);
                both.add_css_class("pair");
                both.append(b);
                both.append(&pic);
                frame.set_child(Some(&both));
            }
            None => frame.set_child(Some(&pic)),
        }
        frame.set_overflow(gtk::Overflow::Hidden);
        root.append(&frame);
        let caption = label(&s.caption(), &["name"]);
        caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption.set_xalign(0.0);
        root.append(&caption);
        let mut sub = format!(
            "#{} \u{b7} {} \u{b7} {}\u{d7}{}",
            s.id,
            time::ago(now, s.at),
            s.width,
            s.height
        );
        if let Some(before) = s.pair {
            sub.push_str(&format!(" \u{b7} after #{before}"));
        }
        if let Some(to) = &s.asked {
            sub.push_str(&format!(" \u{b7} sent to {to}"));
        }
        if s.keep {
            sub.push_str(" \u{b7} kept");
        }
        let sub = label(&sub, &["sub"]);
        sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        sub.set_xalign(0.0);
        root.append(&sub);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.add_css_class("actions");
        let mut buttons: Vec<(&str, &str, Box<ShotAction>)> = vec![
            (
                "Copy",
                "Copy the picture (Enter)",
                Box::new(|b, s| b.copy(s)),
            ),
            ("Path", "Copy its path (p)", Box::new(|b, s| b.copy_path(s))),
            ("Edit", "Edit it (e)", Box::new(|b, s| b.edit(s))),
            (
                "Pin",
                "Pin it on screen above everything (n)",
                Box::new(|b, s| b.pin(s)),
            ),
        ];
        if s.pair.is_some() {
            buttons.insert(
                1,
                (
                    "Pair",
                    "Copy before and after as one picture (b)",
                    Box::new(|b, s| b.copy_pair(s)),
                ),
            );
        }
        if asking {
            buttons.push((
                "Send",
                "Send it to the agent that asked (a)",
                Box::new(|b, s| {
                    b.selected.set(Some(s.id));
                    b.send_to(None);
                }),
            ));
        }
        for (text, tip, f) in buttons {
            let btn = gtk::Button::with_label(text);
            btn.set_focus_on_click(false);
            describe(&btn, tip);
            if text == "Send" {
                btn.add_css_class("primary");
            }
            let (w, shot) = (Rc::downgrade(self), s.clone());
            btn.connect_clicked(move |_| {
                if let Some(b) = w.upgrade() {
                    f(&b, &shot);
                }
            });
            row.append(&btn);
        }
        root.append(&row);
        let click = gtk::GestureClick::new();
        let (w, shot) = (Rc::downgrade(self), s.clone());
        click.connect_released(move |_, n, _, _| {
            if let Some(b) = w.upgrade() {
                b.selected.set(Some(shot.id));
                b.mark_selected();
                if n == 2 {
                    act::open_file(&b.errors, &shot.path_buf());
                }
            }
        });
        pic.add_controller(click);
        pic.add_controller(act::drag_source(s.path_buf()));
        (root, pic, before)
    }

    /// The thumbnail of a retake's before: from the shots at hand, else
    /// the cached one, else read from the index.
    fn set_before_thumb(&self, id: u64, pic: &gtk::Picture) {
        let known = {
            let snap = self.snap.borrow();
            snap.as_ref()
                .and_then(|s| s.shots.iter().find(|x| x.id == id).cloned())
                .or_else(|| self.shelf.borrow().iter().find(|x| x.id == id).cloned())
        };
        if let Some(s) = known {
            self.set_thumb(&s, pic);
            return;
        }
        let thumb = lineside_core::frame::thumb_path(id);
        if thumb.exists() {
            pic.set_filename(Some(&thumb));
            return;
        }
        if self.shooting.get() || !self.queued.borrow_mut().insert(id) {
            return;
        }
        let thumbs = self.thumbs.clone();
        std::thread::spawn(move || {
            if let Ok(Some(store)) =
                lineside_core::store::Store::open_read(&lineside_core::paths::db_file())
                && let Ok(Some(s)) = store.get(id)
            {
                let _ = thumbs.send((id, s.path_buf()));
            }
        });
    }

    /// Copies a retake and the shot it repeats as one picture, joined off
    /// the GTK thread.
    fn copy_pair(&self, s: &Shot) {
        let Some(before) = s.pair else {
            self.notice
                .flash("That shot is not a retake", Tone::Info, Tone::Info.lasts());
            return;
        };
        let (tx, after, after_path) = (self.tx.clone(), s.id, s.path_buf());
        std::thread::spawn(move || {
            let result = (|| -> Result<PathBuf, String> {
                let store =
                    lineside_core::store::Store::open_read(&lineside_core::paths::db_file())
                        .map_err(|e| format!("{e:#}"))?
                        .ok_or("no shelf yet")?;
                let b = store
                    .get(before)
                    .map_err(|e| format!("{e:#}"))?
                    .filter(|b| b.path_buf().exists())
                    .ok_or(format!("#{before}, the before, is gone"))?;
                lineside_core::frame::ensure_pair((before, &b.path_buf()), (after, &after_path))
                    .map_err(|e| format!("{e:#}"))
            })();
            let _ = tx.send_blocking(Msg::Paired { after, result });
        });
    }

    fn set_thumb(&self, s: &Shot, pic: &gtk::Picture) {
        let thumb = lineside_core::frame::thumb_path(s.id);
        let fresh = |p: &std::path::Path| {
            let m = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
            matches!((m(p), m(&s.path_buf())), (Some(t), Some(f)) if t >= f)
        };
        if fresh(&thumb) {
            pic.set_filename(Some(&thumb));
        } else if self.shooting.get() {
            pic.set_filename(Some(&s.path_buf()));
        } else if self.queued.borrow_mut().insert(s.id) {
            let _ = self.thumbs.send((s.id, s.path_buf()));
        }
    }

    fn mark_selected(&self) {
        let sel = self.selected.get();
        for t in self.tiles.borrow().iter() {
            set_class(&t.root, "selected", Some(t.id) == sel);
        }
    }

    /// Moves the selection by `by` and scrolls it into view.
    fn step(&self, by: i32) {
        let ids: Vec<u64> = self.tiles.borrow().iter().map(|t| t.id).collect();
        if ids.is_empty() {
            return;
        }
        let at = self
            .selected
            .get()
            .and_then(|id| ids.iter().position(|i| *i == id));
        let next = match at {
            None => 0,
            Some(i) => (i as i32 + by).clamp(0, ids.len() as i32 - 1) as usize,
        };
        self.selected.set(Some(ids[next]));
        self.mark_selected();
        if let Some(t) = self.tiles.borrow().get(next)
            && let Some(r) = t.root.compute_bounds(&self.grid)
        {
            let adj = self.scroll.vadjustment();
            let top = r.y() as f64 - 8.0;
            let bottom = (r.y() + r.height()) as f64 + 8.0;
            adj.set_value(widgets::reveal(adj.value(), adj.page_size(), top, bottom));
        }
    }

    /// The selected shot, else the newest shown.
    fn selected_shot(&self) -> Option<Shot> {
        let shown = self.shown();
        match self.selected.get() {
            Some(id) => shown.into_iter().find(|s| s.id == id),
            None => shown.into_iter().next(),
        }
    }

    /// Pins a shot through the daemon, which picks the focused monitor; the
    /// drawer closes so the pin is seen.
    fn pin(&self, s: &Shot) {
        act::send(
            &self.errors,
            Request::Pin {
                id: Some(s.id),
                session: None,
            },
        );
        self.drawer.close(Close::Asked);
    }

    /// Flips a shot's keep mark; refreshes the shelf and search results so
    /// the label updates immediately.
    fn keep(self: &Rc<Self>, s: &Shot) {
        let on = !s.keep;
        act::send(&self.errors, Request::Keep { id: s.id, on });
        self.shelf_at.set(None);
        let mut changed = false;
        for x in self.found.borrow_mut().1.iter_mut() {
            if x.id == s.id {
                x.keep = on;
                changed = true;
            }
        }
        if changed && !self.query.borrow().is_empty() {
            self.render();
        }
        let msg = if s.keep {
            format!("#{} is no longer kept", s.id)
        } else {
            format!("Kept #{}: tidy rules pass it by", s.id)
        };
        self.footer.toast(&msg, Tone::Info, widgets::TOAST);
    }

    fn copy(&self, s: &Shot) {
        act::copy_image(&self.errors, &s.path_buf());
        self.footer
            .toast(&format!("Copied #{}", s.id), Tone::Info, widgets::TOAST);
    }

    fn copy_path(&self, s: &Shot) {
        act::copy_text(&self.errors, &s.path);
        self.footer.toast(
            &format!("Copied {}", lineside_core::paths::tilde(&s.path_buf())),
            Tone::Info,
            widgets::TOAST,
        );
    }

    fn edit(self: &Rc<Self>, s: &Shot) {
        act::edit(&self.errors, &self.cfg.borrow(), &s.path_buf());
        self.hide();
    }

    /// Closes the drawer and takes a region shot, for an ask or not.
    fn take_shot(self: &Rc<Self>, answer: Option<u64>) {
        self.hide();
        act::send_waiting(
            &self.errors,
            Request::Capture {
                mode: Mode::Region,
                now: false,
                delay_ms: 0,
                answer,
                session: lineside_core::protocol::Session::current(),
            },
        );
    }

    /// Sends the selected shot to an ask (`which`, else the oldest).
    fn send_to(self: &Rc<Self>, which: Option<u64>) {
        let asks = self
            .snap
            .borrow()
            .as_ref()
            .map(|s| s.asks.clone())
            .unwrap_or_default();
        let Some(ask) = which.or(asks.first().map(|a| a.id)) else {
            self.notice.flash(
                "No agent is waiting for a shot",
                Tone::Info,
                Tone::Info.lasts(),
            );
            return;
        };
        let Some(shot) = self.selected_shot() else {
            self.notice.flash(
                "Select a shot to send first",
                Tone::Info,
                Tone::Info.lasts(),
            );
            return;
        };
        act::send(&self.errors, Request::Answer { ask, shot: shot.id });
        self.footer.toast(
            &format!("Sent #{} to the agent", shot.id),
            Tone::Info,
            widgets::TOAST,
        );
    }

    fn nav_keys(&self) -> NavKeys {
        NavKeys {
            tabs: View::ALL.len(),
            filter: true,
            nested: self.search_active(),
            typing: false,
        }
    }

    fn key(self: &Rc<Self>, press: Press) -> glib::Propagation {
        if let Some(nav) = press.nav(self.nav_keys()) {
            match nav {
                Nav::Back if self.search_active() => {
                    self.search.set_text("");
                    GtkWindowExt::set_focus(self.drawer.window(), None::<&gtk::Widget>);
                }
                Nav::Close | Nav::Back => {
                    self.drawer.close(Close::Escape);
                }
                Nav::Tab(i) => {
                    if let Some(v) = self.tabs.nth(i) {
                        self.set_view(v);
                    }
                }
                Nav::NextTab | Nav::PrevTab => {
                    let by = if nav == Nav::NextTab { 1 } else { -1 };
                    if let Some(v) = self.tabs.step(by) {
                        self.set_view(v);
                    }
                }
                Nav::Filter => {
                    self.search.grab_focus();
                }
            }
            return glib::Propagation::Stop;
        }
        // Typing in the search: letters are words, Down goes to the shots.
        if press.in_entry {
            if press.key == gdk::Key::Down {
                GtkWindowExt::set_focus(self.drawer.window(), None::<&gtk::Widget>);
                self.step(0);
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        let shot = || self.selected_shot();
        match press.key {
            gdk::Key::Right | gdk::Key::l => self.step(1),
            gdk::Key::Left | gdk::Key::h => self.step(-1),
            gdk::Key::Down | gdk::Key::j => self.step(2),
            gdk::Key::Up | gdk::Key::k => self.step(-2),
            gdk::Key::Return | gdk::Key::KP_Enter if press.fresh => {
                if let Some(s) = shot() {
                    self.copy(&s);
                }
            }
            gdk::Key::p => {
                if let Some(s) = shot() {
                    self.copy_path(&s);
                }
            }
            gdk::Key::e => {
                if let Some(s) = shot() {
                    self.edit(&s);
                }
            }
            gdk::Key::b => {
                if let Some(s) = shot() {
                    self.copy_pair(&s);
                }
            }
            gdk::Key::n => {
                if let Some(s) = shot() {
                    self.pin(&s);
                }
            }
            gdk::Key::K => {
                if let Some(s) = shot() {
                    self.keep(&s);
                }
            }
            gdk::Key::o => {
                if let Some(s) = shot() {
                    act::open_file(&self.errors, &s.path_buf());
                }
            }
            gdk::Key::a => self.send_to(None),
            gdk::Key::t => {
                let first = self
                    .snap
                    .borrow()
                    .as_ref()
                    .and_then(|s| s.asks.first().map(|a| a.id));
                self.take_shot(first);
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// Screenshot mode: opens on `view` and saves the panel.
    pub fn shoot(self: &Rc<Self>, out: PathBuf, app: gtk::Application) {
        self.drawer
            .shoot(out, std::time::Duration::from_millis(400), app);
    }
}
