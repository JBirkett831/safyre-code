/// POSIX single-quote a string so a shell sees it as one literal word.
/// Inside single quotes nothing is special (newlines, `$`, backticks, a
/// leading `-` are all inert); only `'` itself needs the `'\''` dance.
pub fn sh(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn quote_survives_hostile_names() {
        for name in ["a b", "it's", "$(x)", "`x`", "-rf", "line\nbreak", "", "a\\b", "\"q\"", "$HOME;ls", "*", "it''s"] {
            let out = Command::new("sh")
                .arg("-c")
                .arg(format!("printf %s {}", sh(name)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), name, "name {name:?}");
        }
        assert_eq!(sh("it's"), r"'it'\''s'");
    }
}
