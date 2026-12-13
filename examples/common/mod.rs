//! Helpers shared by the manual-check examples: find widgets, press
//! buttons, render windows to PNG without a screen grab (the session may be
//! locked), force the dark look.
#![allow(dead_code)]

use gtk::glib;
use gtk::prelude::*;

/// Dark colours for this process only.
pub fn force_dark() {
    let Some(s) = gtk::Settings::default() else { return };
    s.set_gtk_application_prefer_dark_theme(true);
    if let Some(spec) = s.find_property("gtk-interface-color-scheme")
        && let Some(v) = glib::EnumClass::with_type(spec.value_type()).and_then(|c| c.to_value_by_nick("dark"))
    {
        s.set_property_from_value("gtk-interface-color-scheme", &v);
    }
}

/// Every widget under the app's windows (popovers included).
pub fn all_widgets(app: &gtk::Application) -> Vec<gtk::Widget> {
    fn walk(w: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
        out.push(w.clone());
        let mut c = w.first_child();
        while let Some(ch) = c {
            walk(&ch, out);
            c = ch.next_sibling();
        }
    }
    let mut out = Vec::new();
    // this process only has the check's own windows
    let _ = app;
    for win in gtk::Window::list_toplevels() {
        if win.is::<gtk::Window>() && win.is_visible() {
            walk(&win, &mut out);
        }
    }
    out
}

pub fn click(app: &gtk::Application, label: &str) {
    for w in all_widgets(app) {
        if !w.is_drawable() {
            continue;
        }
        if let Some(b) = w.downcast_ref::<gtk::CheckButton>()
            && b.label().as_deref() == Some(label)
        {
            b.set_active(!b.is_active());
            return;
        }
        if let Some(b) = w.downcast_ref::<gtk::Button>()
            && b.label().as_deref() == Some(label)
        {
            b.emit_clicked();
            return;
        }
    }
    eprintln!("no button {label:?}");
}

pub fn shoot(app: &gtk::Application, dir: &str, name: &str) {
    let targets = all_widgets(app).into_iter().filter(|w| w.is::<gtk::Window>() || (w.is::<gtk::Popover>() && w.is_visible()));
    for (n, w) in targets.enumerate() {
        eprintln!("shooting {} {}x{}", w.type_().name(), w.width(), w.height());
        let paintable = gtk::WidgetPaintable::new(Some(&w));
        let (width, height) = (w.width() as f64, w.height() as f64);
        let snap = gtk::Snapshot::new();
        paintable.snapshot(&snap, width, height);
        let renderer = w.native().and_then(|n| n.renderer());
        if let (Some(node), Some(r)) = (snap.to_node(), renderer) {
            let path = format!("{dir}/{name}-{n}.png");
            match r.render_texture(&node, None).save_to_png(&path) {
                Ok(()) => eprintln!("shot {path}"),
                Err(e) => eprintln!("shot failed: {e}"),
            }
        }
    }
}
