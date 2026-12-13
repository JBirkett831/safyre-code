//! The file tree in the files pane: a lazy `ListView` over a `TreeListModel`.
//! A folder is listed the first time it is opened; refreshing relists only
//! open folders (closed ones are relisted when next opened) and keeps rows
//! that are still there, so open folders stay open.
//!
//! The tree's own listing (opening a folder, its own create/rename/delete)
//! is synchronous for now: on a server it blocks the window for one round
//! trip per folder. Outside changes found by the watcher are listed on a
//! worker thread and handed over with [`FileTree::show_listing`].

use crate::editor::view::EditorTabs;
use crate::fs::{Changed, Entry, Expect, ProjectFs};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

mod paths;
pub use paths::{Op, check_name, join, moved, parent_of, sync_plan, under, unsaved_under, visible};

// ---- the widget ----

/// One row: a file or folder. Folders keep their children list.
struct Node {
    path: String,
    name: String,
    is_dir: bool,
    children: RefCell<Option<gio::ListStore>>,
    loaded: Cell<bool>,
    row: RefCell<glib::WeakRef<gtk::TreeListRow>>,
    /// Open in the tree, as last told by its row (rows themselves come and go).
    expanded: Cell<bool>,
}

fn node_of(obj: &glib::Object) -> Option<Rc<Node>> {
    let obj = match obj.downcast_ref::<gtk::TreeListRow>() {
        Some(row) => row.item()?,
        None => obj.clone(),
    };
    Some(obj.downcast_ref::<glib::BoxedAnyObject>()?.borrow::<Rc<Node>>().clone())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    NewFile,
    NewFolder,
    Rename,
}

/// What a right-click was on: a row, or the empty area (the project folder).
#[derive(Clone)]
struct Target {
    path: String,
    is_dir: bool,
}

#[derive(Clone)]
pub struct FileTree {
    inner: Rc<Inner>,
}

struct Inner {
    fs: Rc<dyn ProjectFs>,
    tabs: EditorTabs,
    root: String,
    remote: bool,
    widget: gtk::Box,
    stack: gtk::Stack,
    missing: gtk::Label,
    status: gtk::Label,
    show_hidden: gtk::CheckButton,
    list: gtk::ListView,
    scroll: gtk::ScrolledWindow,
    root_store: gio::ListStore,
    model: gtk::TreeListModel,
    /// Listed folders by path, to relist them.
    dirs: RefCell<HashMap<String, Weak<Node>>>,
    menu: gtk::Popover,
    menu_row_only: Vec<gtk::Button>,
    name_pop: gtk::Popover,
    name_title: gtk::Label,
    name_entry: gtk::Entry,
    name_error: gtk::Label,
    target: RefCell<Option<Target>>,
    asking: Cell<Option<Ask>>,
}

impl FileTree {
    pub fn new(fs: Rc<dyn ProjectFs>, tabs: EditorTabs, root: &str, remote: bool) -> FileTree {
        let root = if root.len() > 1 { root.trim_end_matches('/') } else { root }.to_string();
        let root_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let model = gtk::TreeListModel::new(root_store.clone(), false, false, |obj| {
            let node = node_of(obj)?;
            if !node.is_dir {
                return None;
            }
            // GTK also asks this just to draw the expander: hand out an empty
            // list and fill it when the folder is really opened.
            let store = node.children.borrow_mut().get_or_insert_with(gio::ListStore::new::<glib::BoxedAnyObject>).clone();
            Some(store.upcast())
        });
        let selection = gtk::SingleSelection::builder().model(&model).autoselect(false).can_unselect(true).build();
        let list = gtk::ListView::builder().model(&selection).single_click_activate(true).build();
        list.add_css_class("file-tree");
        let scroll = gtk::ScrolledWindow::builder().child(&list).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
        let missing = gtk::Label::new(Some("Folder not found"));
        missing.add_css_class("dim");
        missing.set_wrap(true);
        let stack = gtk::Stack::new();
        stack.add_named(&scroll, Some("list"));
        stack.add_named(&missing, Some("missing"));
        let status = gtk::Label::new(None);
        status.add_css_class("tree-status");
        status.set_wrap(true);
        status.set_xalign(0.0);
        status.set_visible(false);
        let show_hidden = gtk::CheckButton::with_label("Show hidden");
        show_hidden.add_css_class("show-hidden");
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 4);
        widget.add_css_class("files");
        widget.append(&stack);
        widget.append(&status);
        widget.append(&show_hidden);

        let menu = gtk::Popover::new();
        menu.set_has_arrow(false);
        let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        menu.set_child(Some(&menu_box));
        let name_title = gtk::Label::new(None);
        name_title.set_xalign(0.0);
        let name_entry = gtk::Entry::new();
        let name_error = gtk::Label::new(None);
        name_error.add_css_class("tree-status");
        name_error.set_xalign(0.0);
        name_error.set_wrap(true);
        name_error.set_width_chars(32);
        name_error.set_max_width_chars(32);
        let name_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        name_box.add_css_class("name-ask");
        name_box.append(&name_title);
        name_box.append(&name_entry);
        name_box.append(&name_error);
        let name_pop = gtk::Popover::new();
        name_pop.set_child(Some(&name_box));

        let mut menu_row_only = Vec::new();
        let mut buttons = Vec::new();
        for (label, row_only) in [("New file", false), ("New folder", false), ("Rename", true), ("Delete", true)] {
            let b = gtk::Button::with_label(label);
            b.add_css_class("flat");
            b.set_halign(gtk::Align::Fill);
            if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                l.set_xalign(0.0);
            }
            menu_box.append(&b);
            if row_only {
                menu_row_only.push(b.clone());
            }
            buttons.push(b);
        }

        let me = FileTree {
            inner: Rc::new(Inner {
                fs,
                tabs,
                root,
                remote,
                widget,
                stack,
                missing,
                status,
                show_hidden,
                list,
                scroll,
                root_store,
                model,
                dirs: RefCell::new(HashMap::new()),
                menu,
                menu_row_only,
                name_pop,
                name_title,
                name_entry,
                name_error,
                target: RefCell::new(None),
                asking: Cell::new(None),
            }),
        };
        // The popovers belong to the list for good, never to a row: a refresh
        // (an outside change, a rename) can free a row while its popover is
        // still open, and GTK then frees the popover under us.
        me.inner.menu.set_parent(&me.inner.list);
        me.inner.name_pop.set_parent(&me.inner.list);
        let (menu, name_pop) = (me.inner.menu.downgrade(), me.inner.name_pop.downgrade());
        me.inner.list.connect_destroy(move |_| {
            for p in [menu.upgrade(), name_pop.upgrade()].into_iter().flatten() {
                if p.parent().is_some() {
                    p.unparent();
                }
            }
        });
        me.wire(&buttons);
        me.refresh();
        me
    }

    pub fn widget(&self) -> gtk::Widget {
        self.inner.widget.clone().upcast()
    }

    pub fn root(&self) -> &str {
        &self.inner.root
    }

    // ---- refreshing ----

    /// Relist the project folder and every open folder (closed ones are
    /// relisted when opened again). A vanished project folder shows
    /// "Folder not found" with an empty tree.
    pub fn refresh(&self) {
        if !self.load_root() {
            return;
        }
        let dirs: Vec<(String, Weak<Node>)> = self.inner.dirs.borrow().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (path, weak) in dirs {
            let Some(node) = weak.upgrade() else {
                self.inner.dirs.borrow_mut().remove(&path);
                continue;
            };
            if node.expanded.get() {
                self.load(&node);
            } else {
                node.loaded.set(false);
            }
        }
    }

    /// Relist one folder now if it is open (a closed one is relisted when
    /// next opened). After the tree's own create/rename/delete, and outside
    /// changes.
    pub fn refresh_dir(&self, dir: &str) {
        if dir.trim_end_matches('/') == self.inner.root.trim_end_matches('/') {
            self.load_root();
            return;
        }
        let node = self.inner.dirs.borrow().get(dir.trim_end_matches('/')).and_then(Weak::upgrade);
        match node {
            Some(n) if n.expanded.get() => self.load(&n),
            Some(n) => n.loaded.set(false),
            None => {}
        }
    }

    /// Whether [`FileTree::refresh_dir`] would read `dir` now: the project
    /// folder, or an open folder (others are only marked to list again later).
    pub fn listed_now(&self, dir: &str) -> bool {
        let dir = dir.trim_end_matches('/');
        dir == self.inner.root.trim_end_matches('/')
            || self.inner.dirs.borrow().get(dir).and_then(Weak::upgrade).is_some_and(|n| n.expanded.get())
    }

    /// [`FileTree::refresh_dir`] with the listing read elsewhere (a worker
    /// thread), so a server round trip never blocks the window. `gone`: the
    /// project folder no longer exists (only looked at when `got` failed).
    pub fn show_listing(&self, dir: &str, got: anyhow::Result<Vec<Entry>>, gone: bool) {
        if dir.trim_end_matches('/') == self.inner.root.trim_end_matches('/') {
            self.show_root(got, || gone);
            return;
        }
        let node = self.inner.dirs.borrow().get(dir.trim_end_matches('/')).and_then(Weak::upgrade);
        match node {
            Some(n) if n.expanded.get() => self.show_node(&n, got),
            Some(n) => n.loaded.set(false),
            None => {}
        }
    }

    fn load_root(&self) -> bool {
        let root = self.inner.root.clone();
        self.show_root(self.inner.fs.list(&root), || matches!(self.inner.fs.stamp(&root), Ok(None)))
    }

    fn show_root(&self, got: anyhow::Result<Vec<Entry>>, gone: impl FnOnce() -> bool) -> bool {
        let root = self.inner.root.clone();
        match got.map(|v| visible(v, self.inner.show_hidden.is_active())) {
            Ok(v) => {
                self.sync(&self.inner.root_store, &root, v);
                self.inner.stack.set_visible_child_name("list");
                true
            }
            Err(e) => {
                if self.inner.stack.visible_child_name().as_deref() != Some("missing") {
                    eprintln!("safyre-code: listing {root}: {e:#}");
                }
                let gone = gone();
                self.inner.missing.set_text(if gone { "Folder not found" } else { "Can't show the files right now" });
                self.inner.root_store.remove_all();
                self.inner.dirs.borrow_mut().clear();
                self.inner.stack.set_visible_child_name("missing");
                false
            }
        }
    }

    fn load(&self, node: &Rc<Node>) {
        self.show_node(node, self.inner.fs.list(&node.path));
    }

    fn show_node(&self, node: &Rc<Node>, got: anyhow::Result<Vec<Entry>>) {
        let store = node.children.borrow_mut().get_or_insert_with(gio::ListStore::new::<glib::BoxedAnyObject>).clone();
        self.inner.dirs.borrow_mut().insert(node.path.clone(), Rc::downgrade(node));
        match got {
            Ok(v) => {
                self.sync(&store, &node.path, visible(v, self.inner.show_hidden.is_active()));
                node.loaded.set(true);
            }
            Err(e) => {
                // a passing failure: keep what it showed, read it again next time
                eprintln!("safyre-code: listing {}: {e:#}", node.path);
                node.loaded.set(false);
            }
        }
    }

    fn sync(&self, store: &gio::ListStore, dir: &str, entries: Vec<Entry>) {
        let old: Vec<(String, bool)> = (0..store.n_items())
            .filter_map(|i| store.item(i).and_then(|o| node_of(&o)))
            .map(|n| (n.name.clone(), n.is_dir))
            .collect();
        let new: Vec<(String, bool)> = entries.into_iter().map(|e| (e.name, e.is_dir)).collect();
        for op in sync_plan(&old, &new) {
            match op {
                Op::Remove(i) => store.remove(i as u32),
                Op::Insert(i, j) => {
                    let (name, is_dir) = new[j].clone();
                    let node = Rc::new(Node {
                        path: join(dir, &name),
                        name,
                        is_dir,
                        children: RefCell::new(None),
                        loaded: Cell::new(false),
                        row: RefCell::new(glib::WeakRef::new()),
                        expanded: Cell::new(false),
                    });
                    store.insert(i as u32, &glib::BoxedAnyObject::new(node));
                }
            }
        }
    }

    // ---- actions (the right-click menu runs these) ----

    /// A file name typed into a folder: refuses names in use.
    fn free_path(&self, dir: &str, typed: &str) -> Result<String, String> {
        let name = check_name(typed)?;
        let path = join(dir, name);
        match self.inner.fs.stamp(&path) {
            Ok(None) => Ok(path),
            Ok(Some(_)) => Err("That name is already used here".into()),
            Err(e) => {
                eprintln!("safyre-code: checking {path}: {e:#}");
                Err("Can't reach the files right now".into())
            }
        }
    }

    /// Make an empty file in `dir` and open it. Err is plain words for the owner.
    pub fn new_file(&self, dir: &str, name: &str) -> Result<String, String> {
        let path = self.free_path(dir, name)?;
        // never over a file made there since the name was checked
        self.inner.fs.write(&path, b"", Expect::Missing).map_err(|e| match e.downcast_ref::<Changed>() {
            Some(_) => "That name is already used here".to_string(),
            None => fail("Couldn't make that file", e),
        })?;
        self.refresh_dir(dir);
        if let Err(e) = self.inner.tabs.open(&path) {
            eprintln!("safyre-code: opening {path}: {e:#}");
        }
        Ok(path)
    }

    pub fn new_folder(&self, dir: &str, name: &str) -> Result<String, String> {
        let path = self.free_path(dir, name)?;
        self.inner.fs.create_dir(&path).map_err(|e| fail("Couldn't make that folder", e))?;
        self.refresh_dir(dir);
        Ok(path)
    }

    /// Rename a file or folder; open tabs follow it. Refused while an open
    /// file it covers has unsaved text ("Save app.js first").
    pub fn rename(&self, path: &str, name: &str) -> Result<String, String> {
        let dir = parent_of(path).to_string();
        if check_name(name)? == path.rsplit('/').next().unwrap_or("") {
            return Ok(path.to_string());
        }
        let tabs = &self.inner.tabs;
        tabs.flush();
        let unsaved: Vec<String> = tabs.paths().into_iter().filter(|p| tabs.is_unsaved(p)).collect();
        if let Some(p) = unsaved_under(&unsaved, path) {
            return Err(format!("Save {} first", p.rsplit('/').next().unwrap_or(p)));
        }
        let to = self.free_path(&dir, name)?;
        self.inner.fs.rename(path, &to).map_err(|e| fail("Couldn't rename it", e))?;
        for p in tabs.paths() {
            let Some(np) = moved(&p, path, &to) else { continue };
            if tabs.close(&p)
                && let Err(e) = tabs.open(&np)
            {
                eprintln!("safyre-code: opening {np}: {e:#}");
            }
        }
        self.refresh_dir(&dir);
        Ok(to)
    }

    /// Delete now: locally to the Trash, on a server for good (callers on a
    /// server ask first, see [`FileTree::ask_delete`]). Open tabs keep their
    /// text and show "Deleted".
    pub fn delete(&self, path: &str) -> Result<(), String> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let what = if self.inner.remote {
            format!("Couldn't delete {name}")
        } else {
            format!("Couldn't move {name} to the Trash")
        };
        self.inner.fs.remove(path).map_err(|e| fail(&what, e))?;
        for p in self.inner.tabs.paths() {
            if under(&p, path) {
                let disk = self.inner.fs.stamp(&p).ok().flatten();
                self.inner.tabs.external(&p, disk);
            }
        }
        self.refresh_dir(parent_of(path));
        Ok(())
    }

    /// Delete from the menu: on a server, confirm first (no Trash there).
    pub fn ask_delete(&self, path: &str) {
        if !self.inner.remote {
            let r = self.delete(path);
            self.show_status(r.err());
            return;
        }
        let Some(win) = self.inner.widget.root().and_downcast::<gtk::Window>() else { return };
        let name = path.rsplit('/').next().unwrap_or(path);
        let me = Rc::downgrade(&self.inner);
        let path = path.to_string();
        crate::dialog::ask(
            &win,
            &format!("Delete {name} from the server?"),
            "This can't be undone.",
            &["Cancel", "Delete"],
            true,
            move |choice| {
                if let (Some(inner), Some(1)) = (me.upgrade(), choice) {
                    let t = FileTree { inner };
                    let r = t.delete(&path);
                    t.show_status(r.err());
                }
            },
        );
    }

    fn show_status(&self, msg: Option<String>) {
        self.inner.status.set_visible(msg.is_some());
        self.inner.status.set_text(msg.as_deref().unwrap_or(""));
    }

    // ---- wiring ----

    fn wire(&self, buttons: &[gtk::Button]) {
        let factory = gtk::SignalListItemFactory::new();
        let me = Rc::downgrade(&self.inner);
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let label = gtk::Label::new(None);
            label.set_xalign(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let expander = gtk::TreeExpander::new();
            expander.set_child(Some(&label));
            let click = gtk::GestureClick::new();
            click.set_button(gtk::gdk::BUTTON_SECONDARY);
            let (me, ex) = (me.clone(), expander.downgrade());
            click.connect_pressed(move |g, _, x, y| {
                g.set_state(gtk::EventSequenceState::Claimed);
                let (Some(inner), Some(ex)) = (me.upgrade(), ex.upgrade()) else { return };
                if let Some(n) = ex.list_row().and_then(|r| node_of(r.upcast_ref())) {
                    FileTree { inner }.popup(Target { path: n.path.clone(), is_dir: n.is_dir }, true, &ex, x, y);
                }
            });
            expander.add_controller(click);
            item.set_child(Some(&expander));
        });
        let me = Rc::downgrade(&self.inner);
        factory.connect_bind(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let (Some(row), Some(ex)) = (item.item().and_downcast::<gtk::TreeListRow>(), item.child().and_downcast::<gtk::TreeExpander>()) else {
                return;
            };
            ex.set_list_row(Some(&row));
            let Some(node) = node_of(row.upcast_ref()) else { return };
            if let Some(l) = ex.child().and_downcast::<gtk::Label>() {
                l.set_text(&if node.is_dir { format!("{}/", node.name) } else { node.name.clone() });
            }
            if node.is_dir && node.row.borrow().upgrade().as_ref() != Some(&row) {
                node.row.borrow().set(Some(&row));
                let (me, n) = (me.clone(), Rc::downgrade(&node));
                row.connect_expanded_notify(move |r| {
                    let (Some(inner), Some(n)) = (me.upgrade(), n.upgrade()) else { return };
                    n.expanded.set(r.is_expanded());
                    if r.is_expanded() && !n.loaded.get() {
                        FileTree { inner }.load(&n);
                    }
                });
            }
            if node.is_dir && row.is_expanded() {
                node.expanded.set(true);
                if !node.loaded.get() {
                    load_weak(&me, &node);
                }
            }
        });
        factory.connect_unbind(|_, item| {
            if let Some(ex) = item.downcast_ref::<gtk::ListItem>().and_then(|i| i.child()).and_downcast::<gtk::TreeExpander>() {
                ex.set_list_row(None);
            }
        });
        self.inner.list.set_factory(Some(&factory));

        let me = Rc::downgrade(&self.inner);
        self.inner.list.connect_activate(move |_, pos| {
            let Some(inner) = me.upgrade() else { return };
            let Some(row) = inner.model.row(pos) else { return };
            let Some(node) = node_of(row.upcast_ref()) else { return };
            if node.is_dir {
                row.set_expanded(!row.is_expanded());
            } else {
                let t = FileTree { inner };
                let r = t.inner.tabs.open(&node.path);
                t.show_status(r.err().map(|e| fail("Couldn't open that file", e)));
            }
        });

        // right-click on the empty area: new file / folder in the project folder
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_SECONDARY);
        let me = Rc::downgrade(&self.inner);
        click.connect_pressed(move |_, _, x, y| {
            if let Some(inner) = me.upgrade() {
                let (root, scroll) = (inner.root.clone(), inner.scroll.clone());
                FileTree { inner }.popup(Target { path: root, is_dir: true }, false, &scroll, x, y);
            }
        });
        self.inner.scroll.add_controller(click);

        let me = Rc::downgrade(&self.inner);
        self.inner.show_hidden.connect_toggled(move |_| {
            if let Some(inner) = me.upgrade() {
                FileTree { inner }.refresh();
            }
        });

        let asks = [Some(Ask::NewFile), Some(Ask::NewFolder), Some(Ask::Rename), None];
        for (b, ask) in buttons.iter().zip(asks) {
            let me = Rc::downgrade(&self.inner);
            b.connect_clicked(move |_| {
                let Some(inner) = me.upgrade() else { return };
                inner.menu.popdown();
                let t = FileTree { inner };
                match ask {
                    Some(a) => t.ask_name(a),
                    None => {
                        let target = t.inner.target.borrow().clone();
                        if let Some(target) = target {
                            t.ask_delete(&target.path);
                        }
                    }
                }
            });
        }
        let me = Rc::downgrade(&self.inner);
        self.inner.name_entry.connect_activate(move |_| {
            if let Some(inner) = me.upgrade() {
                FileTree { inner }.submit_name();
            }
        });
    }

    /// Right-click menu at (x, y) of `at` (a row or the list's scroller).
    /// `on_row`: Rename/Delete too.
    fn popup(&self, target: Target, on_row: bool, at: &impl IsA<gtk::Widget>, x: f64, y: f64) {
        self.show_status(None);
        // one popup at a time (a name box still open would block the menu)
        self.inner.name_pop.popdown();
        *self.inner.target.borrow_mut() = Some(target);
        for b in &self.inner.menu_row_only {
            b.set_visible(on_row);
        }
        let p = at.compute_point(&self.inner.list, &gtk::graphene::Point::new(x as f32, y as f32));
        let (x, y) = p.map_or((x, y), |p| (p.x() as f64, p.y() as f64));
        point(&self.inner.menu, x, y);
        self.inner.menu.popup();
    }

    /// Open the right-click menu for `path` (None: the project folder) without
    /// a mouse, e.g. from a key or a check. Over the path's row when it shows,
    /// as a right-click there would.
    pub fn show_menu(&self, path: Option<&str>) {
        let target = match path {
            Some(p) => {
                let is_dir = self.inner.dirs.borrow().contains_key(p) || self.inner.fs.list(p).is_ok();
                Target { path: p.to_string(), is_dir }
            }
            None => Target { path: self.inner.root.clone(), is_dir: true },
        };
        let row = path.and_then(|p| self.row_widget(p));
        match row {
            Some(ex) => self.popup(target, true, &ex, 40.0, 8.0),
            None => {
                let list = self.inner.list.clone();
                self.popup(target, path.is_some(), &list, 40.0, 24.0);
            }
        }
    }

    /// The row showing `path` right now, if any.
    fn row_widget(&self, path: &str) -> Option<gtk::TreeExpander> {
        let mut todo = vec![self.inner.list.clone().upcast::<gtk::Widget>()];
        while let Some(w) = todo.pop() {
            if let Some(ex) = w.downcast_ref::<gtk::TreeExpander>()
                && ex.list_row().and_then(|r| node_of(r.upcast_ref())).is_some_and(|n| n.path == path)
            {
                return Some(ex.clone());
            }
            let mut c = w.first_child();
            while let Some(ch) = c {
                c = ch.next_sibling();
                todo.push(ch);
            }
        }
        None
    }

    fn ask_name(&self, ask: Ask) {
        let Some(target) = self.inner.target.borrow().clone() else { return };
        let (title, text) = match ask {
            Ask::NewFile => ("New file name", String::new()),
            Ask::NewFolder => ("New folder name", String::new()),
            Ask::Rename => ("Rename to", target.path.rsplit('/').next().unwrap_or("").to_string()),
        };
        self.inner.asking.set(Some(ask));
        self.inner.name_title.set_text(title);
        self.inner.name_entry.set_text(&text);
        // the line stays (empty) so the box never changes size: some
        // compositors close a popup that resizes
        self.inner.name_error.set_text("");
        let rect = self.inner.menu.pointing_to().1;
        point(&self.inner.name_pop, rect.x() as f64, rect.y() as f64);
        self.inner.name_pop.popup();
        self.inner.name_entry.grab_focus();
        // select the name without its extension, as file managers do
        let stem = text.rfind('.').filter(|i| *i > 0).unwrap_or(text.len());
        self.inner.name_entry.select_region(0, stem as i32);
    }

    fn submit_name(&self) {
        let (Some(ask), Some(target)) = (self.inner.asking.get(), self.inner.target.borrow().clone()) else { return };
        let typed = self.inner.name_entry.text().to_string();
        let dir = if target.is_dir { target.path.clone() } else { parent_of(&target.path).to_string() };
        let r = match ask {
            Ask::NewFile => self.new_file(&dir, &typed).map(drop),
            Ask::NewFolder => self.new_folder(&dir, &typed).map(drop),
            Ask::Rename => self.rename(&target.path, &typed).map(drop),
        };
        match r {
            Ok(()) => {
                self.inner.asking.set(None);
                self.inner.name_pop.popdown();
            }
            Err(msg) => {
                self.inner.name_error.set_text(&msg);
            }
        }
    }
}

fn load_weak(me: &Weak<Inner>, node: &Rc<Node>) {
    if let Some(inner) = me.upgrade() {
        FileTree { inner }.load(node);
    }
}

/// Point a popover (its parent is the list) at (x, y) of the list.
fn point(pop: &gtk::Popover, x: f64, y: f64) {
    pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
}

/// Plain words for the owner; the detail goes to the log.
fn fail(what: &str, e: anyhow::Error) -> String {
    eprintln!("safyre-code: {what}: {e:#}");
    what.to_string()
}
