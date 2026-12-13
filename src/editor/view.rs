//! The editor tab widget: a notebook of sourceview5 views, each over a
//! [`TabModel`]. All file rules live in the model; this file only shows them.
//!
//! File access is synchronous on the main thread for now (a slow server
//! blocks the window while a save or reload runs).

use super::{TabModel, TabState, glow};
use crate::fs::{Kind, ProjectFs, Stamp};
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
    note_buttons: gtk::Box,
    find: Find,
    /// Set while we change the buffer ourselves (load/reload), so it isn't an edit.
    loading: Cell<bool>,
    /// The edit (by its time) last copied to the recovery store, and when.
    stashed: Cell<Option<Instant>>,
    stashed_at: Cell<Option<Instant>>,
    /// Glow generation: bumping it stops an older fade.
    glow: Rc<Cell<u32>>,
}

struct Find {
    bar: gtk::Revealer,
    entry: gtk::SearchEntry,
    replace_row: gtk::Box,
    replace: gtk::Entry,
    status: gtk::Label,
    search: sourceview5::SearchContext,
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
        let notebook = gtk::Notebook::builder().scrollable(true).show_border(false).hexpand(true).vexpand(true).build();
        notebook.add_css_class("editor-tabs");
        let me = EditorTabs {
            inner: Rc::new(Inner { notebook, fs, rec, loc, tabs: RefCell::new(Vec::new()), on_saved: RefCell::new(Vec::new()) }),
        };
        // autosave on tab switch
        let weak = Rc::downgrade(&me.inner);
        me.inner.notebook.connect_switch_page(move |_, _, _| {
            if let Some(inner) = weak.upgrade() {
                EditorTabs { inner }.flush();
            }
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

    /// Reopen a file with text from the recovery store (project reopened after
    /// a crash or a lost connection). Differs from disk → the conflict bar.
    pub fn open_recovered(&self, path: &str, text: String) -> anyhow::Result<()> {
        self.open(path)?;
        let tab = self.tab(path).expect("just opened");
        tab.model.borrow_mut().restore(text, Instant::now());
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

    /// Any tab with text not yet on disk (unsaved, failed save, conflict, deleted).
    pub fn has_unsaved(&self) -> bool {
        self.tabs().iter().any(|t| t.model.borrow().is_dirty())
    }

    /// Called after a real save lands, with the path (preview reload, language servers).
    pub fn connect_saved(&self, f: impl Fn(&str) + 'static) {
        self.inner.on_saved.borrow_mut().push(Rc::new(f));
    }

    // ---- saving ----

    /// Ctrl/Super+S: save the tab in front (a deleted file is recreated).
    pub fn save_active(&self) {
        if let Some(t) = self.active() {
            self.save_tab(&t);
        }
    }

    /// Save every tab that autosave may save, now (tab switch, focus loss,
    /// close). Tabs waiting on Keep mine / Use the new version, or deleted
    /// outside, only update their recovery copy.
    pub fn flush(&self) {
        for t in self.tabs() {
            self.flush_tab(&t);
        }
    }

    fn flush_tab(&self, t: &Tab) {
        let (dirty, state) = {
            let m = t.model.borrow();
            (m.is_dirty(), m.state)
        };
        if !dirty {
            return;
        }
        if matches!(state, TabState::Normal | TabState::Unsaved) {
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
            if due {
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

    fn stash(&self, t: &Tab) {
        t.sync();
        let m = t.model.borrow();
        match m.stash(&self.inner.rec, &self.inner.loc) {
            Ok(()) => {
                t.stashed.set(m.dirty_since);
                t.stashed_at.set(Some(Instant::now()));
            }
            Err(e) => eprintln!("safyre-code: recovery copy of {} failed: {e:#}", m.path),
        }
    }

    fn save_tab(&self, t: &Tab) {
        t.sync();
        let saved = {
            let mut m = t.model.borrow_mut();
            let before = m.loaded;
            if let Err(e) = m.save(&*self.inner.fs, &self.inner.rec, &self.inner.loc) {
                eprintln!("safyre-code: not saved {}: {e:#}", m.path);
            }
            (m.loaded != before).then(|| m.path.clone())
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
    /// the recovery store.
    pub fn close(&self, path: &str) {
        let Some(t) = self.tab(path) else { return };
        self.flush_tab(&t);
        if t.model.borrow().is_dirty() {
            self.stash(&t);
        }
        self.inner.tabs.borrow_mut().retain(|x| !Rc::ptr_eq(x, &t));
        if let Some(n) = self.inner.notebook.page_num(&t.page) {
            self.inner.notebook.remove_page(Some(n));
        }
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
            t.open_find(false);
        }
    }

    /// Ctrl/Super+H
    pub fn replace(&self) {
        if let Some(t) = self.active() {
            t.open_find(true);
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
                Some(p) => self.close(&p),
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
        let note_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let keep = gtk::Button::with_label("Keep mine");
        let use_new = gtk::Button::with_label("Use the new version");
        note_buttons.append(&keep);
        note_buttons.append(&use_new);
        let note = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        note.add_css_class("tab-note");
        note.append(&note_label);
        note.append(&note_buttons);

        let find = Find::new(&buffer);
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
            note_buttons,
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
        self.wire(&tab, &keep, &use_new);

        self.inner.tabs.borrow_mut().push(tab.clone());
        self.inner.notebook.append_page(&tab.page, Some(&tab.title));
        self.inner.notebook.set_tab_reorderable(&tab.page, true);
        tab
    }

    fn wire(&self, tab: &Rc<Tab>, keep: &gtk::Button, use_new: &gtk::Button) {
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
                EditorTabs { inner }.flush_tab(&t);
            }
        });
        tab.view.add_controller(focus);
        let (me, w) = (Rc::downgrade(&self.inner), Rc::downgrade(tab));
        keep.connect_clicked(move |_| {
            if let (Some(inner), Some(t)) = (me.upgrade(), w.upgrade()) {
                EditorTabs { inner }.keep_mine(&t);
            }
        });
        let (me, w) = (Rc::downgrade(&self.inner), Rc::downgrade(tab));
        use_new.connect_clicked(move |_| {
            if let (Some(inner), Some(t)) = (me.upgrade(), w.upgrade()) {
                EditorTabs { inner }.use_new(&t);
            }
        });
        tab.find.wire(tab);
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
        self.view.set_editable(!matches!(m.state, TabState::ReadOnly | TabState::CantShow));
        self.scroll.set_visible(m.state != TabState::CantShow && !matches!(m.kind, Kind::Binary | Kind::Huge));
        let note = match m.state {
            TabState::Normal => None,
            TabState::Conflict => Some("Changed outside —"),
            TabState::Deleted => Some("Deleted"),
            TabState::ReadOnly => Some("Read-only here"),
            TabState::CantShow => Some("Can't show this file here"),
            TabState::Unsaved => Some("Not saved yet — reconnecting…"),
        };
        self.note.set_visible(note.is_some());
        self.note_label.set_text(note.unwrap_or(""));
        self.note_buttons.set_visible(m.state == TabState::Conflict);
    }

    fn open_find(&self, replace: bool) {
        let f = &self.find;
        // start from the selection, if any
        if let Some((s, e)) = self.buffer.selection_bounds()
            && s.line() == e.line()
        {
            f.entry.set_text(&self.buffer.text(&s, &e, false));
        }
        f.replace_row.set_visible(replace && self.view.is_editable());
        f.bar.set_reveal_child(true);
        f.search.set_highlight(true);
        f.entry.grab_focus();
    }

    fn close_find(&self) {
        self.find.bar.set_reveal_child(false);
        self.find.search.set_highlight(false);
        self.view.grab_focus();
    }

    /// Select the next (or previous) match after the cursor.
    fn find_step(&self, forward: bool) -> bool {
        let s = &self.find.search;
        let (a, b) = self.buffer.selection_bounds().unwrap_or_else(|| {
            let i = self.buffer.iter_at_mark(&self.buffer.get_insert());
            (i, i)
        });
        let hit = if forward { s.forward(&b) } else { s.backward(&a) };
        match hit {
            Some((ms, me, _)) => {
                self.buffer.select_range(&ms, &me);
                self.view.scroll_mark_onscreen(&self.buffer.get_insert());
                true
            }
            None => false,
        }
    }

    fn replace_one(&self) {
        let s = &self.find.search;
        if let Some((mut a, mut b)) = self.buffer.selection_bounds()
            && s.occurrence_position(&a, &b) > 0
        {
            let with = self.find.replace.text();
            let _ = s.replace(&mut a, &mut b, &with);
        }
        self.find_step(true);
    }

    fn replace_all(&self) {
        let with = self.find.replace.text();
        match self.find.search.replace_all(&with) {
            Ok(n) => self.find.status.set_text(&format!("Replaced {n}")),
            Err(_) => self.find.status.set_text("Couldn't replace"),
        }
    }
}

impl Find {
    fn new(buffer: &sourceview5::Buffer) -> Find {
        let settings = sourceview5::SearchSettings::new();
        settings.set_wrap_around(true);
        let search = sourceview5::SearchContext::new(buffer, Some(&settings));
        search.set_highlight(false);
        let entry = gtk::SearchEntry::builder().placeholder_text("Find").hexpand(true).build();
        let status = gtk::Label::new(None);
        status.add_css_class("dim-label");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.append(&entry);
        row.append(&status);
        let replace = gtk::Entry::builder().placeholder_text("Replace with").hexpand(true).build();
        let one = gtk::Button::with_label("Replace");
        let all = gtk::Button::with_label("Replace all");
        one.set_widget_name("replace-one");
        all.set_widget_name("replace-all");
        let replace_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        replace_row.append(&replace);
        replace_row.append(&one);
        replace_row.append(&all);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
        col.add_css_class("find-bar");
        col.append(&row);
        col.append(&replace_row);
        let bar = gtk::Revealer::builder().child(&col).reveal_child(false).build();
        Find { bar, entry, replace_row, replace, status, search }
    }

    fn wire(&self, tab: &Rc<Tab>) {
        let w = Rc::downgrade(tab);
        self.entry.connect_search_changed(move |e| {
            if let Some(t) = w.upgrade() {
                let q = e.text();
                t.find.search.settings().set_search_text((!q.is_empty()).then_some(q.as_str()));
                // jump to the first match from where the selection starts
                if let Some((a, _)) = t.buffer.selection_bounds() {
                    t.buffer.place_cursor(&a);
                }
                t.find_step(true);
            }
        });
        let w = Rc::downgrade(tab);
        self.entry.connect_activate(move |_| {
            if let Some(t) = w.upgrade() {
                t.find_step(true);
            }
        });
        let w = Rc::downgrade(tab);
        self.entry.connect_next_match(move |_| {
            if let Some(t) = w.upgrade() {
                t.find_step(true);
            }
        });
        let w = Rc::downgrade(tab);
        self.entry.connect_previous_match(move |_| {
            if let Some(t) = w.upgrade() {
                t.find_step(false);
            }
        });
        let w = Rc::downgrade(tab);
        self.entry.connect_stop_search(move |_| {
            if let Some(t) = w.upgrade() {
                t.close_find();
            }
        });
        let w = Rc::downgrade(tab);
        self.search.connect_occurrences_count_notify(move |s| {
            if let Some(t) = w.upgrade() {
                let n = s.occurrences_count();
                let q = t.find.entry.text();
                t.find.status.set_text(&match n {
                    _ if q.is_empty() => String::new(),
                    -1 => String::new(),
                    0 => "Not found".to_string(),
                    1 => "1 found".to_string(),
                    n => format!("{n} found"),
                });
            }
        });
        let buttons: Vec<gtk::Button> = {
            let mut v = Vec::new();
            let mut c = self.replace_row.first_child();
            while let Some(w) = c {
                c = w.next_sibling();
                if let Ok(b) = w.downcast::<gtk::Button>() {
                    v.push(b);
                }
            }
            v
        };
        for b in buttons {
            let w = Rc::downgrade(tab);
            let all = b.widget_name() == "replace-all";
            b.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    if all { t.replace_all() } else { t.replace_one() }
                }
            });
        }
        let w = Rc::downgrade(tab);
        self.replace.connect_activate(move |_| {
            if let Some(t) = w.upgrade() {
                t.replace_one();
            }
        });
    }
}
