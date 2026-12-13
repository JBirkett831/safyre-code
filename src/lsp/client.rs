//! The GTK side: starts a language server for a project's open files (the
//! first one installed, once per project and server), keeps it told about the
//! text, and shows what it says — wavy underlines with their message on
//! hover, and suggestions in the editor's completion popup. A server that
//! can't start or dies is dropped without a word (it gets one restart).
//! Everything stops when the project drop closes.

use super::{Item, Mark, Severity, rpc, servers};
use crate::editor::view::EditorTabs;
use crate::location::Location;
use crate::ssh::Conn;
use crate::ssh::quote::sh;
use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt;
use gtk::prelude::*;
use gtk::subclass::prelude::ObjectSubclassIsExt;
use gtk::{gio, glib};
use serde_json::{Value, json};
use sourceview5::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Text changes reach the server this long after typing stops.
const CHANGE_AFTER: Duration = Duration::from_millis(300);
/// Suggestions that take longer than this aren't shown.
const ANSWER_WITHIN: Duration = Duration::from_secs(3);
/// A local server still there this long after being told to stop is ended.
const KILL_AFTER: Duration = Duration::from_secs(2);
/// A server that ended is started again after this (once).
const RESTART_AFTER: Duration = Duration::from_secs(3);
/// While its server can't be reached, look again this often.
const RECHECK_EVERY: Duration = Duration::from_secs(10);
/// At most this many suggestions in the popup.
const MAX_ITEMS: usize = 200;
const ERROR_RGBA: (f32, f32, f32) = (0.90, 0.25, 0.22);
const WARNING_RGBA: (f32, f32, f32) = (0.88, 0.65, 0.23);

enum Detect {
    NotYet,
    Asking,
    Done(BTreeSet<String>),
}

enum Event {
    Message(Value),
    Gone,
}

type Answer = Box<dyn FnOnce(Option<Value>)>;
/// (text version, word start) a hover answer is for.
type HoverKey = (i64, i32);

/// Language servers for one project drop. Cheap to clone.
#[derive(Clone)]
pub struct Lsp {
    inner: Rc<Inner>,
}

struct Inner {
    root: String,
    /// Some: a server project (servers run there, over ssh).
    conn: Option<Conn>,
    detect: RefCell<Detect>,
    /// Running servers by command line.
    servers: RefCell<HashMap<String, Rc<Server>>>,
    /// Commands that couldn't start or died twice: not tried again.
    failed: RefCell<BTreeSet<String>>,
    /// Commands that ended and wait to be started again (their files too).
    waiting: RefCell<BTreeSet<String>>,
    /// Open files in a language some server could help with.
    docs: RefCell<HashMap<String, Rc<Doc>>>,
    stopped: Cell<bool>,
}

struct Doc {
    path: String,
    uri: String,
    lang: &'static str,
    cands: Vec<String>,
    view: sourceview5::View,
    buffer: sourceview5::Buffer,
    /// Command of the server it is open in.
    server: RefCell<Option<String>>,
    version: Cell<i64>,
    /// Edited since the server last got the text.
    dirty: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    /// The underlines' places move with the text as it is edited.
    marks: RefCell<Vec<Underline>>,
    /// Hover answer for (version, word start), and the one asked for.
    hover: RefCell<Option<(HoverKey, Option<String>)>>,
    hover_asked: Cell<Option<HoverKey>>,
    provider: RefCell<Option<Provider>>,
    /// The view's tooltip handler while open in a server.
    tooltip: RefCell<Option<glib::SignalHandlerId>>,
    /// Text changes, while the tab is open.
    changes: RefCell<Option<glib::SignalHandlerId>>,
}

struct Underline {
    start: gtk::TextMark,
    end: gtk::TextMark,
    severity: Severity,
    message: String,
}

struct Server {
    cmd: String,
    tx: RefCell<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
    pid: i32,
    /// Set once the process has ended and been reaped: its pid may be
    /// someone else's now.
    reaped: Arc<AtomicBool>,
    remote: bool,
    ready: Cell<bool>,
    /// Messages waiting for the server to finish starting.
    queue: RefCell<Vec<Value>>,
    next_id: Cell<i64>,
    pending: RefCell<HashMap<i64, Answer>>,
    restarts: u32,
}

impl Server {
    fn send_now(&self, v: &Value) {
        if let Some(tx) = self.tx.borrow().as_ref() {
            let _ = tx.send(rpc::encode(v));
        }
    }

    fn send(&self, v: Value) {
        if self.ready.get() {
            self.send_now(&v);
        } else {
            self.queue.borrow_mut().push(v);
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn request(&self, method: &str, params: Value, answer: impl FnOnce(Option<Value>) + 'static) {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        self.pending.borrow_mut().insert(id, Box::new(answer));
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    fn started(&self) {
        self.ready.set(true);
        self.send_now(&json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
        let queued: Vec<Value> = self.queue.borrow_mut().drain(..).collect();
        for v in queued {
            self.send_now(&v);
        }
    }

    /// Stop: say so, close its input, hang it up. Unanswered questions get no answer.
    fn stop(&self) {
        self.send_now(&json!({"jsonrpc": "2.0", "method": "exit"}));
        self.tx.borrow_mut().take();
        let pending: Vec<Answer> = self.pending.borrow_mut().drain().map(|(_, a)| a).collect();
        for a in pending {
            a(None);
        }
        let Some(pid) = rustix::process::Pid::from_raw(self.pid) else { return };
        let (remote, reaped) = (self.remote, self.reaped.clone());
        if reaped.load(Ordering::SeqCst) {
            return;
        }
        if !remote {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::HUP);
        }
        // the app waits for this even if its last drop just closed
        let hold = gio::Application::default().map(|a| a.hold());
        glib::timeout_add_local_once(KILL_AFTER, move || {
            let _hold = hold;
            if reaped.load(Ordering::SeqCst) {
                // gone already; the number may be another program's now
            } else if remote {
                // ssh normally ends by itself once the server has; only it is
                // ours to end (the shared connection must stay)
                if rustix::process::test_kill_process(pid).is_ok() {
                    let _ = rustix::process::kill_process(pid, rustix::process::Signal::HUP);
                }
            } else if rustix::process::test_kill_process_group(pid).is_ok() {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            }
        });
    }
}

/// `{line, character}` of a place in the buffer.
fn position(it: &gtk::TextIter) -> Value {
    let b = it.buffer();
    let (s, e) = b.bounds();
    super::position_of(&b.text(&s, &e, true), it.offset() as usize)
}

fn rgba((r, g, b): (f32, f32, f32)) -> gtk::gdk::RGBA {
    gtk::gdk::RGBA::new(r, g, b, 1.0)
}

/// The underline tags ("error", "warning") on a buffer, made on first use.
fn tags(buffer: &sourceview5::Buffer) -> [gtk::TextTag; 2] {
    let table = buffer.tag_table();
    let make = |name: &str, colour| {
        table.lookup(name).unwrap_or_else(|| {
            let t = gtk::TextTag::builder()
                .name(name)
                .underline(gtk::pango::Underline::Error)
                .underline_rgba(&rgba(colour))
                .build();
            table.add(&t);
            t
        })
    };
    [make("error", ERROR_RGBA), make("warning", WARNING_RGBA)]
}

impl Lsp {
    /// Language servers for a project drop's tabs. `conn`: the server's
    /// connection for a server project.
    pub fn new(loc: &Location, conn: Option<Conn>, root: &str, tabs: &EditorTabs) -> Lsp {
        let conn = match loc {
            Location::Local(_) => None,
            Location::Remote { host, .. } => Some(conn.unwrap_or_else(|| Conn::new(host))),
        };
        let me = Lsp {
            inner: Rc::new(Inner {
                root: root.to_string(),
                conn,
                detect: RefCell::new(Detect::NotYet),
                servers: RefCell::new(HashMap::new()),
                failed: RefCell::new(BTreeSet::new()),
                waiting: RefCell::new(BTreeSet::new()),
                docs: RefCell::new(HashMap::new()),
                stopped: Cell::new(false),
            }),
        };
        let w = Rc::downgrade(&me.inner);
        tabs.connect_opened(move |path, view| {
            if let Some(inner) = w.upgrade() {
                Lsp { inner }.opened(path, view);
            }
        });
        let w = Rc::downgrade(&me.inner);
        tabs.connect_closed(move |path| {
            if let Some(inner) = w.upgrade() {
                Lsp { inner }.closed(path);
            }
        });
        let w = Rc::downgrade(&me.inner);
        tabs.connect_saved(move |path| {
            if let Some(inner) = w.upgrade() {
                Lsp { inner }.saved(path);
            }
        });
        me
    }

    /// The drop is closing: stop every server.
    pub fn stop(&self) {
        let i = &self.inner;
        if i.stopped.replace(true) {
            return;
        }
        let docs: Vec<Rc<Doc>> = i.docs.borrow_mut().drain().map(|(_, d)| d).collect();
        for d in docs {
            Self::forget(&d);
        }
        let servers: Vec<Rc<Server>> = i.servers.borrow_mut().drain().map(|(_, s)| s).collect();
        for s in servers {
            s.stop();
        }
    }

    // ---- for checks ----

    /// Commands of the servers running now.
    pub fn running(&self) -> Vec<String> {
        let mut v: Vec<String> = self.inner.servers.borrow().keys().cloned().collect();
        v.sort();
        v
    }

    /// Process id of the server started by `cmd` (local: the server; server
    /// project: its ssh).
    pub fn pid(&self, cmd: &str) -> Option<i32> {
        self.inner.servers.borrow().get(cmd).map(|s| s.pid)
    }

    /// Underlines on a file now: (start, end, is error, message).
    pub fn marks(&self, path: &str) -> Vec<(usize, usize, bool, String)> {
        let docs = self.inner.docs.borrow();
        let Some(d) = docs.get(path) else { return Vec::new() };
        let at = |m: &gtk::TextMark| d.buffer.iter_at_mark(m).offset() as usize;
        d.marks.borrow().iter().map(|m| (at(&m.start), at(&m.end), m.severity == Severity::Error, m.message.clone())).collect()
    }

    /// The hover text at a place in a file, as the tooltip would show it
    /// (asks the server on first call; the answer shows on the next).
    pub fn tooltip_at(&self, path: &str, it: &gtk::TextIter) -> Option<String> {
        let doc = self.inner.docs.borrow().get(path).cloned()?;
        self.tooltip_text(&doc, it)
    }

    // ---- tabs ----

    fn opened(&self, path: &str, view: &sourceview5::View) {
        let i = &self.inner;
        if i.stopped.get() || i.docs.borrow().contains_key(path) {
            return;
        }
        let Ok(buffer) = view.buffer().downcast::<sourceview5::Buffer>() else { return };
        let Some(id) = buffer.language().map(|l| l.id().to_string()) else { return };
        let (Some(lang), cands) = (servers::language_id(&id), servers::candidates(&id)) else { return };
        if cands.is_empty() {
            return;
        }
        let doc = Rc::new(Doc {
            path: path.to_string(),
            uri: super::file_uri(path),
            lang,
            cands,
            view: view.clone(),
            buffer: buffer.clone(),
            server: RefCell::new(None),
            version: Cell::new(1),
            dirty: Cell::new(false),
            timer: RefCell::new(None),
            marks: RefCell::new(Vec::new()),
            hover: RefCell::new(None),
            hover_asked: Cell::new(None),
            provider: RefCell::new(None),
            tooltip: RefCell::new(None),
            changes: RefCell::new(None),
        });
        let (w, p) = (Rc::downgrade(&self.inner), path.to_string());
        let h = buffer.connect_changed(move |_| {
            if let Some(inner) = w.upgrade() {
                Lsp { inner }.changed(&p);
            }
        });
        *doc.changes.borrow_mut() = Some(h);
        i.docs.borrow_mut().insert(path.to_string(), doc.clone());
        if let Some(found) = self.detected() {
            self.attach(&doc, &found);
        }
    }

    fn closed(&self, path: &str) {
        let Some(doc) = self.inner.docs.borrow_mut().remove(path) else { return };
        if let Some(s) = self.server_of(&doc) {
            s.notify("textDocument/didClose", json!({"textDocument": {"uri": doc.uri}}));
        }
        Self::forget(&doc);
    }

    fn saved(&self, path: &str) {
        let Some(doc) = self.doc(path) else { return };
        let Some(s) = self.server_of(&doc) else { return };
        self.send_change(&doc);
        s.notify("textDocument/didSave", json!({"textDocument": {"uri": doc.uri}}));
    }

    fn changed(&self, path: &str) {
        let Some(doc) = self.doc(path) else { return };
        doc.dirty.set(true);
        if doc.server.borrow().is_none() {
            return;
        }
        if let Some(id) = doc.timer.borrow_mut().take() {
            id.remove();
        }
        let (w, p) = (Rc::downgrade(&self.inner), path.to_string());
        let id = glib::timeout_add_local_once(CHANGE_AFTER, move || {
            let Some(inner) = w.upgrade() else { return };
            let me = Lsp { inner };
            if let Some(doc) = me.doc(&p) {
                doc.timer.borrow_mut().take();
                me.send_change(&doc);
            }
        });
        *doc.timer.borrow_mut() = Some(id);
    }

    /// Give the server the whole text now if it changed since it last had it.
    fn send_change(&self, doc: &Doc) {
        if let Some(id) = doc.timer.borrow_mut().take() {
            id.remove();
        }
        let Some(s) = self.server_of(doc) else { return };
        if !doc.dirty.replace(false) {
            return;
        }
        doc.version.set(doc.version.get() + 1);
        let (a, b) = doc.buffer.bounds();
        let text = doc.buffer.text(&a, &b, true);
        s.notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": doc.uri, "version": doc.version.get()}, "contentChanges": [{"text": text.as_str()}]}),
        );
    }

    fn doc(&self, path: &str) -> Option<Rc<Doc>> {
        self.inner.docs.borrow().get(path).cloned()
    }

    fn server_of(&self, doc: &Doc) -> Option<Rc<Server>> {
        let cmd = doc.server.borrow().clone()?;
        self.inner.servers.borrow().get(&cmd).cloned()
    }

    // ---- finding and starting servers ----

    /// What is installed, once known. The first call asks (here: PATH;
    /// on a server: one script) off the main thread.
    fn detected(&self) -> Option<BTreeSet<String>> {
        let i = &self.inner;
        match &*i.detect.borrow() {
            Detect::Done(found) => return Some(found.clone()),
            Detect::Asking => return None,
            Detect::NotYet => {}
        }
        *i.detect.borrow_mut() = Detect::Asking;
        let programs = servers::all_programs();
        let conn = i.conn.clone();
        let w = Rc::downgrade(&self.inner);
        crate::servers::background(
            move || match conn {
                None => Ok(servers::found_here(&programs)),
                Some(c) => {
                    let out = c.run(&servers::detect_script(&programs), None)?;
                    Ok(servers::parse_found(&String::from_utf8_lossy(&out.stdout)))
                }
            },
            move |r: Result<BTreeSet<String>, crate::ssh::SshError>| {
                let Some(inner) = w.upgrade() else { return };
                if inner.stopped.get() {
                    return;
                }
                let me = Lsp { inner };
                match r {
                    Ok(found) => {
                        *me.inner.detect.borrow_mut() = Detect::Done(found.clone());
                        let docs: Vec<Rc<Doc>> = me.inner.docs.borrow().values().cloned().collect();
                        for d in docs {
                            me.attach(&d, &found);
                        }
                    }
                    // couldn't ask (server down): ask again with the next file opened
                    Err(_) => *me.inner.detect.borrow_mut() = Detect::NotYet,
                }
            },
        );
        None
    }

    /// Open a file in its language's server (started if need be), if one is installed.
    fn attach(&self, doc: &Rc<Doc>, found: &BTreeSet<String>) {
        let i = &self.inner;
        if doc.server.borrow().is_some() {
            return;
        }
        let Some(cmd) = servers::pick(&doc.cands, found).map(String::from) else { return };
        // waiting to start again: the file joins it then
        if i.failed.borrow().contains(&cmd) || i.waiting.borrow().contains(&cmd) {
            return;
        }
        let existing = i.servers.borrow().get(&cmd).cloned();
        let server = match existing {
            Some(s) => s,
            None => match self.spawn(&cmd, 0) {
                Some(s) => {
                    i.servers.borrow_mut().insert(cmd.clone(), s.clone());
                    s
                }
                None => {
                    i.failed.borrow_mut().insert(cmd);
                    return;
                }
            },
        };
        *doc.server.borrow_mut() = Some(cmd);
        self.open_in(doc, &server);
        self.show(doc);
    }

    fn open_in(&self, doc: &Doc, server: &Server) {
        doc.dirty.set(false);
        let (a, b) = doc.buffer.bounds();
        let text = doc.buffer.text(&a, &b, true);
        server.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": doc.uri, "languageId": doc.lang, "version": doc.version.get(), "text": text.as_str()}}),
        );
    }

    /// Start `cmd` in the project folder (on the server for a server
    /// project). None: it couldn't start.
    fn spawn(&self, cmd: &str, restarts: u32) -> Option<Rc<Server>> {
        use std::os::unix::process::CommandExt;
        let i = &self.inner;
        let mut c = match &i.conn {
            None => {
                let argv: Vec<&str> = cmd.split_whitespace().collect();
                let mut c = Command::new(argv.first()?);
                c.args(&argv[1..]).current_dir(&i.root);
                c
            }
            Some(conn) => {
                let mut c = Command::new("ssh");
                c.args(conn.master_args())
                    .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"])
                    .args(["-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3"])
                    .args(["-T", "--", conn.host()])
                    .arg(format!("sh -c {}", sh(&servers::remote_script(&i.root, cmd))));
                c
            }
        };
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
        let mut child = c.spawn().ok()?;
        let pid = child.id() as i32;
        let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };
        let (wtx, wrx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for bytes in wrx {
                if input.write_all(&bytes).and_then(|_| input.flush()).is_err() {
                    break;
                }
            }
            // dropping `input` closes the server's stdin
        });
        let (etx, mut erx) = mpsc::unbounded::<Event>();
        let reaped = Arc::new(AtomicBool::new(false));
        let done = reaped.clone();
        std::thread::spawn(move || {
            let mut dec = rpc::Decoder::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match output.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        for m in dec.push(&buf[..n]) {
                            let _ = etx.unbounded_send(Event::Message(m));
                        }
                        if dec.is_broken() {
                            // can't read it any more: end it (on a server,
                            // ending ssh closes its input there)
                            let _ = child.kill();
                            break;
                        }
                    }
                }
            }
            let _ = child.wait();
            done.store(true, Ordering::SeqCst);
            let _ = etx.unbounded_send(Event::Gone);
        });
        let server = Rc::new(Server {
            cmd: cmd.to_string(),
            tx: RefCell::new(Some(wtx)),
            pid,
            reaped,
            remote: i.conn.is_some(),
            ready: Cell::new(false),
            queue: RefCell::new(Vec::new()),
            next_id: Cell::new(1),
            pending: RefCell::new(HashMap::new()),
            restarts,
        });
        let (w, sw) = (Rc::downgrade(&self.inner), Rc::downgrade(&server));
        glib::spawn_future_local(async move {
            loop {
                // the reader ending without a word counts as the server ending
                let ev = erx.next().await.unwrap_or(Event::Gone);
                let (Some(inner), Some(server)) = (w.upgrade(), sw.upgrade()) else { return };
                let me = Lsp { inner };
                match ev {
                    Event::Message(m) => me.message(&server, m),
                    Event::Gone => {
                        me.gone(&server);
                        return;
                    }
                }
            }
        });
        // a server on this machine stops by itself if we go away
        let pid = i.conn.is_none().then(std::process::id);
        let params = super::initialize_params(&i.root, pid);
        let (w, sw) = (Rc::downgrade(&self.inner), Rc::downgrade(&server));
        server.pending.borrow_mut().insert(0, Box::new(move |r: Option<Value>| {
            let Some(s) = sw.upgrade() else { return };
            match (r, w.upgrade()) {
                (Some(_), _) => s.started(),
                // refused to start: stopped and not tried again
                (None, Some(inner)) => Lsp { inner }.give_up(&s),
                (None, None) => {}
            }
        }));
        server.send_now(&json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": params}));
        Some(server)
    }

    // ---- what servers say ----

    fn message(&self, server: &Rc<Server>, m: Value) {
        let method = m["method"].as_str();
        match (method, m.get("id")) {
            // an answer
            (None, Some(id)) => {
                let answer = id.as_i64().and_then(|id| server.pending.borrow_mut().remove(&id));
                if let Some(a) = answer {
                    a(if m.get("error").is_some() { None } else { m.get("result").cloned() });
                }
            }
            // a question from the server: answer plainly so it doesn't wait
            (Some(method), Some(id)) => {
                let result = match method {
                    "workspace/configuration" => {
                        Value::Array(vec![Value::Null; m["params"]["items"].as_array().map_or(0, Vec::len)])
                    }
                    "workspace/workspaceFolders" => {
                        json!([{"uri": super::file_uri(&self.inner.root), "name": self.inner.root.rsplit('/').next().unwrap_or("")}])
                    }
                    _ => Value::Null,
                };
                server.send_now(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
            }
            (Some("textDocument/publishDiagnostics"), None) => self.diagnostics(&m["params"]),
            // messages, progress, logs: nothing to show
            _ => {}
        }
    }

    fn diagnostics(&self, params: &Value) {
        let Some(path) = params["uri"].as_str().and_then(super::uri_path) else { return };
        let Some(doc) = self.doc(&path) else { return };
        if doc.server.borrow().is_none() {
            return;
        }
        // about older text: a newer list follows (edits not sent yet are
        // sent soon; many servers don't say which version a list is for)
        if doc.dirty.get() || params["version"].as_i64().is_some_and(|v| v < doc.version.get()) {
            return;
        }
        let (a, b) = doc.buffer.bounds();
        let text = doc.buffer.text(&a, &b, true);
        let marks = super::diagnostics_to_ranges(&text, &params["diagnostics"]);
        Self::underline(&doc, marks);
    }

    fn underline(doc: &Doc, marks: Vec<Mark>) {
        let [error, warning] = tags(&doc.buffer);
        let (a, b) = doc.buffer.bounds();
        doc.buffer.remove_tag(&error, &a, &b);
        doc.buffer.remove_tag(&warning, &a, &b);
        for old in doc.marks.borrow_mut().drain(..) {
            doc.buffer.delete_mark(&old.start);
            doc.buffer.delete_mark(&old.end);
        }
        let mut kept = Vec::new();
        for m in marks {
            let s = doc.buffer.iter_at_offset(m.start as i32);
            let e = doc.buffer.iter_at_offset(m.end as i32);
            doc.buffer.apply_tag(if m.severity == Severity::Error { &error } else { &warning }, &s, &e);
            // typing at either edge doesn't widen it (as with the tags)
            kept.push(Underline {
                start: doc.buffer.create_mark(None, &s, false),
                end: doc.buffer.create_mark(None, &e, true),
                severity: m.severity,
                message: m.message,
            });
        }
        *doc.marks.borrow_mut() = kept;
    }

    /// A server ended. Started again once, a little later (not while its
    /// server can't be reached); after that its files go without.
    fn gone(&self, server: &Rc<Server>) {
        let i = &self.inner;
        let current = i.servers.borrow().get(&server.cmd).is_some_and(|s| Rc::ptr_eq(s, server));
        if !current {
            return;
        }
        let again = !i.stopped.get() && server.restarts == 0;
        self.drop_server(server, !again);
        if again {
            i.waiting.borrow_mut().insert(server.cmd.clone());
            self.restart_later(server.cmd.clone(), RESTART_AFTER);
        }
    }

    /// A server that won't do: stop it and don't try it again.
    fn give_up(&self, server: &Rc<Server>) {
        let current = self.inner.servers.borrow().get(&server.cmd).is_some_and(|s| Rc::ptr_eq(s, server));
        if current {
            server.stop();
            self.drop_server(server, true);
        }
    }

    /// Take a server out; its files go back to plain (`fail`: for good).
    fn drop_server(&self, server: &Rc<Server>, fail: bool) {
        let i = &self.inner;
        i.servers.borrow_mut().remove(&server.cmd);
        server.tx.borrow_mut().take();
        let pending: Vec<Answer> = server.pending.borrow_mut().drain().map(|(_, a)| a).collect();
        for a in pending {
            a(None);
        }
        if fail {
            i.failed.borrow_mut().insert(server.cmd.clone());
        }
        let docs: Vec<Rc<Doc>> =
            i.docs.borrow().values().filter(|d| d.server.borrow().as_deref() == Some(&server.cmd)).cloned().collect();
        for d in &docs {
            Self::detach(d);
        }
    }

    /// Start `cmd` again after `wait`, once its server answers (a server
    /// project); its files rejoin it.
    fn restart_later(&self, cmd: String, wait: Duration) {
        let w = Rc::downgrade(&self.inner);
        glib::timeout_add_local_once(wait, move || {
            let Some(inner) = w.upgrade() else { return };
            if inner.stopped.get() {
                return;
            }
            let Some(conn) = inner.conn.clone() else {
                Lsp { inner }.revive(&cmd);
                return;
            };
            let w = Rc::downgrade(&inner);
            crate::servers::background(
                move || conn.run(":", None).is_ok(),
                move |up| {
                    let Some(inner) = w.upgrade() else { return };
                    if inner.stopped.get() {
                        return;
                    }
                    let me = Lsp { inner };
                    if up {
                        me.revive(&cmd);
                    } else {
                        // the connection is down: this isn't the server's fault
                        me.restart_later(cmd, RECHECK_EVERY);
                    }
                },
            );
        });
    }

    fn revive(&self, cmd: &str) {
        let i = &self.inner;
        i.waiting.borrow_mut().remove(cmd);
        let Some(s) = self.spawn(cmd, 1) else {
            i.failed.borrow_mut().insert(cmd.to_string());
            return;
        };
        i.servers.borrow_mut().insert(cmd.to_string(), s);
        let found = match &*i.detect.borrow() {
            Detect::Done(f) => f.clone(),
            _ => return,
        };
        let docs: Vec<Rc<Doc>> = i.docs.borrow().values().cloned().collect();
        for d in docs {
            self.attach(&d, &found);
        }
    }

    // ---- showing it ----

    /// Hover text and suggestions for a file now open in a server.
    fn show(&self, doc: &Rc<Doc>) {
        tags(&doc.buffer);
        doc.view.set_has_tooltip(true);
        let (w, p) = (Rc::downgrade(&self.inner), doc.path.clone());
        let h = doc.view.connect_query_tooltip(move |view, x, y, keyboard, tooltip| {
            let Some(inner) = w.upgrade() else { return false };
            let me = Lsp { inner };
            let Some(doc) = me.doc(&p) else { return false };
            let it = if keyboard {
                doc.buffer.iter_at_mark(&doc.buffer.get_insert())
            } else {
                let (bx, by) = view.window_to_buffer_coords(gtk::TextWindowType::Widget, x, y);
                match view.iter_at_location(bx, by) {
                    Some(it) => it,
                    None => return false,
                }
            };
            match me.tooltip_text(&doc, &it) {
                Some(t) => {
                    tooltip.set_text(Some(&t));
                    true
                }
                None => false,
            }
        });
        *doc.tooltip.borrow_mut() = Some(h);
        let provider = Provider::default();
        let (w, p) = (Rc::downgrade(&self.inner), doc.path.clone());
        *provider.imp().ask.borrow_mut() = Some(Rc::new(move |it: &gtk::TextIter| {
            let me = Lsp { inner: w.upgrade()? };
            me.ask(&p, "textDocument/completion", it)
        }));
        doc.view.completion().add_provider(&provider);
        *doc.provider.borrow_mut() = Some(provider);
    }

    /// Back to a plain editor for this file (server gone, tab closed, drop closing).
    fn detach(doc: &Doc) {
        if let Some(id) = doc.timer.borrow_mut().take() {
            id.remove();
        }
        doc.server.borrow_mut().take();
        if let Some(h) = doc.tooltip.borrow_mut().take() {
            doc.view.disconnect(h);
        }
        if let Some(p) = doc.provider.borrow_mut().take() {
            let c = doc.view.completion();
            // a popup still showing its suggestions goes with them
            c.hide();
            c.remove_provider(&p);
        }
        Self::underline(doc, Vec::new());
    }

    /// The tab is gone (or the drop): stop following its text too.
    fn forget(doc: &Doc) {
        Self::detach(doc);
        if let Some(h) = doc.changes.borrow_mut().take() {
            doc.buffer.disconnect(h);
        }
    }

    /// Ask the server about a place in a file (its text sent first).
    fn ask(&self, path: &str, method: &str, it: &gtk::TextIter) -> Option<oneshot::Receiver<Option<Value>>> {
        let doc = self.doc(path)?;
        let server = self.server_of(&doc)?;
        self.send_change(&doc);
        let (tx, rx) = oneshot::channel();
        server.request(method, json!({"textDocument": {"uri": doc.uri}, "position": position(it)}), move |r| {
            let _ = tx.send(r);
        });
        Some(rx)
    }

    /// What the tooltip says at `it`: the problems there, then the server's
    /// hover text (asked once per word; the tooltip asks again when it comes).
    fn tooltip_text(&self, doc: &Rc<Doc>, it: &gtk::TextIter) -> Option<String> {
        let off = it.offset();
        let [error, warning] = tags(&doc.buffer);
        let mut parts: Vec<String> = Vec::new();
        for m in doc.marks.borrow().iter() {
            let tag = if m.severity == Severity::Error { &error } else { &warning };
            let (s, e) = (doc.buffer.iter_at_mark(&m.start).offset(), doc.buffer.iter_at_mark(&m.end).offset());
            // where the underline still is (edits move both with the text)
            if s <= off && off < e && it.has_tag(tag) && !m.message.is_empty() && !parts.contains(&m.message) {
                parts.push(m.message.clone());
            }
        }
        if it.inside_word() || it.ends_word() {
            self.send_change(doc);
            let mut start = *it;
            if !start.starts_word() {
                start.backward_word_start();
            }
            let key = (doc.version.get(), start.offset());
            let cached = doc.hover.borrow().as_ref().filter(|(k, _)| *k == key).map(|(_, t)| t.clone());
            match cached {
                Some(Some(t)) => parts.push(t),
                Some(None) => {}
                None if doc.hover_asked.get() != Some(key) => {
                    doc.hover_asked.set(Some(key));
                    if let Some(rx) = self.ask(&doc.path, "textDocument/hover", it) {
                        let (d, view) = (Rc::downgrade(doc), doc.view.clone());
                        glib::spawn_future_local(async move {
                            let r = glib::future_with_timeout(ANSWER_WITHIN, rx).await;
                            let Some(doc) = d.upgrade() else { return };
                            let text = match r {
                                Ok(Ok(Some(v))) => super::hover_text(&v),
                                _ => None,
                            };
                            let shown = text.is_some();
                            *doc.hover.borrow_mut() = Some((key, text));
                            if shown {
                                view.trigger_tooltip_query();
                            }
                        });
                    }
                }
                None => {}
            }
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
}

// ---- suggestions in the completion popup ----

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;
    use sourceview5::subclass::prelude::*;

    type Ask = Rc<dyn Fn(&gtk::TextIter) -> Option<oneshot::Receiver<Option<Value>>>>;

    #[derive(Default)]
    pub struct Provider {
        pub ask: RefCell<Option<Ask>>,
        /// The last answer, filtered again as typing goes on.
        pub items: RefCell<Vec<Item>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Provider {
        const NAME: &'static str = "SafyreCodeSuggestions";
        type Type = super::Provider;
        type Interfaces = (sourceview5::CompletionProvider,);
    }

    impl ObjectImpl for Provider {}

    impl Provider {
        pub fn model(&self, word: &str) -> gio::ListStore {
            let store = gio::ListStore::new::<super::Proposal>();
            for item in super::super::filter_items(&self.items.borrow(), word).into_iter().take(MAX_ITEMS) {
                store.append(&super::Proposal::new(item));
            }
            store
        }
    }

    impl CompletionProviderImpl for Provider {
        fn populate_future(
            &self,
            context: &sourceview5::CompletionContext,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<gio::ListModel, glib::Error>>>> {
            let ask = self.ask.borrow().clone();
            let (obj, ctx) = (self.obj().clone(), context.clone());
            Box::pin(async move {
                let rx = match (ask, ctx.bounds()) {
                    (Some(ask), Some((_, end))) => ask(&end),
                    _ => None,
                };
                let items = match rx {
                    Some(rx) => match glib::future_with_timeout(ANSWER_WITHIN, rx).await {
                        Ok(Ok(Some(v))) => super::super::completion_items(&v),
                        _ => Vec::new(),
                    },
                    None => Vec::new(),
                };
                *obj.imp().items.borrow_mut() = items;
                Ok(obj.imp().model(&ctx.word()).upcast())
            })
        }

        fn refilter(&self, context: &sourceview5::CompletionContext, _model: &gio::ListModel) {
            let store = self.model(&context.word());
            context.set_proposals_for_provider(&*self.obj(), Some(&store));
        }

        fn display(
            &self,
            _context: &sourceview5::CompletionContext,
            proposal: &sourceview5::CompletionProposal,
            cell: &sourceview5::CompletionCell,
        ) {
            let Some(p) = proposal.downcast_ref::<super::Proposal>() else { return };
            let item = p.imp().item.borrow();
            match cell.column() {
                sourceview5::CompletionColumn::TypedText => cell.set_text(Some(&item.label)),
                sourceview5::CompletionColumn::Comment => cell.set_text(Some(&item.detail)),
                _ => cell.set_text(None),
            }
        }

        fn activate(&self, context: &sourceview5::CompletionContext, proposal: &sourceview5::CompletionProposal) {
            let Some(p) = proposal.downcast_ref::<super::Proposal>() else { return };
            let Some((mut begin, mut end)) = context.bounds() else { return };
            let buffer = begin.buffer();
            let text = p.imp().item.borrow().insert.clone();
            buffer.begin_user_action();
            buffer.delete(&mut begin, &mut end);
            buffer.insert(&mut begin, &text);
            buffer.end_user_action();
        }

        fn is_trigger(&self, _iter: &gtk::TextIter, c: char) -> bool {
            c == '.'
        }

        fn key_activates(
            &self,
            _context: &sourceview5::CompletionContext,
            _proposal: &sourceview5::CompletionProposal,
            _keyval: gtk::gdk::Key,
            _state: gtk::gdk::ModifierType,
        ) -> bool {
            false
        }

        fn list_alternates(
            &self,
            _context: &sourceview5::CompletionContext,
            _proposal: &sourceview5::CompletionProposal,
        ) -> Vec<sourceview5::CompletionProposal> {
            Vec::new()
        }

        fn title(&self) -> Option<glib::GString> {
            None
        }

        fn priority(&self, _context: &sourceview5::CompletionContext) -> i32 {
            0
        }
    }

    #[derive(Default)]
    pub struct Proposal {
        pub item: RefCell<Item>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Proposal {
        const NAME: &'static str = "SafyreCodeSuggestion";
        type Type = super::Proposal;
        type Interfaces = (sourceview5::CompletionProposal,);
    }

    impl ObjectImpl for Proposal {}
    impl CompletionProposalImpl for Proposal {}
}

glib::wrapper! {
    /// Suggestions from a language server for one tab.
    pub struct Provider(ObjectSubclass<imp::Provider>) @implements sourceview5::CompletionProvider;
}

impl Default for Provider {
    fn default() -> Self {
        glib::Object::new()
    }
}

glib::wrapper! {
    pub struct Proposal(ObjectSubclass<imp::Proposal>) @implements sourceview5::CompletionProposal;
}

impl Proposal {
    fn new(item: Item) -> Proposal {
        let p: Proposal = glib::Object::new();
        *p.imp().item.borrow_mut() = item;
        p
    }
}
