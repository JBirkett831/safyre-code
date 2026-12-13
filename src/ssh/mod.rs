//! SSH: one shared OpenSSH connection per host, plain POSIX shell commands.
pub mod config;
pub mod conn;
pub mod quote;

pub use conn::{Conn, Runner, SshError};
