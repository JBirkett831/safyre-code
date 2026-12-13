//! The sign-in drop: a small terminal running ssh the normal interactive
//! way for a first connection (trust a new server, passphrase, password) or
//! when a server later needs it again (changed identity, sign-in needed).

use crate::ssh::{Conn, SshError};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::rc::Rc;
use vte4::prelude::*;

struct Login {
    window: gtk::Window,
    waiting: Vec<Box<dyn FnOnce(bool)>>,
}

thread_local! {
    /// One sign-in drop per host; later callers wait on the same one.
    static LOGINS: RefCell<Vec<(String, Login)>> = const { RefCell::new(Vec::new()) };
}

/// Open the sign-in drop for `host`: a small terminal running
/// `ssh <shared connection> <host> true` the normal interactive way.
/// `on_done(true)` once it exits 0 (the shared connection is then up);
/// `on_done(false)` if the owner closes it. A failure stays on screen with
/// Try again / Close, so nothing retries by itself (a changed server
/// identity never loops). If a drop for `host` is already open it is brought
/// forward and `on_done` waits on it. For later tasks: call this on
/// `SshError::HostKeyChanged` / `NeedsLogin`.
pub fn reconnect_interactive(app: &gtk::Application, host: &str, on_done: impl FnOnce(bool) + 'static) {
    let on_done: Box<dyn FnOnce(bool)> = Box::new(on_done);
    let open = LOGINS.with(|l| l.borrow().iter().find(|(h, _)| h == host).map(|(_, g)| g.window.clone()));
    match open {
        Some(w) => {
            LOGINS.with(|l| {
                if let Some((_, g)) = l.borrow_mut().iter_mut().find(|(h, _)| h == host) {
                    g.waiting.push(on_done);
                }
            });
            w.present();
        }
        None => login_drop(app, host, on_done),
    }
}

/// True when `err` means the owner has to answer ssh (open the sign-in drop).
pub fn needs_sign_in(err: &anyhow::Error) -> bool {
    matches!(err.downcast_ref::<SshError>(), Some(SshError::NeedsLogin | SshError::HostKeyChanged))
}

fn finish_login(host: &str, ok: bool) {
    let Some(login) = LOGINS.with(|l| {
        let mut l = l.borrow_mut();
        let i = l.iter().position(|(h, _)| h == host)?;
        Some(l.remove(i).1)
    }) else {
        return;
    };
    login.window.destroy();
    for f in login.waiting {
        f(ok);
    }
}

/// Plain words for why signing in failed, from what the terminal shows
/// (its last screen: ssh's banner may have scrolled away by then).
pub fn sign_in_failure(host: &str, shown: &str) -> String {
    if shown.contains("IDENTIFICATION HAS CHANGED") || shown.contains("has changed and you have requested strict checking") {
        return format!("{host} doesn't look like the server you connected to before. If it wasn't just reinstalled, don't continue.");
    }
    if shown.contains("Host key verification failed") {
        return format!("Not connected: {host} wasn't confirmed. Try again and answer yes if this is your server.");
    }
    match crate::ssh::conn::classify(shown, 255) {
        SshError::NeedsLogin => format!("Couldn't sign in to {host}. Check the user and key, then try again."),
        _ => format!("Couldn't reach {host}. Check the address and that the server is on."),
    }
}

fn login_drop(app: &gtk::Application, host: &str, on_done: Box<dyn FnOnce(bool)>) {
    let conn = Conn::new(host);
    let title = gtk::Label::new(Some(&format!("Signing in to {host}")));
    title.add_css_class("ask-title");
    title.set_xalign(0.0);
    let hint = gtk::Label::new(Some(
        "Answer any questions below, then press Enter. This closes by itself once you're in.",
    ));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.add_css_class("dim");
    let head = gtk::Box::new(gtk::Orientation::Vertical, 4);
    head.append(&title);
    head.append(&hint);
    let handle = gtk::WindowHandle::new();
    handle.set_child(Some(&head));
    let term = vte4::Terminal::new();
    term.set_size(80, 14);
    term.add_css_class("login-term");
    term.set_vexpand(true);
    let failed = gtk::Label::new(None);
    failed.add_css_class("form-error");
    failed.set_wrap(true);
    failed.set_xalign(0.0);
    failed.set_hexpand(true);
    // wraps inside the terminal's width instead of widening the drop
    failed.set_width_chars(30);
    failed.set_max_width_chars(30);
    let again = gtk::Button::with_label("Try again");
    let close = gtk::Button::with_label("Close");
    for b in [&close, &again] {
        b.add_css_class("bead");
    }
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&failed);
    row.append(&close);
    row.append(&again);
    // the row keeps its space while hidden: the drop never changes size
    show_row(&row, false);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.add_css_class("login");
    body.append(&handle);
    body.append(&term);
    body.append(&row);
    let window = gtk::Window::builder()
        .title(format!("Signing in to {host}"))
        .decorated(false)
        .resizable(false)
        .child(&body)
        .build();
    if let Some(parent) = app.active_window() {
        window.set_transient_for(Some(&parent));
    }
    window.set_application(Some(app));
    crate::style::adopt(&window);
    term_colours(&term);
    LOGINS.with(|l| l.borrow_mut().push((host.to_string(), Login { window: window.clone(), waiting: vec![on_done] })));

    let argv = sign_in_argv(&conn);
    let start = {
        let (term, row, failed) = (term.clone(), row.clone(), failed.clone());
        Rc::new(move || {
            show_row(&row, false);
            term.reset(true, true);
            let (row, failed) = (row.clone(), failed.clone());
            spawn(&term, &argv, move || {
                failed.set_text("Couldn't start the sign-in.");
                show_row(&row, true);
            });
            term.grab_focus();
        })
    };
    let h = host.to_string();
    let (r, f) = (row.clone(), failed.clone());
    term.connect_child_exited(move |t, status| {
        if status == 0 {
            // not from inside the terminal's own signal: it goes with the drop
            let h = h.clone();
            glib::idle_add_local_once(move || finish_login(&h, true));
            return;
        }
        let shown = t.text_format(vte4::Format::Text).map(|g| g.to_string()).unwrap_or_default();
        f.set_text(&sign_in_failure(&h, &shown));
        show_row(&r, true);
    });
    let s = start.clone();
    again.connect_clicked(move |_| s());
    let h = host.to_string();
    close.connect_clicked(move |_| finish_login(&h, false));
    let h = host.to_string();
    window.connect_close_request(move |_| {
        finish_login(&h, false);
        glib::Propagation::Stop
    });
    window.present();
    start();
}

fn show_row(row: &gtk::Box, on: bool) {
    row.set_opacity(if on { 1.0 } else { 0.0 });
    row.set_sensitive(on);
    row.set_can_target(on);
}

/// Start `argv` in the terminal (small and local: the terminal panel has
/// its own spawning).
/// `ssh <shared connection> -t -- host true`, giving up on an unreachable
/// server after 15 s like every other connection.
pub fn sign_in_argv(conn: &Conn) -> Vec<String> {
    let mut v = conn.interactive_argv(Some("true"));
    v.splice(1..1, ["-o".to_string(), "ConnectTimeout=15".to_string()]);
    v
}

fn spawn(term: &vte4::Terminal, argv: &[String], failed: impl FnOnce() + 'static) {
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let t = term.downgrade();
    term.spawn_async(
        vte4::PtyFlags::DEFAULT,
        None,
        &argv,
        &[],
        glib::SpawnFlags::SEARCH_PATH,
        || {},
        -1,
        None::<&gio::Cancellable>,
        move |r| {
            if let (Err(e), Some(_)) = (r, t.upgrade()) {
                eprintln!("safyre-code: starting ssh: {e}");
                failed();
            }
        },
    );
}

/// Terminal colours from the Safyre palette (light or dark).
fn term_colours(term: &vte4::Terminal) {
    let (fg, bg) = if crate::style::is_dark() { ("#eeeeee", "#1e1e20") } else { ("#333333", "#f8f8f6") };
    if let (Ok(fg), Ok(bg)) = (gtk::gdk::RGBA::parse(fg), gtk::gdk::RGBA::parse(bg)) {
        term.set_colors(Some(&fg), Some(&bg), &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_argv_times_out() {
        let c = Conn::with_dir("vps", std::path::PathBuf::from("/run/u/sc"));
        assert_eq!(
            sign_in_argv(&c).join(" "),
            "ssh -o ConnectTimeout=15 -o ControlMaster=auto -o ControlPath=/run/u/sc/%C -o ControlPersist=10m -t -- vps true"
        );
    }

    #[test]
    fn sign_in_failure_in_plain_words() {
        // the banner may have scrolled away; ssh's last lines still say it
        let changed_tail = "Offending ED25519 key in /h/.ssh/known_hosts:1\nHost key for [127.0.0.1]:2222 has changed and you have requested strict checking.\nHost key verification failed.\n";
        let changed = "trial doesn't look like the server you connected to before. If it wasn't just reinstalled, don't continue.";
        assert_eq!(sign_in_failure("trial", changed_tail), changed);
        assert_eq!(sign_in_failure("trial", "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@"), changed);
        assert_eq!(
            sign_in_failure("trial", "Are you sure you want to continue connecting (yes/no/[fingerprint])? no\nHost key verification failed.\n"),
            "Not connected: trial wasn't confirmed. Try again and answer yes if this is your server."
        );
        assert_eq!(
            sign_in_failure("vps", "root@1.2.3.4: Permission denied (publickey,password)."),
            "Couldn't sign in to vps. Check the user and key, then try again."
        );
        assert_eq!(
            sign_in_failure("vps", "ssh: connect to host 1.2.3.4 port 22: Connection refused"),
            "Couldn't reach vps. Check the address and that the server is on."
        );
    }
}
