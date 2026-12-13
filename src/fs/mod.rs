pub mod classify;
pub mod local;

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
}

/// File access for a project; paths are absolute strings.
pub trait ProjectFs {
    fn list(&self, dir: &str) -> Result<Vec<Entry>>;
    fn read(&self, path: &str) -> Result<Loaded>;
    fn write(&self, path: &str, bytes: &[u8]) -> Result<Stamp>;
    fn create_dir(&self, path: &str) -> Result<()>;
    fn rename(&self, from: &str, to: &str) -> Result<()>;
    fn remove(&self, path: &str) -> Result<()>;
    fn changed_since(&self, root: &str, since: Stamp) -> Result<(Vec<String>, Stamp)>;
    fn stamp(&self, path: &str) -> Result<Option<Stamp>>;
}
