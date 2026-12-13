//! Manual check for the start drop: `cargo run --example start`
//! Runs the real start drop with a throwaway project list and recovery store
//! (`START_CHECK_DATA=<dir>`, default a temp folder). `START_CHECK_DARK=1`
//! shows the dark colours.
//!
//! For checks without a keyboard or screen, `START_CHECK_CMDS=<dir>` reads
//! `<dir>/cmd` (one command per line, then the file is removed):
//!   shoot <name>       save every window and open popover as <dir>/<name>-<n>.png
//!   click <label>      press a visible button with that label
//!   bead <name>        press the project or server bead with that name
//!   menu <name>        right-click menu of the project bead with that name
//!   search <text>      type into the filter
//!   set <n> <text>     put text in the n-th visible text box (0 = first)
//!   row <name>         open a folder in the server folder picker
//!   open <path>        what Open folder… does with the chosen folder
//!   term <text>        type into the sign-in terminal (`\n` for Enter)
//!   popovers           print whether each open popover is mapped (and its size)
//!   windows            print the open windows' titles
//!   start              what starting Safyre Code again does (show the start drop)
//!   close <title>      close the window whose title starts with this
//!   status <text>      show a status line on the page in front (as an error)

mod common;

use common::{all_widgets, click, shoot};
use gtk::glib;
use gtk::prelude::*;
use safyre_code::projects::Store;
use safyre_code::recovery::Recovery;
use safyre_code::window::Shared;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use vte4::prelude::*;

fn main() -> glib::ExitCode {
    let data = std::env::var_os("START_CHECK_DATA").map(PathBuf::from);
    let data = data.unwrap_or_else(|| std::env::temp_dir().join("safyre-code-start-check"));
    let app = gtk::Application::builder()
        .application_id("org.safyre.Code.StartExample")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_startup(|_| {
        if std::env::var_os("START_CHECK_DARK").is_some() {
            common::force_dark();
        }
        safyre_code::style::install(&gtk::gdk::Display::default().expect("display"))
    });
    let shared = Shared {
        store: Rc::new(RefCell::new(Store::load(&data.join("projects.json")))),
        rec: Rc::new(Recovery::new(data.join("recovery"))),
    };
    app.connect_activate(move |app| {
        safyre_code::start::show(app, &shared);
        commands(app, &shared);
    });
    app.run_with_args(&["start"])
}

fn commands(app: &gtk::Application, shared: &Shared) {
    let Ok(dir) = std::env::var("START_CHECK_CMDS") else { return };
    let (app, shared) = (app.clone(), shared.clone());
    let file = std::path::Path::new(&dir).join("cmd");
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let Ok(text) = std::fs::read_to_string(&file) else { return glib::ControlFlow::Continue };
        let _ = std::fs::remove_file(&file);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            eprintln!("cmd {line}");
            let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
            match cmd {
                "shoot" => shoot(&app, &dir, arg),
                "popovers" => {
                    for w in all_widgets(&app) {
                        if let Some(p) = w.downcast_ref::<gtk::Popover>() {
                            eprintln!("popover mapped={} visible={} size={}x{}", p.is_mapped(), p.is_visible(), p.width(), p.height());
                        }
                    }
                }
                "click" => click(&app, arg),
                "bead" => bead(&app, arg),
                "menu" => {
                    let loc = shared.store.borrow().recent().iter().find(|p| p.location.display_name() == arg).map(|p| p.location.clone());
                    match loc {
                        Some(l) => safyre_code::start::show(&app, &shared).show_bead_menu(&l),
                        None => eprintln!("no project {arg:?}"),
                    }
                }
                "search" => {
                    if let Some(e) = all_widgets(&app).into_iter().find_map(|w| w.downcast::<gtk::SearchEntry>().ok()) {
                        e.set_text(arg);
                    }
                }
                "set" => {
                    let (n, t) = arg.split_once(' ').unwrap_or((arg, ""));
                    let n: usize = n.parse().expect("set <n> <text>");
                    let boxes: Vec<gtk::Entry> = all_widgets(&app)
                        .into_iter()
                        .filter(|w| w.is_drawable())
                        .filter_map(|w| w.downcast::<gtk::Entry>().ok())
                        .collect();
                    match boxes.get(n) {
                        Some(e) => e.set_text(t),
                        None => eprintln!("no text box {n}"),
                    }
                }
                "row" => row(&app, arg),
                "open" => safyre_code::start::show(&app, &shared).open_local(std::path::Path::new(arg)),
                "term" => {
                    match all_widgets(&app).into_iter().find_map(|w| w.downcast::<vte4::Terminal>().ok()) {
                        Some(t) => t.feed_child(arg.replace("\\n", "\n").as_bytes()),
                        None => eprintln!("no terminal"),
                    }
                }
                "close" => {
                    for w in gtk::Window::list_toplevels() {
                        let w = w.downcast::<gtk::Window>().expect("window");
                        if w.title().is_some_and(|t| t.starts_with(arg)) {
                            w.close();
                        }
                    }
                }
                "status" => match safyre_code::start::current() {
                    Some(d) => d.set_status(Some(arg), true),
                    None => eprintln!("no start drop"),
                },
                "start" => {
                    safyre_code::start::show(&app, &shared);
                }
                "windows" => {
                    for w in gtk::Window::list_toplevels() {
                        let w = w.downcast::<gtk::Window>().expect("window");
                        eprintln!("window {:?} visible={}", w.title(), w.is_visible());
                    }
                }
                _ if common::drop_cmd(cmd, arg) => {}
                _ => eprintln!("unknown command"),
            }
        }
        glib::ControlFlow::Continue
    });
}

/// Press the bead whose name label reads `name`.
fn bead(app: &gtk::Application, name: &str) {
    for w in all_widgets(app) {
        if let Some(b) = w.downcast_ref::<gtk::Button>()
            && b.has_css_class("project-bead")
            && b.is_drawable()
            && all_label_texts(b.upcast_ref()).iter().any(|t| t == name)
        {
            b.emit_clicked();
            return;
        }
    }
    eprintln!("no bead {name:?}");
}

fn all_label_texts(w: &gtk::Widget) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(l) = w.downcast_ref::<gtk::Label>() {
        out.push(l.text().to_string());
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        out.extend(all_label_texts(&ch));
        c = ch.next_sibling();
    }
    out
}

fn row(app: &gtk::Application, name: &str) {
    let want = format!("{name}/");
    for w in all_widgets(app) {
        if let Some(r) = w.downcast_ref::<gtk::ListBoxRow>()
            && r.child().and_downcast::<gtk::Label>().is_some_and(|l| l.text() == want)
        {
            r.activate();
            return;
        }
    }
    eprintln!("no folder {name:?}");
}
