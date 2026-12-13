//! The AI panel: any terminal AI tool (Claude Code, Codex, Gemini CLI, Aider,
//! opencode, Ollama, or a command the owner types) in a terminal, in the
//! project folder here, or on the server inside a tmux session
//! (`safyre-ai-<id>`) so a dropped connection doesn't stop it; the panel
//! attaches again once the server answers. The tool is chosen per project
//! (the first one found until the owner picks). With no tool found and none
//! chosen there is no panel at all (see `window`).

use crate::location::Location;
use crate::servers::background;
use crate::ssh::quote::sh;
use crate::ssh::{Conn, LOCAL_BIN, SshError};
use crate::term;
use gtk::glib;
use gtk::prelude::*;
use gtk::{gio, glib::variant::ToVariant};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use vte4::prelude::*;

// Official install commands, each checked against the tool's own docs on
// 2026-12-13. Nothing here is guessed: a tool without one gets no Install.
/// Source: https://code.claude.com/docs/en/setup
pub const INSTALL_CLAUDE: &str = "curl -fsSL https://claude.ai/install.sh | bash";
/// Source: https://github.com/openai/codex
pub const INSTALL_CODEX: &str = "curl -fsSL https://chatgpt.com/codex/install.sh | sh";
/// Source: https://github.com/google-gemini/gemini-cli (needs node and npm)
pub const INSTALL_GEMINI: &str = "npm install -g @google/gemini-cli";
/// Source: https://aider.chat/docs/install.html
pub const INSTALL_AIDER: &str = "curl -LsSf https://aider.chat/install.sh | sh";
/// Source: https://opencode.ai/docs/
pub const INSTALL_OPENCODE: &str = "curl -fsSL https://opencode.ai/v2/install | bash";
/// Source: https://docs.ollama.com/linux (may ask for root; fine on a root server)
pub const INSTALL_OLLAMA: &str = "curl -fsSL https://ollama.com/install.sh | sh";
/// Installs tmux on Fedora/RHEL or Debian/Ubuntu servers (the owner is root).
pub const INSTALL_TMUX: &str = "dnf -y install tmux || apt-get install -y tmux";

/// A program that ends sooner than this after starting didn't really run:
/// no re-attaching, no respawning (a bad command would loop forever).
pub const QUICK: Duration = Duration::from_secs(2);

/// One AI tool. `bin` is looked for with `command -v`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tool {
    pub id: &'static str,
    pub name: &'static str,
    pub bin: &'static str,
    pub install: Option<&'static str>,
}

/// In detection order: the first one found is the default.
pub const TOOLS: [Tool; 6] = [
    Tool { id: "claude", name: "Claude Code", bin: "claude", install: Some(INSTALL_CLAUDE) },
    Tool { id: "codex", name: "Codex", bin: "codex", install: Some(INSTALL_CODEX) },
    Tool { id: "gemini", name: "Gemini CLI", bin: "gemini", install: Some(INSTALL_GEMINI) },
    Tool { id: "aider", name: "Aider", bin: "aider", install: Some(INSTALL_AIDER) },
    Tool { id: "opencode", name: "opencode", bin: "opencode", install: Some(INSTALL_OPENCODE) },
    Tool { id: "ollama", name: "Ollama", bin: "ollama", install: Some(INSTALL_OLLAMA) },
];

/// How long after the terminal last changed the minimized bead keeps pulsing.
pub const ACTIVE_FOR: Duration = Duration::from_secs(2);

pub fn active(last_change: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_change) < ACTIVE_FOR
}

pub fn tool(id: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.id == id)
}

/// What a project runs in its AI panel (saved in `projects.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiChoice {
    /// One of [`TOOLS`], by id.
    Tool(String),
    /// `ollama run <model>`.
    Ollama { model: String },
    /// Any command the owner typed.
    Other { command: String },
}

/// The name shown in the panel header and in messages.
pub fn choice_name(c: &AiChoice) -> String {
    match c {
        AiChoice::Tool(id) => tool(id).map_or_else(|| id.clone(), |t| t.name.to_string()),
        AiChoice::Ollama { model } => format!("Ollama · {model}"),
        AiChoice::Other { command } => command.split_whitespace().next().unwrap_or("Other").to_string(),
    }
}

/// The install command for a choice: a tool from the list (and Ollama, for an
/// Ollama model) has one; a typed command doesn't.
pub fn install_for(c: &AiChoice) -> Option<&'static str> {
    match c {
        AiChoice::Tool(id) => tool(id).and_then(|t| t.install),
        AiChoice::Ollama { .. } => tool("ollama").and_then(|t| t.install),
        AiChoice::Other { .. } => None,
    }
}

/// "<name> isn't on this server" / "… this computer".
pub fn missing_text(name: &str, server: bool) -> String {
    format!("{name} isn't on {}", if server { "this server" } else { "this computer" })
}

/// The server's tmux session for this project.
pub fn session(loc: &Location) -> String {
    format!("safyre-ai-{}", loc.id())
}

/// The shell line that starts a choice.
fn line(c: &AiChoice) -> String {
    match c {
        AiChoice::Tool(id) => tool(id).map_or_else(|| sh(id), |t| t.bin.to_string()),
        AiChoice::Ollama { model } => format!("ollama run {}", sh(model)),
        AiChoice::Other { command } => command.clone(),
    }
}

/// What the panel runs. Local: the tool itself (started in the project
/// folder; Other… goes through `sh -c`). Server: `ssh -t host 'cd <dir> &&
/// PATH="$PATH:$HOME/.local/bin" tmux new -A -s safyre-ai-<id> '<line>' \;
/// set-option status off'` (the installers' folder on PATH; no tmux status
/// bar in this session; the tool's line is one quoted word for tmux) over the
/// shared connection (`conn`; made for the host when None).
pub fn argv(choice: &AiChoice, loc: &Location, conn: Option<&Conn>) -> Vec<String> {
    argv_in(choice, loc, conn, &local_dirs())
}

/// [`argv`] with the folders to look in here given (tests pass their own).
pub fn argv_in(choice: &AiChoice, loc: &Location, conn: Option<&Conn>, dirs: &[PathBuf]) -> Vec<String> {
    match loc {
        Location::Local(_) => match choice {
            AiChoice::Tool(id) => vec![local_program(tool(id).map_or(id.as_str(), |t| t.bin), dirs)],
            AiChoice::Ollama { model } => vec![local_program("ollama", dirs), "run".into(), model.clone()],
            // a shell with the installers' folder on PATH
            AiChoice::Other { command } => {
                vec!["sh".into(), "-c".into(), format!("PATH=\"$PATH:$HOME/.local/bin\"; export PATH; {command}")]
            }
        },
        Location::Remote { host, path } => {
            // `\;` reaches tmux as `;` (its command separator), not the shell
            let cmd = format!(
                "cd {} && {LOCAL_BIN} tmux new -A -s {} {} \\; set-option status off",
                sh(path),
                session(loc),
                sh(&line(choice))
            );
            remote(host, conn, &cmd)
        }
    }
}

/// The install run: the tool's official installer, then the tool in the
/// project folder so the owner signs in there once. The installers put the
/// tool in ~/.local/bin, which a fresh PATH may not have yet.
pub fn install_argv(t: &Tool, loc: &Location, conn: Option<&Conn>) -> Vec<String> {
    let Some(install) = t.install else { return argv(&AiChoice::Tool(t.id.into()), loc, conn) };
    match loc {
        Location::Local(_) => {
            vec!["sh".into(), "-c".into(), format!("export PATH=\"$PATH:$HOME/.local/bin\"; {install} && {}", t.bin)]
        }
        Location::Remote { host, path } => remote(host, conn, &format!("{install} && cd {} && {LOCAL_BIN} {}", sh(path), t.bin)),
    }
}

/// Installs tmux on the server (in the panel, so the owner sees it work).
pub fn install_tmux_argv(host: &str, conn: Option<&Conn>) -> Vec<String> {
    remote(host, conn, INSTALL_TMUX)
}

/// Prints `alive` while this project's AI session runs on the server.
pub fn session_check_script(loc: &Location) -> String {
    // `=` matches the whole name, not a prefix
    format!("tmux has-session -t {} 2>/dev/null && echo alive || echo gone", sh(&format!("={}", session(loc))))
}

/// Ends this project's AI session on the server (switching tools).
pub fn kill_script(loc: &Location) -> String {
    format!("tmux kill-session -t {} 2>/dev/null; true", sh(&format!("={}", session(loc))))
}

fn remote(host: &str, conn: Option<&Conn>, cmd: &str) -> Vec<String> {
    match conn {
        Some(c) => c.interactive_argv(Some(cmd)),
        None => Conn::new(host).interactive_argv(Some(cmd)),
    }
}

/// Asked once per drop, where the project lives (a server's, or here by
/// `sh`): which tools are there, is tmux, and which Ollama models exist.
pub fn check_script() -> String {
    let bins: Vec<&str> = TOOLS.iter().map(|t| t.bin).chain(["tmux"]).collect();
    format!(
        "PATH=\"$PATH:$HOME/.local/bin\"; for c in {}; do if command -v \"$c\" >/dev/null 2>&1; then echo \"$c yes\"; else echo \"$c no\"; fi; done; \
         if command -v ollama >/dev/null 2>&1; then timeout 5 ollama list 2>/dev/null | tail -n +2 | awk 'NF {{ print \"model \" $1 }}'; fi",
        bins.join(" ")
    )
}

/// What the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Tool ids, in [`TOOLS`] order.
    pub tools: Vec<&'static str>,
    pub tmux: bool,
    pub ollama_models: Vec<String>,
}

pub fn parse_check(out: &str) -> Found {
    let has = |name: &str| out.lines().any(|l| l.trim() == format!("{name} yes"));
    Found {
        tools: TOOLS.iter().filter(|t| has(t.bin)).map(|t| t.id).collect(),
        tmux: has("tmux"),
        ollama_models: out.lines().filter_map(|l| l.trim().strip_prefix("model ")).map(|m| m.trim().to_string()).collect(),
    }
}

/// Where tools are looked for here: PATH, then ~/.local/bin (the official
/// installers' folder, which the app's own PATH may lack).
pub fn dirs_from(path: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = path.map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(h) = home {
        dirs.push(PathBuf::from(h).join(".local/bin"));
    }
    dirs
}

fn local_dirs() -> Vec<PathBuf> {
    dirs_from(std::env::var_os("PATH"), std::env::var_os("HOME"))
}

/// The full path of `bin` in the first of `dirs` that has it as a program.
pub fn find_in(bin: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    dirs.iter().map(|d| d.join(bin)).find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// What to start for `bin` here: its full path when found (so a tool only in
/// ~/.local/bin starts even if the app's PATH lacks it), else the bare name.
pub fn local_program(bin: &str, dirs: &[PathBuf]) -> String {
    find_in(bin, dirs).map_or_else(|| bin.to_string(), |p| p.to_string_lossy().into_owned())
}

/// Which of [`TOOLS`] are on this machine's PATH (or ~/.local/bin), without
/// running anything: decides at once whether a local project has an AI panel.
pub fn local_tools() -> Vec<&'static str> {
    let dirs = local_dirs();
    TOOLS.iter().filter(|t| find_in(t.bin, &dirs).is_some()).map(|t| t.id).collect()
}

/// Whether a drop has an AI panel before any server answered: a server
/// always asks (the panel hides itself when nothing is there and nothing was
/// chosen); here, a tool on PATH or a choice made earlier.
pub fn panel_wanted(server: bool, local: &[&str], choice: Option<&AiChoice>) -> bool {
    server || choice.is_some() || !local.is_empty()
}

/// The first tool found, in order (an Ollama default needs a model).
pub fn default_choice(f: &Found) -> Option<AiChoice> {
    TOOLS.iter().filter(|t| f.tools.contains(&t.id)).find_map(|t| {
        if t.id == "ollama" {
            f.ollama_models.first().map(|m| AiChoice::Ollama { model: m.clone() })
        } else {
            Some(AiChoice::Tool(t.id.into()))
        }
    })
}

/// What to do once the check answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Run(AiChoice),
    /// The chosen tool isn't there: say so, show the menu.
    Missing(AiChoice),
    /// Nothing chosen and nothing found.
    NoTool,
}

pub fn plan(choice: Option<&AiChoice>, f: &Found) -> Plan {
    match choice {
        None => default_choice(f).map_or(Plan::NoTool, Plan::Run),
        Some(c @ AiChoice::Tool(id)) if !f.tools.iter().any(|t| t == id) => Plan::Missing(c.clone()),
        Some(c @ AiChoice::Ollama { .. }) if !f.tools.contains(&"ollama") => Plan::Missing(c.clone()),
        Some(c) => Plan::Run(c.clone()),
    }
}

/// A server session needs tmux (it keeps the AI running through a blip).
pub fn need_tmux(server: bool, f: &Found) -> bool {
    server && !f.tmux
}

/// The AI's terminal ended with `status` (a wait status) after `ran`: attach
/// again only when ssh lost the server (255) and it had really been running.
/// Quitting, detaching, anything local, or ending at once stops the panel
/// until the owner starts it again.
pub fn reattach_after(remote: bool, status: i32, ran: Duration) -> bool {
    remote && term::exit_code(status) == Some(255) && ran >= QUICK
}

/// What the server still needs before the AI can run there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The chosen tool (menu shown; Install when it has a verified command).
    Tool,
    Tmux,
}

/// What the panel is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Not started yet (it starts when the panel first shows).
    Idle,
    /// Asking where the project lives what is there.
    Checking,
    Running,
    /// Something is needed first; a button (and the menu) offers it.
    Offer(Need),
    /// An install offered above runs in the panel.
    Installing,
    /// The install ended with an error (its output stays on screen).
    InstallFailed,
    /// The AI ended: "<name> has stopped — Start again".
    Stopped,
    /// The connection dropped: waiting for the server, then attaching again.
    Reconnecting,
    /// Nothing found and nothing chosen (the window hides the panel).
    NoTool,
}

/// The right-hand pane: an AI tool in a terminal.
#[derive(Clone)]
pub struct AiPanel {
    inner: Rc<Inner>,
}

struct Inner {
    root: gtk::Box,
    /// Header: the tool's name, opens the menu.
    tool_menu: gtk::MenuButton,
    /// The same menu, in the page that says the tool is missing.
    offer_menu: gtk::MenuButton,
    /// "−": shrink the panel to a bead.
    minimize: gtk::Button,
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
    /// What the owner picked for this project (None: the first found).
    choice: RefCell<Option<AiChoice>>,
    /// What the panel runs or named last (the pick, or the default).
    shown: RefCell<Option<AiChoice>>,
    found: RefCell<Option<Found>>,
    /// When the program started (a very short run isn't re-attached).
    started: Cell<Option<Instant>>,
    ended_quick: Cell<bool>,
    /// Bumped by every start, reattach and switch: an answer or timer from an
    /// older one is dropped, so two checks never both start the program.
    generation: Cell<u64>,
    /// Switching tools: start the new one once the old one has ended.
    switching: Cell<bool>,
    /// The owner picked a tool: remember it.
    on_choice: Box<dyn Fn(AiChoice)>,
    /// Nothing found, nothing chosen: no panel.
    on_none: Box<dyn Fn()>,
}

impl AiPanel {
    pub fn new(
        loc: &Location,
        conn: Option<Conn>,
        choice: Option<AiChoice>,
        on_choice: impl Fn(AiChoice) + 'static,
        on_none: impl Fn() + 'static,
    ) -> AiPanel {
        let term = term::new_terminal();
        let message = gtk::Label::new(None);
        message.set_wrap(true);
        message.set_justify(gtk::Justification::Center);
        message.set_max_width_chars(34);
        let action = gtk::Button::new();
        action.add_css_class("bead");
        action.set_halign(gtk::Align::Center);
        let offer_menu = gtk::MenuButton::new();
        offer_menu.set_label("Choose another tool");
        offer_menu.add_css_class("bead");
        offer_menu.set_halign(gtk::Align::Center);
        let offer = gtk::Box::new(gtk::Orientation::Vertical, 12);
        offer.add_css_class("ai-offer");
        offer.set_valign(gtk::Align::Center);
        offer.append(&message);
        offer.append(&action);
        offer.append(&offer_menu);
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
        row.add_css_class("ai-row");
        row.append(&row_label);
        row.append(&again);
        row.set_visible(false);
        // the header: the tool's name (a menu), and − to shrink the panel
        let tool_menu = gtk::MenuButton::new();
        tool_menu.set_label("AI");
        tool_menu.add_css_class("bead");
        tool_menu.set_tooltip_text(Some("Choose which AI tool to use"));
        let minimize = gtk::Button::with_label("−");
        minimize.add_css_class("bead");
        minimize.set_tooltip_text(Some("Make the AI panel small"));
        minimize.update_property(&[gtk::accessible::Property::Label("Make the AI panel small")]);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        head.add_css_class("ai-head");
        head.append(&tool_menu);
        head.append(&spacer);
        head.append(&minimize);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&head);
        root.append(&stack);
        root.append(&row);
        let cwd = match loc {
            Location::Local(p) => Some(p.clone()),
            Location::Remote { .. } => None,
        };
        let me = AiPanel {
            inner: Rc::new(Inner {
                root,
                tool_menu,
                offer_menu,
                minimize,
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
                shown: RefCell::new(choice.clone()),
                choice: RefCell::new(choice),
                found: RefCell::new(None),
                started: Cell::new(None),
                ended_quick: Cell::new(false),
                switching: Cell::new(false),
                generation: Cell::new(0),
                on_choice: Box::new(on_choice),
                on_none: Box::new(on_none),
            }),
        };
        me.wire();
        me.refresh();
        me
    }

    pub fn widget(&self) -> gtk::Widget {
        self.inner.root.clone().upcast()
    }

    pub fn terminal(&self) -> vte4::Terminal {
        self.inner.term.clone()
    }

    /// The header's − button.
    pub fn minimize_button(&self) -> gtk::Button {
        self.inner.minimize.clone()
    }

    /// Call `f` whenever the terminal's text changes (the program printed).
    pub fn connect_output(&self, f: impl Fn() + 'static) {
        self.inner.term.connect_contents_changed(move |_| f());
    }

    pub fn mode(&self) -> Mode {
        self.inner.mode.get()
    }

    /// What this panel runs now (the pick, or the first tool found).
    pub fn shown_choice(&self) -> Option<AiChoice> {
        self.inner.shown.borrow().clone()
    }

    /// Keyboard to the AI (or to the button showing instead).
    pub fn focus(&self) {
        match self.mode() {
            Mode::Offer(_) => self.inner.action.grab_focus(),
            _ => self.inner.term.grab_focus(),
        };
    }

    /// The drop is closing: stop checking and starting, and end the
    /// terminal (on a server the AI carries on in its session).
    pub fn stop(&self) {
        self.inner.closed.set(true);
        self.inner.running.hang_up();
    }

    /// Start the AI: ask where the project lives what is there first.
    pub fn start(&self) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        let g = i.generation.get() + 1;
        i.generation.set(g);
        i.ended_quick.set(false);
        self.set_mode(Mode::Checking);
        let host = i.loc.host().map(str::to_string);
        let conn = host.as_ref().map(|h| i.conn.clone().unwrap_or_else(|| Conn::new(h)));
        let script = check_script();
        let me = Rc::downgrade(&self.inner);
        background(
            move || match conn {
                Some(c) => c.run(&script, None).map(|o| o.stdout),
                None => Ok(std::process::Command::new("sh").arg("-c").arg(&script).output().map(|o| o.stdout).unwrap_or_default()),
            },
            move |r| {
                let Some(inner) = me.upgrade() else { return };
                let p = AiPanel { inner };
                if p.inner.closed.get() || p.inner.generation.get() != g {
                    return;
                }
                match r {
                    Ok(out) => {
                        p.inner.failures.set(0);
                        p.found(parse_check(&String::from_utf8_lossy(&out)));
                    }
                    Err(e) => {
                        eprintln!("safyre-code: checking for AI tools on {}: {e}", host.as_deref().unwrap_or("here"));
                        p.after_error(&e, |p| p.start());
                    }
                }
            },
        );
    }

    /// The check's answer (also how tests show each state).
    pub fn found(&self, f: Found) {
        let i = &self.inner;
        *i.found.borrow_mut() = Some(f.clone());
        let pick = i.choice.borrow().clone();
        match plan(pick.as_ref(), &f) {
            Plan::NoTool => {
                *i.shown.borrow_mut() = None;
                self.set_mode(Mode::NoTool);
                (i.on_none)();
            }
            Plan::Missing(c) => {
                *i.shown.borrow_mut() = Some(c);
                self.set_mode(Mode::Offer(Need::Tool));
            }
            Plan::Run(c) => {
                *i.shown.borrow_mut() = Some(c.clone());
                if need_tmux(i.loc.host().is_some(), &f) {
                    self.set_mode(Mode::Offer(Need::Tmux));
                } else {
                    self.run(argv(&c, &i.loc, i.conn.as_ref()), Mode::Running);
                }
            }
        }
        self.refresh();
    }

    /// Start now if not started yet. For a panel that opens as a bead: it
    /// never maps, but the AI keeps running while minimized.
    pub fn start_if_idle(&self) {
        if self.inner.mode.get() == Mode::Idle {
            self.start();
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
                AiPanel { inner }.start();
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
                    AiPanel { inner }.exited(status);
                }
            });
        });
        let me = Rc::downgrade(&self.inner);
        i.again.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade() {
                let p = AiPanel { inner };
                p.start();
                p.focus();
            }
        });
        let me = Rc::downgrade(&self.inner);
        i.action.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade() {
                AiPanel { inner }.action_clicked();
            }
        });
        // the menu's actions
        let group = gio::SimpleActionGroup::new();
        let pick = gio::SimpleAction::new("pick", Some(glib::VariantTy::STRING));
        let me = Rc::downgrade(&self.inner);
        pick.connect_activate(move |_, v| {
            if let (Some(inner), Some(id)) = (me.upgrade(), v.and_then(|v| v.get::<String>())) {
                AiPanel { inner }.switch(AiChoice::Tool(id));
            }
        });
        let model = gio::SimpleAction::new("ollama", Some(glib::VariantTy::STRING));
        let me = Rc::downgrade(&self.inner);
        model.connect_activate(move |_, v| {
            if let (Some(inner), Some(model)) = (me.upgrade(), v.and_then(|v| v.get::<String>())) {
                AiPanel { inner }.switch(AiChoice::Ollama { model });
            }
        });
        let other = gio::SimpleAction::new("other", None);
        let me = Rc::downgrade(&self.inner);
        other.connect_activate(move |_, _| {
            if let Some(inner) = me.upgrade() {
                AiPanel { inner }.ask_other();
            }
        });
        group.add_action(&pick);
        group.add_action(&model);
        group.add_action(&other);
        i.root.insert_action_group("ai", Some(&group));
    }

    /// The big button: install the missing tool (after showing the command)
    /// or the helper (tmux) the server needs.
    fn action_clicked(&self) {
        let i = &self.inner;
        let (loc, conn) = (&i.loc, i.conn.as_ref());
        match (self.mode(), i.loc.host()) {
            (Mode::Offer(Need::Tool), _) => {
                let shown = i.shown.borrow().clone();
                let id = match shown {
                    Some(AiChoice::Tool(id)) => id,
                    Some(AiChoice::Ollama { .. }) => "ollama".to_string(),
                    _ => return,
                };
                let Some(parent) = i.root.root().and_downcast::<gtk::Window>() else { return };
                let Some(t) = tool(&id) else { return };
                let Some(install) = t.install else { return };
                let place = if loc.host().is_some() { "on this server" } else { "on this computer" };
                let me = Rc::downgrade(&self.inner);
                crate::dialog::ask(
                    &parent,
                    &format!("Install {} {place}?", t.name),
                    &format!("This will run:\n{install}"),
                    &["Not now", "Install"],
                    false,
                    move |c| {
                        let (Some(inner), Some(1)) = (me.upgrade(), c) else { return };
                        let p = AiPanel { inner };
                        let argv = install_argv(t, &p.inner.loc, p.inner.conn.as_ref());
                        p.run(argv, Mode::Installing);
                        p.focus();
                    },
                );
            }
            (Mode::Offer(Need::Tmux), Some(h)) => {
                self.run(install_tmux_argv(h, conn), Mode::Installing);
                self.focus();
            }
            _ => {}
        }
    }

    fn ask_other(&self) {
        let Some(parent) = self.inner.root.root().and_downcast::<gtk::Window>() else { return };
        let me = Rc::downgrade(&self.inner);
        crate::dialog::ask_text(
            &parent,
            "Command to run",
            "Type the command that starts your AI tool, as you would in a terminal.",
            "",
            "Use it",
            move |c| {
                if let (Some(inner), Some(command)) = (me.upgrade(), c) {
                    AiPanel { inner }.switch(AiChoice::Other { command });
                }
            },
        );
    }

    /// The owner picked a tool: remember it, end the old one (on a server
    /// its tmux session too) and start the new one.
    pub fn switch(&self, c: AiChoice) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        // a check or reattach still in flight is stale now
        i.generation.set(i.generation.get() + 1);
        *i.choice.borrow_mut() = Some(c.clone());
        *i.shown.borrow_mut() = Some(c.clone());
        (i.on_choice)(c);
        self.refresh();
        if !i.running.is_running() {
            self.start();
            self.focus();
            return;
        }
        i.switching.set(true);
        let end = {
            let running = i.running.clone();
            move || running.hang_up()
        };
        match i.loc.host().map(str::to_string) {
            Some(host) => {
                let conn = i.conn.clone().unwrap_or_else(|| Conn::new(&host));
                let script = kill_script(&i.loc);
                background(move || conn.run(&script, None), move |_| end());
            }
            None => end(),
        }
        // the old one should end within a moment; start anyway if it doesn't
        let me = Rc::downgrade(&self.inner);
        glib::timeout_add_local_once(Duration::from_secs(4), move || {
            if let Some(inner) = me.upgrade()
                && inner.switching.replace(false)
            {
                AiPanel { inner }.start();
            }
        });
    }

    /// Run `argv` in the panel's terminal (a fresh screen).
    fn run(&self, argv: Vec<String>, mode: Mode) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        i.term.reset(true, true);
        i.ended_quick.set(false);
        i.started.set(Some(Instant::now()));
        self.set_mode(mode);
        let me = Rc::downgrade(&self.inner);
        term::spawn_with(&i.term, argv, i.cwd.as_deref(), move |r| {
            let Some(inner) = me.upgrade() else { return };
            match r {
                Ok(pid) => inner.running.set(Some(pid)),
                Err(_) => {
                    inner.ended_quick.set(false);
                    AiPanel { inner }.set_mode(Mode::Stopped);
                }
            }
        });
    }

    fn exited(&self, status: i32) {
        let i = &self.inner;
        if i.closed.get() {
            return;
        }
        // the old tool ended because the owner picked another
        if i.switching.replace(false) {
            self.start();
            self.focus();
            return;
        }
        let ran = i.started.get().map_or(Duration::MAX, |t| t.elapsed());
        match self.mode() {
            Mode::Installing if term::exit_code(status) == Some(0) => self.start(),
            Mode::Installing => self.set_mode(Mode::InstallFailed),
            Mode::Running if reattach_after(i.loc.host().is_some(), status, ran) => self.reattach(),
            Mode::Running => {
                i.ended_quick.set(ran < QUICK);
                self.set_mode(Mode::Stopped);
            }
            _ => {}
        }
    }

    /// The connection dropped under the AI: once the server answers, attach
    /// to its session again (or say it stopped, if the session is gone).
    fn reattach(&self) {
        let i = &self.inner;
        let Some(host) = i.loc.host().map(str::to_string) else { return };
        let g = i.generation.get() + 1;
        i.generation.set(g);
        self.set_mode(Mode::Reconnecting);
        let conn = i.conn.clone().unwrap_or_else(|| Conn::new(&host));
        let script = session_check_script(&i.loc);
        let me = Rc::downgrade(&self.inner);
        background(
            move || conn.run(&script, None),
            move |r| {
                let Some(inner) = me.upgrade() else { return };
                let p = AiPanel { inner };
                if p.inner.closed.get() || p.inner.generation.get() != g {
                    return;
                }
                let shown = p.inner.shown.borrow().clone();
                match (r, shown) {
                    (Ok(out), Some(c)) if String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim() == "alive") => {
                        p.inner.failures.set(0);
                        p.run(argv(&c, &p.inner.loc, p.inner.conn.as_ref()), Mode::Running);
                    }
                    (Ok(_), _) => p.set_mode(Mode::Stopped),
                    (Err(e), _) => p.after_error(&e, |p| p.reattach()),
                }
            },
        );
    }

    /// A check failed. Can't reach the server: try `again` later on our own.
    /// Anything else (sign-in needed, the server's identity changed, the
    /// check itself failed) needs the owner: the window's sign-in offer, then
    /// "has stopped" with its start-again button.
    fn after_error(&self, e: &SshError, again: fn(&AiPanel)) {
        if *e == SshError::Down {
            self.retry_later(again);
        } else {
            self.set_mode(Mode::Stopped);
        }
    }

    /// Can't reach the server: show Reconnecting… and try `again` later.
    fn retry_later(&self, again: fn(&AiPanel)) {
        let i = &self.inner;
        let n = i.failures.get().saturating_add(1);
        i.failures.set(n);
        self.set_mode(Mode::Reconnecting);
        let me = Rc::downgrade(&self.inner);
        let wait = crate::watch::backoff(n);
        let g = i.generation.get();
        glib::timeout_add_local_once(wait, move || {
            if let Some(inner) = me.upgrade()
                && !inner.closed.get()
                && inner.generation.get() == g
            {
                again(&AiPanel { inner });
            }
        });
    }

    /// The header name and the menu (what was found where the project lives).
    fn refresh(&self) {
        let i = &self.inner;
        let name = i.shown.borrow().as_ref().map_or_else(|| "AI".to_string(), choice_name);
        i.tool_menu.set_label(&name);
        let menu = gio::Menu::new();
        let found = i.found.borrow();
        if let Some(f) = found.as_ref() {
            let tools = gio::Menu::new();
            for t in TOOLS.iter().filter(|t| t.id != "ollama" && f.tools.contains(&t.id)) {
                let item = gio::MenuItem::new(Some(t.name), None);
                item.set_action_and_target_value(Some("ai.pick"), Some(&t.id.to_variant()));
                tools.append_item(&item);
            }
            menu.append_section(None, &tools);
            if f.tools.contains(&"ollama") {
                let models = gio::Menu::new();
                for m in &f.ollama_models {
                    let item = gio::MenuItem::new(Some(m), None);
                    item.set_action_and_target_value(Some("ai.ollama"), Some(&m.to_variant()));
                    models.append_item(&item);
                }
                if f.ollama_models.is_empty() {
                    // no such action: shown greyed out
                    models.append(Some("No models yet"), Some("ai.none"));
                }
                let sub = gio::Menu::new();
                sub.append_submenu(Some("Ollama"), &models);
                menu.append_section(None, &sub);
            }
        }
        let other = gio::Menu::new();
        other.append(Some("Other…"), Some("ai.other"));
        menu.append_section(None, &other);
        i.tool_menu.set_menu_model(Some(&menu));
        i.offer_menu.set_menu_model(Some(&menu));
    }

    fn set_mode(&self, m: Mode) {
        let i = &self.inner;
        i.mode.set(m);
        let shown = i.shown.borrow().clone();
        let name = shown.as_ref().map_or_else(|| "AI".to_string(), choice_name);
        let server = i.loc.host().is_some();
        let (page, message, action, row): (&str, String, Option<String>, Option<(String, bool)>) = match m {
            Mode::Idle | Mode::Checking => ("offer", "Starting the AI…".into(), None, None),
            Mode::Running | Mode::Installing => ("term", String::new(), None, None),
            Mode::Offer(Need::Tool) => {
                let install = shown.as_ref().and_then(install_for).map(|_| match shown.as_ref() {
                    Some(AiChoice::Ollama { .. }) => "Install Ollama".to_string(),
                    _ => format!("Install {name}"),
                });
                ("offer", missing_text(&name, server), install, None)
            }
            Mode::Offer(Need::Tmux) => (
                "offer",
                "This server needs one small helper first. It keeps the AI running if the connection drops.".into(),
                Some("Install it on this server".into()),
                None,
            ),
            Mode::NoTool => ("offer", "No AI tool found.".into(), None, None),
            Mode::InstallFailed => ("term", String::new(), None, Some(("The install didn't finish".into(), true))),
            Mode::Stopped if i.ended_quick.get() => ("term", String::new(), None, Some((format!("{name} stopped right away"), true))),
            Mode::Stopped => ("term", String::new(), None, Some((format!("{name} has stopped"), true))),
            Mode::Reconnecting => ("term", String::new(), None, Some(("Reconnecting…".into(), false))),
        };
        i.stack.set_visible_child_name(page);
        i.message.set_text(&message);
        i.action.set_visible(action.is_some());
        i.action.set_label(action.as_deref().unwrap_or(""));
        i.offer_menu.set_visible(m == Mode::Offer(Need::Tool));
        i.row.set_visible(row.is_some());
        if let Some((text, button)) = row {
            i.row_label.set_text(&text);
            i.again.set_visible(button);
            i.again.set_label(if m == Mode::InstallFailed { "Try again" } else { "Start again" });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn active_window_two_seconds() {
        let t = Instant::now();
        assert!(active(t, t));
        assert!(active(t, t + Duration::from_millis(1999)));
        assert!(!active(t, t + Duration::from_secs(2)));
        // a clock that went backwards isn't activity
        assert!(active(t + Duration::from_secs(1), t));
    }

    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::Duration;

    fn found(tools: &[&'static str], tmux: bool, models: &[&str]) -> Found {
        Found { tools: tools.to_vec(), tmux, ollama_models: models.iter().map(|s| s.to_string()).collect() }
    }
    fn server() -> (Conn, Location) {
        (Conn::with_dir("vps", PathBuf::from("/run/u/sc")), Location::Remote { host: "vps".into(), path: "/srv/a b".into() })
    }
    fn exe(dir: &std::path::Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn default_is_first_found_in_order() {
        // the order is the list's, not the order they were found in
        let f = found(&["aider", "codex", "gemini"], true, &[]);
        assert_eq!(default_choice(&f), Some(AiChoice::Tool("codex".into())));
        let ids: Vec<_> = TOOLS.iter().map(|t| t.id).collect();
        assert_eq!(ids, ["claude", "codex", "gemini", "aider", "opencode", "ollama"]);
        // Ollama needs a model to run
        assert_eq!(default_choice(&found(&["ollama"], true, &["llama3:8b"])), Some(AiChoice::Ollama { model: "llama3:8b".into() }));
        assert_eq!(default_choice(&found(&["ollama"], true, &[])), None);
    }

    #[test]
    fn no_tools_no_panel() {
        let none = found(&[], true, &[]);
        assert_eq!(default_choice(&none), None);
        assert_eq!(plan(None, &none), Plan::NoTool);
        assert!(!panel_wanted(false, &[], None));
        assert!(panel_wanted(false, &["codex"], None));
        assert!(panel_wanted(false, &[], Some(&AiChoice::Other { command: "bash".into() })));
        // a server is asked, not guessed: the panel hides itself if it finds nothing
        assert!(panel_wanted(true, &[], None));
    }

    #[test]
    fn ollama_argv_uses_model() {
        let c = AiChoice::Ollama { model: "llama3:8b".into() };
        assert_eq!(argv_in(&c, &Location::Local("/p".into()), None, &[]), ["ollama", "run", "llama3:8b"]);
        let (conn, loc) = server();
        let cmd = argv(&c, &loc, Some(&conn)).pop().unwrap();
        let want = format!("tmux new -A -s safyre-ai-{} {} \\; set-option status off", loc.id(), sh("ollama run 'llama3:8b'"));
        assert!(cmd.ends_with(&want), "{cmd}");
        // a model name can't run anything
        let evil = AiChoice::Ollama { model: "x; rm -rf ~".into() };
        assert_eq!(argv_in(&evil, &Location::Local("/p".into()), None, &[]), ["ollama", "run", "x; rm -rf ~"]);
    }

    #[test]
    fn server_argv_uses_safyre_ai_session() {
        let conn = Conn::with_dir("vps", PathBuf::from("/run/u/sc"));
        let path = "/srv/it's a $(bot) `x`";
        let loc = Location::Remote { host: "vps".into(), path: path.into() };
        let id = loc.id();
        assert_eq!(session(&loc), format!("safyre-ai-{id}"));
        let choice = AiChoice::Tool("claude".into());
        let v = argv(&choice, &loc, Some(&conn));
        let cmd = format!(
            r#"cd '/srv/it'\''s a $(bot) `x`' && PATH="$PATH:$HOME/.local/bin" tmux new -A -s safyre-ai-{id} 'claude' \; set-option status off"#
        );
        assert_eq!(v, conn.interactive_argv(Some(&cmd)));
        assert_eq!(&v[..2], ["ssh", "-o"]);
        assert!(v.contains(&"-t".to_string()));
        // really lands in that folder, starts tmux there; nothing in the name runs
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("it's a $(bot) `x`");
        std::fs::create_dir(&dir).unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        exe(&bin, "tmux", "echo \"$(pwd -P)|$*|$PATH\"");
        let here = Location::Remote { host: "vps".into(), path: dir.to_string_lossy().into_owned() };
        let remote = argv(&choice, &here, Some(&conn)).pop().unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&remote)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", "/home/owner")
            .output()
            .unwrap();
        let real = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!(
                "{}|new -A -s safyre-ai-{} claude ; set-option status off|{}:/usr/bin:/bin:/home/owner/.local/bin",
                real.display(),
                here.id(),
                bin.display()
            )
        );
        // local: plain tool name, the folder is the terminal's working folder
        assert_eq!(argv_in(&AiChoice::Tool("codex".into()), &Location::Local("/home/x/p q".into()), None, &[]), ["codex"]);
    }

    #[test]
    fn other_command_quoted_on_server() {
        let (conn, _) = server();
        let command = "my-ai --flag 'it''s' $(whoami); echo `id`";
        let c = AiChoice::Other { command: command.into() };
        // tmux gets the whole command as ONE word; the shell there runs nothing of it
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        exe(&bin, "tmux", "n=0; for a in \"$@\"; do n=$((n+1)); echo \"$n=$a\"; done");
        let dir = tmp.path().join("w");
        std::fs::create_dir(&dir).unwrap();
        let here = Location::Remote { host: "vps".into(), path: dir.to_string_lossy().into_owned() };
        let remote = argv(&c, &here, Some(&conn)).pop().unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&remote)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        // new -A -s <name> <command> ; set-option status off
        assert!(text.lines().any(|l| l == format!("5={command}")), "{text}");
        assert!(text.lines().any(|l| l == "6=;"), "{text}");
        // here: the command goes to a shell as one word
        let local = argv(&c, &Location::Local("/p".into()), None);
        assert_eq!(local[..2], ["sh", "-c"]);
        assert!(local[2].ends_with(&format!("; {command}")), "{local:?}");
    }

    #[test]
    fn missing_choice_falls_back_to_menu() {
        let f = found(&["codex"], true, &[]);
        assert_eq!(plan(Some(&AiChoice::Tool("codex".into())), &f), Plan::Run(AiChoice::Tool("codex".into())));
        // chosen earlier, gone now: say so (with the menu), don't swap silently
        assert_eq!(plan(Some(&AiChoice::Tool("claude".into())), &f), Plan::Missing(AiChoice::Tool("claude".into())));
        assert_eq!(plan(Some(&AiChoice::Ollama { model: "m".into() }), &f), Plan::Missing(AiChoice::Ollama { model: "m".into() }));
        let o = AiChoice::Other { command: "bash".into() };
        assert_eq!(plan(Some(&o), &found(&[], false, &[])), Plan::Run(o));
        // nothing chosen: the first found
        assert_eq!(plan(None, &f), Plan::Run(AiChoice::Tool("codex".into())));
        // wording
        assert_eq!(missing_text("Claude Code", true), "Claude Code isn't on this server");
        assert_eq!(missing_text("Codex", false), "Codex isn't on this computer");
        // Install only where a verified command exists
        assert_eq!(install_for(&AiChoice::Tool("claude".into())), Some("curl -fsSL https://claude.ai/install.sh | bash"));
        assert!(TOOLS.iter().all(|t| t.install.is_some()));
        // a missing Ollama choice offers Ollama's own installer
        assert_eq!(install_for(&AiChoice::Ollama { model: "m".into() }), Some(INSTALL_OLLAMA));
        assert_eq!(install_for(&AiChoice::Other { command: "x".into() }), None);
    }

    #[test]
    fn local_tool_only_in_local_bin_still_starts() {
        // a tool only in ~/.local/bin (not on the app's PATH) is found AND started by its full path
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        exe(&home.join(".local/bin"), "codex", "");
        let empty = tmp.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        let dirs = dirs_from(Some(empty.clone().into_os_string()), Some(home.clone().into_os_string()));
        assert_eq!(dirs, [empty, home.join(".local/bin")]);
        let full = home.join(".local/bin/codex").to_string_lossy().into_owned();
        assert_eq!(argv_in(&AiChoice::Tool("codex".into()), &Location::Local("/p".into()), None, &dirs), std::slice::from_ref(&full));
        assert_eq!(local_program("codex", &dirs), full);
        // not installed anywhere: the bare name (the panel says it isn't there before this matters)
        assert_eq!(local_program("gemini", &dirs), "gemini");
        // a file that isn't a program doesn't count
        std::fs::write(home.join(".local/bin/aider"), "x").unwrap();
        assert!(find_in("aider", &dirs).is_none());
    }

    #[test]
    fn quick_exit_does_not_loop() {
        let lost = 255 << 8;
        let s = Duration::from_secs;
        assert!(reattach_after(true, lost, s(60)));
        // gone at once (a bad command, or no way in): stop and say so
        assert!(!reattach_after(true, lost, Duration::from_millis(1900)));
        assert!(!reattach_after(true, lost, s(0)));
        assert!(reattach_after(true, lost, Duration::from_millis(2000)));
        // quitting or detaching never attaches again; here nothing does
        assert!(!reattach_after(true, 0, s(60)));
        assert!(!reattach_after(true, 1 << 8, s(60)));
        assert!(!reattach_after(true, 1, s(60)));
        assert!(!reattach_after(false, lost, s(60)));
    }

    #[test]
    fn tmux_is_needed_only_on_a_server() {
        assert!(need_tmux(true, &found(&["codex"], false, &[])));
        assert!(!need_tmux(true, &found(&["codex"], true, &[])));
        assert!(!need_tmux(false, &found(&["codex"], false, &[])));
    }

    #[test]
    fn install_and_session_commands() {
        let (conn, loc) = server();
        let claude = tool("claude").unwrap();
        assert_eq!(
            install_argv(claude, &loc, Some(&conn)).pop().unwrap(),
            r#"curl -fsSL https://claude.ai/install.sh | bash && cd '/srv/a b' && PATH="$PATH:$HOME/.local/bin" claude"#
        );
        assert_eq!(install_tmux_argv("vps", Some(&conn)).pop().unwrap(), "dnf -y install tmux || apt-get install -y tmux");
        assert_eq!(
            session_check_script(&loc),
            format!("tmux has-session -t '=safyre-ai-{}' 2>/dev/null && echo alive || echo gone", loc.id())
        );
        assert_eq!(kill_script(&loc), format!("tmux kill-session -t '=safyre-ai-{}' 2>/dev/null; true", loc.id()));
        let local = install_argv(tool("gemini").unwrap(), &Location::Local("/p".into()), None);
        assert_eq!(local[..2], ["sh", "-c"]);
        assert!(local[2].ends_with("npm install -g @google/gemini-cli && gemini"), "{local:?}");
    }

    #[test]
    fn check_finds_tools_tmux_and_models() {
        let script = check_script();
        let tmp = tempfile::tempdir().unwrap();
        let no_home = tmp.path().join("empty-home").display().to_string();
        let run_in = |path: &str, home: &str| {
            let out = std::process::Command::new("/bin/sh").arg("-c").arg(&script).env("PATH", path).env("HOME", home).output().unwrap();
            parse_check(&String::from_utf8_lossy(&out.stdout))
        };
        let d = tmp.path().join("bin");
        std::fs::create_dir(&d).unwrap();
        exe(&d, "tmux", "");
        exe(&d, "aider", "");
        exe(&d, "codex", "");
        // only the helpers the script itself uses, so a real tool on this machine isn't found
        for h in ["tail", "awk", "timeout"] {
            let real = ["/usr/bin", "/bin"].iter().map(|b| PathBuf::from(b).join(h)).find(|p| p.exists()).unwrap();
            std::os::unix::fs::symlink(real, d.join(h)).unwrap();
        }
        let p = d.display().to_string();
        assert_eq!(run_in(&p, &no_home), found(&["codex", "aider"], true, &[]));
        // ollama: the models are the first column, the header line skipped
        exe(&d, "ollama", "printf 'NAME ID SIZE MODIFIED\\nllama3:8b abc 4 GB now\\nqwen2.5-coder:7b def 4 GB now\\n'");
        assert_eq!(run_in(&p, &no_home), found(&["codex", "aider", "ollama"], true, &["llama3:8b", "qwen2.5-coder:7b"]));
        // the official installers' folder counts even when PATH lacks it
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        exe(&home.join(".local/bin"), "claude", "");
        assert!(run_in(&p, &home.display().to_string()).tools.contains(&"claude"));
        // login noise around the answer doesn't confuse it
        assert_eq!(parse_check("Welcome!\nclaude yes\ntmux no\nmodel m1\n"), found(&["claude"], false, &["m1"]));
        assert_eq!(parse_check(""), found(&[], false, &[]));
    }
}
