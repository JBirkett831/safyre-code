//! Which language server suits a file, and whether one is installed.

use crate::ssh::quote::sh;
use std::collections::BTreeSet;

/// A server project's language servers are often in ~/.local/bin, which a
/// server's PATH for non-interactive commands may lack.
const LOCAL_BIN: &str = "PATH=\"$PATH:$HOME/.local/bin\"";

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
pub fn remote_script(root: &str, cmd: &str) -> String {
    format!("cd {} && {LOCAL_BIN} && exec {cmd}", sh(root))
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
        // the start script lands in the folder (hostile name) and finds ~/.local/bin
        let dir = tmp.path().join("it's a $(bot)");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(bin.join("srv"), "#!/bin/sh\necho \"$(pwd -P)|$*\"\n").unwrap();
        std::fs::set_permissions(bin.join("srv"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(remote_script(&dir.to_string_lossy(), "srv --stdio"))
            .env("HOME", tmp.path())
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        let want = format!("{}|--stdio\n", dir.canonicalize().unwrap().display());
        assert_eq!(String::from_utf8_lossy(&out.stdout), want);
    }
}
