//! Per-config lazy activation and restart for the client daemon. A short-lived
//! OS lock serializes probe/spawn/readiness; only confirmed absence permits a
//! spawn, and foreign or unidentified peers are left untouched.
//! Lifecycle rules are in `architecture/gregg-client.md`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::clientd::daemon::{self, AttachError, Attachment};
use crate::clientd::identity::ClientDaemonIdentity;
use crate::clientd::ipc::TransportError;
use crate::config::lock::FileLockGuard;
use crate::config::{ConfigError, ConfigStore};

/// How long the launch lock may be waited for.
///
/// A competing launcher's critical section is a dial, a spawn, and a bounded
/// readiness wait, so this is generous on purpose: failing to get the lock
/// means giving up on a daemon that is probably starting right now, which is a
/// worse outcome than waiting.
const LAUNCH_LOCK_TIMEOUT: Duration = Duration::from_secs(20);

/// How long to wait for a freshly spawned daemon to answer a handshake.
///
/// The daemon binds its endpoint before publishing anything, so a successful
/// attach means the whole engine loop is up. This is generous because a cold
/// start also loads and validates the configuration.
const READY_TIMEOUT: Duration = Duration::from_secs(15);

/// How often readiness is re-probed.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// How long the spawned daemon may be given to exit after being told to stop,
/// before it is replaced.
const ROTATE_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// The config-specific launch-lock path.
///
/// Deliberately distinct from the config mutation lock so that a `gregg add`
/// running at the same moment as a TUI launch does not make one wait on the
/// other. It is derived from the same config identity as the endpoint, so two
/// configs can never contend and two configs can never share a daemon.
#[must_use]
pub fn launch_lock_path(identity: &ClientDaemonIdentity) -> PathBuf {
    #[cfg(windows)]
    {
        // The endpoint candidates are named-pipe names under `\\.\pipe\`,
        // which is not a filesystem path a lock file can live in. Use the
        // per-user temp directory with the config identity in the file name.
        std::env::temp_dir().join(format!("gregg-client-{}.launch.lock", identity.id()))
    }
    #[cfg(not(windows))]
    {
        // The first endpoint candidate is either the config-adjacent socket or
        // the fixed `/tmp` fallback, so the lock always sits beside the
        // endpoint this daemon will actually use.
        let primary = identity.candidates().first().cloned().unwrap_or_default();
        primary.with_extension("launch.lock")
    }
}

/// Fallback launch-lock path under the fixed `/tmp` directory.
///
/// Mirrors the endpoint fallback: a config beside an unwritable or non-directory
/// location can still host a client daemon in fixed `/tmp`, so its launch lock
/// must live where that daemon's endpoint does. Windows uses one per-user
/// temp-dir lock path already, so there is no second location.
#[cfg(unix)]
fn fallback_launch_lock_path(identity: &ClientDaemonIdentity) -> Option<PathBuf> {
    identity
        .fallback()
        .map(|endpoint| endpoint.with_extension("launch.lock"))
}

/// Why a client daemon could not be ensured.
#[derive(Debug, thiserror::Error)]
pub enum EnsureError {
    /// Something is on the endpoint that is not a daemon this binary owns,
    /// and nothing may be spawned over it.
    #[error("{0}")]
    ForeignPeer(String),
    /// A positively identified, owned daemon for this config speaks a local
    /// protocol this binary will not replace automatically.
    #[error(
        "the client daemon for this config is newer than this gregg (local protocol {daemon} vs {frontend}); upgrade gregg, or run `gregg daemon stop` to replace it",
        daemon = .daemon,
        frontend = .frontend
    )]
    IncompatibleOwned {
        /// Local protocol version the running daemon speaks.
        daemon: u16,
        /// Local protocol version this frontend speaks.
        frontend: u16,
    },
    /// The daemon could not be started.
    #[error("could not start the client daemon: {0}")]
    Spawn(String),
    /// The daemon was started but never became ready.
    #[error("the client daemon did not become ready within {seconds}s; run `gregg daemon run` to see why")]
    NotReady {
        /// How long readiness was waited for.
        seconds: u64,
    },
    /// The launch lock could not be taken.
    #[error(transparent)]
    Lock(#[from] ConfigError),
    /// The endpoint could not be reached at all, for a reason that is not
    /// plain absence.
    #[error("{0}")]
    Transport(#[from] AttachError),
    /// Explicit helper unavailable.
    #[error("{0}")]
    Executable(String),
}

/// Which executable a frontend launches as the client daemon.
///
/// # Why this exists
///
/// The client daemon is the `gregg` binary. A frontend that *is* `gregg` can
/// therefore use its own image: [`DaemonExecutable::Current`] resolves to
/// `current_exe()` and is the TUI's behavior.
///
/// A frontend that is **not** `gregg` — a separately named desktop GUI — must
/// not do that. Spawning itself with `daemon run` produces a process that
/// exits immediately, a readiness wait that times out, and a diagnostic that
/// blames the daemon for a mistake the launcher made. Such a frontend names
/// the Gregg client explicitly with [`DaemonExecutable::Path`].
///
/// # What is *not* here
///
/// No process-name matching, no PID file, no `PATH` search. The executable is
/// always an explicit path, and it is always the exact path that gets spawned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonExecutable {
    /// The calling frontend's own executable.
    ///
    /// Correct only for a frontend that *is* a Gregg client — that is, the
    /// `gregg` TUI. A separately named frontend must not use this.
    Current,
    /// An explicit path to a Gregg client executable.
    ///
    /// The path is resolved to an absolute path before it is used, so it is
    /// never subject to a `PATH` lookup that could select a different binary.
    Path(PathBuf),
}

impl DaemonExecutable {
    /// The path this selection names, if it names one.
    ///
    /// `None` for [`DaemonExecutable::Current`], whose path depends on the
    /// running process and is therefore resolved by
    /// [`resolve_daemon_executable`] instead.
    #[must_use]
    pub fn explicit_path(&self) -> Option<&Path> {
        match self {
            Self::Current => None,
            Self::Path(path) => Some(path.as_path()),
        }
    }
}

/// How long a self-identifying executable probe may take.
///
/// The probe runs `<exe> version`, which is a trivial local command. The
/// budget is generous because a cold, slow disk can make even that slow, and
/// tight because the answer is needed before a launch is authorized.
const IDENTITY_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// The name the client binary reports for itself.
///
/// `gregg version` prints exactly this, followed by a space and the workspace
/// version. A path that answers with anything else is not a Gregg client, and
/// launching it as `daemon run` would fail in a way that has nothing to do
/// with the daemon.
const CLIENT_IDENTITY_PREFIX: &str = "gregg ";

/// Attach to the client daemon for this config, starting one if needed.
///
/// This is the whole of the "operationally invisible" promise: bare
/// `gregg` must work, and it must never leave two daemons for one config or
/// overwrite a peer it does not own.
pub async fn ensure_running(store: &ConfigStore) -> Result<Attachment, EnsureError> {
    ensure_running_with_executable(store, &DaemonExecutable::Current).await
}

/// Attach using an explicit frontend helper if launch is necessary.
pub async fn ensure_running_with_executable(
    store: &ConfigStore,
    executable: &DaemonExecutable,
) -> Result<Attachment, EnsureError> {
    let identity = ClientDaemonIdentity::for_path(store.path());
    let version = env!("CARGO_PKG_VERSION");

    // First, a **side-effect-free** probe. It may only answer "attach" or
    // "take the lock"; it never stops anything, because this point is outside
    // the launch lock and a stop is at least as destructive as the spawn the
    // lock exists to serialize.
    match probe(&identity, version).await? {
        Probe::Ready(attachment) => return Ok(*attachment),
        Probe::Absent | Probe::Replaceable => {}
    }

    // Absent, or an older owned daemon that may need replacing. Exactly one
    // process may cross this point per config.
    //
    // The lock wait is a blocking sleep loop, so it runs on a blocking thread.
    // Calling it inline would be a real bug, not a style choice: the TUI runs
    // on a current-thread runtime, so a launcher waiting on the lock would
    // starve the very tasks that make the winner's daemon reach readiness.
    let lock = acquire_launch_lock(&identity).await?;

    // Re-probe under the lock. This is the TOCTOU window: the process that lost
    // the race finds the winner's daemon here and does nothing at all.
    //
    // The *classification* is redone too, not just the probe. Someone else may
    // have bound a foreign service onto the endpoint while this process waited
    // for the lock, and re-probing alone would classify that as "still absent"
    // and spawn over it — which is exactly the outcome the classification above
    // exists to prevent.
    let executable = match executable {
        DaemonExecutable::Current => current_executable(),
        DaemonExecutable::Path(_) => resolve_daemon_executable(executable),
    };
    match probe(&identity, version).await? {
        Probe::Ready(attachment) => {
            drop(lock);
            return Ok(*attachment);
        }
        // The destructive branch lives here, under the lock, on a
        // classification this process just made. Rotating on the stale
        // classification from the unlocked probe above would let a launcher
        // that waited on the lock kill the current daemon the winner had
        // already installed.
        Probe::Replaceable => {
            executable
                .as_ref()
                .map_err(|error| EnsureError::Executable(error.to_string()))?;
            rotate(&identity, version).await?;
        }
        Probe::Absent => {}
    }
    // Both remaining outcomes need a fresh daemon: an absent endpoint and an
    // older owned daemon that was just stopped. Spawn and confirm readiness
    // while the lock is still held, then release it before handing back the
    // attachment so a slow consumer never blocks another launch.
    spawn_daemon_at(&executable?, store.path())?;
    let ready = wait_ready(&identity, version, READY_TIMEOUT).await;
    drop(lock);
    ready
}

/// What one attach attempt resolved to, with no side effects.
enum Probe {
    /// Our daemon answered; attach to this.
    ///
    /// Boxed because an `Attachment` owns the connection's buffers and stream,
    /// which makes it far larger than the other two variants carry.
    Ready(Box<Attachment>),
    /// Nothing is there; a launch is authorized.
    Absent,
    /// Our daemon answered at an older protocol. It may be replaced, but only
    /// by the caller, and only while holding the launch lock.
    Replaceable,
}

/// One side-effect-free attach attempt.
///
/// `Ok(Ready)` means attach. `Ok(Absent)` means the endpoint is genuinely
/// absent and a launch is authorized. `Ok(Replaceable)` means this config's own
/// older daemon is running and the caller may stop it — but only after
/// re-classifying under the launch lock. `Err` means something is there that
/// this binary must not touch, with the reason already classified.
///
/// This never stops a daemon: a probe that could mutate would make the
/// unlocked call in [`ensure_running`] an unsynchronized kill, and two
/// launchers racing on an older owned daemon would have one of them tear down
/// the healthy current daemon the other had just installed.
async fn probe(identity: &ClientDaemonIdentity, version: &str) -> Result<Probe, EnsureError> {
    match daemon::attach(identity, version).await {
        Ok(attachment) => Ok(Probe::Ready(Box::new(attachment))),
        Err(error) => match classify(&error) {
            Classification::Absent => Ok(Probe::Absent),
            Classification::Rotate => Ok(Probe::Replaceable),
            Classification::Foreign => Err(EnsureError::ForeignPeer(error.to_string())),
            // A bounded connect wait that timed out (a busy named pipe that
            // never rotated) is a transport failure: it is neither plain
            // absence, which would authorize a competing spawn, nor proof that
            // the endpoint belongs to a foreign peer.
            Classification::Transport => Err(EnsureError::Transport(error)),
            Classification::Incompatible => Err(EnsureError::IncompatibleOwned {
                daemon: match &error {
                    AttachError::VersionMismatch { daemon, .. } => *daemon,
                    _ => 0,
                },
                frontend: crate::clientd::protocol::PROTOCOL_VERSION,
            }),
        },
    }
}

/// Take the config-specific launch lock without blocking the runtime.
///
/// The OS-level wait is a poll loop, so it belongs on a blocking thread. The
/// guard is `Send`, so it comes back across cleanly and is released when it
/// drops — which is what keeps the lock scoped to the
/// probe/rotate/spawn/readiness window and never to the daemon's lifetime.
/// Every destructive step is inside that window: [`probe`] is side-effect-free,
/// so nothing is stopped or spawned outside it.
///
/// # Errors
///
/// Returns [`EnsureError::Lock`] if the lock cannot be taken within
/// [`LAUNCH_LOCK_TIMEOUT`].
async fn acquire_launch_lock(
    identity: &ClientDaemonIdentity,
) -> Result<FileLockGuard, EnsureError> {
    let primary = launch_lock_path(identity);
    match try_acquire_launch_lock(&primary).await? {
        Ok(guard) => Ok(guard),
        Err(primary_error) => {
            // Only an I/O failure to create/open the primary lock falls back.
            // A timeout means another launcher is contending for this exact
            // lock; switching to a second path would split the serialization.
            #[cfg(unix)]
            if matches!(&primary_error, ConfigError::Io { .. }) {
                if let Some(fallback) = fallback_launch_lock_path(identity) {
                    if fallback != primary {
                        return try_acquire_launch_lock(&fallback)
                            .await?
                            .map_err(EnsureError::from);
                    }
                }
            }
            Err(EnsureError::from(primary_error))
        }
    }
}

async fn try_acquire_launch_lock(
    path: &std::path::Path,
) -> Result<Result<FileLockGuard, ConfigError>, EnsureError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || FileLockGuard::acquire(&path, LAUNCH_LOCK_TIMEOUT))
        .await
        .map_err(|error| {
            EnsureError::Spawn(format!("the launch lock task did not complete: {error}"))
        })
}

/// What an attach attempt told us about the endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Classification {
    /// Nothing is there; a launch is authorized.
    Absent,
    /// Our daemon, wrong protocol; it can be replaced.
    Rotate,
    /// Something answered that is not our daemon for this config.
    Foreign,
    /// The connect itself timed out (every transport instance stayed busy).
    ///
    /// Distinct from [`Self::Foreign`]: nothing identified itself, so the
    /// endpoint is reported as a transport failure rather than an owned or
    /// foreign peer, and no spawn is authorized over it.
    Transport,
    /// Our daemon for this config, but it cannot be reconciled from here.
    Incompatible,
}

fn classify(error: &AttachError) -> Classification {
    // Plain absence has exactly two shapes: the socket file is not there, or
    // it is there and nobody is listening. Only those authorize a spawn.
    if error.is_absent() {
        return Classification::Absent;
    }
    match error {
        // A connect that spent its bounded wait on a busy endpoint is a
        // transport failure, not a foreign peer: nothing answered, and the
        // endpoint may well be this config's own daemon mid-rotation.
        AttachError::Transport(TransportError::Io(io_error))
            if io_error.kind() == std::io::ErrorKind::TimedOut =>
        {
            Classification::Transport
        }
        // A mismatch frame is identity-verified by `daemon::attach` (the
        // payload names this config's daemon) before it reaches here, so the
        // peer is positively identified as this config's daemon. Replacing it
        // is possible, but a daemon **newer** than this frontend is somebody's
        // current binary and is reported with guidance instead of killed.
        AttachError::VersionMismatch { daemon, .. } => {
            if *daemon > crate::clientd::protocol::PROTOCOL_VERSION {
                Classification::Incompatible
            } else {
                Classification::Rotate
            }
        }
        // A refusal, a peer that hung up without identifying itself, a connect
        // that failed for any reason other than "nothing there", or an endpoint
        // somebody already holds. None of it is absence: spawning over a peer
        // that answered is how you end up with two daemons and no idea which
        // one the TUI is showing.
        AttachError::Transport(
            TransportError::Io(_)
            | TransportError::Disconnected
            | TransportError::WouldBlock
            | TransportError::Decode(_)
            | TransportError::Protocol(_)
            | TransportError::ConfigMismatch { .. }
            | TransportError::VersionMismatch { .. },
        )
        | AttachError::Refused(_)
        | AttachError::Disconnected
        | AttachError::HandshakeTimeout => Classification::Foreign,
    }
}

/// Stop a positively identified, incompatible daemon and relaunch it.
///
/// # Safety of the kill
///
/// `daemon::stop` only completes after a successful handshake against a peer
/// that reported *this* config's identity, and only then sends the stop
/// request. A peer that refuses, disconnects, or reports a different identity
/// is left strictly alone. That is the whole ownership check: there is no
/// name matching, no PID scanning, and no signal sent to an unverified
/// process.
async fn rotate(identity: &ClientDaemonIdentity, version: &str) -> Result<(), EnsureError> {
    let endpoint = daemon::stop_with_endpoint(identity, version)
        .await
        .map_err(EnsureError::Transport)?;
    wait_gone(&endpoint, ROTATE_STOP_TIMEOUT).await;
    Ok(())
}

/// Wait, bounded, for the endpoint that answered the stop to stop being
/// served.
///
/// Only that returned endpoint is probed: an alternate candidate can hold a
/// stale socket file left by an older crashed daemon, and scanning every
/// candidate would wait out the whole timeout for a daemon that is already
/// gone.
///
/// [`crate::clientd::ipc::endpoint_is_live`] rather than `Path::exists()`: a
/// Windows named pipe is never a filesystem entry, so a plain existence check
/// answers "no" for a daemon that is still running and this would return on its
/// first iteration, handing the caller a daemon that has not finished
/// unwinding. That is the same hazard the helper's own documentation calls out.
async fn wait_gone(endpoint: &Path, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !crate::clientd::ipc::endpoint_is_live(endpoint) {
            return;
        }
        tokio::time::sleep(READY_POLL_INTERVAL).await;
    }
}

/// Re-probe until the daemon answers a handshake, bounded.
async fn wait_ready(
    identity: &ClientDaemonIdentity,
    version: &str,
    timeout: Duration,
) -> Result<Attachment, EnsureError> {
    let deadline = std::time::Instant::now() + timeout;
    let mut last: Option<AttachError> = None;
    while std::time::Instant::now() < deadline {
        match daemon::attach(identity, version).await {
            Ok(attachment) => return Ok(attachment),
            Err(error) => {
                // A peer that identifies itself but refuses is a real answer;
                // keep waiting for it to finish starting rather than reporting
                // absence as a startup failure.
                last = Some(error);
            }
        }
        tokio::time::sleep(READY_POLL_INTERVAL).await;
    }
    match last {
        Some(AttachError::Transport(_)) | None => Err(EnsureError::NotReady {
            seconds: timeout.as_secs(),
        }),
        Some(other) => Err(EnsureError::Transport(other)),
    }
}

/// Spawn the exact current executable as a detached `gregg daemon run`.
///
/// Detached, and with every standard stream null: the daemon outlives this
/// process, so it must not hold a terminal, and it must not inherit a pipe
/// that would keep a parent waiting. It is never given a controlling terminal
/// or process group.
///
/// The exact executable is used rather than a name from `PATH`, so a stale or
/// shadowing `gregg` earlier in the path can never become the daemon this
/// frontend then attaches to.
fn current_executable() -> Result<PathBuf, EnsureError> {
    std::env::current_exe()
        .map_err(|error| EnsureError::Spawn(format!("could not locate this executable: {error}")))
}

fn spawn_daemon_at(
    executable: &std::path::Path,
    config_path: &std::path::Path,
) -> Result<(), EnsureError> {
    let mut command = std::process::Command::new(executable);
    command
        .arg("--config")
        .arg(config_path)
        .arg("daemon")
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A new process group detaches the daemon from this process's
        // terminal, so a `Ctrl-C` that ends the TUI does not also end the
        // daemon. `setsid` is deliberately *not* used: a new process group is
        // enough to stop the terminal signal from propagating, and it needs no
        // `unsafe`.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }

    command
        .spawn()
        // The child is intentionally not waited on and not stored: it is
        // reparented and keeps running for the operator's session, which is
        // the whole point of a background client daemon.
        .map(|_child| ())
        .map_err(|error| EnsureError::Spawn(error.to_string()))
}

fn resolve_daemon_executable(executable: &DaemonExecutable) -> Result<PathBuf, EnsureError> {
    let path = match executable {
        DaemonExecutable::Current => std::env::current_exe().map_err(|error| {
            EnsureError::Executable(format!("could not locate this executable: {error}"))
        })?,
        DaemonExecutable::Path(path) => path.clone(),
    };

    let absolute = std::path::absolute(&path).map_err(|error| {
        EnsureError::Executable(format!(
            "the client daemon executable {} is not a usable path: {error}",
            path.display()
        ))
    })?;

    let metadata = std::fs::metadata(&absolute).map_err(|error| {
        EnsureError::Executable(format!(
            "the client daemon executable {} cannot be used: {error}",
            absolute.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(EnsureError::Executable(format!(
            "the client daemon executable {} is not a file",
            absolute.display()
        )));
    }
    if !is_executable_file(&absolute, &metadata) {
        return Err(EnsureError::Executable(format!(
            "the client daemon executable {} is not executable",
            absolute.display()
        )));
    }

    // Refuse to launch ourselves. `DaemonExecutable::Current` is exempt: that
    // variant *is* the frontend's own image, and for the `gregg` TUI that is
    // exactly the right binary to launch.
    if matches!(executable, DaemonExecutable::Path(_)) {
        if let Ok(current) = std::env::current_exe() {
            if same_file(&absolute, &current) {
                return Err(EnsureError::Executable(format!(
                    "{} is this frontend, not a Gregg client; a separately named \
                     frontend must point at the `gregg` executable",
                    absolute.display()
                )));
            }
        }
    }

    Ok(absolute)
}

/// Whether a file can be executed.
///
/// Unix answers from the mode bits. Windows has no execute bit, so the
/// **name** carries the meaning there, and the name is a property of the
/// path rather than of the metadata — which is why this takes both.
///
/// The Windows rule is the one Windows itself applies when it is handed a
/// path to run:
///
/// - a path with **no** extension is runnable, because Windows appends
///   `.exe` to a name that carries none (`C:\tools\gregg` runs
///   `C:\tools\gregg.exe`);
/// - a path **with** an extension is runnable only when that extension is
///   one Windows runs, so a `.txt` file is not a program.
///
/// The earlier version of this function asked the *metadata* for its
/// extensions, which does not exist: `Metadata` has no extension, only
/// `Path` does. The branch was therefore never compiled on the machine that
/// wrote it, and it broke the whole Windows build of the crate.
fn is_executable_file(path: &Path, metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = path;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        match path.extension() {
            None => true,
            Some(extension) => {
                extension.eq_ignore_ascii_case("exe")
                    || extension.eq_ignore_ascii_case("com")
                    || extension.eq_ignore_ascii_case("cmd")
                    || extension.eq_ignore_ascii_case("bat")
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, metadata);
        true
    }
}

/// Whether two paths name the same file.
///
/// Canonicalization is what makes this more than a string comparison: a
/// symlink, a relative spelling, or a `..` segment all reach the same file
/// without looking alike. A path that cannot be canonicalized is compared
/// lexically, so an unresolvable path is never reported as "the same file"
/// just because it could not be checked.
fn same_file(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// Ask an executable to identify itself, and require it to be a Gregg client.
///
/// This is the "positive identity check" that lets an operator point a
/// separately named frontend at an arbitrary executable. Without it, a wrong
/// path would be spawned as `daemon run`, fail, and be reported as a daemon
/// that would not start — a diagnostic about the wrong thing.
///
/// The probe is `gregg version`, which prints `gregg <version>` and needs no
/// configuration and no network. The returned string is the identity the
/// executable reported, so a caller can record which build it found.
///
/// # Errors
///
/// Returns [`EnsureError::Executable`] when the executable is missing, cannot
/// be run, does not answer in time, or answers with something other than a
/// Gregg client identity.
pub fn verify_gregg_client_executable(executable: &Path) -> Result<String, EnsureError> {
    verify_gregg_client_executable_with_timeout(executable, IDENTITY_PROBE_TIMEOUT)
}

/// [`verify_gregg_client_executable`] with an explicit deadline.
///
/// The deadline is a parameter so the "never answers" case can be exercised
/// without spending the production budget in a test.
fn verify_gregg_client_executable_with_timeout(
    executable: &Path,
    timeout: Duration,
) -> Result<String, EnsureError> {
    let absolute = std::path::absolute(executable).map_err(|error| {
        EnsureError::Executable(format!(
            "the client daemon executable {} is not a usable path: {error}",
            executable.display()
        ))
    })?;

    let mut child = std::process::Command::new(&absolute)
        .arg("version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            EnsureError::Executable(format!(
                "could not run {} version: {error}",
                absolute.display()
            ))
        })?;

    // Drain stdout on its own thread and hand the result back through a
    // channel. Two reasons, and both are real: a child that writes more than
    // the pipe buffer would otherwise block forever and never exit, and the
    // answer has to be in hand the moment the child does exit. The channel also
    // keeps the wait bounded: a descendant that inherited the pipe's write end
    // can hold it open long after the child exits, and joining the drain thread
    // would wait for that descendant instead of for the probe's deadline.
    let stdout = child.stdout.take().map(|mut pipe| {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buffer);
            let _ = sender.send(buffer);
        });
        receiver
    });

    // The probe is bounded. An executable that never exits must not hang the
    // launcher, and it must not leave an orphan behind either: the child is
    // killed and reaped on the deadline.
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                // The child was spawned, so an unobservable status must not
                // leave it running or unreaped.
                let _ = child.kill();
                let _ = child.wait();
                return Err(EnsureError::Executable(format!(
                    "could not run {} version: {error}",
                    absolute.display()
                )));
            }
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(EnsureError::Executable(format!(
                "{} version did not answer within {} ms",
                absolute.display(),
                timeout.as_millis()
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    // The drain thread only finishes at EOF. A descendant holding stdout open
    // never produces that EOF, so wait for the buffered answer only until the
    // probe's shared deadline instead of joining the thread; the descendant is
    // deliberately not waited for.
    let answer = match stdout {
        Some(receiver) => match receiver
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        {
            Ok(buffer) => buffer,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err(EnsureError::Executable(format!(
                    "{} version did not answer within {} ms",
                    absolute.display(),
                    timeout.as_millis()
                )));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Vec::new(),
        },
        None => Vec::new(),
    };
    let answer = String::from_utf8_lossy(&answer);
    let answer = answer.trim();

    if !status.success() {
        return Err(EnsureError::Executable(format!(
            "{} version exited with {status}; it is not a usable Gregg client",
            absolute.display()
        )));
    }

    if !answer.starts_with(CLIENT_IDENTITY_PREFIX) {
        return Err(EnsureError::Executable(format!(
            "{} did not identify itself as a Gregg client (it answered {:?})",
            absolute.display(),
            answer
        )));
    }
    Ok(answer.to_owned())
}

/// Find an installer-owned Gregg client next to a frontend executable.
///
/// A bundled or installed desktop frontend sits beside the `gregg` client it
/// is meant to launch, so the adjacent file is the natural default: it is
/// owned by the same installation, so it needs no identity probe and no
/// operator configuration.
///
/// Returns `None` when there is no such file, which is not an error — the
/// caller decides what to do about it.
#[must_use]
pub fn adjacent_daemon_executable(frontend_exe: &Path) -> Option<PathBuf> {
    let directory = frontend_exe.parent()?;
    // The order is platform-specific because the two names are not
    // interchangeable. On Windows the runnable file is `gregg.exe`; a bare
    // `gregg` is only *found* by Windows because it appends `.exe` to a name
    // that carries no extension, so when both files exist the one that can
    // actually be run is the one that must win.
    #[cfg(windows)]
    let names = ["gregg.exe", "gregg"];
    #[cfg(not(windows))]
    let names = ["gregg", "gregg.exe"];
    for name in names {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Restart the client daemon for this config.
///
/// Stops only a positively identified, owned matching daemon, then starts a
/// fresh one with the current executable. A daemon that was not running is
/// simply started, which is the useful half of the behavior for a manager that
/// wants to guarantee liveness.
pub async fn restart(store: &ConfigStore) -> Result<(), EnsureError> {
    let executable = current_executable()?;
    restart_with_executable(store, &executable).await
}

/// Restart the client daemon using an exact executable path.
///
/// Used by `gregg update`: this process is the old image and the binary on
/// disk is the new one, so relaunching through `current_exe` can start the old
/// image again on platforms where it still resolves to the running file.
/// Stopping an existing daemon and starting the replacement both happen under
/// the launch lock.
pub async fn restart_with_executable(
    store: &ConfigStore,
    executable: &std::path::Path,
) -> Result<(), EnsureError> {
    let quiesced = quiesce_for_update(store).await?;
    quiesced.relaunch(store, executable).await
}

/// A client daemon quiesced for an update, holding the launch lock across
/// the stop -> replace -> relaunch window.
///
/// [`UpdateQuiesce::stopped_running`] records whether a daemon was actually
/// running when the lock was taken, so an update leaves a stopped daemon
/// stopped instead of resurrecting it. Dropping the guard without calling
/// [`UpdateQuiesce::relaunch`] releases the lock and leaves any stopped daemon
/// stopped, which is the honest state when the replacement itself fails.
pub struct UpdateQuiesce {
    lock: FileLockGuard,
    identity: ClientDaemonIdentity,
    version: &'static str,
    stopped_running: bool,
}

/// Stop the identified client daemon for `store`'s config before replacing the
/// executable, and hold the launch lock until the new image is relaunched.
///
/// The stop belongs *inside* the launch lock, and the decision to stop is
/// re-made from it. An unlocked `status` can observe a daemon that a
/// concurrent `ensure_running` has just spawned and is still waiting to become
/// ready; stopping that one kills a healthy launch the operator never asked to
/// interrupt, and the waiter's readiness then fails for a reason that has
/// nothing to do with its own state. Taking the lock first is what makes this
/// window exclusive with the one `ensure_running` holds — and holding it across
/// the executable replacement keeps a concurrent launcher from starting the old
/// image in between.
///
/// The returned [`UpdateQuiesce`] records whether a daemon was actually
/// running when the lock was taken, so the caller can leave a stopped daemon
/// stopped instead of resurrecting it.
pub async fn quiesce_for_update(store: &ConfigStore) -> Result<UpdateQuiesce, EnsureError> {
    let identity = ClientDaemonIdentity::for_path(store.path());
    let version = env!("CARGO_PKG_VERSION");

    let lock = acquire_launch_lock(&identity).await?;
    let stopped_running = daemon::status(&identity).await?.running;
    if stopped_running {
        let endpoint = daemon::stop_with_endpoint(&identity, version)
            .await
            .map_err(EnsureError::Transport)?;
        wait_gone(&endpoint, ROTATE_STOP_TIMEOUT).await;
    }
    Ok(UpdateQuiesce {
        lock,
        identity,
        version,
        stopped_running,
    })
}

impl UpdateQuiesce {
    /// Whether a daemon was running when the launch lock was taken and was
    /// stopped by [`quiesce_for_update`].
    ///
    /// Because the answer comes from the status read performed inside the
    /// lock, it reflects a daemon started or stopped while the caller was
    /// preparing the replacement.
    #[must_use]
    pub fn stopped_running(&self) -> bool {
        self.stopped_running
    }

    /// Spawn the replacement daemon from `executable`, confirm readiness, and
    /// release the launch lock.
    ///
    /// Spawn and readiness are one outcome on purpose: a child that dies at
    /// startup — a config validation violation, an endpoint it could not claim —
    /// has to be reported, not swallowed. `gregg update` turns this `Ok(())`
    /// into `DaemonLifecycle::Relaunched`, so a discarded `NotReady` would claim
    /// a relaunch with nothing listening. A daemon that outlived `wait_gone` is
    /// not a reason to skip the spawn either: `bind` refuses an endpoint it
    /// cannot claim, so the collision surfaces as a real error instead of as a
    /// silent success.
    pub async fn relaunch(
        self,
        store: &ConfigStore,
        executable: &std::path::Path,
    ) -> Result<(), EnsureError> {
        let Self {
            lock,
            identity,
            version,
            ..
        } = self;
        let ready =
            spawn_and_confirm_at(executable, store.path(), &identity, version, READY_TIMEOUT).await;
        drop(lock);
        ready
    }
}

/// Start a fresh daemon and confirm it is actually serving.
///
/// The two steps are one outcome on purpose: a spawn that never becomes ready
/// is a failed launch, and the caller must be able to tell that apart from a
/// successful one. `ready_timeout` is a parameter so the wait can be exercised
/// without spending the production budget.
#[cfg(all(test, unix))]
async fn spawn_and_confirm(
    config_path: &std::path::Path,
    identity: &ClientDaemonIdentity,
    version: &str,
    ready_timeout: Duration,
) -> Result<(), EnsureError> {
    let executable = current_executable()?;
    spawn_and_confirm_at(&executable, config_path, identity, version, ready_timeout).await
}

async fn spawn_and_confirm_at(
    executable: &std::path::Path,
    config_path: &std::path::Path,
    identity: &ClientDaemonIdentity,
    version: &str,
    ready_timeout: Duration,
) -> Result<(), EnsureError> {
    spawn_daemon_at(executable, config_path)?;
    wait_ready(identity, version, ready_timeout)
        .await
        .map(|_| ())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::clientd::daemon::run_daemon;
    use crate::clientd::identity::ClientDaemonIdentity;
    use crate::clientd::ipc;
    use crate::clientd::protocol::FrontendFrame;
    use crate::config::Config;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "gregg-launch-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("temp dir");
            Self(path)
        }

        fn config_path(&self) -> PathBuf {
            self.0.join("gregg.toml")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn store_for(dir: &TempDir) -> ConfigStore {
        let config = Config {
            refresh_seconds: 1,
            ..Config::default()
        };
        let store = ConfigStore::new(dir.config_path());
        store.write(&config).expect("writes config");
        store
    }

    // ── The launch lock ───────────────────────────────────────────────

    #[test]
    fn the_launch_lock_is_distinct_per_config_and_from_the_config_lock() {
        let first = ClientDaemonIdentity::for_path(Path::new("/home/ann/a/gregg.toml"));
        let second = ClientDaemonIdentity::for_path(Path::new("/home/ann/b/gregg.toml"));
        assert_ne!(
            launch_lock_path(&first),
            launch_lock_path(&second),
            "two configs must never contend for one launch lock"
        );
        // Deliberately not the config mutation lock: an ordinary `gregg add`
        // must not make a TUI launch wait, or vice versa.
        let store = ConfigStore::new(PathBuf::from("/home/ann/a/gregg.toml"));
        assert_ne!(launch_lock_path(&first), store.lock_path());
    }

    #[cfg(windows)]
    #[test]
    fn launch_lock_path_is_a_filesystem_path_not_a_named_pipe() {
        let identity = ClientDaemonIdentity::for_path(Path::new(r"C:\data\gregg.toml"));
        let path = launch_lock_path(&identity);
        assert!(
            !path.to_string_lossy().starts_with(r"\\.\pipe\"),
            "launch lock must not live in the named-pipe namespace: {}",
            path.display()
        );
        assert_eq!(path.parent(), Some(std::env::temp_dir().as_path()));
        assert!(path
            .file_name()
            .expect("lock file name")
            .to_string_lossy()
            .contains(identity.id()));
    }

    #[test]
    fn a_held_launch_lock_blocks_a_second_acquirer_and_is_released_on_drop() {
        let dir = TempDir::new("launch-lock");
        let identity = ClientDaemonIdentity::for_path(&dir.config_path());
        let path = launch_lock_path(&identity);
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("creates parent");

        let held = FileLockGuard::acquire(&path, Duration::from_millis(50)).expect("first acquire");
        assert_eq!(held.path(), path);

        // A second acquire in the same process cannot take an exclusive
        // advisory lock, which is exactly the contention the launch lock exists
        // to serialize.
        let contended = FileLockGuard::acquire(&path, Duration::from_millis(50));
        assert!(
            contended.is_err(),
            "a held launch lock must make a second launcher wait and then give up"
        );

        drop(held);
        // Releasing must make it immediately available again, so a crashed
        // launcher cannot wedge the next one.
        FileLockGuard::acquire(&path, Duration::from_millis(500)).expect("acquire after release");
    }

    #[cfg(unix)]
    #[test]
    fn an_unwritable_config_directory_falls_back_to_the_fixed_tmp_launch_lock() {
        let dir = TempDir::new("lockfb");
        // The config's parent is a regular file, so the primary lock beside it
        // cannot be created. The endpoint already has a temp fallback for this
        // layout; the launch lock must live at the matching fallback too, or a
        // daemon whose socket is in temp could not be serialized at all.
        let blocker = dir.0.join("b");
        std::fs::write(&blocker, b"not a directory").expect("writes blocker");
        let identity = ClientDaemonIdentity::for_path(&blocker.join("gregg.toml"));
        let primary = launch_lock_path(&identity);
        let fallback = fallback_launch_lock_path(&identity).expect("fallback lock path");
        assert_ne!(primary, fallback);
        assert_eq!(
            fallback.parent(),
            Some(Path::new("/tmp")),
            "the fallback launch lock must be independent of TMPDIR"
        );

        let guard = runtime()
            .block_on(acquire_launch_lock(&identity))
            .expect("fallback lock acquires when the config directory is unusable");
        assert_eq!(guard.path(), fallback);
        drop(guard);
        let _ = std::fs::remove_file(&fallback);
    }

    #[test]
    fn the_launch_lock_file_alone_never_implies_a_running_daemon() {
        // The lock file is never unlinked, so nothing may treat its presence as
        // a signal. Only the OS lock counts, and only a completed handshake
        // proves a daemon exists.
        let dir = TempDir::new("stale-lock");
        let identity = ClientDaemonIdentity::for_path(&dir.config_path());
        let path = launch_lock_path(&identity);
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("creates parent");
        std::fs::write(&path, b"").expect("writes a bare lock file");

        assert!(path.exists(), "the stale file is still there");
        let status = runtime()
            .block_on(crate::clientd::daemon::status(&identity))
            .expect("status answers");
        assert!(
            !status.running,
            "a leftover lock file must not be read as a running daemon"
        );
    }

    // ── Classification: only absence authorizes a spawn ───────────────

    #[test]
    fn only_plain_absence_is_classified_absent() {
        let io = AttachError::Transport(TransportError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file",
        )));
        assert_eq!(classify(&io), Classification::Absent);

        // A socket that is present but unlistening is the other half of plain
        // absence.
        let refused = AttachError::Transport(TransportError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "connection refused",
        )));
        assert_eq!(classify(&refused), Classification::Absent);

        // Everything else means something is there, and nothing may be spawned
        // over it.
        for present in [
            AttachError::Transport(TransportError::Protocol("garbage".to_owned())),
            AttachError::Transport(TransportError::Decode(Box::new(
                crate::clientd::protocol::DecodeError::TooLarge { len: 99, max: 8 },
            ))),
            AttachError::Transport(TransportError::ConfigMismatch {
                actual: "other".to_owned(),
                expected: "ours".to_owned(),
            }),
            AttachError::Refused("not gregg".to_owned()),
            AttachError::Disconnected,
            AttachError::HandshakeTimeout,
        ] {
            assert_eq!(
                classify(&present),
                Classification::Foreign,
                "{present:?} must not authorize a competing daemon"
            );
        }
    }

    /// A connect that failed for a reason other than "nothing there" is not
    /// absence, no matter how much it looks like it from the outside.
    ///
    /// Treating *any* `Io` as absent spawned a daemon on top of fd exhaustion
    /// (`EMFILE`/`ENFILE`) or a socket the TUI may not open (`EACCES`); the
    /// spawn then failed readiness for 15s and left behind a daemon nobody
    /// asked for.
    #[test]
    fn a_connect_failure_that_is_not_absence_does_not_authorize_a_spawn() {
        for kind in [
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::ConnectionAborted,
            std::io::ErrorKind::AddrInUse,
            std::io::ErrorKind::AlreadyExists,
            std::io::ErrorKind::TimedOut,
        ] {
            let error = AttachError::Transport(TransportError::Io(std::io::Error::new(
                kind,
                "not an absence",
            )));
            assert_ne!(
                classify(&error),
                Classification::Absent,
                "{kind:?} must not authorize a spawn"
            );
        }
    }

    /// A bounded wait that timed out while every transport instance was busy
    /// is a transport failure, not a foreign peer and not absence.
    #[test]
    fn a_timed_out_connect_is_a_transport_failure_not_a_foreign_peer() {
        let timed_out = AttachError::Transport(TransportError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "every pipe instance stayed busy",
        )));
        assert_eq!(classify(&timed_out), Classification::Transport);
        assert_ne!(classify(&timed_out), Classification::Foreign);
        assert_ne!(classify(&timed_out), Classification::Absent);
    }

    #[test]
    fn an_older_owned_daemon_rotates_but_a_newer_one_is_left_alone() {
        // A daemon older than this frontend is stale by definition.
        let older = AttachError::VersionMismatch {
            daemon: crate::clientd::protocol::PROTOCOL_VERSION - 1,
            frontend: crate::clientd::protocol::PROTOCOL_VERSION,
        };
        assert_eq!(classify(&older), Classification::Rotate);

        // A daemon newer than this frontend may be serving a newer window
        // elsewhere. Killing it would downgrade that session because this one
        // window is old, so it is reported instead.
        let newer = AttachError::VersionMismatch {
            daemon: crate::clientd::protocol::PROTOCOL_VERSION + 1,
            frontend: crate::clientd::protocol::PROTOCOL_VERSION,
        };
        assert_eq!(classify(&newer), Classification::Incompatible);
    }

    // ── End to end ────────────────────────────────────────────────────

    /// A spawn that never becomes ready is a failed launch, not a success.
    ///
    /// `restart` used to write `let _ = wait_ready(..)`, so a child that exited
    /// at startup — which `run_daemon` does on any config validation violation,
    /// because it begins with `store.load_or_default()?` — still returned `Ok`.
    /// `gregg update` maps that `Ok` to `DaemonLifecycle::Relaunched`, i.e. it
    /// claimed a successful relaunch with nothing listening.
    ///
    /// The spawned executable here is this test binary, which rejects the
    /// `daemon run` arguments and exits, so it stands in for a daemon that dies
    /// immediately. The wait budget is injected rather than the production one.
    #[test]
    fn a_spawn_that_never_becomes_ready_is_not_a_successful_restart() {
        let dir = TempDir::new("notready");
        let store = store_for(&dir);
        let identity = ClientDaemonIdentity::for_path(store.path());

        let outcome = runtime().block_on(spawn_and_confirm(
            store.path(),
            &identity,
            "test",
            Duration::from_millis(200),
        ));

        assert!(
            matches!(outcome, Err(EnsureError::NotReady { .. })),
            "a launch that never served must report NotReady, got {outcome:?}"
        );
    }

    /// Restart takes the launch lock *before* it decides to stop anything.
    ///
    /// The stop used to happen outside the lock, so a `restart` could observe a
    /// daemon that a concurrent `ensure_running` had just spawned and was still
    /// waiting on, and kill it — turning that launch's readiness wait into a
    /// failure that had nothing to do with its own state.
    #[test]
    fn restart_holds_the_launch_lock_across_its_destructive_window() {
        let dir = TempDir::new("restart-lock");
        let store = Arc::new(store_for(&dir));
        let identity = ClientDaemonIdentity::for_path(store.path());

        runtime().block_on(async {
            // Stand in for the in-flight `ensure_running`: hold the same lock
            // a real launcher holds across its probe/spawn/readiness window,
            // and publish a daemon that is serving while it is held.
            let holder = acquire_launch_lock(&identity)
                .await
                .expect("takes the lock");
            let cancel = CancellationToken::new();
            let daemon_task = tokio::spawn(run_daemon(
                ConfigStore::new(store.path().to_path_buf()),
                identity.clone(),
                cancel.clone(),
            ));
            for _ in 0..400 {
                if crate::clientd::daemon::status(&identity)
                    .await
                    .is_ok_and(|status| status.running)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            // `restart` runs concurrently and must not get past the lock while
            // the window is held. A short budget is enough to prove the
            // ordering; it would be far too short to stop and replace a daemon.
            let contender = tokio::spawn({
                let store = Arc::clone(&store);
                async move { restart(&store).await }
            });
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(
                !contender.is_finished(),
                "restart must not complete its destructive window while the launch lock is held"
            );
            assert!(
                crate::clientd::daemon::status(&identity)
                    .await
                    .is_ok_and(|status| status.running),
                "the daemon inside the launch window must survive a concurrent restart"
            );

            // Release the window; the daemon is ours to stop.
            cancel.cancel();
            drop(holder);
            let _ = tokio::time::timeout(Duration::from_secs(10), contender).await;
            let _ = tokio::time::timeout(Duration::from_secs(10), daemon_task).await;
        });
    }

    #[test]
    fn quiescing_without_a_running_daemon_reports_nothing_stopped() {
        let dir = TempDir::new("quiesce-stopped");
        let store = store_for(&dir);
        let identity = ClientDaemonIdentity::for_path(store.path());

        runtime().block_on(async {
            let quiesced = quiesce_for_update(&store)
                .await
                .expect("quiesce succeeds with no daemon");
            assert!(
                !quiesced.stopped_running(),
                "a stopped daemon must be reported as not running at quiesce time"
            );
            assert!(
                !crate::clientd::daemon::status(&identity)
                    .await
                    .expect("status")
                    .running
            );
            drop(quiesced);
        });
    }

    #[test]
    fn quiescing_a_running_daemon_reports_it_stopped() {
        let dir = TempDir::new("quiesce-running");
        let store = store_for(&dir);
        let identity = ClientDaemonIdentity::for_path(store.path());

        runtime().block_on(async {
            let cancel = CancellationToken::new();
            let daemon_task = tokio::spawn(run_daemon(
                ConfigStore::new(store.path().to_path_buf()),
                identity.clone(),
                cancel.clone(),
            ));
            let mut ready = false;
            for _ in 0..400 {
                if crate::clientd::daemon::status(&identity)
                    .await
                    .is_ok_and(|status| status.running)
                {
                    ready = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(ready, "daemon never became ready");

            let quiesced = quiesce_for_update(&store)
                .await
                .expect("quiesce stops the running daemon");
            assert!(
                quiesced.stopped_running(),
                "a daemon running at quiesce time must be reported stopped"
            );
            assert!(
                !crate::clientd::daemon::status(&identity)
                    .await
                    .expect("status")
                    .running,
                "the stopped daemon must be gone before replacement"
            );
            drop(quiesced);

            cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(10), daemon_task).await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn quiescing_a_running_daemon_ignores_a_stale_alternate_candidate() {
        struct RemoveFile(PathBuf);
        impl Drop for RemoveFile {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let dir = TempDir::new("quiesce-stale-candidate");
        let store = store_for(&dir);
        let identity = ClientDaemonIdentity::for_path(store.path());

        runtime().block_on(async {
            let cancel = CancellationToken::new();
            let daemon_task = tokio::spawn(run_daemon(
                ConfigStore::new(store.path().to_path_buf()),
                identity.clone(),
                cancel.clone(),
            ));
            let mut ready = false;
            for _ in 0..400 {
                if crate::clientd::daemon::status(&identity)
                    .await
                    .is_ok_and(|status| status.running)
                {
                    ready = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(ready, "daemon never became ready");

            let candidates = identity.candidates();
            assert!(
                candidates.len() >= 2,
                "expected a primary and fallback candidate: {candidates:?}"
            );
            let answered = candidates[0].clone();
            let stale_candidate = candidates[1].clone();
            assert!(
                crate::clientd::ipc::endpoint_is_live(&answered),
                "the daemon must bind the primary candidate in this test"
            );
            let _ = std::fs::remove_file(&stale_candidate);
            let stale = std::os::unix::net::UnixListener::bind(&stale_candidate)
                .expect("binds a stale alternate socket");
            drop(stale);
            let _cleanup = RemoveFile(stale_candidate.clone());

            let started = std::time::Instant::now();
            let quiesced = quiesce_for_update(&store)
                .await
                .expect("a stale alternate candidate must not fail quiesce");
            let elapsed = started.elapsed();
            assert!(
                quiesced.stopped_running(),
                "a daemon running at quiesce time must be reported stopped"
            );
            assert!(
                elapsed < Duration::from_secs(2),
                "quiesce must not wait out ROTATE_STOP_TIMEOUT for a stale candidate: {elapsed:?}"
            );
            assert!(!crate::clientd::ipc::endpoint_is_live(&answered));
            assert!(
                crate::clientd::ipc::endpoint_is_live(&stale_candidate),
                "the stale socket is not the stopped daemon's to remove"
            );
            drop(quiesced);

            cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(10), daemon_task).await;
        });
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    /// Two concurrent `ensure_running` calls, both racing to start a daemon.
    ///
    /// Exactly one may spawn. The OS lock serializes the decision; the test
    /// checks one daemon serves both callers, not which caller wins.
    #[test]
    fn two_concurrent_launches_produce_exactly_one_daemon() {
        let dir = TempDir::new("race");
        let store = Arc::new(store_for(&dir));
        let endpoint = ClientDaemonIdentity::for_path(store.path())
            .candidates()
            .first()
            .cloned()
            .expect("has a candidate");

        // Stand in for the spawned daemon: the real `spawn_daemon` would launch
        // this binary again, which a unit test cannot wait for. What matters
        // here is the coordination around it, so the winner starts a daemon
        // task directly at the same endpoint a real launch would use.
        runtime().block_on(async {
            let endpoint = endpoint.clone();
            let winner_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let started_daemon: Arc<std::sync::Mutex<Option<CancellationToken>>> =
                Arc::new(std::sync::Mutex::new(None));

            let mut tasks = Vec::new();
            for _ in 0..2 {
                let store = Arc::clone(&store);
                let barrier = Arc::clone(&barrier);
                let winners = Arc::clone(&winner_count);
                let endpoint = endpoint.clone();
                let started = Arc::clone(&started_daemon);
                tasks.push(tokio::spawn(async move {
                    let identity = ClientDaemonIdentity::for_path(store.path());
                    barrier.wait().await;
                    // Replicate `ensure_running`'s critical section: probe,
                    // take the lock, re-probe, then start.
                    let Ok(lock) = acquire_launch_lock(&identity).await else {
                        return;
                    };
                    if crate::clientd::daemon::attach(&identity, "test")
                        .await
                        .is_ok()
                    {
                        drop(lock);
                        return;
                    }
                    winners.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let cancel = CancellationToken::new();
                    // The daemon is deliberately left running after this task
                    // returns: the loser must still find it there, which is the
                    // whole point of the re-probe. The test stops it at the end.
                    tokio::spawn(run_daemon(
                        ConfigStore::new(store.path().to_path_buf()),
                        identity,
                        cancel.clone(),
                    ));
                    // Hold the lock until the daemon is actually serving, which
                    // is what the real readiness wait does.
                    for _ in 0..400 {
                        if endpoint.exists() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    drop(lock);
                    *started.lock().expect("unpoisoned") = Some(cancel);
                }));
            }
            for task in tasks {
                task.await.expect("launcher task did not panic");
            }
            assert_eq!(
                winner_count.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "exactly one launcher may cross the spawn decision"
            );
            // The guard is released before the daemon is cancelled, so the
            // temporary never outlives the statement.
            let started = started_daemon.lock().expect("unpoisoned").take();
            if let Some(cancel) = started {
                cancel.cancel();
            }
        });
    }

    #[test]
    fn a_daemon_started_for_one_config_is_invisible_to_another() {
        runtime().block_on(async {
            let first = TempDir::new("cross-a");
            let second = TempDir::new("cross-b");
            let store_a = ConfigStore::new(first.config_path());
            let store_b = ConfigStore::new(second.config_path());
            store_for(&first);
            store_for(&second);

            let identity_a = ClientDaemonIdentity::for_path(store_a.path());
            let identity_b = ClientDaemonIdentity::for_path(store_b.path());

            let cancel = CancellationToken::new();
            let handle = tokio::spawn(run_daemon(
                ConfigStore::new(first.config_path()),
                identity_a.clone(),
                cancel.clone(),
            ));
            {
                for _ in 0..200 {
                    if identity_a
                        .candidates()
                        .iter()
                        .any(|p| crate::clientd::ipc::endpoint_is_live(p))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }

                // Config A is served.
                let status_a = crate::clientd::daemon::status(&identity_a)
                    .await
                    .expect("status a");
                assert!(status_a.running);

                // Config B's `stop` must not reach config A's daemon.
                let stop_b = crate::clientd::daemon::stop(&identity_b, "test").await;
                assert!(
                    stop_b.is_err(),
                    "stopping a config with no daemon must not succeed by stopping a neighbour"
                );
                let status_a = crate::clientd::daemon::status(&identity_a)
                    .await
                    .expect("status a");
                assert!(status_a.running, "config A's daemon must be untouched");
            }
            cancel.cancel();
            let _ = handle.await;
        });
    }

    #[test]
    fn a_foreign_peer_on_the_endpoint_blocks_a_launch_instead_of_being_overwritten() {
        let dir = TempDir::new("foreign");
        let store = store_for(&dir);
        let identity = ClientDaemonIdentity::for_path(store.path());
        let candidates = identity.candidates();
        let endpoint = candidates[0].clone();

        // One runtime for the whole test: the squatter has to stay alive for
        // the duration of the attempt, and a task spawned on a runtime that is
        // then dropped would vanish before it could answer.
        runtime().block_on(async move {
            // Something that is not a Gregg client daemon binds the endpoint
            // and refuses every handshake, the way an unrelated service
            // occupying the name would.
            let mut squatter = ipc::bind(std::slice::from_ref(&endpoint)).expect("squatter binds");
            let squatter_task = tokio::spawn(async move {
                let Ok(mut connection) = squatter.accept().await else {
                    return;
                };
                let mut buffer = [0_u8; 4096];
                for _ in 0..200 {
                    if connection
                        .try_read_request()
                        .is_ok_and(|frame| frame.is_some())
                    {
                        break;
                    }
                    if let Ok(count) = connection.read_available(&mut buffer) {
                        let _ = connection.push_bytes(&buffer[..count]);
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let _ = connection.write_frame(&FrontendFrame::ProtocolError {
                    message: "this endpoint is not a Gregg client daemon".to_owned(),
                });
                // Hold the endpoint open so the refusal cannot be mistaken for
                // "nothing is there".
                tokio::time::sleep(Duration::from_secs(20)).await;
            });

            let started = std::time::Instant::now();
            let Err(error) = ensure_running(&store).await else {
                panic!("ensure_running must not launch over a peer it does not own");
            };
            assert!(
                matches!(error, EnsureError::ForeignPeer(_)),
                "unexpected classification: {error:?}"
            );
            // It must also fail *fast*: a refusal is an answer, not a condition
            // to wait out a readiness timeout.
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "a refused launch took {:?}; it should be reported immediately",
                started.elapsed()
            );

            // The foreign peer still owns the endpoint: nothing unlinked it and
            // nothing replaced it.
            assert!(
                endpoint.exists(),
                "a refused launch must leave the foreign endpoint untouched"
            );
            squatter_task.abort();
        });
    }

    /// Rotation stops an owned older-protocol daemon through the mismatch
    /// reconnect instead of failing at the handshake.
    #[test]
    fn rotation_stops_an_owned_older_protocol_daemon_end_to_end() {
        let dir = TempDir::new("rotate-mismatch");
        let store = store_for(&dir);
        let identity = ClientDaemonIdentity::for_path(store.path());
        runtime().block_on(async {
            let mock = crate::clientd::daemon::test_support::MockOldDaemon::spawn(
                &identity,
                crate::clientd::protocol::PROTOCOL_VERSION - 1,
                identity.id().to_owned(),
            );
            let endpoint = mock.endpoint.clone();
            rotate(&identity, "test")
                .await
                .expect("rotation must stop the owned older-protocol daemon");
            let (shutdowns, _) = mock.finish().await;
            assert_eq!(shutdowns, 1, "the daemon received one Shutdown");
            assert!(
                !ipc::endpoint_is_live(&endpoint),
                "the rotated endpoint must be gone before the launcher spawns"
            );
        });
    }

    // ── Executable identity probe ─────────────────────────────────────

    /// A normal wrapper answer still arrives through the channel.
    #[test]
    fn an_executable_probe_reads_the_identity_answer() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("probe-ok");
        let script = dir.0.join("version.sh");
        std::fs::write(&script, "#!/bin/sh\nprintf 'gregg 1.2.3\\n'\n").expect("writes wrapper");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("makes wrapper executable");

        let answer = verify_gregg_client_executable_with_timeout(&script, Duration::from_secs(2))
            .expect("the wrapper identifies itself");
        assert_eq!(answer, "gregg 1.2.3");
    }

    /// A descendant holding the probe's stdout open must not extend the probe
    /// past its deadline.
    ///
    /// The drain thread reads to EOF, so a backgrounded descendant inheriting
    /// the pipe's write end keeps it open after the probed child exits. Waiting
    /// on that thread used to ignore the probe deadline. The answer is now
    /// bounded by the same deadline as the child's exit, and a missing answer
    /// fails as `Executable` without waiting for the descendant.
    #[test]
    fn an_executable_probe_is_bounded_when_a_descendant_holds_stdout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("probe-descendant");
        let script = dir.0.join("slow-version.sh");
        let pidfile = dir.0.join("descendant.pid");
        let body = format!(
            "#!/bin/sh\nsleep 30 &\nprintf '%s\\n' \"$!\" > '{}'\nprintf 'gregg 1.0.0\\n'\n",
            pidfile.display()
        );
        std::fs::write(&script, body).expect("writes wrapper");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("makes wrapper executable");

        let timeout = Duration::from_millis(500);
        let started = std::time::Instant::now();
        let result = verify_gregg_client_executable_with_timeout(&script, timeout);
        let elapsed = started.elapsed();

        // Stop the descendant that pins stdout open before asserting, so a
        // failed assertion cannot leave a sleep behind for the test's lifetime.
        let pidfile_contents = std::fs::read_to_string(&pidfile).ok();
        if let Some(pid) = pidfile_contents
            .as_deref()
            .map(str::trim)
            .filter(|pid| !pid.is_empty())
        {
            let _ = std::process::Command::new("kill")
                .args(["-9", pid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }

        assert!(
            pidfile_contents.is_some(),
            "the wrapper must have exited after backgrounding a descendant that holds stdout"
        );
        let error = result.expect_err("stdout never reaches EOF before the deadline");
        assert!(
            matches!(
                &error,
                EnsureError::Executable(message)
                    if message.contains("did not answer within 500 ms")
            ),
            "expected a probe timeout error, got {error:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "the probe waited {elapsed:?} for a descendant instead of honoring its {timeout:?} deadline"
        );
    }
}
