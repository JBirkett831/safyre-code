//! SSH: one shared OpenSSH connection per host, plain POSIX shell commands.
pub mod config;
pub mod conn;
pub mod quote;

pub use conn::{Conn, Runner, SshError};

/// Puts the official installer's `~/.local/bin` on PATH: a server's PATH for
/// non-interactive commands often lacks it (Ubuntu/Debian).
pub const LOCAL_BIN: &str = "PATH=\"$PATH:$HOME/.local/bin\"";

/// Marks where a script's reply starts (login shells on servers may print first).
pub const BEGIN: &str = "SAFYRE-BEGIN";

/// `body`, printing the [`BEGIN`] line first.
pub fn framed(body: &str) -> String {
    format!("printf '%s\\n' {BEGIN}; {body}")
}

/// The reply after the [`BEGIN`] line; None when there is no such line.
pub fn after_begin(out: &[u8]) -> Option<&[u8]> {
    let key = format!("{BEGIN}\n");
    let k = key.as_bytes();
    out.windows(k.len()).position(|w| w == k).map(|i| &out[i + k.len()..])
}

#[cfg(test)]
mod tests {
    #[test]
    fn framing() {
        assert_eq!(super::framed("pwd"), "printf '%s\\n' SAFYRE-BEGIN; pwd");
        assert_eq!(super::after_begin(b"motd\nSAFYRE-BEGIN\nreply"), Some(&b"reply"[..]));
        assert_eq!(super::after_begin(b"SAFYRE-BEGINreply"), None);
    }
}
