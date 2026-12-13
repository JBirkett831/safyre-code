//! Loads the app CSS and makes the "safyre" / "safyre-dark" GtkSourceView
//! schemes findable. Pattern adapted from SafNet's `install_css` in
//! `src/chrome/mod.rs`.

use gtk::gdk;
use std::path::PathBuf;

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
}

/// Schemes are embedded and written to the cache folder, so dev runs and
/// installed runs behave the same; that folder joins the search path.
fn install_schemes() {
    let dir = gtk::glib::user_cache_dir().join("safyre-code").join("styles");
    if write_schemes(&dir).is_ok() {
        add_search_path(dir);
    }
}

fn write_schemes(dir: &PathBuf) -> std::io::Result<()> {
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
    use sourceview5::prelude::*;
    let mgr = sourceview5::StyleSchemeManager::default();
    mgr.append_search_path(&dir.to_string_lossy());
}
