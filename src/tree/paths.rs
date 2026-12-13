//! Pure helpers for the file tree: names typed by the owner, paths, the
//! skip-list filter and the row-keeping list sync.

use crate::fs::{Entry, SKIP};

/// A name typed for a new file or folder, or a rename. Err is shown as is.
pub fn check_name(typed: &str) -> Result<&str, &'static str> {
    let name = typed.trim();
    if name.is_empty() {
        return Err("Type a name first");
    }
    if name.contains('/') {
        return Err("A name can't contain /");
    }
    if name == "." || name == ".." || name.contains('\0') {
        return Err("That name can't be used");
    }
    Ok(name)
}

/// The entries the tree shows: skip-list folders only with "show hidden".
pub fn visible(entries: Vec<Entry>, show_hidden: bool) -> Vec<Entry> {
    entries.into_iter().filter(|e| show_hidden || !(e.is_dir && SKIP.contains(&e.name.as_str()))).collect()
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

/// Folder holding `path` ("/" for top-level entries).
pub fn parent_of(path: &str) -> &str {
    match path.trim_end_matches('/').rfind('/') {
        Some(0) | None => "/",
        Some(i) => &path[..i],
    }
}

/// `path` is `dir` or inside it.
pub fn under(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('/');
    path == dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}

/// Where `path` ends up when `from` is renamed to `to` (None: not affected).
pub fn moved(path: &str, from: &str, to: &str) -> Option<String> {
    under(path, from).then(|| format!("{to}{}", &path[from.trim_end_matches('/').len()..]))
}

/// The first of `unsaved` (open files with unsaved text) that renaming
/// `from` would move: the rename waits until it is saved.
pub fn unsaved_under<'a>(unsaved: &'a [String], from: &str) -> Option<&'a str> {
    unsaved.iter().map(String::as_str).find(|p| under(p, from))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Op {
    Remove(usize),
    /// Insert `new[j]` at index i.
    Insert(usize, usize),
}

/// Steps turning `old` into `new` (both in the same sort order) while keeping
/// the items present in both, so their rows (and open folders) survive.
pub fn sync_plan<K: PartialEq>(old: &[K], new: &[K]) -> Vec<Op> {
    let mut ops = Vec::new();
    let mut cur: Vec<Option<usize>> = (0..old.len()).map(Some).collect(); // index into old
    let mut i = 0;
    for (j, k) in new.iter().enumerate() {
        while i < cur.len() && cur[i].is_some_and(|o| !new.contains(&old[o])) {
            ops.push(Op::Remove(i));
            cur.remove(i);
        }
        if i < cur.len() && cur[i].is_some_and(|o| old[o] == *k) {
            i += 1;
            continue;
        }
        ops.push(Op::Insert(i, j));
        cur.insert(i, None);
        i += 1;
    }
    while i < cur.len() {
        ops.push(Op::Remove(i));
        cur.remove(i);
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, is_dir: bool) -> Entry {
        Entry { name: name.into(), is_dir }
    }

    #[test]
    fn names_are_checked() {
        assert_eq!(check_name("  app.js "), Ok("app.js"));
        assert_eq!(check_name(".env"), Ok(".env"));
        assert_eq!(check_name("my file $1"), Ok("my file $1"));
        assert_eq!(check_name("   "), Err("Type a name first"));
        assert_eq!(check_name(""), Err("Type a name first"));
        assert_eq!(check_name("a/b"), Err("A name can't contain /"));
        assert_eq!(check_name(".."), Err("That name can't be used"));
        assert_eq!(check_name("."), Err("That name can't be used"));
        assert_eq!(check_name("a\0b"), Err("That name can't be used"));
    }

    #[test]
    fn skip_folders_hidden_unless_asked() {
        let all = vec![e(".git", true), e("build", true), e("src", true), e("build", false), e(".env", false), e("dist", true)];
        let names: Vec<_> = visible(all.clone(), false).into_iter().map(|e| (e.name, e.is_dir)).collect();
        // only skip-list *folders* go; a file called build and dotfiles stay
        assert_eq!(names, [("src".into(), true), ("build".into(), false), (".env".into(), false)]);
        assert_eq!(visible(all.clone(), true), all);
    }

    #[test]
    fn paths() {
        assert_eq!(join("/a", "b"), "/a/b");
        assert_eq!(join("/", "b"), "/b");
        assert_eq!(parent_of("/a/b/c.txt"), "/a/b");
        assert_eq!(parent_of("/a"), "/");
        assert!(under("/a/b", "/a"));
        assert!(under("/a", "/a/"));
        assert!(!under("/ab", "/a"));
        assert_eq!(moved("/p/src/x.rs", "/p/src", "/p/lib").as_deref(), Some("/p/lib/x.rs"));
        assert_eq!(moved("/p/src", "/p/src", "/p/lib").as_deref(), Some("/p/lib"));
        assert_eq!(moved("/p/srcx/y", "/p/src", "/p/lib"), None);
    }

    #[test]
    fn rename_waits_for_unsaved_files() {
        let unsaved = vec!["/p/notes.md".to_string(), "/p/src/app.js".to_string()];
        assert_eq!(unsaved_under(&unsaved, "/p/src"), Some("/p/src/app.js"));
        assert_eq!(unsaved_under(&unsaved, "/p/src/app.js"), Some("/p/src/app.js"));
        assert_eq!(unsaved_under(&unsaved, "/p/notes.md"), Some("/p/notes.md"));
        assert_eq!(unsaved_under(&unsaved, "/p/sr"), None);
        assert_eq!(unsaved_under(&unsaved, "/p/lib"), None);
        assert_eq!(unsaved_under(&[], "/p"), None);
    }

    fn apply(old: &[&str], new: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = old.iter().map(|s| s.to_string()).collect();
        for op in sync_plan(old, new) {
            match op {
                Op::Remove(i) => {
                    v.remove(i);
                }
                Op::Insert(i, j) => v.insert(i, new[j].to_string()),
            }
        }
        v
    }

    #[test]
    fn sync_keeps_rows_that_stay() {
        let cases: [(&[&str], &[&str]); 6] = [
            (&["a", "b", "c"], &["a", "c"]),
            (&["a", "c"], &["a", "b", "c", "d"]),
            (&[], &["x"]),
            (&["x", "y"], &[]),
            (&["a", "b"], &["c", "d"]),
            (&["b", "d"], &["a", "b", "c"]),
        ];
        for (old, new) in cases {
            assert_eq!(apply(old, new), new, "{old:?} -> {new:?}");
        }
        // nothing changed → nothing done; kept rows are never removed
        assert!(sync_plan(&["a", "b"], &["a", "b"]).is_empty());
        assert_eq!(sync_plan(&["a", "b", "c"], &["a", "c"]), [Op::Remove(1)]);
        assert_eq!(sync_plan(&["a", "c"], &["a", "b", "c"]), [Op::Insert(1, 1)]);
    }
}
