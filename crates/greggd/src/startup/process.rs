//! Bounded child-process execution for startup manager probes and commands.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Output};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const MANAGER_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(unix)]
pub(crate) const DIRECT_RESTART_TIMEOUT: Duration = Duration::from_secs(10);
/// Poll interval for bounded child waits. A 10ms sleep keeps manager probes
/// responsive without a timeout thread; wakeups are bounded (~1000 per 10s
/// probe) and probes are infrequent operator commands, so blocking `wait()`
/// with `wait_timeout` is not worth the extra dependency.
pub(crate) const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Upper bound for one captured child pipe (stdout/stderr each). Manager
/// probes (crontab, systemctl) are small; a huge output OOMs discovery, so
/// readers stop after this many bytes.
pub(crate) const MAX_CHILD_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// Grace period for a captured pipe to reach EOF once the child exited.
///
/// A descendant that inherited the pipe can hold it open after the child is
/// gone, so the drain is bounded rather than joined unconditionally: the
/// operator gets a timeout instead of a command that never returns.
const PIPE_DRAIN_GRACE: Duration = Duration::from_secs(1);
/// Grace period for the stdin writer to finish once the child exited.
const STDIN_WRITE_GRACE: Duration = Duration::from_secs(1);

pub(crate) fn run_bounded_command(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> io::Result<Output> {
    run_bounded_command_with_stdin(program, args, timeout, None)
}

/// As [`run_bounded_command`], additionally feeding `stdin_data` to the
/// child's stdin.
///
/// Used by `crontab -`, whose entire input is a rewritten crontab. A child
/// that rejects the content and exits early makes the write fail with EPIPE;
/// that is not returned on its own, because the child's own exit status is the
/// more truthful error. The write error surfaces only when the child *did*
/// succeed, which is exactly the case where something is genuinely wrong.
pub(crate) fn run_bounded_command_with_stdin(
    program: &str,
    args: &[&str],
    timeout: Duration,
    stdin_data: Option<&[u8]>,
) -> io::Result<Output> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if stdin_data.is_some() {
        command.stdin(std::process::Stdio::piped());
    }
    // The deadline is armed before the spawn and before anything that can
    // block: feeding stdin runs on its own thread and a child that never
    // reads its input would otherwise park the caller past the bound.
    let deadline = Instant::now() + timeout;
    let mut child = command.spawn()?;
    // The readers start before the input is fed, so a child that writes before
    // it reads cannot deadlock on a full output pipe.
    let stdout = child.stdout.take().map(read_pipe);
    let stderr = child.stderr.take().map(read_pipe);
    let stdin_result = spawn_stdin_writer(&mut child, stdin_data);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = join_pipe(stdout);
                let _ = join_pipe(stderr);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{program} timed out after {}s", timeout.as_secs()),
                ));
            }
            Ok(None) => thread::sleep(CHILD_POLL_INTERVAL),
            Err(error) => {
                // A failed wait must not bypass the bound: kill and reap the
                // child, then settle its pipe readers before returning the
                // original error.
                let _ = child.kill();
                let _ = child.wait();
                let _ = join_pipe(stdout);
                let _ = join_pipe(stderr);
                return Err(error);
            }
        }
    };
    let output = Output {
        status,
        stdout: join_pipe(stdout)?,
        stderr: join_pipe(stderr)?,
    };
    if output.status.success() {
        if let Some(result) = stdin_result {
            match result.recv_timeout(STDIN_WRITE_GRACE) {
                Ok(Ok(())) => {}
                Ok(Err(error)) => return Err(error),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "child exited before consuming its standard input",
                    ));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("child stdin writer panicked"));
                }
            }
        }
    }
    Ok(output)
}

/// Feed `data` to the child's standard input on a dedicated thread.
///
/// A pipe write blocks once the kernel buffer fills, so a child that never
/// reads its input would park the caller indefinitely. The writer therefore
/// owns the blocking write and reports its outcome over a channel, leaving
/// the caller's deadline in charge of the bound.
fn spawn_stdin_writer(
    child: &mut Child,
    data: Option<&[u8]>,
) -> Option<mpsc::Receiver<io::Result<()>>> {
    let data = data?;
    let payload = data.to_vec();
    let stdin = child.stdin.take();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = match stdin {
            Some(mut stdin) => stdin.write_all(&payload),
            None => Err(io::Error::other("failed to open child stdin")),
        };
        let _ = tx.send(result);
    });
    Some(rx)
}

/// One captured child pipe.
///
/// The reader thread publishes its result over a channel so the caller can
/// bound the wait for EOF instead of joining a thread that a surviving
/// descendant can hold open forever.
struct CapturedPipe {
    result: mpsc::Receiver<io::Result<Vec<u8>>>,
}

fn read_pipe<R: Read + Send + 'static>(reader: R) -> CapturedPipe {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        // Bounded: a runaway child cannot OOM discovery via a huge crontab
        // or manager dump.
        let result = reader
            .take(u64::try_from(MAX_CHILD_OUTPUT_BYTES + 1).unwrap_or(u64::MAX))
            .read_to_end(&mut bytes)
            .map(|_| ())
            .and_then(|()| {
                if bytes.len() > MAX_CHILD_OUTPUT_BYTES {
                    Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "child output exceeds 4 MiB cap",
                    ))
                } else {
                    Ok(bytes)
                }
            });
        let _ = tx.send(result);
    });
    CapturedPipe { result: rx }
}

fn join_pipe(pipe: Option<CapturedPipe>) -> io::Result<Vec<u8>> {
    let Some(pipe) = pipe else {
        return Ok(Vec::new());
    };
    match pipe.result.recv_timeout(PIPE_DRAIN_GRACE) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "child output did not close within the bound",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(io::Error::other("child output reader panicked"))
        }
    }
}
#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    #[cfg(unix)]
    #[test]
    fn bounded_manager_command_captures_stderr_and_kills_on_timeout() {
        let output = run_bounded_command(
            "sh",
            &["-c", "printf stdout; printf denied >&2; exit 7"],
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stdout, b"stdout");
        assert_eq!(output.stderr, b"denied");

        let error = run_bounded_command("sh", &["-c", "sleep 1"], Duration::from_millis(40))
            .expect_err("slow manager command must time out");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    /// `crontab -` takes its whole input on stdin, so it needs the bounded
    /// helper to also feed stdin. Unbounded, a hung cron daemon would hang an
    /// operator command forever -- the exact deviation this helper exists to
    /// prevent.
    #[cfg(unix)]
    #[test]
    fn bounded_command_with_stdin_delivers_input_and_still_bounds_the_child() {
        let output = run_bounded_command_with_stdin(
            "sh",
            &["-c", "cat"],
            Duration::from_secs(2),
            Some(b"crontab body\n"),
        )
        .expect("a well-behaved child must succeed");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"crontab body\n");

        // The stdin variant is bounded exactly like the plain one.
        let error = run_bounded_command_with_stdin(
            "sh",
            &["-c", "cat > /dev/null; sleep 1"],
            Duration::from_millis(40),
            Some(b"x"),
        )
        .expect_err("a slow child must time out even when stdin was written");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    /// A child that never reads its stdin must not be able to outlive the bound.
    ///
    /// The payload is larger than a pipe buffer, so the write blocks until the
    /// child exits. A write performed on the calling thread would park the
    /// operator command forever, which is the deviation this helper exists to
    /// prevent: the deadline has to own the wait, not the write.
    #[cfg(unix)]
    #[test]
    fn a_child_that_never_reads_stdin_cannot_outlive_the_bound() {
        let oversized = vec![b'x'; 512 * 1024];
        let error = run_bounded_command_with_stdin(
            "sh",
            &["-c", "sleep 5"],
            Duration::from_millis(100),
            Some(&oversized),
        )
        .expect_err("a child that never reads stdin must still time out");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    /// A child that never reads its stdin makes the write fail with EPIPE once the
    /// pipe buffer fills. Reporting that as the error would bury the child's
    /// own exit status, which is the more truthful diagnosis.
    ///
    /// The payload is larger than a pipe buffer on purpose: a small write is
    /// absorbed by the kernel buffer before the child can exit, so the test
    /// would pass for the wrong reason. Here the write necessarily blocks and
    /// then meets a reader-less pipe.
    #[cfg(unix)]
    #[test]
    fn a_child_that_exits_early_reports_its_status_not_the_broken_pipe() {
        let oversized = vec![b'x'; 512 * 1024];
        let output = run_bounded_command_with_stdin(
            "sh",
            &["-c", "exit 3"],
            Duration::from_secs(10),
            Some(&oversized),
        )
        .expect("the child's own non-zero exit is a normal result here");
        assert_eq!(output.status.code(), Some(3));
    }
}
