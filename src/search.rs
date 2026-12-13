//! Find in project (Ctrl/Super+Shift+F): `git grep` in Git repos, else
//! `grep -r`, run in the project folder (here, or on the server over the
//! shared connection) on a worker thread. Results show in the files pane.

use crate::editor::view::EditorTabs;
use crate::fs::local::LocalFs;
use crate::fs::remote::RemoteFs;
use crate::fs::{Changed, Expect, Kind, Loaded, ProjectFs, SKIP, Stamp};
use crate::ssh::Conn;
use crate::ssh::quote::sh;
use crate::tree::join;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

/// At most this many result lines are shown (a huge repo can't freeze the drop).
pub const LIMIT: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Relative to the project folder.
    pub path: String,
    /// 1-based.
    pub line: u32,
    pub text: String,
}

/// The search command, run in the project folder. The query is one quoted
/// word after `-e` (a leading `-` can't become an option, nothing in it is
/// special to the shell); plain text (`-F`) unless `regex` (`-E`); `case` =
/// match case. Output: `path NUL line NUL text` (git) or `path NUL line:text`
/// (grep), one hit per line; binary files and the skip-list folders left out.
/// Needs GNU grep (or git) where it runs.
pub fn command(is_git: bool, query: &str, regex: bool, case: bool) -> String {
    let kind = if regex { "-E" } else { "-F" };
    let case = if case { "" } else { " -i" };
    let q = sh(query);
    if is_git {
        // user settings must not change the output format
        format!(
            "git -c grep.column=false -c grep.fullName=false -c core.quotePath=false grep --no-color -n -I -z --untracked {kind}{case} -e {q} -- . {}",
            git_excludes()
        )
    } else {
        let ex: Vec<String> = SKIP.iter().map(|d| format!("--exclude-dir={}", sh(d))).collect();
        format!("grep -rnIs --null {kind}{case} {} -e {q} -- .", ex.join(" "))
    }
}

/// Pathspecs leaving the skip-list folders out, at any depth (git).
pub fn git_excludes() -> String {
    SKIP.iter().map(|d| sh(&format!(":(exclude,glob)**/{d}/**"))).collect::<Vec<_>>().join(" ")
}

/// A path from a listing that stays inside the project: relative, no `..`.
pub fn inside(rel: &str) -> bool {
    !rel.is_empty() && !rel.starts_with('/') && rel.split('/').all(|c| c != "..")
}

/// Parse [`command`]'s output, record by record: name NUL line (NUL or
/// `:`) text newline. The name ends at the NUL, so colons and even newlines
/// in names (`a:b.txt`, a folder called `x\n..`) are kept as they are.
/// Paths leading out of the project are dropped, and so is a last record
/// cut off by the output cap.
pub fn parse(out: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut rest = out;
    while let Some(nul) = rest.find('\0') {
        let (name, after) = (&rest[..nul], &rest[nul + 1..]);
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || !matches!(after.as_bytes().get(digits), Some(b'\0' | b':')) {
            // not a record: skip a line
            match rest.find('\n') {
                Some(n) => rest = &rest[n + 1..],
                None => break,
            }
            continue;
        }
        let body = &after[digits + 1..];
        let Some(end) = body.find('\n') else { break }; // cut off
        let path = name.strip_prefix("./").unwrap_or(name);
        if let (true, Ok(line)) = (inside(path), after[..digits].parse()) {
            hits.push(Hit { path: path.to_string(), line, text: body[..end].to_string() });
        }
        rest = &body[end + 1..];
    }
    hits
}

// ---- running it ----

/// Bytes of output read at most (names, or result lines: long minified lines
/// can't flood the drop either).
pub const MAX_OUTPUT: usize = 4_000_000;

/// A script running `git_cmd` in a Git work tree, else `plain_cmd`, in the
/// project folder; output capped at `lines` lines (if any) and
/// [`MAX_OUTPUT`] bytes. Git is looked for on each run (one cheap call, so a
/// later `git init` counts).
pub fn in_project(root: &str, git_cmd: &str, plain_cmd: &str, lines: Option<usize>) -> String {
    let lines = lines.map(|n| format!(" | head -n {n}")).unwrap_or_default();
    crate::ssh::framed(&format!(
        "cd -- {} || exit 1; \
         if command -v git >/dev/null 2>&1 && [ \"$(git rev-parse --is-inside-work-tree 2>/dev/null)\" = true ]; \
         then {git_cmd}; else {plain_cmd}; fi{lines} | head -c {MAX_OUTPUT}",
        sh(root)
    ))
}

/// The whole search, ready for `sh -c` here or on the server.
pub fn script(root: &str, query: &str, regex: bool, case: bool) -> String {
    in_project(root, &command(true, query, regex, case), &command(false, query, regex, case), Some(LIMIT + 1))
}

/// Where a project's commands run.
#[derive(Clone, Debug)]
pub enum Shell {
    Local,
    Remote(Conn),
}

impl Shell {
    pub fn conn(&self) -> Option<Conn> {
        match self {
            Shell::Local => None,
            Shell::Remote(c) => Some(c.clone()),
        }
    }

    /// File access for a worker thread.
    pub fn fs(&self) -> Box<dyn ProjectFs> {
        match self {
            Shell::Local => Box::new(LocalFs),
            Shell::Remote(c) => Box::new(RemoteFs::new(c.clone())),
        }
    }

    /// Run an [`in_project`] script (blocking: call from a worker thread).
    /// Err is for the owner.
    pub fn run(&self, script: &str) -> Result<Reply, String> {
        let out = match self {
            Shell::Local => std::process::Command::new("sh")
                .arg("-c")
                .arg(script)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| {
                    eprintln!("safyre-code: running sh: {e}");
                    "Couldn't search here".to_string()
                })?,
            Shell::Remote(c) => c.run(script, None).map_err(|e| e.to_string())?,
        };
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let Some(reply) = crate::ssh::after_begin(&out.stdout) else {
            eprintln!("safyre-code: search: unexpected reply: {stderr}");
            return Err("Couldn't search here".into());
        };
        // the pipeline ends in `head`: only `cd` failing makes the script fail
        if !out.status.success() {
            eprintln!("safyre-code: search: {stderr}");
            return Err("The project folder isn't there any more".into());
        }
        Ok(Reply { out: String::from_utf8_lossy(reply).into_owned(), err: stderr, capped: reply.len() >= MAX_OUTPUT })
    }
}

/// What a script printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub out: String,
    /// Its complaints (empty when all went well).
    pub err: String,
    /// The output reached [`MAX_OUTPUT`]: there was more.
    pub capped: bool,
}

// ---- replacing ----

/// The search's own matching, for counting and replacing in file text:
/// plain text unless `regex`; line by line, as grep does.
#[derive(Clone, Debug)]
pub struct Matcher {
    re: regex::Regex,
    regex: bool,
}

impl Matcher {
    /// Err: the pattern can't be used here (grep's patterns and these differ
    /// in rare corners, e.g. back-references).
    pub fn new(query: &str, regex: bool, case: bool) -> Result<Matcher, regex::Error> {
        let pat = if regex { query.to_string() } else { regex::escape(query) };
        let re = regex::RegexBuilder::new(&pat).case_insensitive(!case).build()?;
        Ok(Matcher { re, regex })
    }

    /// Each match as (byte range in `text`, its replacement), in order. With
    /// a pattern, `$1` / `${name}` in `with` bring in groups; plain text is
    /// put in as written. No match spans two lines.
    pub fn replacements(&self, text: &str, with: &str) -> Vec<(Range<usize>, String)> {
        let mut out = Vec::new();
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            let body = line.strip_suffix('\n').unwrap_or(line);
            for caps in self.re.captures_iter(body) {
                let m = caps.get(0).expect("group 0 is the match");
                let new = if self.regex {
                    let mut s = String::new();
                    caps.expand(with, &mut s);
                    s
                } else {
                    with.to_string()
                };
                out.push((at + m.start()..at + m.end(), new));
            }
            at += line.len();
        }
        out
    }

    /// The pattern matches empty text (`x*`, `^`): replacing with it would
    /// put text between every letter, so it isn't used for replacing.
    pub fn matches_empty(&self) -> bool {
        self.re.is_match("")
    }

    /// Numbers (1-based) of the lines with a match, as the search lists them.
    pub fn lines(&self, text: &str) -> Vec<u32> {
        text.split_inclusive('\n')
            .enumerate()
            .filter(|(_, l)| self.re.is_match(l.strip_suffix('\n').unwrap_or(l)))
            .map(|(n, _)| n as u32 + 1)
            .collect()
    }

    /// With a pattern, every group `with` names (`$1`, `$name`, `${name}`)
    /// must exist: a missing one would quietly turn into nothing (`$price`
    /// in a PHP or JS line). Err holds the first missing one as written.
    /// Plain text is put in as written, `$` and all.
    pub fn check_with(&self, with: &str) -> Result<(), String> {
        if !self.regex {
            return Ok(());
        }
        let (b, mut i) = (with.as_bytes(), 0);
        while i < b.len() {
            if b[i] != b'$' {
                i += 1;
                continue;
            }
            let (name, written, next) = match b.get(i + 1) {
                Some(b'$') => {
                    i += 2;
                    continue;
                }
                Some(b'{') => match with[i + 2..].find('}') {
                    Some(e) => (&with[i + 2..i + 2 + e], &with[i..i + 3 + e], i + 3 + e),
                    None => {
                        i += 1;
                        continue;
                    }
                },
                _ => {
                    let n = b[i + 1..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_').count();
                    (&with[i + 1..i + 1 + n], &with[i..i + 1 + n], i + 1 + n)
                }
            };
            if !name.is_empty() || written.starts_with("${") {
                let ok = match name.parse::<usize>() {
                    Ok(n) => n < self.re.captures_len(),
                    Err(_) => self.re.capture_names().any(|g| g == Some(name)),
                };
                if !ok {
                    return Err(written.to_string());
                }
            }
            i = next.max(i + 1);
        }
        Ok(())
    }

    /// `text` with every match replaced, and how many there were.
    pub fn replace(&self, text: &str, with: &str) -> (String, usize) {
        let reps = self.replacements(text, with);
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (r, new) in &reps {
            out.push_str(&text[last..r.start]);
            out.push_str(new);
            last = r.end;
        }
        out.push_str(&text[last..]);
        (out, reps.len())
    }

    /// The first match in one line of text (char columns), to select it.
    pub fn first_in(&self, line: &str) -> Option<Range<usize>> {
        let m = self.re.find(line)?;
        let start = line[..m.start()].chars().count();
        Some(start..start + line[m.start()..m.end()].chars().count())
    }
}

/// Why replace-all left a file alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Skip {
    /// Binary, huge, odd characters, or read-only here.
    CantChange,
    Unreadable,
    /// Different from when it was counted.
    Changed,
    /// Writing it failed.
    NotSaved,
    /// Its matching lines aren't the ones the search listed (changed since,
    /// or a pattern that matches differently when replacing).
    Differs,
}

impl Skip {
    fn words(self) -> &'static str {
        match self {
            Skip::CantChange => "can't be changed here",
            Skip::Unreadable => "couldn't be read",
            Skip::Changed | Skip::Differs => "changed since the search",
            Skip::NotSaved => "couldn't be saved",
        }
    }
}

/// Replace-all on one closed file read from disk: its new text and how
/// many matches, or why it is skipped. Only plain text we may write is
/// changed (never binary, huge, lossy or read-only files).
pub fn plan(file: &Loaded, m: &Matcher, with: &str) -> Result<(String, usize), Skip> {
    if file.kind != Kind::Text || file.read_only {
        return Err(Skip::CantChange);
    }
    Ok(m.replace(&file.text, with))
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "Replace 3 matches in 2 files?"
pub fn question(matches: usize, files: usize) -> String {
    format!("Replace {} in {}?", plural(matches, "match", "matches"), plural(files, "file", "files"))
}

/// "Replaced 3 in 2 files." plus what was left alone and why.
pub fn outcome(matches: usize, files: usize, skipped: &[(String, Skip)]) -> String {
    let mut s = format!("Replaced {matches} in {}.", plural(files, "file", "files"));
    if !skipped.is_empty() {
        s.push(' ');
        s.push_str(&skipped_words(skipped));
    }
    s
}

/// "Left alone: a.png and b.bin (can't be changed here); c.js (changed since the search)."
pub fn skipped_words(skipped: &[(String, Skip)]) -> String {
    let mut v = skipped.to_vec();
    v.sort_by_key(|(_, s)| *s);
    let groups: Vec<String> = v
        .chunk_by(|a, b| a.1 == b.1)
        .map(|g| {
            let paths: Vec<String> = g.iter().map(|(p, _)| p.clone()).collect();
            format!("{} ({})", crate::window::file_list(&paths), g[0].1.words())
        })
        .collect();
    format!("Left alone: {}.", groups.join("; "))
}

/// Tabs changed by replace-all that can't save until the owner picks.
pub fn waiting_words(paths: &[String]) -> String {
    let (verb, tab) = if paths.len() == 1 { ("is", "its open tab") } else { ("are", "their open tabs") };
    format!("{} {verb} changed in {tab} only, not saved yet: see the note there.", crate::window::file_list(paths))
}

/// "12 lines in 3 files", or that more were cut off.
pub fn summary(hits: &[Hit], truncated: bool) -> String {
    let files: std::collections::BTreeSet<&str> = hits.iter().map(|h| h.path.as_str()).collect();
    if truncated {
        return format!("Showing the first {} — narrow the search to see the rest", plural(hits.len(), "line", "lines"));
    }
    if hits.is_empty() {
        return "Nothing found".into();
    }
    format!("Found on {} in {}", plural(hits.len(), "line", "lines"), plural(files.len(), "file", "files"))
}

/// A closed file counted for replace-all: its text with the matches replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// As read when counting: the file is only written if it still has it.
    pub stamp: Stamp,
    pub text: String,
    pub count: usize,
}

/// Count one closed file for replace-all (worker thread). `lines`: the
/// lines the search listed in it; a file matching on other lines is left
/// alone ([`Skip::Differs`]).
pub fn count_file(fs: &dyn ProjectFs, path: &str, m: &Matcher, with: &str, lines: &[u32]) -> Result<Planned, Skip> {
    let file = fs.read(path).map_err(|e| {
        eprintln!("safyre-code: replace: reading {path}: {e:#}");
        Skip::Unreadable
    })?;
    let (text, count) = plan(&file, m, with)?;
    if m.lines(&file.text) != lines {
        return Err(Skip::Differs);
    }
    Ok(Planned { stamp: file.stamp, text, count })
}

/// Write one counted file (worker thread), unless it changed since it was
/// counted (then it is left alone, as a tab never overwrites an outside
/// change). `None`: count it now first (`lines` as for [`count_file`]).
/// Returns how many were replaced.
pub fn write_file(fs: &dyn ProjectFs, path: &str, planned: Option<Planned>, m: &Matcher, with: &str, lines: &[u32]) -> Result<usize, Skip> {
    let p = match planned {
        Some(p) => p,
        None => count_file(fs, path, m, with, lines)?,
    };
    if p.count == 0 {
        return Ok(0);
    }
    // the write checks the stamp itself, in the same step
    fs.write(path, p.text.as_bytes(), Expect::Stamp(p.stamp)).map(|_| p.count).map_err(|e| {
        if e.downcast_ref::<Changed>().is_some() {
            return Skip::Changed;
        }
        eprintln!("safyre-code: replace: writing {path}: {e:#}");
        Skip::NotSaved
    })
}

// ---- the results panel ----

/// One row of the results list.
enum Row {
    File { path: String, lines: usize },
    Hit(Hit),
}

/// What the list shows now; replace-all works on exactly this.
#[derive(Clone)]
struct Shown {
    query: String,
    regex: bool,
    case: bool,
    hits: Vec<Hit>,
    truncated: bool,
}

/// Find in project, in the files pane: query, Aa / .* toggles, replace row,
/// then results grouped by file. Click a line to open the file there.
#[derive(Clone)]
pub struct SearchPanel {
    inner: Rc<Inner>,
}

struct Inner {
    root: String,
    shell: Shell,
    tabs: EditorTabs,
    widget: gtk::Box,
    back: gtk::Button,
    entry: gtk::SearchEntry,
    case: gtk::ToggleButton,
    regex: gtk::ToggleButton,
    with: gtk::Entry,
    replace: gtk::Button,
    status: gtk::Label,
    /// What the last replace-all did.
    note: gtk::Label,
    store: gio::ListStore,
    list: gtk::ListView,
    /// Bumped by each search; older answers are dropped.
    turn: Cell<u64>,
    shown: RefCell<Option<Shown>>,
    /// A replace-all is being counted, asked about or written.
    busy: Cell<bool>,
}

fn label(class: &str) -> gtk::Label {
    let l = gtk::Label::new(None);
    l.add_css_class(class);
    l.set_xalign(0.0);
    l
}

impl SearchPanel {
    pub fn new(tabs: EditorTabs, root: &str, shell: Shell) -> SearchPanel {
        let root = if root.len() > 1 { root.trim_end_matches('/') } else { root }.to_string();
        let title = label("search-title");
        title.set_text("Find in project");
        title.set_hexpand(true);
        let back = gtk::Button::with_label("← Files");
        back.add_css_class("bead");
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        head.append(&title);
        head.append(&back);
        let entry = gtk::SearchEntry::builder().placeholder_text("Find in project").hexpand(true).search_delay(300).build();
        let case = gtk::ToggleButton::with_label("Aa");
        case.set_tooltip_text(Some("Match case"));
        let regex = gtk::ToggleButton::with_label(".*");
        regex.set_tooltip_text(Some("Search with a pattern (regular expression)"));
        let find_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        find_row.append(&entry);
        find_row.append(&case);
        find_row.append(&regex);
        let with = gtk::Entry::builder().placeholder_text("Replace with").hexpand(true).build();
        let replace = gtk::Button::with_label("Replace all");
        replace.add_css_class("bead");
        replace.set_sensitive(false);
        let replace_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        replace_row.append(&with);
        replace_row.append(&replace);
        let status = label("search-status");
        status.set_wrap(true);
        let note = label("search-note");
        note.set_wrap(true);
        note.set_visible(false);

        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::builder().model(&store).autoselect(false).can_unselect(true).build();
        let list = gtk::ListView::builder().model(&selection).single_click_activate(true).build();
        list.add_css_class("search-results");
        let scroll = gtk::ScrolledWindow::builder().child(&list).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();

        let widget = gtk::Box::new(gtk::Orientation::Vertical, 6);
        widget.add_css_class("search-panel");
        for w in [head.upcast_ref::<gtk::Widget>(), find_row.upcast_ref(), replace_row.upcast_ref(), status.upcast_ref(), note.upcast_ref(), scroll.upcast_ref()] {
            widget.append(w);
        }
        let me = SearchPanel {
            inner: Rc::new(Inner {
                root,
                shell,
                tabs,
                widget,
                back,
                entry,
                case,
                regex,
                with,
                replace,
                status,
                note,
                store,
                list,
                turn: Cell::new(0),
                shown: RefCell::new(None),
                busy: Cell::new(false),
            }),
        };
        me.wire();
        me
    }

    pub fn widget(&self) -> gtk::Widget {
        self.inner.widget.clone().upcast()
    }

    /// "← Files" was pressed.
    pub fn connect_back(&self, f: impl Fn() + 'static) {
        self.inner.back.connect_clicked(move |_| f());
    }

    /// Put the keyboard in the query box (all of it selected), optionally
    /// starting from `text` (the editor's selection).
    pub fn focus(&self, text: Option<&str>) {
        let e = &self.inner.entry;
        if let Some(t) = text {
            e.set_text(t);
        }
        e.grab_focus();
        e.select_region(0, -1);
    }

    /// The status line and the last replace-all's outcome (checks).
    pub fn status(&self) -> (String, Option<String>) {
        let i = &self.inner;
        (i.status.text().to_string(), i.note.is_visible().then(|| i.note.text().to_string()))
    }

    /// Set the query and options and search now (checks; the owner types).
    pub fn set_query(&self, query: &str, regex: bool, case: bool) {
        let i = &self.inner;
        i.regex.set_active(regex);
        i.case.set_active(case);
        i.entry.set_text(query);
        self.search(false);
    }

    /// Fill "Replace with" (checks; the owner types).
    pub fn set_replacement(&self, with: &str) {
        self.inner.with.set_text(with);
    }

    /// Press Replace all (checks).
    pub fn press_replace(&self) {
        self.replace_all();
    }

    /// Open the result in row `n` of the list (checks; the owner clicks).
    pub fn activate(&self, n: u32) {
        self.inner.list.emit_by_name::<()>("activate", &[&n]);
    }

    fn wire(&self) {
        let i = &self.inner;
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let num = label("hit-line");
            num.set_xalign(1.0);
            num.set_width_chars(4);
            let text = label("hit-text");
            text.set_hexpand(true);
            text.set_ellipsize(gtk::pango::EllipsizeMode::End);
            text.set_single_line_mode(true);
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            b.append(&num);
            b.append(&text);
            item.set_child(Some(&b));
        });
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let (Some(obj), Some(b)) = (item.item().and_downcast::<glib::BoxedAnyObject>(), item.child().and_downcast::<gtk::Box>()) else {
                return;
            };
            let (Some(num), Some(text)) = (b.first_child().and_downcast::<gtk::Label>(), b.last_child().and_downcast::<gtk::Label>()) else {
                return;
            };
            match &*obj.borrow::<Row>() {
                Row::File { path, lines } => {
                    b.add_css_class("hit-file");
                    num.set_visible(false);
                    let esc = glib::markup_escape_text(path);
                    text.set_markup(&format!("<b>{esc}</b>  <span alpha=\"55%\">{lines}</span>"));
                    text.set_tooltip_text(Some(path));
                }
                Row::Hit(h) => {
                    b.remove_css_class("hit-file");
                    num.set_visible(true);
                    num.set_text(&h.line.to_string());
                    let shown: String = h.text.trim().chars().take(300).collect();
                    text.set_text(&shown);
                    text.set_tooltip_text(None);
                }
            }
        });
        i.list.set_factory(Some(&factory));

        let me = Rc::downgrade(&self.inner);
        i.list.connect_activate(move |_, pos| {
            let Some(inner) = me.upgrade() else { return };
            let Some(obj) = inner.store.item(pos).and_downcast::<glib::BoxedAnyObject>() else { return };
            let p = SearchPanel { inner };
            let r = match &*obj.borrow::<Row>() {
                Row::File { path, .. } | Row::Hit(Hit { path, .. }) if !inside(path) => Err(anyhow::anyhow!("{path} is outside the project")),
                Row::File { path, .. } => p.inner.tabs.open(&join(&p.inner.root, path)),
                Row::Hit(h) => {
                    let cols = p.inner.shown.borrow().as_ref().and_then(|s| Matcher::new(&s.query, s.regex, s.case).ok()).and_then(|m| m.first_in(&h.text));
                    p.inner.tabs.goto(&join(&p.inner.root, &h.path), h.line, cols)
                }
            };
            if let Err(e) = r {
                eprintln!("safyre-code: opening a search result: {e:#}");
                p.set_note(Some("Couldn't open that file"));
            }
        });

        let me = Rc::downgrade(&self.inner);
        i.entry.connect_search_changed(move |_| {
            if let Some(inner) = me.upgrade() {
                SearchPanel { inner }.search(false);
            }
        });
        let me = Rc::downgrade(&self.inner);
        i.entry.connect_activate(move |_| {
            if let Some(inner) = me.upgrade() {
                SearchPanel { inner }.search(false);
            }
        });
        for t in [&i.case, &i.regex] {
            let me = Rc::downgrade(&self.inner);
            t.connect_toggled(move |_| {
                if let Some(inner) = me.upgrade() {
                    SearchPanel { inner }.search(false);
                }
            });
        }
        let me = Rc::downgrade(&self.inner);
        i.replace.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade() {
                SearchPanel { inner }.replace_all();
            }
        });
        let me = Rc::downgrade(&self.inner);
        i.with.connect_activate(move |_| {
            if let Some(inner) = me.upgrade() {
                SearchPanel { inner }.replace_all();
            }
        });
    }

    fn set_note(&self, text: Option<&str>) {
        self.inner.note.set_visible(text.is_some());
        self.inner.note.set_text(text.unwrap_or(""));
    }

    /// Search for what is in the box now. `keep_note`: leave the last
    /// replace-all's outcome showing (the search after replacing).
    fn search(&self, keep_note: bool) {
        let i = &self.inner;
        let turn = i.turn.get() + 1;
        i.turn.set(turn);
        if !keep_note {
            self.set_note(None);
        }
        let (query, regex, case) = (i.entry.text().to_string(), i.regex.is_active(), i.case.is_active());
        if query.is_empty() {
            self.show(None);
            i.status.set_text("");
            return;
        }
        i.status.set_text("Searching…");
        let (shell, script) = (i.shell.clone(), script(&i.root, &query, regex, case));
        let me = Rc::downgrade(&self.inner);
        crate::servers::background(
            move || shell.run(&script),
            move |r| {
                let Some(inner) = me.upgrade() else { return };
                if inner.turn.get() != turn {
                    return; // a newer search is on its way
                }
                let p = SearchPanel { inner };
                match r {
                    Err(e) => {
                        p.show(None);
                        p.inner.status.set_text(&e);
                    }
                    Ok(reply) => {
                        let mut hits = parse(&reply.out);
                        if hits.is_empty() && !reply.err.is_empty() {
                            eprintln!("safyre-code: search: {}", reply.err);
                            p.show(None);
                            p.inner.status.set_text(if regex { "That pattern doesn't work" } else { "Couldn't search here" });
                            return;
                        }
                        // more than shown: past the line cap (names may hold newlines) or the byte cap
                        let truncated = hits.len() > LIMIT || reply.capped || reply.out.matches('\n').count() > LIMIT;
                        hits.truncate(LIMIT);
                        // grep lists folders in disk order; lines stay in order
                        hits.sort_by(|a, b| a.path.cmp(&b.path));
                        p.inner.status.set_text(&summary(&hits, truncated));
                        p.show(Some(Shown { query, regex, case, hits, truncated }));
                    }
                }
            },
        );
    }

    /// Fill the list (one change for the whole list, so it stays quick).
    fn show(&self, shown: Option<Shown>) {
        let i = &self.inner;
        let mut rows: Vec<glib::Object> = Vec::new();
        if let Some(s) = &shown {
            for group in s.hits.chunk_by(|a, b| a.path == b.path) {
                rows.push(glib::BoxedAnyObject::new(Row::File { path: group[0].path.clone(), lines: group.len() }).upcast());
                rows.extend(group.iter().map(|h| glib::BoxedAnyObject::new(Row::Hit(h.clone())).upcast::<glib::Object>()));
            }
        }
        i.store.splice(0, i.store.n_items(), &rows);
        *i.shown.borrow_mut() = shown;
        self.update_replace();
    }

    fn update_replace(&self) {
        let i = &self.inner;
        let any = i.shown.borrow().as_ref().is_some_and(|s| !s.hits.is_empty());
        i.replace.set_sensitive(any && !i.busy.get());
    }

    fn done(&self, note: Option<&str>) {
        self.inner.busy.set(false);
        if note.is_some() {
            self.set_note(note);
        }
        self.update_replace();
    }

    /// Replace every match shown: count first and ask "Replace N matches in
    /// M files?", then change open files in their tabs (saved as usual) and
    /// the rest on disk, leaving alone any that changed since they were counted.
    fn replace_all(&self) {
        let i = &self.inner;
        if i.busy.get() {
            return;
        }
        let Some(shown) = i.shown.borrow().clone() else { return };
        if shown.hits.is_empty() {
            return;
        }
        if shown.truncated {
            self.set_note(Some("Too many results to replace at once — narrow the search first"));
            return;
        }
        let m = match Matcher::new(&shown.query, shown.regex, shown.case) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("safyre-code: replace: {e}");
                self.set_note(Some("This pattern can't be used for replacing"));
                return;
            }
        };
        if m.matches_empty() {
            self.set_note(Some("This pattern also matches empty text, so it can't be used for replacing"));
            return;
        }
        let with = i.with.text().to_string();
        if let Err(g) = m.check_with(&with) {
            self.set_note(Some(&format!("The pattern has no group {g} for the replacement — write $$ for a plain $")));
            return;
        }
        // the lines the search listed, per file (never a path leading out)
        let mut lines: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        let mut skipped = Vec::new();
        for h in &shown.hits {
            if inside(&h.path) {
                lines.entry(join(&i.root, &h.path)).or_default().push(h.line);
            } else {
                skipped.push((h.path.clone(), Skip::CantChange));
            }
        }
        for v in lines.values_mut() {
            v.dedup();
        }
        let (open, closed): (Vec<String>, Vec<String>) = lines.keys().cloned().partition(|p| i.tabs.view(p).is_some());
        i.busy.set(true);
        self.update_replace();
        self.set_note(Some("Counting…"));
        let (shell, m2, with2, lines2) = (i.shell.clone(), m.clone(), with.clone(), lines.clone());
        let me = Rc::downgrade(&self.inner);
        crate::servers::background(
            move || {
                let fs = shell.fs();
                closed.into_iter().map(|p| (count_file(&*fs, &p, &m2, &with2, &lines2[&p]), p)).collect::<Vec<_>>()
            },
            move |counted| {
                let Some(inner) = me.upgrade() else { return };
                SearchPanel { inner }.ask(Job { shown, m, with, lines, open, counted, skipped });
            },
        );
    }

    fn ask(&self, job: Job) {
        let i = &self.inner;
        let Job { shown, m, with, lines, open, counted, mut skipped } = job;
        let (mut n, mut files) = (0, 0);
        for p in &open {
            // unsaved typing in a tab is the owner's: plain text replaces it as it is
            let check = (shown.regex || !i.tabs.is_unsaved(p)).then(|| lines[p].as_slice());
            match tab_replace(&i.tabs, p, &m, &with, false, check) {
                Some(Ok(k)) if k > 0 => (n, files) = (n + k, files + 1),
                Some(Err(s)) => skipped.push((p.clone(), s)),
                _ => {}
            }
        }
        let mut planned = Vec::new();
        for (r, p) in counted {
            match r {
                Ok(pl) if pl.count > 0 => {
                    (n, files) = (n + pl.count, files + 1);
                    planned.push((p, pl));
                }
                Ok(_) => {}
                Err(s) => skipped.push((p, s)),
            }
        }
        // grep's patterns and ours disagree somewhere: change nothing
        if shown.regex && skipped.iter().any(|(_, s)| *s == Skip::Differs) {
            self.done(Some("This pattern finds different things when replacing — try plain text"));
            return;
        }
        if n == 0 {
            let mut s = "Nothing to replace.".to_string();
            if !skipped.is_empty() {
                s = format!("{s} {}", skipped_words(&skipped));
            }
            self.done(Some(&s));
            return;
        }
        self.set_note(None);
        let mut detail = format!(
            "“{}” becomes “{}”. Open files change in the editor and save as usual; the others are saved now.",
            shown.query, with
        );
        if !skipped.is_empty() {
            detail = format!("{detail} {}", skipped_words(&skipped));
        }
        let Some(window) = i.widget.root().and_downcast::<gtk::Window>() else {
            self.done(None);
            return;
        };
        let job = RefCell::new(Some((m, with, lines, open, planned, skipped)));
        let me = Rc::downgrade(&self.inner);
        crate::dialog::ask(&window, &question(n, files), &detail, &["Cancel", "Replace"], true, move |c| {
            let Some(inner) = me.upgrade() else { return };
            let p = SearchPanel { inner };
            let Some((m, with, lines, open, planned, skipped)) = job.borrow_mut().take() else { return };
            if c == Some(1) {
                p.apply(m, with, lines, open, planned, skipped);
            } else {
                p.done(None);
            }
        });
    }

    fn apply(
        &self,
        m: Matcher,
        with: String,
        lines: BTreeMap<String, Vec<u32>>,
        open: Vec<String>,
        planned: Vec<(String, Planned)>,
        mut skipped: Vec<(String, Skip)>,
    ) {
        let i = &self.inner;
        let (mut n, mut files) = (0, 0);
        // a file whose tab closed meanwhile is counted again from disk
        let mut to_write: Vec<(String, Option<Planned>)> = Vec::new();
        let mut changed_tabs = Vec::new();
        // files opened in a tab since counting are changed there instead
        let all = open.into_iter().map(|p| (p, None)).chain(planned.into_iter().map(|(p, pl)| (p, Some(pl))));
        for (p, pl) in all {
            match tab_replace(&i.tabs, &p, &m, &with, true, None) {
                Some(Ok(0)) => {}
                Some(Ok(k)) => {
                    (n, files) = (n + k, files + 1);
                    changed_tabs.push(p);
                }
                Some(Err(s)) => skipped.push((p, s)),
                None => to_write.push((p, pl)),
            }
        }
        // save the changed tabs now (the usual save rules), so the search
        // run afterwards sees them
        i.tabs.flush();
        // changed in a tab that can't save by itself now (changed outside or
        // deleted): say so instead of counting it as done
        let waiting: Vec<String> = changed_tabs.into_iter().filter(|p| i.tabs.waits_for_owner(p)).collect();
        self.set_note(Some("Replacing…"));
        let shell = i.shell.clone();
        let me = Rc::downgrade(&self.inner);
        crate::servers::background(
            move || {
                let fs = shell.fs();
                to_write
                    .into_iter()
                    .map(|(p, pl)| (write_file(&*fs, &p, pl, &m, &with, lines.get(&p).map_or(&[][..], |l| l.as_slice())), p))
                    .collect::<Vec<_>>()
            },
            move |written| {
                let Some(inner) = me.upgrade() else { return };
                let p = SearchPanel { inner };
                for (r, path) in written {
                    match r {
                        Ok(0) => {}
                        Ok(k) => (n, files) = (n + k, files + 1),
                        Err(s) => skipped.push((path, s)),
                    }
                }
                let mut said = outcome(n, files, &skipped);
                if !waiting.is_empty() {
                    said = format!("{said} {}", waiting_words(&waiting));
                }
                p.done(Some(&said));
                p.search(true);
            },
        );
    }
}

/// A replace-all after counting, before asking.
struct Job {
    shown: Shown,
    m: Matcher,
    with: String,
    /// Lines the search listed, by absolute path.
    lines: BTreeMap<String, Vec<u32>>,
    open: Vec<String>,
    counted: Vec<(Result<Planned, Skip>, String)>,
    skipped: Vec<(String, Skip)>,
}

/// Replace-all in an open tab's text (`apply`), or just count. The tab's
/// usual autosave then saves it; one undo takes it back. None: no tab.
/// `lines`: the lines the search listed; other matching lines → Differs.
fn tab_replace(tabs: &EditorTabs, path: &str, m: &Matcher, with: &str, apply: bool, lines: Option<&[u32]>) -> Option<Result<usize, Skip>> {
    let view = tabs.view(path)?;
    if !view.is_editable() {
        return Some(Err(Skip::CantChange));
    }
    let buf = view.buffer();
    let text = buf.text(&buf.start_iter(), &buf.end_iter(), true).to_string();
    if lines.is_some_and(|l| m.lines(&text) != l) {
        return Some(Err(Skip::Differs));
    }
    let reps = m.replacements(&text, with);
    if apply && !reps.is_empty() {
        // char offsets, applied last to first so the earlier ones stay put
        let (mut byte, mut ch) = (0, 0);
        let mut at = Vec::with_capacity(reps.len());
        for (r, new) in &reps {
            ch += text[byte..r.start].chars().count();
            let start = ch;
            ch += text[r.start..r.end].chars().count();
            byte = r.end;
            at.push((start as i32, ch as i32, new));
        }
        buf.begin_user_action();
        for (s, e, new) in at.iter().rev() {
            let (mut a, mut b) = (buf.iter_at_offset(*s), buf.iter_at_offset(*e));
            buf.delete(&mut a, &mut b);
            buf.insert(&mut a, new);
        }
        buf.end_user_action();
    }
    Some(Ok(reps.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn hit(path: &str, line: u32, text: &str) -> Hit {
        Hit { path: path.into(), line, text: text.into() }
    }

    #[test]
    fn parse_grep_lines_with_colons_in_text() {
        // git grep -z: NUL after the name and after the line number
        let git = "src/a.rs\x0012\0let x = \"a:b:c\";\na:b.txt\x003\0http://x:80/\n";
        assert_eq!(parse(git), [hit("src/a.rs", 12, "let x = \"a:b:c\";"), hit("a:b.txt", 3, "http://x:80/")]);
        // grep --null: NUL after the name, ':' after the line number; "./" dropped
        let grep = "./c:d.txt\x001:x foo:1: bar\n./C:\\win\\path\x007:: \n";
        assert_eq!(parse(grep), [hit("c:d.txt", 1, "x foo:1: bar"), hit("C:\\win\\path", 7, ": ")]);
        // empty text, CRLF files, junk lines are skipped
        assert_eq!(parse("a\x001\0\nb\x002\0x\r\nnot a hit\n\0\n"), [hit("a", 1, ""), hit("b", 2, "x\r")]);
    }

    #[test]
    fn command_quotes_query() {
        for (git, regex, case) in [(true, false, false), (false, false, true), (true, true, true), (false, true, false)] {
            let c = command(git, "it's $(x) `y` -rf", regex, case);
            // one single-quoted word after -e: nothing in it is special to sh
            assert!(c.contains(&format!("-e {}", sh("it's $(x) `y` -rf"))), "{c}");
            assert_eq!(c.contains(" -F "), !regex, "{c}");
            assert_eq!(c.contains(" -E "), regex, "{c}");
            assert_eq!(c.contains(" -i "), !case, "{c}");
            for d in SKIP {
                assert!(c.contains(d), "{d} not skipped: {c}");
            }
        }
        assert!(command(true, "x", false, false).starts_with("git "));
        assert!(command(false, "x", false, false).starts_with("grep "));
    }

    /// Run the real command through /bin/sh in a scratch project.
    fn run(dir: &std::path::Path, git: bool, q: &str, regex: bool, case: bool) -> Vec<Hit> {
        let out = Command::new("sh").arg("-c").arg(command(git, q, regex, case)).current_dir(dir).output().unwrap();
        let mut v = parse(&String::from_utf8_lossy(&out.stdout));
        v.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        v
    }

    fn project(git: bool) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        let w = |name: &str, text: &[u8]| {
            let f = p.join(name);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        };
        w("a.txt", b"rm -rf /\nsay $(x) and `y`\nit's 'q' \"dq\"\nFoo foo\n");
        w("dir:x/b c.txt", b"-rf again\n");
        w("node_modules/m.js", b"-rf foo\n");
        w("src/build/o.txt", b"-rf foo\n");
        w("dist/o.txt", b"-rf foo\n");
        w(".venv/o.txt", b"-rf foo\n");
        w("img.bin", b"-rf\0\x01\x02");
        if git {
            let ok = Command::new("sh").arg("-c").arg("git init -q . && git add a.txt").current_dir(p).status().unwrap();
            assert!(ok.success());
        }
        d
    }

    #[test]
    fn hostile_queries_are_searched_literally() {
        for git in [false, true] {
            let d = project(git);
            let p = d.path();
            let r = run(p, git, "-rf", false, true);
            assert_eq!(r, [hit("a.txt", 1, "rm -rf /"), hit("dir:x/b c.txt", 1, "-rf again")], "git {git}");
            assert_eq!(run(p, git, "$(x)", false, true), [hit("a.txt", 2, "say $(x) and `y`")]);
            assert_eq!(run(p, git, "`y`", false, true), [hit("a.txt", 2, "say $(x) and `y`")]);
            assert_eq!(run(p, git, "it's 'q' \"dq\"", false, true), [hit("a.txt", 3, "it's 'q' \"dq\"")]);
            // case: off by default
            assert_eq!(run(p, git, "FOO", false, false), [hit("a.txt", 4, "Foo foo")]);
            assert_eq!(run(p, git, "FOO", false, true), []);
            // pattern mode
            assert_eq!(run(p, git, "^F.o", true, true), [hit("a.txt", 4, "Foo foo")]);
            // the query ran nothing
            for q in ["$(touch pwned)", "`touch pwned`", "'; touch pwned; '", "x\"; touch pwned; \""] {
                run(p, git, q, false, false);
                run(p, git, q, true, false);
            }
            assert!(!p.join("pwned").exists());
        }
    }

    #[test]
    fn script_runs_in_hostile_folder_and_caps() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("it's $(touch pwned) `x` -rf");
        std::fs::create_dir(&root).unwrap();
        let many: String = (0..LIMIT + 50).map(|i| format!("needle {i}\n")).collect();
        std::fs::write(root.join("a.txt"), many).unwrap();
        let root = root.to_str().unwrap();
        let r = Shell::Local.run(&script(root, "needle", false, true)).unwrap();
        let (hits, err) = (parse(&r.out), r.err);
        assert!(!r.capped);
        assert_eq!(hits.len(), LIMIT + 1, "capped one past the limit, so we know there were more ({err})");
        assert_eq!(hits[0], hit("a.txt", 1, "needle 0"));
        assert!(!d.path().join("pwned").exists());
        // git found in a repo: same answers
        assert!(Command::new("git").args(["init", "-q", "."]).current_dir(root).status().unwrap().success());
        let r = Shell::Local.run(&script(root, "needle 7", false, true)).unwrap();
        assert_eq!(parse(&r.out)[0], hit("a.txt", 8, "needle 7"));
        // a folder that's gone
        let gone = d.path().join("gone");
        assert_eq!(Shell::Local.run(&script(gone.to_str().unwrap(), "x", false, true)).unwrap_err(), "The project folder isn't there any more");
        // a bad pattern: no hits, grep's complaint comes back
        let r = Shell::Local.run(&script(root, "(", true, true)).unwrap();
        assert!(parse(&r.out).is_empty() && !r.err.is_empty());
    }

    #[test]
    fn matcher_counts_and_replaces_line_by_line() {
        let m = Matcher::new("a.b", false, true).unwrap();
        // plain text: the dot is a dot, the replacement is taken as written
        assert_eq!(m.replace("a.b axb a.b\n", "$1"), ("$1 axb $1\n".into(), 2));
        let m = Matcher::new("FOO", false, false).unwrap();
        assert_eq!(m.replace("foo Foo\r\nfOo", "bar"), ("bar bar\r\nbar".into(), 3));
        assert_eq!(m.first_in("ééfoo"), Some(2..5));
        // a pattern with groups; never across lines
        let m = Matcher::new("(\\w+)=(\\w+)", true, true).unwrap();
        assert_eq!(m.replace("a=b\nc = d\nx=y", "$2=$1"), ("b=a\nc = d\ny=x".into(), 2));
        let m = Matcher::new("a\\sb", true, true).unwrap();
        assert_eq!(m.replace("a\nb a b", "-").1, 1);
        assert!(Matcher::new("(", true, true).is_err());
        assert_eq!(Matcher::new("(", false, true).unwrap().replace("f(x)", "[").0, "f[x)");
    }

    #[test]
    fn replace_skips_what_it_cant_change() {
        let m = Matcher::new("x", false, true).unwrap();
        let stamp = Stamp { mtime_ns: 1, size: 1 };
        let file = |text: &str, kind, read_only| Loaded { text: text.into(), kind, stamp, read_only };
        assert_eq!(plan(&file("x x", Kind::Text, false), &m, "y"), Ok(("y y".into(), 2)));
        assert_eq!(plan(&file("x", Kind::Text, true), &m, "y"), Err(Skip::CantChange));
        for k in [Kind::Binary, Kind::Huge, Kind::Lossy] {
            assert_eq!(plan(&file("x", k, false), &m, "y"), Err(Skip::CantChange));
        }
    }

    #[test]
    fn replace_words() {
        assert_eq!(question(3, 2), "Replace 3 matches in 2 files?");
        assert_eq!(question(1, 1), "Replace 1 match in 1 file?");
        assert_eq!(outcome(3, 2, &[]), "Replaced 3 in 2 files.");
        assert_eq!(waiting_words(&["/p/a.txt".into()]), "a.txt is changed in its open tab only, not saved yet: see the note there.");
        assert_eq!(
            waiting_words(&["/p/a.txt".into(), "/p/b.txt".into()]),
            "a.txt and b.txt are changed in their open tabs only, not saved yet: see the note there."
        );
        let skipped = [
            ("/p/c.js".to_string(), Skip::Changed),
            ("/p/a.png".to_string(), Skip::CantChange),
            ("/p/b.bin".to_string(), Skip::CantChange),
        ];
        assert_eq!(
            outcome(1, 1, &skipped),
            "Replaced 1 in 1 file. Left alone: a.png and b.bin (can't be changed here); c.js (changed since the search)."
        );
        let h = |p: &str| hit(p, 1, "");
        assert_eq!(summary(&[h("a"), h("a"), h("b")], false), "Found on 3 lines in 2 files");
        assert_eq!(summary(&[h("a")], false), "Found on 1 line in 1 file");
        assert_eq!(summary(&[], false), "Nothing found");
        assert_eq!(summary(&[h("a")], true), "Showing the first 1 line — narrow the search to see the rest");
    }

    #[test]
    fn replace_on_disk_leaves_changed_files_alone() {
        let d = tempfile::tempdir().unwrap();
        let f = |n: &str| d.path().join(n).to_str().unwrap().to_string();
        std::fs::write(f("a.txt"), "old old\n").unwrap();
        std::fs::write(f("b.txt"), "old\n").unwrap();
        std::fs::write(f("c.bin"), b"old\0").unwrap();
        let m = Matcher::new("old", false, true).unwrap();
        let fs = LocalFs;
        let a = count_file(&fs, &f("a.txt"), &m, "new", &[1]).unwrap();
        assert_eq!((a.count, a.text.as_str()), (2, "new new\n"));
        let b = count_file(&fs, &f("b.txt"), &m, "new", &[1]).unwrap();
        assert_eq!(count_file(&fs, &f("c.bin"), &m, "new", &[1]), Err(Skip::CantChange));
        assert_eq!(count_file(&fs, &f("gone"), &m, "new", &[1]), Err(Skip::Unreadable));
        // b changes after it was counted: left alone
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(f("b.txt"), "old and more\n").unwrap();
        assert_eq!(write_file(&fs, &f("a.txt"), Some(a), &m, "new", &[1]), Ok(2));
        assert_eq!(write_file(&fs, &f("b.txt"), Some(b), &m, "new", &[1]), Err(Skip::Changed));
        assert_eq!(std::fs::read_to_string(f("a.txt")).unwrap(), "new new\n");
        assert_eq!(std::fs::read_to_string(f("b.txt")).unwrap(), "old and more\n");
        // not counted yet (its tab closed meanwhile): counted and written now
        assert_eq!(write_file(&fs, &f("b.txt"), None, &m, "new", &[1]), Ok(1));
        assert_eq!(std::fs::read_to_string(f("b.txt")).unwrap(), "new and more\n");
        // matching on other lines than the search listed: left alone
        std::fs::write(f("a.txt"), "old\nold\n").unwrap();
        assert_eq!(count_file(&fs, &f("a.txt"), &m, "new", &[1]), Err(Skip::Differs));
        assert_eq!(write_file(&fs, &f("a.txt"), None, &m, "new", &[2]), Err(Skip::Differs));
        assert_eq!(write_file(&fs, &f("a.txt"), None, &m, "new", &[1, 2]), Ok(2));
    }

    #[test]
    fn replace_refuses_risky_patterns_and_groups() {
        // \d is a digit here but a plain "d" in grep's patterns: the lines differ
        let m = Matcher::new("a\\d", true, true).unwrap();
        assert_eq!(m.lines("a1\nad\nx\na2"), [1, 4]);
        // patterns matching empty text aren't used for replacing
        for p in ["x*", "^", "$", "(a|)"] {
            assert!(Matcher::new(p, true, true).unwrap().matches_empty(), "{p}");
        }
        assert!(!Matcher::new("x+", true, true).unwrap().matches_empty());
        assert!(Matcher::new("", false, true).unwrap().matches_empty());
        // groups the replacement names must exist
        let m = Matcher::new("(\\w+)=(?P<v>\\w+)", true, true).unwrap();
        for ok in ["$1", "$2", "${1}x", "$v", "${v}", "$$price", "cost: $", "$ 5", "a$$"] {
            assert_eq!(m.check_with(ok), Ok(()), "{ok}");
        }
        for (bad, g) in [("$price", "$price"), ("$1a", "$1a"), ("$3", "$3"), ("${w}", "${w}"), ("${}", "${}"), ("x $1 $nope", "$nope")] {
            assert_eq!(m.check_with(bad), Err(g.to_string()), "{bad}");
        }
        // plain text: `$` is just a dollar
        let m = Matcher::new("price", false, true).unwrap();
        assert_eq!(m.check_with("$price $1"), Ok(()));
        assert_eq!(m.replace("price", "$price $1").0, "$price $1");
    }

    #[test]
    fn byte_cap_is_noticed_and_cut_lines_dropped() {
        let d = tempfile::tempdir().unwrap();
        let long = "needle ".repeat(400); // 2800 bytes a line: the byte cap comes before the line cap
        let text: String = (0..1800).map(|i| format!("{i} {long}\n")).collect();
        std::fs::write(d.path().join("a.txt"), &text).unwrap();
        let r = Shell::Local.run(&script(d.path().to_str().unwrap(), "needle", false, true)).unwrap();
        assert!(r.capped);
        let hits = parse(&r.out);
        assert!(hits.len() < 1800 && hits.len() > 1000, "{}", hits.len());
        // the last hit is whole
        assert!(hits.iter().all(|h| h.text.len() == format!("{} {long}", h.line - 1).len()));
        assert!(summary(&hits, true).starts_with("Showing the first "));
    }

    #[test]
    fn parse_keeps_paths_inside_the_project() {
        // a folder named "x\n.." holding outside.txt: the name ends at the NUL, not the newline
        assert_eq!(parse("x\n../outside.txt\x001\x00hi\n"), [hit("x\n../outside.txt", 1, "hi")]);
        assert_eq!(parse("./x\n../outside.txt\x001:hi\n"), [hit("x\n../outside.txt", 1, "hi")]);
        // never a path leading out of the project
        assert_eq!(parse("../o\x001\x00t\n/etc/passwd\x001\x00t\na/../../b\x001\x00t\nok\x001\x00t\n"), [hit("ok", 1, "t")]);
        // a record cut off by the output cap is dropped
        assert_eq!(parse("a\x001\x00x\nb\x002\x00part"), [hit("a", 1, "x")]);
    }

    #[test]
    fn hostile_folder_names_stay_inside() {
        for git in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("proj");
            std::fs::create_dir_all(root.join("x\n..")).unwrap();
            std::fs::write(d.path().join("outside.txt"), "secret\n").unwrap();
            std::fs::write(root.join("x\n..").join("outside.txt"), "secret\n").unwrap();
            if git {
                assert!(Command::new("git").args(["init", "-q", "."]).current_dir(&root).status().unwrap().success());
            }
            let hits = run(&root, git, "secret", false, true);
            assert_eq!(hits, [hit("x\n../outside.txt", 1, "secret")], "git {git}");
        }
    }

    // ---- gated: SAFYRE_CODE_SSH_TEST=<host alias> ----

    #[test]
    fn remote_search_and_files_hostile() {
        let Some(host) = std::env::var("SAFYRE_CODE_SSH_TEST").ok().filter(|h| !h.is_empty()) else { return };
        let conn = Conn::new(&host);
        let out = conn.run("mktemp -d /tmp/safyre-code-test-XXXXXX", None).expect("ssh to the test host");
        let base = String::from_utf8(out.stdout).unwrap().trim().to_string();
        assert!(base.starts_with("/tmp/safyre-code-test-"), "{base:?}");
        struct Cleanup(Conn, String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.0.run(&format!("rm -rf -- {}", sh(&self.1)), None);
            }
        }
        let _c = Cleanup(conn.clone(), base.clone());
        let root = format!("{base}/it's $(touch pwned) `x` -rf");
        let fs = RemoteFs::new(conn.clone());
        fs.create_dir(&root).unwrap();
        fs.write(&format!("{root}/a:b.txt"), b"say $(x) and `y` -rf\n", Expect::Missing).unwrap();
        fs.create_dir(&format!("{root}/node_modules")).unwrap();
        fs.write(&format!("{root}/node_modules/m.js"), b"-rf\n", Expect::Missing).unwrap();
        let shell = Shell::Remote(conn.clone());
        for q in ["-rf", "$(x)", "`y`"] {
            let r = shell.run(&script(&root, q, false, true)).unwrap();
            assert_eq!(parse(&r.out), [hit("a:b.txt", 1, "say $(x) and `y` -rf")], "{q} {}", r.err);
        }
        for q in ["$(touch pwned)", "'; touch pwned; '", "`touch pwned`"] {
            shell.run(&script(&root, q, true, false)).unwrap();
        }
        let files = in_project(&root, &crate::jump::files_command(true), &crate::jump::files_command(false), None);
        let r = shell.run(&files).unwrap();
        assert_eq!(crate::jump::parse_files(&r.out), ["a:b.txt"]);
        // a folder named "x\n.." beside a file outside the project
        conn.run(&format!("cd {} && mkdir 'x
..' && echo secret > 'x
../outside.txt' && echo secret > ../outside.txt", sh(&root)), None).unwrap();
        let r = shell.run(&script(&root, "secret", false, true)).unwrap();
        assert_eq!(parse(&r.out), [hit("x\n../outside.txt", 1, "secret")]);
        let pwned = conn.run(&format!("find {} -name pwned", sh(&base)), None).unwrap();
        assert!(pwned.stdout.is_empty(), "{}", String::from_utf8_lossy(&pwned.stdout));
    }
}
