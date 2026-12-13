//! One project drop: header (● name (host), ▶ Run, ⟳ Preview), then
//! files | editor tabs | Claude above the terminal, in `gtk::Paned`s whose
//! sizes and visibility are remembered per project. Undecorated: meniscus
//! draws the drop (as SafNet's `window.rs`).

use crate::claude::ClaudePanel;
use crate::editor::view::{CloseState, EditorTabs};
use crate::fs::ProjectFs;
use crate::jump::Jump;
use crate::keys::{self, Mods, Shortcut};
use crate::location::Location;
use crate::lsp::Lsp;
use crate::preview::PreviewButton;
use crate::projects::{Panes, Project, Store};
use crate::recovery::Recovery;
use crate::run::Run;
use crate::search::{SearchPanel, Shell};
use crate::ssh::Conn;
use crate::term::Terminals;
use crate::tree::{FileTree, under};
use crate::watch::{Status, Watcher};
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// Pane sizes and open tabs reach `projects.json` this long after a change.
const SAVE_AFTER: Duration = Duration::from_millis(800);

/// What every project window shares: the recent-projects list and the
/// recovery store.
#[derive(Clone)]
pub struct Shared {
    pub store: Rc<RefCell<Store>>,
    pub rec: Rc<Recovery>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Files = 0,
    Terminal = 1,
    Claude = 2,
}

// ---- pure helpers ----

/// The header line: "name" and, on a server, "(host)".
pub fn header_text(loc: &Location) -> (String, Option<String>) {
    (loc.display_name(), loc.host().map(|h| format!("({h})")))
}

/// Size of the end (right/bottom) pane of a `Paned` `total` px long, from its
/// handle position (the handle counts as part of the end pane).
pub fn end_size(total: i32, position: i32) -> i32 {
    (total - position).max(0)
}

/// Handle position that gives the end pane `size`, keeping 80 px for the start.
pub fn end_position(total: i32, size: i32) -> i32 {
    (total - size).clamp(80.min(total), total.max(0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseQuestion {
    /// Some text is neither saved nor backed up: closing loses it.
    WouldLose,
    /// Server edits not saved yet, but kept locally for next time.
    KeptForNextTime,
}

/// Whether closing needs to ask first (R15).
pub fn close_question(st: &CloseState, remote: bool) -> Option<CloseQuestion> {
    if !st.at_risk.is_empty() {
        Some(CloseQuestion::WouldLose)
    } else if remote && !st.kept.is_empty() {
        Some(CloseQuestion::KeptForNextTime)
    } else {
        None
    }
}

/// "a.js, b.py and 2 more"
pub fn file_list(paths: &[String]) -> String {
    let names: Vec<&str> = paths.iter().map(|p| p.rsplit('/').next().unwrap_or(p)).collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].to_string(),
        2 | 3 => format!("{} and {}", names[..names.len() - 1].join(", "), names[names.len() - 1]),
        n => format!("{} and {} more", names[..2].join(", "), n - 2),
    }
}

/// Which panes a project drop has, and which of them a key shows or hides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub panes: Vec<Pane>,
    pub toggles: Vec<Shortcut>,
}

impl Layout {
    pub fn has(&self, pane: Pane) -> bool {
        self.panes.contains(&pane)
    }
}

/// The drop's layout. No `claude` here: no Claude pane and no Super+L.
pub fn layout(claude: bool) -> Layout {
    let mut l = Layout { panes: vec![Pane::Files, Pane::Terminal], toggles: vec![Shortcut::ToggleFiles, Shortcut::ToggleTerminal] };
    if claude {
        l.panes.push(Pane::Claude);
        l.toggles.push(Shortcut::ToggleClaude);
    }
    l
}

// ---- the window ----

thread_local! {
    /// Open project windows: opening one again brings it forward.
    static OPEN: RefCell<Vec<ProjectWindow>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone)]
pub struct ProjectWindow {
    inner: Rc<Inner>,
}

struct Inner {
    window: gtk::ApplicationWindow,
    loc: Location,
    fs: Rc<dyn ProjectFs>,
    shared: Shared,
    tabs: EditorTabs,
    tree: FileTree,
    /// The files pane: the tree ("files") or find in project ("search").
    files_stack: gtk::Stack,
    search: SearchPanel,
    jump: Jump,
    terminals: Terminals,
    /// None when there is no `claude` here (no pane, no Super+L).
    claude: Option<ClaudePanel>,
    /// Language servers for the tabs (none installed: does nothing).
    lsp: Lsp,
    layout: Layout,
    slots: [gtk::Box; 3],
    /// files | rest, editor | Claude, top | terminal
    side: gtk::Paned,
    main: gtk::Paned,
    outer: gtk::Paned,
    run: gtk::Button,
    preview: gtk::Button,
    /// ▶ Run and ⟳ Preview behind those beads.
    runner: Run,
    previewer: PreviewButton,
    note: gtk::Label,
    /// Shown when a server needs signing in again and the sign-in drop was closed.
    sign_in: gtk::Button,
    /// Follows outside changes while the window is open.
    watcher: RefCell<Option<Watcher>>,
    panes: RefCell<Panes>,
    /// main / outer got their saved size once the window had a size.
    placed: [Cell<bool>; 2],
    /// The owner chose to close (or nothing needed asking).
    closing: Cell<bool>,
    save_timer: RefCell<Option<glib::SourceId>>,
    /// The close question, while it is showing.
    asking: glib::WeakRef<gtk::Window>,
}

impl ProjectWindow {
    /// The drop for an open project, if any.
    pub fn find(loc: &Location) -> Option<ProjectWindow> {
        OPEN.with(|o| o.borrow().iter().find(|w| w.inner.loc == *loc).cloned())
    }

    /// Open a project's drop. Restores its pane sizes and tabs, then offers
    /// recovered edits. Callers should try [`ProjectWindow::find`] first: for a
    /// project that is already open this returns that window as it is (`fs`
    /// and `shared` are then ignored) and the caller should `present` it.
    pub fn open(app: &gtk::Application, project: &Project, fs: Rc<dyn ProjectFs>, shared: Shared) -> ProjectWindow {
        if let Some(w) = ProjectWindow::find(&project.location) {
            return w;
        }
        let loc = project.location.clone();
        let root = match &loc {
            Location::Local(p) => p.to_string_lossy().into_owned(),
            Location::Remote { path, .. } => path.clone(),
        };
        let remote = loc.host().is_some();
        let tabs = EditorTabs::new(fs.clone(), shared.rec.clone(), loc.clone());
        let tree = FileTree::new(fs.clone(), tabs.clone(), &root, remote);

        // header
        let (name, host) = header_text(&loc);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("project-header");
        let dot = gtk::Label::new(Some("●"));
        dot.add_css_class("project-dot");
        let title = gtk::Label::new(Some(&name));
        title.add_css_class("project-name");
        header.append(&dot);
        header.append(&title);
        if let Some(h) = host {
            let l = gtk::Label::new(Some(&h));
            l.add_css_class("dim");
            header.append(&l);
        }
        let note = gtk::Label::new(None);
        note.add_css_class("dim");
        note.set_visible(false);
        note.set_xalign(0.0);
        header.append(&note);
        let sign_in = gtk::Button::with_label("Sign in…");
        sign_in.add_css_class("bead");
        sign_in.set_visible(false);
        header.append(&sign_in);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        header.append(&spacer);
        let run = gtk::Button::with_label("▶ Run");
        let preview = gtk::Button::with_label("⟳ Preview");
        for b in [&run, &preview] {
            b.add_css_class("bead");
            header.append(b);
        }
        let handle = gtk::WindowHandle::new();
        handle.set_child(Some(&header));

        // panes
        let slot = |class: &str| {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
            b.add_css_class("pane");
            b.add_css_class(class);
            b
        };
        let files = slot("files-pane");
        let shell = match &loc {
            Location::Local(_) => Shell::Local,
            Location::Remote { host, .. } => Shell::Remote(Conn::new(host)),
        };
        let search = SearchPanel::new(tabs.clone(), &root, shell.clone());
        let files_stack = gtk::Stack::new();
        files_stack.add_named(&tree.widget(), Some("files"));
        files_stack.add_named(&search.widget(), Some("search"));
        files_stack.set_visible_child_name("files");
        files.append(&files_stack);
        let editor = slot("editor-pane");
        let empty = gtk::Label::new(Some("No file open"));
        empty.add_css_class("placeholder");
        let editor_stack = gtk::Stack::new();
        editor_stack.add_named(&tabs.widget(), Some("tabs"));
        editor_stack.add_named(&empty, Some("empty"));
        editor_stack.set_visible_child_name("empty");
        editor.append(&editor_stack);
        // the pane lives as long as the drop: a safe parent for the popover
        let jump = Jump::new(&editor, tabs.clone(), &root, shell);
        let layout = layout(crate::claude::local_available());
        let conn = loc.host().map(Conn::new);
        let terminals = Terminals::new(&loc, conn.clone());
        let lsp = Lsp::new(&loc, conn.clone(), &root, &tabs);
        let terminal = slot("terminal-pane");
        terminal.append(&terminals.widget());
        let claude = slot("claude-pane");
        let runner = Run::new(&run, &loc, conn.clone(), fs.clone(), &root, shared.store.clone(), terminals.clone());
        let previewer = PreviewButton::new(&preview, &loc, conn.clone(), fs.clone(), &root, runner.clone(), &tabs);
        let panel = layout.has(Pane::Claude).then(|| ClaudePanel::new(&loc, conn));
        let main = paned(gtk::Orientation::Horizontal, &editor, &claude);
        match &panel {
            Some(p) => claude.append(&p.widget()),
            // no Claude here: the editor has the whole width
            None => main.set_end_child(None::<&gtk::Widget>),
        }
        let side = paned(gtk::Orientation::Horizontal, &files, &main);
        side.set_resize_start_child(false);
        side.set_resize_end_child(true);
        let outer = paned(gtk::Orientation::Vertical, &side, &terminal);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&handle);
        body.append(&outer);

        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title(format!("{name} — Safyre Code"))
            .default_width(1200)
            .default_height(780)
            // meniscus draws the drop: no title strip.
            .decorated(false)
            .child(&body)
            .build();
        crate::style::adopt(&window);

        let me = ProjectWindow {
            inner: Rc::new(Inner {
                window,
                loc: loc.clone(),
                fs,
                shared: shared.clone(),
                tabs: tabs.clone(),
                tree,
                files_stack,
                search,
                jump,
                terminals,
                claude: panel,
                lsp,
                layout,
                slots: [files, terminal, claude],
                side,
                main,
                outer,
                run,
                preview,
                runner,
                previewer,
                note,
                sign_in,
                watcher: RefCell::new(None),
                panes: RefCell::new(project.panes.clone()),
                placed: [Cell::new(false), Cell::new(false)],
                closing: Cell::new(false),
                save_timer: RefCell::new(None),
                asking: glib::WeakRef::new(),
            }),
        };
        {
            let mut store = shared.store.borrow_mut();
            store.touch(&loc);
            if let Err(e) = store.save() {
                eprintln!("safyre-code: saving the project list: {e:#}");
            }
        }
        me.inner.side.set_position(project.panes.files);
        me.show_panes();
        me.wire(&editor_stack);
        me.restore_tabs(project, &root);
        me.watch(app, &root);
        // ▶ Run shows the terminal pane; a server Run still going is shown again
        let w = Rc::downgrade(&me.inner);
        me.inner.runner.on_show_pane(move || {
            if let Some(inner) = w.upgrade()
                && !inner.panes.borrow().shown[Pane::Terminal as usize]
            {
                ProjectWindow { inner }.toggle(Pane::Terminal);
            }
        });
        if remote {
            me.inner.runner.reopen();
        }
        OPEN.with(|o| o.borrow_mut().push(me.clone()));
        me
    }

    pub fn present(&self) {
        self.inner.window.present();
    }

    /// Close as the owner would (asks first if text would be left unsaved).
    pub fn close(&self) {
        self.inner.window.close();
    }

    pub fn window(&self) -> gtk::ApplicationWindow {
        self.inner.window.clone()
    }
    pub fn location(&self) -> &Location {
        &self.inner.loc
    }
    pub fn fs(&self) -> Rc<dyn ProjectFs> {
        self.inner.fs.clone()
    }
    pub fn tabs(&self) -> EditorTabs {
        self.inner.tabs.clone()
    }
    pub fn tree(&self) -> FileTree {
        self.inner.tree.clone()
    }
    pub fn run_button(&self) -> gtk::Button {
        self.inner.run.clone()
    }
    pub fn preview_button(&self) -> gtk::Button {
        self.inner.preview.clone()
    }
    pub fn runner(&self) -> Run {
        self.inner.runner.clone()
    }
    pub fn previewer(&self) -> PreviewButton {
        self.inner.previewer.clone()
    }
    /// The files pane (holds the tree or find in project).
    pub fn files_pane(&self) -> gtk::Box {
        self.inner.slots[Pane::Files as usize].clone()
    }

    /// Find in project (in the files pane).
    pub fn search(&self) -> SearchPanel {
        self.inner.search.clone()
    }

    /// Ctrl/Super+P's file jump.
    pub fn jump(&self) -> Jump {
        self.inner.jump.clone()
    }

    /// Whether the files pane shows find in project rather than the tree.
    pub fn searching(&self) -> bool {
        self.inner.files_stack.visible_child_name().as_deref() == Some("search")
    }

    /// Ctrl/Super+Shift+F: find in project in the files pane (shown if
    /// hidden), starting from the editor's one-line selection. Pressed again
    /// while typing there: back to the files.
    pub fn project_search(&self) {
        let i = &self.inner;
        let focus_in = GtkWindowExt::focus(&i.window).is_some_and(|f| f.is_ancestor(&i.search.widget()));
        if self.searching() && focus_in && self.shown(Pane::Files) {
            self.show_files();
            return;
        }
        if !self.shown(Pane::Files) {
            self.toggle(Pane::Files);
        }
        i.files_stack.set_visible_child_name("search");
        let picked = i.tabs.active_view().and_then(|v| {
            let b = v.buffer();
            let (s, e) = b.selection_bounds()?;
            (s.line() == e.line()).then(|| b.text(&s, &e, false).to_string())
        });
        i.search.focus(picked.as_deref());
    }

    /// Back from find in project to the file tree.
    pub fn show_files(&self) {
        self.inner.files_stack.set_visible_child_name("files");
        if let Some(v) = self.inner.tabs.active_view() {
            v.grab_focus();
        }
    }

    /// The bottom pane's terminal tabs.
    pub fn terminals(&self) -> Terminals {
        self.inner.terminals.clone()
    }

    /// The Claude panel (None when there is no `claude` here).
    pub fn claude(&self) -> Option<ClaudePanel> {
        self.inner.claude.clone()
    }

    /// Language servers for this drop's tabs.
    pub fn lsp(&self) -> Lsp {
        self.inner.lsp.clone()
    }

    pub fn layout(&self) -> &Layout {
        &self.inner.layout
    }

    /// A short note in the header, e.g. "Reconnecting…" (None hides it).
    pub fn set_note(&self, text: Option<&str>) {
        self.inner.note.set_visible(text.is_some());
        self.inner.note.set_text(text.unwrap_or(""));
    }

    /// The header note showing now, if any.
    pub fn note(&self) -> Option<String> {
        self.inner.note.is_visible().then(|| self.inner.note.text().to_string())
    }

    pub fn shown(&self, pane: Pane) -> bool {
        self.inner.panes.borrow().shown[pane as usize]
    }

    pub fn toggle(&self, pane: Pane) {
        if !self.inner.layout.has(pane) {
            return;
        }
        let show = !self.shown(pane);
        self.inner.panes.borrow_mut().shown[pane as usize] = show;
        let slot = &self.inner.slots[pane as usize];
        let had_focus = GtkWindowExt::focus(&self.inner.window).is_some_and(|f| f.is_ancestor(slot));
        self.show_panes();
        if show {
            // a terminal or Claude shown by key gets the keyboard
            match pane {
                Pane::Terminal => self.inner.terminals.focus(),
                Pane::Claude => self.inner.claude.iter().for_each(ClaudePanel::focus),
                Pane::Files => {}
            }
        } else if had_focus && let Some(v) = self.inner.tabs.active_view() {
            // hiding the pane that has the keyboard hands it to the editor
            v.grab_focus();
        }
        self.save_soon();
    }

    /// Set a pane's size in pixels (width; height for the terminal).
    pub fn set_pane_size(&self, pane: Pane, px: i32) {
        let i = &self.inner;
        match pane {
            Pane::Files => i.side.set_position(px),
            Pane::Claude => i.main.set_position(end_position(length(&i.main), px)),
            Pane::Terminal => i.outer.set_position(end_position(length(&i.outer), px)),
        }
    }

    /// A key press anywhere in the drop. True when it was an app shortcut.
    pub fn key(&self, key: &str, mods: Mods) -> bool {
        let focus = GtkWindowExt::focus(&self.inner.window);
        let in_terminal = focus.is_some_and(|f| {
            f.is_ancestor(&self.inner.slots[Pane::Terminal as usize]) || f.is_ancestor(&self.inner.slots[Pane::Claude as usize])
        });
        if let Some(e) = keys::text_edit(key, mods) {
            if !in_terminal {
                self.inner.tabs.edit_text(e);
                return true;
            }
            // Super+C / Super+V / Super+A in a terminal (Ctrl stays the terminal's)
            if crate::term::text_edit(GtkWindowExt::focus(&self.inner.window), e) {
                return true;
            }
        }
        match keys::route(in_terminal, key, mods) {
            // a pane this drop doesn't have (no Claude here): the key isn't ours
            Some(s @ (Shortcut::ToggleFiles | Shortcut::ToggleTerminal | Shortcut::ToggleClaude))
                if !self.inner.layout.toggles.contains(&s) =>
            {
                return false;
            }
            Some(Shortcut::ToggleFiles) => self.toggle(Pane::Files),
            Some(Shortcut::ToggleTerminal) => self.toggle(Pane::Terminal),
            Some(Shortcut::ToggleClaude) => self.toggle(Pane::Claude),
            Some(Shortcut::FileJump) => self.inner.jump.toggle(),
            Some(Shortcut::ProjectSearch) => self.project_search(),
            None => return false,
            Some(s) => return self.inner.tabs.act(s),
        }
        true
    }

    // ---- inside ----

    /// Follow outside changes: monitors here, polling on a server.
    fn watch(&self, app: &gtk::Application, root: &str) {
        let i = &self.inner;
        let w = match &i.loc {
            Location::Local(_) => Watcher::local(root, i.fs.clone(), i.tabs.clone(), i.tree.clone()),
            Location::Remote { host, .. } => {
                let me = Rc::downgrade(&self.inner);
                let conn = Conn::new(host);
                let host = host.clone();
                let on_status = move |s: Status| {
                    let Some(inner) = me.upgrade() else { return };
                    let w = ProjectWindow { inner };
                    match s {
                        Status::Fine => w.set_note(None),
                        Status::Reconnecting => w.set_note(Some("Reconnecting…")),
                        Status::SignedOut => w.set_note(Some(&format!("Not connected to {host}"))),
                    }
                    w.inner.sign_in.set_visible(s == Status::SignedOut);
                };
                Watcher::remote(app, conn, root, i.fs.clone(), i.tabs.clone(), i.tree.clone(), on_status)
            }
        };
        *i.watcher.borrow_mut() = Some(w);
        let me = Rc::downgrade(&self.inner);
        i.sign_in.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade()
                && let Some(w) = inner.watcher.borrow().as_ref()
            {
                w.sign_in();
            }
        });
    }

    /// Whether the window follows outside changes by polling (servers, huge
    /// local projects) rather than file monitors. None once closed.
    pub fn watch_polling(&self) -> Option<bool> {
        self.inner.watcher.borrow().as_ref().map(Watcher::polling)
    }

    /// The drop is going: stop following changes, end the terminals, Run
    /// (here; a server's keeps going), the preview, Claude and the language
    /// servers.
    fn stop_watching(&self) {
        if let Some(w) = self.inner.watcher.borrow_mut().take() {
            w.stop();
        }
        self.inner.terminals.stop();
        self.inner.runner.close();
        self.inner.previewer.stop();
        if let Some(c) = &self.inner.claude {
            c.stop();
        }
        self.inner.lsp.stop();
    }

    fn show_panes(&self) {
        let i = &self.inner;
        let shown = i.panes.borrow().shown;
        for (n, (slot, pane)) in i.slots.iter().zip([Pane::Files, Pane::Terminal, Pane::Claude]).enumerate() {
            slot.set_visible(shown[n] && i.layout.has(pane));
        }
    }

    fn wire(&self, editor_stack: &gtk::Stack) {
        let i = &self.inner;
        let me = Rc::downgrade(&self.inner);
        i.search.connect_back(move || {
            if let Some(inner) = me.upgrade() {
                ProjectWindow { inner }.show_files();
            }
        });
        // pane sizes: the end panes get their size once the window has one
        for (n, p) in [i.main.clone(), i.outer.clone()].into_iter().enumerate() {
            let me = Rc::downgrade(&self.inner);
            p.connect_max_position_notify(move |p| {
                let Some(inner) = me.upgrade() else { return };
                // max-position starts at i32::MAX: wait for a real size
                let total = length(p);
                if !inner.placed[n].get() && total > 0 && p.max_position() < i32::MAX {
                    inner.placed[n].set(true);
                    let size = if n == 0 { inner.panes.borrow().claude } else { inner.panes.borrow().terminal };
                    p.set_position(end_position(total, size));
                }
            });
        }
        for p in [&i.side, &i.main, &i.outer] {
            let me = Rc::downgrade(&self.inner);
            p.connect_position_notify(move |_| {
                if let Some(inner) = me.upgrade() {
                    ProjectWindow { inner }.note_sizes();
                }
            });
        }
        // open tabs are remembered as they change; the editor shows a hint when empty
        let nb = i.tabs.widget().downcast::<gtk::Notebook>().expect("tabs are a notebook");
        let update = {
            let (me, stack) = (Rc::downgrade(&self.inner), editor_stack.clone());
            move |nb: &gtk::Notebook| {
                stack.set_visible_child_name(if nb.n_pages() > 0 { "tabs" } else { "empty" });
                if let Some(inner) = me.upgrade() {
                    ProjectWindow { inner }.save_soon();
                }
            }
        };
        let u = update.clone();
        nb.connect_page_added(move |nb, _, _| u(nb));
        nb.connect_page_removed(move |nb, _, _| update(nb));

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = Rc::downgrade(&self.inner);
        keys.connect_key_pressed(move |_, key, _, state| {
            let (Some(inner), Some(name)) = (me.upgrade(), key.name()) else { return glib::Propagation::Proceed };
            if (ProjectWindow { inner }).key(&name, Mods::from_gdk(state)) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        i.window.add_controller(keys);

        // autosave on focus loss; local trees catch up when the drop comes back
        let me = Rc::downgrade(&self.inner);
        i.window.connect_is_active_notify(move |w| {
            let Some(inner) = me.upgrade() else { return };
            if !w.is_active() {
                inner.tabs.flush();
            } else if inner.loc.host().is_none() {
                inner.tree.refresh();
            }
        });
        let me = Rc::downgrade(&self.inner);
        i.window.connect_close_request(move |_| {
            let Some(inner) = me.upgrade() else { return glib::Propagation::Proceed };
            let r = ProjectWindow { inner: inner.clone() }.close_request();
            if matches!(r, glib::Propagation::Proceed) {
                // The registry holds the window, so `destroy` alone never comes:
                // leave it now, or opening the project again finds a dead window.
                OPEN.with(|o| o.borrow_mut().retain(|w| !Rc::ptr_eq(&w.inner, &inner)));
                ProjectWindow { inner }.stop_watching();
            }
            r
        });
        let me = Rc::downgrade(&self.inner);
        i.window.connect_destroy(move |_| {
            if let Some(inner) = me.upgrade() {
                OPEN.with(|o| o.borrow_mut().retain(|w| !Rc::ptr_eq(&w.inner, &inner)));
                ProjectWindow { inner }.stop_watching();
            }
        });
    }

    /// Opening: the tabs that were open, then edits kept from last time.
    fn restore_tabs(&self, project: &Project, root: &str) {
        let tabs = &self.inner.tabs;
        for p in project.open_tabs.iter().filter(|p| under(p, root)) {
            if let Err(e) = tabs.open(p) {
                eprintln!("safyre-code: reopening {p}: {e:#}");
            }
        }
        for (p, text) in self.inner.shared.rec.list(&self.inner.loc) {
            if under(&p, root)
                && let Err(e) = tabs.open_recovered(&p, text)
            {
                // the copy stays in the recovery store
                eprintln!("safyre-code: recovered edit for {p} not shown: {e:#}");
            }
        }
    }

    /// A handle moved: remember sizes of panes that are showing.
    fn note_sizes(&self) {
        let i = &self.inner;
        if i.closing.get() {
            return;
        }
        let shown = |p: Pane| i.slots[p as usize].is_visible();
        let mut panes = i.panes.borrow_mut();
        if shown(Pane::Files) && i.side.position() > 0 {
            panes.files = i.side.position();
        }
        if i.placed[0].get() && shown(Pane::Claude) && length(&i.main) > 0 {
            panes.claude = end_size(length(&i.main), i.main.position());
        }
        if i.placed[1].get() && shown(Pane::Terminal) && length(&i.outer) > 0 {
            panes.terminal = end_size(length(&i.outer), i.outer.position());
        }
        drop(panes);
        self.save_soon();
    }

    fn save_soon(&self) {
        if self.inner.closing.get() {
            return;
        }
        if let Some(id) = self.inner.save_timer.borrow_mut().take() {
            id.remove();
        }
        let me = Rc::downgrade(&self.inner);
        let id = glib::timeout_add_local_once(SAVE_AFTER, move || {
            if let Some(inner) = me.upgrade() {
                inner.save_timer.borrow_mut().take();
                ProjectWindow { inner }.persist();
            }
        });
        *self.inner.save_timer.borrow_mut() = Some(id);
    }

    /// Write pane sizes and open tabs to the project list now.
    fn persist(&self) {
        let i = &self.inner;
        let mut store = i.shared.store.borrow_mut();
        // removed from the list while open: nothing to remember
        let Some(p) = store.get_mut(&i.loc) else { return };
        p.panes = i.panes.borrow().clone();
        p.open_tabs = i.tabs.paths();
        if let Err(e) = store.save() {
            eprintln!("safyre-code: saving the project list: {e:#}");
        }
    }

    fn close_request(&self) -> glib::Propagation {
        let i = &self.inner;
        if i.closing.get() {
            return glib::Propagation::Proceed;
        }
        if let Some(q) = i.asking.upgrade() {
            q.present();
            return glib::Propagation::Stop;
        }
        let st = i.tabs.prepare_close();
        if let Some(id) = i.save_timer.borrow_mut().take() {
            id.remove();
        }
        self.persist();
        let Some(q) = close_question(&st, i.loc.host().is_some()) else {
            i.closing.set(true);
            return glib::Propagation::Proceed;
        };
        let (message, detail, last) = match q {
            CloseQuestion::WouldLose => (
                "Some changes couldn't be saved or backed up",
                format!("{} couldn't be saved, and no backup copy could be made. Closing now loses these changes.", file_list(&st.at_risk)),
                "Close and lose these changes",
            ),
            CloseQuestion::KeptForNextTime => (
                "Some changes aren't on the server yet",
                format!(
                    "{} couldn't be saved to the server yet. A copy is kept on this computer and comes back the next time you open this project.",
                    file_list(&st.kept)
                ),
                "Close anyway (kept for next time)",
            ),
        };
        let me = Rc::downgrade(&self.inner);
        let q = crate::dialog::ask(&i.window, message, &detail, &["Keep trying", last], q == CloseQuestion::WouldLose, move |c| {
            if let (Some(inner), Some(1)) = (me.upgrade(), c) {
                inner.closing.set(true);
                inner.window.close();
            }
        });
        i.asking.set(Some(&q));
        glib::Propagation::Stop
    }
}

/// A `Paned`'s length along its handle's direction.
fn length(p: &gtk::Paned) -> i32 {
    if p.orientation() == gtk::Orientation::Horizontal { p.width() } else { p.height() }
}

fn paned(o: gtk::Orientation, start: &impl IsA<gtk::Widget>, end: &impl IsA<gtk::Widget>) -> gtk::Paned {
    let p = gtk::Paned::new(o);
    p.set_start_child(Some(start));
    p.set_end_child(Some(end));
    p.set_shrink_start_child(false);
    p.set_shrink_end_child(false);
    // window resizes go to the editor; side panes keep their size
    p.set_resize_start_child(true);
    p.set_resize_end_child(false);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_sizes_round_trip() {
        for (max, size) in [(900, 380), (600, 200), (1200, 0)] {
            assert_eq!(end_size(max, end_position(max, size)), size);
        }
        // a saved size bigger than the window leaves the editor 80 px
        assert_eq!(end_position(500, 900), 80);
        assert_eq!(end_position(0, 300), 0);
        assert_eq!(end_size(100, 150), 0);
    }

    #[test]
    fn close_asks_only_when_needed() {
        let none = CloseState::default();
        let kept = CloseState { at_risk: vec![], kept: vec!["/p/a.js".into()] };
        let lost = CloseState { at_risk: vec!["/p/b.py".into()], kept: vec!["/p/a.js".into()] };
        assert_eq!(close_question(&none, true), None);
        // local unsaved-but-backed-up: comes back next time without asking
        assert_eq!(close_question(&kept, false), None);
        assert_eq!(close_question(&kept, true), Some(CloseQuestion::KeptForNextTime));
        assert_eq!(close_question(&lost, false), Some(CloseQuestion::WouldLose));
        assert_eq!(close_question(&lost, true), Some(CloseQuestion::WouldLose));
    }

    #[test]
    fn no_local_claude_hides_panel() {
        let l = layout(false);
        assert_eq!(l.panes, [Pane::Files, Pane::Terminal]);
        assert_eq!(l.toggles, [Shortcut::ToggleFiles, Shortcut::ToggleTerminal]);
        assert!(!l.has(Pane::Claude));
        let l = layout(true);
        assert_eq!(l.panes, [Pane::Files, Pane::Terminal, Pane::Claude]);
        assert_eq!(l.toggles, [Shortcut::ToggleFiles, Shortcut::ToggleTerminal, Shortcut::ToggleClaude]);
        assert!(l.has(Pane::Claude));
    }

    #[test]
    fn header_and_file_lists() {
        assert_eq!(header_text(&Location::Local("/home/x/my-bot".into())), ("my-bot".into(), None));
        let r = Location::Remote { host: "vps-1".into(), path: "/srv/bot".into() };
        assert_eq!(header_text(&r), ("bot".into(), Some("(vps-1)".into())));
        let p = |v: &[&str]| v.iter().map(|s| format!("/p/{s}")).collect::<Vec<_>>();
        assert_eq!(file_list(&p(&["a.js"])), "a.js");
        assert_eq!(file_list(&p(&["a.js", "b.py"])), "a.js and b.py");
        assert_eq!(file_list(&p(&["a", "b", "c"])), "a, b and c");
        assert_eq!(file_list(&p(&["a", "b", "c", "d", "e"])), "a, b and 3 more");
    }
}
