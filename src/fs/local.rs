use super::{classify::classify, Entry, Loaded, ProjectFs, Stamp, SKIP};
use anyhow::{bail, Context, Result};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Command;

pub struct LocalFs;

fn stamp_of(m: &fs::Metadata) -> Stamp {
    Stamp { mtime_ns: m.mtime() * 1_000_000_000 + m.mtime_nsec(), size: m.len() }
}

impl ProjectFs for LocalFs {
    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let mut v = Vec::new();
        for e in fs::read_dir(dir).with_context(|| format!("listing {dir}"))? {
            let e = e?;
            let is_dir = e.path().is_dir(); // follows symlinks
            v.push(Entry { name: e.file_name().to_string_lossy().into_owned(), is_dir });
        }
        v.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(v)
    }

    fn read(&self, path: &str) -> Result<Loaded> {
        let bytes = fs::read(path).with_context(|| format!("reading {path}"))?;
        let m = fs::metadata(path)?;
        Ok(classify(&bytes, stamp_of(&m)))
    }

    fn write(&self, path: &str, bytes: &[u8]) -> Result<Stamp> {
        let p = Path::new(path);
        let dir = p.parent().context("path has no folder")?;
        let existing = fs::metadata(p).ok();
        let mut tmp = tempfile::Builder::new()
            .prefix(".safyre-save-")
            .tempfile_in(dir)
            .with_context(|| format!("creating temp file in {}", dir.display()))?;
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
        // new files get the normal umask mode (tempfile is 0600)
        let mode = match &existing {
            Some(m) => m.permissions().mode() & 0o7777,
            None => 0o666 & !umask(),
        };
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(mode))?;
        tmp.persist(p).map_err(|e| e.error)?;
        Ok(stamp_of(&fs::metadata(p)?))
    }

    fn create_dir(&self, path: &str) -> Result<()> {
        fs::create_dir(path).with_context(|| format!("creating {path}"))
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        if Path::new(to).exists() {
            bail!("{to} already exists");
        }
        fs::rename(from, to).with_context(|| format!("renaming {from}"))
    }

    fn remove(&self, path: &str) -> Result<()> {
        let out = Command::new("gio").arg("trash").arg("--").arg(path).output()?;
        if !out.status.success() {
            bail!("couldn't move to trash: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    fn changed_since(&self, root: &str, since: Stamp) -> Result<(Vec<String>, Stamp)> {
        let mut changed = Vec::new();
        let mut newest = since;
        let mut stack = vec![std::path::PathBuf::from(root)];
        while let Some(d) = stack.pop() {
            let Ok(rd) = fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(m) = e.metadata() else { continue };
                if m.is_dir() {
                    if !SKIP.contains(&name.as_str()) {
                        stack.push(e.path());
                    }
                } else if m.is_file() {
                    let s = stamp_of(&m);
                    if s > since {
                        changed.push(e.path().to_string_lossy().into_owned());
                        newest = newest.max(s);
                    }
                }
            }
        }
        changed.sort();
        Ok((changed, newest))
    }

    fn stamp(&self, path: &str) -> Result<Option<Stamp>> {
        match fs::metadata(path) {
            Ok(m) => Ok(Some(stamp_of(&m))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

/// Process umask without unsafe: read it from /proc/self/status.
fn umask() -> u32 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Umask:"))
                .and_then(|v| u32::from_str_radix(v.trim(), 8).ok())
        })
        .unwrap_or(0o022)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::Kind;

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn list_sorts_dirs_first() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("b.txt"), "").unwrap();
        fs::write(t.path().join("A.txt"), "").unwrap();
        fs::create_dir(t.path().join("zdir")).unwrap();
        fs::create_dir(t.path().join("adir")).unwrap();
        let names: Vec<_> =
            LocalFs.list(&s(t.path())).unwrap().into_iter().map(|e| (e.name, e.is_dir)).collect();
        assert_eq!(
            names,
            vec![
                ("adir".into(), true),
                ("zdir".into(), true),
                ("A.txt".into(), false),
                ("b.txt".into(), false)
            ]
        );
    }

    #[test]
    fn write_is_atomic_and_keeps_mode() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("secret");
        fs::write(&f, "old").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
        let st = LocalFs.write(&s(&f), b"new text").unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "new text");
        assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(st.size, 8);
        assert_eq!(LocalFs.stamp(&s(&f)).unwrap(), Some(st));
        // no temp files left behind
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
        // new file gets the umask default, not the temp file's 0600
        let g = t.path().join("fresh");
        LocalFs.write(&s(&g), b"x").unwrap();
        assert_eq!(fs::metadata(&g).unwrap().permissions().mode() & 0o777, 0o666 & !umask());
        assert_eq!(LocalFs.stamp(&s(&t.path().join("nope"))).unwrap(), None);
    }

    #[test]
    fn classify_binary_and_huge() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("x.bin");
        fs::write(&f, b"\x7fELF\0\0").unwrap();
        assert_eq!(LocalFs.read(&s(&f)).unwrap().kind, Kind::Binary);
        fs::write(&f, b"plain").unwrap();
        let l = LocalFs.read(&s(&f)).unwrap();
        assert_eq!((l.kind, l.text.as_str()), (Kind::Text, "plain"));
    }

    #[test]
    fn changed_since_skips_skiplist() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir(r.join("src")).unwrap();
        fs::create_dir(r.join("node_modules")).unwrap();
        fs::write(r.join("src/a.rs"), "a").unwrap();
        fs::write(r.join("node_modules/b.js"), "b").unwrap();
        let zero = Stamp { mtime_ns: 0, size: 0 };
        let (c, newest) = LocalFs.changed_since(&s(r), zero).unwrap();
        assert_eq!(c, vec![s(&r.join("src/a.rs"))]);
        assert!(newest > zero);
        let (c2, n2) = LocalFs.changed_since(&s(r), newest).unwrap();
        assert!(c2.is_empty());
        assert_eq!(n2, newest);
    }
}
