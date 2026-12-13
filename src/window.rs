//! One project drop: a glass bar (● name (host), ▶ Run, ⟳ Preview and the
//! open files as tab beads), then files | code | AI above the terminal,
//! each placed by `layout::project` inside meniscus's outline. Pane sizes
//! (dragged on the gaps between panes) and visibility are remembered per
//! project. Undecorated: meniscus draws the drop (as SafNet's `window.rs`).

use crate::ai::{self, AiPanel};
use crate::editor::view::{CloseState, EditorTabs};
use crate::fit::Place;
use crate::fs::ProjectFs;
use crate::jump::Jump;
use crate::keys::{self, Mods, Shortcut};
use crate::layout::{self, AiState, Circle, GAP, ProjectInput, ProjectLayout, Rect};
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
use std::time::{Duration, Instant};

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
    Ai = 2,
}

// ---- pure helpers ----

/// The header line: "name" and, on a server, "(host)".
pub fn header_text(loc: &Location) -> (String, Option<String>) {
    (loc.display_name(), loc.host().map(|h| format!("({h})")))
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

/// The drop's layout. No AI tool here (and none chosen): no AI pane and no Super+L.
pub fn layout(ai: bool) -> Layout {
    let mut l = Layout { panes: vec![Pane::Files, Pane::Terminal], toggles: vec![Shortcut::ToggleFiles, Shortcut::ToggleTerminal] };
    if ai {
        l.panes.push(Pane::Ai);
        l.toggles.push(Shortcut::ToggleAi);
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
    /// None when there is no AI tool here (no pane, no Super+L).
    ai: Option<AiPanel>,
    /// The AI panel looked and found nothing (and none chosen): hidden.
    ai_off: Rc<Cell<bool>>,
    /// Language servers for the tabs (none installed: does nothing).
    lsp: Lsp,
    layout: Layout,
    slots: [gtk::Box; 3],
    /// The code pane (editor tabs).
    editor: gtk::Box,
    /// Everything in the drop, placed by `layout::project`.
    place: Place,
    bar: gtk::WindowHandle,
    /// One per open tab, in the bar.
    beads: RefCell<Vec<gtk::Button>>,
    /// The tab in front's name (and its ×), under its bead.
    tab_name: gtk::Box,
    tab_label: gtk::Label,
    /// Shown when a shown AI pane has no room.
    ai_bead: gtk::Box,
    /// When the AI terminal's text last changed (the minimized bead pulses for 2 s after).
    ai_changed: Cell<Instant>,
    pulse: RefCell<Option<glib::SourceId>>,
    /// The AI state `sync_pulse` last ran for.
    ai_seen: Cell<Option<AiState>>,
    /// The gaps right of files, left of the AI and above the terminal: drag to resize.
    dividers: [gtk::Box; 3],
    /// The layout last placed, and what it was asked (for drags and the tab name).
    last: RefCell<Option<ProjectLayout>>,
    last_input: Cell<Option<ProjectInput>>,
    /// A divider drag: which one, and the pane size when it started.
    dragging: Cell<Option<(Pane, f64)>>,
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

        // the glass bar: ● name (host) ▶ ⟳ on the left, tab beads (placed over it) on the right
        let (name, host) = header_text(&loc);
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        controls.add_css_class("bar-controls");
        // the bar's 12 px padding and 8 px before the first bead
        controls.set_size_request((layout::BAR_CONTROLS_W - 20.0) as i32, -1);
        controls.set_hexpand(false);
        let dot = gtk::Label::new(Some("●"));
        dot.add_css_class("project-dot");
        let title = gtk::Label::new(Some(&name));
        title.add_css_class("project-name");
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_xalign(0.0);
        title.set_hexpand(true);
        controls.append(&dot);
        controls.append(&title);
        if let Some(h) = host {
            let l = gtk::Label::new(Some(&h));
            l.add_css_class("dim");
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            l.set_max_width_chars(10);
            controls.append(&l);
        }
        let run = gtk::Button::with_label("▶");
        run.set_tooltip_text(Some("Run this project. Right-click for more."));
        run.update_property(&[gtk::accessible::Property::Label("Run")]);
        let preview = gtk::Button::with_label("⟳");
        preview.set_tooltip_text(Some("Preview the site"));
        preview.update_property(&[gtk::accessible::Property::Label("Preview")]);
        for b in [&run, &preview] {
            b.add_css_class("bar-button");
            controls.append(b);
        }
        let bar_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        bar_row.add_css_class("glass-bar");
        bar_row.append(&controls);
        let bar = gtk::WindowHandle::new();
        bar.set_child(Some(&bar_row));
        // under the bar, in the code pane's top line: server notes on the right
        let note = gtk::Label::new(None);
        note.add_css_class("dim");
        note.set_visible(false);
        note.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let sign_in = gtk::Button::with_label("Sign in…");
        sign_in.add_css_class("bead");
        sign_in.set_visible(false);
        let code_head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        code_head.add_css_class("code-head");
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        code_head.append(&spacer);
        code_head.append(&note);
        code_head.append(&sign_in);
        let tab_label = gtk::Label::new(None);
        tab_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let tab_x = gtk::Button::with_label("×");
        tab_x.add_css_class("tab-close");
        tab_x.set_tooltip_text(Some("Close this file"));
        tab_x.update_property(&[gtk::accessible::Property::Label("Close this file")]);
        let tab_name = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        tab_name.add_css_class("tab-name");
        // a long name in a narrow code pane is cut at the pill's edge
        tab_name.set_overflow(gtk::Overflow::Hidden);
        tab_name.append(&tab_label);
        tab_name.append(&tab_x);
        let ai_bead = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        ai_bead.add_css_class("ai-bead");
        ai_bead.set_focusable(true);
        let dividers = [("col-resize", "files"), ("col-resize", "ai"), ("row-resize", "terminal")].map(|(cursor, what)| {
            let d = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            d.add_css_class("divider");
            d.set_cursor_from_name(Some(cursor));
            d.set_tooltip_text(Some(&format!("Drag to resize the {what} pane")));
            d
        });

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
        editor.append(&code_head);
        let empty = gtk::Label::new(Some("No file open"));
        empty.add_css_class("placeholder");
        let editor_stack = gtk::Stack::new();
        editor_stack.add_named(&tabs.widget(), Some("tabs"));
        editor_stack.add_named(&empty, Some("empty"));
        editor_stack.set_visible_child_name("empty");
        editor.append(&editor_stack);
        // the pane lives as long as the drop: a safe parent for the popover
        let jump = Jump::new(&editor, tabs.clone(), &root, shell);
        let layout = layout(ai::panel_wanted(remote, &ai::local_tools(), project.ai.as_ref()));
        let conn = loc.host().map(Conn::new);
        let terminals = Terminals::new(&loc, conn.clone());
        let lsp = Lsp::new(&loc, conn.clone(), &root, &tabs);
        let terminal = slot("terminal-pane");
        terminal.append(&terminals.widget());
        let ai_slot = slot("ai-pane");
        let runner = Run::new(&run, &loc, conn.clone(), fs.clone(), &root, shared.store.clone(), terminals.clone());
        let previewer = PreviewButton::new(&preview, &loc, conn.clone(), fs.clone(), &root, runner.clone(), &tabs);
        let place = Place::new(|_, _, _| Vec::new());
        place.add_css_class("drop");
        let ai_off = Rc::new(Cell::new(false));
        let panel = layout.has(Pane::Ai).then(|| {
            let (store, at) = (shared.store.clone(), loc.clone());
            let remember = move |c: ai::AiChoice| {
                let mut s = store.borrow_mut();
                if let Some(p) = s.get_mut(&at) {
                    p.ai = Some(c);
                }
                if let Err(e) = s.save() {
                    eprintln!("safyre-code: saving the project list: {e:#}");
                }
            };
            let (off, place) = (ai_off.clone(), place.downgrade());
            let none = move || {
                off.set(true);
                if let Some(p) = place.upgrade() {
                    p.queue_allocate();
                }
            };
            AiPanel::new(&loc, conn, project.ai.clone(), remember, none)
        });
        if let Some(p) = &panel {
            ai_slot.append(&p.widget());
        }
        let children: [&gtk::Widget; 6] =
            [bar.upcast_ref(), files.upcast_ref(), editor.upcast_ref(), ai_slot.upcast_ref(), terminal.upcast_ref(), ai_bead.upcast_ref()];
        for c in children {
            c.set_overflow(gtk::Overflow::Hidden);
            place.add(c);
        }
        for d in &dividers {
            place.add(d);
        }
        // over the bar and the code pane
        place.add(&tab_name);

        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title(format!("{name} — Safyre Code"))
            .default_width(1200)
            .default_height(780)
            // meniscus draws the drop: no title strip.
            .decorated(false)
            .child(&place)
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
                ai: panel,
                ai_off,
                lsp,
                layout,
                slots: [files, terminal, ai_slot],
                editor,
                place: place.clone(),
                bar,
                beads: RefCell::new(Vec::new()),
                tab_name,
                tab_label,
                ai_bead,
                ai_changed: Cell::new(Instant::now() - ai::ACTIVE_FOR),
                pulse: RefCell::new(None),
                ai_seen: Cell::new(None),
                dividers,
                last: RefCell::new(None),
                last_input: Cell::new(None),
                dragging: Cell::new(None),
                run,
                preview,
                runner,
                previewer,
                note,
                sign_in,
                watcher: RefCell::new(None),
                panes: RefCell::new(project.panes.clone()),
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
        let w = Rc::downgrade(&me.inner);
        place.set_placer(move |width, height, outline| match w.upgrade() {
            Some(inner) => ProjectWindow { inner }.place(width, height, outline),
            None => Vec::new(),
        });
        let w = Rc::downgrade(&me.inner);
        tab_x.connect_clicked(move |_| {
            if let Some(inner) = w.upgrade() {
                inner.tabs.act(Shortcut::CloseTab);
            }
        });
        if let Some(a) = &me.inner.ai {
            let w = Rc::downgrade(&me.inner);
            a.connect_output(move || {
                if let Some(inner) = w.upgrade() {
                    inner.ai_changed.set(Instant::now());
                }
            });
            let w = Rc::downgrade(&me.inner);
            a.minimize_button().connect_clicked(move |_| {
                if let Some(inner) = w.upgrade() {
                    ProjectWindow { inner }.set_ai_state(AiState::Minimized);
                }
            });
        }
        // the bead: click to open the panel again
        let click = gtk::GestureClick::new();
        let w = Rc::downgrade(&me.inner);
        click.connect_released(move |_, _, _, _| {
            if let Some(inner) = w.upgrade() {
                let me = ProjectWindow { inner };
                if me.ai_state() == AiState::Minimized {
                    me.set_ai_state(AiState::Shown);
                }
            }
        });
        me.inner.ai_bead.add_controller(click);
        // the same from the keyboard: Enter or Space on the focused bead
        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(&me.inner);
        keys.connect_key_pressed(move |_, key, _, _| {
            use gtk::gdk::Key;
            if !matches!(key, Key::Return | Key::KP_Enter | Key::space) {
                return glib::Propagation::Proceed;
            }
            if let Some(inner) = w.upgrade() {
                let me = ProjectWindow { inner };
                if me.ai_state() == AiState::Minimized {
                    me.set_ai_state(AiState::Shown);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        me.inner.ai_bead.add_controller(keys);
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
        // reopened with the AI minimized: it never maps, yet it keeps running
        if me.ai_state() == AiState::Minimized {
            me.inner.ai.iter().for_each(AiPanel::start_if_idle);
        }
        OPEN.with(|o| o.borrow_mut().push(me.clone()));
        // the caller presents it next: meniscus's number for it
        crate::fit::follow(me.inner.window.upcast_ref(), &place);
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

    /// The AI panel (None when there is no AI tool here).
    pub fn ai(&self) -> Option<AiPanel> {
        self.inner.ai.clone()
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
        self.inner.place.queue_allocate();
    }

    /// The header note showing now, if any.
    pub fn note(&self) -> Option<String> {
        self.inner.note.is_visible().then(|| self.inner.note.text().to_string())
    }

    pub fn shown(&self, pane: Pane) -> bool {
        self.inner.panes.borrow().shown[pane as usize]
    }

    /// The AI panel's state now: none here, shown, hidden or a bead.
    fn ai_state(&self) -> AiState {
        let i = &self.inner;
        let p = i.panes.borrow();
        match (i.layout.has(Pane::Ai) && !i.ai_off.get(), p.shown[Pane::Ai as usize], p.ai_min) {
            (false, _, _) => AiState::None,
            (true, true, true) => AiState::Minimized,
            (true, true, false) => AiState::Shown,
            (true, false, _) => AiState::Hidden,
        }
    }

    /// Put the AI panel in `to`. Only the placing changes: the terminal (its
    /// session and scrollback) stays where it is.
    fn set_ai_state(&self, to: AiState) {
        let from = self.ai_state();
        if from == to || from == AiState::None {
            return;
        }
        {
            let mut p = self.inner.panes.borrow_mut();
            p.shown[Pane::Ai as usize] = to != AiState::Hidden;
            p.ai_min = to == AiState::Minimized;
        }
        let had_focus = GtkWindowExt::focus(&self.inner.window).is_some_and(|f| f.is_ancestor(&self.inner.slots[Pane::Ai as usize]));
        self.show_panes();
        match to {
            AiState::Shown => self.inner.ai.iter().for_each(AiPanel::focus),
            AiState::Hidden | AiState::Minimized if had_focus => {
                // the pane that had the keyboard hands it to the editor
                if let Some(v) = self.inner.tabs.active_view() {
                    v.grab_focus();
                }
            }
            _ => {}
        }
        self.save_soon();
    }

    /// The bead pulses while the AI printed in the last 2 s; the timer only
    /// runs while the panel is a bead.
    fn sync_pulse(&self, minimized: bool) {
        let i = &self.inner;
        let tip = if minimized { "AI panel. Click to open it." } else { "Not enough room for the AI panel. Make the window bigger." };
        i.ai_bead.set_tooltip_text(Some(tip));
        i.ai_bead.update_property(&[gtk::accessible::Property::Label(if minimized { "AI panel (small). Open it" } else { "AI panel (not enough room)" })]);
        if !minimized {
            i.ai_bead.remove_css_class("pulse");
            if let Some(id) = i.pulse.borrow_mut().take() {
                id.remove();
            }
            return;
        }
        if i.pulse.borrow().is_some() {
            return;
        }
        let me = Rc::downgrade(&self.inner);
        let id = glib::timeout_add_local(PULSE_TICK, move || {
            let Some(inner) = me.upgrade() else { return glib::ControlFlow::Break };
            let on = ai::active(inner.ai_changed.get(), Instant::now());
            // the glow itself breathes in CSS; this only says whether it shows
            if on {
                inner.ai_bead.add_css_class("pulse");
            } else {
                inner.ai_bead.remove_css_class("pulse");
            }
            glib::ControlFlow::Continue
        });
        *i.pulse.borrow_mut() = Some(id);
    }

    pub fn toggle(&self, pane: Pane) {
        if pane == Pane::Ai {
            self.set_ai_state(super_l(self.ai_state()));
            return;
        }
        if !self.inner.layout.has(pane) || (pane == Pane::Ai && self.inner.ai_off.get()) {
            return;
        }
        let show = !self.shown(pane);
        self.inner.panes.borrow_mut().shown[pane as usize] = show;
        let slot = &self.inner.slots[pane as usize];
        let had_focus = GtkWindowExt::focus(&self.inner.window).is_some_and(|f| f.is_ancestor(slot));
        self.show_panes();
        if show {
            // a terminal or the AI shown by key gets the keyboard
            match pane {
                Pane::Terminal => self.inner.terminals.focus(),
                Pane::Ai => self.inner.ai.iter().for_each(AiPanel::focus),
                Pane::Files => {}
            }
        } else if had_focus && let Some(v) = self.inner.tabs.active_view() {
            // hiding the pane that has the keyboard hands it to the editor
            v.grab_focus();
        }
        self.save_soon();
    }

    /// Set a pane's size in pixels (width; height for the terminal). The
    /// layout keeps it inside the drop; the size asked for is remembered.
    pub fn set_pane_size(&self, pane: Pane, px: i32) {
        {
            let mut p = self.inner.panes.borrow_mut();
            match pane {
                Pane::Files => p.files = px,
                Pane::Ai => p.ai = px,
                Pane::Terminal => p.terminal = px,
            }
        }
        self.inner.place.queue_allocate();
        self.save_soon();
    }

    /// The layout last placed (None before the drop had a size).
    pub fn placed(&self) -> Option<ProjectLayout> {
        self.inner.last.borrow().clone()
    }

    /// A key press anywhere in the drop. True when it was an app shortcut.
    pub fn key(&self, key: &str, mods: Mods) -> bool {
        let focus = GtkWindowExt::focus(&self.inner.window);
        let in_terminal = focus.is_some_and(|f| {
            f.is_ancestor(&self.inner.slots[Pane::Terminal as usize]) || f.is_ancestor(&self.inner.slots[Pane::Ai as usize])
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
            // a pane this drop doesn't have (no AI here): the key isn't ours
            Some(s @ (Shortcut::ToggleFiles | Shortcut::ToggleTerminal | Shortcut::ToggleAi))
                if !self.inner.layout.toggles.contains(&s) =>
            {
                return false;
            }
            Some(Shortcut::ToggleFiles) => self.toggle(Pane::Files),
            Some(Shortcut::ToggleTerminal) => self.toggle(Pane::Terminal),
            Some(Shortcut::ToggleAi) => self.toggle(Pane::Ai),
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
                    w.inner.place.queue_allocate();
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
    /// (here; a server's keeps going), the preview, the AI and the language
    /// servers.
    fn stop_watching(&self) {
        if let Some(w) = self.inner.watcher.borrow_mut().take() {
            w.stop();
        }
        self.inner.terminals.stop();
        self.inner.runner.close();
        self.inner.previewer.stop();
        if let Some(c) = &self.inner.ai {
            c.stop();
        }
        self.inner.lsp.stop();
        if let Some(id) = self.inner.pulse.borrow_mut().take() {
            id.remove();
        }
    }

    fn show_panes(&self) {
        self.inner.place.queue_allocate();
    }

    /// Where everything goes for this size and outline (the `Place`'s placer).
    fn place(&self, w: f64, h: f64, outline: layout::Outline) -> Vec<(gtk::Widget, Rect)> {
        let i = &self.inner;
        let p = i.panes.borrow().clone();
        let ai = self.ai_state();
        if i.ai_seen.replace(Some(ai)) != Some(ai) {
            self.sync_pulse(ai == AiState::Minimized);
        }
        let beads = i.beads.borrow().clone();
        let selected = i.tabs.current().filter(|&n| n < beads.len());
        let input = ProjectInput {
            w,
            h,
            outline,
            files_w: f64::from(p.files),
            ai_w: f64::from(p.ai),
            term_h: f64::from(p.terminal),
            files: p.shown[Pane::Files as usize],
            ai,
            term: p.shown[Pane::Terminal as usize],
            tabs: beads.len(),
            selected,
        };
        let l = layout::project(&input);
        i.last_input.set(Some(input));
        let mut out: Vec<(gtk::Widget, Rect)> = vec![(i.bar.clone().upcast(), l.bar), (i.editor.clone().upcast(), l.code)];
        let panes = [(Pane::Files, l.files), (Pane::Terminal, l.term), (Pane::Ai, l.ai)];
        for (pane, r) in panes {
            if let Some(r) = r {
                out.push((i.slots[pane as usize].clone().upcast(), r));
            }
        }
        if let Some(c) = l.ai_bead {
            out.push((i.ai_bead.clone().upcast(), circle(&c)));
        }
        // the gaps between panes are the handles
        let [df, da, dt] = &i.dividers;
        if let Some(f) = l.files {
            out.push((df.clone().upcast(), Rect { x: f.x + f.w, y: f.y, w: GAP, h: f.h }));
        }
        if l.ai.is_some() {
            let c = l.code;
            out.push((da.clone().upcast(), Rect { x: c.x + c.w, y: c.y, w: GAP, h: c.h }));
        }
        if let Some(t) = l.term {
            out.push((dt.clone().upcast(), Rect { x: t.x, y: t.y - GAP, w: t.w, h: GAP }));
        }
        for n in l.tabs_shown.clone() {
            if let (Some(b), Some(c)) = (beads.get(n), l.tab_beads.get(n)) {
                out.push((b.clone().upcast(), circle(c)));
            }
        }
        // the tab in front's name, under its bead in the code pane's top line
        if let Some(c) = selected.filter(|n| l.tabs_shown.contains(n)).and_then(|n| l.tab_beads.get(n)) {
            let note_w = if i.note.is_visible() || i.sign_in.is_visible() {
                let (_, nat, _, _) = i.note.parent().map_or((0, 0, 0, 0), |h| h.measure(gtk::Orientation::Horizontal, -1));
                f64::from(nat)
            } else {
                0.0
            };
            let (_, nat, _, _) = i.tab_name.measure(gtk::Orientation::Horizontal, -1);
            let code = l.code;
            let room = (code.w - 16.0 - note_w).max(0.0);
            // +2: text measured at fractional scales can need a hair more than it says
            let pw = (f64::from(nat) + 2.0).min(room);
            let x = (c.x - pw / 2.0).clamp(code.x + 8.0, (code.x + 8.0 + room - pw).max(code.x + 8.0));
            if pw >= 40.0 && code.h >= NAME_H + 8.0 {
                out.push((i.tab_name.clone().upcast(), Rect { x, y: code.y + 3.0, w: pw, h: NAME_H }));
            }
        }
        *i.last.borrow_mut() = Some(l);
        out
    }

    /// The tabs changed: one bead per tab, the one in front marked, its name under it.
    fn update_beads(&self) {
        let i = &self.inner;
        for b in i.beads.borrow_mut().drain(..) {
            i.place.remove(&b);
        }
        let names = i.tabs.names();
        let current = i.tabs.current();
        let mut beads = Vec::new();
        for (n, (name, unsaved)) in names.iter().enumerate() {
            let b = gtk::Button::new();
            b.add_css_class("tab-bead");
            if current == Some(n) {
                b.add_css_class("selected");
            }
            if *unsaved {
                b.add_css_class("unsaved");
            }
            b.set_tooltip_text(Some(name));
            let what = match (current == Some(n), *unsaved) {
                (true, true) => format!("{name}, open in front, not saved"),
                (true, false) => format!("{name}, open in front"),
                (false, true) => format!("{name}, not saved"),
                (false, false) => name.clone(),
            };
            b.update_property(&[gtk::accessible::Property::Label(&what)]);
            let tabs = i.tabs.clone();
            b.connect_clicked(move |_| tabs.select(n));
            // middle-click closes
            let middle = gtk::GestureClick::builder().button(2).build();
            let tabs = i.tabs.clone();
            middle.connect_released(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                if let Some(p) = tabs.path_at(n) {
                    tabs.close(&p);
                }
            });
            b.add_controller(middle);
            // before the name, which draws over the beads
            b.insert_before(&i.place, Some(&i.tab_name));
            beads.push(b);
        }
        *i.beads.borrow_mut() = beads;
        match current.and_then(|n| names.get(n)) {
            Some((name, unsaved)) => i.tab_label.set_text(&if *unsaved { format!("{name} •") } else { name.clone() }),
            None => i.tab_label.set_text(""),
        }
        if let Some(p) = current.and_then(|n| i.tabs.path_at(n)) {
            i.tab_label.set_tooltip_text(Some(&p));
        }
        i.place.queue_allocate();
    }

    /// Divider drags resize the panes beside them; the layout keeps them inside the drop.
    fn wire_dividers(&self) {
        let i = &self.inner;
        let drag = gtk::GestureDrag::new();
        let me = Rc::downgrade(&self.inner);
        drag.connect_drag_begin(move |g, x, y| {
            let Some(inner) = me.upgrade() else { return };
            let last = inner.last.borrow();
            let hit = |d: &gtk::Box| d.is_child_visible() && d.compute_bounds(&inner.place).is_some_and(|b| b.contains_point(&gtk::graphene::Point::new(x as f32, y as f32)));
            let start = last.as_ref().and_then(|l| {
                let [df, da, dt] = &inner.dividers;
                if hit(df) {
                    l.files.map(|r| (Pane::Files, r.w))
                } else if hit(da) {
                    l.ai.map(|r| (Pane::Ai, r.w))
                } else if hit(dt) {
                    l.term.map(|r| (Pane::Terminal, r.h))
                } else {
                    None
                }
            });
            inner.dragging.set(start);
            if start.is_some() {
                g.set_state(gtk::EventSequenceState::Claimed);
            } else {
                g.set_state(gtk::EventSequenceState::Denied);
            }
        });
        let me = Rc::downgrade(&self.inner);
        drag.connect_drag_update(move |_, dx, dy| {
            let Some(inner) = me.upgrade() else { return };
            let Some((pane, start)) = inner.dragging.get() else { return };
            let (size, min) = match pane {
                Pane::Files => (start + dx, layout::MIN_FILES_W),
                Pane::Ai => (start - dx, layout::MIN_AI_W),
                Pane::Terminal => (start - dy, layout::MIN_TERM_H),
            };
            let mut size = size.clamp(min, 4000.0);
            // keep the size the layout will show, so dragging back moves at once
            if let Some(mut inp) = inner.last_input.get() {
                match pane {
                    Pane::Files => inp.files_w = size,
                    Pane::Ai => inp.ai_w = size,
                    Pane::Terminal => inp.term_h = size,
                }
                let l = layout::project(&inp);
                let shown = match pane {
                    Pane::Files => l.files.map(|r| r.w),
                    Pane::Ai => l.ai.map(|r| r.w),
                    Pane::Terminal => l.term.map(|r| r.h),
                };
                size = shown.unwrap_or(size);
            }
            let px = size.round() as i32;
            {
                let mut p = inner.panes.borrow_mut();
                match pane {
                    Pane::Files => p.files = px,
                    Pane::Ai => p.ai = px,
                    Pane::Terminal => p.terminal = px,
                }
            }
            inner.place.queue_allocate();
        });
        let me = Rc::downgrade(&self.inner);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(inner) = me.upgrade()
                && inner.dragging.take().is_some()
            {
                ProjectWindow { inner }.save_soon();
            }
        });
        i.place.add_controller(drag);
    }

    fn wire(&self, editor_stack: &gtk::Stack) {
        let i = &self.inner;
        let me = Rc::downgrade(&self.inner);
        i.search.connect_back(move || {
            if let Some(inner) = me.upgrade() {
                ProjectWindow { inner }.show_files();
            }
        });
        self.wire_dividers();
        let me = Rc::downgrade(&self.inner);
        i.tabs.connect_changed(move || {
            if let Some(inner) = me.upgrade() {
                ProjectWindow { inner }.update_beads();
            }
        });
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

/// How often the minimized bead's pulse is looked at.
const PULSE_TICK: Duration = Duration::from_millis(450);

/// Height of the tab name under the selected bead.
const NAME_H: f64 = 22.0;

/// What Super+L does to the AI panel.
fn super_l(s: AiState) -> AiState {
    match s {
        AiState::Shown => AiState::Hidden,
        AiState::Hidden | AiState::Minimized => AiState::Shown,
        AiState::None => AiState::None,
    }
}

/// The square round a circle.
fn circle(c: &Circle) -> Rect {
    Rect { x: c.x - c.r, y: c.y - c.r, w: 2.0 * c.r, h: 2.0 * c.r }
}

#[cfg(test)]
mod tests {
    #[test]
    fn super_l_cycle() {
        use AiState::*;
        assert_eq!(super_l(Shown), Hidden);
        assert_eq!(super_l(super_l(Shown)), Shown);
        assert_eq!(super_l(Minimized), Shown);
        assert_eq!(super_l(Hidden), Shown);
        assert_eq!(super_l(None), None);
    }

    use super::*;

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
    fn no_ai_tool_hides_panel() {
        let l = layout(false);
        assert_eq!(l.panes, [Pane::Files, Pane::Terminal]);
        assert_eq!(l.toggles, [Shortcut::ToggleFiles, Shortcut::ToggleTerminal]);
        assert!(!l.has(Pane::Ai));
        let l = layout(true);
        assert_eq!(l.panes, [Pane::Files, Pane::Terminal, Pane::Ai]);
        assert_eq!(l.toggles, [Shortcut::ToggleFiles, Shortcut::ToggleTerminal, Shortcut::ToggleAi]);
        assert!(l.has(Pane::Ai));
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
