//! Find / replace bar for one editor tab (GtkSourceView's SearchContext).

use gtk::prelude::*;
use sourceview5::prelude::*;
use std::rc::Rc;

pub struct Find {
    pub bar: gtk::Revealer,
    entry: gtk::SearchEntry,
    replace_row: gtk::Box,
    replace: gtk::Entry,
    replace_one: gtk::Button,
    replace_all: gtk::Button,
    status: gtk::Label,
    search: sourceview5::SearchContext,
    buffer: sourceview5::Buffer,
    view: sourceview5::View,
}

impl Find {
    pub fn new(view: &sourceview5::View) -> Rc<Find> {
        let buffer: sourceview5::Buffer = view.buffer().downcast().expect("a sourceview buffer");
        let settings = sourceview5::SearchSettings::new();
        settings.set_wrap_around(true);
        let search = sourceview5::SearchContext::new(&buffer, Some(&settings));
        search.set_highlight(false);
        let entry = gtk::SearchEntry::builder().placeholder_text("Find").hexpand(true).build();
        let status = gtk::Label::new(None);
        status.add_css_class("dim-label");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.append(&entry);
        row.append(&status);
        let replace = gtk::Entry::builder().placeholder_text("Replace with").hexpand(true).build();
        let replace_one = gtk::Button::with_label("Replace");
        let replace_all = gtk::Button::with_label("Replace all");
        let replace_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        replace_row.append(&replace);
        replace_row.append(&replace_one);
        replace_row.append(&replace_all);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
        col.add_css_class("find-bar");
        col.append(&row);
        col.append(&replace_row);
        let bar = gtk::Revealer::builder().child(&col).reveal_child(false).build();
        let f = Rc::new(Find {
            bar,
            entry,
            replace_row,
            replace,
            replace_one,
            replace_all,
            status,
            search,
            buffer,
            view: view.clone(),
        });
        f.wire();
        f
    }

    /// Ctrl/Super+F (and +H with `replace`); starts from a one-line selection.
    pub fn open(&self, replace: bool) {
        if let Some((s, e)) = self.buffer.selection_bounds()
            && s.line() == e.line()
        {
            self.entry.set_text(&self.buffer.text(&s, &e, false));
        }
        // replacing edits the buffer directly, so only where editing is allowed
        self.replace_row.set_visible(replace && self.view.is_editable());
        self.bar.set_reveal_child(true);
        self.search.set_highlight(true);
        self.entry.grab_focus();
    }

    fn close(&self) {
        self.bar.set_reveal_child(false);
        self.search.set_highlight(false);
        self.view.grab_focus();
    }

    /// Select the next (or previous) match after the cursor.
    fn step(&self, forward: bool) -> bool {
        let (a, b) = self.buffer.selection_bounds().unwrap_or_else(|| {
            let i = self.buffer.iter_at_mark(&self.buffer.get_insert());
            (i, i)
        });
        let hit = if forward { self.search.forward(&b) } else { self.search.backward(&a) };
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
        if !self.view.is_editable() {
            return;
        }
        if let Some((mut a, mut b)) = self.buffer.selection_bounds()
            && self.search.occurrence_position(&a, &b) > 0
        {
            let with = self.replace.text();
            let _ = self.search.replace(&mut a, &mut b, &with);
        }
        self.step(true);
    }

    fn replace_all(&self) {
        if !self.view.is_editable() {
            return;
        }
        let with = self.replace.text();
        match self.search.replace_all(&with) {
            Ok(n) => self.status.set_text(&format!("Replaced {n}")),
            Err(_) => self.status.set_text("Couldn't replace"),
        }
    }

    fn wire(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        self.entry.connect_search_changed(move |e| {
            if let Some(f) = w.upgrade() {
                let q = e.text();
                f.search.settings().set_search_text((!q.is_empty()).then_some(q.as_str()));
                // jump to the first match from where the selection starts
                if let Some((a, _)) = f.buffer.selection_bounds() {
                    f.buffer.place_cursor(&a);
                }
                f.step(true);
            }
        });
        let w = Rc::downgrade(self);
        self.entry.connect_activate(move |_| {
            if let Some(f) = w.upgrade() {
                f.step(true);
            }
        });
        let w = Rc::downgrade(self);
        self.entry.connect_next_match(move |_| {
            if let Some(f) = w.upgrade() {
                f.step(true);
            }
        });
        let w = Rc::downgrade(self);
        self.entry.connect_previous_match(move |_| {
            if let Some(f) = w.upgrade() {
                f.step(false);
            }
        });
        let w = Rc::downgrade(self);
        self.entry.connect_stop_search(move |_| {
            if let Some(f) = w.upgrade() {
                f.close();
            }
        });
        let w = Rc::downgrade(self);
        self.search.connect_occurrences_count_notify(move |s| {
            if let Some(f) = w.upgrade() {
                let empty = f.entry.text().is_empty();
                f.status.set_text(&match s.occurrences_count() {
                    _ if empty => String::new(),
                    -1 => String::new(), // still counting
                    0 => "Not found".to_string(),
                    1 => "1 found".to_string(),
                    n => format!("{n} found"),
                });
            }
        });
        let w = Rc::downgrade(self);
        self.replace_one.connect_clicked(move |_| {
            if let Some(f) = w.upgrade() {
                f.replace_one();
            }
        });
        let w = Rc::downgrade(self);
        self.replace_all.connect_clicked(move |_| {
            if let Some(f) = w.upgrade() {
                f.replace_all();
            }
        });
        let w = Rc::downgrade(self);
        self.replace.connect_activate(move |_| {
            if let Some(f) = w.upgrade() {
                f.replace_one();
            }
        });
    }
}
