//! The editor tab widget: a notebook of sourceview5 views, each over a
//! [`TabModel`]. All file rules live in the model; this file only shows them.
//!
//! File access is synchronous on the main thread for now (a slow server
//! blocks the window while a save or reload runs). While a server doesn't
//! answer ([`EditorTabs::set_offline`]) nothing tries to save: unsaved text
//! goes to the recovery store, and saves resume when it answers again.

use super::find::Find;
use super::{TabModel, TabState, glow};
use crate::fs::{ProjectFs, Stamp};
use crate::keys::{self, Mods, Shortcut, TextEdit};
use crate::location::Location;
use crate::recovery::Recovery;
use gtk::glib;
use gtk::prelude::*;
use sourceview5::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How often the autosave timer looks at the tabs.
const TICK: Duration = Duration::from_millis(250);
/// Changed lines glow this long after a reload.
const GLOW_FOR: Duration = Duration::from_millis(1500);
/// While typing, unsaved text reaches the recovery store at most this often.
const STASH_EVERY: Duration = Duration::from_secs(2);
const GLOW_STEP: Duration = Duration::from_millis(50);
const GLOW_ALPHA: f32 = 0.45;

type SavedFn = Rc<dyn Fn(&str)>;
type OpenedFn = Rc<dyn Fn(&str, &sourceview5::View)>;

/// What closing all tabs would leave behind (see [`EditorTabs::prepare_close`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CloseState {
    /// Not saved and no backup copy: closing loses this text.
    pub at_risk: Vec<String>,
    /// Not saved, but a copy is in the recovery store (comes back next time).
    pub kept: Vec<String>,
}

/// Editor tabs for one project. Cheap to clone (shared handle).
#[derive(Clone)]
pub struct EditorTabs {
    inner: Rc<Inner>,
}

struct Inner {
    notebook: gtk::Notebook,
    fs: Rc<dyn ProjectFs>,
    rec: Rc<Recovery>,
    loc: Location,
    tabs: RefCell<Vec<Rc<Tab>>>,
    on_saved: RefCell<Vec<SavedFn>>,
    /// Tab opened (path, its view) / closed (path): language servers.
    on_opened: RefCell<Vec<OpenedFn>>,
    on_closed: RefCell<Vec<SavedFn>>,
    /// Tabs opened, closed, switched or renamed (unsaved mark): the bar's beads.
    on_changed: RefCell<Vec<Rc<dyn Fn()>>>,
    /// A tab is being closed: its page removal is not a tab switch.
    closing: Cell<bool>,
    /// The server doesn't answer: hold edits in the recovery store, don't save.
    offline: Cell<bool>,
}

struct Tab {
    model: RefCell<TabModel>,
    page: gtk::Box,
    title: gtk::Label,
    view: sourceview5::View,
    buffer: sourceview5::Buffer,
    scroll: gtk::ScrolledWindow,
    note: gtk::Box,
    note_label: gtk::Label,
    keep: gtk::Button,
    use_new: gtk::Button,
    edit_anyway: gtk::Button,
    find: Rc<Find>,
    /// Set while we change the buffer ourselves (load/reload), so it isn't an edit.
    loading: Cell<bool>,
    /// The edit (by its time) last copied to the recovery store, and when.
    stashed: Cell<Option<Instant>>,
    stashed_at: Cell<Option<Instant>>,
    /// Glow generation: bumping it stops an older fade.
    glow: Rc<Cell<u32>>,
}

/// Whether flushing a dirty tab saves it (else its text only goes to the
/// recovery store). `force`: also while waiting to retry a failed save.
fn may_save(offline: bool, state: TabState, force: bool, waiting: bool) -> bool {
    !offline && matches!(state, TabState::Normal | TabState::Unsaved) && (force || !waiting)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(path)
}

fn scheme() -> Option<sourceview5::StyleScheme> {
    let id = if crate::style::is_dark() { "safyre-dark" } else { "safyre" };
    sourceview5::StyleSchemeManager::default().scheme(id)
}

impl EditorTabs {
    pub fn new(fs: Rc<dyn ProjectFs>, rec: Rc<Recovery>, loc: Location) -> EditorTabs {
        // the tabs show as beads in the drop's bar (window.rs), not here
        let notebook = gtk::Notebook::builder().show_tabs(false).show_border(false).hexpand(true).vexpand(true).build();
        notebook.add_css_class("editor-tabs");
        let me = EditorTabs {
            inner: Rc::new(Inner { notebook, fs, rec, loc, tabs: RefCell::new(Vec::new()), on_saved: RefCell::new(Vec::new()), on_opened: RefCell::new(Vec::new()), on_closed: RefCell::new(Vec::new()), on_changed: RefCell::new(Vec::new()), closing: Cell::new(false), offline: Cell::new(false) }),
        };
        // autosave on tab switch
        let weak = Rc::downgrade(&me.inner);
        me.inner.notebook.connect_switch_page(move |_, _, _| {
            if let Some(inner) = weak.upgrade()
                && !inner.closing.get()
            {
                EditorTabs { inner }.flush();
            }
        });
        let weak = Rc::downgrade(&me.inner);
        me.inner.notebook.connect_switch_page(move |_, _, _| {
            // after the switch: idle, so `current` is the new page
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(inner) = weak.upgrade() {
                    EditorTabs { inner }.changed();
                }
            });
        });
        // autosave ~1 s after typing stops
        let weak = Rc::downgrade(&me.inner);
        glib::timeout_add_local(TICK, move || match weak.upgrade() {
            Some(inner) => {
                EditorTabs { inner }.tick(Instant::now());
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let weak = Rc::downgrade(&me.inner);
        crate::style::on_dark_change(move |_| {
            if let Some(inner) = weak.upgrade() {
                let s = scheme();
                for t in inner.tabs.borrow().iter() {
                    t.buffer.set_style_scheme(s.as_ref());
                }
            }
        });
        me
    }

    /// Each open tab's file name and whether it holds unsaved text, in order.
    pub fn names(&self) -> Vec<(String, bool)> {
        let nb = &self.inner.notebook;
        (0..nb.n_pages())
            .filter_map(|n| {
                let page = nb.nth_page(Some(n))?;
                let t = self.inner.tabs.borrow().iter().find(|t| t.page.upcast_ref::<gtk::Widget>() == &page).cloned()?;
                let m = t.model.borrow();
                Some((file_name(&m.path).to_string(), m.is_dirty()))
            })
            .collect()
    }

    /// The tab in front, by position.
    pub fn current(&self) -> Option<usize> {
        self.inner.notebook.current_page().map(|n| n as usize)
    }

    /// Bring the tab at `n` to the front.
    pub fn select(&self, n: usize) {
        if (n as u32) < self.inner.notebook.n_pages() {
            self.inner.notebook.set_current_page(Some(n as u32));
            if let Some(v) = self.active_view() {
                v.grab_focus();
            }
        }
    }

    /// The path of the tab at `n`.
    pub fn path_at(&self, n: usize) -> Option<String> {
        let page = self.inner.notebook.nth_page(Some(n as u32))?;
        let tabs = self.inner.tabs.borrow();
        tabs.iter().find(|t| t.page.upcast_ref::<gtk::Widget>() == &page).map(|t| t.model.borrow().path.clone())
    }

    /// Tabs opened, closed, switched, or marked unsaved / saved.
    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        self.inner.on_changed.borrow_mut().push(Rc::new(f));
    }

    fn changed(&self) {
        let cbs = self.inner.on_changed.borrow().clone();
        for f in cbs {
            f();
        }
    }

    pub fn widget(&self) -> gtk::Widget {
        self.inner.notebook.clone().upcast()
    }

    // ---- opening and finding tabs ----

    /// Open a file (absolute path) or bring its tab forward.
    pub fn open(&self, path: &str) -> anyhow::Result<()> {
        let tab = match self.tab(path) {
            Some(t) => t,
            None => self.add(TabModel::open(path, &*self.inner.fs)?),
        };
        self.show(&tab);
        Ok(())
    }

    /// Open a file at `line` (1-based) and select `cols` (char columns) there,
    /// scrolled into view (search results).
    pub fn goto(&self, path: &str, line: u32, cols: Option<std::ops::Range<usize>>) -> anyhow::Result<()> {
        self.open(path)?;
        let Some(t) = self.tab(path) else { return Ok(()) };
        let b = &t.buffer;
        let Some(mut start) = b.iter_at_line(line.saturating_sub(1) as i32) else { return Ok(()) };
        let mut end = start;
        if !end.ends_line() {
            end.forward_to_line_end();
        }
        let len = end.line_offset() as usize;
        let cols = cols.unwrap_or(0..0);
        start.set_line_offset(cols.start.min(len) as i32);
        end.set_line_offset(cols.end.clamp(cols.start, len).min(len) as i32);
        b.select_range(&start, &end);
        // the view scrolls once it has its size
        let (view, mark) = (t.view.clone(), b.get_insert());
        glib::idle_add_local_once(move || view.scroll_to_mark(&mark, 0.1, true, 0.0, 0.3));
        Ok(())
    }

    /// Reopen a file with text from the recovery store (project reopened after
    /// a crash or a lost connection). Differs from disk → the conflict bar.
    /// An open tab with edits of its own is left alone (the copy stays stored).
    /// A file that no longer exists comes back as a "Deleted" tab holding the
    /// text (saving recreates it).
    pub fn open_recovered(&self, path: &str, text: String) -> anyhow::Result<()> {
        if self.tab(path).is_none() && self.inner.fs.stamp(path)?.is_none() {
            let tab = self.add(TabModel::recovered_missing(path, text, Instant::now()));
            self.show(&tab);
            return Ok(());
        }
        self.open(path)?;
        let tab = self.tab(path).expect("just opened");
        tab.sync();
        tab.model.borrow_mut().restore(text, Instant::now(), &self.inner.rec, &self.inner.loc);
        let text = tab.model.borrow().text.clone();
        tab.set_text(&text, false);
        tab.refresh();
        Ok(())
    }

    fn tab(&self, path: &str) -> Option<Rc<Tab>> {
        self.inner.tabs.borrow().iter().find(|t| t.model.borrow().path == path).cloned()
    }

    fn tabs(&self) -> Vec<Rc<Tab>> {
        self.inner.tabs.borrow().clone()
    }

    fn active(&self) -> Option<Rc<Tab>> {
        let page = self.inner.notebook.nth_page(self.inner.notebook.current_page())?;
        self.tabs().into_iter().find(|t| t.page.upcast_ref::<gtk::Widget>() == &page)
    }

    fn show(&self, tab: &Tab) {
        if let Some(n) = self.inner.notebook.page_num(&tab.page) {
            self.inner.notebook.set_current_page(Some(n));
        }
        tab.view.grab_focus();
    }

    /// Path of the tab in front.
    pub fn active_path(&self) -> Option<String> {
        self.active().map(|t| t.model.borrow().path.clone())
    }

    pub fn paths(&self) -> Vec<String> {
        self.tabs().iter().map(|t| t.model.borrow().path.clone()).collect()
    }

    /// The source view of a tab (its buffer is `view.buffer()`), e.g. for
    /// language-server underlines and completion.
    pub fn view(&self, path: &str) -> Option<sourceview5::View> {
        self.tab(path).map(|t| t.view.clone())
    }

    pub fn active_view(&self) -> Option<sourceview5::View> {
        self.active().map(|t| t.view.clone())
    }

    /// Any tab with edits not yet on disk (waiting for autosave, failed save,
    /// conflict, or edited after its file was deleted).
    pub fn has_unsaved(&self) -> bool {
        self.tabs().iter().any(|t| t.model.borrow().is_dirty())
    }

    /// Stamp of the disk file the tab last read or wrote (None: no such tab).
    pub fn loaded_stamp(&self, path: &str) -> Option<Stamp> {
        self.tab(path).map(|t| t.model.borrow().loaded)
    }

    /// Whether this tab holds edits not yet on disk.
    pub fn is_unsaved(&self, path: &str) -> bool {
        self.tab(path).is_some_and(|t| t.model.borrow().is_dirty())
    }

    /// Before the window closes: one last forced save of every tab, then what
    /// would be left behind. Tabs stay open (the window decides).
    pub fn prepare_close(&self) -> CloseState {
        let mut st = CloseState::default();
        for t in self.tabs() {
            self.flush_tab(&t, true);
            let m = t.model.borrow();
            if !m.safe_to_drop() {
                st.at_risk.push(m.path.clone());
            } else if m.is_dirty() {
                st.kept.push(m.path.clone());
            }
            drop(m);
            t.refresh();
        }
        st
    }

    /// Called after a real save lands, with the path (preview reload, language servers).
    pub fn connect_saved(&self, f: impl Fn(&str) + 'static) {
        self.inner.on_saved.borrow_mut().push(Rc::new(f));
    }

    /// Called after a tab is added (its text is in), with its path and view.
    pub fn connect_opened(&self, f: impl Fn(&str, &sourceview5::View) + 'static) {
        self.inner.on_opened.borrow_mut().push(Rc::new(f));
    }

    /// Called after a tab is closed, with its path.
    pub fn connect_closed(&self, f: impl Fn(&str) + 'static) {
        self.inner.on_closed.borrow_mut().push(Rc::new(f));
    }

    // ---- saving ----

    /// The server stopped answering (true) or answers again (false). While
    /// offline, autosave, tab switches, focus loss, Ctrl/Super+S and closing
    /// only copy unsaved text to the recovery store (a save would block the
    /// window on the dead connection) and the tabs say "reconnecting".
    /// Coming back, the caller runs [`EditorTabs::flush_now`].
    pub fn set_offline(&self, offline: bool) {
        if self.inner.offline.replace(offline) == offline || !offline {
            return;
        }
        for t in self.tabs() {
            if t.model.borrow().is_dirty() {
                self.stash(&t);
            }
        }
    }

    /// Whether this tab waits for the owner before it saves (changed
    /// outside, or deleted).
    pub fn waits_for_owner(&self, path: &str) -> bool {
        self.tab(path).is_some_and(|t| matches!(t.model.borrow().state, TabState::Conflict | TabState::Deleted))
    }

    /// Ctrl/Super+S: save the tab in front (a deleted file is recreated).
    /// Offline it only reaches the recovery store.
    pub fn save_active(&self) {
        if let Some(t) = self.active() {
            if self.inner.offline.get() {
                if t.model.borrow().is_dirty() {
                    self.stash(&t);
                }
            } else {
                self.save_tab(&t);
            }
        }
    }

    /// Save every tab that autosave may save, now (tab switch, focus loss,
    /// window close). Tabs waiting on Keep mine / Use the new version, or
    /// deleted outside, only update their recovery copy. Tabs whose last save
    /// failed are left until their retry time (no blocking on a dead server).
    pub fn flush(&self) {
        for t in self.tabs() {
            self.flush_tab(&t, false);
        }
    }

    /// Like [`EditorTabs::flush`], but also tabs waiting to retry a failed
    /// save (the server answers again).
    pub fn flush_now(&self) {
        for t in self.tabs() {
            self.flush_tab(&t, true);
        }
    }

    /// `force`: try even while waiting to retry a failed save (closing).
    fn flush_tab(&self, t: &Tab, force: bool) {
        let (dirty, state, waiting) = {
            let m = t.model.borrow();
            (m.is_dirty(), m.state, m.waiting_to_retry(Instant::now()))
        };
        if !dirty {
            return;
        }
        if may_save(self.inner.offline.get(), state, force, waiting) {
            self.save_tab(t);
        } else {
            self.stash(t);
        }
    }

    fn tick(&self, now: Instant) {
        for t in self.tabs() {
            let (due, since) = {
                let m = t.model.borrow();
                (m.due(now), m.dirty_since)
            };
            if due && !self.inner.offline.get() {
                self.save_tab(&t);
            } else if let Some(s) = since
                && t.stashed.get() != Some(s)
                && t.stashed_at.get().is_none_or(|at| now.saturating_duration_since(at) >= STASH_EVERY)
            {
                // crash safety while typing, or while autosave waits on a choice
                self.stash(&t);
            }
        }
    }

    /// Copy unsaved text to the recovery store; false if that failed.
    fn stash(&self, t: &Tab) -> bool {
        t.sync();
        // the attempt counts even when it fails: no retrying every tick
        t.stashed_at.set(Some(Instant::now()));
        let ok = {
            let mut m = t.model.borrow_mut();
            let r = if self.inner.offline.get() {
                m.hold(&self.inner.rec, &self.inner.loc)
            } else {
                m.stash(&self.inner.rec, &self.inner.loc)
            };
            match r {
                Ok(()) => {
                    t.stashed.set(m.dirty_since);
                    true
                }
                Err(e) => {
                    eprintln!("safyre-code: recovery copy of {} failed: {e:#}", m.path);
                    false
                }
            }
        };
        t.refresh();
        ok
    }

    fn save_tab(&self, t: &Tab) {
        t.sync();
        let saved = {
            let mut m = t.model.borrow_mut();
            match m.save(&*self.inner.fs, &self.inner.rec, &self.inner.loc) {
                Ok(wrote) => wrote.then(|| m.path.clone()),
                Err(e) => {
                    eprintln!("safyre-code: not saved {}: {e:#}", m.path);
                    None
                }
            }
        };
        t.refresh();
        if let Some(p) = saved {
            self.saved(&p);
        }
    }

    fn saved(&self, path: &str) {
        // cloned first: a callback may call back into the tabs
        let cbs = self.inner.on_saved.borrow().clone();
        for f in cbs {
            f(path);
        }
    }

    // ---- outside changes ----

    /// The file changed (or vanished: `disk` None) outside the editor.
    pub fn external(&self, path: &str, disk: Option<Stamp>) {
        let Some(t) = self.tab(path) else { return };
        let (action, text, was_shown) = {
            let mut m = t.model.borrow_mut();
            let was_shown = m.state != TabState::CantShow;
            let a = m.external(disk, &*self.inner.fs);
            (a, m.text.clone(), was_shown)
        };
        if action == crate::conflict::Action::Reload {
            t.set_text(&text, was_shown);
        }
        t.refresh();
    }

    fn keep_mine(&self, t: &Tab) {
        t.sync();
        let saved = {
            let mut m = t.model.borrow_mut();
            match m.keep_mine(&*self.inner.fs, &self.inner.rec, &self.inner.loc) {
                Ok(()) => Some(m.path.clone()),
                Err(e) => {
                    eprintln!("safyre-code: not saved {}: {e:#}", m.path);
                    None
                }
            }
        };
        t.refresh();
        if let Some(p) = saved {
            self.saved(&p);
        }
    }

    fn use_new(&self, t: &Tab) {
        let text = {
            let mut m = t.model.borrow_mut();
            match m.use_new(&*self.inner.fs, &self.inner.rec, &self.inner.loc) {
                Ok(()) => Some(m.text.clone()),
                Err(e) => {
                    eprintln!("safyre-code: couldn't reload {}: {e:#}", m.path);
                    None
                }
            }
        };
        if let Some(text) = text {
            t.set_text(&text, true);
        }
        t.refresh();
    }

    // ---- closing and switching ----

    /// Close a tab after one last save. Text that couldn't be saved stays in
    /// the recovery store. Returns false, keeping the tab open, when the text
    /// would be lost (not on disk and no recovery copy either).
    pub fn close(&self, path: &str) -> bool {
        let Some(t) = self.tab(path) else { return true };
        // saves, or (conflict, deleted, save failed) refreshes the recovery copy
        self.flush_tab(&t, true);
        if !t.model.borrow().safe_to_drop() {
            t.refresh();
            return false;
        }
        self.inner.tabs.borrow_mut().retain(|x| !Rc::ptr_eq(x, &t));
        if let Some(n) = self.inner.notebook.page_num(&t.page) {
            self.inner.closing.set(true);
            self.inner.notebook.remove_page(Some(n));
            self.inner.closing.set(false);
        }
        self.changed();
        let cbs = self.inner.on_closed.borrow().clone();
        for f in cbs {
            f(path);
        }
        true
    }

    fn step(&self, by: i32) {
        let nb = &self.inner.notebook;
        let n = nb.n_pages() as i32;
        if n > 0 {
            let cur = nb.current_page().unwrap_or(0) as i32;
            nb.set_current_page(Some(((cur + by).rem_euclid(n)) as u32));
        }
    }

    // ---- find / replace ----

    /// Ctrl/Super+F
    pub fn find(&self) {
        if let Some(t) = self.active() {
            t.find.open(false);
        }
    }

    /// Ctrl/Super+H
    pub fn replace(&self) {
        if let Some(t) = self.active() {
            t.find.open(true);
        }
    }

    // ---- keys ----

    /// Run a shortcut the tabs own. Returns false for the window's own
    /// shortcuts (file jump, panels, project search).
    pub fn act(&self, s: Shortcut) -> bool {
        match s {
            Shortcut::Save => self.save_active(),
            Shortcut::Find => self.find(),
            Shortcut::Replace => self.replace(),
            Shortcut::CloseTab => match self.active_path() {
                Some(p) => {
                    self.close(&p);
                }
                None => return false,
            },
            Shortcut::NextTab => self.step(1),
            Shortcut::PrevTab => self.step(-1),
            _ => return false,
        }
        true
    }

    /// A key press while the editor has focus (`key` = GDK key name).
    /// Handles Super text editing and the tabs' shortcuts.
    pub fn key(&self, key: &str, mods: Mods) -> bool {
        if let Some(e) = keys::text_edit(key, mods) {
            self.edit_text(e);
            return true;
        }
        keys::route(false, key, mods).is_some_and(|s| self.act(s))
    }

    /// Super+A/C/X/V/Z on the focused text field (editor or find bar).
    pub fn edit_text(&self, e: TextEdit) {
        let focus = self.inner.notebook.root().and_then(|r| r.focus());
        let Some(w) = focus.or_else(|| self.active_view().map(|v| v.upcast())) else { return };
        let action = match e {
            TextEdit::SelectAll => "selection.select-all",
            TextEdit::Copy => "clipboard.copy",
            TextEdit::Cut => "clipboard.cut",
            TextEdit::Paste => "clipboard.paste",
            TextEdit::Undo => "text.undo",
            TextEdit::Redo => "text.redo",
        };
        let _ = w.activate_action(action, None);
    }

    // ---- building a tab ----

    fn add(&self, model: TabModel) -> Rc<Tab> {
        let path = model.path.clone();
        let buffer = sourceview5::Buffer::new(None);
        buffer.set_highlight_syntax(true);
        buffer.set_highlight_matching_brackets(true);
        buffer.set_style_scheme(scheme().as_ref());
        let lang = sourceview5::LanguageManager::default().guess_language(Some(file_name(&path)), None);
        let tabs_ok = lang.as_ref().is_some_and(|l| l.id() == "makefile");
        buffer.set_language(lang.as_ref());
        buffer.create_tag(Some("glow"), &[]);

        let view = sourceview5::View::with_buffer(&buffer);
        view.set_monospace(true);
        view.add_css_class("safyre-editor");
        view.set_show_line_numbers(true);
        view.set_highlight_current_line(true);
        view.set_auto_indent(true);
        view.set_tab_width(4);
        view.set_indent_width(4);
        view.set_insert_spaces_instead_of_tabs(!tabs_ok);
        view.set_left_margin(6);
        let scroll = gtk::ScrolledWindow::builder().child(&view).hexpand(true).vexpand(true).build();

        let note_label = gtk::Label::new(None);
        note_label.set_xalign(0.0);
        note_label.set_hexpand(true);
        let keep = gtk::Button::with_label("Keep mine");
        let use_new = gtk::Button::with_label("Use the new version");
        let edit_anyway = gtk::Button::with_label("Edit anyway");
        let note = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        note.add_css_class("tab-note");
        note.append(&note_label);
        note.append(&keep);
        note.append(&use_new);
        note.append(&edit_anyway);

        let find = Find::new(&view);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&note);
        page.append(&find.bar);
        page.append(&scroll);

        let title = gtk::Label::new(None);
        let tab = Rc::new(Tab {
            model: RefCell::new(model),
            page,
            title,
            view,
            buffer,
            scroll,
            note,
            note_label,
            keep,
            use_new,
            edit_anyway,
            find,
            loading: Cell::new(false),
            stashed: Cell::new(None),
            stashed_at: Cell::new(None),
            glow: Rc::new(Cell::new(0)),
        });
        let text = tab.model.borrow().text.clone();
        tab.set_text(&text, false);
        tab.buffer.place_cursor(&tab.buffer.start_iter());
        tab.refresh();
        self.wire(&tab);

        self.inner.tabs.borrow_mut().push(tab.clone());
        self.inner.notebook.append_page(&tab.page, Some(&tab.title));
        // the title gains / loses its unsaved mark: the bead follows
        let me = Rc::downgrade(&self.inner);
        tab.title.connect_label_notify(move |_| {
            if let Some(inner) = me.upgrade() {
                EditorTabs { inner }.changed();
            }
        });
        self.changed();
        let cbs = self.inner.on_opened.borrow().clone();
        for f in cbs {
            f(&path, &tab.view);
        }
        tab
    }

    fn wire(&self, tab: &Rc<Tab>) {
        let w = Rc::downgrade(tab);
        tab.buffer.connect_changed(move |_| {
            if let Some(t) = w.upgrade()
                && !t.loading.get()
            {
                let was_dirty = t.model.borrow().is_dirty();
                t.model.borrow_mut().edited(Instant::now());
                if !was_dirty {
                    t.refresh();
                }
            }
        });
        // autosave on focus loss (clicking the terminal, the tree…)
        let focus = gtk::EventControllerFocus::new();
        let (me, w) = (Rc::downgrade(&self.inner), Rc::downgrade(tab));
        focus.connect_leave(move |_| {
            if let (Some(inner), Some(t)) = (me.upgrade(), w.upgrade()) {
                EditorTabs { inner }.flush_tab(&t, false);
            }
        });
        tab.view.add_controller(focus);
        let (me, w) = (Rc::downgrade(&self.inner), Rc::downgrade(tab));
        tab.keep.connect_clicked(move |_| {
            if let (Some(inner), Some(t)) = (me.upgrade(), w.upgrade()) {
                EditorTabs { inner }.keep_mine(&t);
            }
        });
        let (me, w) = (Rc::downgrade(&self.inner), Rc::downgrade(tab));
        tab.use_new.connect_clicked(move |_| {
            if let (Some(inner), Some(t)) = (me.upgrade(), w.upgrade()) {
                EditorTabs { inner }.use_new(&t);
            }
        });
        let w = Rc::downgrade(tab);
        tab.edit_anyway.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.model.borrow_mut().edit_anyway();
                t.refresh();
                t.view.grab_focus();
            }
        });
    }
}

impl Tab {
    fn text(&self) -> String {
        let (s, e) = self.buffer.bounds();
        self.buffer.text(&s, &e, true).to_string()
    }

    /// Copy the buffer into the model before saving.
    fn sync(&self) {
        let mut m = self.model.borrow_mut();
        if m.is_dirty() {
            m.text = self.text();
        }
    }

    /// Replace the text (load/reload), keeping cursor and scroll as best we can;
    /// changed lines glow when `glow` is set.
    fn set_text(&self, new: &str, glow: bool) {
        let old = self.text();
        if old == new {
            return;
        }
        let ins = self.buffer.iter_at_mark(&self.buffer.get_insert());
        let (line, col) = (ins.line(), ins.line_offset());
        let vadj = self.scroll.vadjustment();
        let top = vadj.value();
        self.loading.set(true);
        self.buffer.begin_irreversible_action();
        self.buffer.set_text(new);
        self.buffer.end_irreversible_action();
        self.loading.set(false);
        let line = line.min(self.buffer.line_count() - 1);
        if let Some(mut it) = self.buffer.iter_at_line(line) {
            let mut end = it;
            if !end.ends_line() {
                end.forward_to_line_end();
            }
            it.set_line_offset(col.min(end.line_offset()));
            self.buffer.place_cursor(&it);
        }
        glib::idle_add_local_once(move || vadj.set_value(top.min(vadj.upper() - vadj.page_size()).max(0.0)));
        if glow {
            self.start_glow(&glow::changed_lines(&old, new));
        }
    }

    fn start_glow(&self, lines: &[std::ops::Range<usize>]) {
        let Some(tag) = self.buffer.tag_table().lookup("glow") else { return };
        // a newer glow takes over; the older timer sees the change and stops
        let generation = self.glow.get().wrapping_add(1);
        self.glow.set(generation);
        let (s, e) = self.buffer.bounds();
        self.buffer.remove_tag(&tag, &s, &e);
        for r in lines {
            let Some(a) = self.buffer.iter_at_line(r.start as i32) else { continue };
            let b = self.buffer.iter_at_line(r.end as i32).unwrap_or_else(|| self.buffer.end_iter());
            self.buffer.apply_tag(&tag, &a, &b);
        }
        if lines.is_empty() {
            return;
        }
        let paint = |tag: &gtk::TextTag, a: f32| {
            tag.set_paragraph_background_rgba(Some(&gtk::gdk::RGBA::new(1.0, 0.76, 0.25, a)));
        };
        paint(&tag, GLOW_ALPHA);
        let (buffer, current, start) = (self.buffer.clone(), self.glow.clone(), Instant::now());
        glib::timeout_add_local(GLOW_STEP, move || {
            if current.get() != generation {
                return glib::ControlFlow::Break;
            }
            let t = start.elapsed().as_secs_f32() / GLOW_FOR.as_secs_f32();
            if t >= 1.0 {
                let (s, e) = buffer.bounds();
                buffer.remove_tag(&tag, &s, &e);
                return glib::ControlFlow::Break;
            }
            paint(&tag, GLOW_ALPHA * (1.0 - t));
            glib::ControlFlow::Continue
        });
    }

    /// Show the model's state: title, editability and the note bar.
    fn refresh(&self) {
        let m = self.model.borrow();
        let name = file_name(&m.path);
        self.title.set_text(&if m.is_dirty() { format!("{name} •") } else { name.to_string() });
        self.title.set_tooltip_text(Some(&m.path));
        self.view.set_editable(m.editable());
        self.scroll.set_visible(m.state != TabState::CantShow);
        let note = m.note();
        self.note.set_visible(note.is_some());
        self.note_label.set_text(note.unwrap_or(""));
        self.keep.set_visible(m.state == TabState::Conflict);
        self.use_new.set_visible(m.state == TabState::Conflict);
        self.edit_anyway.set_visible(m.state == TabState::Lossy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_tabs_never_save() {
        use TabState::*;
        for st in [Normal, Unsaved, Conflict, Deleted, ReadOnly, CantShow, Lossy] {
            for force in [false, true] {
                assert!(!may_save(true, st, force, false), "{st:?}");
            }
        }
        assert!(may_save(false, Normal, false, false));
        assert!(may_save(false, Unsaved, true, true), "closing tries once more");
        assert!(!may_save(false, Unsaved, false, true), "waiting to retry");
        assert!(!may_save(false, Conflict, true, false));
    }
}
