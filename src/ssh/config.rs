use anyhow::{bail, Context, Result};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Host names from an ssh config text: plain `Host` entries only, no
/// wildcard/negated patterns, no `Include` following. Order kept, no repeats.
pub fn hosts(text: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some(head) = line.get(..4) else { continue };
        if !head.eq_ignore_ascii_case("host") {
            continue;
        }
        let rest = &line[4..];
        if !rest.starts_with(|c: char| c.is_whitespace() || c == '=') {
            continue; // e.g. HostName
        }
        for name in rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=').split_whitespace() {
            if !name.contains(['*', '?', '!']) && !v.iter().any(|h| h == name) {
                v.push(name.to_string());
            }
        }
    }
    v
}

/// A ready-to-append `Host` block. Name, address and user must be one word
/// (no spaces or line breaks); the key path may have spaces, not line breaks.
pub fn block(name: &str, address: &str, user: &str, key: Option<&str>) -> Result<String> {
    for (what, v) in [("name", name), ("address", address), ("user", user)] {
        if v.is_empty() || v.contains(char::is_whitespace) {
            bail!("The server {what} can't be empty or contain spaces");
        }
    }
    let mut b = format!("Host {name}\n  HostName {address}\n  User {user}\n");
    if let Some(k) = key {
        if k.contains(['\n', '\r']) {
            bail!("The key path can't contain line breaks");
        }
        if k.contains(char::is_whitespace) {
            b.push_str(&format!("  IdentityFile \"{k}\"\n"));
        } else {
            b.push_str(&format!("  IdentityFile {k}\n"));
        }
    }
    Ok(b)
}

/// Append a block to an ssh config file (created 0600 if missing).
pub fn append(path: &Path, block: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let existing = std::fs::read(path).unwrap_or_default();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let mut text = String::new();
    if !existing.is_empty() {
        if !existing.ends_with(b"\n") {
            text.push('\n');
        }
        text.push('\n');
    }
    text.push_str(block);
    f.write_all(text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_skips_patterns() {
        let t = "Host *\n  User x\nHost web1 web2 # two\nHost = eq\nhost lower\nHostName nothost\nHost *.example !bad p?\nHost web1\n  Host indented\nMatch host zzz\n";
        assert_eq!(hosts(t), vec!["web1", "web2", "eq", "lower", "indented"]);
    }

    #[test]
    fn block_format() {
        assert_eq!(block("vps", "1.2.3.4", "root", None).unwrap(), "Host vps\n  HostName 1.2.3.4\n  User root\n");
        assert_eq!(
            block("vps", "1.2.3.4", "root", Some("~/.ssh/id")).unwrap(),
            "Host vps\n  HostName 1.2.3.4\n  User root\n  IdentityFile ~/.ssh/id\n"
        );
        // a newline in a field can't smuggle in another directive
        assert!(block("a\nProxyCommand x", "h", "u", None).is_err());
        assert!(block("a", "h h", "u", None).is_err());
        assert!(block("a", "h", "", None).is_err());
        assert!(block("a", "h", "u", Some("k\nProxyCommand x")).is_err());
        assert!(block("a", "h", "u", Some("/my keys/id")).unwrap().ends_with("IdentityFile \"/my keys/id\"\n"));
    }

    #[test]
    fn append_creates_and_separates() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".ssh/config");
        append(&p, "Host a\n").unwrap();
        append(&p, "Host b\n").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "Host a\n\nHost b\n");
        let m = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&p).unwrap().permissions());
        assert_eq!(m & 0o777, 0o600);
    }
}
