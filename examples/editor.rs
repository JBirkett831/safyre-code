//! Manual check for the editor tabs: `cargo run --example editor -- <file>...`
//! Opens the files in an editor drop. Saves ~1 s after typing stops; changes
//! made outside are picked up by a simple stamp check every half second
//! (the real app watches files instead).
//!
//! For checks without a keyboard: `EDITOR_CHECK_TYPE="2:hello\n;8:more"` types
//! each text at the cursor after that many seconds, like keystrokes.
//! `EDITOR_CHECK_RECOVERY=<dir>` puts the recovery store elsewhere.
//! With `EDITOR_CHECK_SHOTS=<dir>`, creating `<dir>/shoot` saves the window as
//! `<dir>/shot-<n>.png` (works while the screen is locked).

use gtk::glib;
use gtk::prelude::*;
use safyre_code::editor::view::EditorTabs;
use safyre_code::fs::{ProjectFs, local::LocalFs};
use safyre_code::keys::Mods;
use safyre_code::location::Location;
use safyre_code::recovery::Recovery;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

fn main() -> glib::ExitCode {
    let files: Vec<PathBuf> = std::env::args().skip(1).map(|a| std::fs::canonicalize(&a).expect("file exists")).collect();
    assert!(!files.is_empty(), "usage: editor <file>...");
    let app = gtk::Application::builder()
        .application_id("org.safyre.Code.EditorExample")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_startup(|_| safyre_code::style::install(&gtk::gdk::Display::default().expect("display")));
    app.connect_activate(move |app| {
        let fs: Rc<dyn ProjectFs> = Rc::new(LocalFs);
        // a throwaway recovery store, so the check never touches the real one
        let root = std::env::var_os("EDITOR_CHECK_RECOVERY").map(PathBuf::from);
        let root = root.unwrap_or_else(|| std::env::temp_dir().join("safyre-code-example-recovery"));
        let rec = Rc::new(Recovery::new(root));
        let loc = Location::Local(files[0].parent().expect("folder").to_path_buf());
        let tabs = EditorTabs::new(fs.clone(), rec, loc);
        for f in &files {
            tabs.open(&f.to_string_lossy()).expect("open");
        }
        tabs.connect_saved(|p| eprintln!("saved {p}"));
        let win = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Safyre Code editor check")
            .default_width(900)
            .default_height(600)
            .decorated(false)
            .child(&tabs.widget())
            .build();
        safyre_code::style::adopt(&win);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let t = tabs.clone();
        keys.connect_key_pressed(move |_, key, _, state| match key.name() {
            Some(name) if t.key(&name, Mods::from_gdk(state)) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        });
        win.add_controller(keys);
        let t = tabs.clone();
        win.connect_is_active_notify(move |w| {
            if !w.is_active() {
                t.flush();
            }
        });
        let t = tabs.clone();
        win.connect_close_request(move |_| {
            t.flush();
            glib::Propagation::Proceed
        });
        let t = tabs.clone();
        glib::timeout_add_local(Duration::from_millis(500), move || {
            for p in t.paths() {
                if let Ok(d) = fs.stamp(&p) {
                    t.external(&p, d);
                }
            }
            glib::ControlFlow::Continue
        });
        scripted_typing(&tabs);
        shot_on_request(&win);
        win.present();
    });
    app.run_with_args(&["editor"])
}

fn scripted_typing(tabs: &EditorTabs) {
    let Ok(plan) = std::env::var("EDITOR_CHECK_TYPE") else { return };
    for step in plan.split(';') {
        let Some((secs, text)) = step.split_once(':') else { continue };
        let Ok(secs) = secs.parse::<f64>() else { continue };
        let text = text.replace("\\n", "\n");
        let t = tabs.clone();
        glib::timeout_add_local_once(Duration::from_secs_f64(secs), move || {
            if let Some(v) = t.active_view() {
                let b = v.buffer();
                b.insert_interactive_at_cursor(&text, v.is_editable());
                eprintln!("typed {text:?}");
            }
        });
    }
}

fn shot_on_request(win: &gtk::ApplicationWindow) {
    let Ok(dir) = std::env::var("EDITOR_CHECK_SHOTS") else { return };
    let win = win.clone();
    let n = std::cell::Cell::new(0);
    let request = std::path::Path::new(&dir).join("shoot");
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if std::fs::remove_file(&request).is_err() {
            return glib::ControlFlow::Continue;
        }
        n.set(n.get() + 1);
        let paintable = gtk::WidgetPaintable::new(Some(&win));
        let (w, h) = (win.width() as f64, win.height() as f64);
        let snap = gtk::Snapshot::new();
        paintable.snapshot(&snap, w, h);
        if let (Some(node), Some(r)) = (snap.to_node(), win.renderer()) {
            let path = format!("{dir}/shot-{}.png", n.get());
            match r.render_texture(&node, None).save_to_png(&path) {
                Ok(()) => eprintln!("shot {path}"),
                Err(e) => eprintln!("shot failed: {e}"),
            }
        }
        glib::ControlFlow::Continue
    });
}
