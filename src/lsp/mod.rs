//! Optional help from standard language servers (errors and warnings
//! underlined, hover text, suggestions while typing) when one is installed
//! here, or on the server for a server project. None installed: nothing is
//! shown and nothing is said.
//!
//! This file holds the GTK-free parts: positions (servers count columns in
//! UTF-16 units, the editor in characters), file addresses, and reading the
//! servers' answers. `client` is the GTK side.

pub mod client;
pub mod rpc;
pub mod servers;

pub use client::Lsp;

use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// A problem to underline: `start..end` in characters from the start of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub start: usize,
    pub end: usize,
    pub severity: Severity,
    pub message: String,
}

/// One suggestion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    /// Text that replaces the word being typed.
    pub insert: String,
    pub detail: String,
}

/// `file://` address of an absolute path (for a server project, the path on
/// the server: the language server runs there).
pub fn file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The path in a `file://` address (None: not a local file address).
pub fn uri_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (b.get(i + 1).and_then(|c| hex(*c)), b.get(i + 2).and_then(|c| hex(*c)))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Characters into `line` for a column counted in UTF-16 units (past the end:
/// the end of the line; inside a surrogate pair: before that character).
fn utf16_to_chars(line: &str, col: u64) -> usize {
    let mut units = 0u64;
    for (n, c) in line.chars().enumerate() {
        units += c.len_utf16() as u64;
        if units > col {
            return n;
        }
    }
    line.chars().count()
}

/// UTF-16 units for the first `chars` characters of `line`.
fn chars_to_utf16(line: &str, chars: usize) -> u64 {
    line.chars().take(chars).map(|c| c.len_utf16() as u64).sum()
}

/// Each line's text (without its line break) and its first character's
/// offset. Lines end at `\r\n`, `\r` or `\n`, as for the editor and servers.
fn lines(text: &str) -> Vec<(&str, usize)> {
    let mut out = Vec::new();
    let (mut from, mut at, mut chars) = (0, 0, 0);
    let mut it = text.char_indices().peekable();
    while let Some((b, c)) = it.next() {
        chars += 1;
        if c == '\n' || c == '\r' {
            let mut next = b + 1;
            if c == '\r' && it.next_if(|(_, n)| *n == '\n').is_some() {
                chars += 1;
                next += 1;
            }
            out.push((&text[from..b], at));
            (from, at) = (next, chars);
        }
    }
    out.push((&text[from..], at));
    out
}

/// Server position (`line`, UTF-16 `character`) → character offset in `text`.
/// Lines past the end land at the end of the text.
#[cfg(test)]
fn offset_of(text: &str, pos: &Value) -> usize {
    offset_in(&lines(text), text, pos)
}

fn offset_in(lines: &[(&str, usize)], text: &str, pos: &Value) -> usize {
    let line = pos["line"].as_u64().unwrap_or(0) as usize;
    let col = pos["character"].as_u64().unwrap_or(0);
    match lines.get(line) {
        Some((l, at)) => at + utf16_to_chars(l, col),
        None => text.chars().count(),
    }
}

/// Character offset in `text` → server position `{line, character}` (an
/// offset inside a line break: the end of that line). The editor's
/// questions use this; the answers come back through the same `lines`.
pub fn position_of(text: &str, offset: usize) -> Value {
    let ls = lines(text);
    let n = ls.iter().rposition(|(_, at)| *at <= offset).unwrap_or(0);
    let (l, at) = ls[n];
    json!({"line": n, "character": chars_to_utf16(l, offset - at)})
}

/// A `publishDiagnostics` list → underlines on `text`. Only errors and
/// warnings (a missing severity counts as an error); an empty range covers
/// one character so it can be seen.
pub fn diagnostics_to_ranges(text: &str, diagnostics: &Value) -> Vec<Mark> {
    let ls = lines(text);
    let total = text.chars().count();
    let Some(list) = diagnostics.as_array() else { return Vec::new() };
    list.iter()
        .filter_map(|d| {
            let severity = match d["severity"].as_u64() {
                None | Some(1) => Severity::Error,
                Some(2) => Severity::Warning,
                _ => return None,
            };
            let range = d.get("range")?;
            let start = offset_in(&ls, text, range.get("start")?);
            let mut end = offset_in(&ls, text, range.get("end")?).max(start);
            let mut start = start;
            if start == end {
                // nothing to underline: take the next character (or the last one)
                if end < total {
                    end += 1;
                } else {
                    start = start.saturating_sub(1);
                }
            }
            Some(Mark { start, end, severity, message: d["message"].as_str().unwrap_or("").trim().to_string() })
        })
        .collect()
}

/// Plain text of a hover answer (None: nothing to say).
pub fn hover_text(result: &Value) -> Option<String> {
    const MAX_LINES: usize = 15;
    fn parts(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.push(s.clone()),
            Value::Array(a) => a.iter().for_each(|x| parts(x, out)),
            Value::Object(o) => {
                if let Some(Value::String(s)) = o.get("value") {
                    out.push(s.clone());
                }
            }
            _ => {}
        }
    }
    let mut raw = Vec::new();
    parts(result.get("contents")?, &mut raw);
    let mut lines: Vec<String> = Vec::new();
    for l in raw.iter().flat_map(|r| r.lines()) {
        let t = l.trim();
        // markdown furniture: code fences and rules
        if t.starts_with("```") || (t.len() >= 3 && t.chars().all(|c| c == '-' || c == '*' || c == '_')) {
            continue;
        }
        let mut s = l.trim_end().replace("**", "");
        for c in ["\\_", "\\*", "\\`", "\\#", "\\[", "\\]", "\\(", "\\)", "\\.", "\\-", "\\!"] {
            s = s.replace(c, &c[1..]);
        }
        if s.is_empty() && lines.last().is_none_or(|p| p.is_empty()) {
            continue;
        }
        lines.push(s);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.len() > MAX_LINES {
        lines.truncate(MAX_LINES);
        lines.push("…".into());
    }
    let text = lines.join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// The suggestions in a completion answer (a list, or `{items: [...]}`).
pub fn completion_items(result: &Value) -> Vec<Item> {
    let list = result.get("items").unwrap_or(result);
    let Some(list) = list.as_array() else { return Vec::new() };
    list.iter()
        .filter_map(|i| {
            let label = i["label"].as_str()?.to_string();
            let snippet = i["insertTextFormat"].as_u64() == Some(2);
            let insert = i["textEdit"]["newText"].as_str().or(i["insertText"].as_str()).filter(|_| !snippet);
            let insert = insert.map(String::from).unwrap_or_else(|| label.clone());
            Some(Item { label, insert, detail: i["detail"].as_str().unwrap_or("").to_string() })
        })
        .collect()
}

/// Suggestions that start with `word` (any case), best first: exact case
/// first, then shorter labels, keeping the server's order otherwise.
pub fn filter_items(items: &[Item], word: &str) -> Vec<Item> {
    let lower = word.to_lowercase();
    let mut out: Vec<Item> = items.iter().filter(|i| i.label.to_lowercase().starts_with(&lower)).cloned().collect();
    out.sort_by_key(|i| (!i.label.starts_with(word), i.label.chars().count()));
    out
}

/// What the editor tells the server about itself when starting it.
/// `pid`: ours, for a server on this machine (it stops if we go away).
pub fn initialize_params(root: &str, pid: Option<u32>) -> Value {
    let uri = file_uri(root);
    let name = root.rsplit('/').find(|s| !s.is_empty()).unwrap_or("/");
    json!({
        "processId": pid,
        "rootUri": uri,
        "rootPath": root,
        "workspaceFolders": [{"uri": uri, "name": name}],
        "clientInfo": {"name": "Safyre Code"},
        "capabilities": {
            "general": {"positionEncodings": ["utf-16"]},
            "workspace": {"workspaceFolders": true, "configuration": true},
            "textDocument": {
                "synchronization": {"didSave": true},
                "publishDiagnostics": {},
                "hover": {"contentFormat": ["plaintext", "markdown"]},
                "completion": {"completionItem": {"snippetSupport": false}},
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(line: u64, character: u64) -> Value {
        json!({"line": line, "character": character})
    }

    fn diag(sl: u64, sc: u64, el: u64, ec: u64, severity: Option<u64>, msg: &str) -> Value {
        let mut d = json!({"range": {"start": pos(sl, sc), "end": pos(el, ec)}, "message": msg});
        if let Some(s) = severity {
            d["severity"] = json!(s);
        }
        d
    }

    #[test]
    fn utf16_columns() {
        // 🙂 is two UTF-16 units but one character; é is one of each
        let line = "é🙂x";
        assert_eq!(utf16_to_chars(line, 0), 0);
        assert_eq!(utf16_to_chars(line, 1), 1);
        assert_eq!(utf16_to_chars(line, 3), 2);
        // inside the pair: before the emoji
        assert_eq!(utf16_to_chars(line, 2), 1);
        assert_eq!(utf16_to_chars(line, 4), 3);
        assert_eq!(utf16_to_chars(line, 99), 3);
        assert_eq!(chars_to_utf16(line, 2), 3);
        assert_eq!(chars_to_utf16(line, 3), 4);
        assert_eq!(chars_to_utf16(line, 9), 4);
        let text = "ab\n🙂🙂c\r\nlast";
        assert_eq!(offset_of(text, &pos(1, 4)), 3 + 2);
        assert_eq!(position_of(text, 5), pos(1, 4));
        // past the line end: the end of that line (before the \r\n)
        assert_eq!(offset_of(text, &pos(1, 50)), 3 + 3);
        assert_eq!(offset_of(text, &pos(2, 2)), 3 + 5 + 2);
        assert_eq!(offset_of(text, &pos(9, 0)), text.chars().count());
        assert_eq!(position_of(text, text.chars().count()), pos(2, 4));
        // a lone \r ends a line too (as for the editor and the servers)
        let text = "ab\r🙂🙂c\r\nlast\nx";
        assert_eq!(offset_of(text, &pos(1, 4)), 3 + 2);
        assert_eq!(offset_of(text, &pos(2, 2)), 3 + 5 + 2);
        assert_eq!(offset_of(text, &pos(3, 0)), 13);
        assert_eq!(position_of(text, 13), pos(3, 0));
        assert_eq!(position_of(text, 2), pos(0, 2));
        // inside a \r\n: the end of that line
        assert_eq!(position_of(text, 7), pos(1, 5));
        for (n, _) in text.char_indices() {
            let off = text[..n].chars().count();
            if !matches!(text[n..].chars().next(), Some('\r' | '\n')) {
                assert_eq!(offset_of(text, &position_of(text, off)), off, "offset {off}");
            }
        }
    }

    #[test]
    fn diagnostics_to_ranges() {
        let text = "x = 1\n🙂 oops = hmm\nok";
        let list = json!([
            // "oops" on line 1 starts after the emoji (2 units) and a space
            diag(1, 3, 1, 7, Some(1), "Unknown word"),
            diag(1, 10, 1, 13, Some(2), "Hmm here"),
            // information and hints are not underlined
            diag(0, 0, 0, 1, Some(3), "info"),
            diag(0, 0, 0, 1, Some(4), "hint"),
            // no severity: an error; empty range: one character
            diag(2, 0, 2, 0, None, "Empty"),
            // a range past the end is cut to the text
            diag(2, 1, 7, 0, Some(2), "Runs off"),
        ]);
        let marks = super::diagnostics_to_ranges(text, &list);
        let chars: Vec<char> = text.chars().collect();
        let word = |m: &Mark| chars[m.start..m.end].iter().collect::<String>();
        assert_eq!(marks.len(), 4, "{marks:?}");
        assert_eq!((word(&marks[0]).as_str(), marks[0].severity), ("oops", Severity::Error));
        assert_eq!(marks[0].message, "Unknown word");
        assert_eq!((word(&marks[1]).as_str(), marks[1].severity), ("hmm", Severity::Warning));
        assert_eq!((word(&marks[2]).as_str(), marks[2].severity), ("o", Severity::Error));
        assert_eq!(word(&marks[3]), "k");
        // an empty range at the very end covers the last character
        let m = super::diagnostics_to_ranges("ab", &json!([diag(0, 2, 0, 2, Some(1), "end")]));
        assert_eq!((m[0].start, m[0].end), (1, 2));
        assert!(super::diagnostics_to_ranges("", &json!([diag(0, 0, 0, 0, Some(1), "e")])).iter().all(|m| m.start <= m.end));
        // nonsense is ignored
        assert!(super::diagnostics_to_ranges(text, &json!({"x": 1})).is_empty());
        assert!(super::diagnostics_to_ranges(text, &json!([{"message": "no range"}])).is_empty());
    }

    #[test]
    fn uris() {
        assert_eq!(file_uri("/home/me/my site/a#1 ü.js"), "file:///home/me/my%20site/a%231%20%C3%BC.js");
        assert_eq!(uri_path("file:///home/me/my%20site/a%231%20%C3%BC.js").as_deref(), Some("/home/me/my site/a#1 ü.js"));
        assert_eq!(uri_path("file:///srv/a%2fb%2Fc").as_deref(), Some("/srv/a/b/c"));
        assert_eq!(uri_path("file://localhost/srv/x").as_deref(), Some("/srv/x"));
        assert_eq!(uri_path("untitled:1"), None);
        for p in ["/a/it's $(x) `y` 100%.py", "/-rf/x"] {
            assert_eq!(uri_path(&file_uri(p)).as_deref(), Some(p));
        }
    }

    #[test]
    fn hover_answers() {
        assert_eq!(hover_text(&json!(null)), None);
        assert_eq!(hover_text(&json!({"contents": ""})), None);
        assert_eq!(hover_text(&json!({"contents": "plain"})).as_deref(), Some("plain"));
        let md = json!({"contents": {"kind": "markdown", "value": "```python\ndef f(x)\n```\n---\nDoes **things**."}});
        assert_eq!(hover_text(&md).as_deref(), Some("def f(x)\nDoes things."));
        let list = json!({"contents": [{"language": "ts", "value": "let a: number"}, "More"]});
        assert_eq!(hover_text(&list).as_deref(), Some("let a: number\nMore"));
        let long = json!({"contents": "x\n".repeat(100)});
        assert!(hover_text(&long).unwrap().lines().count() <= 16);
    }

    #[test]
    fn completion_answers() {
        let r = json!({"isIncomplete": false, "items": [
            {"label": "print", "detail": "builtin"},
            {"label": "prompt", "insertText": "prompt()"},
            {"label": "x", "textEdit": {"newText": "xyz", "range": {}}},
            // snippet text isn't used as is: the label goes in
            {"label": "fn", "insertText": "fn ${1:name}()", "insertTextFormat": 2},
            {"nolabel": 1},
        ]});
        let items = completion_items(&r);
        assert_eq!(items.len(), 4);
        assert_eq!(items[0], Item { label: "print".into(), insert: "print".into(), detail: "builtin".into() });
        assert_eq!(items[1].insert, "prompt()");
        assert_eq!(items[2].insert, "xyz");
        assert_eq!(items[3].insert, "fn");
        assert_eq!(completion_items(&json!([{"label": "a"}])).len(), 1);
        assert!(completion_items(&json!(null)).is_empty());
        let labels = |v: Vec<Item>| v.into_iter().map(|i| i.label).collect::<Vec<_>>();
        let items: Vec<Item> = ["Print", "println", "pr", "other", "PRINT_X"]
            .iter()
            .map(|l| Item { label: l.to_string(), insert: l.to_string(), detail: String::new() })
            .collect();
        assert_eq!(labels(filter_items(&items, "pr")), ["pr", "println", "Print", "PRINT_X"]);
        assert_eq!(labels(filter_items(&items, "")).len(), 5);
    }

    #[test]
    fn initialize_says_where() {
        let p = initialize_params("/srv/my bot", None);
        assert_eq!(p["rootUri"], "file:///srv/my%20bot");
        assert_eq!(p["workspaceFolders"][0]["name"], "my bot");
        assert!(p["processId"].is_null());
        assert_eq!(initialize_params("/x", Some(5))["processId"], 5);
    }
    /// The stand-in server used for manual checks really speaks the framing,
    /// and its UTF-16 columns land on the right words.
    #[test]
    fn fake_server_answers() {
        use std::io::{Read, Write};
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake_lsp.py");
        let Ok(mut child) = std::process::Command::new("python3")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("no python3: skipped");
            return;
        };
        let text = "a = 1\n🙂🙂 oops hmm\n";
        let mut input = child.stdin.take().unwrap();
        for m in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": initialize_params("/tmp", None)}),
            json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {"uri": file_uri("/tmp/a.py"), "languageId": "python", "version": 1, "text": text}}}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ] {
            input.write_all(&rpc::encode(&m)).unwrap();
        }
        drop(input);
        let mut out = Vec::new();
        child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        assert!(child.wait().unwrap().success());
        let msgs = rpc::Decoder::new().push(&out);
        assert_eq!(msgs[0]["id"], 1);
        assert_eq!(msgs[0]["result"]["capabilities"]["textDocumentSync"], 1);
        let diags = msgs.iter().find(|m| m["method"] == "textDocument/publishDiagnostics").expect("diagnostics");
        assert_eq!(uri_path(diags["params"]["uri"].as_str().unwrap()).as_deref(), Some("/tmp/a.py"));
        let marks = super::diagnostics_to_ranges(text, &diags["params"]["diagnostics"]);
        let chars: Vec<char> = text.chars().collect();
        let words: Vec<(String, Severity)> = marks.iter().map(|m| (chars[m.start..m.end].iter().collect(), m.severity)).collect();
        assert_eq!(words, [("oops".to_string(), Severity::Error), ("hmm".to_string(), Severity::Warning)]);
    }
    /// The stand-in's `--garbage` mode (an impossible length) breaks the
    /// decoder cleanly: what came before is read, nothing after.
    #[test]
    fn fake_garbage_breaks_decoder() {
        use std::io::{Read, Write};
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake_lsp.py");
        let Ok(mut child) = std::process::Command::new("python3")
            .args([script, "--garbage"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("no python3: skipped");
            return;
        };
        let mut input = child.stdin.take().unwrap();
        for m in [
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": initialize_params("/tmp", None)}),
            json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "exit"}),
        ] {
            input.write_all(&rpc::encode(&m)).unwrap();
        }
        drop(input);
        let mut out = Vec::new();
        child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        child.wait().unwrap();
        let mut d = rpc::Decoder::new();
        let msgs = d.push(&out);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["id"], 0);
        assert!(d.is_broken());
    }
}
