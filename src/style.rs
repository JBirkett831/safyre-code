//! Loads the app CSS and makes the "safyre" / "safyre-dark" GtkSourceView
//! schemes findable. Pattern adapted from SafNet's `install_css` in
//! `src/chrome/mod.rs`.

use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use std::path::{Path, PathBuf};

const CSS: &str = include_str!("style.css");
const SCHEMES: [(&str, &str); 2] = [
    ("safyre.xml", include_str!("../data/safyre-code.xml")),
    ("safyre-dark.xml", include_str!("../data/safyre-code-dark.xml")),
];

pub fn install(display: &gdk::Display) {
    let css = gtk::CssProvider::new();
    css.load_from_string(CSS);
    gtk::style_context_add_provider_for_display(
        display,
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    install_schemes();
    watch_theme();
}

/// Marks a window as ours: scoped CSS class plus the live `dark` class.
/// Every window the app makes must go through this.
pub fn adopt(window: &impl IsA<gtk::Widget>) {
    window.add_css_class("safyre-code");
    set_dark_class(window.upcast_ref(), is_dark());
}

fn set_dark_class(w: &gtk::Widget, dark: bool) {
    if dark {
        w.add_css_class("dark");
    } else {
        w.remove_css_class("dark");
    }
}

/// Whether the system asks for dark: GTK's prefer-dark or the colour scheme
/// (adapted from SafNet's `watch_theme` in `src/chrome/mod.rs`).
pub fn is_dark() -> bool {
    let Some(s) = gtk::Settings::default() else {
        return false;
    };
    let scheme = s.find_property("gtk-interface-color-scheme").and_then(|_| {
        let v = s.property_value("gtk-interface-color-scheme");
        glib::EnumValue::from_value(&v).map(|(_, e)| e.nick().to_string())
    });
    s.is_gtk_application_prefer_dark_theme() || scheme.as_deref() == Some("dark")
}

/// Runs `f(dark)` whenever the system switches light/dark (e.g. the editor
/// swaps its colour scheme). Lives as long as the app.
pub fn on_dark_change(f: impl Fn(bool) + 'static) {
    let Some(settings) = gtk::Settings::default() else {
        return;
    };
    let f = std::rc::Rc::new(f);
    for prop in ["gtk-application-prefer-dark-theme", "gtk-interface-color-scheme"] {
        if settings.find_property(prop).is_some() {
            let f = f.clone();
            settings.connect_notify_local(Some(prop), move |_, _| f(is_dark()));
        }
    }
}

fn watch_theme() {
    let Some(settings) = gtk::Settings::default() else {
        return;
    };
    for prop in ["gtk-application-prefer-dark-theme", "gtk-interface-color-scheme"] {
        if settings.find_property(prop).is_some() {
            settings.connect_notify_local(Some(prop), |_, _| {
                let dark = is_dark();
                for w in gtk::Window::list_toplevels() {
                    if w.has_css_class("safyre-code") {
                        set_dark_class(&w, dark);
                    }
                }
            });
        }
    }
}

/// Schemes are embedded and written to the cache folder, so dev runs and
/// installed runs behave the same; that folder joins the search path.
fn install_schemes() {
    let dir = gtk::glib::user_cache_dir().join("safyre-code").join("styles");
    if write_schemes(&dir).is_ok() {
        add_search_path(dir);
    }
}

fn write_schemes(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (name, xml) in SCHEMES {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(xml) {
            std::fs::write(path, xml)?;
        }
    }
    Ok(())
}

fn add_search_path(dir: PathBuf) {
    let mgr = sourceview5::StyleSchemeManager::default();
    mgr.append_search_path(&dir.to_string_lossy());
}
