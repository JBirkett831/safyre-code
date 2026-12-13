use super::quote::sh;
use anyhow::{Context, Result};
use std::fmt;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Why an ssh call failed. Later layers tell these apart with
/// `err.downcast_ref::<SshError>()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshError {
    /// Key/password needed, or first time on this host: open the login drop.
    NeedsLogin,
    /// The server's identity changed: re-run the interactive first-connect.
    HostKeyChanged,
    /// Can't reach the server (network, dropped connection).
    Down,
    /// The remote command ran and failed; carries its message.
    Remote(String),
}

impl fmt::Display for SshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SshError::NeedsLogin => write!(f, "Sign-in needed for this server"),
            SshError::HostKeyChanged => write!(f, "This server's identity has changed"),
            SshError::Down => write!(f, "Can't reach the server"),
            SshError::Remote(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for SshError {}

/// Sort ssh's own failure text (exit code 255) into a kind.
pub fn classify(stderr: &str, code: i32) -> SshError {
    if stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        return SshError::HostKeyChanged;
    }
    if stderr.contains("Permission denied (")
        || stderr.contains("Host key verification failed")
        || stderr.contains("No supported authentication methods")
    {
        return SshError::NeedsLogin;
    }
    const DOWN: [&str; 8] = [
        "Connection timed out",
        "Broken pipe",
        "Connection refused",
        "Connection reset",
        "closed by remote host",
        "Could not resolve hostname",
        "No route to host",
        "Network is unreachable",
    ];
    if code == 255 || DOWN.iter().any(|d| stderr.contains(d)) {
        return SshError::Down;
    }
    SshError::Remote(stderr.trim().to_string())
}

/// Anything that can run a shell script somewhere (real ssh, or a local
/// shell in tests). Never prompts.
pub trait Runner {
    fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError>;
}

/// One shared OpenSSH connection (ControlMaster) to a host alias. The alias
/// goes straight to ssh so ~/.ssh/config (port, user, key) applies.
#[derive(Debug, Clone)]
pub struct Conn {
    host: String,
    /// None: no safe socket folder, so run unshared.
    dir: Option<PathBuf>,
}

/// Where the sockets live: `$XDG_RUNTIME_DIR/safyre-code`, else
/// `/tmp/safyre-code-<uid>`.
pub fn control_dir_path(xdg: Option<&str>, uid: u32) -> PathBuf {
    match xdg {
        Some(x) if !x.is_empty() => Path::new(x).join("safyre-code"),
        _ => PathBuf::from(format!("/tmp/safyre-code-{uid}")),
    }
}

/// Create the socket folder (0700) and make sure it is ours. If it isn't
/// (someone pre-made it in /tmp), return None: ssh then runs without
/// sharing instead of using a hijackable socket.
fn control_dir() -> Option<PathBuf> {
    let uid = std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0);
    let dir = control_dir_path(std::env::var("XDG_RUNTIME_DIR").ok().as_deref(), uid);
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() && m.uid() == uid => {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            Some(dir)
        }
        _ => None,
    }
}

/// Give up on a server that stays silent (keepalive) or doesn't answer at all.
const KEEPALIVE: [&str; 3] = ["ServerAliveInterval=15", "ServerAliveCountMax=3", "ConnectTimeout=15"];

impl Conn {
    pub fn new(host: &str) -> Conn {
        Conn { host: host.to_string(), dir: control_dir() }
    }

    /// For tests: pick the socket folder.
    pub fn with_dir(host: &str, dir: PathBuf) -> Conn {
        Conn { host: host.to_string(), dir: Some(dir) }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Options for every ssh we run to this host. Any of them may be the
    /// one that opens the shared connection, and that one's settings hold
    /// for all: so each carries the keepalive (a silent server is given up
    /// on after 45 s, and every waiting call fails then instead of hanging)
    /// and the connect timeout.
    pub fn master_args(&self) -> Vec<String> {
        let mut v: Vec<String> = match &self.dir {
            None => ["-o", "ControlMaster=no", "-o", "ControlPath=none"].map(String::from).to_vec(),
            Some(dir) => {
                let dir = dir.to_string_lossy().replace('%', "%%");
                vec![
                    "-o".into(),
                    "ControlMaster=auto".into(),
                    "-o".into(),
                    format!("ControlPath={dir}/%C"),
                    "-o".into(),
                    "ControlPersist=10m".into(),
                ]
            }
        };
        for o in KEEPALIVE {
            v.extend(["-o".to_string(), o.to_string()]);
        }
        v
    }

    pub fn is_up(&self) -> bool {
        Command::new("ssh")
            .args(self.master_args())
            .args(["-O", "check", "--"])
            .arg(&self.host)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Run a POSIX shell script on the host. Data goes in `stdin`, never on
    /// the command line. `Ok` for any exit code except ssh's own failure
    /// (255), which is classified; the caller checks `status` for the script.
    pub fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError> {
        let mut cmd = Command::new("ssh");
        cmd.args(self.master_args())
            .args(["-o", "BatchMode=yes"])
            .arg("--")
            .arg(&self.host)
            // the login shell only ever sees `sh -c '<one quoted word>'`
            .arg(format!("sh -c {}", sh(script)))
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| SshError::Remote(format!("can't run ssh: {e}")))?;
        let writer = stdin.and_then(|data| {
            let mut si = child.stdin.take()?;
            let data = data.to_vec();
            Some(std::thread::spawn(move || {
                let _ = si.write_all(&data); // a broken pipe shows up in the exit status
            }))
        });
        let out = child.wait_with_output();
        if let Some(w) = writer {
            let _ = w.join();
        }
        let out = out.map_err(|_| SshError::Down)?;
        match out.status.code() {
            Some(255) | None => Err(classify(&String::from_utf8_lossy(&out.stderr), 255)),
            Some(_) => Ok(out),
        }
    }

    /// Command line for a terminal drop (VTE). `remote_cmd` is passed to the
    /// remote shell as written: quote it with `quote::sh` where needed.
    pub fn interactive_argv(&self, remote_cmd: Option<&str>) -> Vec<String> {
        let mut v = vec!["ssh".to_string()];
        v.extend(self.master_args());
        v.extend(["-t".into(), "--".into(), self.host.clone()]);
        if let Some(c) = remote_cmd {
            v.push(c.to_string());
        }
        v
    }

    /// Forward `localhost:local` to the server's `remote` port over the
    /// shared connection (it must be up). The server connects to its own
    /// `localhost` (IPv4 or IPv6, whichever the program listens on).
    pub fn forward(&self, local: u16, remote: u16) -> Result<()> {
        self.port_forward("forward", local, remote)
    }

    /// Remove a forward made by [`Conn::forward`].
    pub fn cancel_forward(&self, local: u16, remote: u16) -> Result<()> {
        self.port_forward("cancel", local, remote)
    }

    fn port_forward(&self, op: &str, local: u16, remote: u16) -> Result<()> {
        let out = Command::new("ssh")
            .args(self.master_args())
            .args(["-O", op, "-L"])
            .arg(format!("{local}:localhost:{remote}"))
            .arg("--")
            .arg(&self.host)
            .stdin(Stdio::null())
            .output()
            .context("running ssh")?;
        if out.status.success() {
            Ok(())
        } else {
            let e = String::from_utf8_lossy(&out.stderr);
            Err(classify(&e, out.status.code().unwrap_or(255)).into())
        }
    }
}

impl Runner for Conn {
    fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError> {
        Conn::run(self, script, stdin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_ssh_failure() {
        let c = classify;
        assert_eq!(c("user@h: Permission denied (publickey).", 255), SshError::NeedsLogin);
        assert_eq!(c("Host key verification failed.", 255), SshError::NeedsLogin);
        assert_eq!(
            c("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\nHost key verification failed.", 255),
            SshError::HostKeyChanged
        );
        assert_eq!(c("ssh: connect to host x port 22: Connection timed out", 255), SshError::Down);
        assert_eq!(c("client_loop: send disconnect: Broken pipe", 255), SshError::Down);
        assert_eq!(c("something odd", 255), SshError::Down);
        assert_eq!(c("cat: x: No such file\n", 1), SshError::Remote("cat: x: No such file".into()));
        // a plain remote "Permission denied" is not a login problem
        assert_eq!(c("cat: x: Permission denied", 1), SshError::Remote("cat: x: Permission denied".into()));
    }

    #[test]
    fn error_downcasts_through_anyhow() {
        let e: anyhow::Error = anyhow::Error::from(SshError::Down).context("reading x");
        assert_eq!(e.downcast_ref::<SshError>(), Some(&SshError::Down));
    }

    #[test]
    fn args_and_paths() {
        assert_eq!(control_dir_path(Some("/run/user/1000"), 7), PathBuf::from("/run/user/1000/safyre-code"));
        assert_eq!(control_dir_path(None, 7), PathBuf::from("/tmp/safyre-code-7"));
        assert_eq!(control_dir_path(Some(""), 7), PathBuf::from("/tmp/safyre-code-7"));
        let c = Conn::with_dir("web 1", PathBuf::from("/run/u/safyre-code"));
        const KA: &str = "-o ServerAliveInterval=15 -o ServerAliveCountMax=3 -o ConnectTimeout=15";
        assert_eq!(
            c.master_args().join(" "),
            format!("-o ControlMaster=auto -o ControlPath=/run/u/safyre-code/%C -o ControlPersist=10m {KA}")
        );
        // terminals, Claude, Run and the sign-in drop may open the shared
        // connection too: they carry the keepalive as well
        assert_eq!(
            c.interactive_argv(Some("tmux attach")).join(" "),
            format!("ssh -o ControlMaster=auto -o ControlPath=/run/u/safyre-code/%C -o ControlPersist=10m {KA} -t -- web 1 tmux attach")
        );
        assert_eq!(c.interactive_argv(None).last().unwrap(), "web 1");
        let none = Conn { host: "h".into(), dir: None };
        assert_eq!(none.master_args().join(" "), format!("-o ControlMaster=no -o ControlPath=none {KA}"));
        let odd = Conn::with_dir("h", PathBuf::from("/a%b"));
        assert!(odd.master_args()[3].contains("/a%%b/%C"));
    }
}
