//! ▶ Run: the project's own command (asked once, suggested from the
//! project) in a terminal tab named "Run". Here it runs as `sh -c <cmd>` in
//! the project folder and ends with the drop. On a server it runs inside a
//! tmux session (`safyre-run-<id>`) the Run tab attaches to, so it keeps
//! running after the drop closes or the connection drops.

use crate::dialog;
use crate::fs::ProjectFs;
use crate::location::Location;
use crate::projects::Store;
use crate::servers::background;
use crate::ssh::Conn;
use crate::ssh::quote::sh;
use crate::term::{self, Terminals};
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use vte4::prelude::*;

/// A program here that ignores the hang-up is ended this long after.
const KILL_AFTER: Duration = Duration::from_secs(3);
/// Run's output is read for an address this long after it changes.
const SCAN_AFTER: Duration = Duration::from_millis(150);
/// A server Run's old "It has stopped" screen is ignored this long after a restart.
const SETTLE: Duration = Duration::from_millis(1500);

/// A command for ▶ Run from the project's top-level `files` and its
/// `package.json`: `npm run dev`, `npm start`, `python3 bot.py`,
/// `python3 main.py`, `node index.js`, in that order.
pub fn suggest(files: &[String], package_json: Option<&str>) -> Option<String> {
    let scripts = package_json
        .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
        .and_then(|v| v.get("scripts").cloned());
    let has_script = |name: &str| scripts.as_ref().is_some_and(|s| s.get(name).is_some_and(|v| v.is_string()));
    let has = |name: &str| files.iter().any(|f| f == name);
    // `python3`, not `python`: Debian/Ubuntu servers have no plain `python`
    [
        (has_script("dev"), "npm run dev"),
        (has_script("start"), "npm start"),
        (has("bot.py"), "python3 bot.py"),
        (has("main.py"), "python3 main.py"),
        (has("index.js"), "node index.js"),
    ]
    .into_iter()
    .find(|(yes, _)| *yes)
    .map(|(_, cmd)| cmd.to_string())
}

/// The server's tmux session for this project's Run.
pub fn session(loc: &Location) -> String {
    format!("safyre-run-{}", loc.id())
}

/// The Run tab on a server: `ssh -t host 'cd <dir> && tmux new -A -s
/// safyre-run-<id> <wrapped cmd> \; set-option status off \; set-option -w
/// remain-on-exit on \; set-option -p remain-on-exit-format ""'`. Attaches
/// when the session is already there. No status bar; a program that ends
/// leaves its output on screen with a plain "It has stopped" line. The folder
/// is entered with `cd`, never `-c`: tmux expands `-c` as a format, so a
/// folder named `a#(cmd)` would run `cmd`. The empty note (last: a tmux
/// older than 3.3 may refuse it) stops tmux 3.8 hiding the output.
pub fn server_argv(conn: &Conn, loc: &Location, cmd: &str) -> Vec<String> {
    // `\;` reaches tmux as `;` (its command separator), not the shell
    let line = format!(
        "cd {} && tmux new -A -s {} {} \\; set-option status off \\; set-option -w remain-on-exit on \\; set-option -p remain-on-exit-format ''",
        sh(dir(loc)),
        session(loc),
        sh(&wrapped(cmd))
    );
    conn.interactive_argv(Some(&line))
}

/// How the stopped line starts (the exit code follows).
pub const STOPPED: &str = "It has stopped (exit ";

/// The server command wrapped so its end says so in plain words.
/// It runs in a subshell, so the command's own `exit` (or a trailing
/// comment) can't skip the line.
pub fn wrapped(cmd: &str) -> String {
    format!("(\n{cmd}\n); s=$?; printf '\\n\\033[2m{STOPPED}%s). Press ▶ Run to start it again.\\033[0m\\n\\n' \"$s\"")
}

/// The Run tab's screen shows its program ended.
/// (Its last line is the stopped line, or tmux's own note from a server
/// whose tmux ignores the empty note.)
pub fn ended(screen: &str) -> bool {
    screen
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .is_some_and(|l| l.contains(STOPPED) || l.starts_with("Pane is dead ("))
}

fn dir(loc: &Location) -> &str {
    match loc {
        Location::Remote { path, .. } => path,
        Location::Local(p) => p.to_str().unwrap_or("."),
    }
}

/// `=name` matches the whole session name, not a prefix; `=name:` is its pane.
fn target(loc: &Location, pane: bool) -> String {
    sh(&format!("={}{}", session(loc), if pane { ":" } else { "" }))
}

/// Start the server session's command again (in the same session; the
/// pane keeps its folder — no `-c`, see [`server_argv`]).
pub fn restart_script(loc: &Location, cmd: &str) -> String {
    format!("tmux respawn-pane -k -t {} {}", target(loc, true), sh(&wrapped(cmd)))
}

/// End the server session (and what runs in it).
pub fn stop_script(loc: &Location) -> String {
    format!("tmux kill-session -t {}", target(loc, false))
}

/// Asks the server: is tmux there, and is this project's Run session
/// running, ended (its program finished), or gone?
pub fn check_script(loc: &Location) -> String {
    let (s, p) = (target(loc, false), target(loc, true));
    format!(
        "if command -v tmux >/dev/null 2>&1; then echo 'tmux yes'; else echo 'tmux no'; fi; \
         if tmux has-session -t {s} 2>/dev/null; then tmux display-message -p -t {p} '#{{?pane_dead,ended,running}}'; else echo gone; fi"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    Gone,
    Running,
    /// The session is there but its program ended (output kept).
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Check {
    pub tmux: bool,
    pub session: Session,
}

pub fn parse_check(out: &str) -> Check {
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    let session = if lines.contains(&"running") {
        Session::Running
    } else if lines.contains(&"ended") {
        Session::Ended
    } else {
        Session::Gone
    };
    Check { tmux: lines.contains(&"tmux yes"), session }
}

// ---- the ▶ Run bead ----

/// What ▶ Run is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    /// Asking the server first.
    Checking,
    Running,
    /// Installing the server's helper in the Run tab.
    Installing,
    /// The connection dropped under a server Run: attaching again once it's back.
    Reconnecting,
}

/// The ▶ Run bead and its "Run" terminal tab.
#[derive(Clone)]
pub struct Run {
    inner: Rc<Inner>,
}

struct Inner {
    button: gtk::Button,
    menu: gtk::Popover,
    stop_item: gtk::Button,
    loc: Location,
    conn: Option<Conn>,
    fs: Rc<dyn ProjectFs>,
    root: String,
    store: Rc<RefCell<Store>>,
    terminals: Terminals,
    /// Shows the terminal pane (the window's toggle).
    show_pane: RefCell<Option<Box<dyn Fn()>>>,
    /// The command, as saved with the project.
    cmd: RefCell<Option<String>>,
    /// The Run tab, while there is one.
    term: RefCell<Option<vte4::Terminal>>,
    /// What runs in the Run tab now (here: `sh`; on a server: its ssh).
    pid: Cell<Option<i32>>,
    state: Cell<State>,
    /// Here: start again once the old program has ended.
    again: Cell<bool>,
    /// The drop closed: nothing more starts.
    closed: Cell<bool>,
    /// The last local address Run printed.
    url: RefCell<Option<(String, u16)>>,
    /// The Run tab's output was read up to this row.
    scanned: Cell<std::ffi::c_long>,
    scan_soon: Cell<bool>,
    /// When the program last (re)started: its old screen may still show.
    started: Cell<Option<std::time::Instant>>,
    /// Server checks that failed in a row (spaces the next try).
    failures: Cell<u32>,
}

impl Run {
    pub fn new(
        button: &gtk::Button,
        loc: &Location,
        conn: Option<Conn>,
        fs: Rc<dyn ProjectFs>,
        root: &str,
        store: Rc<RefCell<Store>>,
        terminals: Terminals,
    ) -> Run {
        let cmd = store.borrow_mut().get_mut(loc).and_then(|p| p.run_command.clone());
        let stop_item = menu_item("Stop");
        let change = menu_item("Change command…");
        let items = gtk::Box::new(gtk::Orientation::Vertical, 2);
        items.append(&stop_item);
        items.append(&change);
        let menu = gtk::Popover::new();
        menu.set_child(Some(&items));
        menu.set_has_arrow(false);
        menu.set_parent(button);
        // the popover belongs to the bead: let go of it when the bead goes
        let m = menu.downgrade();
        button.connect_destroy(move |_| {
            if let Some(m) = m.upgrade() {
                m.unparent();
            }
        });
        let me = Run {
            inner: Rc::new(Inner {
                button: button.clone(),
                menu,
                stop_item,
                loc: loc.clone(),
                conn: conn.or_else(|| loc.host().map(Conn::new)),
                fs,
                root: root.to_string(),
                store,
                terminals,
                show_pane: RefCell::new(None),
                cmd: RefCell::new(cmd),
                term: RefCell::new(None),
                pid: Cell::new(None),
                state: Cell::new(State::Idle),
                again: Cell::new(false),
                closed: Cell::new(false),
                url: RefCell::new(None),
                scanned: Cell::new(0),
                scan_soon: Cell::new(false),
                started: Cell::new(None),
                failures: Cell::new(0),
            }),
        };
        me.wire(&change);
        me.set_state(State::Idle);
        me
    }

    /// How to show the terminal pane when Run starts.
    pub fn on_show_pane(&self, f: impl Fn() + 'static) {
        *self.inner.show_pane.borrow_mut() = Some(Box::new(f));
    }

    pub fn state(&self) -> State {
        self.inner.state.get()
    }

    pub fn command(&self) -> Option<String> {
        self.inner.cmd.borrow().clone()
    }

    /// The Run tab's terminal, if there is one.
    pub fn terminal(&self) -> Option<vte4::Terminal> {
        self.inner.term.borrow().clone()
    }

    /// The local address Run printed, while it runs.
    pub fn url(&self) -> Option<(String, u16)> {
        if self.state() != State::Running {
            return None;
        }
        self.scan();
        self.inner.url.borrow().clone()
    }

    /// The right-click menu (Stop / Change command…).
    pub fn show_menu(&self) {
        self.inner.menu.popup();
    }

    /// ▶ pressed: ask for the command the first time, start it, or (running)
    /// start it again.
    pub fn press(&self) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        let Some(cmd) = self.command() else {
            self.ask();
            return;
        };
        match self.state() {
            State::Idle => self.start(&cmd),
            // a server Run whose tab was closed: show it again, don't restart
            State::Running if i.conn.is_some() && i.pid.get().is_none() => self.attach(State::Running),
            State::Running => self.restart(&cmd),
            // busy: one thing at a time
            State::Checking | State::Installing | State::Reconnecting => {}
        }
    }

    /// "What should ▶ Run do?", with the current command or a suggestion.
    pub fn ask(&self) {
        let Some(parent) = self.inner.button.root().and_downcast::<gtk::Window>() else { return };
        let initial = self.command().or_else(|| self.suggestion()).unwrap_or_default();
        let me = Rc::downgrade(&self.inner);
        dialog::ask_text(
            &parent,
            "What should ▶ Run do?",
            "This command runs in the project folder each time you press ▶ Run. To change it later, right-click ▶ Run.",
            &initial,
            "Run",
            move |text| {
                let (Some(inner), Some(cmd)) = (me.upgrade(), text) else { return };
                let r = Run { inner };
                r.set_command(&cmd);
                r.press();
            },
        );
    }

    /// Stop what Run started (on a server: end its session).
    pub fn stop(&self) {
        let i = &self.inner;
        i.again.set(false);
        match &i.conn {
            None => self.hang_up(),
            Some(conn) => {
                let (conn, script) = (conn.clone(), stop_script(&i.loc));
                let me = Rc::downgrade(&self.inner);
                background(
                    move || conn.run(&script, None),
                    move |r| {
                        let Some(inner) = me.upgrade() else { return };
                        let run = Run { inner };
                        match r {
                            // an attached Run tab ends by itself (and says Idle then)
                            Ok(_) if run.inner.pid.get().is_none() => run.set_state(State::Idle),
                            Ok(_) => {}
                            Err(e) => run.unreachable(&e),
                        }
                    },
                );
            }
        }
    }

    /// The drop is closing. Here the program ends with it; on a server it
    /// keeps running in its session (only the Run tab lets go).
    pub fn close(&self) {
        // the window calls this on close-request and again on destroy
        if self.inner.closed.replace(true) {
            return;
        }
        self.inner.again.set(false);
        self.hang_up();
    }

    /// A server project opened: if its Run session is there, attach to it
    /// (the bead shows it running; a program that ended shows its output).
    pub fn reopen(&self) {
        let i = &self.inner;
        let (Some(conn), Some(_)) = (i.conn.clone(), self.command()) else { return };
        let script = check_script(&i.loc);
        let me = Rc::downgrade(&self.inner);
        background(
            move || conn.run(&script, None),
            move |r| {
                let Some(inner) = me.upgrade() else { return };
                let run = Run { inner };
                if let Ok(out) = r
                    && run.state() == State::Idle
                    && run.inner.pid.get().is_none()
                {
                    run.follow(parse_check(&String::from_utf8_lossy(&out.stdout)).session);
                }
            },
        );
    }

    // ---- inside ----

    fn wire(&self, change: &gtk::Button) {
        let i = &self.inner;
        let me = Rc::downgrade(&self.inner);
        i.button.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade() {
                Run { inner }.press();
            }
        });
        let right = gtk::GestureClick::new();
        right.set_button(gtk::gdk::BUTTON_SECONDARY);
        let me = Rc::downgrade(&self.inner);
        right.connect_pressed(move |g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            if let Some(inner) = me.upgrade() {
                inner.menu.popup();
            }
        });
        i.button.add_controller(right);
        let me = Rc::downgrade(&self.inner);
        i.stop_item.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade() {
                inner.menu.popdown();
                Run { inner }.stop();
            }
        });
        let me = Rc::downgrade(&self.inner);
        change.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade() {
                inner.menu.popdown();
                Run { inner }.ask();
            }
        });
    }

    fn set_command(&self, cmd: &str) {
        let i = &self.inner;
        *i.cmd.borrow_mut() = Some(cmd.to_string());
        let mut store = i.store.borrow_mut();
        if let Some(p) = store.get_mut(&i.loc) {
            p.run_command = Some(cmd.to_string());
            if let Err(e) = store.save() {
                eprintln!("safyre-code: saving the project list: {e:#}");
            }
        }
    }

    /// A command from the project's top-level files.
    fn suggestion(&self) -> Option<String> {
        let i = &self.inner;
        let files: Vec<String> = i.fs.list(&i.root).ok()?.into_iter().filter(|e| !e.is_dir).map(|e| e.name).collect();
        let pkg = files
            .iter()
            .any(|f| f == "package.json")
            .then(|| i.fs.read(&format!("{}/package.json", i.root.trim_end_matches('/'))).ok())
            .flatten()
            .map(|l| l.text);
        suggest(&files, pkg.as_deref())
    }

    fn start(&self, cmd: &str) {
        let i = &self.inner;
        i.url.replace(None);
        if i.conn.is_none() {
            self.spawn(vec!["sh".into(), "-c".into(), cmd.to_string()], State::Running);
            return;
        }
        self.server_start(cmd);
    }

    fn restart(&self, cmd: &str) {
        let i = &self.inner;
        if i.conn.is_some() {
            // respawn in the session (and attach if the Run tab was closed)
            self.server_start(cmd);
        } else if i.pid.get().is_some() {
            i.again.set(true);
            self.hang_up();
        } else {
            self.start(cmd);
        }
    }

    /// Server: check tmux and the session, then start, restart or attach.
    fn server_start(&self, cmd: &str) {
        let i = &self.inner;
        let Some(conn) = i.conn.clone() else { return };
        let was = self.state();
        self.set_state(State::Checking);
        let (script, restart) = (check_script(&i.loc), restart_script(&i.loc, cmd));
        let me = Rc::downgrade(&self.inner);
        background(
            move || {
                let check = conn.run(&script, None)?;
                let check = parse_check(&String::from_utf8_lossy(&check.stdout));
                // an existing session runs the command again in place
                if check.tmux && check.session != Session::Gone {
                    let out = conn.run(&restart, None)?;
                    if !out.status.success() {
                        return Err(crate::ssh::SshError::Remote(String::from_utf8_lossy(&out.stderr).trim().to_string()));
                    }
                }
                Ok(check)
            },
            move |r: Result<Check, crate::ssh::SshError>| {
                let Some(inner) = me.upgrade() else { return };
                let run = Run { inner };
                if run.inner.closed.get() {
                    return;
                }
                match r {
                    Err(e) => {
                        run.set_state(was);
                        run.unreachable(&e);
                    }
                    Ok(c) => run.checked(c),
                }
            },
        );
    }

    /// What the server check found when ▶ was pressed (an existing session
    /// has been restarted by then): offer the helper, or show the Run.
    pub fn checked(&self, c: Check) {
        if !c.tmux {
            self.set_state(State::Idle);
            self.offer_helper();
        } else if self.inner.pid.get().is_some() {
            // attached already: the restarted program shows there
            self.set_state(State::Running);
            self.show();
        } else {
            self.attach(State::Running);
        }
    }

    /// After a reopen or a dropped connection: show the session if it's there.
    fn follow(&self, s: Session) {
        match s {
            Session::Running => self.attach(State::Running),
            // its program ended: show what it printed
            Session::Ended => self.attach(State::Idle),
            Session::Gone => self.set_state(State::Idle),
        }
    }

    /// The Run tab attaches to the server session (made with the command
    /// if it isn't there).
    fn attach(&self, state: State) {
        let i = &self.inner;
        let (Some(conn), Some(cmd)) = (i.conn.as_ref(), self.command()) else { return };
        self.spawn(server_argv(conn, &i.loc, &cmd), state);
    }

    /// Start `argv` in the Run tab (a fresh screen), in front.
    fn spawn(&self, argv: Vec<String>, state: State) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        let t = self.tab();
        t.reset(true, true);
        i.scanned.set(0);
        self.set_state(state);
        self.show();
        let cwd = (i.conn.is_none()).then(|| std::path::PathBuf::from(&i.root));
        let me = Rc::downgrade(&self.inner);
        term::spawn_with(&t, argv, cwd.as_deref(), move |r| {
            let Some(inner) = me.upgrade() else { return };
            let run = Run { inner };
            match r {
                Ok(pid) => {
                    run.inner.pid.set(Some(pid));
                    run.set_state(run.state());
                }
                Err(_) => {
                    if let Some(t) = run.terminal() {
                        t.feed(b"Couldn't start this.\r\n");
                    }
                    run.set_state(State::Idle);
                }
            }
        });
    }

    /// The Run tab (made if needed).
    fn tab(&self) -> vte4::Terminal {
        let i = &self.inner;
        if let Some(t) = self.terminal() {
            return t;
        }
        let me = Rc::downgrade(&self.inner);
        let t = i.terminals.add_tab("Run", move || {
            if let Some(inner) = me.upgrade() {
                Run { inner }.tab_closed();
            }
        });
        let me = Rc::downgrade(&self.inner);
        t.connect_child_exited(move |t, status| {
            let Some(inner) = me.upgrade() else { return };
            // only the Run tab's own program counts
            if inner.term.borrow().as_ref() != Some(t) {
                return;
            }
            inner.pid.set(None);
            let me = Rc::downgrade(&inner);
            glib::idle_add_local_once(move || {
                if let Some(inner) = me.upgrade() {
                    Run { inner }.exited(status);
                }
            });
        });
        let me = Rc::downgrade(&self.inner);
        t.connect_contents_changed(move |_| {
            let Some(inner) = me.upgrade() else { return };
            if inner.scan_soon.replace(true) {
                return;
            }
            let me = Rc::downgrade(&inner);
            glib::timeout_add_local_once(SCAN_AFTER, move || {
                if let Some(inner) = me.upgrade() {
                    inner.scan_soon.set(false);
                    Run { inner }.scan();
                }
            });
        });
        *i.term.borrow_mut() = Some(t.clone());
        t
    }

    /// × on the Run tab: here that stops the program; on a server the
    /// session keeps running (▶ attaches again).
    fn tab_closed(&self) {
        let i = &self.inner;
        i.again.set(false);
        self.hang_up();
        i.pid.set(None);
        i.term.borrow_mut().take();
        if i.conn.is_none() || self.state() != State::Running {
            self.set_state(State::Idle);
        }
    }

    fn exited(&self, status: i32) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        let feed = |text: &str| self.feed(text);
        match (i.conn.is_some(), self.state()) {
            (false, _) if i.again.take() => match self.command() {
                Some(cmd) => self.start(&cmd),
                None => self.set_state(State::Idle),
            },
            (false, _) => {
                feed("It has stopped.");
                self.set_state(State::Idle);
            }
            (true, State::Installing) if term::exit_code(status) == Some(0) => match self.command() {
                Some(cmd) => self.start(&cmd),
                None => self.set_state(State::Idle),
            },
            (true, State::Installing) => {
                feed("The install didn't finish.");
                self.set_state(State::Idle);
            }
            (true, State::Running) if term::exit_code(status) == Some(255) => {
                feed("The connection to the server was lost. Your program keeps running there; reconnecting…");
                self.reconnect();
            }
            // the session ended (Stop) or the owner let go of it
            (true, _) => self.set_state(State::Idle),
        }
    }

    /// Wait for the server, then attach to the session again.
    fn reconnect(&self) {
        let i = &self.inner;
        let Some(conn) = i.conn.clone() else { return };
        self.set_state(State::Reconnecting);
        let n = i.failures.get().saturating_add(1);
        i.failures.set(n);
        let wait = crate::watch::backoff(n);
        let me = Rc::downgrade(&self.inner);
        glib::timeout_add_local_once(wait, move || {
            let Some(inner) = me.upgrade() else { return };
            if inner.closed.get() || inner.state.get() != State::Reconnecting {
                return;
            }
            let script = check_script(&inner.loc);
            let me = Rc::downgrade(&inner);
            background(
                move || conn.run(&script, None),
                move |r| {
                    let Some(inner) = me.upgrade() else { return };
                    let run = Run { inner };
                    if run.inner.closed.get() || run.state() != State::Reconnecting {
                        return;
                    }
                    match r {
                        Ok(out) => {
                            run.inner.failures.set(0);
                            run.follow(parse_check(&String::from_utf8_lossy(&out.stdout)).session);
                        }
                        Err(crate::ssh::SshError::Down) => run.reconnect(),
                        // signing in again is the window's business ("Sign in…")
                        Err(e) => {
                            eprintln!("safyre-code: ▶ Run reconnecting: {e}");
                            run.feed("Not connected to the server. Your program keeps running there; press ▶ Run once you're signed in again.");
                            run.set_state(State::Idle);
                        }
                    }
                },
            );
        });
    }

    /// tmux is missing on the server: offer to install it (plain words).
    fn offer_helper(&self) {
        let i = &self.inner;
        let (Some(parent), Some(host)) = (i.button.root().and_downcast::<gtk::Window>(), i.loc.host()) else { return };
        let host = host.to_string();
        let me = Rc::downgrade(&self.inner);
        dialog::ask(
            &parent,
            "This server needs one small helper first",
            "It keeps your program running after you close this window or the connection drops. Installing it takes a moment.",
            &["Not now", "Install it on this server"],
            false,
            move |c| {
                let (Some(inner), Some(1)) = (me.upgrade(), c) else { return };
                let run = Run { inner };
                let argv = crate::claude::install_tmux_argv(&host, run.inner.conn.as_ref());
                run.spawn(argv, State::Installing);
            },
        );
    }

    fn unreachable(&self, e: &crate::ssh::SshError) {
        let Some(parent) = self.inner.button.root().and_downcast::<gtk::Window>() else { return };
        eprintln!("safyre-code: ▶ Run on the server: {e}");
        let (message, detail) = match e {
            crate::ssh::SshError::Remote(_) => ("Couldn't start it on the server", "Something on the server stopped ▶ Run. Try again in a moment."),
            _ => ("Couldn't reach the server", "▶ Run needs the server. Try again once it answers."),
        };
        dialog::ask(&parent, message, detail, &["OK"], false, |_| {});
    }

    /// A dim line in the Run tab.
    fn feed(&self, text: &str) {
        if let Some(t) = self.terminal() {
            t.feed(format!("\r\n\x1b[2m{text}\x1b[0m\r\n").as_bytes());
        }
    }

    /// Hang up what runs in the Run tab. A local program that ignores it
    /// is ended a few seconds later.
    fn hang_up(&self) {
        let Some(pid) = self.inner.pid.get() else { return };
        let r = term::Running::default();
        r.set(Some(pid));
        r.hang_up();
        if self.inner.conn.is_some() {
            return;
        }
        // the app waits for this even if its last drop just closed
        let hold = gtk::gio::Application::default().map(|a| a.hold());
        glib::timeout_add_local_once(KILL_AFTER, move || {
            let _hold = hold;
            // still there: it ignored the hang-up
            if let Some(p) = rustix::process::Pid::from_raw(pid)
                && rustix::process::test_kill_process_group(p).is_ok()
            {
                let _ = rustix::process::kill_process_group(p, rustix::process::Signal::KILL);
            }
        });
    }

    /// Read new Run output for a local address.
    fn scan(&self) {
        let i = &self.inner;
        let Some(t) = self.terminal() else { return };
        let (_, row) = t.cursor_position();
        let from = i.scanned.get().min(row - t.row_count() + 1).max(0);
        let (text, _) = t.text_range_format(vte4::Format::Text, from, 0, row, t.column_count());
        if let Some(u) = text.and_then(|t| crate::preview::find_url(&t)) {
            i.url.replace(Some(u));
        }
        i.scanned.set(row);
        // a server program that ended leaves its pane (and our line) behind
        if i.conn.is_some() && self.state() == State::Running {
            let settled = i.started.get().is_none_or(|at| at.elapsed() >= SETTLE);
            if !settled {
                // look again once tmux has redrawn the restarted pane
                let me = Rc::downgrade(&self.inner);
                glib::timeout_add_local_once(SETTLE, move || {
                    if let Some(inner) = me.upgrade() {
                        Run { inner }.scan();
                    }
                });
            } else if t.text_format(vte4::Format::Text).is_some_and(|s| ended(&s)) {
                self.set_state(State::Idle);
            }
        }
    }

    fn show(&self) {
        if let Some(t) = self.terminal() {
            self.inner.terminals.show_tab(&t);
        }
        if let Some(f) = self.inner.show_pane.borrow().as_ref() {
            f();
        }
    }

    fn set_state(&self, s: State) {
        let i = &self.inner;
        if s == State::Running && i.state.get() != State::Running {
            i.started.set(Some(std::time::Instant::now()));
        }
        i.state.set(s);
        // the bar has room for the ▶ only: the state is in the tooltip
        let tip = match s {
            State::Idle => "Run this project. Right-click for more.",
            State::Checking => "Starting…",
            State::Running => "Running. Press to start it again; right-click to stop it or change the command.",
            State::Installing => "Installing the helper on the server",
            State::Reconnecting => "Waiting for the server",
        };
        i.button.set_label("▶");
        i.button.set_tooltip_text(Some(tip));
        if s == State::Running {
            i.button.add_css_class("running");
        } else {
            i.button.remove_css_class("running");
        }
        // starting, installing, waiting for the server: ▶ pulses
        if matches!(s, State::Checking | State::Installing | State::Reconnecting) {
            i.button.add_css_class("busy");
        } else {
            i.button.remove_css_class("busy");
        }
        // a server session can be stopped with no Run tab attached, or after
        // its program ended (stopping one that is gone does no harm)
        i.stop_item.set_sensitive(i.pid.get().is_some() || i.conn.is_some());
    }
}

fn menu_item(label: &str) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    b.add_css_class("flat");
    if let Some(l) = b.child().and_downcast::<gtk::Label>() {
        l.set_xalign(0.0);
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn suggest_prefers_package_json_dev() {
        let pkg = r#"{"name":"site","scripts":{"start":"node server.js","dev":"vite"}}"#;
        let files = names(&["package.json", "index.js", "bot.py"]);
        assert_eq!(suggest(&files, Some(pkg)).as_deref(), Some("npm run dev"));
        let pkg = r#"{"scripts":{"start":"node server.js","build":"x"}}"#;
        assert_eq!(suggest(&files, Some(pkg)).as_deref(), Some("npm start"));
        // a package.json without either script falls through to the files
        assert_eq!(suggest(&files, Some(r#"{"scripts":{"test":"jest"}}"#)).as_deref(), Some("python3 bot.py"));
        // broken JSON is no reason to fail
        assert_eq!(suggest(&names(&["package.json", "index.js"]), Some("{nope")).as_deref(), Some("node index.js"));
    }

    #[test]
    fn suggest_python_bot() {
        assert_eq!(suggest(&names(&["bot.py", "main.py", "index.js"]), None).as_deref(), Some("python3 bot.py"));
        assert_eq!(suggest(&names(&["main.py", "index.js"]), None).as_deref(), Some("python3 main.py"));
        assert_eq!(suggest(&names(&["index.js"]), None).as_deref(), Some("node index.js"));
        assert_eq!(suggest(&names(&["README.md", "index.html"]), None), None);
        assert_eq!(suggest(&[], None), None);
    }

    #[test]
    fn server_run_argv_shape() {
        let conn = Conn::with_dir("vps", PathBuf::from("/run/u/sc"));
        let loc = Location::Remote { host: "vps".into(), path: "/srv/my bot's".into() };
        let id = loc.id();
        assert_eq!(session(&loc), format!("safyre-run-{id}"));
        let cmd = r#"python3 bot.py --name "x" $HOME"#;
        let w = sh(&wrapped(cmd));
        // no `-c <dir>`: tmux would expand `#(…)` / `#{…}` in it as a format
        let want = format!(
            r#"cd '/srv/my bot'\''s' && tmux new -A -s safyre-run-{id} {w} \; set-option status off \; set-option -w remain-on-exit on \; set-option -p remain-on-exit-format ''"#
        );
        assert_eq!(server_argv(&conn, &loc, cmd), conn.interactive_argv(Some(&want)));
        assert_eq!(restart_script(&loc, cmd), format!("tmux respawn-pane -k -t '=safyre-run-{id}:' {w}"));
        assert_eq!(stop_script(&loc), format!("tmux kill-session -t '=safyre-run-{id}'"));
        // the server shell lands in the folder and hands tmux the command as one
        // word, for hostile folder names too (a stand-in tmux shows where it ran)
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("tmux"), "#!/bin/sh\npwd -P\nfor a; do printf '[%s]' \"$a\"; done\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("tmux"), std::fs::Permissions::from_mode(0o755)).unwrap();
        for name in ["a#(touch PWNED)b", "F#{session_name}#S#H", "it's $(x) `y`"] {
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            let here = Location::Remote { host: "vps".into(), path: dir.to_string_lossy().into_owned() };
            let remote = server_argv(&conn, &here, cmd).pop().unwrap();
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&remote)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&out.stdout);
            let (cwd, args) = out.split_once('\n').unwrap();
            assert_eq!(cwd, std::fs::canonicalize(&dir).unwrap().to_string_lossy(), "{name}");
            assert!(!args.contains("[-c]"), "{args}");
            assert_eq!(
                args,
                format!(
                    "[new][-A][-s][safyre-run-{}][{}][;][set-option][status][off][;][set-option][-w][remain-on-exit][on][;][set-option][-p][remain-on-exit-format][]",
                    here.id(),
                    wrapped(cmd)
                )
            );
        }
        assert!(!tmp.path().join("PWNED").exists());
    }

    #[test]
    fn ended_program_says_so() {
        // the program's own `exit` doesn't skip the line, and its output stays
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(wrapped("echo bot crashed here; exit 3")).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.starts_with("bot crashed here\n"), "{text}");
        assert!(text.contains(&format!("{STOPPED}3). Press ▶ Run to start it again.")), "{text}");
        // a trailing comment in the command can't swallow the rest
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(wrapped("true # done")).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains(&format!("{STOPPED}0)")));
        assert!(ended(&format!("Serving…\n\n\x1b[2m{STOPPED}1). Press ▶ Run to start it again.\n\n")));
        assert!(ended("output\nPane is dead (status 3, Sun Dec 13 07:14:56 2026)\n"));
        assert!(!ended(&format!("{STOPPED}1). Press ▶ Run to start it again.\nrestarted: serving again\n")));
        assert!(!ended("Serving HTTP on 0.0.0.0 port 8765\n"));
    }

    #[test]
    fn server_check_reads_tmux_and_session() {
        let loc = Location::Remote { host: "vps".into(), path: "/srv/a".into() };
        let s = check_script(&loc);
        assert!(s.contains(&format!("'=safyre-run-{}'", loc.id())), "{s}");
        assert_eq!(parse_check("tmux yes\nrunning\n"), Check { tmux: true, session: Session::Running });
        assert_eq!(parse_check("Welcome!\ntmux yes\nended\n"), Check { tmux: true, session: Session::Ended });
        assert_eq!(parse_check("tmux yes\ngone\n"), Check { tmux: true, session: Session::Gone });
        assert_eq!(parse_check("tmux no\ngone\n"), Check { tmux: false, session: Session::Gone });
        assert_eq!(parse_check(""), Check { tmux: false, session: Session::Gone });
        // without tmux on the server the script still answers
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(&s).env("PATH", "/nonexistent").output().unwrap();
        assert_eq!(parse_check(&String::from_utf8_lossy(&out.stdout)), Check { tmux: false, session: Session::Gone });
    }
}
