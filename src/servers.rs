//! Connect to server: the host list (`Host` entries of ~/.ssh/config),
//! Add server…, the sign-in drop and the server folder picker. The host list,
//! form and picker are pages of the start drop; the sign-in drop is its own
//! small window with a terminal, so the owner answers ssh's own questions
//! (trust a new server, passphrase, password). Nothing typed there is kept.

mod login;
mod picker;

pub use login::{needs_sign_in, reconnect_interactive, sign_in_failure};
pub use picker::{picker_entries, show_picker};

use crate::ssh::{Conn, SshError, config};
use crate::start::StartDrop;
use anyhow::{Context, Result};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The Add server form, checked. Ok is the exact block that will be added.
/// Errors are plain words for the line under the form.
pub fn add_form(name: &str, address: &str, user: &str, key: &str, existing: &[String]) -> Result<String, String> {
    let (name, address, user, key) = (name.trim(), address.trim(), user.trim(), key.trim());
    // the name also names folders (recovery copies) and is matched as typed
    if !name.is_empty() && !name.contains(char::is_whitespace) {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
            return Err("The name can only use letters, numbers, . _ and -".into());
        }
        if name.starts_with(['-', '.']) {
            return Err("The name can't start with - or .".into());
        }
    }
    for (what, v, empty) in [
        ("name", name, "Type a name for the server"),
        ("address", address, "Type the server's address"),
        ("user", user, "Type the user to sign in as"),
    ] {
        if v.is_empty() {
            return Err(empty.into());
        }
        if v.contains(char::is_whitespace) {
            return Err(format!("The {what} can't contain spaces"));
        }
        if v.contains(['*', '?', '!', '#', '"']) {
            return Err(format!("The {what} can't contain * ? ! # or \""));
        }
    }
    if key.contains(['"', '\n', '\r']) {
        return Err("The key file can't contain \" or line breaks".into());
    }
    if existing.iter().any(|h| h == name) {
        return Err(format!("There's already a server called {name}"));
    }
    let key = (!key.is_empty()).then_some(key);
    crate::ssh::config::block(name, address, user, key).map_err(|e| e.to_string())
}

/// `<home>/.ssh/config`
pub fn config_path(home: &Path) -> PathBuf {
    home.join(".ssh/config")
}

/// Add a block to `<home>/.ssh/config`: the folder is made (0700) if missing,
/// an existing config is first copied to `config.safyre-code.bak`.
pub fn add_to_config(home: &Path, block: &str) -> Result<()> {
    let config = config_path(home);
    let dir = home.join(".ssh");
    if !dir.exists() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).context("making the .ssh folder")?;
    }
    if config.exists() {
        let bak = dir.join("config.safyre-code.bak");
        std::fs::copy(&config, &bak).context("backing up the ssh settings")?;
        std::fs::set_permissions(&bak, std::fs::Permissions::from_mode(0o600))?;
    }
    crate::ssh::config::append(&config, block)
}

/// The home folder whose ~/.ssh/config is used (`$HOME`).
pub(super) fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(glib::home_dir)
}

fn known_hosts() -> Vec<String> {
    config::hosts(&std::fs::read_to_string(config_path(&home())).unwrap_or_default())
}

/// Run `work` on a worker thread, then `done` with its result on the GTK
/// thread (ssh can take seconds; the drops stay responsive).
pub fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    glib::spawn_future_local(async move {
        match gio::spawn_blocking(work).await {
            Ok(v) => done(v),
            Err(_) => eprintln!("safyre-code: background work failed"),
        }
    });
}

/// A page with a Back bead and a title; the title row drags the drop.
pub(super) fn page(drop: &StartDrop, title: &str, back_to: fn(&StartDrop)) -> gtk::Box {
    let back = gtk::Button::with_label("← Back");
    back.add_css_class("bead");
    let w = drop.downgrade();
    back.connect_clicked(move |_| {
        if let Some(d) = w.upgrade() {
            back_to(&d);
        }
    });
    let t = gtk::Label::new(Some(title));
    t.add_css_class("start-title");
    t.set_hexpand(true);
    t.set_xalign(0.0);
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    head.add_css_class("start-head");
    head.append(&back);
    head.append(&t);
    let handle = gtk::WindowHandle::new();
    handle.set_child(Some(&head));
    let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
    b.add_css_class("server-page");
    b.append(&handle);
    b
}

/// Connect to server…: one bead per host in ~/.ssh/config, plus Add server….
pub fn show_hosts(drop: &StartDrop) {
    drop.set_status(None, false);
    let p = page(drop, "Connect to server", StartDrop::show_projects);
    let hosts = known_hosts();
    let flow = gtk::FlowBox::new();
    flow.add_css_class("start-beads");
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_max_children_per_line(6);
    flow.set_valign(gtk::Align::Start);
    for h in &hosts {
        let b = crate::start::bead_button(h, None);
        b.add_css_class("server");
        let (w, h) = (drop.downgrade(), h.clone());
        b.connect_clicked(move |_| {
            let Some(d) = w.upgrade() else { return };
            let w = d.downgrade();
            connect(&d, &h, move |conn| {
                if let Some(d) = w.upgrade() {
                    show_picker(&d, conn);
                }
            });
        });
        flow.insert(&b, -1);
    }
    let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&flow).build();
    if hosts.is_empty() {
        let l = gtk::Label::new(Some("No servers yet. Add one to start."));
        l.add_css_class("placeholder");
        l.set_vexpand(true);
        p.append(&l);
    } else {
        p.append(&scroll);
    }
    let add = gtk::Button::with_label("Add server…");
    add.add_css_class("bead");
    add.add_css_class("start-action");
    add.set_halign(gtk::Align::Center);
    let w = drop.downgrade();
    add.connect_clicked(move |_| {
        if let Some(d) = w.upgrade() {
            show_add(&d);
        }
    });
    p.append(&add);
    drop.show_page("hosts", &p);
}

/// Add server…: name, address, user, optional key file; shows the exact
/// block before adding it to ~/.ssh/config.
fn show_add(drop: &StartDrop) {
    drop.set_status(None, false);
    let p = page(drop, "Add server", show_hosts);
    let grid = gtk::Grid::builder().row_spacing(8).column_spacing(12).build();
    grid.add_css_class("add-form");
    let field = |row: i32, label: &str, hint: &str| {
        let l = gtk::Label::new(Some(label));
        l.set_xalign(1.0);
        let e = gtk::Entry::builder().placeholder_text(hint).hexpand(true).build();
        grid.attach(&l, 0, row, 1, 1);
        grid.attach(&e, 1, row, 1, 1);
        e
    };
    let name = field(0, "Name", "my-vps");
    let address = field(1, "Address", "1.2.3.4 or example.com");
    let user = field(2, "User", "root");
    user.set_text("root");
    let key = field(3, "Key file", "optional");
    let choose = gtk::Button::with_label("Choose…");
    choose.add_css_class("bead");
    grid.attach(&choose, 2, 3, 1, 1);
    let what = gtk::Label::new(Some("This will be added to your server settings (~/.ssh/config):"));
    what.set_xalign(0.0);
    what.add_css_class("dim");
    let preview = gtk::Label::new(None);
    preview.add_css_class("ssh-block");
    preview.set_xalign(0.0);
    preview.set_selectable(true);
    let problem = gtk::Label::new(None);
    problem.add_css_class("form-error");
    problem.set_xalign(0.0);
    let add = gtk::Button::with_label("Add server");
    add.add_css_class("bead");
    add.add_css_class("suggested-action");
    add.set_halign(gtk::Align::End);
    p.append(&grid);
    p.append(&what);
    p.append(&preview);
    p.append(&problem);
    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    spacer.set_vexpand(true);
    p.append(&spacer);
    p.append(&add);

    let entries = [name.clone(), address.clone(), user.clone(), key.clone()];
    let check = {
        let entries = entries.clone();
        move || {
            let t: Vec<String> = entries.iter().map(|e| e.text().to_string()).collect();
            add_form(&t[0], &t[1], &t[2], &t[3], &known_hosts())
        }
    };
    let update = {
        let (check, preview, problem, add, what) = (check.clone(), preview.clone(), problem.clone(), add.clone(), what.clone());
        move || {
            let r = check();
            what.set_visible(r.is_ok());
            preview.set_visible(r.is_ok());
            preview.set_text(r.as_deref().unwrap_or("").trim_end());
            problem.set_text(r.as_ref().err().map(String::as_str).unwrap_or(""));
            add.set_sensitive(r.is_ok());
        }
    };
    for e in &entries {
        let u = update.clone();
        e.connect_changed(move |_| u());
    }
    update();
    let (w, k) = (drop.downgrade(), key.clone());
    choose.connect_clicked(move |_| {
        let Some(d) = w.upgrade() else { return };
        let dialog = gtk::FileDialog::builder().title("Choose key file").modal(true).build();
        dialog.set_initial_folder(Some(&gio::File::for_path(home().join(".ssh"))));
        let k = k.clone();
        dialog.open(Some(&d.window()), None::<&gio::Cancellable>, move |r| {
            if let Ok(Some(path)) = r.map(|f| f.path()) {
                k.set_text(&path.to_string_lossy());
            }
        });
    });
    let (w, n) = (drop.downgrade(), name.clone());
    add.connect_clicked(move |_| {
        let Some(d) = w.upgrade() else { return };
        let Ok(block) = check() else { return };
        let host = n.text().trim().to_string();
        match add_to_config(&home(), &block) {
            Ok(()) => {
                show_hosts(&d);
                let w = d.downgrade();
                connect(&d, &host, move |conn| {
                    if let Some(d) = w.upgrade() {
                        show_picker(&d, conn);
                    }
                });
            }
            Err(e) => {
                eprintln!("safyre-code: adding server: {e:#}");
                d.set_status(Some("Couldn't save the server to your settings"), true);
            }
        }
    });
    drop.show_page("add", &p);
    name.grab_focus();
}

/// Make sure the shared connection to `host` is up, then `then(conn)`.
/// A quiet try first (keys and known servers need no questions); if that
/// fails the sign-in drop opens so the owner can answer ssh directly.
pub fn connect(drop: &StartDrop, host: &str, then: impl FnOnce(Conn) + 'static) {
    let conn = Conn::new(host);
    drop.set_busy(Some(&format!("Connecting to {host}…")));
    let c = conn.clone();
    let w = drop.downgrade();
    background(
        // a real round trip: a shared connection can look up (`-O check`
        // only asks the local socket) while its server has gone silent
        move || c.run("true", None).map(|_| ()),
        move |r: Result<(), SshError>| {
            let Some(d) = w.upgrade() else { return };
            d.set_busy(None);
            match r {
                Ok(()) => {
                    then(conn);
                    return;
                }
                // nothing to answer for a server that can't be reached
                Err(SshError::Down) => {
                    d.set_status(Some(&format!("Couldn't reach {host}. Check the address and that the server is on.", host = conn.host())), true);
                    return;
                }
                Err(_) => {}
            }
            let w = d.downgrade();
            let host = conn.host().to_string();
            reconnect_interactive(&d.app(), &host.clone(), move |ok| match (ok, w.upgrade()) {
                (true, _) => then(conn),
                (false, Some(d)) => d.set_status(Some(&format!("Not connected to {host}")), false),
                (false, None) => {}
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn add_form_checks_in_plain_words() {
        let none: Vec<String> = Vec::new();
        assert_eq!(add_form(" vps ", " 1.2.3.4 ", "root", "", &none).unwrap(), "Host vps\n  HostName 1.2.3.4\n  User root\n");
        assert_eq!(
            add_form("vps", "1.2.3.4", "root", " ~/.ssh/id ", &none).unwrap(),
            "Host vps\n  HostName 1.2.3.4\n  User root\n  IdentityFile ~/.ssh/id\n"
        );
        assert_eq!(add_form("", "h", "u", "", &none).unwrap_err(), "Type a name for the server");
        assert_eq!(add_form("a", "", "u", "", &none).unwrap_err(), "Type the server's address");
        assert_eq!(add_form("a", "h", " ", "", &none).unwrap_err(), "Type the user to sign in as");
        assert_eq!(add_form("my vps", "h", "u", "", &none).unwrap_err(), "The name can't contain spaces");
        assert_eq!(add_form("a", "h h", "u", "", &none).unwrap_err(), "The address can't contain spaces");
        assert_eq!(add_form("a", "h", "u u", "", &none).unwrap_err(), "The user can't contain spaces");
        // patterns, comments and quotes would change what the file means
        for bad in ["web*", "a?", "!a", "a#b", "a\"b"] {
            assert_eq!(add_form("a", bad, "u", "", &none).unwrap_err(), "The address can't contain * ? ! # or \"", "{bad}");
        }
        for bad in ["web*", "a/b", "=a", "a#b", "é"] {
            assert_eq!(add_form(bad, "h", "u", "", &none).unwrap_err(), "The name can only use letters, numbers, . _ and -", "{bad}");
        }
        for bad in ["..", ".a", "-a"] {
            assert_eq!(add_form(bad, "h", "u", "", &none).unwrap_err(), "The name can't start with - or .", "{bad}");
        }
        assert!(add_form("web-1.prod_2", "h", "u", "", &none).is_ok());
        assert_eq!(add_form("a", "h#x", "u", "", &none).unwrap_err(), "The address can't contain * ? ! # or \"");
        assert_eq!(add_form("a", "h", "u", "k\"x", &none).unwrap_err(), "The key file can't contain \" or line breaks");
        assert_eq!(add_form("a", "h", "u", "k\nProxyCommand x", &none).unwrap_err(), "The key file can't contain \" or line breaks");
        assert_eq!(
            add_form("vps", "h", "u", "", &["web".into(), "vps".into()]).unwrap_err(),
            "There's already a server called vps"
        );
        assert!(add_form("a", "h", "u", "/my keys/id", &none).unwrap().ends_with("IdentityFile \"/my keys/id\"\n"));
    }

    #[test]
    fn add_to_config_backs_up_first() {
        let home = tempfile::tempdir().unwrap();
        // no ~/.ssh yet: made 0700, config made 0600, no backup of nothing
        add_to_config(home.path(), "Host a\n  HostName h\n  User u\n").unwrap();
        let ssh = home.path().join(".ssh");
        assert_eq!(mode(&ssh), 0o700);
        assert_eq!(mode(&config_path(home.path())), 0o600);
        assert!(!ssh.join("config.safyre-code.bak").exists());
        // second add: the backup holds the file as it was just before
        add_to_config(home.path(), "Host b\n  HostName h\n  User u\n").unwrap();
        assert_eq!(std::fs::read_to_string(ssh.join("config.safyre-code.bak")).unwrap(), "Host a\n  HostName h\n  User u\n");
        assert_eq!(mode(&ssh.join("config.safyre-code.bak")), 0o600);
        assert_eq!(
            std::fs::read_to_string(config_path(home.path())).unwrap(),
            "Host a\n  HostName h\n  User u\n\nHost b\n  HostName h\n  User u\n"
        );
    }
}
