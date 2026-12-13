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
//!   leaves *Not connected* with a Sign in… bead instead of reopening. When the
//!   server answers again the unsaved tabs are saved.
//!
//! Changes are absolute paths; a folder whose list of entries changed ends in
//! `/` (as `ProjectFs::changed_since` reports them).

use crate::editor::view::EditorTabs;
use crate::fs::local::LocalFs;
use crate::fs::remote::RemoteFs;
use crate::fs::{ProjectFs, SKIP, Stamp};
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

// ---- watching ----

/// How the connection to a server is doing (for the window's header).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Fine,
    /// The server didn't answer: trying again.
    Reconnecting,
    /// ssh needs the owner and the sign-in drop was closed: wait for Sign in….
    SignedOut,
}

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
    status: Cell<Status>,
    /// The sign-in drop was offered in this outage: never again by itself.
    asked: Cell<bool>,
    /// …and the owner closed it.
    declined: Cell<bool>,
    signing_in: Cell<bool>,
    /// Poll now instead of finishing the wait (signed in again).
    poke: Cell<bool>,
    /// The server answers but the project folder can't be checked (gone).
    folder_trouble: Cell<bool>,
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
    server: Option<Server>,
}

/// Follows one project's files until [`Watcher::stop`] (the window closing).
pub struct Watcher {
    st: Rc<State>,
}

impl Watcher {
    /// A local project: GIO monitors (or polling past [`MAX_MONITORS`] folders).
    pub fn local(root: &str, fs: Rc<dyn ProjectFs>, tabs: EditorTabs, tree: FileTree) -> Watcher {
        let st = State::new(root, fs, tabs, tree, None);
        if !st.watch(&st.root.clone()) {
            st.too_many();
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
            status: Cell::new(Status::Fine),
            asked: Cell::new(false),
            declined: Cell::new(false),
            signing_in: Cell::new(false),
            poke: Cell::new(false),
            folder_trouble: Cell::new(false),
        };
        let st = State::new(root, fs, tabs, tree, Some(server));
        // a save getting through means the server is back: check now
        let me = Rc::downgrade(&st);
        st.tabs.connect_saved(move |_| {
            if let Some(st) = me.upgrade()
                && let Some(sv) = &st.server
                && sv.status.get() != Status::Fine
            {
                sv.poke.set(true);
            }
        });
        st.start_polling(Source::Server(conn));
        Watcher { st }
    }

    /// Open the sign-in drop again (the header's Sign in… bead).
    pub fn sign_in(&self) {
        self.st.sign_in();
    }

    /// Polling instead of monitors (a huge local project, or a server).
    pub fn polling(&self) -> bool {
        self.st.poll.borrow().is_some()
    }

    /// Stop now: monitors cancelled, no more polls (one already running on
    /// the worker thread finishes and its answer is dropped).
    pub fn stop(&self) {
        let st = &self.st;
        st.stopped.set(true);
        for (_, m) in st.monitors.borrow_mut().drain() {
            m.cancel();
        }
        if let Some(id) = st.timer.borrow_mut().take() {
            id.remove();
        }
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

    /// A folder appeared (made or moved in): follow it too.
    fn follow(self: &Rc<Self>, path: &str) {
        let name = path.rsplit('/').next().unwrap_or("");
        let is_dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        if is_dir && !SKIP.contains(&name) && under(path, &self.root) && !self.watch(path) {
            self.too_many();
        }
    }

    fn event(self: &Rc<Self>, file: &gio::File, other: Option<&gio::File>, ev: gio::FileMonitorEvent) {
        use gio::FileMonitorEvent as E;
        if self.stopped.get() {
            return;
        }
        let Some(p) = file.path().map(|p| p.to_string_lossy().into_owned()) else { return };
        let o = other.and_then(|f| f.path()).map(|p| p.to_string_lossy().into_owned());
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

    /// Too many folders for monitors: poll the whole project instead.
    fn too_many(self: &Rc<Self>) {
        eprintln!("safyre-code: more than {MAX_MONITORS} folders in {}: checking for changes every 2 s instead", self.root);
        for (_, m) in self.monitors.borrow_mut().drain() {
            m.cancel();
        }
        if let Some(id) = self.timer.borrow_mut().take() {
            id.remove();
        }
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
        if self.poll.borrow().is_some() {
            return;
        }
        let h = glib::spawn_future_local(poll_loop(Rc::downgrade(self), self.root.clone(), src));
        *self.poll.borrow_mut() = Some(h);
    }

    /// Relist the folders now; the open files to check, with the stamp each
    /// tab had (a tab saved or reloaded meanwhile is left alone: its own
    /// save already compared against the disk).
    fn plan_checks(&self, changes: &[String]) -> Vec<(String, Option<Stamp>)> {
        let plan = plan(changes, &self.tabs.paths(), &self.root);
        for d in &plan.dirs {
            self.tree.refresh_dir(d);
        }
        plan.tabs.into_iter().map(|p| (p.clone(), self.tabs.loaded_stamp(&p))).collect()
    }

    fn apply_checks(&self, checks: Vec<(String, Option<Stamp>)>, disk: Vec<anyhow::Result<Option<Stamp>>>) {
        for ((p, before), d) in checks.into_iter().zip(disk) {
            match d {
                Ok(d) if self.tabs.loaded_stamp(&p) == before && before.is_some() => self.tabs.external(&p, d),
                Ok(_) => {}
                Err(e) => eprintln!("safyre-code: checking {p}: {e:#}"),
            }
        }
    }

    fn set_status(&self, s: Status) {
        let Some(sv) = &self.server else { return };
        if sv.status.replace(s) != s {
            (sv.on_status)(s);
        }
    }

    /// A poll worked. Was the connection down? Then the unsaved tabs go now.
    fn reached(&self) {
        let Some(sv) = &self.server else { return };
        sv.asked.set(false);
        sv.declined.set(false);
        if sv.status.get() != Status::Fine {
            eprintln!("safyre-code: {} answers again", sv.conn.host());
            self.set_status(Status::Fine);
            self.tabs.flush_now();
        }
    }

    /// A poll failed. Returns changes to act on (the project folder, when the
    /// server answers but the folder can't be read: it shows as gone).
    fn failed(self: &Rc<Self>, e: &anyhow::Error) -> Option<Vec<String>> {
        let Some(sv) = &self.server else {
            eprintln!("safyre-code: checking {} for changes: {e:#}", self.root);
            return None;
        };
        if let Some(SshError::Remote(_)) = e.downcast_ref::<SshError>() {
            // the connection is fine: no Reconnecting…
            self.reached();
            if !sv.folder_trouble.replace(true) {
                eprintln!("safyre-code: checking {} for changes: {e:#}", self.root);
                return Some(vec![format!("{}/", self.root)]);
            }
            return None;
        }
        if sv.status.get() == Status::Fine {
            eprintln!("safyre-code: lost {}: {e:#}", sv.conn.host());
        }
        if needs_sign_in(e) && !sv.asked.get() {
            self.sign_in();
        } else {
            self.set_status(if sv.declined.get() { Status::SignedOut } else { Status::Reconnecting });
        }
        None
    }

    /// The sign-in drop (one per host; polling waits while it is open).
    fn sign_in(self: &Rc<Self>) {
        let Some(sv) = &self.server else { return };
        if sv.signing_in.replace(true) {
            return;
        }
        sv.asked.set(true);
        sv.declined.set(false);
        self.set_status(Status::Reconnecting);
        let me = Rc::downgrade(self);
        reconnect_interactive(&sv.app, sv.conn.host(), move |ok| {
            let Some(st) = me.upgrade() else { return };
            let Some(sv) = &st.server else { return };
            sv.signing_in.set(false);
            if ok {
                sv.poke.set(true);
            } else {
                sv.declined.set(true);
                st.set_status(Status::SignedOut);
            }
        });
    }
}

fn now_ns() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

/// Ask what changed, act on it, wait; until the window goes (the handle is
/// aborted, or the state is gone).
async fn poll_loop(me: Weak<State>, root: String, src: Source) {
    // first check: the last 2 s by this clock (a server clock that is far
    // off can only cost changes made in the first moments; after that the
    // server's own clock is used)
    let mut since = Stamp { mtime_ns: now_ns() - 2_000_000_000, size: 0 };
    let mut failures = 0u32;
    loop {
        let (s, r) = (src.clone(), root.clone());
        let got = gio::spawn_blocking(move || s.fs().changed_since(&r, since))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the check stopped unexpectedly")));
        let Some(st) = me.upgrade() else { return };
        if st.stopped.get() {
            return;
        }
        let changes = match got {
            Ok((mut changes, now)) => {
                since = now;
                failures = 0;
                if st.server.as_ref().is_some_and(|sv| sv.folder_trouble.replace(false)) {
                    changes.push(format!("{root}/")); // the folder is back
                }
                st.reached();
                Some(changes)
            }
            Err(e) => {
                failures += 1;
                st.failed(&e)
            }
        };
        let wait = if failures == 0 { POLL_EVERY } else { backoff(failures) };
        if let Some(changes) = changes.filter(|c| !c.is_empty()) {
            let checks = st.plan_checks(&changes);
            drop(st);
            if !checks.is_empty() {
                let (s, paths) = (src.clone(), checks.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>());
                let disk = gio::spawn_blocking(move || {
                    let fs = s.fs();
                    paths.iter().map(|p| fs.stamp(p)).collect::<Vec<_>>()
                })
                .await;
                let Some(st) = me.upgrade() else { return };
                if st.stopped.get() {
                    return;
                }
                if let Ok(disk) = disk {
                    st.apply_checks(checks, disk);
                }
            }
        } else {
            drop(st);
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
        let paused = sv.is_some_and(|sv| sv.signing_in.get());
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
