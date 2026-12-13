//! Which language server suits a file, and whether one is installed.

use crate::ssh::LOCAL_BIN;
use crate::ssh::quote::sh;
use std::collections::BTreeSet;

/// Testing only (debug builds): run this command as the server for every
/// language, e.g. `python3 tests/fixtures/fake_lsp.py`.
pub const OVERRIDE_VAR: &str = "SAFYRE_CODE_LSP_OVERRIDE";

/// Servers for a GtkSourceView language id, best first.
pub fn for_language(id: &str) -> &'static [&'static str] {
    match id {
        "js" | "jsx" | "typescript" | "typescript-jsx" => &["typescript-language-server --stdio"],
        "python" | "python3" => &["pylsp", "pyright-langserver --stdio"],
        "html" => &["vscode-html-language-server --stdio"],
        "css" | "scss" => &["vscode-css-language-server --stdio"],
        "json" => &["vscode-json-language-server --stdio"],
        _ => &[],
    }
}

/// The language name servers expect for a GtkSourceView language id.
pub fn language_id(id: &str) -> Option<&'static str> {
    Some(match id {
        "js" => "javascript",
        "jsx" => "javascriptreact",
        "typescript" => "typescript",
        "typescript-jsx" => "typescriptreact",
        "python" | "python3" => "python",
        "html" => "html",
        "css" => "css",
        "scss" => "scss",
        "json" => "json",
        _ => return None,
    })
}

/// What to try for a language: the test override (debug builds) or
/// [`for_language`].
pub fn candidates(id: &str) -> Vec<String> {
    #[cfg(debug_assertions)]
    if let Some(o) = std::env::var(OVERRIDE_VAR).ok().filter(|o| !o.trim().is_empty()) {
        return if language_id(id).is_some() { vec![o] } else { Vec::new() };
    }
    for_language(id).iter().map(|s| s.to_string()).collect()
}

/// The program a command line starts.
pub fn program(cmd: &str) -> &str {
    cmd.split_whitespace().next().unwrap_or("")
}

/// Every program worth looking for, for every language we know.
pub fn all_programs() -> Vec<String> {
    let ids = ["js", "python3", "html", "css", "json"];
    let mut out: Vec<String> = Vec::new();
    for c in ids.iter().flat_map(|id| candidates(id)) {
        let p = program(&c).to_string();
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// The first candidate whose program was found.
pub fn pick<'a>(cands: &'a [String], found: &BTreeSet<String>) -> Option<&'a str> {
    cands.iter().find(|c| found.contains(program(c))).map(String::as_str)
}

/// One script that prints the name of each `programs` entry found on the
/// server, one per line.
pub fn detect_script(programs: &[String]) -> String {
    let names: Vec<String> = programs.iter().map(|p| sh(p)).collect();
    format!("{LOCAL_BIN}; for c in {}; do if command -v \"$c\" >/dev/null 2>&1; then echo \"$c\"; fi; done; true", names.join(" "))
}

/// The names the detect script printed.
pub fn parse_found(out: &str) -> BTreeSet<String> {
    out.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// Which of `programs` are on this machine's PATH (or, for a path, exist and run).
pub fn found_here(programs: &[String]) -> BTreeSet<String> {
    use std::os::unix::fs::PermissionsExt;
    let runs = |p: &std::path::Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    programs
        .iter()
        .filter(|p| if p.contains('/') { runs(std::path::Path::new(p)) } else { dirs.iter().any(|d| runs(&d.join(p))) })
        .cloned()
        .collect()
}

/// The script that starts `cmd` in the project folder on a server.
///
/// Our input reaches the server through a FIFO fed by `cat`, so the end of
/// the connection is seen even when the server ignores it: `cat` ends, then
/// the server is told to stop (TERM, then KILL 2 s later). (The ssh session's
/// parent process is shared by every channel of the shared connection, so
/// watching it would only catch the whole connection going.) The script ends
/// as soon as the server does, so a server that dies shows up as ssh ending.
/// The FIFO's folder goes however the script ends (killed included).
pub fn remote_script(root: &str, cmd: &str) -> String {
    format!(
        "cd {} && {LOCAL_BIN} && d=$(mktemp -d) && trap 'rm -rf \"$d\"' EXIT && trap 'exit 129' HUP && trap 'exit 143' TERM && \
         mkfifo \"$d/in\" && {{ \
         {cmd} <\"$d/in\" & p=$!; \
         {{ cat >\"$d/in\"; kill $p; sleep 2; kill -9 $p; }} <&0 >/dev/null 2>&1 & c=$!; \
         wait $p; s=$?; kill $c 2>/dev/null; exit $s; }}",
        sh(root)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_per_language() {
        assert_eq!(for_language("js"), ["typescript-language-server --stdio"]);
        assert_eq!(for_language("typescript"), for_language("typescript-jsx"));
        assert_eq!(for_language("python3"), ["pylsp", "pyright-langserver --stdio"]);
        assert_eq!(for_language("html"), ["vscode-html-language-server --stdio"]);
        assert_eq!(for_language("css"), ["vscode-css-language-server --stdio"]);
        assert_eq!(for_language("scss"), for_language("css"));
        assert_eq!(for_language("json"), ["vscode-json-language-server --stdio"]);
        assert!(for_language("rust").is_empty());
        assert_eq!(language_id("python3"), Some("python"));
        assert_eq!(language_id("jsx"), Some("javascriptreact"));
        assert_eq!(language_id("typescript-jsx"), Some("typescriptreact"));
        assert_eq!(language_id("makefile"), None);
        // every language with servers has a name for them
        for id in ["js", "jsx", "typescript", "typescript-jsx", "python", "python3", "html", "css", "scss", "json"] {
            assert!(language_id(id).is_some() && !for_language(id).is_empty(), "{id}");
        }
        let all = all_programs();
        assert_eq!(all.len(), 6, "{all:?}");
        assert!(all.contains(&"pyright-langserver".to_string()));
    }

    #[test]
    fn first_found_wins() {
        let c: Vec<String> = for_language("python3").iter().map(|s| s.to_string()).collect();
        let found = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(pick(&c, &found(&["pylsp", "pyright-langserver"])), Some("pylsp"));
        assert_eq!(pick(&c, &found(&["pyright-langserver"])), Some("pyright-langserver --stdio"));
        assert_eq!(pick(&c, &found(&[])), None);
    }

    #[test]
    fn detect_and_start_scripts() {
        // run the detect script for real against a folder of fake programs
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(bin.join("pylsp"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(bin.join("pylsp"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let progs = vec!["pylsp".to_string(), "no-such-server-x".to_string(), "it's $(x)".to_string()];
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(detect_script(&progs))
            .env("HOME", tmp.path())
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(parse_found(&String::from_utf8_lossy(&out.stdout)), ["pylsp".to_string()].into());
        assert_eq!(found_here(&[bin.join("pylsp").to_string_lossy().into_owned()]).len(), 1);
        assert!(found_here(&["no-such-server-x".into()]).is_empty());
        // the start script lands in the folder (hostile name), finds
        // ~/.local/bin, and the server reads what we send; it ends by itself
        // while our side is still open (so ssh ends and we notice)
        let dir = tmp.path().join("it's a $(bot)");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(bin.join("srv"), "#!/bin/sh\nread line\necho \"$(pwd -P)|$*|$line\"\n").unwrap();
        std::fs::set_permissions(bin.join("srv"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let (out, _input) = start(&dir, "srv --stdio", tmp.path(), b"hello\n");
        let want = format!("{}|--stdio|hello\n", dir.canonicalize().unwrap().display());
        assert_eq!(out, want);
    }

    /// Run the start script with our end of its input kept open; returns
    /// what it printed once it ended (within 10 s) and the input.
    fn start(dir: &std::path::Path, cmd: &str, home: &std::path::Path, send: &[u8]) -> (String, std::process::ChildStdin) {
        use std::io::{Read, Write};
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(remote_script(&dir.to_string_lossy(), cmd))
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(send).unwrap();
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        let t = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(t.elapsed() < std::time::Duration::from_secs(10), "start script didn't end");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        (out, input)
    }

    /// The start script killed (ssh session torn down): its FIFO folder goes too.
    #[test]
    fn killed_start_script_leaves_no_fifo() {
        let tmp = tempfile::tempdir().unwrap();
        let fifos = tempfile::tempdir().unwrap();
        for sig in [rustix::process::Signal::TERM, rustix::process::Signal::HUP] {
            let mut child = std::process::Command::new("sh")
                .arg("-c")
                .arg(remote_script(&tmp.path().to_string_lossy(), "sleep 30"))
                .env("HOME", tmp.path())
                .env("TMPDIR", fifos.path())
                .env("PATH", "/usr/bin:/bin")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let t = std::time::Instant::now();
            while std::fs::read_dir(fifos.path()).unwrap().count() == 0 {
                assert!(t.elapsed() < std::time::Duration::from_secs(5), "never started");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            let pid = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
            rustix::process::kill_process(pid, sig).unwrap();
            let t = std::time::Instant::now();
            while child.try_wait().unwrap().is_none() {
                assert!(t.elapsed() < std::time::Duration::from_secs(5), "script didn't end on {sig:?}");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // our end closes: the relay stops the server
            drop(child.stdin.take());
            assert_eq!(std::fs::read_dir(fifos.path()).unwrap().count(), 0, "FIFO folder left after {sig:?}");
        }
    }

    /// A server that ignores `exit` and the end of its input still goes
    /// once our side of the connection closes.
    #[test]
    fn remote_server_ends_with_its_input() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let pidfile = tmp.path().join("pid");
        let stubborn = format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 300 </dev/null\n", pidfile.display());
        std::fs::write(bin.join("stubborn"), stubborn).unwrap();
        std::fs::set_permissions(bin.join("stubborn"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(remote_script(&tmp.path().to_string_lossy(), "stubborn"))
            .env("HOME", tmp.path())
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let t = std::time::Instant::now();
        let pid = loop {
            if let Some(p) = std::fs::read_to_string(&pidfile).ok().and_then(|s| s.trim().parse::<i32>().ok()) {
                break p;
            }
            assert!(t.elapsed() < std::time::Duration::from_secs(5), "server didn't start");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let alive = |p: i32| rustix::process::test_kill_process(rustix::process::Pid::from_raw(p).unwrap()).is_ok();
        assert!(alive(pid));
        // still there while the connection is open
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(alive(pid) && child.try_wait().unwrap().is_none());
        drop(child.stdin.take());
        let t = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() || alive(pid) {
            if t.elapsed() > std::time::Duration::from_secs(8) {
                // don't leave it behind
                let _ = rustix::process::kill_process(rustix::process::Pid::from_raw(pid).unwrap(), rustix::process::Signal::KILL);
                panic!("server outlived its connection");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
