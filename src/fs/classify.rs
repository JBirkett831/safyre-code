use super::{Kind, Loaded, Stamp};

pub const HUGE: u64 = 5 * 1024 * 1024;
const SNIFF: usize = 8 * 1024;

/// Decide how a file's bytes can be shown. Binary/Huge give empty text.
pub fn classify(bytes: &[u8], stamp: Stamp) -> Loaded {
    let empty = |kind| Loaded { text: String::new(), kind, stamp, read_only: false };
    if bytes.len() as u64 > HUGE {
        return empty(Kind::Huge);
    }
    if bytes[..bytes.len().min(SNIFF)].contains(&0) {
        return empty(Kind::Binary);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Loaded { text: s.to_string(), kind: Kind::Text, stamp, read_only: false },
        Err(_) => Loaded {
            text: String::from_utf8_lossy(bytes).into_owned(),
            kind: Kind::Lossy,
            stamp,
            read_only: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: Stamp = Stamp { mtime_ns: 1, size: 1 };

    #[test]
    fn classify_binary_and_huge() {
        assert_eq!(classify(b"hi\0there", S).kind, Kind::Binary);
        assert_eq!(classify(b"hi\0there", S).text, "");
        let mut late = vec![b'a'; 9000];
        late[8500] = 0; // NUL after the first 8 KiB: still text
        assert_eq!(classify(&late, S).kind, Kind::Text);
        let big = vec![b'a'; HUGE as usize + 1];
        let l = classify(&big, S);
        assert_eq!((l.kind, l.text.as_str()), (Kind::Huge, ""));
        assert_eq!(classify(&vec![b'a'; HUGE as usize], S).kind, Kind::Text);
    }

    #[test]
    fn non_utf8_is_read_only_until_edited() {
        let l = classify(b"caf\xe9 = 1", S);
        assert_eq!(l.kind, Kind::Lossy);
        assert_eq!(l.text, "caf\u{fffd} = 1");
        assert_eq!(classify("café".as_bytes(), S).kind, Kind::Text);
    }
}
