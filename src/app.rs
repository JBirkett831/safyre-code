//! Application shell: one instance, the shared project list and recovery
//! store, and the start drop.

use crate::projects::{self, Store};
use crate::recovery::{self, Recovery};
use crate::window::Shared;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

pub const APP_ID: &str = "org.safyre.Code";

pub fn run() -> glib::ExitCode {
    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::empty())
        .build();
    app.connect_startup(|_| {
        if let Some(display) = gtk::gdk::Display::default() {
            crate::style::install(&display);
        }
    });
    // Single instance: a second launch sends `activate` to the first process,
    // which brings the start drop forward (or opens it again).
    let shared: RefCell<Option<Shared>> = RefCell::new(None);
    app.connect_activate(move |app| {
        let s = shared.borrow_mut().get_or_insert_with(load_shared).clone();
        crate::start::show(app, &s);
    });
    app.run()
}

/// The project list and recovery store every drop shares. Without a home
/// folder they live in this user's own runtime folder (0700, not a shared
/// /tmp path) for this session.
fn load_shared() -> Shared {
    let spare = glib::user_runtime_dir().join("safyre-code-data");
    let list = projects::default_path().unwrap_or_else(|| spare.join("projects.json"));
    let rec = recovery::default_root().unwrap_or_else(|| spare.join("recovery"));
    Shared { store: Rc::new(RefCell::new(Store::load(&list))), rec: Rc::new(Recovery::new(rec)) }
}
