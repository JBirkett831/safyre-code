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
    broken: bool,
}

/// Largest message body taken (bigger: the stream is treated as broken).
pub const MAX_BODY: usize = 64 * 1024 * 1024;
/// Longest header block taken.
pub const MAX_HEADER: usize = 8 * 1024;

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

    /// The stream can't be read on (see [`MAX_BODY`], [`MAX_HEADER`]); the
    /// other end should be stopped. Every later `push` returns nothing.
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Add bytes; returns every message completed by them.
    pub fn push(&mut self, data: &[u8]) -> Vec<Value> {
        let mut out = Vec::new();
        if self.broken {
            return out;
        }
        self.buf.extend_from_slice(data);
        loop {
            let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                // no end of header in sight: only so much waiting for one
                if self.buf.len() > MAX_HEADER {
                    self.give_up();
                }
                break;
            };
            let start = end + 4;
            let len = content_length(&self.buf[..end]).filter(|l| *l <= MAX_BODY);
            let Some(stop) = len.and_then(|l| start.checked_add(l)) else {
                // no usable length: nothing to find the next message by
                self.give_up();
                break;
            };
            if self.buf.len() < stop {
                break;
            }
            // a body that isn't JSON is skipped, the stream goes on
            if let Ok(v) = serde_json::from_slice(&self.buf[start..stop]) {
                out.push(v);
            }
            self.buf.drain(..stop);
        }
        out
    }

    fn give_up(&mut self) {
        self.broken = true;
        self.buf = Vec::new();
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
        assert!(!d.is_broken());
    }

    /// A stream that can't be read on (no length, a silly length, endless
    /// header) breaks the decoder instead of panicking or growing forever.
    #[test]
    fn decoder_refuses_broken_streams() {
        let a = json!({"jsonrpc": "2.0", "id": 1, "result": null});
        for bad in [
            format!("Content-Length: {}\r\n\r\n", usize::MAX).into_bytes(),
            format!("Content-Length: {}\r\n\r\n{{", MAX_BODY + 1).into_bytes(),
            b"Hello: there\r\n\r\n{}".to_vec(),
            b"Content-Length: -3\r\n\r\n".to_vec(),
            vec![b'x'; MAX_HEADER + 1],
        ] {
            let mut d = Decoder::new();
            // what came before the bad part is still read
            let mut s = encode(&a);
            s.extend(&bad);
            assert_eq!(d.push(&s), vec![a.clone()], "{:?}", String::from_utf8_lossy(&bad[..bad.len().min(40)]));
            assert!(d.is_broken());
            // and nothing after it
            assert!(d.push(&encode(&a)).is_empty());
        }
        // a long header split over many reads is fine while it is short enough
        let mut d = Decoder::new();
        let msg = encode(&a);
        for chunk in msg.chunks(3) {
            d.push(chunk);
        }
        assert!(!d.is_broken());
    }
}
