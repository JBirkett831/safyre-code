//! Jump to a file (Ctrl/Super+P): the project's files (`git ls-files` in
//! Git repos, else `find`), ranked by a subsequence fuzzy match.

use crate::editor::view::EditorTabs;
use crate::fs::SKIP;
use crate::search::Shell;
use crate::ssh::quote::sh;
use crate::tree::join;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The command listing the project's files (NUL after each), run in the
/// project folder: tracked and untracked-but-not-ignored files in a Git
/// repo, else every file; skip-list folders left out.
pub fn files_command(is_git: bool) -> String {
    if is_git {
        format!(
            "git -c core.quotePath=false ls-files -z --cached --others --exclude-standard -- . {}",
            crate::search::git_excludes()
        )
    } else {
        let names: Vec<String> = SKIP.iter().map(|d| format!("-name {}", sh(d))).collect();
        format!("find . \\( -type d \\( {} \\) \\) -prune -o -type f -print0", names.join(" -o "))
    }
}

/// The paths in [`files_command`]'s output, relative, sorted, once each.
/// Paths leading out of the project are dropped, and so is a last name
/// cut off by the output cap (no NUL after it).
pub fn parse_files(out: &str) -> Vec<String> {
    let mut names: Vec<&str> = out.split('\0').collect();
    names.pop(); // after the last NUL: nothing, or a name cut off
    let mut v: Vec<String> =
        names.into_iter().map(|p| p.strip_prefix("./").unwrap_or(p)).filter(|p| crate::search::inside(p)).map(String::from).collect();
    v.sort();
    v.dedup();
    v
}

fn contains(hay: &[char], needle: &[char]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Length of the stretch of `hay` a greedy subsequence match of `needle`
/// covers (None: not a subsequence).
fn subsequence(hay: &[char], needle: &[char]) -> Option<usize> {
    let mut it = hay.iter().enumerate();
    let mut first = None;
    let mut last = 0;
    for c in needle {
        let (i, _) = it.find(|(_, h)| *h == c)?;
        first.get_or_insert(i);
        last = i;
    }
    Some(last + 1 - first.unwrap_or(0))
}

/// Indices into `paths` of the matches for `query`, best first. A match is
/// the query's letters in order (any case, spaces ignored). File names
/// beat folders: a name that is the query (`app` → `app.js`), then names
/// starting with it, holding it, holding its letters; then paths holding
/// it, then holding its letters. Ties: tighter match, shorter path, A–Z.
/// Empty query: every path, as given.
pub fn rank(query: &str, paths: &[String]) -> Vec<usize> {
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return (0..paths.len()).collect();
    }
    let mut found: Vec<((u8, usize, usize), usize)> = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let lower: Vec<char> = p.chars().flat_map(char::to_lowercase).collect();
        let base = &lower[lower.iter().rposition(|c| *c == '/').map_or(0, |n| n + 1)..];
        let stem = &base[..base.iter().skip(1).position(|c| *c == '.').map_or(base.len(), |n| n + 1)];
        let key = if stem == q.as_slice() {
            (0, 0)
        } else if base.starts_with(&q) {
            (1, 0)
        } else if contains(base, &q) {
            (2, 0)
        } else if let Some(span) = subsequence(base, &q) {
            (3, span)
        } else if contains(&lower, &q) {
            (4, 0)
        } else if let Some(span) = subsequence(&lower, &q) {
            (5, span)
        } else {
            continue;
        };
        found.push(((key.0, key.1, p.len()), i));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| paths[a.1].cmp(&paths[b.1])));
    found.into_iter().map(|(_, i)| i).collect()
}

// ---- the popover ----

/// Scroll the list so `row` shows (the keyboard stays in the box).
fn scroll_to(list: &gtk::ListBox, row: &gtk::ListBoxRow) {
    let Some(sw) = list.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>() else { return };
    let Some(b) = row.compute_bounds(list) else { return };
    let adj = sw.vadjustment();
    let (top, bottom) = (b.y() as f64, (b.y() + b.height()) as f64);
    if top < adj.value() {
        adj.set_value(top);
    } else if bottom > adj.value() + adj.page_size() {
        adj.set_value(bottom - adj.page_size());
    }
}

/// Rows shown at most (keep typing to narrow).
pub const SHOWN: usize = 50;

/// Ctrl/Super+P: a box over the editor; type, ↑/↓, Enter opens, Esc closes.
/// The file list is kept and refreshed (in the background) each time it
/// opens, so typing works at once with the last list.
#[derive(Clone)]
pub struct Jump {
    inner: Rc<Inner>,
}

struct Inner {
    root: String,
    shell: Shell,
    tabs: EditorTabs,
    pop: gtk::Popover,
    entry: gtk::SearchEntry,
    list: gtk::ListBox,
    status: gtk::Label,
    /// The project's files, relative.
    files: RefCell<Vec<String>>,
    loaded: Cell<bool>,
    /// What the rows show, in order, and the query they were ranked for.
    shown: RefCell<Vec<String>>,
    ranked_for: RefCell<String>,
    /// The listing hit the output cap: some files are missing.
    capped: Cell<bool>,
    /// Bumped by each refresh; older lists are dropped.
    turn: Cell<u64>,
}

impl Jump {
    /// `parent` must live as long as the drop (never a row a refresh can free).
    pub fn new(parent: &impl IsA<gtk::Widget>, tabs: EditorTabs, root: &str, shell: Shell) -> Jump {
        let root = if root.len() > 1 { root.trim_end_matches('/') } else { root }.to_string();
        let entry = gtk::SearchEntry::builder().placeholder_text("Go to file").width_chars(44).search_delay(80).build();
        let status = gtk::Label::new(None);
        status.add_css_class("search-status");
        status.set_xalign(0.0);
        status.set_visible(false);
        let list = gtk::ListBox::new();
        list.add_css_class("jump-list");
        list.set_selection_mode(gtk::SelectionMode::Single);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(420)
            .build();
        let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
        b.add_css_class("jump");
        b.append(&entry);
        b.append(&status);
        b.append(&scroll);
        let pop = gtk::Popover::builder().child(&b).has_arrow(false).position(gtk::PositionType::Bottom).build();
        pop.set_parent(parent);
        let p = pop.downgrade();
        parent.as_ref().connect_destroy(move |_| {
            if let Some(p) = p.upgrade()
                && p.parent().is_some()
            {
                p.unparent();
            }
        });
        let me = Jump {
            inner: Rc::new(Inner {
                root,
                shell,
                tabs,
                pop,
                entry,
                list,
                status,
                files: RefCell::new(Vec::new()),
                loaded: Cell::new(false),
                shown: RefCell::new(Vec::new()),
                ranked_for: RefCell::new(String::new()),
                capped: Cell::new(false),
                turn: Cell::new(0),
            }),
        };
        me.wire();
        me
    }

    pub fn is_open(&self) -> bool {
        self.inner.pop.is_visible()
    }

    /// Ctrl/Super+P: open, or close if open.
    pub fn toggle(&self) {
        if self.is_open() {
            self.inner.pop.popdown();
        } else {
            self.open();
        }
    }

    pub fn open(&self) {
        let i = &self.inner;
        if let Some(p) = i.pop.parent() {
            i.pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(p.width() / 2, 6, 1, 1)));
        }
        i.entry.set_text("");
        self.fill();
        i.pop.popup();
        i.entry.grab_focus();
        self.refresh();
    }

    /// Type into the box (checks; the owner types).
    pub fn set_query(&self, q: &str) {
        self.inner.entry.set_text(q);
        self.fill();
    }

    /// The paths the rows show now, best first (checks).
    pub fn shown(&self) -> Vec<String> {
        self.inner.shown.borrow().clone()
    }

    /// Enter (checks).
    pub fn press_enter(&self) {
        self.inner.entry.emit_activate();
    }

    fn wire(&self) {
        let i = &self.inner;
        let me = Rc::downgrade(&self.inner);
        i.entry.connect_search_changed(move |_| {
            if let Some(inner) = me.upgrade() {
                Jump { inner }.fill();
            }
        });
        let me = Rc::downgrade(&self.inner);
        i.entry.connect_activate(move |_| {
            let Some(inner) = me.upgrade() else { return };
            let j = Jump { inner };
            // Enter before the typing pause: rank what is typed now
            if *j.inner.ranked_for.borrow() != j.inner.entry.text() {
                j.fill();
            }
            let n = j.inner.list.selected_row().map_or(0, |r| r.index().max(0) as usize);
            j.open_row(n);
        });
        let me = Rc::downgrade(&self.inner);
        i.entry.connect_stop_search(move |_| {
            if let Some(inner) = me.upgrade() {
                inner.pop.popdown();
            }
        });
        let me = Rc::downgrade(&self.inner);
        i.list.connect_row_activated(move |_, row| {
            if let Some(inner) = me.upgrade() {
                Jump { inner }.open_row(row.index().max(0) as usize);
            }
        });
        // ↑ / ↓ move through the list while typing
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = Rc::downgrade(&self.inner);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(inner) = me.upgrade() else { return glib::Propagation::Proceed };
            let by = match key {
                gtk::gdk::Key::Down | gtk::gdk::Key::KP_Down => 1,
                gtk::gdk::Key::Up | gtk::gdk::Key::KP_Up => -1,
                _ => return glib::Propagation::Proceed,
            };
            let cur = inner.list.selected_row().map_or(-1, |r| r.index());
            let n = inner.shown.borrow().len() as i32;
            if n > 0 {
                let next = (cur + by).clamp(0, n - 1);
                if let Some(r) = inner.list.row_at_index(next) {
                    inner.list.select_row(Some(&r));
                    scroll_to(&inner.list, &r);
                }
            }
            glib::Propagation::Stop
        });
        i.entry.add_controller(keys);
    }

    /// Get the project's file list again (worker thread).
    fn refresh(&self) {
        let i = &self.inner;
        let turn = i.turn.get() + 1;
        i.turn.set(turn);
        let script = crate::search::in_project(&i.root, &files_command(true), &files_command(false), None);
        let shell = i.shell.clone();
        let me = Rc::downgrade(&self.inner);
        crate::servers::background(
            move || shell.run(&script),
            move |r| {
                let Some(inner) = me.upgrade() else { return };
                if inner.turn.get() != turn {
                    return;
                }
                match r {
                    Ok(reply) => {
                        if !reply.err.is_empty() {
                            eprintln!("safyre-code: listing files: {}", reply.err);
                        }
                        *inner.files.borrow_mut() = parse_files(&reply.out);
                        inner.capped.set(reply.capped);
                        inner.loaded.set(true);
                    }
                    Err(e) => {
                        inner.status.set_text(&e);
                        inner.status.set_visible(true);
                        return;
                    }
                }
                Jump { inner }.fill();
            },
        );
    }

    /// Rank the files for what is typed and show the best.
    fn fill(&self) {
        let i = &self.inner;
        while let Some(r) = i.list.row_at_index(0) {
            i.list.remove(&r);
        }
        let files = i.files.borrow();
        let ranked = rank(&i.entry.text(), &files);
        let shown: Vec<String> = ranked.iter().take(SHOWN).map(|&n| files[n].clone()).collect();
        for path in &shown {
            let (dir, name) = match path.rsplit_once('/') {
                Some((d, n)) => (d, n),
                None => ("", path.as_str()),
            };
            let name_l = gtk::Label::new(Some(name));
            name_l.add_css_class("jump-name");
            name_l.set_xalign(0.0);
            let dir_l = gtk::Label::new(Some(dir));
            dir_l.add_css_class("dim");
            dir_l.set_xalign(0.0);
            dir_l.set_hexpand(true);
            dir_l.set_ellipsize(gtk::pango::EllipsizeMode::Start);
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            b.append(&name_l);
            b.append(&dir_l);
            i.list.append(&b);
        }
        if let Some(r) = i.list.row_at_index(0) {
            i.list.select_row(Some(&r));
        }
        let note = if !i.loaded.get() {
            Some("Looking for files…")
        } else if files.is_empty() {
            Some("No files here")
        } else if ranked.is_empty() {
            Some("No file matches")
        } else if i.capped.get() {
            Some("Too many files to list them all — some are missing here")
        } else {
            None
        };
        i.status.set_visible(note.is_some());
        i.status.set_text(note.unwrap_or(""));
        drop(files);
        *i.shown.borrow_mut() = shown;
        *i.ranked_for.borrow_mut() = i.entry.text().to_string();
    }

    fn open_row(&self, n: usize) {
        let i = &self.inner;
        let Some(rel) = i.shown.borrow().get(n).cloned().filter(|r| crate::search::inside(r)) else { return };
        match i.tabs.open(&join(&i.root, &rel)) {
            Ok(()) => i.pop.popdown(),
            Err(e) => {
                eprintln!("safyre-code: opening {rel}: {e:#}");
                i.status.set_text("Couldn't open that file");
                i.status.set_visible(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranked(q: &str, paths: &[&str]) -> Vec<String> {
        let v: Vec<String> = paths.iter().map(|s| s.to_string()).collect();
        rank(q, &v).into_iter().map(|i| v[i].clone()).collect()
    }

    #[test]
    fn rank_basename_first() {
        // "main" is in both paths, but only one file is called main
        assert_eq!(ranked("main", &["src/main/app.rs", "lib/main.rs"]), ["lib/main.rs", "src/main/app.rs"]);
        // a whole-name hit beats a scattered one; then shorter paths
        assert_eq!(
            ranked("app", &["a/p/p/x.rs", "src/apple.rs", "deep/er/app.js", "app.js"]),
            ["app.js", "deep/er/app.js", "src/apple.rs", "a/p/p/x.rs"]
        );
        // case doesn't matter
        assert_eq!(ranked("READ", &["docs/x.md", "README.md"]), ["README.md"]);
    }

    #[test]
    fn rank_subsequence() {
        assert_eq!(ranked("wnrs", &["src/window.rs", "src/tree.rs", "src/wn/rs.txt"]), ["src/window.rs", "src/wn/rs.txt"]);
        assert_eq!(ranked("srcwin", &["src/window.rs", "src/tree.rs"]), ["src/window.rs"]);
        assert_eq!(ranked("zz", &["src/window.rs"]), Vec::<String>::new());
        // spaces in the query are ignored; empty query: everything, in order
        assert_eq!(ranked("win rs", &["src/window.rs"]), ["src/window.rs"]);
        assert_eq!(ranked("", &["b", "a"]), ["b", "a"]);
    }

    #[test]
    fn parse_files_keeps_paths_inside_and_drops_a_cut_off_name() {
        assert_eq!(parse_files("a\0../b\0/etc/x\0d/../../e\0x\n..\0c\0par"), ["a", "c", "x\n.."]);
        assert_eq!(parse_files("./a\0"), ["a"]);
    }

    #[test]
    fn files_command_lists_files_and_skips_folders() {
        use std::process::Command;
        for git in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let p = d.path();
            for f in ["a.txt", "-rf", "dir:x/b c.txt", "node_modules/m.js", "src/build/o.txt", "dist/o", ".venv/o", "__pycache__/o"] {
                std::fs::create_dir_all(p.join(f).parent().unwrap()).unwrap();
                std::fs::write(p.join(f), "x").unwrap();
            }
            std::fs::write(p.join("build"), "a file called build is kept").unwrap();
            if git {
                let init = "git init -q . && git add a.txt && printf 'ignored\\n' > .gitignore && echo x > ignored";
                assert!(Command::new("sh").arg("-c").arg(init).current_dir(p).status().unwrap().success());
            }
            let out = Command::new("sh").arg("-c").arg(files_command(git)).current_dir(p).output().unwrap();
            let mut want = vec!["-rf", "a.txt", "build", "dir:x/b c.txt"];
            if git {
                want.push(".gitignore");
                want.sort();
            }
            assert_eq!(parse_files(&String::from_utf8_lossy(&out.stdout)), want, "git {git}");
        }
    }
}
