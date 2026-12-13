use crate::location::Location;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Panes {
    pub files: i32,
    pub terminal: i32,
    pub claude: i32,
    /// files, terminal, claude
    pub shown: [bool; 3],
}

impl Default for Panes {
    fn default() -> Self {
        Panes { files: 220, terminal: 200, claude: 380, shown: [true; 3] }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub location: Location,
    pub last_opened: u64,
    pub run_command: Option<String>,
    pub open_tabs: Vec<String>,
    pub panes: Panes,
}

pub struct Store {
    path: PathBuf,
    projects: Vec<Project>,
}

/// `$XDG_DATA_HOME/safyre-code` else `~/.local/share/safyre-code`.
pub fn data_dir() -> PathBuf {
    let base = match std::env::var_os("XDG_DATA_HOME") {
        Some(x) if !x.is_empty() => PathBuf::from(x),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"),
    };
    base.join("safyre-code")
}

/// `<data dir>/projects.json`
pub fn default_path() -> PathBuf {
    data_dir().join("projects.json")
}

impl Store {
    /// Missing file: empty store. Unreadable JSON: empty store, old file kept as `.bad`.
    pub fn load(path: &Path) -> Store {
        let projects = match std::fs::read_to_string(path) {
            Err(_) => Vec::new(),
            Ok(t) => serde_json::from_str(&t).unwrap_or_else(|_| {
                let mut bad = path.as_os_str().to_owned();
                bad.push(".bad");
                let _ = std::fs::rename(path, bad);
                Vec::new()
            }),
        };
        Store { path: path.to_path_buf(), projects }
    }
    pub fn touch(&mut self, loc: &Location) -> &mut Project {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let i = match self.projects.iter().position(|p| p.location == *loc) {
            Some(i) => i,
            None => {
                self.projects.push(Project {
                    location: loc.clone(),
                    last_opened: now,
                    run_command: None,
                    open_tabs: Vec::new(),
                    panes: Panes::default(),
                });
                self.projects.len() - 1
            }
        };
        let p = &mut self.projects[i];
        p.last_opened = now;
        p
    }
    pub fn recent(&self) -> Vec<&Project> {
        let mut v: Vec<&Project> = self.projects.iter().collect();
        v.sort_by_key(|p| std::cmp::Reverse(p.last_opened));
        v
    }
    pub fn remove(&mut self, loc: &Location) {
        self.projects.retain(|p| p.location != *loc);
    }
    pub fn save(&self) -> Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut tmp = self.path.as_os_str().to_owned();
        tmp.push(".tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.projects)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
    /// False means the start drop shows "Not found" and only offers Remove from list.
    pub fn exists(&self, p: &Project, check: &dyn Fn(&Location) -> bool) -> bool {
        check(&p.location)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(p: &str) -> Location {
        Location::Local(p.into())
    }

    #[test]
    fn recent_newest_first() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::load(&d.path().join("projects.json"));
        s.touch(&loc("/a")).last_opened = 10;
        s.touch(&loc("/b")).last_opened = u64::MAX - 1; // touch below overrides; set after
        s.projects[0].last_opened = 10;
        s.projects[1].last_opened = 30;
        s.touch(&loc("/c"));
        s.projects[2].last_opened = 20;
        let names: Vec<_> = s.recent().iter().map(|p| p.location.display_name()).collect();
        assert_eq!(names, ["b", "c", "a"]);
        s.save().unwrap();
        let s2 = Store::load(&d.path().join("projects.json"));
        assert_eq!(s2.recent().len(), 3);
        assert_eq!(s2.recent()[0].location, loc("/b"));
    }

    #[test]
    fn touch_existing_keeps_run_command() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::load(&d.path().join("projects.json"));
        {
            let p = s.touch(&loc("/a"));
            assert!(p.last_opened > 1_700_000_000);
            assert_eq!(p.panes, Panes::default());
            p.run_command = Some("npm start".into());
            p.open_tabs = vec!["/a/x.rs".into()];
            p.panes.claude = 500;
            p.last_opened = 1;
        }
        let p = s.touch(&loc("/a"));
        assert_eq!(p.run_command.as_deref(), Some("npm start"));
        assert_eq!(p.open_tabs, ["/a/x.rs"]);
        assert_eq!(p.panes.claude, 500);
        assert!(p.last_opened > 1);
        assert_eq!(s.recent().len(), 1);
        // remote and local with the same path are different projects
        s.touch(&Location::Remote { host: "h".into(), path: "/a".into() });
        assert_eq!(s.recent().len(), 2);
        s.remove(&loc("/a"));
        assert_eq!(s.recent().len(), 1);
    }

    #[test]
    fn corrupt_store_is_kept_aside() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("projects.json");
        std::fs::write(&f, "{ not json").unwrap();
        let s = Store::load(&f);
        assert!(s.recent().is_empty());
        assert!(!f.exists());
        assert_eq!(std::fs::read_to_string(d.path().join("projects.json.bad")).unwrap(), "{ not json");
        // missing file: empty, no .bad
        let d2 = tempfile::tempdir().unwrap();
        let s = Store::load(&d2.path().join("projects.json"));
        assert!(s.recent().is_empty());
        assert!(!d2.path().join("projects.json.bad").exists());
    }

    #[test]
    fn missing_project_marked() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::load(&d.path().join("projects.json"));
        let p = s.touch(&loc("/gone")).clone();
        assert!(!s.exists(&p, &|_| false));
        assert!(s.exists(&p, &|l| *l == loc("/gone")));
    }
}
