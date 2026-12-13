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
//!   open <path> | size <files|terminal|ai> <px> | close
//!   hold                  keep running after the window closes (to look at what is left)
//!   windows               print the open windows' titles
//!   glow                  print which lines of the tab in front glow right now
//!   note                  print the header note (e.g. Reconnecting…) and whether it polls
//!   term <text>           type into the terminal in front (\n = Enter, \f = Ctrl+L's byte)
//!   termtext | terms      print the front terminal's screen / how many terminals
//!   newterm | closeterm   + / × on the terminal tabs
//!   focus <editor|terminal|ai>
//!   ai                    print the AI panel's state (or that there is none)
//!   aitext                print the AI panel's screen
//!   ai-found <ids,or-none> <yes|no>  show what a server check found (tool ids, tmux)
//!   ai-pick <tool id> | ai-other <command>   choose the AI tool as the menu does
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
//!   lsp                   print the running language servers and the front tab's underlines
//!   cursor <line> <col>   put the cursor there (0-based)
//!   tip <line> <col>      print the hover text there (asks the server the first time) and
//!                         show it in a stand-in tooltip for shots (real tooltips need a pointer)
//!   tipclose              hide the stand-in tooltip
//!   complete              open the suggestions popup at the cursor
//!   tags <line>           print which underline tags cover each character of that line
//!   unsaved               print each tab's path and whether it holds unsaved text
//!   rec                   print what the recovery store holds for this project
//!
//! `PROJECT_CHECK_STALLS=1` prints `stall <ms>` whenever the main loop was
//! blocked for more than 100 ms (the window couldn't react meanwhile).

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
use sourceview5::prelude::*;
use vte4::prelude::*;
use webkit6::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

fn data_dir() -> PathBuf {
    let data = std::env::var_os("PROJECT_CHECK_DATA").map(PathBuf::from);
    data.unwrap_or_else(|| std::env::temp_dir().join("safyre-code-project-check"))
}

fn main() -> glib::ExitCode {
    let arg = std::env::args().nth(1).expect("usage: project <folder | host:/path>");
    let loc = match arg.split_once(':') {
        Some((host, path)) if !arg.starts_with('/') => Location::Remote { host: host.into(), path: path.into() },
        _ => Location::Local(std::fs::canonicalize(&arg).expect("folder exists")),
    };
    let data = data_dir();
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
        if std::env::var_os("PROJECT_CHECK_STALLS").is_some() {
            watch_stalls();
        }
        let w = ProjectWindow::open(app, &project, fs, shared);
        w.tabs().connect_saved(|p| eprintln!("saved {p}"));
        commands(app, &w);
        w.present();
    });
    app.run_with_args(&["project"])
}

/// Wall-clock seconds (to line logs up with outside events).
fn clock() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Print how long the main loop was blocked, when that's over 100 ms.
fn watch_stalls() {
    let last = std::cell::Cell::new(std::time::Instant::now());
    glib::timeout_add_local(Duration::from_millis(20), move || {
        let now = std::time::Instant::now();
        let gap = now.duration_since(last.replace(now));
        if gap > Duration::from_millis(100) {
            eprintln!("stall {} ms ending at {:.2}", gap.as_millis(), clock());
        }
        glib::ControlFlow::Continue
    });
}

thread_local! {
    /// The stand-in tooltip shown by `tip`.
    static TIP: RefCell<Option<gtk::Popover>> = const { RefCell::new(None) };
}

/// "<line> <col>" (0-based, chars) in the tab in front.
fn place(w: &ProjectWindow, arg: &str) -> Option<gtk::TextIter> {
    let (l, c) = arg.split_once(' ')?;
    let v = w.tabs().active_view()?;
    let mut it = v.buffer().iter_at_line(l.parse().ok()?)?;
    it.set_line_offset(c.parse().ok()?);
    Some(it)
}

fn commands(app: &gtk::Application, w: &ProjectWindow) {
    let Ok(dir) = std::env::var("PROJECT_CHECK_CMDS") else { return };
    let (app, w) = (app.clone(), w.clone());
    let file = std::path::Path::new(&dir).join("cmd");
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let Ok(text) = std::fs::read_to_string(&file) else { return glib::ControlFlow::Continue };
        let _ = std::fs::remove_file(&file);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            eprintln!("cmd {line} at {:.2}", clock());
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
                        _ => Pane::Ai,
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
                "unsaved" => {
                    let t = w.tabs();
                    let v: Vec<(String, bool)> = t.paths().into_iter().map(|p| (p.clone(), t.is_unsaved(&p))).collect();
                    eprintln!("unsaved {v:?}");
                }
                "rec" => eprintln!("rec {:?}", Recovery::new(data_dir().join("recovery")).list(w.location())),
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
                    "ai" => w.ai().iter().for_each(|c| c.focus()),
                    _ => {
                        if let Some(v) = w.tabs().active_view() {
                            v.grab_focus();
                        }
                    }
                },
                "ai" => eprintln!(
                    "ai {:?} choice {:?} shown {} toggles {:?}",
                    w.ai().map(|c| c.mode()),
                    w.ai().and_then(|c| c.shown_choice()),
                    w.shown(Pane::Ai),
                    w.layout().toggles
                ),
                "aitext" => eprintln!("aitext {:?}", w.ai().map(|c| screen(&c.terminal()))),
                "ai-found" => {
                    let (c, t) = arg.split_once(' ').unwrap_or((arg, "yes"));
                    if let Some(p) = w.ai() {
                        let tools = safyre_code::ai::TOOLS.iter().map(|t| t.id).filter(|id| c.split(',').any(|x| x == *id)).collect();
                        p.found(safyre_code::ai::Found { tools, tmux: t == "yes", ollama_models: Vec::new() });
                    }
                }
                "ai-pick" => w.ai().iter().for_each(|p| p.switch(safyre_code::ai::AiChoice::Tool(arg.into()))),
                "ai-other" => w.ai().iter().for_each(|p| p.switch(safyre_code::ai::AiChoice::Other { command: arg.into() })),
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
                        "runstate {:?} cmd {:?} url {:?} tip {:?}",
                        r.state(),
                        r.command(),
                        r.url(),
                        w.run_button().tooltip_text()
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
                "lsp" => {
                    let l = w.lsp();
                    let running: Vec<(String, Option<i32>)> = l.running().into_iter().map(|c| (c.clone(), l.pid(&c))).collect();
                    let marks = w.tabs().active_path().map(|p| l.marks(&p)).unwrap_or_default();
                    eprintln!("lsp running {running:?} marks {marks:?}");
                }
                "cursor" => {
                    if let Some(it) = place(&w, arg) {
                        it.buffer().place_cursor(&it);
                    }
                }
                "tip" => {
                    let (Some(it), Some(v), Some(p)) = (place(&w, arg), w.tabs().active_view(), w.tabs().active_path()) else { continue };
                    let text = w.lsp().tooltip_at(&p, &it);
                    eprintln!("tip {text:?}");
                    TIP.with(|t| {
                        if let Some(old) = t.borrow_mut().take() {
                            old.unparent();
                        }
                        let Some(text) = text else { return };
                        let rect = v.iter_location(&it);
                        let (x, y) = v.buffer_to_window_coords(gtk::TextWindowType::Widget, rect.x(), rect.y());
                        let label = gtk::Label::new(Some(&text));
                        let pop = gtk::Popover::builder().child(&label).autohide(false).has_arrow(false).position(gtk::PositionType::Bottom).build();
                        pop.add_css_class("tooltip");
                        pop.set_parent(&v);
                        pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x, y, rect.width().max(1), rect.height())));
                        pop.popup();
                        *t.borrow_mut() = Some(pop);
                    });
                }
                "tipclose" => TIP.with(|t| {
                    if let Some(old) = t.borrow_mut().take() {
                        old.unparent();
                    }
                }),
                "complete" => {
                    if let Some(v) = w.tabs().active_view() {
                        v.completion().show();
                    }
                }
                "tags" => {
                    let (Some(v), Ok(line)) = (w.tabs().active_view(), arg.parse::<i32>()) else { continue };
                    let b = v.buffer();
                    let Some(mut it) = b.iter_at_line(line) else { continue };
                    let mut out = String::new();
                    while !it.ends_line() {
                        let names: Vec<String> = it.tags().iter().filter_map(|t| t.name()).map(|n| n.to_string()).filter(|n| n == "error" || n == "warning").collect();
                        out.push(match names.first().map(String::as_str) {
                            Some("error") => 'E',
                            Some(_) => 'W',
                            None => '.',
                        });
                        it.forward_char();
                    }
                    eprintln!("tags {line} {out}");
                }
                "at" => match w.tabs().active_view() {
                    Some(v) => {
                        let b = v.buffer();
                        let ins = b.iter_at_mark(&b.get_insert());
                        let sel = b.selection_bounds().map(|(s, e)| b.text(&s, &e, false).to_string());
                        eprintln!("at {:?} line {} selected {:?} unsaved {:?}", w.tabs().active_path(), ins.line() + 1, sel, w.tabs().active_path().map(|p| w.tabs().is_unsaved(&p)));
                    }
                    None => eprintln!("at nothing open"),
                },
                _ if common::drop_cmd(cmd, arg) => {}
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
