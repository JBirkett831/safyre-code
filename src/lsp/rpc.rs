//! JSON-RPC over a byte stream with `Content-Length` headers (how language
//! servers talk on stdin/stdout).

use serde_json::Value;

/// One message, framed.
pub fn encode(v: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(v).expect("a JSON value always serializes");
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend(body);
    out
}

/// A header block's `Content-Length` (any case), if it has one.
fn content_length(head: &[u8]) -> Option<usize> {
    String::from_utf8_lossy(head).split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse().ok())?
    })
}

/// Turns a byte stream into messages; bytes may arrive split anywhere or
/// several messages at once.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

    /// Add bytes; returns every message completed by them.
    pub fn push(&mut self, data: &[u8]) -> Vec<Value> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        while let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let Some(len) = content_length(&self.buf[..end]) else {
                // no length: nothing to read this block by; skip it
                self.buf.drain(..end + 4);
                continue;
            };
            let start = end + 4;
            if self.buf.len() < start + len {
                break;
            }
            // a body that isn't JSON is skipped, the stream goes on
            if let Ok(v) = serde_json::from_slice(&self.buf[start..start + len]) {
                out.push(v);
            }
            self.buf.drain(..start + len);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn framing_roundtrip() {
        let msgs = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"rootUri": null}}),
            json!({"jsonrpc": "2.0", "method": "x", "params": {"text": "héllo 🙂\r\n\"quoted\""}}),
            json!({"jsonrpc": "2.0", "id": 2, "result": null}),
        ];
        let bytes = encode(&msgs[1]);
        let head = String::from_utf8_lossy(&bytes[..bytes.iter().position(|b| *b == b'{').unwrap()]).to_string();
        let body_len = bytes.len() - head.len();
        // the length counts bytes, not chars
        assert_eq!(head, format!("Content-Length: {body_len}\r\n\r\n"));
        let mut d = Decoder::new();
        for m in &msgs {
            assert_eq!(d.push(&encode(m)), vec![m.clone()]);
        }
        assert_eq!(d.push(b""), Vec::<Value>::new());
    }

    #[test]
    fn decoder_handles_split_and_joined_messages() {
        let a = json!({"jsonrpc": "2.0", "id": 7, "result": {"items": ["ü", "🙂"]}});
        let b = json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"diagnostics": []}});
        let mut all = encode(&a);
        all.extend(encode(&b));
        // byte by byte (splits inside the header, the emoji and the body)
        let mut d = Decoder::new();
        let mut got = Vec::new();
        for byte in &all {
            got.extend(d.push(std::slice::from_ref(byte)));
        }
        assert_eq!(got, vec![a.clone(), b.clone()]);
        // both at once, then a third arriving in two halves
        let mut d = Decoder::new();
        assert_eq!(d.push(&all), vec![a.clone(), b.clone()]);
        let c = encode(&a);
        assert!(d.push(&c[..10]).is_empty());
        assert_eq!(d.push(&c[10..]), vec![a.clone()]);
        // other headers, any case, are fine; a broken body is skipped, not fatal
        let mut d = Decoder::new();
        let body = br#"{"id":1,"result":2}"#;
        let mut s = format!("content-type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n", body.len()).into_bytes();
        s.extend_from_slice(body);
        s.extend_from_slice(b"Content-Length: 3\r\n\r\n{x}");
        s.extend(encode(&b));
        assert_eq!(d.push(&s), vec![json!({"id": 1, "result": 2}), b.clone()]);
        // a header block with no length is dropped
        let mut d = Decoder::new();
        let mut s = b"Hello: there\r\n\r\n".to_vec();
        s.extend(encode(&a));
        assert_eq!(d.push(&s), vec![a]);
    }
}
