//! Application shell and the start window. Window setup adapted from SafNet's
//! `src/window.rs` (undecorated window, meniscus draws the drop).

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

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
    // which presents the existing start window instead of opening another.
    app.connect_activate(|app| {
        if let Some(win) = app.windows().into_iter().next() {
            win.present();
        } else {
            start_window(app).present();
        }
    });
    app.run()
}

/// The start drop. Empty for now; the project list arrives later.
fn start_window(app: &gtk::Application) -> gtk::ApplicationWindow {
    let title = gtk::Label::new(Some("Safyre Code"));
    title.add_css_class("start-title");
    title.set_halign(gtk::Align::Center);
    title.set_valign(gtk::Align::Center);
    let win = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Safyre Code")
        .default_width(900)
        .default_height(640)
        // meniscus draws the drop: no title strip.
        .decorated(false)
        .child(&title)
        .build();
    crate::style::adopt(&win);
    win
}
