use crate::location::Location;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Panes {
    pub files: i32,
    pub terminal: i32,
    /// The AI panel's width (older builds called it `claude`).
    #[serde(alias = "claude")]
    pub ai: i32,
    /// files, terminal, AI
    pub shown: [bool; 3],
    /// The AI panel is shrunk to its bead.
    #[serde(default)]
    pub ai_min: bool,
}

impl Default for Panes {
    fn default() -> Self {
        Panes { files: 220, terminal: 200, ai: 380, shown: [true; 3], ai_min: false }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub location: Location,
    pub last_opened: u64,
    pub run_command: Option<String>,
    pub open_tabs: Vec<String>,
    pub panes: Panes,
    /// The AI tool chosen for this project (None: the first one found).
    #[serde(default)]
    pub ai: Option<crate::ai::AiChoice>,
}

pub struct Store {
    path: PathBuf,
    /// Oldest touch first; the last entry was touched most recently.
    projects: Vec<Project>,
    /// The file existed but could neither be read nor set aside: `save` refuses
    /// so the owner's real list is never overwritten by an empty one.
    locked: bool,
}

/// `$XDG_DATA_HOME/safyre-code` (only if absolute, per the XDG spec) else
/// `~/.local/share/safyre-code`; None when neither can be determined.
pub fn data_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
        Some(x) if x.is_absolute() => x,
        _ => {
            let home = PathBuf::from(std::env::var_os("HOME")?);
            if !home.is_absolute() {
                return None;
            }
            home.join(".local/share")
        }
    };
    Some(base.join("safyre-code"))
}

/// `<data dir>/projects.json`
pub fn default_path() -> Option<PathBuf> {
    Some(data_dir()?.join("projects.json"))
}

impl Store {
    /// Missing file: empty store. Corrupt (bad JSON or not UTF-8) or unreadable: empty
    /// store with the old file kept as `.bad`; if even that fails the store is locked.
    pub fn load(path: &Path) -> Store {
        let parsed = match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
            Err(_) => None,
            Ok(b) => serde_json::from_slice(&b).ok(),
        };
        let (projects, locked) = match parsed {
            Some(p) => (p, false),
            None => {
                let mut bad = path.as_os_str().to_owned();
                bad.push(".bad");
                (Vec::new(), std::fs::rename(path, bad).is_err())
            }
        };
        Store { path: path.to_path_buf(), projects, locked }
    }
    pub fn touch(&mut self, loc: &Location) -> &mut Project {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let p = match self.projects.iter().position(|p| p.location == *loc) {
            Some(i) => self.projects.remove(i),
            None => Project {
                location: loc.clone(),
                last_opened: now,
                run_command: None,
                open_tabs: Vec::new(),
                panes: Panes::default(),
                ai: None,
            },
        };
        // moved to the end so ties within a second still put the latest touch first
        self.projects.push(p);
        let p = self.projects.last_mut().expect("just pushed");
        p.last_opened = now;
        p
    }
    pub fn recent(&self) -> Vec<&Project> {
        let mut v: Vec<&Project> = self.projects.iter().rev().collect();
        v.sort_by_key(|p| std::cmp::Reverse(p.last_opened));
        v
    }
    /// The project at `loc`, without marking it opened (pane sizes, open tabs).
    pub fn get_mut(&mut self, loc: &Location) -> Option<&mut Project> {
        self.projects.iter_mut().find(|p| p.location == *loc)
    }
    pub fn remove(&mut self, loc: &Location) {
        self.projects.retain(|p| p.location != *loc);
    }
    pub fn save(&self) -> Result<()> {
        if self.locked {
            anyhow::bail!("the saved project list could not be read or set aside; not overwriting it");
        }
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut tmp = self.path.as_os_str().to_owned();
        tmp.push(".tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(&self.projects)?)?;
            f.sync_all()?;
        }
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
        for (p, t) in [("/a", 10), ("/b", 30), ("/c", 20)] {
            s.touch(&loc(p));
            s.projects.last_mut().unwrap().last_opened = t;
        }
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
            p.panes.ai = 500;
            p.last_opened = 1;
        }
        let p = s.touch(&loc("/a"));
        assert_eq!(p.run_command.as_deref(), Some("npm start"));
        assert_eq!(p.open_tabs, ["/a/x.rs"]);
        assert_eq!(p.panes.ai, 500);
        assert!(p.last_opened > 1);
        assert_eq!(s.recent().len(), 1);
        let before = s.recent()[0].last_opened;
        s.get_mut(&loc("/a")).unwrap().panes.files = 300;
        assert_eq!((s.recent()[0].panes.files, s.recent()[0].last_opened), (300, before));
        assert!(s.get_mut(&loc("/none")).is_none());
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
    fn same_second_ties_put_latest_touch_first() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::load(&d.path().join("projects.json"));
        for p in ["/a", "/b", "/c"] {
            s.touch(&loc(p));
        }
        for p in &mut s.projects {
            p.last_opened = 5;
        }
        s.touch(&loc("/a"));
        s.projects.last_mut().unwrap().last_opened = 5;
        let names: Vec<_> = s.recent().iter().map(|p| p.location.display_name()).collect();
        assert_eq!(names, ["a", "c", "b"]);
    }

    #[test]
    fn non_utf8_store_is_set_aside_and_unreadable_locks() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("projects.json");
        std::fs::write(&f, [0xff, 0xfe, 0x00]).unwrap();
        let s = Store::load(&f);
        assert!(s.recent().is_empty());
        assert_eq!(std::fs::read(d.path().join("projects.json.bad")).unwrap(), [0xff, 0xfe, 0x00]);
        assert!(s.save().is_ok());
        // a directory in place of the file can't be read or renamed over its .bad twin
        let d2 = tempfile::tempdir().unwrap();
        let f2 = d2.path().join("projects.json");
        std::fs::create_dir_all(f2.join("x")).unwrap();
        std::fs::create_dir_all(d2.path().join("projects.json.bad/y")).unwrap();
        let s2 = Store::load(&f2);
        assert!(s2.save().is_err());
        assert!(f2.join("x").exists());
    }

    #[test]
    fn missing_project_marked() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::load(&d.path().join("projects.json"));
        let p = s.touch(&loc("/gone")).clone();
        assert!(!s.exists(&p, &|_| false));
        assert!(s.exists(&p, &|l| *l == loc("/gone")));
    }

    #[test]
    fn old_store_loads() {
        // a 0.1 build's file: `claude` pane size, no `ai`, no `ai_min`
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("projects.json");
        std::fs::write(
            &f,
            r#"[{"location":{"Local":"/a"},"last_opened":5,"run_command":"npm start","open_tabs":["/a/x.rs"],
                "panes":{"files":240,"terminal":210,"claude":420,"shown":[true,false,true]}}]"#,
        )
        .unwrap();
        let mut s = Store::load(&f);
        assert!(!d.path().join("projects.json.bad").exists());
        let p = s.get_mut(&loc("/a")).unwrap().clone();
        assert_eq!((p.panes.files, p.panes.terminal, p.panes.ai), (240, 210, 420));
        assert_eq!(p.panes.shown, [true, false, true]);
        assert!(!p.panes.ai_min);
        assert_eq!(p.ai, None);
        assert_eq!(p.run_command.as_deref(), Some("npm start"));
        // saved again, the new names are written and read back
        s.get_mut(&loc("/a")).unwrap().ai = Some(crate::ai::AiChoice::Other { command: "bash".into() });
        s.save().unwrap();
        let again = Store::load(&f).recent()[0].clone();
        assert_eq!(again.ai, Some(crate::ai::AiChoice::Other { command: "bash".into() }));
        assert_eq!(again.panes.ai, 420);
    }
}
