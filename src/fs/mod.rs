pub mod classify;
pub mod local;
pub mod remote;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Folders never shown, searched or polled.
pub const SKIP: [&str; 6] = [".git", "node_modules", "__pycache__", ".venv", "dist", "build"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
}

/// Modification time (ns since epoch) plus size; compares by time first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Stamp {
    pub mtime_ns: i64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    /// Not valid UTF-8; shown lossy, read-only until edited.
    Lossy,
    Binary,
    Huge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub text: String,
    pub kind: Kind,
    pub stamp: Stamp,
    /// The file can't be written by us; show it read-only instead of failing on save.
    pub read_only: bool,
}

/// What the file must be like, right before a write replaces it. The check
/// is part of the write (same ssh call on a server), so an outside change
/// landing between our last look and the write is never overwritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// Write whatever is there (the owner chose "Keep mine").
    Any,
    /// Only if there is no such file (a new file, or recreating a deleted one).
    Missing,
    /// Only if the file still has this stamp (the version we hold).
    Stamp(Stamp),
}

impl Expect {
    /// Whether a file with stamp `now` (None: no file) may be replaced.
    pub fn allows(self, now: Option<Stamp>) -> bool {
        match self {
            Expect::Any => true,
            Expect::Missing => now.is_none(),
            Expect::Stamp(s) => now == Some(s),
        }
    }
}

/// A write found the file not as expected and left it alone. Carries the
/// file's stamp then (None: no file). Find it with `downcast_ref`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Changed(pub Option<Stamp>);

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(_) => write!(f, "changed outside"),
            None => write!(f, "deleted outside"),
        }
    }
}

impl std::error::Error for Changed {}

/// File access for a project; paths are absolute strings.
pub trait ProjectFs {
    fn list(&self, dir: &str) -> Result<Vec<Entry>>;
    fn read(&self, path: &str) -> Result<Loaded>;
    /// Replace the file's contents atomically, if it is as `expect` says
    /// (else [`Changed`], nothing written). Returns the new stamp.
    fn write(&self, path: &str, bytes: &[u8], expect: Expect) -> Result<Stamp>;
    fn create_dir(&self, path: &str) -> Result<()>;
    fn rename(&self, from: &str, to: &str) -> Result<()>;
    fn remove(&self, path: &str) -> Result<()>;
    /// Files under `root` (skip-list folders left out) modified after
    /// `since`, and folders (`root` included) whose list of entries changed,
    /// written with a trailing `/`. Sorted. The stamp is the `since` for the
    /// next call; a change may be reported twice, never missed.
    fn changed_since(&self, root: &str, since: Stamp) -> Result<(Vec<String>, Stamp)>;
    fn stamp(&self, path: &str) -> Result<Option<Stamp>>;
}

/// Folders first, then names case-insensitively (same order everywhere).
pub fn sort_entries(v: &mut [Entry]) {
    v.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}
