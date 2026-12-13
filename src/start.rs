//! The start drop: recent projects as beads (newest first, type to filter,
//! right-click → Remove from list), **Open folder…** and **Connect to
//! server…** (the server pages live in `servers.rs`). Opening a project closes
//! the start drop; starting Safyre Code again brings it back.

use crate::fit::Place;
use crate::fs::{ProjectFs, local::LocalFs, remote::RemoteFs};
use crate::layout::{self, LABEL_H, Outline, Rect, START_PITCH};
use crate::location::Location;
use crate::projects::{Project, Store};
use crate::ssh::Conn;
use crate::window::{ProjectWindow, Shared};
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

/// One recent project as the start drop shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeadInfo {
    pub loc: Location,
    pub name: String,
    /// Server projects show their host under the name.
    pub host: Option<String>,
    /// False: the bead says "Not found" and only offers Remove from list.
    pub found: bool,
}

/// Beads newest first. `check` says whether a project's folder is still there.
pub fn beads(store: &Store, check: &dyn Fn(&Location) -> bool) -> Vec<BeadInfo> {
    store
        .recent()
        .into_iter()
        .map(|p| BeadInfo {
            loc: p.location.clone(),
            name: p.location.display_name(),
            host: p.location.host().map(String::from),
            found: store.exists(p, check),
        })
        .collect()
}

/// Type-to-filter: the typed words match the folder name or the host,
/// ignoring case. Nothing typed matches everything.
pub fn filter_matches(bead: &BeadInfo, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty()
        || bead.name.to_lowercase().contains(&q)
        || bead.host.as_deref().is_some_and(|h| h.to_lowercase().contains(&q))
}

/// Local folders are checked on disk. Server beads count as found: checking
/// them would wait on the network before the drop can show.
pub fn folder_there(loc: &Location) -> bool {
    match loc {
        Location::Local(p) => p.is_dir(),
        Location::Remote { .. } => true,
    }
}

/// Open (or bring forward) a project's drop.
pub fn open_project(app: &gtk::Application, shared: &Shared, loc: &Location, fs: Rc<dyn ProjectFs>) -> ProjectWindow {
    if let Some(w) = ProjectWindow::find(loc) {
        w.present();
        return w;
    }
    // `open` marks it opened; a new project starts with default panes
    let known = shared.store.borrow_mut().get_mut(loc).map(|p| p.clone());
    let project = known.unwrap_or_else(|| Project {
        location: loc.clone(),
        last_opened: 0,
        run_command: None,
        open_tabs: Vec::new(),
        panes: Default::default(),
        ai: None,
    });
    let w = ProjectWindow::open(app, &project, fs, shared.clone());
    w.present();
    w
}

/// Pages `servers.rs` adds to the start drop.
const SERVER_PAGES: [&str; 3] = ["hosts", "add", "picker"];

thread_local! {
    static CURRENT: RefCell<Option<StartDrop>> = const { RefCell::new(None) };
}

/// Show the start drop: brings the open one forward (with a fresh list), or
/// makes a new one.
pub fn show(app: &gtk::Application, shared: &Shared) -> StartDrop {
    if let Some(d) = CURRENT.with(|c| c.borrow().clone()) {
        d.show_projects();
        d.window().present();
        return d;
    }
    let d = StartDrop::new(app, shared);
    CURRENT.with(|c| *c.borrow_mut() = Some(d.clone()));
    d.window().present();
    d
}

/// The start drop showing now, if any (as it is: no page change).
pub fn current() -> Option<StartDrop> {
    CURRENT.with(|c| c.borrow().clone())
}

/// A start drop that may have been closed.
#[derive(Clone)]
pub struct WeakDrop(std::rc::Weak<Inner>);

impl WeakDrop {
    pub fn upgrade(&self) -> Option<StartDrop> {
        self.0.upgrade().map(|inner| StartDrop { inner })
    }
}

#[derive(Clone)]
pub struct StartDrop {
    inner: Rc<Inner>,
}

struct Inner {
    app: gtk::Application,
    shared: Shared,
    window: gtk::ApplicationWindow,
    stack: gtk::Stack,
    search: gtk::SearchEntry,
    /// The project beads, each placed in the curve's rows…
    placed: RefCell<Vec<gtk::Button>>,
    /// …or, when there are more than places, all of them in a scrolled list.
    flow: gtk::FlowBox,
    scroll: gtk::ScrolledWindow,
    /// The projects page: never rebuilt, so bead menus hang off it.
    page: Place,
    /// The window's content: the pages, and the status line over them.
    root: Place,
    /// meniscus's outline for this drop (None: the inscribed circle).
    outline: Cell<Option<Outline>>,
    empty: gtk::Label,
    status: gtk::Label,
    beads: RefCell<Vec<BeadInfo>>,
}

impl StartDrop {
    fn new(app: &gtk::Application, shared: &Shared) -> StartDrop {
        let title = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        title.add_css_class("start-head");
        title.set_halign(gtk::Align::Center);
        let dot = gtk::Label::new(Some("●"));
        dot.add_css_class("project-dot");
        let name = gtk::Label::new(Some("Safyre Code"));
        name.add_css_class("start-title");
        title.append(&dot);
        title.append(&name);
        let handle = gtk::WindowHandle::new();
        handle.set_child(Some(&title));

        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Type to find a project"));
        search.add_css_class("start-search");
        let flow = gtk::FlowBox::new();
        flow.add_css_class("start-beads");
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_max_children_per_line(12);
        flow.set_valign(gtk::Align::Start);
        flow.set_halign(gtk::Align::Center);
        flow.set_column_spacing(0);
        flow.set_row_spacing(8);
        let empty = gtk::Label::new(None);
        empty.add_css_class("placeholder");
        empty.set_wrap(true);
        empty.set_justify(gtk::Justification::Center);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&flow)
            .build();
        let open = gtk::Button::with_label("Open folder…");
        let connect = gtk::Button::with_label("Connect to server…");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_halign(gtk::Align::Center);
        row.set_valign(gtk::Align::Center);
        row.add_css_class("start-actions");
        for b in [&open, &connect] {
            b.add_css_class("bead");
            b.add_css_class("start-action");
            row.append(b);
        }
        // placed by layout::start (the placer is set below)
        let projects = Place::new(|_, _, _| Vec::new());
        for c in [handle.upcast_ref::<gtk::Widget>(), search.upcast_ref(), scroll.upcast_ref(), empty.upcast_ref(), row.upcast_ref()] {
            projects.add(c);
        }

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.add_named(&projects, Some("projects"));
        let status = gtk::Label::new(None);
        status.add_css_class("start-status");
        status.set_wrap(true);
        status.set_justify(gtk::Justification::Center);
        status.set_visible(false);
        let root = Place::new(|_, _, _| Vec::new());
        root.add_css_class("start");
        root.add(&stack);
        root.add(&status);

        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Safyre Code")
            .default_width(760)
            .default_height(520)
            // meniscus draws the drop: no title strip.
            .decorated(false)
            .child(&root)
            .build();
        crate::style::adopt(&window);

        let d = StartDrop {
            inner: Rc::new(Inner {
                app: app.clone(),
                shared: shared.clone(),
                window: window.clone(),
                stack: stack.clone(),
                search: search.clone(),
                placed: RefCell::new(Vec::new()),
                flow,
                scroll: scroll.clone(),
                page: projects.clone(),
                root: root.clone(),
                outline: Cell::new(None),
                empty,
                status,
                beads: RefCell::new(Vec::new()),
            }),
        };
        let w = d.downgrade();
        root.set_placer(move |width, height, o| match w.upgrade() {
            Some(d) => d.place_root(width, height, o),
            None => Vec::new(),
        });
        let (w, parts) = (d.downgrade(), (handle, search.clone(), row));
        projects.set_placer(move |width, height, o| match w.upgrade() {
            Some(d) => d.place_projects(width, height, o, &parts),
            None => Vec::new(),
        });
        let w = d.downgrade();
        search.connect_search_changed(move |_| {
            if let Some(d) = w.upgrade() {
                d.fill();
            }
        });
        // Enter opens the first project that matches
        let w = d.downgrade();
        search.connect_activate(move |e| {
            let Some(d) = w.upgrade() else { return };
            let first = d.inner.beads.borrow().iter().find(|b| b.found && filter_matches(b, &e.text())).cloned();
            if let Some(b) = first {
                d.open_bead(&b);
            }
        });
        let w = d.downgrade();
        open.connect_clicked(move |_| {
            if let Some(d) = w.upgrade() {
                d.pick_folder();
            }
        });
        let w = d.downgrade();
        connect.connect_clicked(move |_| {
            if let Some(d) = w.upgrade() {
                crate::servers::show_hosts(&d);
            }
        });
        // typing anywhere on the projects page goes to the filter
        let w = d.downgrade();
        stack.connect_visible_child_name_notify(move |st| {
            if let Some(d) = w.upgrade() {
                let on = st.visible_child_name().as_deref() == Some("projects");
                d.inner.root.queue_allocate();
                d.inner.search.set_key_capture_widget(on.then_some(&d.inner.window));
            }
        });
        search.set_key_capture_widget(Some(&window));
        GtkWindowExt::set_focus(&window, Some(&search));
        // Not `destroy`: this registry holds the window, so that would never
        // fire. Closing drops the registry's hold and the drop goes away.
        window.connect_close_request(|_| {
            CURRENT.with(|c| *c.borrow_mut() = None);
            glib::Propagation::Proceed
        });
        d.refresh();
        // meniscus's number for this drop: it is presented next
        let w = d.downgrade();
        let n = crate::fit::number(move |o| {
            if let Some(d) = w.upgrade() {
                d.set_outline(o);
            }
        });
        window.connect_destroy(move |_| crate::fit::forget(n));
        d
    }

    /// The curve meniscus draws this drop in: every page is laid out inside it.
    fn set_outline(&self, o: Outline) {
        self.inner.outline.set(Some(o));
        self.inner.root.set_outline(o);
        let mut c = self.inner.stack.first_child();
        while let Some(page) = c {
            if let Ok(p) = page.clone().downcast::<Place>() {
                p.set_outline(o);
            }
            c = page.next_sibling();
        }
    }

    /// The pages fill the drop; the status line goes where the page in front
    /// left room for it (as narrow as its text).
    fn place_root(&self, w: f64, h: f64, o: Outline) -> Vec<(gtk::Widget, Rect)> {
        let i = &self.inner;
        let mut out = vec![(i.stack.clone().upcast(), Rect { x: 0.0, y: 0.0, w, h })];
        if i.status.is_visible() {
            let line = if i.stack.visible_child_name().as_deref() == Some("projects") {
                layout::start_with(w, h, o, i.placed.borrow().len(), true).status
            } else {
                layout::inset(w, h, o, true).1
            };
            if let Some(r) = line {
                let (_, nat, _, _) = i.status.measure(gtk::Orientation::Horizontal, -1);
                let pw = (f64::from(nat) + 2.0).min(r.w);
                out.push((i.status.clone().upcast(), Rect { x: r.x + (r.w - pw) / 2.0, w: pw, ..r }));
            }
        }
        out
    }

    /// Lay every page out again (the status line came or went).
    fn relayout(&self) {
        self.inner.root.queue_allocate();
        let mut c = self.inner.stack.first_child();
        while let Some(page) = c {
            page.queue_allocate();
            if let Some(inner) = page.first_child() {
                inner.queue_allocate();
            }
            c = page.next_sibling();
        }
        self.inner.page.queue_allocate();
    }

    /// The projects page: title, search, beads and buttons from `layout::start`.
    fn place_projects(&self, w: f64, h: f64, o: Outline, parts: &(gtk::WindowHandle, gtk::SearchEntry, gtk::Box)) -> Vec<(gtk::Widget, Rect)> {
        let i = &self.inner;
        let placed = i.placed.borrow();
        let l = layout::start_with(w, h, o, placed.len(), i.status.is_visible());
        let mut out: Vec<(gtk::Widget, Rect)> =
            vec![(parts.0.clone().upcast(), l.title), (parts.1.clone().upcast(), l.search), (parts.2.clone().upcast(), l.buttons)];
        if i.empty.is_visible() {
            out.push((i.empty.clone().upcast(), l.bead_area));
        } else if l.scroll {
            out.push((i.scroll.clone().upcast(), l.bead_area));
        } else {
            for (b, c) in placed.iter().zip(&l.beads) {
                let cell = Rect { x: c.x - START_PITCH / 2.0, y: c.y - c.r, w: START_PITCH, h: 2.0 * c.r + LABEL_H };
                out.push((b.clone().upcast(), cell));
            }
        }
        out
    }

    pub fn downgrade(&self) -> WeakDrop {
        WeakDrop(Rc::downgrade(&self.inner))
    }

    pub fn window(&self) -> gtk::ApplicationWindow {
        self.inner.window.clone()
    }
    pub fn app(&self) -> gtk::Application {
        self.inner.app.clone()
    }
    pub fn shared(&self) -> Shared {
        self.inner.shared.clone()
    }

    /// The drop's pages: "projects" plus the server pages `servers.rs` adds.
    pub fn stack(&self) -> gtk::Stack {
        self.inner.stack.clone()
    }

    /// Put a page in (replacing one of the same name) and show it.
    pub fn show_page(&self, name: &str, page: &impl IsA<gtk::Widget>) {
        let st = &self.inner.stack;
        if let Some(old) = st.child_by_name(name) {
            st.remove(&old);
        }
        // a page of plain boxes goes in the biggest rectangle inside the curve
        let page = page.clone().upcast::<gtk::Widget>();
        let inset = Place::new({
            let page = page.clone();
            let status = self.inner.status.clone();
            move |w, h, o| vec![(page.clone(), layout::inset(w, h, o, status.is_visible()).0)]
        });
        inset.add(&page);
        if let Some(o) = self.inner.outline.get() {
            inset.set_outline(o);
        }
        st.add_named(&inset, Some(name));
        st.set_visible_child_name(name);
    }

    /// Back to the project beads (list read again).
    pub fn show_projects(&self) {
        self.set_status(None, false);
        self.refresh();
        self.inner.stack.set_visible_child_name("projects");
        self.inner.search.grab_focus();
        // the server pages (and the picker's connection) go; not while the
        // Back press that got us here is still being handled
        let st = self.inner.stack.downgrade();
        glib::idle_add_local_once(move || {
            let Some(st) = st.upgrade() else { return };
            for name in SERVER_PAGES {
                if st.visible_child_name().as_deref() != Some(name)
                    && let Some(p) = st.child_by_name(name)
                {
                    st.remove(&p);
                }
            }
        });
    }

    /// One line under the pages; `error` draws it red. None hides it.
    pub fn set_status(&self, text: Option<&str>, error: bool) {
        let l = &self.inner.status;
        l.set_text(text.unwrap_or(""));
        l.set_visible(text.is_some());
        self.relayout();
        if error {
            l.add_css_class("bad");
        } else {
            l.remove_css_class("bad");
        }
    }

    /// While waiting on a server: pages can't be used, the status says why.
    pub fn set_busy(&self, text: Option<&str>) {
        if text.is_some() {
            GtkWindowExt::set_focus(&self.inner.window, None::<&gtk::Widget>);
        }
        self.inner.stack.set_sensitive(text.is_none());
        self.set_status(text, false);
    }

    /// Read the project list again and redraw the beads.
    pub fn refresh(&self) {
        let v = beads(&self.inner.shared.store.borrow(), &folder_there);
        *self.inner.beads.borrow_mut() = v;
        self.fill();
    }

    fn fill(&self) {
        let i = &self.inner;
        i.flow.remove_all();
        for b in i.placed.borrow_mut().drain(..) {
            i.page.remove(&b);
        }
        let q = i.search.text();
        let all = i.beads.borrow().clone();
        let shown: Vec<_> = all.iter().filter(|b| filter_matches(b, &q)).collect();
        let mut placed = Vec::new();
        for b in &shown {
            i.flow.insert(&self.bead_widget(b), -1);
            let p = self.bead_widget(b);
            i.page.add(&p);
            placed.push(p);
        }
        *i.placed.borrow_mut() = placed;
        let empty = match (all.is_empty(), shown.is_empty()) {
            (true, _) => Some("No projects yet. Open a folder or connect to a server to start."),
            (false, true) => Some("Nothing matches"),
            _ => None,
        };
        i.empty.set_text(empty.unwrap_or(""));
        i.empty.set_visible(empty.is_some());
        i.page.queue_allocate();
    }

    fn bead_widget(&self, b: &BeadInfo) -> gtk::Button {
        let sub = match (&b.host, b.found) {
            (_, false) => Some("Not found"),
            (Some(h), true) => Some(h.as_str()),
            (None, true) => None,
        };
        let btn = small_bead(&b.name, sub);
        if b.host.is_some() {
            btn.add_css_class("server");
        }
        if !b.found {
            btn.add_css_class("missing");
        }
        let tip = match sub {
            Some("Not found") => format!("Not found: {}", where_text(&b.loc)),
            _ => where_text(&b.loc),
        };
        btn.set_tooltip_text(Some(&tip));
        let (w, info) = (self.downgrade(), b.clone());
        btn.connect_clicked(move |_| {
            if let Some(d) = w.upgrade() {
                d.open_bead(&info);
            }
        });
        let right = gtk::GestureClick::builder().button(3).build();
        let (w, loc) = (self.downgrade(), b.loc.clone());
        right.connect_pressed(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            if let Some(d) = w.upgrade() {
                d.show_bead_menu(&loc);
            }
        });
        btn.add_controller(right);
        btn
    }

    /// The bead's menu: Remove from list (never touches the files). Also what
    /// a "Not found" bead shows when clicked.
    pub fn show_bead_menu(&self, loc: &Location) {
        let Some(btn) = self.bead_for(loc) else { return };
        let remove = gtk::Button::with_label("Remove from list");
        remove.add_css_class("flat");
        let pop = gtk::Popover::builder().child(&remove).has_arrow(false).build();
        // On the page, pointing at the bead: a refresh rebuilding the beads
        // (any time, even between closing and the idle below) never frees
        // the popover's parent. Remove still waits until it is off the page.
        let page = &self.inner.page;
        pop.set_parent(page);
        if let Some(b) = btn.compute_bounds(page) {
            let r = gtk::gdk::Rectangle::new(b.x() as i32, b.y() as i32, b.width() as i32, b.height() as i32);
            pop.set_pointing_to(Some(&r));
        }
        let removing: Rc<RefCell<Option<Location>>> = Rc::default();
        let (w, r) = (self.downgrade(), removing.clone());
        pop.connect_closed(move |p| {
            let (p, w, r) = (p.clone(), w.clone(), r.clone());
            // after the closing signal has finished
            glib::idle_add_local_once(move || {
                if p.parent().is_some() {
                    p.unparent();
                }
                let loc = r.borrow_mut().take();
                if let (Some(loc), Some(d)) = (loc, w.upgrade()) {
                    d.remove(&loc);
                }
            });
        });
        let (loc, pw) = (loc.clone(), pop.downgrade());
        remove.connect_clicked(move |_| {
            *removing.borrow_mut() = Some(loc.clone());
            if let Some(p) = pw.upgrade() {
                p.popdown();
            }
        });
        pop.popup();
    }

    fn bead_for(&self, loc: &Location) -> Option<gtk::Button> {
        let all = self.inner.beads.borrow();
        let q = self.inner.search.text();
        let i = all.iter().filter(|b| filter_matches(b, &q)).position(|b| b.loc == *loc)?;
        if self.inner.scroll.is_child_visible() {
            self.inner.flow.child_at_index(i as i32)?.child()?.downcast().ok()
        } else {
            self.inner.placed.borrow().get(i).cloned()
        }
    }

    /// Remove a project from the recent list (its files are left alone).
    pub fn remove(&self, loc: &Location) {
        {
            let mut store = self.inner.shared.store.borrow_mut();
            store.remove(loc);
            if let Err(e) = store.save() {
                eprintln!("safyre-code: saving the project list: {e:#}");
            }
        }
        self.refresh();
    }

    fn open_bead(&self, b: &BeadInfo) {
        if !b.found {
            self.show_bead_menu(&b.loc);
            return;
        }
        match &b.loc {
            Location::Local(p) => self.open_local(p),
            Location::Remote { host, .. } => {
                if let Some(w) = ProjectWindow::find(&b.loc) {
                    w.present();
                    self.inner.window.close();
                    return;
                }
                let (w, loc) = (self.downgrade(), b.loc.clone());
                crate::servers::connect(self, host, move |conn| {
                    if let Some(d) = w.upgrade() {
                        d.open_remote(&loc, conn);
                    }
                });
            }
        }
    }

    /// Open a folder on this computer as a project (what Open folder… does).
    pub fn open_local(&self, path: &Path) {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if !path.is_dir() {
            self.refresh();
            self.set_status(Some("That folder isn't there any more"), true);
            return;
        }
        let loc = Location::Local(path);
        open_project(&self.inner.app, &self.inner.shared, &loc, Rc::new(LocalFs));
        self.inner.window.close();
    }

    /// Open a server folder over a connection that is up.
    pub fn open_remote(&self, loc: &Location, conn: Conn) {
        open_project(&self.inner.app, &self.inner.shared, loc, Rc::new(RemoteFs::new(conn)));
        self.inner.window.close();
    }

    fn pick_folder(&self) {
        let dialog = gtk::FileDialog::builder().title("Open folder").modal(true).build();
        let w = self.downgrade();
        dialog.select_folder(Some(&self.inner.window), None::<&gio::Cancellable>, move |res| {
            let Some(d) = w.upgrade() else { return };
            match res {
                Ok(f) => match f.path() {
                    Some(p) => d.open_local(&p),
                    None => d.set_status(Some("Only folders on this computer can be opened here"), true),
                },
                Err(e) if e.matches(gtk::DialogError::Dismissed) || e.matches(gtk::DialogError::Cancelled) => {}
                Err(e) => {
                    eprintln!("safyre-code: folder picker: {e}");
                    d.set_status(Some("Couldn't show the folder picker"), true);
                }
            }
        });
    }
}

/// A glass bead with the name's first letter, the name under it and an
/// optional dim line (host, "Not found").
pub fn bead_button(name: &str, sub: Option<&str>) -> gtk::Button {
    let letter: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    let orb = gtk::Label::new(Some(&letter));
    orb.add_css_class("orb");
    orb.set_halign(gtk::Align::Center);
    let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    col.append(&orb);
    for (text, class) in [(Some(name), "bead-name"), (sub, "bead-sub")] {
        let Some(text) = text else { continue };
        let l = gtk::Label::new(Some(text));
        l.add_css_class(class);
        if class == "bead-sub" {
            l.add_css_class("dim");
        }
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        l.set_max_width_chars(14);
        col.append(&l);
    }
    let b = gtk::Button::builder().child(&col).build();
    b.add_css_class("project-bead");
    b
}

/// A project bead for the start drop's rows: the orb (`START_BEAD_R`) and one
/// line under it (`LABEL_H`). The host or "Not found" is in the tooltip
/// (`where_text`) and the bead's look (`server`, `missing`).
fn small_bead(name: &str, sub: Option<&str>) -> gtk::Button {
    let letter: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    let orb = gtk::Label::new(Some(&letter));
    orb.add_css_class("orb");
    orb.set_halign(gtk::Align::Center);
    let l = gtk::Label::new(Some(name));
    l.add_css_class("bead-name");
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l.set_max_width_chars(10);
    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    col.append(&orb);
    col.append(&l);
    let b = gtk::Button::builder().child(&col).build();
    b.add_css_class("project-bead");
    b.add_css_class("small");
    if let Some(sub) = sub {
        b.update_property(&[gtk::accessible::Property::Description(sub)]);
    }
    b
}

fn where_text(loc: &Location) -> String {
    match loc {
        Location::Local(p) => p.to_string_lossy().into_owned(),
        Location::Remote { host, path } => format!("{host}:{path}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bead(loc: Location) -> BeadInfo {
        BeadInfo { name: loc.display_name(), host: loc.host().map(String::from), loc, found: true }
    }

    #[test]
    fn filter_matches_name_and_host() {
        let local = bead(Location::Local("/home/me/my-bot".into()));
        let server = bead(Location::Remote { host: "vps-1".into(), path: "/srv/shop".into() });
        // name, any case, part of a word
        assert!(filter_matches(&local, "bot"));
        assert!(filter_matches(&local, "MY-B"));
        assert!(filter_matches(&server, "shop"));
        // host only matches server beads
        assert!(filter_matches(&server, "vps"));
        assert!(!filter_matches(&local, "vps"));
        // the folder above the project is not part of its name
        assert!(!filter_matches(&local, "home"));
        assert!(!filter_matches(&server, "srv"));
        // spaces around the query are ignored; empty matches everything
        assert!(filter_matches(&server, "  Shop "));
        assert!(filter_matches(&local, ""));
        assert!(filter_matches(&server, "   "));
        assert!(!filter_matches(&local, "zzz"));
    }

    #[test]
    fn beads_newest_first_with_hosts_and_missing() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::load(&d.path().join("projects.json"));
        let old = Location::Local("/gone/old".into());
        let srv = Location::Remote { host: "vps-1".into(), path: "/srv/bot".into() };
        let new = Location::Local("/here/new".into());
        for (l, t) in [(&old, 10), (&srv, 20), (&new, 30)] {
            s.touch(l).last_opened = t;
        }
        let v = beads(&s, &|l| *l != old);
        let names: Vec<_> = v.iter().map(|b| (b.name.as_str(), b.host.as_deref(), b.found)).collect();
        assert_eq!(names, [("new", None, true), ("bot", Some("vps-1"), true), ("old", None, false)]);
        assert_eq!(v[1].loc, srv);
    }
}
