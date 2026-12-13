//! Manual check for the project drop: `cargo run --example project -- <folder>`
//! (or `host:/path` for a server project)
//! Opens a local folder as a project with a throwaway project list and
//! recovery store (`PROJECT_CHECK_DATA=<dir>`, default a temp folder), so
//! closing and reopening shows what is remembered. Outside changes come in
//! through the window's own watcher.
//!
//! For checks without a keyboard or screen, `PROJECT_CHECK_CMDS=<dir>` reads
//! `<dir>/cmd` (one command per line, then the file is removed):
//!   shoot <name>          save every window and open popover as <dir>/<name>-<n>.png
//!   key <mods+key>        a key press, e.g. `key super+b`
//!   menu [path]           right-click menu for a path (none: the project folder)
//!   click <label>         press a visible button (or tick a check box) with that label
//!   type <text>           type into the open name box and press Enter
//!   expand <row text>     open a folder row, e.g. `expand src/`
//!   edit <text>           type into the editor at the cursor
//!   open <path> | size <files|terminal|claude> <px> | close
//!   hold                  keep running after the window closes (to look at what is left)
//!   windows               print the open windows' titles
//!   glow                  print which lines of the tab in front glow right now
//!   note                  print the header note (e.g. Reconnecting…) and whether it polls
//!   term <text>           type into the terminal in front (\n = Enter, \f = Ctrl+L's byte)
//!   termtext | terms      print the front terminal's screen / how many terminals
//!   newterm | closeterm   + / × on the terminal tabs
//!   focus <editor|terminal|claude>
//!   claude                print the Claude panel's state (or that there is none)
//!   claudetext            print the Claude panel's screen
//!   claude-found <yes|no> <yes|no>   show what a server check found (claude, tmux)
//!   run | runmenu | runstop | runchange   ▶ Run: press, right-click menu, Stop, Change command…
//!   runx                  × on the Run tab
//!   runstate | runtext    print Run's state/command/address / the Run tab's screen
//!   run-found <yes|no>    show what a server check found (tmux)
//!   preview | previewclose | previewinfo   ⟳ Preview: open, close, print address and message
//!   webshot <name>        save the preview's page as <dir>/<name>-web.png
//!   js <code>             run JavaScript in the preview page
//!   find <query> | findre <pattern> | findcase <query>   find in project (plain / pattern / match case)
//!   with <text> | replace  "Replace with" and Replace all (then `click Replace` in the question)
//!   hit <n>               open result row n (0 = first file row)
//!   findstatus            print the search status line, the replace note and whether it shows
//!   jump | jumpq <text> | jumpenter | jumpshown   Ctrl+P box: open/close, type, Enter, print rows
//!   at                    print the tab in front and its cursor line / selection

mod common;

use common::{click, shoot, all_widgets};
use gtk::glib;
use gtk::prelude::*;
use safyre_code::fs::{ProjectFs, local::LocalFs, remote::RemoteFs};
use safyre_code::ssh::Conn;
use safyre_code::keys::Mods;
use safyre_code::location::Location;
use safyre_code::projects::Store;
use safyre_code::recovery::Recovery;
use safyre_code::window::{Pane, ProjectWindow, Shared};
use vte4::prelude::*;
use webkit6::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

fn main() -> glib::ExitCode {
    let arg = std::env::args().nth(1).expect("usage: project <folder | host:/path>");
    let loc = match arg.split_once(':') {
        Some((host, path)) if !arg.starts_with('/') => Location::Remote { host: host.into(), path: path.into() },
        _ => Location::Local(std::fs::canonicalize(&arg).expect("folder exists")),
    };
    let data = std::env::var_os("PROJECT_CHECK_DATA").map(PathBuf::from);
    let data = data.unwrap_or_else(|| std::env::temp_dir().join("safyre-code-project-check"));
    let app = gtk::Application::builder()
        .application_id("org.safyre.Code.ProjectExample")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_startup(|_| {
        // PROJECT_CHECK_DARK=1: look at the dark colours without changing the system
        if std::env::var_os("PROJECT_CHECK_DARK").is_some() {
            common::force_dark();
        }
        safyre_code::style::install(&gtk::gdk::Display::default().expect("display"))
    });
    app.connect_activate(move |app| {
        let store = Rc::new(RefCell::new(Store::load(&data.join("projects.json"))));
        let shared = Shared { store: store.clone(), rec: Rc::new(Recovery::new(data.join("recovery"))) };
        let project = store.borrow_mut().touch(&loc).clone();
        let fs: Rc<dyn ProjectFs> = match &loc {
            Location::Local(_) => Rc::new(LocalFs),
            Location::Remote { host, .. } => Rc::new(RemoteFs::new(Conn::new(host))),
        };
        let w = ProjectWindow::open(app, &project, fs, shared);
        w.tabs().connect_saved(|p| eprintln!("saved {p}"));
        commands(app, &w);
        w.present();
    });
    app.run_with_args(&["project"])
}

fn commands(app: &gtk::Application, w: &ProjectWindow) {
    let Ok(dir) = std::env::var("PROJECT_CHECK_CMDS") else { return };
    let (app, w) = (app.clone(), w.clone());
    let file = std::path::Path::new(&dir).join("cmd");
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let Ok(text) = std::fs::read_to_string(&file) else { return glib::ControlFlow::Continue };
        let _ = std::fs::remove_file(&file);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            eprintln!("cmd {line}");
            let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
            match cmd {
                "shoot" => shoot(&app, &dir, arg),
                "key" => {
                    let mut mods = Mods::default();
                    let mut key = "";
                    for part in arg.split('+') {
                        match part {
                            "super" => mods.sup = true,
                            "ctrl" => mods.ctrl = true,
                            "shift" => mods.shift = true,
                            k => key = k,
                        }
                    }
                    eprintln!("handled {}", w.key(key, mods));
                }
                "menu" => w.tree().show_menu((!arg.is_empty()).then_some(arg)),
                "click" => click(&app, arg),
                "type" => type_name(&app, arg),
                "expand" => expand(&app, arg),
                "edit" => {
                    if let Some(v) = w.tabs().active_view() {
                        v.buffer().insert_interactive_at_cursor(&arg.replace("\\n", "\n"), v.is_editable());
                    }
                }
                "open" => eprintln!("open {:?}", w.tabs().open(arg).err()),
                "size" => {
                    let (p, px) = arg.split_once(' ').expect("size <pane> <px>");
                    let pane = match p {
                        "files" => Pane::Files,
                        "terminal" => Pane::Terminal,
                        _ => Pane::Claude,
                    };
                    w.set_pane_size(pane, px.parse().expect("px"));
                }
                "close" => w.close(),
                "hold" => std::mem::forget(app.hold()),
                "windows" => {
                    let t: Vec<String> = gtk::Window::list_toplevels()
                        .iter()
                        .filter_map(|w| w.downcast_ref::<gtk::Window>().filter(|w| w.is_visible()).and_then(|w| w.title()))
                        .map(|t| t.to_string())
                        .collect();
                    eprintln!("windows {t:?}");
                }
                "glow" => {
                    let Some(v) = w.tabs().active_view() else { continue };
                    let b = v.buffer();
                    let lines: Vec<i32> = match b.tag_table().lookup("glow") {
                        Some(tag) => (0..b.line_count()).filter(|l| b.iter_at_line(*l).is_some_and(|i| i.has_tag(&tag))).collect(),
                        None => Vec::new(),
                    };
                    eprintln!("glow {:?} lines {lines:?}", w.tabs().active_path());
                }
                "note" => eprintln!("note {:?} polling {:?}", w.note(), w.watch_polling()),
                "term" => match w.terminals().current() {
                    Some(t) => t.feed_child(arg.replace("\\n", "\n").replace("\\f", "\x0c").as_bytes()),
                    None => eprintln!("no terminal"),
                },
                "termtext" => eprintln!("termtext {:?}", w.terminals().current().map(|t| screen(&t))),
                "terms" => eprintln!("terms {} shown {}", w.terminals().count(), w.shown(Pane::Terminal)),
                "newterm" => {
                    w.terminals().add();
                }
                "closeterm" => w.terminals().close_current(),
                "focus" => match arg {
                    "terminal" => w.terminals().focus(),
                    "claude" => w.claude().iter().for_each(|c| c.focus()),
                    _ => {
                        if let Some(v) = w.tabs().active_view() {
                            v.grab_focus();
                        }
                    }
                },
                "claude" => eprintln!(
                    "claude {:?} shown {} toggles {:?}",
                    w.claude().map(|c| c.mode()),
                    w.shown(Pane::Claude),
                    w.layout().toggles
                ),
                "claudetext" => eprintln!("claudetext {:?}", w.claude().map(|c| screen(&c.terminal()))),
                "claude-found" => {
                    let (c, t) = arg.split_once(' ').unwrap_or((arg, "yes"));
                    if let Some(p) = w.claude() {
                        p.found(safyre_code::claude::Found { claude: c == "yes", tmux: t == "yes" });
                    }
                }
                "run" => w.runner().press(),
                "runmenu" => w.runner().show_menu(),
                "runstop" => w.runner().stop(),
                "runchange" => w.runner().ask(),
                // × on the Run tab itself
                "runx" => {
                    let close = w.runner().terminal().and_then(|t| {
                        let nb = t.ancestor(gtk::Notebook::static_type())?.downcast::<gtk::Notebook>().ok()?;
                        nb.tab_label(&t)?.last_child()?.downcast::<gtk::Button>().ok()
                    });
                    match close {
                        Some(b) => b.emit_clicked(),
                        None => eprintln!("no Run tab"),
                    }
                }
                "runstate" => {
                    let r = w.runner();
                    eprintln!(
                        "runstate {:?} cmd {:?} url {:?} label {:?}",
                        r.state(),
                        r.command(),
                        r.url(),
                        w.run_button().label()
                    );
                }
                "runtext" => eprintln!("runtext {:?}", w.runner().terminal().map(|t| screen(&t))),
                "run-found" => w.runner().checked(safyre_code::run::Check {
                    tmux: arg == "yes",
                    session: safyre_code::run::Session::Gone,
                }),
                "preview" => w.previewer().press(),
                "previewclose" => {
                    if let Some(p) = w.previewer().current() {
                        p.close();
                    }
                }
                "previewinfo" => match w.previewer().current() {
                    Some(p) => eprintln!(
                        "previewinfo uri {:?} title {:?} message {:?} loading {}",
                        p.view().uri(),
                        p.view().title(),
                        p.message(),
                        p.view().is_loading()
                    ),
                    None => eprintln!("previewinfo none"),
                },
                "webshot" => {
                    if let Some(p) = w.previewer().current() {
                        let path = format!("{dir}/{arg}-web.png");
                        p.view().snapshot(
                            webkit6::SnapshotRegion::Visible,
                            webkit6::SnapshotOptions::NONE,
                            None::<&gtk::gio::Cancellable>,
                            move |r| match r {
                                Ok(t) => eprintln!("webshot {path} {:?}", t.save_to_png(&path).err()),
                                Err(e) => eprintln!("webshot failed {e}"),
                            },
                        );
                    }
                }
                "js" => {
                    if let Some(p) = w.previewer().current() {
                        p.view().evaluate_javascript(arg, None, None, None::<&gtk::gio::Cancellable>, |r| {
                            eprintln!("js {:?}", r.map(|v| v.to_str().to_string()).map_err(|e| e.to_string()))
                        });
                    }
                }
                "find" => w.search().set_query(arg, false, false),
                "findre" => w.search().set_query(arg, true, false),
                "findcase" => w.search().set_query(arg, false, true),
                "with" => w.search().set_replacement(arg),
                "replace" => w.search().press_replace(),
                "hit" => w.search().activate(arg.parse().expect("row")),
                "findstatus" => eprintln!("findstatus {:?} searching {}", w.search().status(), w.searching()),
                "jump" => w.jump().toggle(),
                "jumpq" => w.jump().set_query(arg),
                "jumpenter" => w.jump().press_enter(),
                "jumpshown" => eprintln!("jumpshown open {} {:?}", w.jump().is_open(), w.jump().shown()),
                "at" => match w.tabs().active_view() {
                    Some(v) => {
                        let b = v.buffer();
                        let ins = b.iter_at_mark(&b.get_insert());
                        let sel = b.selection_bounds().map(|(s, e)| b.text(&s, &e, false).to_string());
                        eprintln!("at {:?} line {} selected {:?} unsaved {:?}", w.tabs().active_path(), ins.line() + 1, sel, w.tabs().active_path().map(|p| w.tabs().is_unsaved(&p)));
                    }
                    None => eprintln!("at nothing open"),
                },
                _ => eprintln!("unknown command"),
            }
        }
        glib::ControlFlow::Continue
    });
}

fn expand(app: &gtk::Application, text: &str) {
    for w in all_widgets(app) {
        if let Some(ex) = w.downcast_ref::<gtk::TreeExpander>()
            && ex.child().and_downcast::<gtk::Label>().is_some_and(|l| l.text() == text)
            && let Some(row) = ex.list_row()
        {
            row.set_expanded(!row.is_expanded());
            return;
        }
    }
    eprintln!("no row {text:?}");
}

fn type_name(app: &gtk::Application, text: &str) {
    for w in all_widgets(app) {
        if let Some(e) = w.downcast_ref::<gtk::Entry>()
            && e.is_drawable()
        {
            e.set_text(text);
            e.emit_activate();
            return;
        }
    }
    eprintln!("no name box open");
}

/// The terminal's screen, trailing blank lines dropped.
fn screen(t: &vte4::Terminal) -> String {
    let text = t.text_format(vte4::Format::Text).map(|g| g.to_string()).unwrap_or_default();
    text.trim_end().to_string()
}
