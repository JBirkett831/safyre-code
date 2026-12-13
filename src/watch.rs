//! Watching for outside changes (Claude, the terminal, git): open tabs reload
//! with the glow (or show the conflict bar, or "Deleted") and the tree relists
//! the folders that changed.
//!
//! - Local projects: one GIO `FileMonitor` per folder, skip-list folders left
//!   out, merged by [`Debounce`] (200 ms quiet). Folders made later get a
//!   monitor, removed ones lose theirs. A project with more than
//!   [`MAX_MONITORS`] folders gives up on monitors and polls
//!   `LocalFs::changed_since` every 2 s on a worker thread instead.
//! - Servers: `changed_since` every 2 s on a worker thread (the stamps of open
//!   files too). A failure shows *Reconnecting…* and retries after 2, 4, 8 …
//!   30 s. When ssh needs the owner (sign in, changed server identity) the
//!   sign-in drop opens once per outage, polling waits for it, and closing it
//!   leaves *Not connected* with a Sign in… bead instead of reopening (the
//!   rules are [`Link`]). When the server answers again the unsaved tabs are
//!   saved. Folders to relist are read on the worker thread too.
//! - A local project whose folder goes away (deleted, moved) switches to
//!   polling its path: "Folder not found", and the files again if it returns.
//!
//! Changes are absolute paths; a folder whose list of entries changed ends in
//! `/` (as `ProjectFs::changed_since` reports them).

use crate::editor::view::EditorTabs;
use crate::fs::local::LocalFs;
use crate::fs::remote::RemoteFs;
use crate::fs::{Entry, ProjectFs, SKIP, Stamp};
use crate::servers::{needs_sign_in, reconnect_interactive};
use crate::ssh::{Conn, SshError};
use crate::tree::{FileTree, parent_of, under};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Local changes wait for this much quiet…
pub const QUIET: Duration = Duration::from_millis(200);
/// …but a file that never stops changing (a log) still shows up this often.
pub const MAX_WAIT: Duration = Duration::from_secs(1);
/// How often a server (or a huge local project) is asked what changed.
pub const POLL_EVERY: Duration = Duration::from_secs(2);
/// A server check still unanswered after this: the server counts as not
/// answering (Reconnecting…, edits held) until it does. A normal check takes
/// well under a second; a silent connection can hang a check for 45 s.
pub const SLOW_CHECK: Duration = Duration::from_secs(5);
/// More folders than this: poll instead of one monitor per folder (each
/// monitor is an inotify watch; the default limit is shared by every app).
pub const MAX_MONITORS: usize = 2000;

// ---- pure helpers ----

/// Paths that changed, merged until things go quiet ([`QUIET`]) or a burst
/// has gone on for [`MAX_WAIT`].
pub struct Debounce {
    quiet: Duration,
    max: Duration,
    pending: BTreeSet<String>,
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Debounce {
    pub fn new(quiet: Duration, max: Duration) -> Debounce {
        Debounce { quiet, max, pending: BTreeSet::new(), first: None, last: None }
    }

    pub fn push(&mut self, path: String, now: Instant) {
        self.pending.insert(path);
        self.first.get_or_insert(now);
        self.last = Some(now);
    }

    /// When the pending batch is due (None: nothing pending).
    pub fn next_due(&self) -> Option<Instant> {
        Some((self.last? + self.quiet).min(self.first? + self.max))
    }

    /// The merged batch (sorted, no repeats) once it is due.
    pub fn take_due(&mut self, now: Instant) -> Option<Vec<String>> {
        if self.next_due()? > now {
            return None;
        }
        self.first = None;
        self.last = None;
        Some(std::mem::take(&mut self.pending).into_iter().collect())
    }
}

/// Wait before the next try after `failures` failed polls in a row:
/// 2, 4, 8, 16, then 30 s.
pub fn backoff(failures: u32) -> Duration {
    Duration::from_secs(2u64.saturating_pow(failures.max(1)).min(30))
}

/// What a batch of changes means for one project window.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Folders to relist in the tree.
    pub dirs: Vec<String>,
    /// Open files to check against the disk.
    pub tabs: Vec<String>,
}

/// A changed file: check its tab if open. A folder whose list changed
/// (`…/`): relist it and check every open file under it (a deleted or moved
/// sub-folder only shows up as its parent changing). A change to a folder
/// holding the project (moved, deleted) counts as the project folder.
pub fn plan(changes: &[String], open: &[String], root: &str) -> Plan {
    let root = trim_dir(root);
    let (mut dirs, mut tabs) = (BTreeSet::new(), BTreeSet::new());
    for c in changes {
        match c.strip_suffix('/') {
            Some(d) => {
                let d = trim_dir(d);
                let d = if under(d, root) {
                    d
                } else if under(root, d) {
                    root
                } else {
                    continue;
                };
                dirs.insert(d.to_string());
                tabs.extend(open.iter().filter(|t| under(t, d)).cloned());
            }
            None if under(c, root) && open.contains(c) => {
                tabs.insert(c.clone());
            }
            None => {}
        }
    }
    Plan { dirs: dirs.into_iter().collect(), tabs: tabs.into_iter().collect() }
}

/// "/a/b/" → "/a/b"; "" or "/" → "/".
fn trim_dir(d: &str) -> &str {
    match d.trim_end_matches('/') {
        "" => "/",
        t => t,
    }
}

fn dir_change(path: &str) -> String {
    let p = parent_of(path);
    if p.ends_with('/') { p.to_string() } else { format!("{p}/") }
}

// ---- reconnecting ----

/// How the connection to a server is doing (for the window's header).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Fine,
    /// The server didn't answer: trying again.
    Reconnecting,
    /// ssh needs the owner and the sign-in drop was closed: wait for Sign in….
    SignedOut,
}

/// What happened to a server project's connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkEvent {
    /// A check worked.
    Reached,
    /// A check failed: can't reach the server.
    Down,
    /// A check failed: ssh needs the owner (sign in, changed server identity).
    NeedsSignIn,
    /// The owner pressed Sign in….
    SignInPressed,
    /// The sign-in drop finished: signed in, or closed by the owner.
    SignInDone(bool),
    /// A save got through.
    Saved,
}

/// What the window should do after a [`LinkEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkEffects {
    pub open_sign_in: bool,
    /// Save the unsaved tabs now (the server answers again).
    pub flush: bool,
    /// Check again now instead of waiting.
    pub poll_now: bool,
}

/// The reconnect rules: the sign-in drop opens at most once per outage by
/// itself, and once the owner closes it only Sign in… opens it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Link {
    pub status: Status,
    /// The sign-in drop was offered in this outage.
    pub asked: bool,
    /// …and the owner closed it.
    pub declined: bool,
    /// It is open now (checks wait for it).
    pub signing_in: bool,
}

impl Link {
    pub fn step(&mut self, ev: LinkEvent) -> LinkEffects {
        let mut fx = LinkEffects::default();
        let lost = |l: &Link| if l.declined { Status::SignedOut } else { Status::Reconnecting };
        match ev {
            LinkEvent::Reached => {
                self.asked = false;
                self.declined = false;
                if self.status != Status::Fine {
                    self.status = Status::Fine;
                    fx.flush = true;
                }
            }
            LinkEvent::Down => self.status = lost(self),
            LinkEvent::NeedsSignIn if !self.asked && !self.signing_in => fx.open_sign_in = self.open(),
            LinkEvent::NeedsSignIn => self.status = lost(self),
            LinkEvent::SignInPressed if !self.signing_in => fx.open_sign_in = self.open(),
            LinkEvent::SignInPressed => {}
            LinkEvent::SignInDone(ok) => {
                self.signing_in = false;
                if ok {
                    fx.poll_now = true;
                } else {
                    self.declined = true;
                    self.status = Status::SignedOut;
                }
            }
            LinkEvent::Saved => fx.poll_now = self.status != Status::Fine,
        }
        fx
    }

    fn open(&mut self) -> bool {
        self.asked = true;
        self.declined = false;
        self.signing_in = true;
        self.status = Status::Reconnecting;
        true
    }
}

// ---- watching ----

/// Where polling asks (both are cheap to make on the worker thread).
#[derive(Clone)]
enum Source {
    Local,
    Server(Conn),
}

impl Source {
    fn fs(&self) -> Box<dyn ProjectFs> {
        match self {
            Source::Local => Box::new(LocalFs),
            Source::Server(c) => Box::new(RemoteFs::new(c.clone())),
        }
    }
}

struct Server {
    app: gtk::Application,
    conn: Conn,
    on_status: Box<dyn Fn(Status)>,
    link: Cell<Link>,
    /// Check now instead of finishing the wait.
    poke: Cell<bool>,
    /// Counts checks started and ended: a slow-check timer only acts if no
    /// check started or ended since it was set.
    checks: Cell<u64>,
}

struct State {
    root: String,
    fs: Rc<dyn ProjectFs>,
    tabs: EditorTabs,
    tree: FileTree,
    stopped: Cell<bool>,
    monitors: RefCell<HashMap<String, gio::FileMonitor>>,
    debounce: RefCell<Debounce>,
    timer: RefCell<Option<glib::SourceId>>,
    poll: RefCell<Option<glib::JoinHandle<()>>>,
    /// Polling reaches the files but not the project folder (gone).
    folder_trouble: Cell<bool>,
    server: Option<Server>,
}

/// Follows one project's files until [`Watcher::stop`] (the window closing).
pub struct Watcher {
    st: Rc<State>,
}

impl Watcher {
    /// A local project: GIO monitors (or polling past [`MAX_MONITORS`]
    /// folders, or once the project folder itself goes away).
    pub fn local(root: &str, fs: Rc<dyn ProjectFs>, tabs: EditorTabs, tree: FileTree) -> Watcher {
        let st = State::new(root, fs, tabs, tree, None);
        if !st.watch(&st.root.clone()) {
            st.poll_instead(&format!("more than {MAX_MONITORS} folders"));
        }
        Watcher { st }
    }

    /// A server project: polls over the shared connection. `on_status` tells
    /// the window what to show in its header.
    pub fn remote(
        app: &gtk::Application,
        conn: Conn,
        root: &str,
        fs: Rc<dyn ProjectFs>,
        tabs: EditorTabs,
        tree: FileTree,
        on_status: impl Fn(Status) + 'static,
    ) -> Watcher {
        let server = Server {
            app: app.clone(),
            conn: conn.clone(),
            on_status: Box::new(on_status),
            link: Cell::new(Link::default()),
            poke: Cell::new(false),
            checks: Cell::new(0),
        };
        let st = State::new(root, fs, tabs, tree, Some(server));
        // a save getting through means the server is back: check now
        let me = Rc::downgrade(&st);
        st.tabs.connect_saved(move |_| {
            if let Some(st) = me.upgrade() {
                st.link(LinkEvent::Saved);
            }
        });
        st.start_polling(Source::Server(conn));
        Watcher { st }
    }

    /// Open the sign-in drop again (the header's Sign in… bead).
    pub fn sign_in(&self) {
        self.st.link(LinkEvent::SignInPressed);
    }

    /// Polling instead of monitors (a server, a huge local project, or a
    /// local project whose folder went away).
    pub fn polling(&self) -> bool {
        self.st.poll.borrow().is_some()
    }

    /// Stop now: monitors cancelled, no more polls (one already running on
    /// the worker thread finishes and its answer is dropped).
    pub fn stop(&self) {
        let st = &self.st;
        st.stopped.set(true);
        st.drop_monitors();
        if let Some(h) = st.poll.borrow_mut().take() {
            h.abort();
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

impl State {
    fn new(root: &str, fs: Rc<dyn ProjectFs>, tabs: EditorTabs, tree: FileTree, server: Option<Server>) -> Rc<State> {
        Rc::new(State {
            root: trim_dir(root).to_string(),
            fs,
            tabs,
            tree,
            stopped: Cell::new(false),
            monitors: RefCell::new(HashMap::new()),
            debounce: RefCell::new(Debounce::new(QUIET, MAX_WAIT)),
            timer: RefCell::new(None),
            poll: RefCell::new(None),
            folder_trouble: Cell::new(false),
            server,
        })
    }

    // ---- local: monitors ----

    /// Monitor `dir` and every folder under it (skip-list and symlinked
    /// folders left out). False when that would pass [`MAX_MONITORS`].
    fn watch(self: &Rc<Self>, dir: &str) -> bool {
        let mut stack = vec![dir.to_string()];
        while let Some(d) = stack.pop() {
            if self.monitors.borrow().contains_key(&d) {
                continue;
            }
            if self.monitors.borrow().len() >= MAX_MONITORS {
                return false;
            }
            let m = match gio::File::for_path(&d).monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("safyre-code: can't follow changes in {d}: {e}");
                    continue;
                }
            };
            let me = Rc::downgrade(self);
            m.connect_changed(move |_, file, other, ev| {
                if let Some(st) = me.upgrade() {
                    st.event(file, other, ev);
                }
            });
            self.monitors.borrow_mut().insert(d.clone(), m);
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                // file_type doesn't follow symlinks: no loops
                if e.file_type().is_ok_and(|t| t.is_dir()) && !SKIP.contains(&name.as_str()) {
                    stack.push(e.path().to_string_lossy().into_owned());
                }
            }
        }
        true
    }

    /// Drop the monitors of `path` and everything under it.
    fn unwatch(&self, path: &str) {
        // most events are files: no monitor of their own, nothing under them
        if !self.monitors.borrow().contains_key(path) {
            return;
        }
        self.monitors.borrow_mut().retain(|k, m| {
            if under(k, path) {
                m.cancel();
                false
            } else {
                true
            }
        });
    }

    fn drop_monitors(&self) {
        for (_, m) in self.monitors.borrow_mut().drain() {
            m.cancel();
        }
        if let Some(id) = self.timer.borrow_mut().take() {
            id.remove();
        }
    }

    /// A folder appeared (made or moved in): follow it too.
    fn follow(self: &Rc<Self>, path: &str) {
        let name = path.rsplit('/').next().unwrap_or("");
        let is_dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        if is_dir && !SKIP.contains(&name) && under(path, &self.root) && !self.watch(path) {
            self.poll_instead(&format!("more than {MAX_MONITORS} folders"));
        }
    }

    fn event(self: &Rc<Self>, file: &gio::File, other: Option<&gio::File>, ev: gio::FileMonitorEvent) {
        use gio::FileMonitorEvent as E;
        if self.stopped.get() || self.poll.borrow().is_some() {
            return;
        }
        let Some(p) = file.path().map(|p| p.to_string_lossy().into_owned()) else { return };
        let o = other.and_then(|f| f.path()).map(|p| p.to_string_lossy().into_owned());
        let quiet = matches!(ev, E::Changed | E::ChangesDoneHint | E::AttributeChanged);
        if !quiet && trim_dir(&p) == self.root && !std::fs::metadata(&self.root).is_ok_and(|m| m.is_dir()) {
            // The project folder itself went (deleted, moved, unmounted). Its
            // monitors can't see it come back: poll the path instead, which
            // shows "Folder not found" now and the files again if it returns.
            self.poll_instead("the project folder went away");
            return;
        }
        let mut changes = Vec::new();
        match ev {
            E::Changed | E::ChangesDoneHint | E::AttributeChanged => changes.push(p),
            E::Created | E::MovedIn => {
                self.follow(&p);
                changes.push(dir_change(&p));
                changes.push(p);
            }
            E::Deleted | E::MovedOut | E::Unmounted => {
                self.unwatch(&p);
                changes.push(dir_change(&p));
                changes.push(p);
            }
            E::Renamed => {
                self.unwatch(&p);
                changes.push(dir_change(&p));
                changes.push(p);
                if let Some(o) = o {
                    self.follow(&o);
                    changes.push(dir_change(&o));
                    changes.push(o);
                }
            }
            _ => return,
        }
        if self.stopped.get() || self.poll.borrow().is_some() {
            return; // switched to polling just now
        }
        let now = Instant::now();
        for c in changes {
            self.debounce.borrow_mut().push(c, now);
        }
        self.arm();
    }

    /// Wake up when the pending batch is due.
    fn arm(self: &Rc<Self>) {
        if self.timer.borrow().is_some() || self.stopped.get() {
            return;
        }
        let Some(at) = self.debounce.borrow().next_due() else { return };
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(at.saturating_duration_since(Instant::now()), move || {
            let Some(st) = me.upgrade() else { return };
            st.timer.borrow_mut().take();
            let due = st.debounce.borrow_mut().take_due(Instant::now());
            if let Some(changes) = due {
                st.apply_here(&changes);
            }
            st.arm();
        });
        *self.timer.borrow_mut() = Some(id);
    }

    /// Give up on monitors and poll the whole project every 2 s instead.
    fn poll_instead(self: &Rc<Self>, why: &str) {
        eprintln!("safyre-code: {why} in {}: checking for changes every 2 s instead", self.root);
        self.drop_monitors();
        self.debounce.borrow_mut().take_due(Instant::now() + MAX_WAIT);
        self.start_polling(Source::Local);
    }

    /// Changes found on this thread (local files: stamps are cheap here).
    fn apply_here(&self, changes: &[String]) {
        let plan = plan(changes, &self.tabs.paths(), &self.root);
        for d in &plan.dirs {
            self.tree.refresh_dir(d);
        }
        for p in plan.tabs {
            match self.fs.stamp(&p) {
                Ok(disk) => self.tabs.external(&p, disk),
                Err(e) => eprintln!("safyre-code: checking {p}: {e:#}"),
            }
        }
    }

    // ---- polling (servers, huge local projects) ----

    fn start_polling(self: &Rc<Self>, src: Source) {
        if self.poll.borrow().is_some() || self.stopped.get() {
            return;
        }
        let h = glib::spawn_future_local(poll_loop(Rc::downgrade(self), self.root.clone(), src));
        *self.poll.borrow_mut() = Some(h);
    }

    /// What a batch means: the folders the tree reads now (they are listed on
    /// the worker thread; the others are only marked to list later), and the
    /// open files to check, with the stamp each tab had. A tab saved or
    /// reloaded meanwhile is left alone: its own save compared with the disk.
    fn plan_work(&self, changes: &[String]) -> Work {
        let plan = plan(changes, &self.tabs.paths(), &self.root);
        let mut list = Vec::new();
        for d in plan.dirs {
            if self.tree.listed_now(&d) {
                list.push(d);
            } else {
                self.tree.refresh_dir(&d); // no reading: marks it for later
            }
        }
        let checks = plan.tabs.into_iter().map(|p| (p.clone(), self.tabs.loaded_stamp(&p))).collect();
        Work { list, checks }
    }

    fn apply_work(&self, work: Work, done: Done) {
        for (d, (got, gone)) in work.list.iter().zip(done.lists) {
            self.tree.show_listing(d, got, gone);
        }
        for ((p, before), d) in work.checks.into_iter().zip(done.stamps) {
            match d {
                Ok(d) if self.tabs.loaded_stamp(&p) == before && before.is_some() => self.tabs.external(&p, d),
                Ok(_) => {}
                Err(e) => eprintln!("safyre-code: checking {p}: {e:#}"),
            }
        }
    }

    /// Feed the reconnect rules; show the status, open the sign-in drop,
    /// save, or check now as they say.
    fn link(self: &Rc<Self>, ev: LinkEvent) {
        let Some(sv) = &self.server else { return };
        let mut l = sv.link.get();
        let was = l.status;
        let fx = l.step(ev);
        sv.link.set(l);
        if l.status != was {
            if l.status == Status::Fine {
                eprintln!("safyre-code: {} answers again", sv.conn.host());
            }
            // before the flush below: saving works again
            self.tabs.set_offline(l.status != Status::Fine);
            (sv.on_status)(l.status);
        }
        if fx.poll_now {
            sv.poke.set(true);
        }
        if fx.flush {
            self.tabs.flush_now();
        }
        if fx.open_sign_in {
            let me = Rc::downgrade(self);
            reconnect_interactive(&sv.app, sv.conn.host(), move |ok| {
                if let Some(st) = me.upgrade() {
                    st.link(LinkEvent::SignInDone(ok));
                }
            });
        }
    }

    /// A server check is starting: if it hangs (a connection gone silent),
    /// say so after [`SLOW_CHECK`] instead of waiting for ssh to give up.
    fn check_started(self: &Rc<Self>) {
        let Some(sv) = &self.server else { return };
        let n = sv.checks.get() + 1;
        sv.checks.set(n);
        let me = Rc::downgrade(self);
        glib::timeout_add_local_once(SLOW_CHECK, move || {
            let Some(st) = me.upgrade() else { return };
            if st.stopped.get() || st.server.as_ref().is_none_or(|sv| sv.checks.get() != n) {
                return;
            }
            if st.server.as_ref().is_some_and(|sv| sv.link.get().status == Status::Fine) {
                eprintln!("safyre-code: {} isn't answering", st.server.as_ref().map_or("", |sv| sv.conn.host()));
            }
            st.link(LinkEvent::Down);
        });
    }

    /// The check started last has answered (or failed).
    fn check_ended(&self) {
        if let Some(sv) = &self.server {
            sv.checks.set(sv.checks.get() + 1);
        }
    }

    /// A check worked: the server (if any) answers, and the project folder is
    /// there. Returns an extra change when the folder just came back.
    fn reached(self: &Rc<Self>) -> Option<String> {
        self.link(LinkEvent::Reached);
        self.folder_trouble.replace(false).then(|| format!("{}/", self.root))
    }

    /// A check failed. Returns changes to act on: the project folder, the
    /// first time it can't be read while the files are reachable (it then
    /// shows "Folder not found" and open files "Deleted").
    fn failed(self: &Rc<Self>, e: &anyhow::Error) -> Option<Vec<String>> {
        let folder = match &self.server {
            None => true,
            Some(_) => matches!(e.downcast_ref::<SshError>(), Some(SshError::Remote(_))),
        };
        if folder {
            // the connection is fine: no Reconnecting…
            self.link(LinkEvent::Reached);
            if !self.folder_trouble.replace(true) {
                eprintln!("safyre-code: checking {} for changes: {e:#}", self.root);
                return Some(vec![format!("{}/", self.root)]);
            }
            return None;
        }
        if self.server.as_ref().is_some_and(|sv| sv.link.get().status == Status::Fine) {
            eprintln!("safyre-code: lost {}: {e:#}", self.server.as_ref().map_or("", |sv| sv.conn.host()));
        }
        self.link(if needs_sign_in(e) { LinkEvent::NeedsSignIn } else { LinkEvent::Down });
        None
    }
}

/// Folders to list and open files to check on the worker thread.
struct Work {
    list: Vec<String>,
    checks: Vec<(String, Option<Stamp>)>,
}

/// What the worker thread found, in the same order as [`Work`].
struct Done {
    lists: Vec<(anyhow::Result<Vec<Entry>>, bool)>,
    stamps: Vec<anyhow::Result<Option<Stamp>>>,
}

fn now_ns() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

/// Ask what changed, act on it, wait; until the window goes (the handle is
/// aborted, or the state is gone).
async fn poll_loop(me: Weak<State>, root: String, src: Source) {
    // The first check looks back 2 s by this clock; every reply then moves
    // `since` onto the server's own clock (see `RemoteFs::changed_since`).
    // The first answer also relists the project folder and checks every open
    // file, which covers anything missed between opening and now.
    let mut since = Stamp { mtime_ns: now_ns() - 2_000_000_000, size: 0 };
    let mut first = true;
    let mut failures = 0u32;
    loop {
        if let Some(st) = me.upgrade() {
            st.check_started();
        }
        let (s, r) = (src.clone(), root.clone());
        let got = gio::spawn_blocking(move || s.fs().changed_since(&r, since))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the check stopped unexpectedly")));
        let Some(st) = me.upgrade() else { return };
        if st.stopped.get() {
            return;
        }
        st.check_ended();
        let changes = match got {
            Ok((mut changes, now)) => {
                since = now;
                failures = 0;
                if std::mem::take(&mut first) {
                    changes.push(format!("{root}/"));
                }
                changes.extend(st.reached());
                Some(changes)
            }
            Err(e) => {
                failures += 1;
                st.failed(&e)
            }
        };
        // a local check is cheap: a folder put back shows up within 2 s
        let wait = if failures == 0 || matches!(src, Source::Local) { POLL_EVERY } else { backoff(failures) };
        let work = changes.filter(|c| !c.is_empty()).map(|c| st.plan_work(&c));
        drop(st);
        if let Some(work) = work.filter(|w| !w.list.is_empty() || !w.checks.is_empty()) {
            let (s, r) = (src.clone(), root.clone());
            let (dirs, paths): (Vec<String>, Vec<String>) = (work.list.clone(), work.checks.iter().map(|(p, _)| p.clone()).collect());
            let done = gio::spawn_blocking(move || {
                let fs = s.fs();
                let lists = dirs
                    .iter()
                    .map(|d| {
                        let got = fs.list(d);
                        let gone = got.is_err() && trim_dir(d) == trim_dir(&r) && matches!(fs.stamp(d), Ok(None));
                        (got, gone)
                    })
                    .collect();
                Done { lists, stamps: paths.iter().map(|p| fs.stamp(p)).collect() }
            })
            .await;
            let Some(st) = me.upgrade() else { return };
            if st.stopped.get() {
                return;
            }
            if let Ok(done) = done {
                st.apply_work(work, done);
            }
        }
        if !nap(&me, wait).await {
            return;
        }
    }
}

/// Wait `d` (longer while the sign-in drop is open; shorter when poked).
/// False when the watcher is gone.
async fn nap(me: &Weak<State>, d: Duration) -> bool {
    const STEP: Duration = Duration::from_millis(250);
    let end = Instant::now() + d;
    loop {
        let Some(st) = me.upgrade() else { return false };
        if st.stopped.get() {
            return false;
        }
        let sv = st.server.as_ref();
        if sv.is_some_and(|sv| sv.poke.replace(false)) {
            return true;
        }
        let paused = sv.is_some_and(|sv| sv.link.get().signing_in);
        let now = Instant::now();
        if now >= end && !paused {
            return true;
        }
        drop(st);
        glib::timeout_future(if paused { STEP } else { (end - now).min(STEP) }).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn debounce_merges_bursts() {
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        let mut d = Debounce::new(ms(200), ms(1000));
        assert_eq!(d.next_due(), None);
        assert_eq!(d.take_due(t0), None);
        // a burst: one save writes, renames and touches the same file
        d.push("/p/a.js".into(), t0);
        d.push("/p/".into(), t0 + ms(50));
        d.push("/p/a.js".into(), t0 + ms(100));
        assert_eq!(d.next_due(), Some(t0 + ms(300)));
        assert_eq!(d.take_due(t0 + ms(250)), None, "still busy");
        assert_eq!(d.take_due(t0 + ms(300)), Some(v(&["/p/", "/p/a.js"])), "one merged batch");
        assert_eq!(d.take_due(t0 + ms(900)), None, "nothing left");
        assert_eq!(d.next_due(), None);
        // a file written every 100 ms still shows up at least once a second
        let t1 = t0 + ms(2000);
        let mut fired = Vec::new();
        for i in 0..25 {
            let now = t1 + ms(100 * i);
            d.push("/p/log.txt".into(), now);
            if let Some(b) = d.take_due(now) {
                fired.push((now - t1, b));
            }
        }
        assert_eq!(fired, vec![(ms(1000), v(&["/p/log.txt"])), (ms(2100), v(&["/p/log.txt"]))]);
    }

    #[test]
    fn backoff_doubles_to_thirty_seconds() {
        let s: Vec<u64> = (1..=7).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(s, vec![2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(backoff(0).as_secs(), 2);
        assert_eq!(backoff(u32::MAX).as_secs(), 30);
    }

    #[test]
    fn sign_in_is_asked_once_per_outage() {
        use LinkEvent::*;
        let mut l = Link::default();
        let open = |l: &mut Link, ev| l.step(ev).open_sign_in;
        assert!(!open(&mut l, Down));
        assert_eq!(l.status, Status::Reconnecting);
        assert!(l.step(Saved).poll_now, "a save got through while down: check now");
        assert!(open(&mut l, NeedsSignIn), "first time: the drop opens");
        assert!(!open(&mut l, NeedsSignIn), "already open");
        assert!(!open(&mut l, SignInPressed), "one at a time");
        let fx = l.step(SignInDone(false));
        assert_eq!((l.status, fx.poll_now), (Status::SignedOut, false));
        // closed by the owner: checks go on, the drop never reopens by itself
        for ev in [NeedsSignIn, Down, NeedsSignIn, Saved, NeedsSignIn] {
            assert!(!open(&mut l, ev), "{ev:?}");
            assert_eq!(l.status, Status::SignedOut, "{ev:?}");
        }
        assert!(open(&mut l, SignInPressed), "only Sign in… opens it again");
        assert_eq!(l.status, Status::Reconnecting);
        assert!(l.step(SignInDone(true)).poll_now);
        assert!(!open(&mut l, NeedsSignIn), "same outage: not again by itself");
        assert_eq!(l.status, Status::Reconnecting);
        let fx = l.step(Reached);
        assert_eq!((l.status, fx.flush), (Status::Fine, true));
        assert!(!l.step(Reached).flush, "only when coming back");
        assert!(!l.step(Saved).poll_now);
        assert!(open(&mut l, NeedsSignIn), "a new outage may ask once again");
    }

    #[test]
    fn changes_map_to_folders_and_tabs() {
        let open = v(&["/p/a.js", "/p/src/b.rs", "/p/src/deep/c.rs", "/q/other.rs"]);
        // a file edited in place: only its tab is checked, no folder relisted
        assert_eq!(plan(&v(&["/p/a.js", "/p/new.txt"]), &open, "/p"), Plan { dirs: vec![], tabs: v(&["/p/a.js"]) });
        // a folder whose list changed: relist it, check every open file under it
        // (a deleted sub-folder only shows up as its parent changing)
        assert_eq!(
            plan(&v(&["/p/src/", "/p/src/b.rs"]), &open, "/p"),
            Plan { dirs: v(&["/p/src"]), tabs: v(&["/p/src/b.rs", "/p/src/deep/c.rs"]) }
        );
        // the project folder itself (trailing slash on the root too)
        assert_eq!(plan(&v(&["/p/"]), &open, "/p/").dirs, v(&["/p"]));
        // the folder holding the project changed (project moved or deleted):
        // relist the project folder and check everything
        assert_eq!(
            plan(&v(&["/"]), &open, "/p"),
            Plan { dirs: v(&["/p"]), tabs: v(&["/p/a.js", "/p/src/b.rs", "/p/src/deep/c.rs"]) }
        );
        // other places are ignored
        assert_eq!(plan(&v(&["/q/", "/pp/", "/q/other.rs"]), &open, "/p"), Plan::default());
        // a project at /
        assert_eq!(plan(&v(&["/"]), &v(&["/a"]), "/"), Plan { dirs: v(&["/"]), tabs: v(&["/a"]) });
    }
}
