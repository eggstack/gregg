//! Bounded, no-shell execution for the client's allowlisted startup managers.
//! Manager invocations stay user-scoped; see `architecture/gregg-client.md`.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// The maximum a manager call may block.
///
/// A manager that hangs is a manager that has already failed; there is no
/// unbounded wait anywhere in the client's startup path.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// The most a manager call may produce on a single pipe.
///
/// The largest legitimate output is `crontab -l` on a real user's table, which
/// is bounded by the system's crontab spool limit and routinely runs to tens of
/// kilobytes — so this is deliberately far above anything a `systemctl`,
/// `launchctl` or `schtasks` query prints. It exists so a runaway manager cannot
/// exhaust memory; exceeding it is reported, never silently truncated, because a
/// truncated crontab read would be rewritten into a shorter crontab.
const MAX_MANAGER_OUTPUT_BYTES: usize = 1024 * 1024;

/// How long a finished manager call waits for its stdin writer to finish.
///
/// The manager has already exited by then, so the writer is only waiting on a
/// pipe that will never be read again. The wait is bounded so a descendant
/// that inherited the write end cannot keep the caller waiting.
const STDIN_WRITE_SETTLE: Duration = Duration::from_secs(2);

/// What a bounded manager call produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerOutput {
    /// The manager's standard output — the content, e.g. a `crontab -l` table.
    ///
    /// This is only *lossless* when [`ManagerOutput::lossless`] is true; a lossy
    /// value carries U+FFFD substitutions and must never be written back out.
    pub stdout: String,
    /// The manager's standard error — diagnostics only, never file content.
    pub stderr: String,
    /// The exit status code, if the process ran.
    pub code: Option<i32>,
    /// Whether `stdout` and `stderr` are the manager's bytes verbatim.
    ///
    /// False when the bytes were not valid UTF-8, or when either pipe exceeded
    /// `MAX_MANAGER_OUTPUT_BYTES`. Callers that rewrite a file from this output
    /// must fail closed instead of proceeding on a mangled read.
    pub lossless: bool,
}

impl ManagerOutput {
    /// Whether the manager reported success.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.code == Some(0)
    }

    /// Both streams combined for an error diagnostic; never content to rewrite.
    ///
    /// A warning on stderr must never become part of a crontab table, so content
    /// callers read [`ManagerOutput::stdout`] and only diagnostics use this.
    #[must_use]
    pub fn diagnostics(&self) -> String {
        if self.stdout.is_empty() {
            self.stderr.clone()
        } else if self.stderr.is_empty() {
            self.stdout.clone()
        } else {
            format!("{}\n{}", self.stdout, self.stderr)
        }
    }

    /// Build from the two drained pipes, preserving each stream separately.
    fn from_streams(
        out: &[u8],
        err: &[u8],
        code: Option<i32>,
        out_clipped: bool,
        err_clipped: bool,
    ) -> Self {
        Self {
            stdout: String::from_utf8_lossy(out).into_owned(),
            stderr: String::from_utf8_lossy(err).into_owned(),
            code,
            lossless: is_lossless(out, err, out_clipped, err_clipped),
        }
    }
}

/// Run one manager command, bounded, with no shell, reporting why it did not run.
///
/// Only the binaries on this allowlist may be run. That is a deliberate
/// narrowing rather than a convenience: the caller supplies no binary name from
/// configuration or environment, so there is no path by which a crafted config
/// value chooses what gets executed.
pub fn run_bounded_detailed(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<ManagerOutput, ManagerCallError> {
    if !ALLOWED.contains(&program) {
        return Err(ManagerCallError::Unavailable);
    }
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| ManagerCallError::Unavailable)?;

    // Drain both pipes *while the child runs*. A pipe holds only a bounded
    // buffer (about 64 KiB on Linux), so a child that writes more than that
    // blocks in `write(2)` and never exits — reading only after `try_wait`
    // reports completion would deadlock every large output (notably
    // `crontab -l` on a real user's table) into the timeout kill below, which is
    // indistinguishable from "the manager produced nothing".
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    // Poll rather than block on `wait`: a manager that ignores its arguments
    // would otherwise hang the whole TUI, and there is no portable timeout-wait
    // in std.
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let (out, out_clipped) = settle(stdout);
                let (err, err_clipped) = settle(stderr);
                return Ok(ManagerOutput::from_streams(
                    &out,
                    &err,
                    status.code(),
                    out_clipped,
                    err_clipped,
                ));
            }
            Ok(None) => {}
            Err(_) => return Err(ManagerCallError::Unavailable),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ManagerCallError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Run one manager command, bounded, with no shell.
///
/// The option form collapses "could not start" and "timed out" into `None`;
/// callers that must report a removal failure use [`run_bounded_detailed`].
pub fn run_bounded(program: &str, args: &[&str], timeout: Duration) -> Option<ManagerOutput> {
    run_bounded_detailed(program, args, timeout).ok()
}

/// Why a bounded manager call did not produce a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagerCallError {
    /// The manager is not on the allowlist, or its binary could not start.
    Unavailable,
    /// The manager did not finish within the bound and was killed.
    TimedOut,
}
/// What a bounded manager call that was fed a body produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerWriteOutput {
    /// What the manager produced, for diagnostics.
    pub output: ManagerOutput,
    /// Whether the whole body reached the manager.
    ///
    /// A manager that exits successfully without consuming its input would
    /// otherwise report success for a table that was never installed, so this
    /// is checked separately from the exit status.
    pub body_delivered: bool,
}

/// Run one allowlisted manager command with a body on its standard input.
///
/// Same allowlist, same bound, and the same no-shell rule as
/// [`run_bounded`]; the difference is that the child is fed a body. The body
/// is written on its own thread, because a child that never reads stdin
/// blocks the write once the pipe buffer fills and that must not be able to
/// outlive the caller's deadline. A write that fails is reported, never
/// discarded.
pub fn run_bounded_with_stdin(
    program: &str,
    args: &[&str],
    input: &[u8],
    timeout: Duration,
) -> Result<ManagerWriteOutput, ManagerCallError> {
    if !ALLOWED.contains(&program) {
        return Err(ManagerCallError::Unavailable);
    }
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| ManagerCallError::Unavailable)?;

    // Drain both pipes while the child runs, exactly as run_bounded does.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    // Feed the body from its own thread. Dropping the handle when the thread
    // ends closes the pipe, so the manager sees EOF and stops reading.
    let payload = input.to_vec();
    let mut stdin = child.stdin.take();
    let (write_tx, write_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Write as _;
        let result = match stdin.as_mut() {
            Some(stdin) => stdin.write_all(&payload),
            None => Err(std::io::Error::other("child stdin was not piped")),
        };
        let _ = write_tx.send(result);
    });

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let (out, out_clipped) = settle(stdout);
                let (err, err_clipped) = settle(stderr);
                // The writer normally finished before the manager exited. If it
                // has not, the manager left without consuming its input.
                let body_delivered = match write_rx.recv_timeout(STDIN_WRITE_SETTLE) {
                    Ok(result) => result.is_ok(),
                    Err(_) => false,
                };
                return Ok(ManagerWriteOutput {
                    output: ManagerOutput::from_streams(
                        &out,
                        &err,
                        status.code(),
                        out_clipped,
                        err_clipped,
                    ),
                    body_delivered,
                });
            }
            Ok(None) => {}
            Err(_) => return Err(ManagerCallError::Unavailable),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ManagerCallError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The bounded call with this module's default timeout, feeding a body.
pub fn run_with_stdin(
    program: &str,
    args: &[&str],
    input: &[u8],
) -> Result<ManagerWriteOutput, ManagerCallError> {
    run_bounded_with_stdin(program, args, input, DEFAULT_TIMEOUT)
}

/// A detached reader draining one pipe into a bounded buffer.
struct Drain {
    bytes: std::sync::mpsc::Receiver<Vec<u8>>,
}

/// Spawn a reader thread that keeps a pipe drained until it reaches EOF.
///
/// The thread stops reading one byte past [`MAX_MANAGER_OUTPUT_BYTES`] so an
/// oversized body is *detected* without ever being fully buffered.
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> Option<Drain> {
    pipe.map(|pipe| {
        let (sender, bytes) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            // Read one byte past the cap: enough to prove the limit was crossed,
            // never enough to buffer an unbounded body.
            let _ = pipe
                .take(u64::try_from(MAX_MANAGER_OUTPUT_BYTES).unwrap_or(u64::MAX) + 1)
                .read_to_end(&mut buffer);
            let _ = sender.send(buffer);
        });
        Drain { bytes }
    })
}

/// How long a completed manager call waits for its readers to finish.
const OUTPUT_SETTLE_TIMEOUT: Duration = Duration::from_millis(250);

/// Collect one drained pipe, reporting whether the cap discarded bytes.
fn settle(drain: Option<Drain>) -> (Vec<u8>, bool) {
    settle_with(drain, OUTPUT_SETTLE_TIMEOUT)
}

/// Bounded settle: an inherited writer can keep a pipe open after the direct
/// child exits, and waiting on it must not hang the caller forever.
fn settle_with(drain: Option<Drain>, timeout: Duration) -> (Vec<u8>, bool) {
    match drain {
        Some(Drain { bytes }) => match bytes.recv_timeout(timeout) {
            Ok(buffer) => {
                let clipped = buffer.len() > MAX_MANAGER_OUTPUT_BYTES;
                (buffer, clipped)
            }
            Err(_) => (Vec::new(), true),
        },
        None => (Vec::new(), false),
    }
}

/// The complete set of external programs the client daemon's startup path may
/// execute.
///
/// `systemctl`, `launchctl`, `crontab`, and `schtasks` are the user-scoped
/// startup managers, and `id -u` supplies the launchd user-domain number.
/// `sudo` is absent, and nothing here can install a system service:
/// `systemctl` is only ever called with `--user`.
const ALLOWED: &[&str] = &["systemctl", "launchctl", "crontab", "schtasks", "id"];

/// Whether a program is on the startup allowlist.
#[must_use]
pub fn is_allowed(program: &str) -> bool {
    ALLOWED.contains(&program)
}

/// The bounded call with this module's default timeout.
pub fn run(program: &str, args: &[&str]) -> Option<ManagerOutput> {
    run_bounded(program, args, DEFAULT_TIMEOUT)
}

/// Whether a captured body may be written back verbatim.
///
/// A rewrite-from-read caller — `crontab -` replacing a whole table — must fail
/// closed on anything but the manager's exact bytes: invalid UTF-8 would be
/// rewritten with U+FFFD substitutions, and a clipped body would be rewritten
/// shorter than the file it came from.
fn is_lossless(out: &[u8], err: &[u8], out_clipped: bool, err_clipped: bool) -> bool {
    !out_clipped
        && !err_clipped
        && std::str::from_utf8(out).is_ok()
        && std::str::from_utf8(err).is_ok()
}

/// Read a file, treating absence as `None` and every other error as an error.
pub fn read_artifact(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Comfortably past any pipe buffer (Linux's default is 64 KiB). A child
    /// writing this much to an undrained pipe blocks in `write(2)` and never
    /// exits, which is precisely the `crontab -l` hang this module must not have.
    #[cfg(unix)]
    const OVERFILL_BYTES: usize = 512 * 1024;

    /// The regression this guards: a pipe is drained *while the writer runs*.
    ///
    /// Before the fix the reader only ran after the child exited, so a body
    /// larger than the pipe buffer could never be collected at all — the child
    /// blocked forever and the call was killed at the timeout, returning `None`,
    /// which the crontab path then read as "you have no crontab".
    #[cfg(unix)]
    #[test]
    fn drain_consumes_a_body_far_past_the_pipe_buffer_while_it_is_written() {
        use std::io::Write as _;
        use std::os::unix::net::UnixStream;

        let (mut writer, reader) = UnixStream::pair().expect("socket pair");
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let writer_thread = std::thread::spawn(move || {
            let chunk = vec![b'x'; 16 * 1024];
            for _ in 0..OVERFILL_BYTES / chunk.len() {
                writer.write_all(&chunk).expect("write to socket");
            }
            let _ = done_tx.send(());
        });

        let (bytes, clipped) = settle(drain(Some(reader)));

        // Bounded, so a regression fails the test instead of hanging CI.
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("writer finished only because the pipe was being drained");
        writer_thread.join().expect("writer thread");

        assert!(!clipped, "a body under the cap must not report clipping");
        assert_eq!(bytes.len(), OVERFILL_BYTES, "every byte must be collected");
        assert_eq!(bytes, vec![b'x'; OVERFILL_BYTES]);
    }

    /// A body the manager never reads is reported as *not* delivered.
    ///
    /// The old path wrote the body and discarded the write error, so a
    /// `crontab -` that exited without consuming its input reported success
    /// for a table that was never installed.
    #[cfg(unix)]
    #[test]
    fn a_body_the_manager_never_reads_is_reported_as_not_delivered() {
        // `id` is on the allowlist, never reads its standard input, and exits
        // immediately — so the body cannot land.
        let body = vec![b'x'; OVERFILL_BYTES];
        let Ok(result) = run_bounded_with_stdin("id", &[], &body, Duration::from_secs(10)) else {
            // `id` is absent on this host; the allowlist rejection below still
            // applies.
            return;
        };
        assert!(
            !result.body_delivered,
            "a manager that never read the body must not be reported as having received it"
        );
    }

    /// Nothing outside the allowlist runs, and no shell is involved.
    #[test]
    fn a_program_outside_the_allowlist_is_refused() {
        assert_eq!(
            run_bounded_with_stdin("sh", &["-c", "cat"], b"body", Duration::from_secs(1)),
            Err(ManagerCallError::Unavailable)
        );
    }

    #[test]
    fn lossless_requires_valid_utf8_and_no_clipping() {
        assert!(is_lossless(b"", b"", false, false), "empty is lossless");
        assert!(is_lossless(b"0 0\n* * * * *\n", b"", false, false));
        assert!(
            !is_lossless(b"\xff\xfe", b"", false, false),
            "invalid UTF-8 must not be reported lossless"
        );
        assert!(
            !is_lossless(b"ok", b"", true, false),
            "a clipped stdout must not be reported lossless"
        );
        assert!(
            !is_lossless(b"ok", b"", false, true),
            "a clipped stderr must not be reported lossless"
        );
    }

    #[test]
    fn settle_is_bounded_when_a_writer_holds_the_pipe_open() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let started = Instant::now();
        let (bytes, clipped) =
            settle_with(Some(Drain { bytes: receiver }), Duration::from_millis(25));
        assert_eq!(bytes, [] as [u8; 0]);
        assert!(clipped, "an unsettled pipe must be reported lossy");
        assert!(started.elapsed() >= Duration::from_millis(20));
        drop(sender);
    }

    #[test]
    fn settling_an_absent_pipe_is_not_treated_as_clipped() {
        let (bytes, clipped) = settle(None);
        assert_eq!(bytes, [] as [u8; 0]);
        assert!(!clipped);
    }

    #[test]
    fn only_the_allowlist_may_run() {
        assert!(run_bounded("sh", &["-c", "echo hi"], Duration::from_secs(1)).is_none());
        assert!(is_allowed("crontab"));
        assert!(!is_allowed("sudo"));
    }
}
