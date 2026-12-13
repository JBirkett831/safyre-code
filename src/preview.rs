//! ⟳ Preview: a separate drop with a web view of the site. It shows the
//! address ▶ Run printed (on a server, forwarded over the shared
//! connection), else the project's `index.html` (on a server, served by a
//! small web server in tmux session `safyre-prev-<id>`, forwarded). It
//! reloads ~300 ms after any save; links to other sites open in SafNet.

use crate::editor::view::EditorTabs;
use crate::fs::ProjectFs;
use crate::location::Location;
use crate::run::Run;
use crate::servers::background;
use crate::ssh::Conn;
use crate::ssh::quote::sh;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use webkit6::prelude::*;

/// Reload this long after the last save.
const RELOAD_AFTER: Duration = Duration::from_millis(300);
/// A page that can't load yet (server starting) is tried again this often…
const RETRY_EVERY: Duration = Duration::from_millis(500);
/// …this many times.
const RETRIES: u32 = 20;

/// The last `http://localhost:<port>` (or `127.0.0.1`, `0.0.0.0`, `[::]`,
/// `[::1]`) address in Run's output, as an address to open here (any-address
/// hosts become `localhost`) and its port.
pub fn find_url(output: &str) -> Option<(String, u16)> {
    const HOSTS: [&str; 5] = ["localhost", "127.0.0.1", "0.0.0.0", "[::]", "[::1]"];
    let mut found = None;
    for (at, _) in output.match_indices("http://") {
        let rest = &output[at + "http://".len()..];
        let Some(host) = HOSTS.iter().find(|h| rest.starts_with(&format!("{h}:"))) else { continue };
        let rest = &rest[host.len() + 1..];
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let Some(port) = rest[..digits].parse::<u16>().ok().filter(|p| *p > 0) else { continue };
        let rest = &rest[digits..];
        let end = rest.find(|c: char| c.is_whitespace() || c.is_control() || "()<>\"'`".contains(c)).unwrap_or(rest.len());
        let path = &rest[..end];
        if !(path.is_empty() || path.starts_with('/') || path.starts_with('?')) {
            continue;
        }
        let host = if matches!(*host, "0.0.0.0" | "[::]") { "localhost" } else { host };
        found = Some((format!("http://{host}:{port}{path}"), port));
    }
    found
}

/// The server's tmux session that serves `index.html` for the preview.
pub fn session(loc: &Location) -> String {
    format!("safyre-prev-{}", loc.id())
}

/// On the server: serve the project folder on a free port (127.0.0.1 only)
/// in session `safyre-prev-<id>`, replacing an old one. Prints `port <n>`,
/// or `no tmux` / `no python` / `not started`. The folder is entered with
/// `cd`, never tmux's `-c` (which tmux expands as a format: `#(…)` would run).
pub fn serve_script(loc: &Location) -> String {
    let dir = match loc {
        Location::Remote { path, .. } => path.clone(),
        Location::Local(p) => p.to_string_lossy().into_owned(),
    };
    let s = session(loc);
    format!(
        "command -v tmux >/dev/null 2>&1 || {{ echo 'no tmux'; exit 0; }}; \
         cd {dir} || exit 1; \
         tmux kill-session -t {q} 2>/dev/null; \
         port=$(python3 -c 'import socket; s = socket.socket(); s.bind((\"127.0.0.1\", 0)); print(s.getsockname()[1])') || {{ echo 'no python'; exit 0; }}; \
         if tmux new -d -s {s} \"python3 -m http.server $port --bind 127.0.0.1\" \\; set-option status off; then echo \"port $port\"; else echo 'not started'; fi",
        q = sh(&format!("={s}")),
        dir = sh(&dir),
    )
}

/// Ends the preview's server session.
pub fn unserve_script(loc: &Location) -> String {
    format!("tmux kill-session -t {} 2>/dev/null; true", sh(&format!("={}", session(loc))))
}

/// What `serve_script` said: the port, or None (and whether tmux is missing).
pub fn parse_served(out: &str) -> Result<u16, Served> {
    for l in out.lines().map(str::trim) {
        match l {
            "no tmux" => return Err(Served::NoHelper),
            "no python" => return Err(Served::NoPython),
            _ => {}
        }
        if let Some(p) = l.strip_prefix("port ").and_then(|p| p.parse::<u16>().ok()) {
            return Ok(p);
        }
    }
    Err(Served::Failed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    NoHelper,
    NoPython,
    Failed,
}

/// What the preview shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The address Run printed (on a server: forwarded from its port).
    Url(String, u16),
    /// `index.html` in this computer's project folder (a `file://` address).
    File(String),
    /// `index.html` on the server: served there, then forwarded.
    ServeIndex,
    Nothing,
}

/// Run's address while it runs, else the project's `index.html`.
pub fn choose(run_url: Option<(String, u16)>, index: Option<&str>, remote: bool) -> Source {
    match (run_url, index) {
        (Some((u, p)), _) => Source::Url(u, p),
        (None, Some(_)) if remote => Source::ServeIndex,
        (None, Some(path)) => Source::File(file_uri(path)),
        (None, None) => Source::Nothing,
    }
}

/// `file://` address of a local path (spaces and odd characters escaped).
pub fn file_uri(path: &str) -> String {
    gtk::glib::filename_to_uri(path, None).map(|u| u.to_string()).unwrap_or_else(|_| format!("file://{path}"))
}

/// A dev address on the server, as seen through the forward on `local`.
pub fn forwarded(url: &str, local: u16) -> String {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let path = rest.find(['/', '?']).map(|i| &rest[i..]).unwrap_or("");
    format!("http://localhost:{local}{path}")
}

/// A free port on this computer (bound, then let go).
pub fn free_local_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// `scheme://host:port` with the loopback names counted as one.
fn origin(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let hostport = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let hostport = hostport.rsplit_once('@').map_or(hostport, |(_, h)| h).to_ascii_lowercase();
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => (h.to_string(), p.to_string()),
        _ => (hostport.clone(), if scheme == "https" { "443".into() } else { "80".into() }),
    };
    let host = if matches!(host.as_str(), "127.0.0.1" | "[::1]" | "0.0.0.0" | "[::]") { "localhost".to_string() } else { host };
    Some(format!("{scheme}://{host}:{port}"))
}

/// What the preview does with a navigation from its site (`base`, the
/// address it opened; for a `file://` page, the project folder `root`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    /// Let the view go there.
    Load,
    /// A new window for the same site: open it in the preview instead.
    LoadHere,
    /// Another site the owner clicked: open it in SafNet.
    OpenInBrowser,
    Ignore,
}

/// A response arriving for `uri`: in the main frame only the preview's own
/// site (or the page's own about:/data:/blob:) shows; another web site goes
/// to SafNet, anything else nowhere. Frames from other sites load (R26).
pub fn respond(base: &str, root: &str, uri: &str, main_frame: bool) -> Nav {
    let (same, page_own, web) = kinds(base, root, uri);
    match () {
        _ if !main_frame || same || page_own => Nav::Load,
        _ if web => Nav::OpenInBrowser,
        _ => Nav::Ignore,
    }
}

/// A navigation request (before anything loads; WebKit can't tell here
/// whether it is for the main frame or a frame inside the page).
pub fn navigate(base: &str, root: &str, uri: &str, new_window: bool, gesture: bool) -> Nav {
    let (same, page_own, web) = kinds(base, root, uri);
    match (same || page_own, new_window) {
        (true, false) => Nav::Load,
        (true, true) if same => Nav::LoadHere,
        _ if web && gesture => Nav::OpenInBrowser,
        // may be a frame inside the page (a video, a map): it loads; if it is
        // the page itself going elsewhere, its response is stopped (`respond`)
        _ if web && !new_window => Nav::Load,
        _ => Nav::Ignore,
    }
}

/// (the preview's own site, the page's own about:/data:/blob:, a web address)
fn kinds(base: &str, root: &str, uri: &str) -> (bool, bool, bool) {
    let lower = uri.to_ascii_lowercase();
    let same = if base.starts_with("file:") {
        lower.starts_with("file:") && uri.starts_with(&file_uri(&format!("{}/", root.trim_end_matches('/'))))
    } else {
        origin(uri).is_some() && origin(uri) == origin(base)
    };
    let page_own = ["about:", "data:", "blob:", "javascript:"].iter().any(|s| lower.starts_with(s));
    let web = lower.starts_with("http://") || lower.starts_with("https://");
    (same, page_own, web)
}

/// Open `uri` in SafNet (else the system's browser), on its own.
pub fn open_in_browser(uri: &str) {
    use std::os::unix::process::CommandExt;
    let started = std::process::Command::new("safnet")
        .arg(uri)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn();
    match started {
        // reaped off the main thread; SafNet carries on if we go first
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(_) => {
            if let Err(e) = gio::AppInfo::launch_default_for_uri(uri, None::<&gio::AppLaunchContext>) {
                eprintln!("safyre-code: opening {uri}: {e}");
            }
        }
    }
}

// ---- the preview drop ----

/// One preview drop.
#[derive(Clone)]
pub struct Preview {
    inner: Rc<Inner>,
}

struct Inner {
    window: gtk::Window,
    view: webkit6::WebView,
    stack: gtk::Stack,
    message: gtk::Label,
    what: gtk::Label,
    loc: Location,
    conn: Option<Conn>,
    root: String,
    /// The address the preview opened (its site).
    base: Rc<RefCell<String>>,
    /// A forward to the server (local port, server port) and whether a
    /// preview server runs there: undone when the drop closes.
    forward: Cell<Option<(u16, u16)>>,
    served: Cell<bool>,
    closed: Cell<bool>,
    reload_timer: RefCell<Option<glib::SourceId>>,
    retries: Rc<Cell<u32>>,
}

impl Preview {
    /// Open a preview drop for `source`.
    pub fn open(app: Option<&gtk::Application>, loc: &Location, conn: Option<Conn>, root: &str, source: Source) -> Preview {
        let title = gtk::Label::new(Some("Preview"));
        title.add_css_class("project-name");
        let what = gtk::Label::new(None);
        what.add_css_class("dim");
        what.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let reload = gtk::Button::with_label("⟳");
        reload.add_css_class("bead");
        reload.set_tooltip_text(Some("Reload"));
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("preview-header");
        header.append(&title);
        header.append(&what);
        header.append(&spacer);
        header.append(&reload);
        let handle = gtk::WindowHandle::new();
        handle.set_child(Some(&header));

        let settings = webkit6::Settings::new();
        // it's a code editor: Inspect Element is welcome here
        settings.set_enable_developer_extras(true);
        let view = webkit6::WebView::builder().settings(&settings).build();
        view.set_hexpand(true);
        view.set_vexpand(true);
        view.add_css_class("preview-view");
        view.set_overflow(gtk::Overflow::Hidden);
        let message = gtk::Label::new(None);
        message.set_wrap(true);
        message.set_justify(gtk::Justification::Center);
        message.set_max_width_chars(46);
        message.add_css_class("preview-empty");
        let stack = gtk::Stack::new();
        stack.add_named(&view, Some("web"));
        stack.add_named(&message, Some("message"));
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&handle);
        body.append(&stack);
        let window = gtk::Window::builder()
            .title(format!("Preview — {}", loc.display_name()))
            .default_width(1000)
            .default_height(720)
            .decorated(false)
            .child(&body)
            .build();
        if let Some(app) = app {
            window.set_application(Some(app));
        }
        crate::style::adopt(&window);
        let p = Preview {
            inner: Rc::new(Inner {
                window,
                view,
                stack,
                message,
                what,
                loc: loc.clone(),
                conn,
                root: root.trim_end_matches('/').to_string(),
                base: Rc::new(RefCell::new(String::new())),
                forward: Cell::new(None),
                served: Cell::new(false),
                closed: Cell::new(false),
                reload_timer: RefCell::new(None),
                retries: Rc::new(Cell::new(0)),
            }),
        };
        p.wire(&reload);
        p.show(source);
        // meniscus numbers this drop too: keep the count right
        let n = crate::fit::number(|_| {});
        p.inner.window.connect_destroy(move |_| crate::fit::forget(n));
        p.inner.window.present();
        p
    }

    pub fn window(&self) -> gtk::Window {
        self.inner.window.clone()
    }

    pub fn view(&self) -> webkit6::WebView {
        self.inner.view.clone()
    }

    /// The message showing instead of a page, if any.
    pub fn message(&self) -> Option<String> {
        let i = &self.inner;
        (i.stack.visible_child_name().as_deref() == Some("message")).then(|| i.message.text().to_string())
    }

    /// A file was saved: reload once saving pauses for 300 ms.
    pub fn saved(&self) {
        let i = &self.inner;
        if let Some(id) = i.reload_timer.borrow_mut().take() {
            id.remove();
        }
        let me = Rc::downgrade(&self.inner);
        let id = glib::timeout_add_local_once(RELOAD_AFTER, move || {
            if let Some(inner) = me.upgrade() {
                inner.reload_timer.borrow_mut().take();
                Preview { inner }.reload();
            }
        });
        *i.reload_timer.borrow_mut() = Some(id);
    }

    pub fn reload(&self) {
        let i = &self.inner;
        if i.base.borrow().is_empty() {
            return;
        }
        i.retries.set(0);
        if self.message().is_some() {
            // gave up earlier: start again from the site's address
            let base = i.base.borrow().clone();
            i.stack.set_visible_child_name("web");
            i.view.load_uri(&base);
        } else {
            i.view.reload_bypass_cache();
        }
    }

    pub fn close(&self) {
        self.inner.window.close();
    }

    // ---- inside ----

    fn wire(&self, reload: &gtk::Button) {
        let i = &self.inner;
        let me = Rc::downgrade(&self.inner);
        reload.connect_clicked(move |_| {
            if let Some(inner) = me.upgrade() {
                Preview { inner }.reload();
            }
        });
        let (base, root) = (i.base.clone(), i.root.clone());
        // sites already handed to SafNet without a click (a page redirecting
        // in a loop opens one tab, not many)
        let sent: RefCell<std::collections::HashSet<String>> = RefCell::default();
        i.view.connect_decide_policy(move |view, decision, kind| {
            use webkit6::PolicyDecisionType as T;
            let (uri, nav) = match kind {
                T::NavigationAction | T::NewWindowAction => {
                    let Some(action) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>().and_then(|d| d.navigation_action())
                    else {
                        return false;
                    };
                    let uri = action.request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
                    let nav = navigate(&base.borrow(), &root, &uri, kind == T::NewWindowAction, action.is_user_gesture());
                    (uri, nav)
                }
                // only here does WebKit say whether it is the page itself
                T::Response => {
                    let Some(r) = decision.downcast_ref::<webkit6::ResponsePolicyDecision>() else { return false };
                    let uri = r.request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
                    let nav = respond(&base.borrow(), &root, &uri, r.is_main_frame_main_resource());
                    if nav == Nav::OpenInBrowser && !sent.borrow_mut().insert(uri.clone()) {
                        decision.ignore();
                        return true;
                    }
                    (uri, nav)
                }
                _ => return false,
            };
            match nav {
                Nav::Load => return false,
                Nav::LoadHere => view.load_uri(&uri),
                Nav::OpenInBrowser => open_in_browser(&uri),
                Nav::Ignore => {}
            }
            decision.ignore();
            true
        });
        // a server that is still starting (or restarting after a save): try
        // again for a while, then say so in plain words
        let me = Rc::downgrade(&self.inner);
        i.view.connect_load_failed(move |view, _, uri, e| {
            // a page we stopped on purpose: no error page, the old one stays
            if e.kind::<webkit6::PolicyError>().is_some() || e.matches(webkit6::NetworkError::Cancelled) {
                return true;
            }
            let Some(inner) = me.upgrade() else { return false };
            // only the preview's own site is tried again (never another one)
            if respond(&inner.base.borrow(), &inner.root, uri, true) != Nav::Load {
                return true;
            }
            let n = inner.retries.get();
            if n >= RETRIES {
                Preview { inner }.say("The site isn't answering. Check the Run tab, then press ⟳ to try again.");
                return true;
            }
            inner.retries.set(n + 1);
            let (v, uri) = (view.downgrade(), uri.to_string());
            glib::timeout_add_local_once(RETRY_EVERY, move || {
                if let Some(v) = v.upgrade() {
                    v.load_uri(&uri);
                }
            });
            true
        });
        // (close-request, not destroy: GTK only destroys a window nobody holds)
        let me = Rc::downgrade(&self.inner);
        i.window.connect_close_request(move |_| {
            if let Some(inner) = me.upgrade() {
                Preview { inner }.tidy();
            }
            glib::Propagation::Proceed
        });
    }

    fn show(&self, source: Source) {
        let i = &self.inner;
        match source {
            Source::Nothing => {
                self.say("Nothing to preview yet. Start your site with ▶ Run, or add an index.html to the project.");
            }
            Source::File(uri) => self.load(&uri, "index.html"),
            Source::Url(url, _) if i.conn.is_none() => {
                let what = url.trim_start_matches("http://").to_string();
                self.load(&url, &what);
            }
            Source::Url(url, port) => self.over_server(Some(url), Some(port)),
            Source::ServeIndex => self.over_server(None, None),
        }
    }

    /// Server: (start a preview server for index.html), forward its port, show it.
    fn over_server(&self, url: Option<String>, port: Option<u16>) {
        let i = &self.inner;
        let Some(conn) = i.conn.clone() else { return };
        self.say("Connecting…");
        let serve = serve_script(&i.loc);
        let me = Rc::downgrade(&self.inner);
        let what = if url.is_some() { "your site" } else { "index.html" };
        let cleanup = conn.clone();
        let (loc, loc2) = (i.loc.clone(), i.loc.clone());
        // the app stays up until this is done (and undone, if the drop closed)
        let hold = gio::Application::default().map(|a| a.hold());
        background(
            move || -> Result<(u16, u16, bool), String> {
                // the shared connection must be up for a forward
                conn.run("true", None).map_err(|e| e.to_string())?;
                let (remote, served) = match port {
                    Some(p) => (p, false),
                    None => {
                        let out = conn.run(&serve, None).map_err(|e| e.to_string())?;
                        match parse_served(&String::from_utf8_lossy(&out.stdout)) {
                            Ok(p) => (p, true),
                            Err(Served::NoHelper) => return Err("helper".into()),
                            Err(Served::NoPython) => return Err("python".into()),
                            Err(Served::Failed) => return Err("not started".into()),
                        }
                    }
                };
                // the free port can be taken before ssh binds it: one more try
                let mut last = String::new();
                for _ in 0..2 {
                    let local = free_local_port().map_err(|e| e.to_string())?;
                    match conn.forward(local, remote) {
                        Ok(()) => return Ok((local, remote, served)),
                        Err(e) => last = e.to_string(),
                    }
                }
                if served {
                    let _ = conn.run(&unserve_script(&loc2), None);
                }
                Err(last)
            },
            move |r| {
                let _hold = hold;
                let Some(inner) = me.upgrade().filter(|i| !i.closed.get()) else {
                    // closed meanwhile: undo what was just made
                    if let Ok((l, rp, served)) = r {
                        undo(cleanup, l, rp, served.then(|| unserve_script(&loc)));
                    }
                    return;
                };
                let p = Preview { inner };
                match r {
                    Ok((local, remote, served)) => {
                        p.inner.forward.set(Some((local, remote)));
                        p.inner.served.set(served);
                        let addr = match &url {
                            Some(u) => forwarded(u, local),
                            None => format!("http://localhost:{local}/"),
                        };
                        p.load(&addr, what);
                    }
                    Err(e) if e == "helper" => p.say(
                        "To preview index.html on this server, it needs one small helper first. Press ▶ Run and it offers to install it.",
                    ),
                    Err(e) if e == "python" => p.say("Couldn't start the preview on the server. It needs Python 3 there."),
                    Err(e) if e == "not started" => p.say("Couldn't start the preview on the server. Try ⟳ Preview again."),
                    Err(e) => {
                        eprintln!("safyre-code: preview on the server: {e}");
                        p.say("Couldn't reach the server for the preview. Try ⟳ Preview again once it answers.");
                    }
                }
            },
        );
    }

    fn load(&self, uri: &str, what: &str) {
        let i = &self.inner;
        *i.base.borrow_mut() = uri.to_string();
        i.what.set_text(what);
        i.retries.set(0);
        i.stack.set_visible_child_name("web");
        i.view.load_uri(uri);
    }

    fn say(&self, text: &str) {
        let i = &self.inner;
        i.message.set_text(text);
        i.stack.set_visible_child_name("message");
    }

    /// The drop went: remove the forward, end the preview server.
    fn tidy(&self) {
        let i = &self.inner;
        if i.closed.replace(true) {
            return;
        }
        if let Some(id) = i.reload_timer.borrow_mut().take() {
            id.remove();
        }
        if let (Some(conn), Some((l, r))) = (i.conn.clone(), i.forward.take()) {
            undo(conn, l, r, i.served.get().then(|| unserve_script(&i.loc)));
        }
    }
}

/// Off the main thread: cancel a forward, and end the preview server when
/// `unserve` (its script) is given.
/// The app is held until it is done, so closing the last drop doesn't end
/// the process first (and leave the server session running).
fn undo(conn: Conn, local: u16, remote: u16, unserve: Option<String>) {
    let hold = gio::Application::default().map(|a| a.hold());
    background(
        move || {
            if let Err(e) = conn.cancel_forward(local, remote) {
                eprintln!("safyre-code: removing the preview forward: {e:#}");
            }
            if let Some(script) = unserve
                && let Err(e) = conn.run(&script, None)
            {
                eprintln!("safyre-code: ending the preview server: {e}");
            }
        },
        move |()| drop(hold),
    );
}

/// The ⟳ Preview bead: opens (or opens again) the project's preview drop
/// and reloads it after saves.
#[derive(Clone)]
pub struct PreviewButton {
    inner: Rc<ButtonInner>,
}

struct ButtonInner {
    button: gtk::Button,
    loc: Location,
    conn: Option<Conn>,
    fs: Rc<dyn ProjectFs>,
    root: String,
    run: Run,
    open: RefCell<Option<Preview>>,
}

impl PreviewButton {
    pub fn new(button: &gtk::Button, loc: &Location, conn: Option<Conn>, fs: Rc<dyn ProjectFs>, root: &str, run: Run, tabs: &EditorTabs) -> PreviewButton {
        button.set_tooltip_text(Some("Show the site in a preview drop"));
        let me = PreviewButton {
            inner: Rc::new(ButtonInner {
                button: button.clone(),
                loc: loc.clone(),
                conn: conn.or_else(|| loc.host().map(Conn::new)),
                fs,
                root: root.trim_end_matches('/').to_string(),
                run,
                open: RefCell::new(None),
            }),
        };
        let w = Rc::downgrade(&me.inner);
        button.connect_clicked(move |_| {
            if let Some(inner) = w.upgrade() {
                PreviewButton { inner }.press();
            }
        });
        let w = Rc::downgrade(&me.inner);
        tabs.connect_saved(move |_| {
            if let Some(p) = w.upgrade().and_then(|i| i.open.borrow().clone()) {
                p.saved();
            }
        });
        me
    }

    /// Open the preview: Run's address while it runs, else index.html.
    /// Pressed again, the old drop goes and a fresh one opens (Run's
    /// address may have changed).
    pub fn press(&self) {
        let i = &self.inner;
        // (not borrowed while it closes: its close handler looks here too)
        let old = i.open.borrow_mut().take();
        if let Some(old) = old {
            old.close();
        }
        let index = format!("{}/index.html", i.root);
        let has_index = i.fs.stamp(&index).ok().flatten().is_some();
        let source = choose(i.run.url(), has_index.then_some(index.as_str()), i.conn.is_some());
        let app = i.button.root().and_downcast::<gtk::Window>().and_then(|w| w.application());
        let p = Preview::open(app.as_ref(), &i.loc, i.conn.clone(), &i.root, source);
        let (w, this) = (Rc::downgrade(&self.inner), Rc::downgrade(&p.inner));
        p.inner.window.connect_close_request(move |_| {
            if let Some(inner) = w.upgrade() {
                let mine = inner.open.borrow().as_ref().is_some_and(|o| Rc::as_ptr(&o.inner) == this.as_ptr());
                if mine {
                    inner.open.borrow_mut().take();
                }
            }
            glib::Propagation::Proceed
        });
        *i.open.borrow_mut() = Some(p);
    }

    /// The preview drop showing now, if any.
    pub fn current(&self) -> Option<Preview> {
        self.inner.open.borrow().clone()
    }

    /// The project drop is closing: the preview goes with it.
    pub fn stop(&self) {
        let p = self.inner.open.borrow_mut().take();
        if let Some(p) = p {
            p.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_url_last_wins() {
        let out = "  VITE v5.0  ready\n  ➜  Local:   http://localhost:5173/\n  restarting…\n  ➜  Local:   http://localhost:5174/app\n";
        assert_eq!(find_url(out), Some(("http://localhost:5174/app".into(), 5174)));
        let py = "Serving HTTP on 0.0.0.0 port 8000 (http://0.0.0.0:8000/) ...\n";
        assert_eq!(find_url(py), Some(("http://localhost:8000/".into(), 8000)));
        let py6 = "Serving HTTP on :: port 8765 (http://[::]:8765/) ...\n";
        assert_eq!(find_url(py6), Some(("http://localhost:8765/".into(), 8765)));
        assert_eq!(find_url("listening at http://127.0.0.1:3000"), Some(("http://127.0.0.1:3000".into(), 3000)));
        // colour codes around the address don't stick to it
        assert_eq!(find_url("\x1b[36mhttp://localhost:4321/\x1b[0m"), Some(("http://localhost:4321/".into(), 4321)));
    }

    #[test]
    fn find_url_ignores_other_hosts() {
        assert_eq!(find_url("docs at http://example.com:8080/ and https://localhost.example:443"), None);
        assert_eq!(find_url("Network: http://192.168.1.5:5173/"), None);
        // the local one wins even when another host comes later
        let out = "Local: http://localhost:5173/\nNetwork: http://192.168.1.5:5173/\n";
        assert_eq!(find_url(out), Some(("http://localhost:5173/".into(), 5173)));
        assert_eq!(find_url("http://localhost:/ http://localhost:99999 http://localhost:0"), None);
        assert_eq!(find_url("no address here"), None);
        assert_eq!(find_url("http://localhostile:3000"), None);
    }

    #[test]
    fn choose_source() {
        let u = Some(("http://localhost:5173/".to_string(), 5173));
        assert_eq!(choose(u.clone(), Some("/p/index.html"), true), Source::Url("http://localhost:5173/".into(), 5173));
        assert_eq!(choose(None, Some("/p/index.html"), true), Source::ServeIndex);
        assert_eq!(choose(None, Some("/p/my site/index.html"), false), Source::File("file:///p/my%20site/index.html".into()));
        assert_eq!(choose(None, None, false), Source::Nothing);
        assert_eq!(forwarded("http://localhost:5173/app?x=1", 40001), "http://localhost:40001/app?x=1");
        assert_eq!(forwarded("http://127.0.0.1:3000", 40001), "http://localhost:40001");
        assert!(free_local_port().unwrap() > 0);
    }

    #[test]
    fn links_to_other_sites_leave() {
        let base = "http://localhost:40001/";
        assert_eq!(navigate(base, "/p", "http://localhost:40001/about.html", false, true), Nav::Load);
        assert_eq!(navigate(base, "/p", "http://127.0.0.1:40001/x", false, true), Nav::Load);
        assert_eq!(navigate(base, "/p", "http://localhost:40001/x", true, true), Nav::LoadHere);
        assert_eq!(navigate(base, "/p", "https://example.com/", false, true), Nav::OpenInBrowser);
        assert_eq!(navigate(base, "/p", "https://example.com/", true, true), Nav::OpenInBrowser);
        // another port on this computer is another site
        assert_eq!(navigate(base, "/p", "http://localhost:3000/", false, true), Nav::OpenInBrowser);
        // a request the page makes by itself goes ahead (it may be a frame; if it is
        // the page itself, its response is stopped: see `respond`); popups don't
        assert_eq!(navigate(base, "/p", "https://www.youtube.com/embed/x", false, false), Nav::Load);
        assert_eq!(navigate(base, "/p", "https://ads.example/", true, false), Nav::Ignore);
        assert_eq!(navigate(base, "/p", "mailto:me@example.com", false, true), Nav::Ignore);
        assert_eq!(navigate(base, "/p", "about:blank", false, false), Nav::Load);
        let file = "file:///home/x/my%20site/index.html";
        assert_eq!(navigate(file, "/home/x/my site", "file:///home/x/my%20site/b.html", false, true), Nav::Load);
        assert_eq!(navigate(file, "/home/x/my site", "file:///etc/passwd", false, true), Nav::Ignore);
        assert_eq!(navigate(file, "/home/x/my site", "file:///home/x/my%20site2/a.html", false, true), Nav::Ignore);
        assert_eq!(navigate(file, "/home/x/my site", "https://example.com", false, true), Nav::OpenInBrowser);
    }

    #[test]
    fn other_sites_never_load_in_the_main_frame() {
        let base = "http://localhost:40001/";
        // R26: the page itself going to another site (script, meta refresh,
        // redirect) is stopped and handed to SafNet
        assert_eq!(respond(base, "/p", "https://example.com/login", true), Nav::OpenInBrowser);
        assert_eq!(respond(base, "/p", "http://localhost:3000/", true), Nav::OpenInBrowser);
        assert_eq!(respond(base, "/p", "http://localhost:40001/next", true), Nav::Load);
        assert_eq!(respond(base, "/p", "http://127.0.0.1:40001/next", true), Nav::Load);
        assert_eq!(respond(base, "/p", "about:blank", true), Nav::Load);
        assert_eq!(respond(base, "/p", "ftp://example.com/x", true), Nav::Ignore);
        // frames from other sites (videos, maps) load inside the page
        assert_eq!(respond(base, "/p", "https://www.youtube.com/embed/x", false), Nav::Load);
        let file = "file:///home/x/site/index.html";
        assert_eq!(respond(file, "/home/x/site", "file:///home/x/site/b.html", true), Nav::Load);
        assert_eq!(respond(file, "/home/x/site", "file:///etc/passwd", true), Nav::Ignore);
        assert_eq!(respond(file, "/home/x/site", "https://example.com/", true), Nav::OpenInBrowser);
    }

    #[test]
    fn serve_index_on_server() {
        let loc = Location::Remote { host: "vps".into(), path: "/srv/my site's".into() };
        assert_eq!(session(&loc), format!("safyre-prev-{}", loc.id()));
        assert_eq!(parse_served("motd\nport 41234\n"), Ok(41234));
        assert_eq!(parse_served("no tmux\n"), Err(Served::NoHelper));
        assert_eq!(parse_served("no python\n"), Err(Served::NoPython));
        assert_eq!(parse_served("not started\n"), Err(Served::Failed));
        assert_eq!(parse_served(""), Err(Served::Failed));
        // a stand-in tmux shows where it ran and what it got; `fail` makes `new` fail
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(
            bin.join("tmux"),
            "#!/bin/sh\npwd -P >>\"$LOG\"\nfor a; do printf '[%s]' \"$a\" >>\"$LOG\"; done; echo >>\"$LOG\"\n[ \"$1\" = new ] && [ -n \"$FAIL\" ] && exit 1\nexit 0\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("tmux"), std::fs::Permissions::from_mode(0o755)).unwrap();
        for name in ["it's a site", "a#(touch PWNED)b", "F#{session_name}#S"] {
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            let here = Location::Remote { host: "vps".into(), path: dir.to_string_lossy().into_owned() };
            let log = tmp.path().join(format!("log-{}", here.id()));
            let run = |fail: bool| {
                let mut c = std::process::Command::new("/bin/sh");
                c.arg("-c").arg(serve_script(&here)).env("PATH", format!("{}:/usr/bin:/bin", bin.display())).env("LOG", &log);
                if fail {
                    c.env("FAIL", "1");
                }
                parse_served(&String::from_utf8_lossy(&c.output().unwrap().stdout))
            };
            let port = run(false).unwrap();
            let got = std::fs::read_to_string(&log).unwrap();
            let id = here.id();
            let real = std::fs::canonicalize(&dir).unwrap();
            assert!(got.contains(&format!("[kill-session][-t][=safyre-prev-{id}]")), "{got}");
            // started in the folder by `cd`; no `-c` (tmux would expand it as a format)
            assert!(
                got.contains(&format!(
                    "{}\n[new][-d][-s][safyre-prev-{id}][python3 -m http.server {port} --bind 127.0.0.1][;][set-option][status][off]",
                    real.display()
                )),
                "{got}"
            );
            assert!(!got.contains("[-c]"), "{got}");
            // tmux failing to start it is not "no Python"
            assert_eq!(run(true), Err(Served::Failed));
        }
        assert!(!tmp.path().join("PWNED").exists());
        // no python3 on the server
        let nopy = tmp.path().join("nopy");
        std::fs::create_dir(&nopy).unwrap();
        std::os::unix::fs::symlink(bin.join("tmux"), nopy.join("tmux")).unwrap();
        let site = Location::Remote { host: "vps".into(), path: tmp.path().join("it's a site").to_string_lossy().into_owned() };
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(serve_script(&site))
            .env("PATH", nopy.display().to_string())
            .env("LOG", tmp.path().join("log-nopy"))
            .output()
            .unwrap();
        assert_eq!(parse_served(&String::from_utf8_lossy(&out.stdout)), Err(Served::NoPython));
        assert_eq!(unserve_script(&loc), format!("tmux kill-session -t '=safyre-prev-{}' 2>/dev/null; true", loc.id()));
    }
}
