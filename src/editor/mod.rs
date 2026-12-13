//! Editor tabs. This file is the GTK-free tab model: autosave timing, the
//! recovery copy, and what happens when a file changes outside. Nothing typed
//! is ever lost: unsaved text sits in the recovery store until a save really
//! lands, and neither side of a conflict is overwritten automatically.

pub mod glow;
pub mod view;

use crate::conflict::{self, Action};
use crate::fs::{Kind, Loaded, ProjectFs, Stamp};
use crate::location::Location;
use crate::recovery::Recovery;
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
    /// Last save failed; text is in the recovery store.
    Unsaved,
}

#[derive(Debug, Clone)]
pub struct TabModel {
    /// Absolute, normalized.
    pub path: String,
    pub text: String,
    /// Stamp of the disk file we last read or wrote.
    pub loaded: Stamp,
    /// `Lossy` means "not valid UTF-8 and not edited yet": such a tab never writes.
    /// The first edit turns it into `Text` (the owner chose to change it).
    pub kind: Kind,
    /// Time of the last edit not yet saved (None = clean).
    pub dirty_since: Option<Instant>,
    pub state: TabState,
    pub read_only: bool,
    /// After a failed save, don't retry before this.
    pub retry_at: Option<Instant>,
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
        };
        t.state = t.resting_state();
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
            _ => TabState::Normal,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty_since.is_some()
    }

    /// The owner changed the text (call after updating `text`).
    pub fn edited(&mut self, now: Instant) {
        self.dirty_since = Some(now);
        if self.kind == Kind::Lossy {
            // an explicit change: from now on it saves as UTF-8
            self.kind = Kind::Text;
        }
    }

    /// Whether autosave should save now: dirty, quiet for ≥ 1 s, and in a state
    /// where saving is automatic (never in Conflict or Deleted).
    pub fn due(&self, now: Instant) -> bool {
        let Some(since) = self.dirty_since else { return false };
        matches!(self.state, TabState::Normal | TabState::Unsaved)
            && self.kind == Kind::Text
            && now.saturating_duration_since(since) >= AUTOSAVE_AFTER
            && self.retry_at.is_none_or(|r| now >= r)
    }

    /// Put the unsaved text in the recovery store (for states that don't autosave).
    pub fn stash(&self, rec: &Recovery, loc: &Location) -> Result<()> {
        if self.is_dirty() { rec.put(loc, &self.path, &self.text) } else { Ok(()) }
    }

    /// Save if there is something to save. Recovery copy first; the disk is
    /// re-checked right before writing so an outside change is never overwritten.
    /// In Deleted state this recreates the file. Conflict, ReadOnly and
    /// CantShow never write; an unedited lossy file never writes.
    pub fn save(&mut self, fs: &dyn ProjectFs, rec: &Recovery, loc: &Location) -> Result<()> {
        match self.state {
            TabState::CantShow | TabState::ReadOnly => {
                self.stash(rec, loc)?;
                return Ok(());
            }
            TabState::Conflict => {
                self.stash(rec, loc)?;
                return Err(anyhow!("changed outside; choose Keep mine or Use the new version"));
            }
            TabState::Normal | TabState::Unsaved | TabState::Deleted => {}
        }
        if self.kind != Kind::Text || (!self.is_dirty() && self.state != TabState::Deleted) {
            return Ok(());
        }
        let put = rec.put(loc, &self.path, &self.text);
        // never write over something we haven't seen
        let disk = match fs.stamp(&self.path) {
            Ok(d) => d,
            Err(e) => return Err(self.failed(e, put)),
        };
        match disk {
            None if self.state != TabState::Deleted => {
                self.state = TabState::Deleted;
                return Err(with_put(anyhow!("deleted outside"), put));
            }
            Some(d) if d != self.loaded && !self.disk_matches(fs, d) => {
                self.state = TabState::Conflict;
                return Err(with_put(anyhow!("changed outside"), put));
            }
            _ => {}
        }
        self.write(fs, rec, loc, put)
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

    fn write(&mut self, fs: &dyn ProjectFs, rec: &Recovery, loc: &Location, put: Result<()>) -> Result<()> {
        match fs.write(&self.path, self.text.as_bytes()) {
            Ok(stamp) => {
                if let Err(e) = put {
                    // saved anyway, so nothing is lost; still worth knowing
                    eprintln!("safyre-code: recovery copy of {} failed: {e:#}", self.path);
                }
                rec.take(loc, &self.path);
                self.loaded = stamp;
                self.dirty_since = None;
                self.retry_at = None;
                self.state = self.resting_state();
                Ok(())
            }
            Err(e) => Err(self.failed(e, put)),
        }
    }

    fn failed(&mut self, e: anyhow::Error, put: Result<()>) -> anyhow::Error {
        self.state = TabState::Unsaved;
        self.retry_at = Some(Instant::now() + RETRY_AFTER);
        with_put(e, put)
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
                if matches!(self.state, TabState::Conflict | TabState::Deleted) {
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
        let put = rec.put(loc, &self.path, &self.text);
        self.write(fs, rec, loc, put)
    }

    /// "Use the new version": drop our edits and reload from disk.
    pub fn use_new(&mut self, fs: &dyn ProjectFs, rec: &Recovery, loc: &Location) -> Result<()> {
        self.reload(fs)?;
        rec.take(loc, &self.path);
        Ok(())
    }

    /// Text from the recovery store for this file (reopened project). If it
    /// differs from the disk, the owner picks: Keep mine / Use the new version.
    pub fn restore(&mut self, text: String, now: Instant) {
        if text != self.text {
            self.text = text;
            self.edited(now);
            self.state = TabState::Conflict;
        }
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
    use crate::ssh::SshError;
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

    /// Like a server whose connection just dropped: reads work from the cache, writes fail.
    struct DownFs;
    impl ProjectFs for DownFs {
        fn list(&self, d: &str) -> Result<Vec<Entry>> {
            LocalFs.list(d)
        }
        fn read(&self, p: &str) -> Result<Loaded> {
            LocalFs.read(p)
        }
        fn write(&self, _: &str, _: &[u8]) -> Result<Stamp> {
            Err(SshError::Down.into())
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
        tab.save(&LocalFs, &x.rec, &x.loc).unwrap();
        assert_eq!(disk(&x.f), b"hello world\n");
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
        let mut tab = TabModel::open(&x.f, &DownFs).unwrap();
        tab.text = "mine\n".into();
        tab.edited(t0);
        let err = tab.save(&DownFs, &x.rec, &x.loc).unwrap_err();
        assert!(matches!(err.downcast_ref::<SshError>(), Some(SshError::Down)), "{err:#}");
        assert_eq!(tab.state, TabState::Unsaved);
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
        assert_eq!(tab.kind, Kind::Lossy);
        assert!(!tab.due(t0 + Duration::from_secs(60)));
        tab.save(&LocalFs, &x.rec, &x.loc).unwrap();
        assert_eq!(disk(&x.f), b"caf\xe9\n", "never re-encoded without a change");
        assert_eq!(LocalFs.stamp(&x.f).unwrap(), before);
        // the owner edits: now it's theirs to save, as UTF-8
        tab.text = "café\n".into();
        tab.edited(t0);
        assert_eq!(tab.kind, Kind::Text);
        assert!(tab.due(t0 + AUTOSAVE_AFTER));
        tab.save(&LocalFs, &x.rec, &x.loc).unwrap();
        assert_eq!(disk(&x.f), "café\n".as_bytes());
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

    #[test]
    fn read_only_and_cant_show_never_write() {
        let x = fixture(b"\0\x01binary");
        let tab = TabModel::open(&x.f, &LocalFs).unwrap();
        assert_eq!(tab.state, TabState::CantShow);
        let y = fixture(b"locked\n");
        let mut l = LocalFs.read(&y.f).unwrap();
        l.read_only = true;
        let mut tab = TabModel::from_loaded(&y.f, l);
        assert_eq!(tab.state, TabState::ReadOnly);
        tab.text = "x".into();
        tab.edited(Instant::now());
        assert!(!tab.due(Instant::now() + Duration::from_secs(60)));
        let _ = tab.save(&LocalFs, &y.rec, &y.loc);
        assert_eq!(disk(&y.f), b"locked\n");
    }
}
