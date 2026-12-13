//! The server folder picker: starts at the login's home folder, lists
//! folders only (dot and skip-list folders with Show hidden), up/down,
//! Open this folder. Listing runs off the GTK thread.

use super::{background, page, reconnect_interactive, needs_sign_in, show_hosts};
use crate::fs::{Entry, ProjectFs, SKIP, remote::RemoteFs};
use crate::location::Location;
use crate::ssh::{Conn, SshError};
use crate::start::{StartDrop, WeakDrop};
use anyhow::Result;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Folders the picker shows: folders only; dot folders and the skip-list
/// (`node_modules`, …) only with Show hidden.
pub fn picker_entries(entries: &[Entry], show_hidden: bool) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e.is_dir)
        .filter(|e| show_hidden || !(e.name.starts_with('.') || SKIP.contains(&e.name.as_str())))
        .map(|e| e.name.clone())
        .collect()
}

struct Picker {
    drop: WeakDrop,
    conn: Conn,
    /// None until the home folder is known.
    path: RefCell<Option<String>>,
    entries: RefCell<Vec<Entry>>,
    hidden: Cell<bool>,
    /// Only the newest listing is shown.
    turn: Cell<u32>,
    /// Folder names in the list, row by row.
    shown: RefCell<Vec<String>>,
    where_: gtk::Label,
    list: gtk::ListBox,
    note: gtk::Label,
    up: gtk::Button,
    open: gtk::Button,
}

/// Pick a folder on the server, starting at the login's home folder.
pub fn show_picker(drop: &StartDrop, conn: Conn) {
    drop.set_status(None, false);
    let p = page(drop, &format!("Choose a folder on {}", conn.host()), show_hosts);
    let up = gtk::Button::with_label("↑ Up");
    up.add_css_class("bead");
    let where_ = gtk::Label::new(None);
    where_.add_css_class("picker-path");
    where_.set_xalign(0.0);
    where_.set_ellipsize(gtk::pango::EllipsizeMode::Start);
    where_.set_hexpand(true);
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    bar.append(&up);
    bar.append(&where_);
    let list = gtk::ListBox::new();
    list.add_css_class("picker-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_activate_on_single_click(true);
    let note = gtk::Label::new(Some("Loading…"));
    note.add_css_class("placeholder");
    note.set_vexpand(true);
    let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&list).build();
    let hidden = gtk::CheckButton::with_label("Show hidden");
    let open = gtk::Button::with_label("Open this folder");
    open.add_css_class("bead");
    open.add_css_class("suggested-action");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let foot = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    foot.append(&hidden);
    foot.append(&spacer);
    foot.append(&open);
    p.append(&bar);
    p.append(&scroll);
    p.append(&note);
    p.append(&foot);
    let pk = Rc::new(Picker {
        drop: drop.downgrade(),
        conn,
        path: RefCell::new(None),
        entries: RefCell::new(Vec::new()),
        hidden: Cell::new(false),
        turn: Cell::new(0),
        shown: RefCell::new(Vec::new()),
        where_,
        list: list.clone(),
        note,
        up: up.clone(),
        open: open.clone(),
    });
    let w = Rc::downgrade(&pk);
    up.connect_clicked(move |_| {
        if let Some(pk) = w.upgrade() {
            let Some(path) = pk.path.borrow().clone() else { return };
            go(&pk, crate::tree::parent_of(&path).to_string());
        }
    });
    let w = Rc::downgrade(&pk);
    list.connect_row_activated(move |_, row| {
        let Some(pk) = w.upgrade() else { return };
        let Some(path) = pk.path.borrow().clone() else { return };
        let name = pk.shown.borrow().get(row.index() as usize).cloned();
        if let Some(name) = name {
            go(&pk, crate::tree::join(&path, &name));
        }
    });
    let w = Rc::downgrade(&pk);
    hidden.connect_toggled(move |c| {
        if let Some(pk) = w.upgrade() {
            pk.hidden.set(c.is_active());
            fill(&pk);
        }
    });
    let w = Rc::downgrade(&pk);
    open.connect_clicked(move |_| {
        let Some(pk) = w.upgrade() else { return };
        let (Some(path), Some(d)) = (pk.path.borrow().clone(), pk.drop.upgrade()) else { return };
        let loc = Location::Remote { host: pk.conn.host().to_string(), path };
        d.open_remote(&loc, pk.conn.clone());
    });
    drop.show_page("picker", &p);
    keep_alive(&p, pk.clone());
    go(&pk, String::new());
}

/// The page owns the picker state: dropped when the page goes.
fn keep_alive(page: &gtk::Box, pk: Rc<Picker>) {
    let keep = RefCell::new(Some(pk));
    page.connect_destroy(move |_| {
        keep.borrow_mut().take();
    });
}

/// List `path` (empty: the home folder) and show its folders.
fn go(pk: &Rc<Picker>, path: String) {
    let turn = pk.turn.get().wrapping_add(1);
    pk.turn.set(turn);
    pk.note.set_text("Loading…");
    pk.note.set_visible(true);
    pk.list.set_visible(false);
    pk.open.set_sensitive(false);
    pk.up.set_sensitive(false);
    let conn = pk.conn.clone();
    let w = Rc::downgrade(pk);
    background(
        move || -> Result<(String, Vec<Entry>)> {
            let fs = RemoteFs::new(conn);
            let path = if path.is_empty() { fs.home()? } else { path };
            let entries = fs.list(&path)?;
            Ok((path, entries))
        },
        move |r| {
            let Some(pk) = w.upgrade() else { return };
            if pk.turn.get() != turn {
                return;
            }
            match r {
                Ok((path, entries)) => {
                    *pk.path.borrow_mut() = Some(path);
                    *pk.entries.borrow_mut() = entries;
                    fill(&pk);
                }
                Err(e) => list_failed(&pk, &e),
            }
        },
    );
}

fn list_failed(pk: &Rc<Picker>, e: &anyhow::Error) {
    eprintln!("safyre-code: listing on {}: {e:#}", pk.conn.host());
    let have = pk.path.borrow().is_some();
    pk.up.set_sensitive(have && pk.path.borrow().as_deref() != Some("/"));
    pk.open.set_sensitive(have);
    pk.list.set_visible(have);
    pk.note.set_visible(!have);
    let Some(d) = pk.drop.upgrade() else { return };
    if needs_sign_in(e) {
        // sign in again, then show where we were
        let w = Rc::downgrade(pk);
        reconnect_interactive(&d.app(), pk.conn.host(), move |ok| {
            if let (true, Some(pk)) = (ok, w.upgrade()) {
                let at = pk.path.borrow().clone().unwrap_or_default();
                go(&pk, at);
            }
        });
        pk.note.set_text("Waiting for sign-in…");
        return;
    }
    let msg = match e.downcast_ref::<SshError>() {
        Some(SshError::Down) => format!("Lost the connection to {}", pk.conn.host()),
        _ => "Couldn't open that folder".to_string(),
    };
    pk.note.set_text(&msg);
    d.set_status(Some(&msg), true);
}

fn fill(pk: &Rc<Picker>) {
    let Some(path) = pk.path.borrow().clone() else { return };
    if let Some(d) = pk.drop.upgrade() {
        d.set_status(None, false);
    }
    pk.where_.set_text(&path);
    pk.up.set_sensitive(path != "/");
    pk.open.set_sensitive(true);
    pk.list.remove_all();
    let names = picker_entries(&pk.entries.borrow(), pk.hidden.get());
    for n in &names {
        let l = gtk::Label::new(Some(&format!("{n}/")));
        l.set_xalign(0.0);
        l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        pk.list.append(&l);
    }
    pk.list.set_visible(!names.is_empty());
    pk.note.set_visible(names.is_empty());
    pk.note.set_text("No folders here");
    *pk.shown.borrow_mut() = names;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_lists_folders_only() {
        let e = |n: &str, d: bool| Entry { name: n.into(), is_dir: d };
        let v = [e(".config", true), e("app", true), e("node_modules", true), e("notes.txt", false), e("srv", true)];
        assert_eq!(picker_entries(&v, false), ["app", "srv"]);
        assert_eq!(picker_entries(&v, true), [".config", "app", "node_modules", "srv"]);
    }
}
