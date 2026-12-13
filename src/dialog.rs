//! A small question drop over a window: a message, a line of detail and a
//! row of bead buttons. Own window (not `gtk::AlertDialog`) so it gets the
//! Safyre look through `style::adopt`.

use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

/// Ask `message`; `on(i)` gets the index of the button pressed, or None when
/// the question is dismissed (Escape). The first button is the safe choice and
/// has focus; with `danger` the last one is drawn as destructive.
pub fn ask(
    parent: &impl IsA<gtk::Window>,
    message: &str,
    detail: &str,
    buttons: &[&str],
    danger: bool,
    on: impl Fn(Option<usize>) + 'static,
) -> gtk::Window {
    let title = gtk::Label::new(Some(message));
    title.add_css_class("ask-title");
    title.set_xalign(0.0);
    title.set_wrap(true);
    let body = gtk::Label::new(Some(detail));
    body.set_xalign(0.0);
    body.set_wrap(true);
    body.set_max_width_chars(48);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.add_css_class("ask");
    content.append(&title);
    content.append(&body);
    content.append(&row);
    let win = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .decorated(false)
        .resizable(false)
        .title(message)
        .child(&content)
        .build();
    crate::style::adopt(&win);
    let on = Rc::new(on);
    let mut first = None;
    for (i, label) in buttons.iter().enumerate() {
        let b = gtk::Button::with_label(label);
        b.add_css_class("bead");
        if danger && i + 1 == buttons.len() {
            b.add_css_class("destructive-action");
        }
        let (w, on) = (win.downgrade(), on.clone());
        b.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                w.destroy();
            }
            on(Some(i));
        });
        row.append(&b);
        first.get_or_insert(b);
    }
    let keys = gtk::EventControllerKey::new();
    let (w, on2) = (win.downgrade(), on.clone());
    keys.connect_key_pressed(move |_, key, _, _| {
        if key != gtk::gdk::Key::Escape {
            return glib::Propagation::Proceed;
        }
        if let Some(w) = w.upgrade() {
            w.destroy();
        }
        on2(None);
        glib::Propagation::Stop
    });
    win.add_controller(keys);
    win.present();
    if let Some(b) = first {
        b.grab_focus();
    }
    win
}

/// Ask for a line of text: `message`, `detail`, an entry holding `initial`,
/// then Cancel and `ok`. `on` gets the text (trimmed, never empty) or None.
/// Enter in the entry means `ok`; Escape means Cancel.
pub fn ask_text(
    parent: &impl IsA<gtk::Window>,
    message: &str,
    detail: &str,
    initial: &str,
    ok: &str,
    on: impl Fn(Option<String>) + 'static,
) -> gtk::Window {
    let title = gtk::Label::new(Some(message));
    title.add_css_class("ask-title");
    title.set_xalign(0.0);
    title.set_wrap(true);
    let body = gtk::Label::new(Some(detail));
    body.set_xalign(0.0);
    body.set_wrap(true);
    body.set_max_width_chars(48);
    let entry = gtk::Entry::new();
    entry.add_css_class("ask-entry");
    entry.set_text(initial);
    let cancel = gtk::Button::with_label("Cancel");
    let go = gtk::Button::with_label(ok);
    for b in [&cancel, &go] {
        b.add_css_class("bead");
    }
    go.add_css_class("suggested-action");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    row.append(&cancel);
    row.append(&go);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.add_css_class("ask");
    content.append(&title);
    content.append(&body);
    content.append(&entry);
    content.append(&row);
    let win = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .decorated(false)
        .resizable(false)
        .title(message)
        .child(&content)
        .build();
    crate::style::adopt(&win);
    let on = Rc::new(on);
    let answer = {
        let (w, e, on) = (win.downgrade(), entry.downgrade(), on.clone());
        Rc::new(move |yes: bool| {
            let text = e.upgrade().map(|e| e.text().trim().to_string()).filter(|t| !t.is_empty());
            if yes && text.is_none() {
                return; // nothing typed: keep asking
            }
            if let Some(w) = w.upgrade() {
                w.destroy();
            }
            on(if yes { text } else { None });
        })
    };
    let a = answer.clone();
    go.connect_clicked(move |_| a(true));
    let a = answer.clone();
    entry.connect_activate(move |_| a(true));
    let a = answer.clone();
    cancel.connect_clicked(move |_| a(false));
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key != gtk::gdk::Key::Escape {
            return glib::Propagation::Proceed;
        }
        answer(false);
        glib::Propagation::Stop
    });
    win.add_controller(keys);
    win.present();
    entry.grab_focus();
    win
}
