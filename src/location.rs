use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Where a project lives: on this machine or on a server over SSH.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Location {
    Local(PathBuf),
    Remote { host: String, path: String },
}

impl Location {
    /// Folder name shown to the owner.
    pub fn display_name(&self) -> String {
        let p = match self {
            Location::Local(p) => p.to_string_lossy().into_owned(),
            Location::Remote { path, .. } => path.clone(),
        };
        let t = p.trim_end_matches('/');
        match t.rsplit('/').next() {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => "/".to_string(),
        }
    }

    pub fn host(&self) -> Option<&str> {
        match self {
            Location::Local(_) => None,
            Location::Remote { host, .. } => Some(host),
        }
    }

    /// First 8 hex chars of FNV-1a 64 over "host:path" (local: ":path").
    /// Fixed scheme: it names tmux sessions, so it must never change.
    pub fn id(&self) -> String {
        let key = match self {
            Location::Local(p) => format!(":{}", p.to_string_lossy()),
            Location::Remote { host, path } => format!("{host}:{path}"),
        };
        let mut h: u64 = 0xcbf29ce484222325;
        for b in key.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!("{:016x}", h)[..8].to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_id_is_stable() {
        let a = Location::Remote { host: "h".into(), path: "/srv/app".into() };
        assert_eq!(a.id(), a.clone().id());
        assert_eq!(a.id().len(), 8);
        assert!(a.id().chars().all(|c| c.is_ascii_hexdigit()));
        // pinned value: changing the scheme would orphan running sessions
        assert_eq!(a.id(), "05405c0c");
        let b = Location::Remote { host: "h".into(), path: "/srv/other".into() };
        assert_ne!(a.id(), b.id());
        assert_ne!(a.id(), Location::Local("/srv/app".into()).id());
        assert_eq!(a.display_name(), "app");
        assert_eq!(a.host(), Some("h"));
        assert_eq!(Location::Local("/x/y/".into()).display_name(), "y");
    }
}
