use crate::location::Location;
use anyhow::{Result, bail};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

/// `<data dir>/recovery`
pub fn default_root() -> Option<PathBuf> {
    Some(crate::projects::data_dir()?.join("recovery"))
}

/// A host is an ssh config alias: one plain folder name.
fn host_ok(h: &str) -> bool {
    !(h.is_empty() || h == "." || h == ".." || h.contains(['/', '\0']))
}

/// Private copy of unsaved text: nothing typed is ever lost.
pub struct Recovery {
    root: PathBuf,
}

impl Recovery {
    pub fn new(root: PathBuf) -> Recovery {
        Recovery { root }
    }
    /// `<root>/<host or "local">/<path without leading '/'>`; refuses anything that could escape root.
    fn file(&self, loc: &Location, path: &str) -> Result<PathBuf> {
        let host = loc.host().unwrap_or("local");
        if !host_ok(host) {
            bail!("bad host name");
        }
        let Some(rel) = path.strip_prefix('/') else { bail!("path must be absolute") };
        let rel = Path::new(rel);
        if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            bail!("bad path");
        }
        Ok(self.root.join(host).join(rel))
    }

    /// Atomic and private (files 0600, folders 0700).
    pub fn put(&self, loc: &Location, path: &str, text: &str) -> Result<()> {
        let f = self.file(loc, path)?;
        let dir = f.parent().expect("has parent");
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let mut tmp = f.as_os_str().to_owned();
        tmp.push(".safyre-tmp");
        let mut o = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        o.write_all(text.as_bytes())?;
        o.sync_all()?;
        std::fs::rename(&tmp, &f)?;
        Ok(())
    }
    /// Returns the text and removes the copy (and any folders left empty).
    pub fn take(&self, loc: &Location, path: &str) -> Option<String> {
        let f = self.file(loc, path).ok()?;
        let text = String::from_utf8_lossy(&std::fs::read(&f).ok()?).into_owned();
        std::fs::remove_file(&f).ok()?;
        let host_dir = self.root.join(loc.host().unwrap_or("local"));
        let mut d = f.parent();
        while let Some(p) = d {
            // remove_dir fails on non-empty folders, which is the stop condition
            if !p.starts_with(&host_dir) || std::fs::remove_dir(p).is_err() {
                break;
            }
            d = p.parent();
        }
        Some(text)
    }
    /// (absolute path, text) for every saved copy of this host.
    pub fn list(&self, loc: &Location) -> Vec<(String, String)> {
        let host = loc.host().unwrap_or("local");
        if !host_ok(host) {
            return Vec::new();
        }
        let base = self.root.join(host);
        let mut out = Vec::new();
        walk(&base, &base, &mut out);
        out
    }
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            walk(base, &p, out);
        } else if t.is_file()
            && p.extension().is_none_or(|x| x != "safyre-tmp")
            && let (Ok(rel), Ok(b)) = (p.strip_prefix(base), std::fs::read(&p))
        {
            out.push((format!("/{}", rel.display()), String::from_utf8_lossy(&b).into_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> Location {
        Location::Local("/proj".into())
    }
    fn remote(h: &str) -> Location {
        Location::Remote { host: h.into(), path: "/srv".into() }
    }

    #[test]
    fn recovery_roundtrip_and_take() {
        let d = tempfile::tempdir().unwrap();
        let r = Recovery::new(d.path().to_path_buf());
        assert_eq!(r.take(&local(), "/proj/a.txt"), None);
        r.put(&local(), "/proj/sub/a.txt", "one").unwrap();
        r.put(&local(), "/proj/sub/a.txt", "two").unwrap(); // overwrite
        r.put(&local(), "/proj/b.txt", "bee").unwrap();
        let mut l = r.list(&local());
        l.sort();
        assert_eq!(l, [("/proj/b.txt".to_string(), "bee".to_string()), ("/proj/sub/a.txt".to_string(), "two".to_string())]);
        assert_eq!(r.take(&local(), "/proj/sub/a.txt").as_deref(), Some("two"));
        assert_eq!(r.take(&local(), "/proj/sub/a.txt"), None);
        assert_eq!(r.list(&local()).len(), 1);
        // private
        use std::os::unix::fs::PermissionsExt;
        let f = d.path().join("local/proj/b.txt");
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(f.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        // emptied dirs are pruned
        r.take(&local(), "/proj/b.txt");
        assert!(r.list(&local()).is_empty());
        assert!(!d.path().join("local/proj").exists());
    }

    #[test]
    fn recovery_paths_are_separate_per_host() {
        let d = tempfile::tempdir().unwrap();
        let r = Recovery::new(d.path().to_path_buf());
        r.put(&local(), "/x/f", "L").unwrap();
        r.put(&remote("web"), "/x/f", "W").unwrap();
        r.put(&remote("db"), "/x/f", "D").unwrap();
        assert_eq!(r.list(&remote("web")), [("/x/f".to_string(), "W".to_string())]);
        assert_eq!(r.take(&remote("db"), "/x/f").as_deref(), Some("D"));
        assert_eq!(r.take(&local(), "/x/f").as_deref(), Some("L"));
        assert_eq!(r.take(&remote("web"), "/x/f").as_deref(), Some("W"));
    }

    #[test]
    fn recovery_rejects_escapes() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("rec");
        let r = Recovery::new(root.clone());
        assert!(r.put(&local(), "/x/../../evil", "no").is_err());
        assert!(r.put(&local(), "relative", "no").is_err());
        assert!(r.put(&remote("a/b"), "/f", "no").is_err());
        assert!(r.put(&remote(".."), "/f", "no").is_err());
        assert!(r.put(&remote(""), "/f", "no").is_err());
        assert_eq!(r.take(&local(), "/x/../../evil"), None);
        assert!(!d.path().join("evil").exists());
        assert!(!root.exists());
    }
}
