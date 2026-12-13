//! Terminals: starting a program in a VTE, Safyre's terminal colours, and
//! the bottom pane's terminal tabs (a login shell in the project folder, or
//! on the server over the shared connection).

use crate::location::Location;
use crate::ssh::Conn;
use crate::ssh::quote::sh;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use vte4::prelude::*;

/// Start `argv` in `vte` (the environment is ours, plus VTE's TERM), in
/// `cwd` when given. If it can't start, the terminal says so.
pub fn spawn(vte: &vte4::Terminal, argv: Vec<String>, cwd: Option<&Path>) {
    let t = vte.downgrade();
    spawn_with(vte, argv, cwd, move |r| {
        if let (Err(_), Some(t)) = (r, t.upgrade()) {
            t.feed(b"Couldn't start this.\r\n");
        }
    });
}

/// As [`spawn`]; `done` gets the program's pid, or why it couldn't start.
pub fn spawn_with(vte: &vte4::Terminal, argv: Vec<String>, cwd: Option<&Path>, done: impl FnOnce(Result<i32, String>) + 'static) {
    let argv_ref: Vec<&str> = argv.iter().map(String::as_str).collect();
    let cwd = cwd.map(|p| p.to_string_lossy().into_owned());
    let t = vte.downgrade();
    let what = argv.first().cloned().unwrap_or_default();
    vte.spawn_async(
        vte4::PtyFlags::DEFAULT,
        cwd.as_deref(),
        &argv_ref,
        &[],
        glib::SpawnFlags::SEARCH_PATH,
        || {},
        -1,
        None::<&gio::Cancellable>,
        move |r| {
            // a terminal already gone has nothing to say it on
            if t.upgrade().is_none() {
                return;
            }
            done(r.map(|pid| pid.0).map_err(|e| {
                eprintln!("safyre-code: starting {what}: {e}");
                e.message().to_string()
            }));
        },
    );
}

/// The program running in a terminal, so a closing drop can end it.
#[derive(Clone, Default)]
pub struct Running(Rc<Cell<Option<i32>>>);

impl Running {
    /// Started (`Some(pid)`) or ended (`None`).
    pub fn set(&self, pid: Option<i32>) {
        self.0.set(pid);
    }

    pub fn is_running(&self) -> bool {
        self.0.get().is_some()
    }

    /// Hang up the program and what it started, as closing a terminal
    /// window does (a server shell's ssh just ends).
    pub fn hang_up(&self) {
        if let Some(pid) = self.0.take().and_then(rustix::process::Pid::from_raw) {
            // VTE starts each program in its own process group
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::HUP);
        }
    }
}

/// Terminal colours: Safyre Terminal's greyscale palette (light), and the
/// same tones turned around for dark.
pub struct Palette {
    pub fg: &'static str,
    pub bg: &'static str,
    pub cursor: &'static str,
    pub ansi: [&'static str; 16],
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            fg: "#dcdcda",
            bg: "#1e1e20",
            cursor: "#eeeeee",
            // loudest (red) is brightest; dim (8) stays dim; 0/7/15 are backgrounds
            ansi: [
                "#3a3a3c", "#ffffff", "#9a9a98", "#a6a6a4", "#eeeeec", "#c8c8c6", "#b4b4b2", "#5a5a5c",
                "#8a8a88", "#f4f4f2", "#a0a09e", "#aeaeac", "#e6e6e4", "#c0c0be", "#bcbcba", "#48484a",
            ],
        }
    } else {
        // safyre-terminal conf/safyre.conf (JBirkett831/safyre-terminal 4ed5527)
        Palette {
            fg: "#393939",
            bg: "#f7f7f6",
            cursor: "#1a1a1a",
            ansi: [
                "#282828", "#000000", "#707070", "#636363", "#1d1d1d", "#494949", "#595959", "#b8b8b6",
                "#8a8a8a", "#131313", "#6b6b6b", "#5c5c5c", "#262626", "#505050", "#5f5f5f", "#dcdcda",
            ],
        }
    }
}

/// Paint `t` with the Safyre palette.
pub fn colour(t: &vte4::Terminal, dark: bool) {
    let p = palette(dark);
    let rgba = |c: &str| gtk::gdk::RGBA::parse(c).unwrap_or(gtk::gdk::RGBA::BLACK);
    let ansi: Vec<gtk::gdk::RGBA> = p.ansi.iter().map(|c| rgba(c)).collect();
    let refs: Vec<&gtk::gdk::RGBA> = ansi.iter().collect();
    t.set_colors(Some(&rgba(p.fg)), Some(&rgba(p.bg)), &refs);
    t.set_color_cursor(Some(&rgba(p.cursor)));
}

/// A terminal in Safyre colours and the system monospace font, following
/// light/dark.
pub fn new_terminal() -> vte4::Terminal {
    let t = vte4::Terminal::new();
    t.add_css_class("safyre-term");
    t.set_font(Some(&gtk::pango::FontDescription::from_string("monospace 11")));
    t.set_scrollback_lines(10_000);
    t.set_audible_bell(false);
    t.set_hexpand(true);
    t.set_vexpand(true);
    colour(&t, crate::style::is_dark());
    let w = t.downgrade();
    crate::style::on_dark_change(move |dark| {
        if let Some(t) = w.upgrade() {
            colour(&t, dark);
        }
    });
    t
}

/// Super+C / Super+V / Super+A when `focus` is a terminal. True when done.
pub fn text_edit(focus: Option<gtk::Widget>, e: crate::keys::TextEdit) -> bool {
    use crate::keys::TextEdit;
    let Some(t) = focus.and_downcast::<vte4::Terminal>() else { return false };
    match e {
        TextEdit::Copy => t.copy_clipboard_format(vte4::Format::Text),
        TextEdit::Paste => t.paste_clipboard(),
        TextEdit::SelectAll => t.select_all(),
        _ => return false,
    }
    true
}

// ---- the terminal pane ----

/// The bottom pane: terminal tabs with a + to add one. The first one
/// starts when the pane first shows; closing the last leaves the +.
#[derive(Clone)]
pub struct Terminals {
    inner: Rc<Inner>,
}

struct Inner {
    stack: gtk::Stack,
    notebook: gtk::Notebook,
    loc: Location,
    conn: Option<Conn>,
    /// Working folder for local shells.
    cwd: Option<PathBuf>,
    /// Tabs made so far (names them).
    made: Cell<u32>,
    /// What the shell tabs run, by terminal.
    running: RefCell<Vec<(glib::WeakRef<vte4::Terminal>, Running)>>,
}

impl Terminals {
    pub fn new(loc: &Location, conn: Option<Conn>) -> Terminals {
        let notebook = gtk::Notebook::builder().scrollable(true).show_border(false).hexpand(true).vexpand(true).build();
        notebook.add_css_class("term-tabs");
        let plus = gtk::Button::with_label("+");
        plus.add_css_class("flat");
        plus.add_css_class("term-plus");
        plus.set_tooltip_text(Some("New terminal"));
        notebook.set_action_widget(&plus, gtk::PackType::End);
        let new = gtk::Button::with_label("+ New terminal");
        new.add_css_class("bead");
        new.set_halign(gtk::Align::Center);
        new.set_valign(gtk::Align::Center);
        let stack = gtk::Stack::new();
        stack.add_named(&notebook, Some("tabs"));
        stack.add_named(&new, Some("empty"));
        stack.set_visible_child_name("empty");
        let cwd = match loc {
            Location::Local(p) => Some(p.clone()),
            Location::Remote { .. } => None,
        };
        let me = Terminals {
            inner: Rc::new(Inner { stack, notebook, loc: loc.clone(), conn, cwd, made: Cell::new(0), running: RefCell::default() }),
        };
        for b in [&plus, &new] {
            let w = Rc::downgrade(&me.inner);
            b.connect_clicked(move |_| {
                if let Some(inner) = w.upgrade() {
                    Terminals { inner }.add();
                }
            });
        }
        let w = Rc::downgrade(&me.inner);
        me.inner.notebook.connect_page_removed(move |nb, _, _| {
            if nb.n_pages() == 0
                && let Some(inner) = w.upgrade()
            {
                inner.stack.set_visible_child_name("empty");
            }
        });
        // the first terminal starts when the pane first shows
        let w = Rc::downgrade(&me.inner);
        me.inner.stack.connect_map(move |_| {
            // (not when a Run tab got here first)
            if let Some(inner) = w.upgrade()
                && inner.made.get() == 0
                && inner.notebook.n_pages() == 0
            {
                Terminals { inner }.add();
            }
        });
        me
    }

    pub fn widget(&self) -> gtk::Widget {
        self.inner.stack.clone().upcast()
    }

    /// A new tab running the shell, in front and focused.
    pub fn add(&self) -> vte4::Terminal {
        let i = &self.inner;
        let n = i.made.get() + 1;
        i.made.set(n);
        let running = Running::default();
        // × hangs up the shell now and forgets its pid (no hang-up later to
        // a process group number that may be someone else's by then)
        let r = running.clone();
        let term = self.tab(&if n == 1 { "Terminal".to_string() } else { format!("Terminal {n}") }, move || r.hang_up());
        let remote = i.loc.host().is_some();
        let nb = i.notebook.downgrade();
        i.running.borrow_mut().retain(|(_, r)| r.is_running());
        i.running.borrow_mut().push((term.downgrade(), running.clone()));
        let r = running.clone();
        term.connect_child_exited(move |t, status| {
            r.set(None);
            if remote && exit_code(status) == Some(255) {
                // the connection went, not the shell: say so instead of vanishing
                t.feed(b"\r\n\x1b[2mThe connection to the server was lost. Open a new terminal with + once it's back.\x1b[0m\r\n");
                return;
            }
            // a shell that ends takes its tab with it (not from inside its own signal)
            let (nb, t) = (nb.clone(), t.downgrade());
            glib::idle_add_local_once(move || {
                if let (Some(nb), Some(t)) = (nb.upgrade(), t.upgrade()) {
                    remove(&nb, &t);
                }
            });
        });
        let shell = std::env::var("SHELL").ok();
        let t = term.downgrade();
        spawn_with(&term, shell_argv(&i.loc, i.conn.as_ref(), shell.as_deref()), i.cwd.as_deref(), move |r| match r {
            Ok(pid) => running.set(Some(pid)),
            Err(_) => {
                if let Some(t) = t.upgrade() {
                    t.feed(b"Couldn't start this.\r\n");
                }
            }
        });
        term.grab_focus();
        term
    }

    /// A tab named `name` in front, with nothing started in it (the caller
    /// starts what runs there). `on_close` runs when its × is pressed, just
    /// before the tab goes.
    pub fn add_tab(&self, name: &str, on_close: impl Fn() + 'static) -> vte4::Terminal {
        self.tab(name, on_close)
    }

    /// Bring `t`'s tab to the front (false when it is no longer a tab here).
    pub fn show_tab(&self, t: &vte4::Terminal) -> bool {
        let nb = &self.inner.notebook;
        match nb.page_num(t) {
            Some(n) => {
                nb.set_current_page(Some(n));
                self.inner.stack.set_visible_child_name("tabs");
                true
            }
            None => false,
        }
    }

    fn tab(&self, name: &str, on_close: impl Fn() + 'static) -> vte4::Terminal {
        let i = &self.inner;
        let term = new_terminal();
        let label = gtk::Label::new(Some(name));
        let close = gtk::Button::with_label("×");
        close.add_css_class("flat");
        close.add_css_class("tab-close");
        close.set_tooltip_text(Some("Close this terminal"));
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        head.append(&label);
        head.append(&close);
        let page = i.notebook.append_page(&term, Some(&head));
        i.notebook.set_tab_reorderable(&term, true);
        i.notebook.set_current_page(Some(page));
        i.stack.set_visible_child_name("tabs");
        let (nb, t) = (i.notebook.downgrade(), term.downgrade());
        close.connect_clicked(move |_| {
            if let (Some(nb), Some(t)) = (nb.upgrade(), t.upgrade()) {
                on_close();
                remove(&nb, &t);
            }
        });
        term
    }

    /// The terminal in front, if any.
    pub fn current(&self) -> Option<vte4::Terminal> {
        let nb = &self.inner.notebook;
        nb.nth_page(nb.current_page()).and_downcast()
    }

    pub fn count(&self) -> u32 {
        self.inner.notebook.n_pages()
    }

    /// Close the terminal in front.
    pub fn close_current(&self) {
        if let Some(t) = self.current() {
            // as × does: hang up its shell now
            for (w, r) in self.inner.running.borrow().iter() {
                if w.upgrade().as_ref() == Some(&t) {
                    r.hang_up();
                }
            }
            remove(&self.inner.notebook, &t);
        }
    }

    /// The drop is closing: hang up every shell now (the drop may outlive
    /// its widgets a little; a server shell's ssh just ends).
    pub fn stop(&self) {
        for (_, r) in self.inner.running.borrow_mut().drain(..) {
            r.hang_up();
        }
    }

    /// Keyboard to the terminal in front.
    pub fn focus(&self) {
        if let Some(t) = self.current() {
            t.grab_focus();
        }
    }
}

fn remove(nb: &gtk::Notebook, t: &vte4::Terminal) {
    if let Some(n) = nb.page_num(t) {
        nb.remove_page(Some(n));
    }
}

/// The shell a terminal tab starts. Local: `$SHELL -l` (else bash), run in
/// the project folder. Server: `ssh -t host 'cd <dir> && exec $SHELL -l'`,
/// with `$SHELL` left for the server to fill in.
pub fn shell_argv(loc: &Location, conn: Option<&Conn>, shell: Option<&str>) -> Vec<String> {
    match loc {
        Location::Local(_) => {
            let shell = shell.filter(|s| !s.is_empty()).unwrap_or("/bin/bash");
            vec![shell.to_string(), "-l".to_string()]
        }
        Location::Remote { host, path } => {
            let cmd = format!("cd {} && exec $SHELL -l", sh(path));
            match conn {
                Some(c) => c.interactive_argv(Some(&cmd)),
                None => Conn::new(host).interactive_argv(Some(&cmd)),
            }
        }
    }
}

/// The exit code in a wait status (as VTE's `child-exited` gives it);
/// None when the program was stopped by a signal.
pub fn exit_code(status: i32) -> Option<i32> {
    (status & 0x7f == 0).then_some((status >> 8) & 0xff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn server_shell_runs_the_servers_shell_in_the_folder() {
        let conn = Conn::with_dir("vps", PathBuf::from("/run/u/sc"));
        let loc = Location::Remote { host: "vps".into(), path: "/srv/my bot's".into() };
        assert_eq!(shell_argv(&loc, Some(&conn), Some("/bin/zsh")), conn.interactive_argv(Some(r"cd '/srv/my bot'\''s' && exec $SHELL -l")));
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a $b");
        std::fs::create_dir(&dir).unwrap();
        let here = Location::Remote { host: "vps".into(), path: dir.to_string_lossy().into_owned() };
        let remote = shell_argv(&here, Some(&conn), None).pop().unwrap();
        // `$SHELL` is the server's: here a stand-in that says where it ran
        let fake = tmp.path().join("fake-shell");
        std::fs::write(&fake, "#!/bin/sh\necho \"$(pwd -P) $*\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(&remote).env("SHELL", &fake).output().unwrap();
        let real = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), format!("{} -l", real.display()));
        // local: the owner's shell as a login shell (the folder is the working folder)
        let local = Location::Local("/home/x/site".into());
        assert_eq!(shell_argv(&local, None, Some("/usr/bin/fish")), ["/usr/bin/fish", "-l"]);
        assert_eq!(shell_argv(&local, None, None), ["/bin/bash", "-l"]);
        assert_eq!(shell_argv(&local, None, Some("")), ["/bin/bash", "-l"]);
    }

    #[test]
    fn palettes_parse() {
        for dark in [false, true] {
            let p = palette(dark);
            for c in [p.fg, p.bg, p.cursor].iter().chain(p.ansi.iter()) {
                assert!(gtk::gdk::RGBA::parse(*c).is_ok(), "{c}");
            }
        }
        assert_ne!(palette(false).bg, palette(true).bg);
    }

    #[test]
    fn exit_codes_from_wait_status() {
        assert_eq!(exit_code(0), Some(0));
        assert_eq!(exit_code(1 << 8), Some(1));
        assert_eq!(exit_code(255 << 8), Some(255));
        // killed by SIGHUP / SIGKILL
        assert_eq!(exit_code(1), None);
        assert_eq!(exit_code(9), None);
    }
}
