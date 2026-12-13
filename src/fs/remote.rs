//! File access on a server: plain POSIX shell scripts over one shared ssh
//! connection. Every path goes through `quote::sh`; file contents travel on
//! stdin/stdout, never on the command line. Scripts are small pure builders
//! so their exact text is pinned by tests.
//!
//! Needs GNU-style `stat -c`, `find -newermt`/`-print0` and `head -c` on the
//! server (any normal Linux). Ownership: copy mode and (where permitted)
//! owner/group from the old file; `chown` failure is ignored (not root).
//! Remote quoting assumes the login shell is POSIX-like (sh, bash, zsh, dash):
//! ssh hands it `sh -c '<script>'`. Login-shell noise (motd, rc echoes) is
//! skipped: every reply starts after a sentinel line.
//! `write` does not check `-w` on purpose: the UI shows unwritable files
//! read-only (`Loaded.read_only`), and the owner logs in as root.
use super::classify::{classify, HUGE};
use super::{sort_entries, Changed, Entry, Expect, Kind, Loaded, ProjectFs, Stamp, SKIP};
use crate::ssh::conn::{Conn, Runner, SshError};
use crate::ssh::quote::sh;
use crate::ssh::framed;
use anyhow::{bail, Context, Result};

pub struct RemoteFs<R: Runner = Conn> {
    run: R,
}

impl RemoteFs<Conn> {
    pub fn new(conn: Conn) -> RemoteFs {
        RemoteFs { run: conn }
    }
}

impl<R: Runner> RemoteFs<R> {
    pub fn with_runner(run: R) -> Self {
        RemoteFs { run }
    }

    /// The login's home folder (where the folder picker starts).
    pub fn home(&self) -> Result<String> {
        let out = self.run_ok(&home_script(), None)?;
        let home = String::from_utf8_lossy(after_begin(&out)?).trim_end_matches('\n').to_string();
        if !home.starts_with('/') || home.contains('\n') {
            bail!("unexpected reply from server");
        }
        Ok(home)
    }

    fn run_ok(&self, script: &str, stdin: Option<&[u8]>) -> Result<Vec<u8>> {
        ok(self.run.run(script, stdin)?)
    }
}

/// The script's output, or its failure as [`SshError::Remote`].
fn ok(out: std::process::Output) -> Result<Vec<u8>> {
    if out.status.success() {
        return Ok(out.stdout);
    }
    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let msg = if msg.is_empty() { format!("exit code {}", out.status.code().unwrap_or(-1)) } else { msg };
    Err(SshError::Remote(msg).into())
}

/// Every script that returns data starts its reply with the
/// [`crate::ssh::BEGIN`] line; the reply is parsed after it.
fn after_begin(out: &[u8]) -> Result<&[u8]> {
    crate::ssh::after_begin(out).context("unexpected reply from server")
}

/// `stat` of `$f` as "secs[.nanos] size" (nanoseconds where stat has them).
const STAT: &str = "stat -L -c '%.9Y %s' -- \"$f\" 2>/dev/null || stat -L -c '%Y %s' -- \"$f\"";

pub(crate) fn list_script(dir: &str) -> String {
    // d/f marker + name, each NUL-terminated: names may hold anything but NUL
    framed(&format!(
        "cd -- {} || exit 1; for f in * .[!.]* ..?*; do [ -e \"$f\" ] || [ -L \"$f\" ] || continue; \
         if [ -d \"$f\" ]; then printf 'd\\000'; else printf 'f\\000'; fi; printf '%s\\000' \"$f\"; done",
        sh(dir)
    ))
}

pub(crate) fn home_script() -> String {
    framed("cd && pwd -P")
}

pub(crate) fn read_script(path: &str) -> String {
    // header "secs size writable binary", then the bytes (nothing if huge or
    // binary: the first 8 KiB is probed for NUL on the server).
    // Stat comes before the read, so the stamp is never newer than the text.
    framed(&format!(
        "f={}; [ -f \"$f\" ] || {{ echo \"not a file\" >&2; exit 2; }}; s=$({STAT}) || exit 1; \
         if [ -w \"$f\" ]; then w=1; else w=0; fi; \
         b=0; [ \"$(head -c 8192 -- \"$f\" | tr -dc '\\000' | wc -c)\" -eq 0 ] || b=1; \
         printf '%s %s %s\\n' \"$s\" \"$w\" \"$b\"; \
         [ \"$b\" = 1 ] || [ \"${{s##* }}\" -gt {HUGE} ] || head -c {} -- \"$f\"",
        sh(path),
        HUGE + 1
    ))
}

/// Exit code of a write that found the file not as expected (nothing written).
const CHANGED_EXIT: i32 = 3;

/// The part of the write script that checks the file right before the
/// `mv` (on mismatch: temp file removed, "changed <stat or nothing>", exit 3).
fn expect_check(expect: Expect) -> String {
    let changed = format!("{{ rm -f -- \"$t\"; printf 'changed %s\\n' \"$c\"; exit {CHANGED_EXIT}; }}");
    match expect {
        Expect::Any => String::new(),
        Expect::Missing => format!(
            "if [ -e \"$f\" ] || [ -L \"$f\" ]; then c=$({{ {STAT}; }} 2>/dev/null); {changed}; fi; "
        ),
        // stat's seconds, padded to 9 decimals as `parse_secs` reads them
        // (stat may print fewer, or none), then compared as text
        Expect::Stamp(s) => format!(
            "c=$({{ {STAT}; }} 2>/dev/null); m=${{c%% *}}; case $m in *.*) ;; *) m=$m.;; esac; \
             m=${{m}}000000000; m=${{m%\"${{m#*.?????????}}\"}}; [ \"$m ${{c##* }}\" = {} ] || {changed}; ",
            sh(&format!("{} {}", secs_arg(s), s.size))
        ),
    }
}

pub(crate) fn write_script(path: &str, len: usize, expect: Expect) -> String {
    // `len` is the byte count we send: a dropped connection makes `cat` see
    // EOF early and exit 0, so a short temp file is discarded, never moved over the original.
    // contents on stdin -> temp file in the same folder -> mode/owner of the
    // old file (or umask default) -> the file still as expected? -> atomic mv.
    // Follows a symlink so the link stays.
    framed(&format!(
        "f={}; if [ -L \"$f\" ]; then r=$(readlink -f -- \"$f\") && f=$r; fi; \
         if [ -d \"$f\" ]; then echo \"is a folder\" >&2; exit 21; fi; \
         d=${{f%/*}}; [ -n \"$d\" ] || d=/; \
         t=$(mktemp \"$d/.safyre-save-XXXXXX\") || exit 1; \
         if ! cat > \"$t\"; then rm -f -- \"$t\"; exit 1; fi; \
         [ \"$(wc -c < \"$t\")\" -eq {len} ] || {{ rm -f -- \"$t\"; echo \"upload cut short\" >&2; exit 1; }}; \
         if [ -e \"$f\" ]; then \
         chmod --reference=\"$f\" \"$t\" 2>/dev/null || chmod \"$(stat -c %a -- \"$f\")\" \"$t\" || {{ rm -f -- \"$t\"; exit 1; }}; \
         chown --reference=\"$f\" \"$t\" 2>/dev/null; \
         else chmod \"$(printf '%o' $((0666 & ~$(umask))))\" \"$t\" || {{ rm -f -- \"$t\"; exit 1; }}; fi; \
         {}mv -f -- \"$t\" \"$f\" || {{ rm -f -- \"$t\"; exit 1; }}; {STAT}",
        sh(path),
        expect_check(expect)
    ))
}

pub(crate) fn mkdir_script(path: &str) -> String {
    format!("mkdir -- {}", sh(path))
}

pub(crate) fn rename_script(from: &str, to: &str) -> String {
    format!(
        "f={}; t={}; if [ -e \"$t\" ] || [ -L \"$t\" ]; then echo \"already exists\" >&2; exit 17; fi; mv -- \"$f\" \"$t\"",
        sh(from),
        sh(to)
    )
}

pub(crate) fn remove_script(path: &str) -> String {
    format!("rm -rf -- {}", sh(path))
}

pub(crate) fn stamp_script(path: &str) -> String {
    framed(&format!("f={}; if [ -e \"$f\" ] || [ -L \"$f\" ]; then {STAT}; fi", sh(path)))
}

fn secs_arg(s: Stamp) -> String {
    format!("{}.{:09}", s.mtime_ns.div_euclid(1_000_000_000), s.mtime_ns.rem_euclid(1_000_000_000))
}

pub(crate) fn changed_script(root: &str, since: Stamp) -> String {
    // the clock is read first: a file touched during the scan is reported
    // twice at worst, never missed
    let prune = SKIP.iter().map(|n| format!("-name {}", sh(n))).collect::<Vec<_>>().join(" -o ");
    // -mindepth 1: a project root that is itself named build/dist/... is still scanned.
    // find exits 1 for unreadable sub-folders (partial result is fine); anything worse fails.
    // Folders whose entries changed come out with a trailing / (the root too).
    // -H: a project folder that is a symlink is followed (only the start point).
    framed(&format!(
        "[ -d {r} ] && [ -r {r} ] && [ -x {r} ] || exit 1; date +%s.%N; find -H {r} -maxdepth 0 -newermt @{t} -printf '%p/\\0'; find -H {r} -mindepth 1 \\( -type d \\( {prune} \\) -prune \\) -o -type d -newermt @{t} -printf '%p/\\0' -o -type f -newermt @{t} -print0 2>/dev/null; e=$?; [ $e -le 1 ] || exit $e",
        t = secs_arg(since),
        r = sh(root)
    ))
}

/// "1700000000.123456789 42" (fraction optional) -> Stamp.
fn parse_secs(s: &str) -> Option<i64> {
    let (secs, frac) = s.split_once('.').unwrap_or((s, ""));
    let frac: String = frac.chars().chain("000000000".chars()).take(9).collect();
    Some(secs.parse::<i64>().ok()? * 1_000_000_000 + frac.parse::<i64>().ok()?)
}

fn parse_stamp(s: &str) -> Result<Stamp> {
    let mut it = s.split_whitespace();
    let (Some(t), Some(size)) = (it.next(), it.next()) else { bail!("unexpected reply from server") };
    Ok(Stamp {
        mtime_ns: parse_secs(t).context("unexpected reply from server")?,
        size: size.parse().context("unexpected reply from server")?,
    })
}

/// Only for deleting: never the whole server.
fn need_abs(path: &str) -> Result<()> {
    if !path.starts_with('/') || path == "/" {
        bail!("refusing to act on {path:?}");
    }
    Ok(())
}

impl<R: Runner> ProjectFs for RemoteFs<R> {
    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let out = self.run_ok(&list_script(dir), None).with_context(|| format!("listing {dir}"))?;
        let mut parts = after_begin(&out)?.split(|b| *b == 0);
        let mut v = Vec::new();
        while let (Some(kind), Some(name)) = (parts.next(), parts.next()) {
            v.push(Entry { name: String::from_utf8_lossy(name).into_owned(), is_dir: kind == b"d" });
        }
        sort_entries(&mut v);
        Ok(v)
    }

    fn read(&self, path: &str) -> Result<Loaded> {
        let out = self.run_ok(&read_script(path), None).with_context(|| format!("reading {path}"))?;
        let out = after_begin(&out)?;
        let nl = out.iter().position(|b| *b == b'\n').context("unexpected reply from server")?;
        let header = String::from_utf8_lossy(&out[..nl]);
        let stamp = parse_stamp(&header)?;
        let read_only = header.split_whitespace().nth(2) != Some("1");
        if stamp.size > HUGE {
            return Ok(Loaded { text: String::new(), kind: Kind::Huge, stamp, read_only });
        }
        if header.split_whitespace().nth(3) == Some("1") {
            return Ok(Loaded { text: String::new(), kind: Kind::Binary, stamp, read_only });
        }
        Ok(Loaded { read_only, ..classify(&out[nl + 1..], stamp) })
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Expect) -> Result<Stamp> {
        let out = self.run.run(&write_script(path, bytes.len(), expect), Some(bytes)).with_context(|| format!("saving {path}"))?;
        if out.status.code() == Some(CHANGED_EXIT)
            && let Some(now) = crate::ssh::after_begin(&out.stdout).and_then(|r| r.strip_prefix(b"changed "))
        {
            let now = String::from_utf8_lossy(now);
            let now = if now.trim().is_empty() { None } else { Some(parse_stamp(&now)?) };
            return Err(Changed(now).into());
        }
        let out = ok(out).with_context(|| format!("saving {path}"))?;
        parse_stamp(&String::from_utf8_lossy(after_begin(&out)?))
    }

    fn create_dir(&self, path: &str) -> Result<()> {
        self.run_ok(&mkdir_script(path), None).with_context(|| format!("creating {path}"))?;
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.run_ok(&rename_script(from, to), None).with_context(|| format!("renaming {from}"))?;
        Ok(())
    }

    /// Deletes for good (`rm -rf`); the UI asks first.
    fn remove(&self, path: &str) -> Result<()> {
        need_abs(path)?;
        self.run_ok(&remove_script(path), None).with_context(|| format!("deleting {path}"))?;
        Ok(())
    }

    fn changed_since(&self, root: &str, since: Stamp) -> Result<(Vec<String>, Stamp)> {
        if !root.starts_with('/') {
            bail!("refusing to act on {root:?}");
        }
        if root == "/" {
            // Scanning a whole server every 2 s would load it down (and /proc
            // changes all the time): no changes are followed there. That's a
            // folder matter, not a connection one, but a lost connection still
            // shows (this round trip fails as such).
            self.run_ok("true", None).context("checking for changes")?;
            return Err(SshError::Remote("changes aren't followed for a whole server".into()).into());
        }
        let out = self.run_ok(&changed_script(root, since), None).context("checking for changes")?;
        let out = after_begin(&out)?;
        let nl = out.iter().position(|b| *b == b'\n').context("unexpected reply from server")?;
        let now = parse_secs(String::from_utf8_lossy(&out[..nl]).trim()).context("unexpected reply from server")?;
        let mut changed: Vec<String> = out[nl + 1..]
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        changed.sort();
        // Always the server's own clock (never clamped to `since`, which may
        // come from another clock): a server clock behind ours would otherwise
        // hide every change. 1 s back: coarse kernel mtimes can trail the
        // clock; a repeat report is harmless.
        Ok((changed, Stamp { mtime_ns: now - 1_000_000_000, size: 0 }))
    }

    fn stamp(&self, path: &str) -> Result<Option<Stamp>> {
        let out = self.run_ok(&stamp_script(path), None).with_context(|| format!("checking {path}"))?;
        let s = String::from_utf8_lossy(after_begin(&out)?);
        if s.trim().is_empty() { Ok(None) } else { parse_stamp(&s).map(Some) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::conn::{Runner, SshError};
    use std::process::{Command, Output, Stdio};
    use std::io::Write;

    /// Runs the script in a local `sh -c`: same quoting path, no network.
    #[derive(Default)]
    struct LocalSh {
        cwd: Option<std::path::PathBuf>,
    }
    impl Runner for LocalSh {
        fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError> {
            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg(script).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            if let Some(d) = &self.cwd {
                cmd.current_dir(d);
            }
            let mut c = cmd.spawn().unwrap();
            let mut si = c.stdin.take().unwrap();
            let _ = si.write_all(stdin.unwrap_or(b"")); // scripts that never read stdin close the pipe
            drop(si);
            Ok(c.wait_with_output().unwrap())
        }
    }

    const HOSTILE: [&str; 7] = ["a b", "it's", "$(touch PWNED)", "`touch PWNED`", "-rf", "nl\nname", "semi;touch PWNED"];

    #[test]
    fn remote_script_shapes() {
        assert_eq!(remove_script("/a b/it's"), "rm -rf -- '/a b/it'\\''s'");
        assert_eq!(mkdir_script("/x"), "mkdir -- '/x'");
        assert_eq!(read_script("/x"), r##"printf '%s\n' SAFYRE-BEGIN; f='/x'; [ -f "$f" ] || { echo "not a file" >&2; exit 2; }; s=$(stat -L -c '%.9Y %s' -- "$f" 2>/dev/null || stat -L -c '%Y %s' -- "$f") || exit 1; if [ -w "$f" ]; then w=1; else w=0; fi; b=0; [ "$(head -c 8192 -- "$f" | tr -dc '\000' | wc -c)" -eq 0 ] || b=1; printf '%s %s %s\n' "$s" "$w" "$b"; [ "$b" = 1 ] || [ "${s##* }" -gt 5242880 ] || head -c 5242881 -- "$f""##);
        assert_eq!(write_script("/x", 5, Expect::Any), r##"printf '%s\n' SAFYRE-BEGIN; f='/x'; if [ -L "$f" ]; then r=$(readlink -f -- "$f") && f=$r; fi; if [ -d "$f" ]; then echo "is a folder" >&2; exit 21; fi; d=${f%/*}; [ -n "$d" ] || d=/; t=$(mktemp "$d/.safyre-save-XXXXXX") || exit 1; if ! cat > "$t"; then rm -f -- "$t"; exit 1; fi; [ "$(wc -c < "$t")" -eq 5 ] || { rm -f -- "$t"; echo "upload cut short" >&2; exit 1; }; if [ -e "$f" ]; then chmod --reference="$f" "$t" 2>/dev/null || chmod "$(stat -c %a -- "$f")" "$t" || { rm -f -- "$t"; exit 1; }; chown --reference="$f" "$t" 2>/dev/null; else chmod "$(printf '%o' $((0666 & ~$(umask))))" "$t" || { rm -f -- "$t"; exit 1; }; fi; mv -f -- "$t" "$f" || { rm -f -- "$t"; exit 1; }; stat -L -c '%.9Y %s' -- "$f" 2>/dev/null || stat -L -c '%Y %s' -- "$f""##);
        assert_eq!(list_script("/x"), r##"printf '%s\n' SAFYRE-BEGIN; cd -- '/x' || exit 1; for f in * .[!.]* ..?*; do [ -e "$f" ] || [ -L "$f" ] || continue; if [ -d "$f" ]; then printf 'd\000'; else printf 'f\000'; fi; printf '%s\000' "$f"; done"##);
        assert_eq!(stamp_script("/x"), r##"printf '%s\n' SAFYRE-BEGIN; f='/x'; if [ -e "$f" ] || [ -L "$f" ]; then stat -L -c '%.9Y %s' -- "$f" 2>/dev/null || stat -L -c '%Y %s' -- "$f"; fi"##);
        let since = Stamp { mtime_ns: 1_700_000_000_123_456_789, size: 0 };
        assert_eq!(changed_script("/x", since), r##"printf '%s\n' SAFYRE-BEGIN; [ -d '/x' ] && [ -r '/x' ] && [ -x '/x' ] || exit 1; date +%s.%N; find -H '/x' -maxdepth 0 -newermt @1700000000.123456789 -printf '%p/\0'; find -H '/x' -mindepth 1 \( -type d \( -name '.git' -o -name 'node_modules' -o -name '__pycache__' -o -name '.venv' -o -name 'dist' -o -name 'build' \) -prune \) -o -type d -newermt @1700000000.123456789 -printf '%p/\0' -o -type f -newermt @1700000000.123456789 -print0 2>/dev/null; e=$?; [ $e -le 1 ] || exit $e"##);
    }

    #[test]
    fn write_script_checks_shapes() {
        let st = Stamp { mtime_ns: 1_700_000_000_012_345_678, size: 42 };
        let w = write_script("/x", 5, Expect::Stamp(st));
        let check = r##"c=$({ stat -L -c '%.9Y %s' -- "$f" 2>/dev/null || stat -L -c '%Y %s' -- "$f"; } 2>/dev/null); m=${c%% *}; case $m in *.*) ;; *) m=$m.;; esac; m=${m}000000000; m=${m%"${m#*.?????????}"}; [ "$m ${c##* }" = '1700000000.012345678 42' ] || { rm -f -- "$t"; printf 'changed %s\n' "$c"; exit 3; }; mv -f -- "$t" "$f""##;
        assert!(w.contains(check), "{w}");
        let w = write_script("/x", 5, Expect::Missing);
        let check = r##"if [ -e "$f" ] || [ -L "$f" ]; then c=$({ stat -L -c '%.9Y %s' -- "$f" 2>/dev/null || stat -L -c '%Y %s' -- "$f"; } 2>/dev/null); { rm -f -- "$t"; printf 'changed %s\n' "$c"; exit 3; }; fi; mv -f -- "$t" "$f""##;
        assert!(w.contains(check), "{w}");
        // the rest is the plain write
        assert_eq!(w.replace(check, r#"mv -f -- "$t" "$f""#), write_script("/x", 5, Expect::Any));
    }

    /// Runs like [`LocalSh`], but first does `outside` to the file named in
    /// the write script: an outside edit landing after our last look.
    struct Racing<F: Fn()>(F);
    impl<F: Fn()> Runner for Racing<F> {
        fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError> {
            if script.contains(".safyre-save-") {
                (self.0)();
            }
            LocalSh::default().run(script, stdin)
        }
    }

    #[test]
    fn remote_write_never_overwrites_a_change_after_the_look() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a.txt");
        let p = f.to_string_lossy().into_owned();
        std::fs::write(&f, "base\n").unwrap();
        let fs = RemoteFs::with_runner(LocalSh::default());
        let held = fs.stamp(&p).unwrap().unwrap();
        let theirs = || std::fs::write(&f, "theirs, from Claude\n").unwrap();
        let racing = RemoteFs::with_runner(Racing(theirs));
        let e = racing.write(&p, b"mine\n", Expect::Stamp(held)).unwrap_err();
        let now = fs.stamp(&p).unwrap();
        assert_eq!(e.downcast_ref::<Changed>(), Some(&Changed(now)), "{e:#}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "theirs, from Claude\n");
        // a file that appears is never replaced by a new one; one that went is not recreated
        let e = fs.write(&p, b"mine\n", Expect::Missing).unwrap_err();
        assert_eq!(e.downcast_ref::<Changed>(), Some(&Changed(now)));
        let gone = RemoteFs::with_runner(Racing(|| std::fs::remove_file(&f).unwrap()));
        let e = gone.write(&p, b"mine\n", Expect::Stamp(now.unwrap())).unwrap_err();
        assert_eq!(e.downcast_ref::<Changed>(), Some(&Changed(None)));
        assert!(!f.exists());
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0, "temp file left behind");
        // as expected: written, and the next write expects the new stamp
        let st = fs.write(&p, b"mine\n", Expect::Missing).unwrap();
        let st2 = fs.write(&p, b"mine, again\n", Expect::Stamp(st)).unwrap();
        assert_eq!(fs.stamp(&p).unwrap(), Some(st2));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "mine, again\n");
        assert!(fs.write(&p, b"stale\n", Expect::Stamp(st)).is_err());
    }

    /// Servers whose `stat` prints whole seconds, or fewer decimals: the
    /// stamp we hold is padded the same way, so saving still works.
    #[test]
    fn write_check_with_coarse_stat() {
        struct Coarse(&'static str);
        impl Runner for Coarse {
            fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError> {
                LocalSh::default().run(&script.replace("%.9Y", self.0), stdin)
            }
        }
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.txt").to_string_lossy().into_owned();
        for fmt in ["%Y", "%.3Y", "%.6Y"] {
            let fs = RemoteFs::with_runner(Coarse(fmt));
            let st = fs.write(&p, b"one", Expect::Any).unwrap();
            assert_eq!(fs.read(&p).unwrap().stamp, st);
            let st = fs.write(&p, b"two", Expect::Stamp(st)).unwrap();
            fs.write(&p, b"three", Expect::Stamp(st)).unwrap();
            assert_eq!(std::fs::read_to_string(&p).unwrap(), "three", "{fmt}");
        }
    }

    /// The editor's save and replace-all over the server script: an outside
    /// change between our last look and the write is kept, ours waits.
    #[test]
    fn tab_save_and_replace_over_remote_script_keep_outside_changes() {
        use crate::editor::{TabModel, TabState};
        let t = tempfile::tempdir().unwrap();
        let proj = t.path().join("proj");
        std::fs::create_dir(&proj).unwrap();
        let f = proj.join("a.txt");
        let p = f.to_string_lossy().into_owned();
        std::fs::write(&f, "base\n").unwrap();
        let rec = crate::recovery::Recovery::new(t.path().join("rec"));
        let loc = crate::location::Location::Remote { host: "web".into(), path: proj.to_string_lossy().into_owned() };
        let racing = RemoteFs::with_runner(Racing(|| std::fs::write(&f, "theirs\n").unwrap()));
        let mut tab = TabModel::open(&p, &racing).unwrap();
        tab.text = "mine\n".into();
        tab.edited(std::time::Instant::now());
        assert!(tab.save(&racing, &rec, &loc).is_err());
        assert_eq!(tab.state, TabState::Conflict);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "theirs\n");
        assert_eq!(rec.list(&loc), [(p.clone(), "mine\n".to_string())]);
        // replace-all: counted, then changed outside before the write
        let m = crate::search::Matcher::new("theirs", false, true).unwrap();
        let plain = RemoteFs::with_runner(LocalSh::default());
        let planned = crate::search::count_file(&plain, &p, &m, "ours", &[1]).unwrap();
        let racing = RemoteFs::with_runner(Racing(|| std::fs::write(&f, "theirs, edited\n").unwrap()));
        assert_eq!(crate::search::write_file(&racing, &p, Some(planned), &m, "ours", &[1]), Err(crate::search::Skip::Changed));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "theirs, edited\n");
        // nothing in the way: replaced
        let planned = crate::search::count_file(&plain, &p, &m, "ours", &[1]).unwrap();
        assert_eq!(crate::search::write_file(&plain, &p, Some(planned), &m, "ours", &[1]), Ok(1));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "ours, edited\n");
    }

    #[test]
    fn whole_server_root_is_a_folder_matter() {
        let fs = RemoteFs::with_runner(LocalSh::default());
        let e = fs.changed_since("/", Stamp { mtime_ns: 0, size: 0 }).unwrap_err();
        // not a connection problem (no Reconnecting… forever)
        assert!(matches!(e.downcast_ref::<SshError>(), Some(SshError::Remote(_))), "{e:#}");
        struct Dead;
        impl Runner for Dead {
            fn run(&self, _: &str, _: Option<&[u8]>) -> Result<Output, SshError> {
                Err(SshError::Down)
            }
        }
        // …but a lost connection still shows as one
        let e = RemoteFs::with_runner(Dead).changed_since("/", Stamp { mtime_ns: 0, size: 0 }).unwrap_err();
        assert_eq!(e.downcast_ref::<SshError>(), Some(&SshError::Down));
        assert!(fs.changed_since("rel", Stamp { mtime_ns: 0, size: 0 }).is_err());
    }

    #[test]
    fn home_is_resolved() {
        let t = tempfile::tempdir().unwrap();
        let fs = RemoteFs::with_runner(LocalSh { cwd: Some(t.path().to_path_buf()) });
        let home = std::fs::canonicalize(std::env::var("HOME").unwrap()).unwrap();
        assert_eq!(fs.home().unwrap(), home.to_string_lossy());
        assert_eq!(home_script(), r##"printf '%s\n' SAFYRE-BEGIN; cd && pwd -P"##);
    }

    #[test]
    fn hostile_names_through_every_script() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().to_string_lossy().into_owned();
        // scripts run in their own cwd, so an injected `touch PWNED` would land there
        let cwd = tempfile::tempdir().unwrap();
        let fs = RemoteFs::with_runner(LocalSh { cwd: Some(cwd.path().to_path_buf()) });
        for n in HOSTILE {
            let p = format!("{d}/{n}");
            fs.write(&p, format!("body of {n}").as_bytes(), Expect::Missing).unwrap();
            assert_eq!(fs.read(&p).unwrap().text, format!("body of {n}"));
            let q = format!("{d}/moved {n}");
            fs.rename(&p, &q).unwrap();
            assert_eq!(fs.read(&q).unwrap().text, format!("body of {n}"));
        }
        let names: Vec<String> = fs.list(&d).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names.len(), HOSTILE.len());
        for n in HOSTILE {
            assert!(names.contains(&format!("moved {n}")), "{n:?}");
        }
        assert!(!t.path().join("PWNED").exists());
        let dir = format!("{d}/sub dir $x");
        fs.create_dir(&dir).unwrap();
        fs.write(&format!("{dir}/f"), b"x", Expect::Missing).unwrap();
        fs.remove(&dir).unwrap();
        assert!(!std::path::Path::new(&dir).exists());
        assert!(!t.path().join("PWNED").exists());
        assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0, "something ran in the script's cwd");
        // no temp files left behind
        assert!(fs.list(&d).unwrap().iter().all(|e| !e.name.starts_with(".safyre-save-")));
    }

    #[test]
    fn remote_semantics_match_local() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().to_string_lossy().into_owned();
        let fs = RemoteFs::with_runner(LocalSh::default());
        let f = format!("{d}/secret");
        std::fs::write(&f, "old").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640)).unwrap();
        let st = fs.write(&f, b"new", Expect::Any).unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(st.size, 3);
        assert_eq!(fs.stamp(&f).unwrap(), Some(st));
        assert_eq!(fs.stamp(&format!("{d}/nope")).unwrap(), None);
        let l = fs.read(&f).unwrap();
        assert_eq!((l.kind, l.text.as_str(), l.stamp, l.read_only), (Kind::Text, "new", st, false));
        // new file: umask default
        fs.write(&format!("{d}/fresh"), b"x", Expect::Missing).unwrap();
        assert_eq!(std::fs::metadata(format!("{d}/fresh")).unwrap().permissions().mode() & 0o777 & 0o600, 0o600);
        // symlink survives
        std::os::unix::fs::symlink(&f, format!("{d}/link")).unwrap();
        fs.write(&format!("{d}/link"), b"via link", Expect::Any).unwrap();
        assert!(std::fs::symlink_metadata(format!("{d}/link")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "via link");
        // binary + huge + lossy
        std::fs::write(format!("{d}/b"), b"\x7fELF\0\0").unwrap();
        assert_eq!(fs.read(&format!("{d}/b")).unwrap().kind, Kind::Binary);
        std::fs::write(format!("{d}/l"), b"caf\xe9").unwrap();
        assert_eq!(fs.read(&format!("{d}/l")).unwrap().kind, Kind::Lossy);
        std::fs::File::create(format!("{d}/big")).unwrap().set_len(2 * 1024 * 1024 * 1024).unwrap();
        let h = fs.read(&format!("{d}/big")).unwrap();
        assert_eq!((h.kind, h.text.as_str(), h.stamp.size), (Kind::Huge, "", 2 * 1024 * 1024 * 1024));
        // read-only: a 0444 file (tests run as a normal user)
        std::fs::write(format!("{d}/ro"), "r").unwrap();
        std::fs::set_permissions(format!("{d}/ro"), std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(fs.read(&format!("{d}/ro")).unwrap().read_only);
        // errors
        assert!(fs.read(&format!("{d}/nope")).is_err());
        assert!(fs.write(&d, b"x", Expect::Any).is_err()); // a folder
        assert!(fs.rename(&f, &format!("{d}/fresh")).is_err()); // exists
        assert!(fs.remove("/").is_err() && fs.remove("").is_err() && fs.remove("rel").is_err());
    }

    #[test]
    fn short_upload_never_replaces_the_file() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().to_string_lossy().into_owned();
        let f = format!("{d}/keep");
        std::fs::write(&f, "ORIGINAL").unwrap();
        // the script expects 10 bytes but the "connection" delivers 3
        let out = LocalSh::default().run(&write_script(&f, 10, Expect::Any), Some(b"NEW")).unwrap();
        assert!(!out.status.success());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "ORIGINAL");
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1, "temp file left behind");
        // and the full count goes through
        let ok = LocalSh::default().run(&write_script(&f, 3, Expect::Any), Some(b"NEW")).unwrap();
        assert!(ok.status.success());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "NEW");
        // RemoteFs reports the failure as an error
        struct Cut;
        impl Runner for Cut {
            fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError> {
                LocalSh::default().run(script, stdin.map(|b| &b[..b.len() / 2]))
            }
        }
        let fs = RemoteFs::with_runner(Cut);
        assert!(fs.write(&f, b"0123456789", Expect::Any).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "NEW");
    }

    #[test]
    fn changed_since_with_root_named_build() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("build");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::write(root.join("src/a.rs"), "a").unwrap();
        std::fs::write(root.join("dist/o.js"), "o").unwrap();
        let fs = RemoteFs::with_runner(LocalSh::default());
        let r = root.to_string_lossy().into_owned();
        let (c, _) = fs.changed_since(&r, Stamp { mtime_ns: 0, size: 0 }).unwrap();
        assert_eq!(c, vec![format!("{r}/"), format!("{r}/src/"), format!("{r}/src/a.rs")]);
        assert!(fs.changed_since(&format!("{r}/missing"), Stamp { mtime_ns: 0, size: 0 }).is_err());
    }

    #[test]
    fn changed_since_follows_symlinked_root() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("real/src")).unwrap();
        std::fs::write(t.path().join("real/src/a.rs"), "a").unwrap();
        std::os::unix::fs::symlink(t.path().join("real"), t.path().join("link")).unwrap();
        let r = t.path().join("link").to_string_lossy().into_owned();
        let fs = RemoteFs::with_runner(LocalSh::default());
        let (c, _) = fs.changed_since(&r, Stamp { mtime_ns: 0, size: 0 }).unwrap();
        assert_eq!(c, vec![format!("{r}/"), format!("{r}/src/"), format!("{r}/src/a.rs")]);
    }

    /// A server whose clock is `behind` seconds behind ours.
    struct Skewed(i64);
    impl Runner for Skewed {
        fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError> {
            let script = script.replace("date +%s.%N", &format!("echo $(( $(date +%s) - {} )).000000000", self.0));
            LocalSh::default().run(&script, stdin)
        }
    }

    #[test]
    fn server_clock_behind_ours_still_reports() {
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        const BEHIND: u64 = 3600;
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let root = r.to_string_lossy().into_owned();
        let server_now = || SystemTime::now() - Duration::from_secs(BEHIND);
        let age = |p: &std::path::Path| std::fs::File::open(p).unwrap().set_modified(server_now()).unwrap();
        std::fs::write(r.join("old.txt"), "o").unwrap();
        let long_ago = server_now() - Duration::from_secs(30);
        std::fs::File::open(r.join("old.txt")).unwrap().set_modified(long_ago).unwrap();
        std::fs::File::open(r).unwrap().set_modified(long_ago).unwrap();
        let fs = RemoteFs::with_runner(Skewed(BEHIND as i64));
        // the first `since` comes from our clock
        let ours = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as i64 - 2_000_000_000;
        let (c, since) = fs.changed_since(&root, Stamp { mtime_ns: ours, size: 0 }).unwrap();
        assert!(c.is_empty(), "{c:?}");
        // the reply moves `since` onto the server's clock…
        assert!(since.mtime_ns < ours - 3_000_000_000_000, "{since:?}");
        // …so a change the server makes now (stamped with its own clock) is seen
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(r.join("new.txt"), "n").unwrap();
        age(&r.join("new.txt"));
        age(r);
        let (c, _) = fs.changed_since(&root, since).unwrap();
        assert_eq!(c, vec![format!("{root}/"), format!("{root}/new.txt")]);
    }

    #[test]
    fn login_shell_noise_is_ignored() {
        struct Noisy;
        impl Runner for Noisy {
            fn run(&self, script: &str, stdin: Option<&[u8]>) -> Result<Output, SshError> {
                let mut o = LocalSh::default().run(script, stdin)?;
                let mut v = b"Welcome!\nSAFYRE-NOT\n".to_vec();
                v.extend(o.stdout);
                o.stdout = v;
                Ok(o)
            }
        }
        let t = tempfile::tempdir().unwrap();
        let d = t.path().to_string_lossy().into_owned();
        std::fs::write(format!("{d}/a"), "hi").unwrap();
        let fs = RemoteFs::with_runner(Noisy);
        assert_eq!(fs.list(&d).unwrap().len(), 1);
        assert_eq!(fs.read(&format!("{d}/a")).unwrap().text, "hi");
        assert_eq!(fs.write(&format!("{d}/b"), b"x", Expect::Missing).unwrap().size, 1);
        assert!(fs.stamp(&format!("{d}/a")).unwrap().is_some());
        // a, b and the folder itself
        assert!(fs.changed_since(&d, Stamp { mtime_ns: 0, size: 0 }).unwrap().0.len() == 3);
    }

    #[test]
    fn binary_is_not_transferred() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().to_string_lossy().into_owned();
        std::fs::write(format!("{d}/b"), b"MZ\0\0 lots of bytes").unwrap();
        let o = LocalSh::default().run(&read_script(&format!("{d}/b")), None).unwrap();
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(text.trim_end().ends_with(" 1"), "{text:?}"); // header says binary, no bytes follow
        let fs = RemoteFs::with_runner(LocalSh::default());
        let l = fs.read(&format!("{d}/b")).unwrap();
        assert_eq!((l.kind, l.text.as_str()), (Kind::Binary, ""));
    }

    #[test]
    fn changed_since_skips_skiplist_remote() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir(r.join("src")).unwrap();
        std::fs::create_dir(r.join("node_modules")).unwrap();
        std::fs::write(r.join("src/a rs"), "a").unwrap();
        std::fs::write(r.join("node_modules/b.js"), "b").unwrap();
        // the returned stamp is 1 s behind the clock, so age the files first
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
        for f in ["src/a rs", "node_modules/b.js", "src", "node_modules", ""] {
            std::fs::File::open(r.join(f)).unwrap().set_modified(old).unwrap();
        }
        let fs = RemoteFs::with_runner(LocalSh::default());
        let root = r.to_string_lossy().into_owned();
        let zero = Stamp { mtime_ns: 0, size: 0 };
        let (c, newest) = fs.changed_since(&root, zero).unwrap();
        assert_eq!(c, vec![format!("{root}/"), format!("{root}/src/"), format!("{root}/src/a rs")]);
        let (c2, _) = fs.changed_since(&root, newest).unwrap();
        assert!(c2.is_empty());
    }

    // ---- gated: SAFYRE_CODE_SSH_TEST=<host alias> ----

    fn gated() -> Option<(Conn, String)> {
        let host = std::env::var("SAFYRE_CODE_SSH_TEST").ok().filter(|h| !h.is_empty())?;
        let conn = Conn::new(&host);
        let out = conn.run("mktemp -d /tmp/safyre-code-test-XXXXXX", None).expect("ssh to the test host");
        let dir = String::from_utf8(out.stdout).unwrap().trim().to_string();
        assert!(dir.starts_with("/tmp/safyre-code-test-"), "{dir:?}");
        Some((conn, dir))
    }

    struct Cleanup(Conn, String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.0.run(&remove_script(&self.1), None);
        }
    }

    #[test]
    fn remote_roundtrip() {
        let Some((conn, d)) = gated() else { return };
        let _c = Cleanup(conn.clone(), d.clone());
        let fs = RemoteFs::new(conn.clone());
        assert!(conn.is_up());
        assert!(fs.list(&d).unwrap().is_empty());
        let st = fs.write(&format!("{d}/a.txt"), b"hello", Expect::Missing).unwrap();
        fs.create_dir(&format!("{d}/sub")).unwrap();
        let l = fs.read(&format!("{d}/a.txt")).unwrap();
        assert_eq!((l.kind, l.text.as_str(), l.stamp, l.read_only), (Kind::Text, "hello", st, false));
        assert_eq!(fs.stamp(&format!("{d}/a.txt")).unwrap(), Some(st));
        assert_eq!(fs.stamp(&format!("{d}/nope")).unwrap(), None);
        let names: Vec<_> = fs.list(&d).unwrap().into_iter().map(|e| (e.name, e.is_dir)).collect();
        assert_eq!(names, vec![("sub".to_string(), true), ("a.txt".to_string(), false)]);
        fs.rename(&format!("{d}/a.txt"), &format!("{d}/sub/b.txt")).unwrap();
        assert!(fs.rename(&format!("{d}/sub/b.txt"), &format!("{d}/sub")).is_err());
        assert_eq!(fs.read(&format!("{d}/sub/b.txt")).unwrap().text, "hello");
        // binary, lossy, huge (sparse), unreadable-file errors
        conn.run(&format!("printf '\\177ELF\\000\\000' > {d}/bin; printf 'caf\\351' > {d}/lat; : > {d}/big; truncate -s 20M {d}/big"), None).unwrap();
        assert_eq!(fs.read(&format!("{d}/bin")).unwrap().kind, Kind::Binary);
        assert_eq!(fs.read(&format!("{d}/lat")).unwrap().kind, Kind::Lossy);
        let h = fs.read(&format!("{d}/big")).unwrap();
        assert_eq!((h.kind, h.stamp.size), (Kind::Huge, 20 * 1024 * 1024));
        let e = fs.read(&format!("{d}/missing")).unwrap_err();
        assert!(matches!(e.downcast_ref::<SshError>(), Some(SshError::Remote(_))), "{e:#}");
        // read-only
        conn.run(&format!("chmod 444 {d}/lat"), None).unwrap();
        assert!(fs.read(&format!("{d}/lat")).unwrap().read_only);
        fs.remove(&format!("{d}/sub")).unwrap();
        assert!(fs.stamp(&format!("{d}/sub/b.txt")).unwrap().is_none());
    }

    #[test]
    fn remote_write_hostile_name() {
        let Some((conn, d)) = gated() else { return };
        let _c = Cleanup(conn.clone(), d.clone());
        let fs = RemoteFs::new(conn.clone());
        for n in HOSTILE.iter().copied().chain(["tab\there", "dq\"x\"", "back\\slash"]) {
            let p = format!("{d}/{n}");
            fs.write(&p, format!("body {n}").as_bytes(), Expect::Missing).unwrap();
            assert_eq!(fs.read(&p).unwrap().text, format!("body {n}"));
            let q = format!("{d}/sub {n}");
            fs.create_dir(&q).unwrap();
            fs.rename(&p, &format!("{q}/{n}")).unwrap();
            assert_eq!(fs.read(&format!("{q}/{n}")).unwrap().text, format!("body {n}"));
        }
        assert_eq!(fs.list(&d).unwrap().len(), HOSTILE.len() + 3);
        let probe = conn.run(&format!("[ -e {} ] && echo yes || echo no", crate::ssh::quote::sh(&format!("{d}/PWNED"))), None).unwrap();
        assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "no");
        let pwn = conn.run("[ -e PWNED ] && echo yes || echo no", None).unwrap();
        assert_eq!(String::from_utf8_lossy(&pwn.stdout).trim(), "no");
    }

    #[test]
    fn remote_write_refuses_a_changed_file() {
        let Some((conn, d)) = gated() else { return };
        let _c = Cleanup(conn.clone(), d.clone());
        let fs = RemoteFs::new(conn.clone());
        let f = format!("{d}/a.txt");
        let st = fs.write(&f, b"base", Expect::Missing).unwrap();
        conn.run(&format!("sleep 0.05; printf 'theirs, longer' > {f}"), None).unwrap();
        let e = fs.write(&f, b"mine", Expect::Stamp(st)).unwrap_err();
        assert!(matches!(e.downcast_ref::<Changed>(), Some(Changed(Some(_)))), "{e:#}");
        assert_eq!(fs.read(&f).unwrap().text, "theirs, longer");
        assert!(fs.write(&f, b"mine", Expect::Missing).is_err());
        let now = fs.stamp(&f).unwrap().unwrap();
        fs.write(&f, b"mine", Expect::Stamp(now)).unwrap();
        assert_eq!(fs.read(&f).unwrap().text, "mine");
        assert!(fs.list(&d).unwrap().iter().all(|e| !e.name.starts_with(".safyre-save-")));
    }

    #[test]
    fn remote_write_keeps_mode() {
        let Some((conn, d)) = gated() else { return };
        let _c = Cleanup(conn.clone(), d.clone());
        let fs = RemoteFs::new(conn.clone());
        let f = format!("{d}/secret");
        conn.run(&format!("echo old > {f}; chmod 640 {f}; ln -s {f} {d}/link"), None).unwrap();
        fs.write(&f, b"new", Expect::Any).unwrap();
        fs.write(&format!("{d}/link"), b"via link", Expect::Any).unwrap();
        let o = conn.run(&format!("stat -c '%a %U:%G' {f}; [ -L {d}/link ] && echo link; cat {f}; echo; ls -A {d}"), None).unwrap();
        let me = conn.run("id -un; id -gn", None).unwrap();
        let me: Vec<_> = String::from_utf8_lossy(&me.stdout).lines().map(String::from).collect();
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        assert_eq!(text, format!("640 {}:{}\nlink\nvia link\nlink\nsecret\n", me[0], me[1]), "{text}");
        // an unwritable file reads as read-only; saving it is a clean failure, file untouched
        conn.run(&format!("chmod 444 {f}; chmod 555 {d}"), None).unwrap();
        assert!(fs.read(&f).unwrap().read_only);
        assert!(fs.write(&f, b"nope", Expect::Any).is_err());
        conn.run(&format!("chmod 755 {d}"), None).unwrap();
        assert_eq!(fs.read(&f).unwrap().text, "via link");
    }

    #[test]
    fn remote_changed_since() {
        let Some((conn, d)) = gated() else { return };
        let _c = Cleanup(conn.clone(), d.clone());
        let fs = RemoteFs::new(conn.clone());
        conn.run(&format!("mkdir -p {d}/src {d}/node_modules {d}/.git"), None).unwrap();
        fs.write(&format!("{d}/src/a b.rs"), b"a", Expect::Missing).unwrap();
        fs.write(&format!("{d}/node_modules/x.js"), b"x", Expect::Missing).unwrap();
        fs.write(&format!("{d}/.git/HEAD"), b"x", Expect::Missing).unwrap();
        // the returned stamp is 1 s behind the clock, so age the files first
        conn.run(&format!("touch -d '30 seconds ago' {d}/src/a\\ b.rs {d}/node_modules/x.js {d}/.git/HEAD {d}/src {d}/node_modules {d}/.git {d}"), None).unwrap();
        let zero = Stamp { mtime_ns: 0, size: 0 };
        let (c, now) = fs.changed_since(&d, zero).unwrap();
        assert_eq!(c, vec![format!("{d}/"), format!("{d}/src/"), format!("{d}/src/a b.rs")]);
        let (c2, now2) = fs.changed_since(&d, now).unwrap();
        assert!(c2.is_empty(), "{c2:?}");
        assert!(now2 >= now);
        conn.run("sleep 0.05", None).unwrap();
        fs.write(&format!("{d}/src/c.rs"), b"c", Expect::Missing).unwrap();
        let (c3, _) = fs.changed_since(&d, now2).unwrap();
        // a new file: its folder's list changed too
        assert_eq!(c3, vec![format!("{d}/src/"), format!("{d}/src/c.rs")]);
    }
}
