//! Editor tabs. This file is the GTK-free tab model: autosave timing, the
//! recovery copy, and what happens when a file changes outside. Nothing typed
//! is ever lost: unsaved text sits in the recovery store until a save really
//! lands, and neither side of a conflict is overwritten automatically.

pub mod find;
pub mod glow;
pub mod view;

use crate::conflict::{self, Action};
use crate::fs::{Changed, Expect, Kind, Loaded, ProjectFs, Stamp};
use crate::location::Location;
use crate::recovery::Recovery;
use crate::ssh::SshError;
use anyhow::{Result, anyhow};
use std::time::{Duration, Instant};

/// Quiet time after the last keystroke before autosave.
pub const AUTOSAVE_AFTER: Duration = Duration::from_secs(1);
/// Wait before retrying a save that failed (connection down).
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabState {
    Normal,
    /// Changed outside while we had unsaved edits: Keep mine / Use the new version.
    Conflict,
    /// Gone from disk; text kept until closed or saved (saving recreates it).
    Deleted,
    /// We can't write this file.
    ReadOnly,
    /// Binary or huge: no text.
    CantShow,
    /// Not valid UTF-8: shown lossy and read-only until the owner picks "Edit anyway".
    Lossy,
    /// Last save failed; text is in the recovery store (see `problem`).
    Unsaved,
}

/// Why the last save failed, in owner terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveProblem {
    /// Server unreachable or asking to log in again.
    Connection,
    DiskFull,
    Other,
}

#[derive(Debug, Clone)]
pub struct TabModel {
    /// Absolute, normalized.
    pub path: String,
    pub text: String,
    /// Stamp of the disk file we last read or wrote.
    pub loaded: Stamp,
    /// `Lossy` = not valid UTF-8 and not opened for editing: never written.
    /// `edit_anyway` turns it into `Text`.
    pub kind: Kind,
    /// Time of the last edit not yet saved (None = clean).
    pub dirty_since: Option<Instant>,
    pub state: TabState,
    pub read_only: bool,
    /// After a failed save, don't retry before this.
    pub retry_at: Option<Instant>,
    /// Set by a failed save.
    pub problem: Option<SaveProblem>,
    /// The last recovery copy failed: unsaved text exists only in this tab.
    pub backup_failed: bool,
    /// In Conflict because of recovered text, not an outside change: a check
    /// finding the disk unchanged must not end it (the owner still picks).
    pub restored: bool,
}

impl TabModel {
    pub fn from_loaded(path: &str, l: Loaded) -> TabModel {
        let mut t = TabModel {
            path: path.to_string(),
            text: l.text,
            loaded: l.stamp,
            kind: l.kind,
            dirty_since: None,
            state: TabState::Normal,
            read_only: l.read_only,
            retry_at: None,
            problem: None,
            backup_failed: false,
            restored: false,
        };
        t.state = t.resting_state();
        t
    }

    /// Recovered text for a file that no longer exists (deleted or renamed
    /// while it held unsaved text): a Deleted tab holding the text, as it was
    /// when the drop closed. Never autosaved; saving recreates the file, and
    /// if a file turns up there meanwhile the owner picks.
    pub fn recovered_missing(path: &str, text: String, now: Instant) -> TabModel {
        let l = Loaded { text, kind: Kind::Text, stamp: Stamp { mtime_ns: 0, size: 0 }, read_only: false };
        let mut t = TabModel::from_loaded(path, l);
        t.state = TabState::Deleted;
        t.restored = true;
        t.edited(now);
        t
    }

    pub fn open(path: &str, fs: &dyn ProjectFs) -> Result<TabModel> {
        Ok(TabModel::from_loaded(path, fs.read(path)?))
    }

    /// The state when nothing is going on.
    fn resting_state(&self) -> TabState {
        match self.kind {
            Kind::Binary | Kind::Huge => TabState::CantShow,
            _ if self.read_only => TabState::ReadOnly,
            Kind::Lossy => TabState::Lossy,
            Kind::Text => TabState::Normal,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty_since.is_some()
    }

    /// Whether the text may be changed in the view.
    pub fn editable(&self) -> bool {
        !matches!(self.state, TabState::ReadOnly | TabState::CantShow | TabState::Lossy)
    }

    /// The owner changed the text (call after updating `text`).
    pub fn edited(&mut self, now: Instant) {
        self.dirty_since = Some(now);
    }

    /// "Edit anyway" on a lossy file: from now on it saves as UTF-8.
    pub fn edit_anyway(&mut self) {
        if self.kind == Kind::Lossy {
            self.kind = Kind::Text;
            if self.state == TabState::Lossy {
                self.state = self.resting_state();
            }
        }
    }

    /// Whether autosave should save now: dirty, quiet for ≥ 1 s, and in a state
    /// where saving is automatic (never in Conflict or Deleted).
    pub fn due(&self, now: Instant) -> bool {
        let Some(since) = self.dirty_since else { return false };
        matches!(self.state, TabState::Normal | TabState::Unsaved)
            && self.kind == Kind::Text
            && now.saturating_duration_since(since) >= AUTOSAVE_AFTER
            && !self.waiting_to_retry(now)
    }

    /// A save failed recently; trying again now would only block on it.
    pub fn waiting_to_retry(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|r| now < r)
    }

    /// The tab can go away without losing text: clean, or its text is in the
    /// recovery store.
    pub fn safe_to_drop(&self) -> bool {
        !self.is_dirty() || !self.backup_failed
    }

    /// The server doesn't answer: put the unsaved text in the recovery store
    /// and say "reconnecting" instead of trying to save. Saving picks up
    /// again when it answers.
    pub fn hold(&mut self, rec: &Recovery, loc: &Location) -> Result<()> {
        if self.is_dirty() && matches!(self.state, TabState::Normal | TabState::Unsaved) {
            self.state = TabState::Unsaved;
            self.problem = Some(SaveProblem::Connection);
        }
        self.stash(rec, loc)
    }

    /// Put the unsaved text in the recovery store (for states that don't autosave).
    pub fn stash(&mut self, rec: &Recovery, loc: &Location) -> Result<()> {
        if self.is_dirty() { self.backup(rec, loc) } else { Ok(()) }
    }

    fn backup(&mut self, rec: &Recovery, loc: &Location) -> Result<()> {
        let r = rec.put(loc, &self.path, &self.text);
        self.backup_failed = r.is_err();
        r
    }

    /// Save if there is something to save; Ok(true) when the file was written.
    /// Recovery copy first; the write itself checks the disk still holds the
    /// version we loaded (one step, so an outside change is never
    /// overwritten). In Deleted state this recreates the file, only if none
    /// turned up meanwhile. Conflict, ReadOnly, CantShow and Lossy never write.
    pub fn save(&mut self, fs: &dyn ProjectFs, rec: &Recovery, loc: &Location) -> Result<bool> {
        match self.state {
            TabState::CantShow | TabState::ReadOnly | TabState::Lossy => {
                self.stash(rec, loc)?;
                return Ok(false);
            }
            TabState::Conflict => {
                self.stash(rec, loc)?;
                return Err(anyhow!("changed outside; choose Keep mine or Use the new version"));
            }
            TabState::Normal | TabState::Unsaved | TabState::Deleted => {}
        }
        if self.kind != Kind::Text || (!self.is_dirty() && self.state != TabState::Deleted) {
            return Ok(false);
        }
        let put = self.backup(rec, loc);
        let mut expect = if self.state == TabState::Deleted { Expect::Missing } else { Expect::Stamp(self.loaded) };
        // a second try only after the disk turned out to be fine after all
        for _ in 0..2 {
            let now = match fs.write(&self.path, self.text.as_bytes(), expect) {
                Ok(stamp) => {
                    self.landed(stamp, put, rec, loc);
                    return Ok(true);
                }
                Err(e) => match e.downcast_ref::<Changed>() {
                    Some(&Changed(now)) => now,
                    None => return Err(self.failed(e, put, loc)),
                },
            };
            match now {
                None if self.state != TabState::Deleted => {
                    self.state = TabState::Deleted;
                    return Err(with_put(anyhow!("deleted outside"), put));
                }
                // a deleted file put back just as we had it
                Some(d) if d == self.loaded => expect = Expect::Stamp(d),
                Some(d) if self.disk_matches(fs, d) => {
                    self.landed(d, put, rec, loc);
                    return Ok(true);
                }
                Some(_) => {
                    self.state = TabState::Conflict;
                    return Err(with_put(anyhow!("changed outside"), put));
                }
                // gone again while recreating it
                None => expect = Expect::Missing,
            }
        }
        // the file keeps changing under us: try again later
        Err(self.failed(anyhow!("changed outside while saving"), put, loc))
    }

    /// The disk changed under us but already holds exactly our text (e.g. a
    /// save that landed but whose reply was lost): adopt it, no conflict.
    fn disk_matches(&mut self, fs: &dyn ProjectFs, disk: Stamp) -> bool {
        match fs.read(&self.path) {
            Ok(l) if l.kind == Kind::Text && l.text == self.text && l.stamp == disk => {
                self.loaded = disk;
                true
            }
            _ => false,
        }
    }

    /// Our text is on disk with this stamp.
    fn landed(&mut self, stamp: Stamp, put: Result<()>, rec: &Recovery, loc: &Location) {
        if let Err(e) = put {
            // saved anyway, so nothing is lost; still worth knowing
            eprintln!("safyre-code: recovery copy of {} failed: {e:#}", self.path);
        }
        rec.take(loc, &self.path);
        self.loaded = stamp;
        self.dirty_since = None;
        self.retry_at = None;
        self.problem = None;
        self.backup_failed = false;
        self.restored = false;
        self.state = self.resting_state();
    }

    fn failed(&mut self, e: anyhow::Error, put: Result<()>, loc: &Location) -> anyhow::Error {
        self.state = TabState::Unsaved;
        self.problem = Some(problem_of(&e, loc));
        self.retry_at = Some(Instant::now() + RETRY_AFTER);
        with_put(e, put)
    }

    /// The note shown above the text, if any (owner-facing words).
    pub fn note(&self) -> Option<&'static str> {
        let no_backup = self.is_dirty() && self.backup_failed;
        Some(match self.state {
            TabState::Normal | TabState::Unsaved if no_backup => "Not saved yet — and no backup copy",
            TabState::Normal => return None,
            TabState::Conflict if no_backup => "Changed outside, and no backup copy of yours —",
            TabState::Conflict if self.restored => "Kept from last time —",
            TabState::Conflict => "Changed outside —",
            TabState::Deleted if no_backup => "Deleted — and no backup copy of your changes",
            TabState::Deleted => "Deleted",
            TabState::ReadOnly => "Read-only here",
            TabState::CantShow => "Can't show this file here",
            TabState::Lossy => "Some characters can't be shown here",
            TabState::Unsaved => match self.problem {
                Some(SaveProblem::Connection) => "Not saved yet — reconnecting…",
                Some(SaveProblem::DiskFull) => "Not saved yet — disk is full, trying again…",
                _ => "Not saved yet — trying again…",
            },
        })
    }

    /// Re-read from disk, dropping our text.
    fn reload(&mut self, fs: &dyn ProjectFs) -> Result<()> {
        let l = fs.read(&self.path)?;
        *self = TabModel::from_loaded(&self.path, l);
        Ok(())
    }

    /// The file's stamp on disk now (None = gone). On Reload `text` holds the new text.
    pub fn external(&mut self, disk: Option<Stamp>, fs: &dyn ProjectFs) -> Action {
        let a = conflict::decide(self.is_dirty(), disk, self.loaded);
        match a {
            Action::Nothing => {
                // the outside change went away again (restored file, reverted edit)
                if matches!(self.state, TabState::Conflict | TabState::Deleted) && !self.restored {
                    self.state = self.resting_state();
                }
            }
            Action::Reload => {
                if self.reload(fs).is_err() {
                    // gone again or unreachable: the next check tells
                    return Action::Nothing;
                }
            }
            Action::AskKeepOrUse => self.state = TabState::Conflict,
            Action::MarkDeleted => self.state = TabState::Deleted,
        }
        a
    }

    /// "Keep mine": write our text over the outside change.
    pub fn keep_mine(&mut self, fs: &dyn ProjectFs, rec: &Recovery, loc: &Location) -> Result<()> {
        let put = self.backup(rec, loc);
        match fs.write(&self.path, self.text.as_bytes(), Expect::Any) {
            Ok(stamp) => {
                self.landed(stamp, put, rec, loc);
                Ok(())
            }
            Err(e) => Err(self.failed(e, put, loc)),
        }
    }

    /// "Use the new version": drop our edits and reload from disk.
    pub fn use_new(&mut self, fs: &dyn ProjectFs, rec: &Recovery, loc: &Location) -> Result<()> {
        self.reload(fs)?;
        rec.take(loc, &self.path);
        Ok(())
    }

    /// Text from the recovery store for this file (reopened project). Same as
    /// the disk → the copy is dropped. Different → the owner picks: Keep mine /
    /// Use the new version. Files we can't write or show leave the copy where it is.
    pub fn restore(&mut self, text: String, now: Instant, rec: &Recovery, loc: &Location) {
        if matches!(self.state, TabState::ReadOnly | TabState::CantShow) || self.is_dirty() {
            return;
        }
        if text == self.text {
            rec.take(loc, &self.path);
            return;
        }
        self.edit_anyway();
        self.text = text;
        self.edited(now);
        self.state = TabState::Conflict;
        self.restored = true;
    }
}

fn problem_of(e: &anyhow::Error, loc: &Location) -> SaveProblem {
    let full = e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::StorageFull)
            || c.to_string().contains("No space left")
    });
    if full {
        return SaveProblem::DiskFull;
    }
    match e.downcast_ref::<SshError>() {
        Some(SshError::Remote(_)) => SaveProblem::Other,
        Some(_) => SaveProblem::Connection,
        None if loc.host().is_some() => SaveProblem::Connection,
        None => SaveProblem::Other,
    }
}

/// Mention a failed recovery copy alongside the main error.
fn with_put(e: anyhow::Error, put: Result<()>) -> anyhow::Error {
    match put {
        Ok(()) => e,
        Err(p) => e.context(format!("and the recovery copy failed too: {p:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::local::LocalFs;
    use crate::fs::Entry;
    use std::path::Path;

    struct Fixture {
        _d: tempfile::TempDir,
        rec: Recovery,
        loc: Location,
        f: String,
    }

    fn fixture(content: &[u8]) -> Fixture {
        let d = tempfile::tempdir().unwrap();
        let proj = d.path().join("proj");
        std::fs::create_dir(&proj).unwrap();
        let f = proj.join("a.txt");
        std::fs::write(&f, content).unwrap();
        Fixture {
            rec: Recovery::new(d.path().join("rec")),
            loc: Location::Local(proj),
            f: f.to_string_lossy().into_owned(),
            _d: d,
        }
    }

    fn disk(f: &str) -> Vec<u8> {
        std::fs::read(f).unwrap()
    }

    /// Reads work, writes fail with the given error (e.g. a server whose
    /// connection just dropped).
    struct FailFs(fn() -> anyhow::Error);
    const DOWN: FailFs = FailFs(|| SshError::Down.into());
    impl ProjectFs for FailFs {
        fn list(&self, d: &str) -> Result<Vec<Entry>> {
            LocalFs.list(d)
        }
        fn read(&self, p: &str) -> Result<Loaded> {
            LocalFs.read(p)
        }
        fn write(&self, _: &str, _: &[u8], _: Expect) -> Result<Stamp> {
            Err(self.0())
        }
        fn create_dir(&self, _: &str) -> Result<()> {
            Err(SshError::Down.into())
        }
        fn rename(&self, _: &str, _: &str) -> Result<()> {
            Err(SshError::Down.into())
        }
        fn remove(&self, _: &str) -> Result<()> {
            Err(SshError::Down.into())
        }
        fn changed_since(&self, r: &str, s: Stamp) -> Result<(Vec<String>, Stamp)> {
            LocalFs.changed_since(r, s)
        }
        fn stamp(&self, p: &str) -> Result<Option<Stamp>> {
            LocalFs.stamp(p)
        }
    }

    #[test]
    fn tick_saves_after_1s() {
        let x = fixture(b"hello\n");
        let t0 = Instant::now();
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        assert_eq!((tab.state, tab.kind, tab.text.as_str()), (TabState::Normal, Kind::Text, "hello\n"));
        assert!(!tab.due(t0));
        tab.text = "hello world\n".into();
        tab.edited(t0);
        assert!(!tab.due(t0 + Duration::from_millis(500)));
        // typing again restarts the wait
        tab.edited(t0 + Duration::from_millis(500));
        assert!(!tab.due(t0 + Duration::from_millis(1400)));
        assert!(tab.due(t0 + Duration::from_millis(1500)));
        assert!(tab.save(&LocalFs, &x.rec, &x.loc).unwrap(), "wrote");
        assert_eq!(disk(&x.f), b"hello world\n");
        assert!(!tab.save(&LocalFs, &x.rec, &x.loc).unwrap(), "nothing to write when clean");
        assert_eq!(tab.dirty_since, None);
        assert_eq!(tab.state, TabState::Normal);
        assert!(!tab.due(t0 + Duration::from_secs(10)));
        assert_eq!(Some(tab.loaded), LocalFs.stamp(&x.f).unwrap());
        assert!(x.rec.list(&x.loc).is_empty(), "recovery removed after a real save");
    }

    #[test]
    fn failed_save_keeps_recovery() {
        let x = fixture(b"theirs\n");
        let t0 = Instant::now();
        let mut tab = TabModel::open(&x.f, &DOWN).unwrap();
        tab.text = "mine\n".into();
        tab.edited(t0);
        let err = tab.save(&DOWN, &x.rec, &x.loc).unwrap_err();
        assert!(matches!(err.downcast_ref::<SshError>(), Some(SshError::Down)), "{err:#}");
        assert_eq!(tab.state, TabState::Unsaved);
        assert_eq!(tab.note(), Some("Not saved yet — reconnecting…"));
        assert!(tab.safe_to_drop(), "text is in the recovery store");
        assert!(tab.is_dirty());
        assert_eq!(tab.text, "mine\n");
        assert_eq!(disk(&x.f), b"theirs\n");
        assert_eq!(x.rec.list(&x.loc), [(x.f.clone(), "mine\n".to_string())]);
        // no hammering a dead connection
        assert!(!tab.due(Instant::now()));
        assert!(tab.due(Instant::now() + RETRY_AFTER + AUTOSAVE_AFTER));
        // connection back: saved, recovery gone
        tab.save(&LocalFs, &x.rec, &x.loc).unwrap();
        assert_eq!(disk(&x.f), b"mine\n");
        assert_eq!(tab.state, TabState::Normal);
        assert!(!tab.is_dirty());
        assert!(x.rec.list(&x.loc).is_empty());
    }

    #[test]
    fn clean_tab_reloads_on_external_change() {
        let x = fixture(b"one\n");
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        std::fs::write(&x.f, "one\ntwo, from outside\n").unwrap();
        let st = LocalFs.stamp(&x.f).unwrap();
        assert_eq!(tab.external(st, &LocalFs), Action::Reload);
        assert_eq!(tab.text, "one\ntwo, from outside\n");
        assert_eq!(Some(tab.loaded), st);
        assert_eq!(tab.state, TabState::Normal);
        assert!(!tab.is_dirty());
        assert_eq!(tab.external(st, &LocalFs), Action::Nothing);
    }

    #[test]
    fn dirty_tab_asks_on_external_change() {
        let x = fixture(b"base\n");
        let t0 = Instant::now();
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        tab.text = "mine\n".into();
        tab.edited(t0);
        std::fs::write(&x.f, "theirs, longer\n").unwrap();
        let st = LocalFs.stamp(&x.f).unwrap();
        assert_eq!(tab.external(st, &LocalFs), Action::AskKeepOrUse);
        assert_eq!(tab.state, TabState::Conflict);
        assert_eq!(tab.text, "mine\n");
        assert!(!tab.due(t0 + Duration::from_secs(60)), "never autosaves over a conflict");
        // "Use the new version"
        tab.use_new(&LocalFs, &x.rec, &x.loc).unwrap();
        assert_eq!((tab.state, tab.text.as_str()), (TabState::Normal, "theirs, longer\n"));
        assert!(!tab.is_dirty());
        assert!(x.rec.list(&x.loc).is_empty());
        // again, "Keep mine"
        tab.text = "mine again\n".into();
        tab.edited(t0);
        std::fs::write(&x.f, "theirs, second time\n").unwrap();
        let st = LocalFs.stamp(&x.f).unwrap();
        assert_eq!(tab.external(st, &LocalFs), Action::AskKeepOrUse);
        tab.keep_mine(&LocalFs, &x.rec, &x.loc).unwrap();
        assert_eq!(disk(&x.f), b"mine again\n");
        assert_eq!(tab.state, TabState::Normal);
        assert!(!tab.is_dirty());
        assert_eq!(Some(tab.loaded), LocalFs.stamp(&x.f).unwrap());
        assert!(x.rec.list(&x.loc).is_empty());
    }

    #[test]
    fn deleted_then_saved_recreates() {
        let x = fixture(b"keep me\n");
        let t0 = Instant::now();
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        std::fs::remove_file(&x.f).unwrap();
        assert_eq!(tab.external(None, &LocalFs), Action::MarkDeleted);
        assert_eq!((tab.state, tab.text.as_str()), (TabState::Deleted, "keep me\n"));
        tab.text = "keep me, edited\n".into();
        tab.edited(t0);
        assert!(!tab.due(t0 + Duration::from_secs(60)), "autosave doesn't bring deleted files back");
        tab.save(&LocalFs, &x.rec, &x.loc).unwrap();
        assert_eq!(disk(&x.f), b"keep me, edited\n");
        assert_eq!(tab.state, TabState::Normal);
        assert!(!tab.is_dirty());
        assert!(x.rec.list(&x.loc).is_empty());
    }

    #[test]
    fn lossy_not_saved_unless_edited() {
        let x = fixture(b"caf\xe9\n");
        let before = LocalFs.stamp(&x.f).unwrap();
        let t0 = Instant::now();
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        assert_eq!((tab.kind, tab.state), (Kind::Lossy, TabState::Lossy));
        assert!(!tab.editable(), "read-only until the owner says Edit anyway");
        assert_eq!(tab.note(), Some("Some characters can't be shown here"));
        assert!(!tab.due(t0 + Duration::from_secs(60)));
        assert!(!tab.save(&LocalFs, &x.rec, &x.loc).unwrap());
        // a stray change (shouldn't happen: the view is read-only) still never writes
        tab.edited(t0);
        assert_eq!(tab.kind, Kind::Lossy);
        assert!(!tab.due(t0 + Duration::from_secs(60)));
        assert!(!tab.save(&LocalFs, &x.rec, &x.loc).unwrap());
        assert_eq!(disk(&x.f), b"caf\xe9\n", "never re-encoded without a change");
        assert_eq!(LocalFs.stamp(&x.f).unwrap(), before);
        // "Edit anyway": now it's the owner's to change, saved as UTF-8
        tab.edit_anyway();
        assert_eq!((tab.kind, tab.state), (Kind::Text, TabState::Normal));
        assert!(tab.editable());
        assert_eq!(tab.note(), None);
        tab.text = "café\n".into();
        tab.edited(t0);
        assert!(tab.due(t0 + AUTOSAVE_AFTER));
        assert!(tab.save(&LocalFs, &x.rec, &x.loc).unwrap());
        assert_eq!(disk(&x.f), "café\n".as_bytes());
    }

    #[test]
    fn failed_save_without_backup_keeps_tab() {
        let x = fixture(b"theirs\n");
        // a recovery root that can't be created (a file is in the way), like a full disk
        let blocker = x._d.path().join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let rec = Recovery::new(blocker.join("rec"));
        let mut tab = TabModel::open(&x.f, &DOWN).unwrap();
        tab.text = "mine\n".into();
        tab.edited(Instant::now());
        let err = tab.save(&DOWN, &rec, &x.loc).unwrap_err();
        assert!(format!("{err:#}").contains("recovery copy failed"), "{err:#}");
        assert_eq!(tab.state, TabState::Unsaved);
        assert!(tab.backup_failed);
        assert!(!tab.safe_to_drop(), "closing now would lose the text");
        assert_eq!(tab.note(), Some("Not saved yet — and no backup copy"));
        assert!(tab.stash(&rec, &x.loc).is_err());
        assert!(!tab.safe_to_drop());
        // the backup store works again: safe to drop, normal note
        tab.stash(&x.rec, &x.loc).unwrap();
        assert!(tab.safe_to_drop());
        assert_eq!(tab.note(), Some("Not saved yet — reconnecting…"));
        // and a real save clears everything
        assert!(tab.save(&LocalFs, &rec, &x.loc).unwrap());
        assert!(!tab.backup_failed && tab.safe_to_drop() && tab.note().is_none());
    }

    #[test]
    fn unsaved_note_names_the_problem() {
        let x = fixture(b"a\n");
        let remote = Location::Remote { host: "web".into(), path: "/srv".into() };
        let rec = Recovery::new(x._d.path().join("rec2"));
        let cases: [(FailFs, &Location, &str); 5] = [
            (DOWN, &x.loc, "Not saved yet — reconnecting…"),
            (FailFs(|| std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()), &x.loc, "Not saved yet — trying again…"),
            (FailFs(|| std::io::Error::from(std::io::ErrorKind::StorageFull).into()), &x.loc, "Not saved yet — disk is full, trying again…"),
            (FailFs(|| anyhow!("unexpected reply")), &remote, "Not saved yet — reconnecting…"),
            (FailFs(|| SshError::Remote("mv: permission denied".into()).into()), &remote, "Not saved yet — trying again…"),
        ];
        for (fs, loc, want) in cases {
            let mut tab = TabModel::open(&x.f, &fs).unwrap();
            tab.text = "b\n".into();
            tab.edited(Instant::now());
            assert!(tab.save(&fs, &rec, loc).is_err());
            assert_eq!(tab.note(), Some(want));
            rec.take(loc, &x.f);
        }
    }

    #[test]
    fn restore_recovered_text() {
        let x = fixture(b"disk\n");
        let now = Instant::now();
        // same as disk: the copy just goes
        x.rec.put(&x.loc, &x.f, "disk\n").unwrap();
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        tab.restore("disk\n".into(), now, &x.rec, &x.loc);
        assert!(!tab.is_dirty() && x.rec.list(&x.loc).is_empty());
        // different: the owner chooses
        tab.restore("mine\n".into(), now, &x.rec, &x.loc);
        assert_eq!((tab.state, tab.text.as_str()), (TabState::Conflict, "mine\n"));
        assert!(tab.is_dirty());
        assert_eq!(tab.note(), Some("Kept from last time —"));
        // the watcher finding the file unchanged doesn't pick for the owner
        let disk_now = LocalFs.stamp(&x.f).unwrap();
        assert_eq!(tab.external(disk_now, &LocalFs), crate::conflict::Action::Nothing);
        assert_eq!(tab.state, TabState::Conflict);
        assert!(!tab.due(now + std::time::Duration::from_secs(5)));
        // Keep mine writes it and ends the choice
        tab.keep_mine(&LocalFs, &x.rec, &x.loc).unwrap();
        assert_eq!((tab.state, tab.restored), (TabState::Normal, false));
        assert_eq!(disk(&x.f), b"mine\n");
        // read-only files keep their copy in the store and stay read-only
        let mut l = LocalFs.read(&x.f).unwrap();
        l.read_only = true;
        let mut ro = TabModel::from_loaded(&x.f, l);
        x.rec.put(&x.loc, &x.f, "kept\n").unwrap();
        ro.restore("kept\n".into(), now, &x.rec, &x.loc);
        assert_eq!((ro.state, ro.text.as_str()), (TabState::ReadOnly, "mine\n"));
        assert_eq!(x.rec.list(&x.loc).len(), 1);
    }

    #[test]
    fn save_refuses_when_disk_changed() {
        let x = fixture(b"base\n");
        let t0 = Instant::now();
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        tab.text = "mine\n".into();
        tab.edited(t0);
        // changed outside, and the poller hasn't told us yet
        std::fs::write(&x.f, "theirs, racing\n").unwrap();
        assert!(tab.save(&LocalFs, &x.rec, &x.loc).is_err());
        assert_eq!(tab.state, TabState::Conflict);
        assert_eq!(disk(&x.f), b"theirs, racing\n");
        assert_eq!(x.rec.list(&x.loc), [(x.f.clone(), "mine\n".to_string())]);
        assert_eq!(tab.text, "mine\n");

        // vanished before the save
        let y = fixture(b"base\n");
        let mut tab = TabModel::open(&y.f, &LocalFs).unwrap();
        tab.text = "mine\n".into();
        tab.edited(t0);
        std::fs::remove_file(&y.f).unwrap();
        assert!(tab.save(&LocalFs, &y.rec, &y.loc).is_err());
        assert_eq!(tab.state, TabState::Deleted);
        assert!(!Path::new(&y.f).exists(), "not silently recreated");
        assert_eq!(y.rec.list(&y.loc).len(), 1);
        // an explicit save in Deleted recreates it
        tab.save(&LocalFs, &y.rec, &y.loc).unwrap();
        assert_eq!(disk(&y.f), b"mine\n");
        assert!(y.rec.list(&y.loc).is_empty());
    }

    /// LocalFs, but `outside` runs to the file just before each write: an
    /// outside edit landing after our last look at the disk.
    struct Racing<F: Fn(&str)>(F);
    impl<F: Fn(&str)> ProjectFs for Racing<F> {
        fn list(&self, d: &str) -> Result<Vec<Entry>> {
            LocalFs.list(d)
        }
        fn read(&self, p: &str) -> Result<Loaded> {
            LocalFs.read(p)
        }
        fn write(&self, p: &str, b: &[u8], e: Expect) -> Result<Stamp> {
            (self.0)(p);
            LocalFs.write(p, b, e)
        }
        fn create_dir(&self, p: &str) -> Result<()> {
            LocalFs.create_dir(p)
        }
        fn rename(&self, a: &str, b: &str) -> Result<()> {
            LocalFs.rename(a, b)
        }
        fn remove(&self, p: &str) -> Result<()> {
            LocalFs.remove(p)
        }
        fn changed_since(&self, r: &str, s: Stamp) -> Result<(Vec<String>, Stamp)> {
            LocalFs.changed_since(r, s)
        }
        fn stamp(&self, p: &str) -> Result<Option<Stamp>> {
            LocalFs.stamp(p)
        }
    }

    #[test]
    fn save_never_overwrites_a_change_landing_mid_save() {
        let x = fixture(b"base\n");
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        tab.text = "mine\n".into();
        tab.edited(Instant::now());
        let theirs = Racing(|p: &str| std::fs::write(p, "theirs, from the terminal\n").unwrap());
        assert!(tab.save(&theirs, &x.rec, &x.loc).is_err());
        assert_eq!(tab.state, TabState::Conflict);
        assert_eq!(disk(&x.f), b"theirs, from the terminal\n");
        assert_eq!(x.rec.list(&x.loc), [(x.f.clone(), "mine\n".to_string())]);
        // deleted mid-save: Deleted, not recreated
        let y = fixture(b"base\n");
        let mut tab = TabModel::open(&y.f, &LocalFs).unwrap();
        tab.text = "mine\n".into();
        tab.edited(Instant::now());
        let gone = Racing(|p: &str| std::fs::remove_file(p).unwrap());
        assert!(tab.save(&gone, &y.rec, &y.loc).is_err());
        assert_eq!(tab.state, TabState::Deleted);
        assert!(!Path::new(&y.f).exists());
        // recreating, and a file turns up meanwhile: the owner picks
        let other = Racing(|p: &str| std::fs::write(p, "someone else's\n").unwrap());
        assert!(tab.save(&other, &y.rec, &y.loc).is_err());
        assert_eq!(tab.state, TabState::Conflict);
        assert_eq!(disk(&y.f), b"someone else's\n");
        // the change already holds exactly our text (a lost reply): adopted
        let z = fixture(b"base\n");
        let mut tab = TabModel::open(&z.f, &LocalFs).unwrap();
        tab.text = "mine\n".into();
        tab.edited(Instant::now());
        let same = Racing(|p: &str| {
            if std::fs::read(p).unwrap() == b"base\n" {
                std::fs::write(p, "mine\n").unwrap();
            }
        });
        assert!(tab.save(&same, &z.rec, &z.loc).unwrap());
        assert_eq!((tab.state, tab.is_dirty()), (TabState::Normal, false));
        assert_eq!(Some(tab.loaded), LocalFs.stamp(&z.f).unwrap());
        assert!(z.rec.list(&z.loc).is_empty());
    }

    #[test]
    fn hold_keeps_text_without_saving() {
        let x = fixture(b"base\n");
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        tab.hold(&x.rec, &x.loc).unwrap();
        assert_eq!((tab.state, tab.note()), (TabState::Normal, None), "clean tabs stay as they are");
        tab.text = "mine\n".into();
        tab.edited(Instant::now());
        tab.hold(&x.rec, &x.loc).unwrap();
        assert_eq!(tab.state, TabState::Unsaved);
        assert_eq!(tab.note(), Some("Not saved yet — reconnecting…"));
        assert_eq!(disk(&x.f), b"base\n");
        assert_eq!(x.rec.list(&x.loc), [(x.f.clone(), "mine\n".to_string())]);
        assert!(tab.safe_to_drop());
        // a conflict stays a conflict
        let mut c = TabModel::open(&x.f, &LocalFs).unwrap();
        c.text = "other\n".into();
        c.edited(Instant::now());
        c.state = TabState::Conflict;
        c.hold(&x.rec, &x.loc).unwrap();
        assert_eq!(c.state, TabState::Conflict);
        // back online: the held tab saves as usual
        assert!(tab.due(Instant::now() + AUTOSAVE_AFTER));
        assert!(tab.save(&LocalFs, &x.rec, &x.loc).unwrap());
        assert_eq!(disk(&x.f), b"mine\n");
        assert_eq!((tab.state, tab.note()), (TabState::Normal, None));
    }

    #[test]
    fn recovered_text_for_a_missing_file() {
        let x = fixture(b"x\n");
        std::fs::remove_file(&x.f).unwrap();
        let t0 = Instant::now();
        let mut tab = TabModel::recovered_missing(&x.f, "kept\n".into(), t0);
        assert_eq!((tab.state, tab.text.as_str(), tab.note()), (TabState::Deleted, "kept\n", Some("Deleted")));
        assert!(tab.is_dirty() && tab.editable());
        // never autosaved, and the watcher keeps it Deleted
        assert!(!tab.due(t0 + Duration::from_secs(60)));
        assert_eq!(tab.external(None, &LocalFs), Action::MarkDeleted);
        assert_eq!(tab.state, TabState::Deleted);
        assert!(!Path::new(&x.f).exists());
        // closing again keeps it in the store
        tab.stash(&x.rec, &x.loc).unwrap();
        assert_eq!(x.rec.list(&x.loc), [(x.f.clone(), "kept\n".to_string())]);
        // Ctrl/Super+S recreates the file
        assert!(tab.save(&LocalFs, &x.rec, &x.loc).unwrap());
        assert_eq!(disk(&x.f), b"kept\n");
        assert!(x.rec.list(&x.loc).is_empty());
        assert_eq!(tab.state, TabState::Normal);

        // a file that turned up there meanwhile is never overwritten
        let y = fixture(b"someone else's\n");
        let mut tab = TabModel::recovered_missing(&y.f, "kept\n".into(), t0);
        assert!(tab.save(&LocalFs, &y.rec, &y.loc).is_err());
        assert_eq!(tab.state, TabState::Conflict);
        assert_eq!(tab.note(), Some("Kept from last time —"));
        assert_eq!(disk(&y.f), b"someone else's\n");
    }

    #[test]
    fn read_only_and_cant_show_never_write() {
        let x = fixture(b"\0\x01binary");
        let mut tab = TabModel::open(&x.f, &LocalFs).unwrap();
        assert_eq!(tab.state, TabState::CantShow);
        assert!(!tab.editable());
        tab.edited(Instant::now());
        assert!(!tab.due(Instant::now() + Duration::from_secs(60)));
        assert!(!tab.save(&LocalFs, &x.rec, &x.loc).unwrap());
        assert_eq!(disk(&x.f), b"\0\x01binary");
        let y = fixture(b"locked\n");
        let mut l = LocalFs.read(&y.f).unwrap();
        l.read_only = true;
        let mut tab = TabModel::from_loaded(&y.f, l);
        assert_eq!(tab.state, TabState::ReadOnly);
        assert!(!tab.editable());
        tab.text = "x".into();
        tab.edited(Instant::now());
        assert!(!tab.due(Instant::now() + Duration::from_secs(60)));
        assert!(!tab.save(&LocalFs, &y.rec, &y.loc).unwrap());
        assert_eq!(disk(&y.f), b"locked\n");
    }
}
