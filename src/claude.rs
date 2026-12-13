//! The Claude panel: the real Claude Code (`claude`) in a terminal, in the
//! project folder here, or on the server inside a tmux session
//! (`safyre-claude-<id>`) so a dropped connection doesn't stop it; the panel
//! attaches again once the server answers. Without `claude` on this
//! machine there is no panel at all (see `window::layout`).

use crate::location::Location;
use crate::servers::background;
use crate::ssh::{Conn, LOCAL_BIN, SshError};
use crate::ssh::quote::sh;
use crate::term;
use gtk::glib;
use gtk::prelude::*;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use vte4::prelude::*;

/// Anthropic's official install command, run in the panel on a server.
pub const INSTALL_CLAUDE: &str = "curl -fsSL https://claude.ai/install.sh | bash";
/// Installs tmux on Fedora/RHEL or Debian/Ubuntu servers (the owner is root).
pub const INSTALL_TMUX: &str = "dnf -y install tmux || apt-get install -y tmux";

/// `claude` on PATH here. Checked when a project drop opens.
pub fn local_available() -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p)
            .any(|d| std::fs::metadata(d.join("claude")).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
    })
}

/// The server's tmux session for this project.
pub fn session(loc: &Location) -> String {
    format!("safyre-claude-{}", loc.id())
}

/// What the panel runs. Local: `claude` (started in the project folder).
/// Server: `ssh -t host 'cd <dir> && PATH="$PATH:$HOME/.local/bin" tmux new -A
/// -s safyre-claude-<id> claude \; set-option status off'` (the installer's
/// folder on PATH; no tmux status bar in this session)
/// over the shared connection (`conn`; made for the host when None).
pub fn argv(loc: &Location, conn: Option<&Conn>) -> Vec<String> {
    match loc {
        Location::Local(_) => vec!["claude".into()],
        Location::Remote { host, path } => {
            // `\;` reaches tmux as `;` (its command separator), not the shell
            let cmd = format!("cd {} && {LOCAL_BIN} tmux new -A -s {} claude \\; set-option status off", sh(path), session(loc));
            remote(host, conn, &cmd)
        }
    }
}

/// The server's install run: Anthropic's installer, then `claude` in the
/// project folder so the owner signs in there once. The installer puts
/// `claude` in ~/.local/bin, which a fresh server's PATH may not have yet.
pub fn install_claude_argv(loc: &Location, conn: Option<&Conn>) -> Vec<String> {
    let Location::Remote { host, path } = loc else { return argv(loc, conn) };
    let cmd = format!("{INSTALL_CLAUDE} && cd {} && {LOCAL_BIN} claude", sh(path));
    remote(host, conn, &cmd)
}

/// Installs tmux on the server (in the panel, so the owner sees it work).
pub fn install_tmux_argv(host: &str, conn: Option<&Conn>) -> Vec<String> {
    remote(host, conn, INSTALL_TMUX)
}

/// Prints `alive` while this project's Claude session runs on the server.
pub fn session_check_script(loc: &Location) -> String {
    // `=` matches the whole name, not a prefix
    format!("tmux has-session -t {} 2>/dev/null && echo alive || echo gone", sh(&format!("={}", session(loc))))
}

fn remote(host: &str, conn: Option<&Conn>, cmd: &str) -> Vec<String> {
    match conn {
        Some(c) => c.interactive_argv(Some(cmd)),
        None => Conn::new(host).interactive_argv(Some(cmd)),
    }
}

/// Asked once per drop on a server: is `claude` there, is `tmux` there?
pub fn server_check_script() -> &'static str {
    "PATH=\"$PATH:$HOME/.local/bin\"; for c in claude tmux; do if command -v \"$c\" >/dev/null 2>&1; then echo \"$c yes\"; else echo \"$c no\"; fi; done"
}

/// What the server check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub claude: bool,
    pub tmux: bool,
}

pub fn parse_check(out: &str) -> Found {
    let has = |name: &str| out.lines().any(|l| l.trim() == format!("{name} yes"));
    Found { claude: has("claude"), tmux: has("tmux") }
}

/// What the server still needs before Claude can run there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    Claude,
    Tmux,
}

/// After the server check: None = start Claude; else what to offer first.
pub fn need(found: Found) -> Option<Need> {
    if !found.claude {
        Some(Need::Claude)
    } else if !found.tmux {
        Some(Need::Tmux)
    } else {
        None
    }
}

/// Claude's terminal ended with `status` (a wait status): attach again only
/// when ssh lost the server (255). Quitting Claude, detaching, or anything
/// local stops the panel until the owner starts it again.
pub fn reattach_after(remote: bool, status: i32) -> bool {
    remote && term::exit_code(status) == Some(255)
}

/// What the panel is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Not started yet (it starts when the panel first shows).
    Idle,
    /// Asking the server whether Claude is there.
    Checking,
    Running,
    /// The server needs something first; a button offers it.
    Offer(Need),
    /// An install offered above runs in the panel.
    Installing,
    /// The install ended with an error (its output stays on screen).
    InstallFailed,
    /// Claude ended: "Claude has stopped — Start again".
    Stopped,
    /// The connection dropped: waiting for the server, then attaching again.
    Reconnecting,
}

/// The right-hand pane: Claude Code in a terminal.
#[derive(Clone)]
pub struct ClaudePanel {
    inner: Rc<Inner>,
}

struct Inner {
    root: gtk::Box,
    stack: gtk::Stack,
    term: vte4::Terminal,
    message: gtk::Label,
    action: gtk::Button,
    row: gtk::Box,
    row_label: gtk::Label,
    again: gtk::Button,
    loc: Location,
    conn: Option<Conn>,
    cwd: Option<PathBuf>,
    mode: Cell<Mode>,
    /// Checks that failed in a row (spaces the next try).
    failures: Cell<u32>,
    /// The drop closed: no more checks or starts.
    closed: Cell<bool>,
    running: term::Running,
}

impl ClaudePanel {
    pub fn new(loc: &Location, conn: Option<Conn>) -> ClaudePanel {
        let term = term::new_terminal();
        let message = gtk::Label::new(None);
        message.set_wrap(true);
        message.set_justify(gtk::Justification::Center);
        message.set_max_width_chars(34);
        let action = gtk::Button::new();
        action.add_css_class("bead");
        action.set_halign(gtk::Align::Center);
        let offer = gtk::Box::new(gtk::Orientation::Vertical, 12);
        offer.add_css_class("claude-offer");
        offer.set_valign(gtk::Align::Center);
        offer.append(&message);
        offer.append(&action);
        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.add_named(&term, Some("term"));
        stack.add_named(&offer, Some("offer"));
        let row_label = gtk::Label::new(None);
        row_label.set_xalign(0.0);
        row_label.set_hexpand(true);
        row_label.set_wrap(true);
        let again = gtk::Button::with_label("Start again");
        again.add_css_class("bead");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.add_css_class("claude-row");
        row.append(&row_label);
        row.append(&again);
        row.set_visible(false);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&stack);
        root.append(&row);
        let cwd = match loc {
            Location::Local(p) => Some(p.clone()),
            Location::Remote { .. } => None,
        };
        let me = ClaudePanel {
            inner: Rc::new(Inner {
                root,
                stack,
                term,
                message,
                action,
                row,
                row_label,
                again,
                loc: loc.clone(),
                conn,
                cwd,
                mode: Cell::new(Mode::Idle),
                failures: Cell::new(0),
                closed: Cell::new(false),
                running: term::Running::default(),
            }),
        };
        me.wire();
        me
    }

    pub fn widget(&self) -> gtk::Widget {
        self.inner.root.clone().upcast()
    }

    pub fn terminal(&self) -> vte4::Terminal {
        self.inner.term.clone()
    }

    pub fn mode(&self) -> Mode {
        self.inner.mode.get()
    }

    /// Keyboard to Claude (or to the button showing instead).
    pub fn focus(&self) {
        match self.mode() {
            Mode::Offer(_) => self.inner.action.grab_focus(),
            _ => self.inner.term.grab_focus(),
        };
    }

    /// The drop is closing: stop checking and starting, and end Claude's
    /// terminal (on a server Claude carries on in its session).
    pub fn stop(&self) {
        self.inner.closed.set(true);
        self.inner.running.hang_up();
    }

    /// Start Claude: here at once; on a server after checking it's there.
    pub fn start(&self) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        let Some(host) = i.loc.host().map(str::to_string) else {
            self.run(argv(&i.loc, None), Mode::Running);
            return;
        };
        self.set_mode(Mode::Checking);
        let conn = i.conn.clone().unwrap_or_else(|| Conn::new(&host));
        let me = Rc::downgrade(&self.inner);
        background(
            move || conn.run(server_check_script(), None),
            move |r| {
                let Some(inner) = me.upgrade() else { return };
                let p = ClaudePanel { inner };
                if p.inner.closed.get() {
                    return;
                }
                match r {
                    Ok(out) => {
                        p.inner.failures.set(0);
                        p.found(parse_check(&String::from_utf8_lossy(&out.stdout)));
                    }
                    Err(e) => {
                        eprintln!("safyre-code: checking for Claude on {host}: {e}");
                        p.after_error(&e, |p| p.start());
                    }
                }
            },
        );
    }

    /// The server check's answer (also how checks show each state).
    pub fn found(&self, f: Found) {
        let i = &self.inner;
        match need(f) {
            None => self.run(argv(&i.loc, i.conn.as_ref()), Mode::Running),
            Some(n) => self.set_mode(Mode::Offer(n)),
        }
    }

    // ---- inside ----

    fn wire(&self) {
        let i = &self.inner;
        // starts when the panel first shows
        let me = Rc::downgrade(&self.inner);
        i.root.connect_map(move |_| {
            if let Some(inner) = me.upgrade()
                && inner.mode.get() == Mode::Idle
            {
                ClaudePanel { inner }.start();
            }
        });
        let me = Rc::downgrade(&self.inner);
        let running = i.running.clone();
        i.term.connect_child_exited(move |_, status| {
            running.set(None);
            // not from inside the terminal's own signal
            let me = me.clone();
            glib::idle_add_local_once(move || {
                if let Some(inner) = me.upgrade() {
                    ClaudePanel { inner }.exited(status);
                }
            });
        });
        let me = Rc::downgrade(&self.inner);
        i.again.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade() {
                let p = ClaudePanel { inner };
                p.start();
                p.focus();
            }
        });
        let me = Rc::downgrade(&self.inner);
        i.action.connect_clicked(move |_| {
            let Some(inner) = me.upgrade() else { return };
            let p = ClaudePanel { inner };
            let (loc, conn) = (&p.inner.loc, p.inner.conn.as_ref());
            let argv = match (p.mode(), loc.host()) {
                (Mode::Offer(Need::Claude), _) => install_claude_argv(loc, conn),
                (Mode::Offer(Need::Tmux), Some(h)) => install_tmux_argv(h, conn),
                _ => return,
            };
            p.run(argv, Mode::Installing);
            p.focus();
        });
    }

    /// Run `argv` in the panel's terminal (a fresh screen).
    fn run(&self, argv: Vec<String>, mode: Mode) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        i.term.reset(true, true);
        self.set_mode(mode);
        let me = Rc::downgrade(&self.inner);
        term::spawn_with(&i.term, argv, i.cwd.as_deref(), move |r| {
            let Some(inner) = me.upgrade() else { return };
            match r {
                Ok(pid) => inner.running.set(Some(pid)),
                Err(_) => ClaudePanel { inner }.set_mode(Mode::Stopped),
            }
        });
    }

    fn exited(&self, status: i32) {
        if self.inner.closed.get() {
            return;
        }
        match self.mode() {
            Mode::Installing if term::exit_code(status) == Some(0) => self.start(),
            Mode::Installing => self.set_mode(Mode::InstallFailed),
            Mode::Running if reattach_after(self.inner.loc.host().is_some(), status) => self.reattach(),
            Mode::Running => self.set_mode(Mode::Stopped),
            _ => {}
        }
    }

    /// The connection dropped under Claude: once the server answers, attach
    /// to its session again (or say it stopped, if the session is gone).
    fn reattach(&self) {
        let i = &self.inner;
        let Some(host) = i.loc.host().map(str::to_string) else { return };
        self.set_mode(Mode::Reconnecting);
        let conn = i.conn.clone().unwrap_or_else(|| Conn::new(&host));
        let script = session_check_script(&i.loc);
        let me = Rc::downgrade(&self.inner);
        background(
            move || conn.run(&script, None),
            move |r| {
                let Some(inner) = me.upgrade() else { return };
                let p = ClaudePanel { inner };
                if p.inner.closed.get() {
                    return;
                }
                match r {
                    Ok(out) if String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim() == "alive") => {
                        p.inner.failures.set(0);
                        p.run(argv(&p.inner.loc, p.inner.conn.as_ref()), Mode::Running);
                    }
                    Ok(_) => p.set_mode(Mode::Stopped),
                    Err(e) => p.after_error(&e, |p| p.reattach()),
                }
            },
        );
    }

    /// A server check failed. Can't reach it: try `again` later on our own.
    /// Anything else (sign-in needed, the server's identity changed, the
    /// check itself failed) needs the owner: the window's sign-in offer, then
    /// "Claude has stopped" with its start-again button.
    fn after_error(&self, e: &SshError, again: fn(&ClaudePanel)) {
        if *e == SshError::Down {
            self.retry_later(again);
        } else {
            self.set_mode(Mode::Stopped);
        }
    }

    /// Can't reach the server: show Reconnecting… and try `again` later.
    fn retry_later(&self, again: fn(&ClaudePanel)) {
        let i = &self.inner;
        let n = i.failures.get().saturating_add(1);
        i.failures.set(n);
        self.set_mode(Mode::Reconnecting);
        let me = Rc::downgrade(&self.inner);
        let wait = crate::watch::backoff(n);
        glib::timeout_add_local_once(wait, move || {
            if let Some(inner) = me.upgrade()
                && !inner.closed.get()
            {
                again(&ClaudePanel { inner });
            }
        });
    }

    fn set_mode(&self, m: Mode) {
        let i = &self.inner;
        i.mode.set(m);
        let (page, message, action, row): (&str, &str, Option<&str>, Option<(&str, bool)>) = match m {
            Mode::Idle | Mode::Checking => ("offer", "Starting Claude…", None, None),
            Mode::Running | Mode::Installing => ("term", "", None, None),
            Mode::Offer(Need::Claude) => ("offer", "Claude isn't on this server yet", Some("Install Claude on this server"), None),
            Mode::Offer(Need::Tmux) => (
                "offer",
                "This server needs one small helper first. It keeps Claude running if the connection drops.",
                Some("Install it on this server"),
                None,
            ),
            Mode::InstallFailed => ("term", "", None, Some(("The install didn't finish", true))),
            Mode::Stopped => ("term", "", None, Some(("Claude has stopped", true))),
            Mode::Reconnecting => ("term", "", None, Some(("Reconnecting…", false))),
        };
        i.stack.set_visible_child_name(page);
        i.message.set_text(message);
        i.action.set_visible(action.is_some());
        i.action.set_label(action.unwrap_or(""));
        i.row.set_visible(row.is_some());
        if let Some((text, button)) = row {
            i.row_label.set_text(text);
            i.again.set_visible(button);
            i.again.set_label(if m == Mode::InstallFailed { "Try again" } else { "Start again" });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn server_claude_argv_uses_tmux_and_quotes() {
        let conn = Conn::with_dir("vps", PathBuf::from("/run/u/sc"));
        let path = "/srv/it's a $(bot) `x`";
        let loc = Location::Remote { host: "vps".into(), path: path.into() };
        let id = loc.id();
        assert_eq!(session(&loc), format!("safyre-claude-{id}"));
        let v = argv(&loc, Some(&conn));
        let cmd = format!(
            r#"cd '/srv/it'\''s a $(bot) `x`' && PATH="$PATH:$HOME/.local/bin" tmux new -A -s safyre-claude-{id} claude \; set-option status off"#
        );
        let want = conn.interactive_argv(Some(&cmd));
        assert_eq!(v, want);
        assert_eq!(&v[..2], ["ssh", "-o"]);
        assert!(v.contains(&"-t".to_string()));
        // the remote shell really lands in that folder and starts tmux there,
        // and nothing in the name runs (fake tmux prints where it ran)
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("it's a $(bot) `x`");
        std::fs::create_dir(&dir).unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("tmux"), "#!/bin/sh\necho \"$(pwd -P)|$*|$PATH\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("tmux"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let here = Location::Remote { host: "vps".into(), path: dir.to_string_lossy().into_owned() };
        let remote = argv(&here, Some(&conn)).pop().unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&remote)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", "/home/owner")
            .output()
            .unwrap();
        let real = std::fs::canonicalize(&dir).unwrap();
        // the `;` reaches tmux as its own word (status bar off for this
        // session only), and the installer's folder is on PATH
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!(
                "{}|new -A -s safyre-claude-{} claude ; set-option status off|{}:/usr/bin:/bin:/home/owner/.local/bin",
                real.display(),
                here.id(),
                bin.display()
            )
        );
        // local: plain `claude`, the folder is the terminal's working folder
        assert_eq!(argv(&Location::Local("/home/x/p q".into()), None), ["claude"]);
    }

    #[test]
    fn what_comes_next() {
        let f = |claude, tmux| Found { claude, tmux };
        assert_eq!(need(f(true, true)), None);
        assert_eq!(need(f(false, true)), Some(Need::Claude));
        // Claude first, then the helper
        assert_eq!(need(f(false, false)), Some(Need::Claude));
        assert_eq!(need(f(true, false)), Some(Need::Tmux));
        // only a lost connection attaches again; quitting Claude doesn't loop
        assert!(reattach_after(true, 255 << 8));
        assert!(!reattach_after(true, 0));
        assert!(!reattach_after(true, 1 << 8));
        assert!(!reattach_after(true, 1)); // ended by a signal
        assert!(!reattach_after(false, 255 << 8));
    }

    #[test]
    fn install_and_session_commands() {
        let conn = Conn::with_dir("vps", PathBuf::from("/run/u/sc"));
        let loc = Location::Remote { host: "vps".into(), path: "/srv/a b".into() };
        assert_eq!(
            install_claude_argv(&loc, Some(&conn)).pop().unwrap(),
            r#"curl -fsSL https://claude.ai/install.sh | bash && cd '/srv/a b' && PATH="$PATH:$HOME/.local/bin" claude"#
        );
        assert_eq!(install_tmux_argv("vps", Some(&conn)).pop().unwrap(), "dnf -y install tmux || apt-get install -y tmux");
        assert_eq!(
            session_check_script(&loc),
            format!("tmux has-session -t '=safyre-claude-{}' 2>/dev/null && echo alive || echo gone", loc.id())
        );
    }

    #[test]
    fn server_check_finds_claude_and_tmux() {
        let script = server_check_script();
        let tmp = tempfile::tempdir().unwrap();
        let no_home = tmp.path().join("empty-home").display().to_string();
        let run_in = |path: &str, home: &str| {
            let out = std::process::Command::new("/bin/sh").arg("-c").arg(script).env("PATH", path).env("HOME", home).output().unwrap();
            parse_check(&String::from_utf8_lossy(&out.stdout))
        };
        let run = |path: &str| run_in(path, &no_home);
        use std::os::unix::fs::PermissionsExt;
        for name in ["claude", "tmux"] {
            let d = tmp.path().join(format!("only-{name}"));
            std::fs::create_dir(&d).unwrap();
            std::fs::write(d.join(name), "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(d.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let only = |n: &str| tmp.path().join(format!("only-{n}")).display().to_string();
        assert_eq!(run(&only("claude")), Found { claude: true, tmux: false });
        assert_eq!(run(&only("tmux")), Found { claude: false, tmux: true });
        assert_eq!(run(&format!("{}:{}", only("claude"), only("tmux"))), Found { claude: true, tmux: true });
        // the official installer's place counts even when PATH lacks it
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::fs::write(home.join(".local/bin/claude"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(home.join(".local/bin/claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(run_in(&only("tmux"), &home.display().to_string()), Found { claude: true, tmux: true });
        // login noise around the answer doesn't confuse it
        assert_eq!(parse_check("Welcome!\nclaude yes\ntmux no\n"), Found { claude: true, tmux: false });
        assert_eq!(parse_check(""), Found { claude: false, tmux: false });
    }
}
