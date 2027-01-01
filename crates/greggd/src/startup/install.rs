//! Install errors, atomic writes, privilege guidance, install dispatch, instruction rendering, and restart coordination.

use super::cron::ShellQuoteError;
use super::cron::{cron_block, install_cron, CRON_MANAGED_MARKER};
use super::launchd::{install_launchd, restart_launchd};
use super::method::{
    launchd_label, resolve_startup_method, standard_launchd_binary, standard_launchd_plist_path,
    standard_systemd_binary, standard_systemd_unit_path, StartupMethod, StartupMethodArg,
};
#[cfg(unix)]
use super::process::DIRECT_RESTART_TIMEOUT;
#[cfg(test)]
use super::state::systemd_state_with;
use super::systemd::{install_systemd, restart_systemd};
use crate::config::Config;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::{self};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

/// Process-wide counter disambiguating concurrent atomic writers in the same
/// PID that collide on PID+nanosecond with `create_new(true)`.
static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// ── Instruction rendering ─────────────────────────────────────────────────

/// Render human-readable startup instructions for the given method.
///
/// `exe` and `config` are the current executable and resolved config path.
/// `explicit` selects whether `--config` is shown; a config that differs from
/// the default path is always shown with `--config` so a copied command
/// targets the selected file instead of the standard location.
#[allow(clippy::too_many_lines)]
#[allow(clippy::uninlined_format_args)]
pub fn render_instructions(
    method: StartupMethod,
    exe: &Path,
    config: &Path,
    explicit: bool,
) -> String {
    // The executable and the config are real data, not controlled literals,
    // so they are quoted exactly like `elevated_command` below. These lines
    // are presented as commands the operator copies verbatim; a path holding
    // a space, `$`, or a quote must re-parse as one argument, not several.
    let exe_str = gregg_update::stage::unix_shell_quote(exe);
    let cfg_str = gregg_update::stage::unix_shell_quote(config);
    let cfg = config.display().to_string();
    let with_config = config_flag_required(config, explicit);
    match method {
        StartupMethod::Systemd => {
            let unit = standard_systemd_unit_path().display().to_string();
            let binary = standard_systemd_binary().display().to_string();
            let install_lines = if with_config {
                format!(
                    "{}\n",
                    elevated_command(exe, StartupMethodArg::Systemd, config, true)
                )
            } else {
                format!(
                    "{}\n# or explicitly:\n{}\n",
                    elevated_command(exe, StartupMethodArg::Systemd, config, false),
                    elevated_command(exe, StartupMethodArg::Systemd, config, true)
                )
            };
            format!(
                "Systemd startup (Linux)\n\
                \n\
                Standard paths:\n\
                binary: {binary}\n\
                config: {cfg}\n\
                unit:   {unit}\n\
                \n\
                Install (requires root):\n\
                {install_lines}\
                \n\
                The installer will:\n\
                - verify {binary} exists\n\
                - ensure the greggd system user/group exists\n\
                - create {cfg} if absent (preserve existing)\n\
                - write {unit} atomically\n\
                - run: systemctl daemon-reload\n\
                - run: systemctl enable greggd\n\
                - start or restart the service\n\
                \n\
                Manual/status commands:\n\
                systemctl status greggd\n\
                systemctl restart greggd\n\
                systemctl stop greggd\n\
                journalctl -u greggd -f\n\
                \n\
                Config location: {cfg}\n"
            )
        }
        StartupMethod::Launchd => {
            let plist = standard_launchd_plist_path().display().to_string();
            let binary = standard_launchd_binary().display().to_string();
            let label = launchd_label();
            let install_line = elevated_command(exe, StartupMethodArg::Launchd, config, explicit);
            format!(
                "Launchd startup (macOS)\n\
                \n\
                Standard paths:\n\
                binary: {binary}\n\
                config: {cfg}\n\
                plist:  {plist}\n\
                label:  {label}\n\
                \n\
                Install (requires root):\n\
                {install_line}\n\
                \n\
                Manual/status commands:\n\
                sudo launchctl bootstrap system {plist}\n\
                sudo launchctl kickstart -k system/{label}\n\
                sudo launchctl bootout system/{label}\n\
                log show --predicate 'process == \"greggd\"' --last 5m\n\
                \n\
                Config location: {cfg}\n"
            )
        }
        StartupMethod::Cron => {
            // Instructions always show the explicit --config form so the
            // operator can copy-paste a deterministic entry.
            let block = cron_block(exe, config, true).unwrap_or_else(|e| format!("# error: {e}\n"));
            let install_lines = if with_config {
                format!("{exe_str} startup install --method cron --config {cfg_str}\n")
            } else {
                format!(
                    "{exe_str} startup install --method cron\n# with explicit config:\n{exe_str} startup install --method cron --config {cfg_str}\n"
                )
            };
            format!(
                "Cron startup (Unix, non-systemd)\n\
                \n\
                This method uses croncheck as the supervisor. No PID file is required.\n\
                The daemon is started only when the health endpoint is definitely absent\n\
                (connection refused). An ambiguous or non-Gregg listener is never\n\
                blindly replaced.\n\
                \n\
                Canonical cron entries for this host:\n\
                {block}\n\
                Install (user-local, no root required):\n\
                {install_lines}\
                \n\
                Manual installation:\n\
                crontab -l > /tmp/crontab.tmp  # or create empty if no crontab\n\
                # append the two lines above (including the marker comment)\n\
                crontab /tmp/crontab.tmp\n\
                crontab -l   # verify\n\
                \n\
                The managed block is identified by:\n\
                {marker}\n\
                Rerunning `startup install --method cron` is idempotent and preserves\n\
                unrelated crontab entries.\n\
                \n\
                If `crontab` is unavailable, add the lines through your scheduler's\n\
                native editor and ensure `greggd croncheck` runs at reboot and every minute.\n",
                marker = CRON_MANAGED_MARKER,
            )
        }
        StartupMethod::WindowsScm => {
            let scm_config =
                if gregg_update::uninstall::paths_equivalent(config, &Config::default_path()) {
                    "%ProgramData%\\gregg\\greggd.toml".to_string()
                } else {
                    cfg
                };
            format!(
                "Windows Service (SCM)\n\
                \n\
                The daemon runs as a Windows service via the Service Control Manager.\n\
                \n\
                Install (run PowerShell as Administrator):\n\
                  irm https://github.com/eggstack/gregg/releases/latest/download/install.ps1 | iex\n\
                  .\\packaging\\install.ps1 -Component Greggd\n\
                  # or via bootstrap installer:\n\
                  .\\packaging\\install.ps1 -Component Greggd -Version {version}\n\
                \n\
                Service details:\n\
                  name:        greggd\n\
                  display:     Gregg Metrics Daemon\n\
                  start type:  Automatic\n\
                  account:     NT AUTHORITY\\LocalService\n\
                  config:      {scm_config}\n\
                  image:       \"%ProgramFiles%\\Gregg\\greggd.exe\" service --config \"{scm_config}\"\n\
                \n\
                Lifecycle commands:\n\
                  greggd start\n\
                  greggd stop\n\
                  greggd restart\n\
                  Get-Service greggd\n\
                  sc.exe query greggd\n\
                \n\
                Existing config at {scm_config} is preserved.\n\
                `greggd startup install` on Windows reports service state; SCM\n\
                registration remains owned by the PowerShell installer.\n",
                version = env!("CARGO_PKG_VERSION"),
            )
        }
        StartupMethod::Direct => {
            let config_suffix = if with_config {
                format!(" --config {cfg_str}")
            } else {
                String::new()
            };
            let systemd_install =
                elevated_command(exe, StartupMethodArg::Systemd, config, explicit);
            let launchd_install =
                elevated_command(exe, StartupMethodArg::Launchd, config, explicit);
            format!(
                "Direct (unmanaged)\n\
                \n\
                No system service manager detected. Run the daemon directly:\n\
                {exe_str} run --config {cfg_str}\n\
                \n\
                For automatic startup, install via cron:\n\
                {exe_str} startup install --method cron{config_suffix}\n\
                Or use a system service if available:\n\
                {systemd_install}   # Linux\n\
                {launchd_install}   # macOS\n"
            )
        }
    }
}
// ── Atomic file write helpers ─────────────────────────────────────────────
pub(crate) fn write_atomic_text(path: &Path, content: &str) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "path has no parent directory")
    })?;
    fs::create_dir_all(dir)?;
    // Write to a temp file in the same directory.
    let tmp_name = format!(
        ".greggd-startup-{}-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
        TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let tmp_path = dir.join(tmp_name);
    // Ensure we clean up on failure.
    let write_res = (|| -> io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp_path)?;
        io::Write::write_all(&mut file, content.as_bytes())?;
        // Propagate durability failures instead of silently dropping them.
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        // Sync parent directory where supported. The rename above is already
        // committed, so a durability failure here cannot undo it and must not
        // be reported as a failed write.
        #[cfg(unix)]
        {
            if let Ok(dir_file) = fs::OpenOptions::new().read(true).open(dir) {
                if let Err(error) = dir_file.sync_all() {
                    tracing::warn!(
                        %error,
                        path = %path.display(),
                        "startup artifact written, but the parent directory could not be synced for durability"
                    );
                }
            }
        }
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}
// ── Privilege helpers ─────────────────────────────────────────────────────

#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn is_privileged() -> bool {
    // SAFETY: geteuid is a pure libc call with no side effects and is safe
    // to call at any time. It does not read or write Rust-managed memory.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
pub(crate) fn is_privileged() -> bool {
    // On non-Unix, attempt a privileged operation and handle PermissionDenied.
    // For Windows, check via SCM or assume not privileged if not admin.
    // We treat as privileged only if we can open SCM with create access.
    #[cfg(target_os = "windows")]
    {
        // Best-effort: try to query SCM; if AccessDenied, not privileged.
        // Use a simple check: attempt to open ServiceManager.
        // If we can't, assume not privileged.
        is_windows_admin()
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

#[cfg(target_os = "windows")]
fn is_windows_admin() -> bool {
    // Best-effort privilege probe: opening the SCM with create-service
    // access requires elevation. Success means admin; any failure (including
    // access-denied) means not privileged, and the real install attempt
    // still surfaces the true OS error. Uses the existing `windows-service`
    // dependency — no new crates.
    windows_service::service_manager::ServiceManager::local_computer(
        None::<&str>,
        windows_service::service_manager::ServiceManagerAccess::CREATE_SERVICE,
    )
    .is_ok()
}

// ── Systemd installation ──────────────────────────────────────────────────
#[derive(Debug)]
pub enum InstallError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    Permission {
        message: String,
    },
    SystemdNotDetected {
        message: String,
    },
    LaunchdNotDetected {
        message: String,
    },
    BinaryMissing {
        path: PathBuf,
    },
    /// The invoked executable is not the binary the manager artifact would run.
    ///
    /// A systemd unit and a launchd plist name their program as a fixed
    /// canonical path, so installing from anywhere else registers a service
    /// that runs a *different* binary than the one the operator invoked -- and
    /// one that `uninstall`/`restart` then classify as foreign because
    /// ownership is proved against the exact invoked executable. Refusing is
    /// the only outcome where the writer agrees with the classifier.
    BinaryNotStandard {
        invoked: PathBuf,
        expected: PathBuf,
    },
    UnsupportedMethod {
        method: StartupMethod,
        message: String,
    },
    ShellQuote(ShellQuoteError),
    /// A selected config path cannot be rendered faithfully into a manager
    /// artifact (non-UTF-8 or XML-constrained characters).
    InvalidConfigPath {
        path: PathBuf,
        message: String,
    },
    CrontabUnavailable {
        message: String,
    },
    Other(String),
}
impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Permission { message }
            | Self::SystemdNotDetected { message }
            | Self::LaunchdNotDetected { message }
            | Self::CrontabUnavailable { message }
            | Self::Other(message) => write!(f, "{message}"),
            Self::BinaryMissing { path } => write!(
                f,
                "required binary not found at {}: install it first (e.g., sudo install -m 755 <binary> {})",
                path.display(),
                path.display()
            ),
            Self::BinaryNotStandard { invoked, expected } => write!(
                f,
                "this install would register a service running {}, but it was invoked as {}: \
                 install the binary at {} first, then install startup from there",
                expected.display(),
                invoked.display(),
                expected.display()
            ),
            Self::UnsupportedMethod { method, message } => {
                write!(f, "method {method} not supported: {message}")
            }
            Self::ShellQuote(e) => write!(f, "{e}"),
            Self::InvalidConfigPath { path, message } => {
                write!(f, "invalid config path {}: {message}", path.display())
            }
        }
    }
}
impl std::error::Error for InstallError {}
impl From<ShellQuoteError> for InstallError {
    fn from(e: ShellQuoteError) -> Self {
        Self::ShellQuote(e)
    }
}
/// Confirm the invoked executable is the binary a manager artifact would run.
///
/// A systemd unit and a launchd plist both name their program as a fixed
/// canonical path, while ownership everywhere else is proved against the exact
/// invoked executable. Installing from any other path would therefore write an
/// artifact that runs a *different* binary than the operator invoked and that
/// `uninstall`/`restart` then classify as foreign. Refusing keeps the writer
/// and the classifier in agreement instead of silently disagreeing.
pub(crate) fn ensure_standard_binary(exe: &Path, expected: &Path) -> Result<(), InstallError> {
    if gregg_update::uninstall::paths_equivalent(exe, expected) {
        return Ok(());
    }
    Err(InstallError::BinaryNotStandard {
        invoked: exe.to_path_buf(),
        expected: expected.to_path_buf(),
    })
}

/// Whether a printed copy-paste command must carry `--config`: the operator
/// selected the flag explicitly, or the resolved config differs from the
/// standard placement so a command without it would target another file.
pub(crate) fn config_flag_required(config: &Path, explicit: bool) -> bool {
    explicit || !gregg_update::uninstall::paths_equivalent(config, &Config::default_path())
}

/// Render a selected config path into a manager artifact only when it is
/// valid UTF-8; a lossy conversion would register a path the daemon cannot
/// open.
pub(crate) fn config_path_utf8<'a>(
    config_path: &'a Path,
    artifact: &str,
) -> Result<&'a str, InstallError> {
    config_path
        .to_str()
        .ok_or_else(|| InstallError::InvalidConfigPath {
            path: config_path.to_path_buf(),
            message: format!(
                "config path is not valid UTF-8 and cannot be rendered into the {artifact}"
            ),
        })
}

/// How an optional `--config <path>` argument parsed out of a manager argv.
///
/// `Absent` means no `--config` token was present (the default-config form).
/// `Unknown` means the tokens are ambiguous — a repeated `--config`, a
/// trailing `--config` with no value, or an empty value — so ownership
/// classification reports Unknown instead of guessing the default config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedConfigArg {
    Absent,
    Present(PathBuf),
    Unknown,
}

/// Locate the single well-formed `--config <path>` argument, if any.
pub(crate) fn parse_config_arg_tokens<S: AsRef<OsStr>>(tokens: &[S]) -> ParsedConfigArg {
    let mut found: Option<usize> = None;
    for (index, token) in tokens.iter().enumerate() {
        if token.as_ref() == OsStr::new("--config") {
            if found.is_some() {
                return ParsedConfigArg::Unknown;
            }
            found = Some(index);
        }
    }
    let Some(index) = found else {
        return ParsedConfigArg::Absent;
    };
    let Some(value) = tokens.get(index + 1) else {
        return ParsedConfigArg::Unknown;
    };
    if value.as_ref().is_empty() || value.as_ref() == OsStr::new("--config") {
        return ParsedConfigArg::Unknown;
    }
    ParsedConfigArg::Present(PathBuf::from(value.as_ref()))
}

pub(crate) fn elevated_command(
    exe: &Path,
    method: StartupMethodArg,
    config: &Path,
    explicit: bool,
) -> String {
    // The executable and config are real data, not controlled literals, so
    // they are quoted: a path with a space, `$`, or a quote in it must
    // re-parse as one argument when the operator copies this exact command.
    // `method` is this crate's own vocabulary and carries no metacharacter.
    let exe_str = gregg_update::stage::unix_shell_quote(exe);
    let config_flag = if config_flag_required(config, explicit) {
        format!(
            " --config {}",
            gregg_update::stage::unix_shell_quote(config)
        )
    } else {
        String::new()
    };
    match method {
        StartupMethodArg::Auto => format!("sudo {exe_str} startup install{config_flag}"),
        other => format!("sudo {exe_str} startup install --method {other}{config_flag}"),
    }
}
pub(crate) fn ensure_config_preserved(config_path: &Path) -> io::Result<()> {
    if config_path.exists() {
        return Ok(());
    }
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Create default config atomically.
    let cfg = Config::default();
    cfg.write_atomic(config_path)
        .map_err(|e| io::Error::other(format!("failed to write default config: {e}")))?;
    Ok(())
}
/// Repair an existing system config so read-only diagnostics work for
/// unprivileged operators.
///
/// System daemon configs carry no secrets, but older installs wrote them
/// `0600 greggd:greggd`, which makes `croncheck`/`status`/`configprint`
/// fail with `Permission denied (os error 13)` for anyone except the
/// daemon user and root. The daemon user still owns the file; this only
/// relaxes the mode to world-readable and ensures the parent directory is
/// traversable. Best-effort for missing paths; hard errors for real I/O
/// failures so install surfaces them.
// Only the `unix` body can fail, but the signature is shared: `systemd.rs`
// and `launchd.rs` compile on every platform and both map the failure into
// `InstallError::Io`, so making the return type platform-dependent would
// push `cfg` into shared callers and read worse than one inert `Ok(())`.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn repair_system_config_permissions(config_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Only relax when an unprivileged open would actually fail (no
        // other-read on the file, or no other traverse+read on the parent).
        // Already-relaxed modes are never clobbered, preserving
        // operator-managed modes such as 0750/0640 — so this *adds* the missing
        // bits and leaves every other bit exactly as the operator set it.
        // Preserve every permission bit (including setuid/setgid/sticky) and
        // add only the unprivileged read/traverse bits that are missing.
        if let Some(parent) = config_path.parent() {
            if parent.exists() {
                let mode = fs::metadata(parent)?.permissions().mode() & 0o7777;
                if mode & 0o005 != 0o005 {
                    fs::set_permissions(parent, fs::Permissions::from_mode(mode | 0o005))?;
                }
            }
        }
        if config_path.exists() {
            let mode = fs::metadata(config_path)?.permissions().mode() & 0o7777;
            if mode & 0o004 != 0o004 {
                fs::set_permissions(config_path, fs::Permissions::from_mode(mode | 0o004))?;
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = config_path;
        Ok(())
    }
}
pub(crate) fn manager_error_is_permission(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("permission")
        || message.contains("access denied")
        || message.contains("not authorized")
        || message.contains("authentication")
        || message.contains("operation not permitted")
}
// ── Unified install dispatch ──────────────────────────────────────────────
pub fn install_startup(
    exe: &Path,
    config_path: &Path,
    explicit_config: bool,
    method_arg: StartupMethodArg,
) -> Result<(), InstallError> {
    let method = resolve_startup_method(method_arg);
    // Explicit method overrides auto; if auto selected systemd but privilege missing, do not fallback to cron.
    match method {
        StartupMethod::Systemd => install_systemd(exe, config_path, explicit_config),
        StartupMethod::Launchd => install_launchd(exe, config_path, explicit_config),
        StartupMethod::Cron | StartupMethod::Direct => {
            install_cron(exe, config_path, explicit_config)
        }
        StartupMethod::WindowsScm => {
            // On Windows, SCM registration is owned by the PowerShell installer.
            // Report state and instructions rather than duplicating sc.exe logic.
            #[cfg(target_os = "windows")]
            {
                let state = super::state::startup_state();
                println!("Windows Service (SCM) state: {state}");
                println!(
                    "{}",
                    render_instructions(method, exe, config_path, explicit_config)
                );
                // If service is not installed, instruct to use installer.
                if state == super::state::StartupState::UnmanagedOrCron {
                    println!(
                        "No greggd service found. Run as Administrator:\n  .\\packaging\\install.ps1 -Component Greggd"
                    );
                }
                Ok(())
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err(InstallError::UnsupportedMethod {
                    method,
                    message: "Windows SCM is only available on Windows".into(),
                })
            }
        }
    }
}
// ── Restart ───────────────────────────────────────────────────────────────

/// Restart via systemd using `systemctl restart greggd`.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartStopState {
    Stopped,
    NotRunning,
    Uncertain,
    ControlError,
}
#[cfg(unix)]
fn restart_spawn_allowed(stop_state: RestartStopState, probe: &crate::cli::CroncheckProbe) -> bool {
    !matches!(stop_state, RestartStopState::Uncertain)
        && matches!(probe, crate::cli::CroncheckProbe::Absent)
}
/// Exact elevated rerun command for a direct/cron restart, quoting the
/// executable and any selected config path.
#[cfg(unix)]
fn direct_restart_rerun_command(exe: &Path, config_path: &Path, explicit: bool) -> String {
    gregg_update::elevated_rerun_command(
        exe,
        "restart",
        config_flag_required(config_path, explicit).then_some(config_path),
    )
}
#[allow(clippy::too_many_lines)]
fn restart_cron_direct(exe: &Path, config_path: &Path, explicit: bool) -> Result<(), InstallError> {
    // Use existing control socket stop + detached start via croncheck primitive.
    // Validate the selected config and resolve the endpoint before any stop
    // side effect: a malformed config must fail without contacting the
    // daemon's control socket.
    #[cfg(unix)]
    {
        let config = crate::cli::load_config(config_path, explicit).map_err(|error| {
            InstallError::Other(format!("failed to load restart config: {error}"))
        })?;
        let target = crate::cli::croncheck_target(&config);
        let restart_command = direct_restart_rerun_command(exe, config_path, explicit);
        let outcome = crate::control::send_stop(config_path);
        let stop_state = match outcome {
            Ok(crate::control::StopOutcome::Stopped { .. }) => {
                println!("greggd stopped via control socket");
                RestartStopState::Stopped
            }
            Ok(crate::control::StopOutcome::NotRunning) => {
                println!("greggd not running (control socket)");
                RestartStopState::NotRunning
            }
            Ok(crate::control::StopOutcome::Uncertain { .. }) => RestartStopState::Uncertain,
            Err(e) => {
                // If permission denied, surface it
                if let crate::control::ControlError::Io(io_e) = &e {
                    if io_e.kind() == io::ErrorKind::PermissionDenied {
                        return Err(InstallError::Permission {
                            message: format!(
                                "permission denied on stop: {e}; rerun: {restart_command}"
                            ),
                        });
                    }
                }
                if !matches!(
                    crate::cli::probe_greggd(target),
                    crate::cli::CroncheckProbe::Absent
                ) {
                    return Err(InstallError::Other(format!(
                        "restart refused after stop error: endpoint is not definitely absent ({e})"
                    )));
                }
                RestartStopState::ControlError
            }
        };
        if matches!(stop_state, RestartStopState::Uncertain) {
            return Err(InstallError::Other(
                "restart refused: stop outcome was uncertain; daemon may still be running".into(),
            ));
        }
        wait_for_endpoint_absence(target)?;
        let probe = crate::cli::probe_greggd(target);
        if !restart_spawn_allowed(stop_state, &probe) {
            return Err(InstallError::Other(
                "restart refused: endpoint is not definitely absent".into(),
            ));
        }
        let mut cmd = crate::cli::build_daemon_command_for(exe, config_path, explicit);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                return Err(InstallError::Permission {
                    message: format!(
                        "permission denied spawning greggd: {e}; rerun: {restart_command}"
                    ),
                });
            }
            Err(e) => {
                return Err(InstallError::Io {
                    path: PathBuf::from("greggd run"),
                    source: e,
                });
            }
        };
        let deadline = Instant::now() + DIRECT_RESTART_TIMEOUT;
        loop {
            match crate::cli::probe_greggd(target) {
                crate::cli::CroncheckProbe::Running => {
                    println!("greggd restarted (direct/cron) and passed health check");
                    return Ok(());
                }
                crate::cli::CroncheckProbe::Ambiguous if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(InstallError::Other(
                        "greggd restart timed out with an ambiguous endpoint".into(),
                    ));
                }
                _ if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(InstallError::Other(
                        "greggd restart timed out before health readiness".into(),
                    ));
                }
                _ => {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            return Err(InstallError::Other(format!(
                                "greggd restart child exited before readiness: {status}"
                            )));
                        }
                        Ok(None) => {}
                        Err(source) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(InstallError::Io {
                                path: PathBuf::from("greggd run"),
                                source,
                            });
                        }
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (exe, config_path, explicit);
        Err(InstallError::Other(
            "direct restart not supported on this platform".into(),
        ))
    }
}
#[cfg(unix)]
fn wait_for_endpoint_absence(target: std::net::SocketAddr) -> Result<(), InstallError> {
    match crate::cli::wait_for_endpoint_absence(target, DIRECT_RESTART_TIMEOUT) {
        crate::cli::EndpointAbsence::Absent => Ok(()),
        crate::cli::EndpointAbsence::Occupied => Err(InstallError::Other(
            "restart refused: configured endpoint remained occupied".into(),
        )),
        crate::cli::EndpointAbsence::Unproven => Err(InstallError::Other(
            "restart refused: could not prove configured endpoint is absent".into(),
        )),
    }
}

/// Manager-aware restart route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_os = "windows", allow(dead_code))]
enum RestartRoute {
    Systemd,
    Launchd,
    WindowsScm,
    Direct,
}

/// Decide whether a discovered startup artifact may receive restart
/// mutation. A manager is authoritative only when its registered executable
/// targets the exact invoked binary. A foreign manager with a different,
/// known config may coexist with a config-specific direct restart; same or
/// unknown config identity fails closed.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn manager_restart_route(
    manager: StartupMethod,
    ownership: super::ArtifactOwnership,
    active: bool,
    registered_config: Option<&Path>,
    selected_config: &Path,
) -> Result<RestartRoute, String> {
    match ownership {
        super::ArtifactOwnership::Owned => Ok(match manager {
            StartupMethod::Systemd => RestartRoute::Systemd,
            StartupMethod::Launchd => RestartRoute::Launchd,
            StartupMethod::WindowsScm => RestartRoute::WindowsScm,
            StartupMethod::Cron | StartupMethod::Direct => RestartRoute::Direct,
        }),
        super::ArtifactOwnership::Absent if !active => Ok(RestartRoute::Direct),
        super::ArtifactOwnership::Absent => Err(format!(
            "{manager} is active but its executable registration is absent; refusing restart"
        )),
        super::ArtifactOwnership::Unknown => Err(format!(
            "cannot determine {manager} executable ownership; refusing restart"
        )),
        super::ArtifactOwnership::Foreign => match registered_config {
            Some(config) if !gregg_update::uninstall::paths_equivalent(config, selected_config) => {
                Ok(RestartRoute::Direct)
            }
            Some(_) => Err(format!(
                "foreign {manager} registration owns the selected config; refusing direct restart"
            )),
            None => Err(format!(
                "foreign {manager} registration has unknown config ownership; refusing restart"
            )),
        },
    }
}

fn execute_restart(
    route: RestartRoute,
    exe: &Path,
    config_path: &Path,
    explicit: bool,
) -> Result<(), InstallError> {
    match route {
        RestartRoute::Systemd => restart_systemd(exe, config_path, explicit),
        RestartRoute::Launchd => restart_launchd(exe, config_path, explicit),
        RestartRoute::WindowsScm => {
            #[cfg(target_os = "windows")]
            {
                crate::service::platform_service_manager()
                    .restart()
                    .map_err(|e| {
                        let msg = e.to_string().to_lowercase();
                        if msg.contains("access denied") || msg.contains("permission") {
                            InstallError::Permission {
                                message: format!(
                                    "permission denied restarting service: {e}; rerun: {}",
                                    gregg_update::elevated_rerun_command(
                                        exe,
                                        "restart",
                                        explicit.then_some(config_path),
                                    )
                                ),
                            }
                        } else {
                            InstallError::Other(format!("service restart failed: {e}"))
                        }
                    })?;
                println!("greggd restarted via SCM");
                Ok(())
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = explicit;
                Err(InstallError::Other(
                    "Windows service restart requested on non-Windows".into(),
                ))
            }
        }
        RestartRoute::Direct => restart_cron_direct(exe, config_path, explicit),
    }
}

#[cfg(target_os = "windows")]
fn windows_restart_registration_route(
    registration: &crate::service::ServiceRegistration,
    exe: &Path,
) -> Result<RestartRoute, String> {
    if registration.state == crate::service::ServiceState::NotInstalled {
        return Err("Windows SCM service is not installed; direct restart is unsupported".into());
    }
    let target = registration.executable_path.as_deref().ok_or_else(|| {
        "Windows SCM executable ownership is unknown; refusing restart".to_string()
    })?;
    if !gregg_update::uninstall::paths_equivalent(target, exe) {
        return Err(format!(
            "Windows SCM service targets foreign executable {}; refusing restart",
            target.display()
        ));
    }
    Ok(RestartRoute::WindowsScm)
}

pub fn restart_daemon(exe: &Path, config_path: &Path, explicit: bool) -> Result<(), InstallError> {
    let route = {
        #[cfg(target_os = "windows")]
        {
            let registration = crate::service::platform_service_manager()
                .query_registration()
                .map_err(|error| {
                    InstallError::Other(format!(
                        "cannot determine Windows SCM ownership; refusing restart: {error}"
                    ))
                })?;
            windows_restart_registration_route(&registration, exe).map_err(InstallError::Other)?
        }
        #[cfg(all(unix, target_os = "linux"))]
        {
            let (ownership, active, registered_config) =
                super::systemd::systemd_artifact_ownership(exe);
            manager_restart_route(
                StartupMethod::Systemd,
                ownership,
                active,
                registered_config.as_deref(),
                config_path,
            )
            .map_err(InstallError::Other)?
        }
        #[cfg(all(unix, target_os = "macos"))]
        {
            let (ownership, active, registered_config) =
                super::launchd::launchd_artifact_ownership(exe);
            manager_restart_route(
                StartupMethod::Launchd,
                ownership,
                active,
                registered_config.as_deref(),
                config_path,
            )
            .map_err(InstallError::Other)?
        }
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
        {
            RestartRoute::Direct
        }
    };
    execute_restart(route, exe, config_path, explicit)
}
/// Start the owned Windows SCM service for the exact invoked executable.
///
/// Windows has no direct fallback for a missing, foreign, or unknown SCM
/// registration, so start refuses those states instead of mutating a service
/// that belongs to another installation.
#[cfg(target_os = "windows")]
pub fn start_daemon(exe: &Path) -> Result<(), InstallError> {
    let registration = crate::service::platform_service_manager()
        .query_registration()
        .map_err(|error| {
            InstallError::Other(format!(
                "cannot determine Windows SCM ownership; refusing start: {error}"
            ))
        })?;
    match windows_restart_registration_route(&registration, exe).map_err(InstallError::Other)? {
        RestartRoute::WindowsScm => {
            crate::service::platform_service_manager()
                .start()
                .map_err(|error| {
                    let message = error.to_string().to_lowercase();
                    if message.contains("access denied") || message.contains("permission") {
                        InstallError::Permission {
                            message: format!(
                                "permission denied starting service: {error}; rerun: {}",
                                gregg_update::elevated_rerun_command(exe, "start", None)
                            ),
                        }
                    } else {
                        InstallError::Other(format!("service start failed: {error}"))
                    }
                })?;
            println!("greggd started via SCM");
            Ok(())
        }
        other => Err(InstallError::Other(format!(
            "unexpected Windows start route {other:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::StartupState;
    use super::*;
    use crate::startup::ArtifactOwnership;

    /// The remediation hint is the exact command the operator is told to run,
    /// so an executable path with shell metacharacters in it has to re-parse as
    /// one argument.
    #[cfg(unix)]
    #[test]
    fn the_elevation_hint_quotes_an_executable_with_metacharacters() {
        assert_eq!(
            elevated_command(
                Path::new("/usr/local/bin/greggd"),
                StartupMethodArg::Systemd,
                &Config::default_path(),
                false
            ),
            "sudo '/usr/local/bin/greggd' startup install --method systemd",
            "quoting is unconditional, so a plain path is quoted too"
        );
        assert_eq!(
            elevated_command(
                Path::new("/opt/My Tools/greggd"),
                StartupMethodArg::Auto,
                &Config::default_path(),
                false
            ),
            "sudo '/opt/My Tools/greggd' startup install"
        );
        assert_eq!(
            elevated_command(
                Path::new("/opt/$HOME/greggd"),
                StartupMethodArg::Launchd,
                &Config::default_path(),
                false
            ),
            "sudo '/opt/$HOME/greggd' startup install --method launchd"
        );
        assert_eq!(
            elevated_command(
                Path::new("/opt/it's greggd"),
                StartupMethodArg::Systemd,
                &Config::default_path(),
                false
            ),
            "sudo '/opt/it'\\''s greggd' startup install --method systemd"
        );
        assert_eq!(
            elevated_command(
                Path::new("/opt/My Tools/greggd"),
                StartupMethodArg::Systemd,
                Path::new("/opt/My Tools/custom config.toml"),
                true
            ),
            "sudo '/opt/My Tools/greggd' startup install --method systemd --config '/opt/My Tools/custom config.toml'"
        );
    }

    /// `startup instructions` prints commands the operator copies verbatim,
    /// so it must quote exactly like `elevated_command`. An unquoted path with
    /// a space re-parsed as two arguments is the whole defect.
    #[cfg(unix)]
    #[test]
    fn instructions_quote_the_executable_and_config_they_print() {
        let exe = "/opt/My Tools/greggd";
        let cfg = "/opt/My Tools/greggd.toml";
        let rendered = |method| render_instructions(method, Path::new(exe), Path::new(cfg), true);

        let systemd = rendered(StartupMethod::Systemd);
        assert!(
            systemd.contains(&format!("sudo '{exe}' startup install --method systemd")),
            "systemd install line is unquoted: {systemd}"
        );
        assert!(
            systemd.contains(&format!(
                "sudo '{exe}' startup install --method systemd --config '{cfg}'"
            )),
            "systemd explicit-config line is unquoted: {systemd}"
        );

        let launchd = rendered(StartupMethod::Launchd);
        assert!(
            launchd.contains(&format!(
                "sudo '{exe}' startup install --method launchd --config '{cfg}'"
            )),
            "launchd install line is unquoted or omits the selected config: {launchd}"
        );

        let cron = rendered(StartupMethod::Cron);
        assert!(
            cron.contains(&format!("'{exe}' startup install --method cron")),
            "cron install line is unquoted: {cron}"
        );
        assert!(
            cron.contains(&format!(
                "'{exe}' startup install --method cron --config '{cfg}'"
            )),
            "cron explicit-config line is unquoted: {cron}"
        );
    }

    /// A systemd unit and a launchd plist name their program as a fixed
    /// canonical path, while ownership is proved against the exact invoked
    /// executable. An install from anywhere else therefore writes an artifact
    /// that runs a different binary and that `uninstall`/`restart` classify as
    /// foreign -- the writer and the classifier must not disagree.
    #[test]
    fn a_manager_install_refuses_a_binary_it_would_not_itself_run() {
        let standard = Path::new("/usr/local/bin/greggd");
        assert!(
            ensure_standard_binary(standard, standard).is_ok(),
            "the canonical binary must install"
        );

        let error = ensure_standard_binary(Path::new("/home/op/.local/bin/greggd"), standard)
            .expect_err("a user-local binary must not register a system unit");
        let InstallError::BinaryNotStandard { invoked, expected } = &error else {
            panic!("expected BinaryNotStandard, got {error:?}");
        };
        assert_eq!(invoked, Path::new("/home/op/.local/bin/greggd"));
        assert_eq!(expected, standard);

        let rendered = error.to_string();
        assert!(
            rendered.contains("/usr/local/bin/greggd")
                && rendered.contains("/home/op/.local/bin/greggd"),
            "the refusal must name both paths so the operator can act: {rendered}"
        );
    }

    #[test]
    fn instructions_contain_standard_paths() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let s = render_instructions(StartupMethod::Systemd, exe, cfg, true);
        assert!(s.contains("/usr/local/bin/greggd"));
        assert!(s.contains("/etc/gregg/greggd.toml"));
        assert!(s.contains("/etc/systemd/system/greggd.service"));

        let s2 = render_instructions(StartupMethod::Cron, exe, cfg, true);
        assert!(s2.contains(CRON_MANAGED_MARKER));
        assert!(s2.contains("croncheck"));
        assert!(s2.contains("No PID file"));

        let s3 = render_instructions(
            StartupMethod::Launchd,
            exe,
            Path::new("/Library/Application Support/gregg/greggd.toml"),
            true,
        );
        assert!(s3.contains("com.eggstack.greggd"));
        assert!(s3.contains("/Library/LaunchDaemons/com.eggstack.greggd.plist"));
    }

    #[test]
    fn instructions_use_the_selected_config_path() {
        let exe = "/usr/local/bin/greggd";
        let exe_path = Path::new(exe);
        let default_cfg = Config::default_path();
        let default_display = default_cfg.display().to_string();

        let systemd_default =
            render_instructions(StartupMethod::Systemd, exe_path, &default_cfg, false);
        assert!(systemd_default.contains(&format!(
            "sudo '{exe}' startup install --method systemd\n# or explicitly:"
        )));
        assert!(systemd_default.contains(&format!("config: {default_display}")));

        let launchd_default =
            render_instructions(StartupMethod::Launchd, exe_path, &default_cfg, false);
        assert!(
            launchd_default.contains(&format!("sudo '{exe}' startup install --method launchd\n"))
        );
        assert!(!launchd_default.contains("--config"));

        let cron_default = render_instructions(StartupMethod::Cron, exe_path, &default_cfg, false);
        assert!(cron_default.contains(&format!("'{exe}' startup install --method cron\n")));
        assert!(cron_default.contains("# with explicit config:"));

        let scm_default =
            render_instructions(StartupMethod::WindowsScm, exe_path, &default_cfg, false);
        assert!(scm_default.contains("%ProgramData%\\gregg\\greggd.toml"));

        let custom = Path::new("/srv/gregg/selected config.toml");
        let custom_display = custom.display().to_string();
        let custom_systemd = render_instructions(StartupMethod::Systemd, exe_path, custom, true);
        assert!(custom_systemd.contains(&format!("config: {custom_display}")));
        assert!(custom_systemd.contains(&format!(
            "sudo '{exe}' startup install --method systemd --config '{custom_display}'"
        )));
        assert!(!custom_systemd.contains(&default_display));

        let custom_launchd = render_instructions(StartupMethod::Launchd, exe_path, custom, true);
        assert!(custom_launchd.contains(&format!("config: {custom_display}")));
        assert!(custom_launchd.contains(&format!(
            "sudo '{exe}' startup install --method launchd --config '{custom_display}'"
        )));

        let custom_cron = render_instructions(StartupMethod::Cron, exe_path, custom, true);
        assert!(custom_cron.contains(&format!(
            "'{exe}' startup install --method cron --config '{custom_display}'"
        )));

        let custom_direct = render_instructions(StartupMethod::Direct, exe_path, custom, true);
        assert!(custom_direct.contains(&format!("--config '{custom_display}'")));

        let scm_custom = render_instructions(StartupMethod::WindowsScm, exe_path, custom, true);
        assert!(scm_custom.contains("selected config.toml"));
        assert!(!scm_custom.contains("%ProgramData%\\gregg\\greggd.toml"));
    }
    #[cfg(unix)]
    #[test]
    fn restart_spawn_decision_requires_definite_absence() {
        use crate::cli::CroncheckProbe;

        assert!(restart_spawn_allowed(
            RestartStopState::Stopped,
            &CroncheckProbe::Absent
        ));
        assert!(restart_spawn_allowed(
            RestartStopState::NotRunning,
            &CroncheckProbe::Absent
        ));
        assert!(restart_spawn_allowed(
            RestartStopState::ControlError,
            &CroncheckProbe::Absent
        ));
        assert!(!restart_spawn_allowed(
            RestartStopState::Uncertain,
            &CroncheckProbe::Absent
        ));
        assert!(!restart_spawn_allowed(
            RestartStopState::Stopped,
            &CroncheckProbe::Running
        ));
        assert!(!restart_spawn_allowed(
            RestartStopState::NotRunning,
            &CroncheckProbe::Ambiguous
        ));

        let mut spawn_count = 0;
        if restart_spawn_allowed(RestartStopState::Stopped, &CroncheckProbe::Absent) {
            spawn_count += 1;
        }
        assert_eq!(spawn_count, 1);
    }
    #[test]
    fn systemd_state_maps_active_manager_for_restart() {
        // This test only verifies the helper maps correctly; it doesn't run systemctl.
        // We test that an unmanaged state would go to cron/direct path without panicking in pure helper.
        // Actual systemctl invocation is not mocked here; we just check state mapping.
        let state = systemd_state_with(true, true);
        assert_eq!(state, StartupState::SystemdActive);
    }

    #[test]
    fn owned_manager_registration_is_the_only_manager_restart_route() {
        let selected = Path::new("/etc/gregg/greggd.toml");
        assert_eq!(
            manager_restart_route(
                StartupMethod::Systemd,
                super::super::ArtifactOwnership::Owned,
                true,
                Some(selected),
                selected,
            ),
            Ok(RestartRoute::Systemd)
        );
        assert_eq!(
            manager_restart_route(
                StartupMethod::Launchd,
                super::super::ArtifactOwnership::Owned,
                false,
                Some(selected),
                selected,
            ),
            Ok(RestartRoute::Launchd)
        );
    }

    #[test]
    fn foreign_manager_with_different_config_allows_config_specific_direct_restart() {
        assert_eq!(
            manager_restart_route(
                StartupMethod::Systemd,
                super::super::ArtifactOwnership::Foreign,
                true,
                Some(Path::new("/other/greggd.toml")),
                Path::new("/selected/greggd.toml"),
            ),
            Ok(RestartRoute::Direct)
        );
    }

    #[test]
    fn foreign_launchd_with_different_config_allows_config_specific_direct_restart() {
        assert_eq!(
            manager_restart_route(
                StartupMethod::Launchd,
                ArtifactOwnership::Foreign,
                true,
                Some(Path::new("/tmp/foreign.toml")),
                Path::new("/tmp/selected.toml"),
            )
            .unwrap(),
            RestartRoute::Direct
        );
    }

    #[test]
    fn foreign_same_config_and_unknown_active_manager_fail_closed() {
        let selected = Path::new("/etc/gregg/greggd.toml");
        assert!(manager_restart_route(
            StartupMethod::Launchd,
            super::super::ArtifactOwnership::Foreign,
            true,
            Some(selected),
            selected,
        )
        .is_err());
        assert!(manager_restart_route(
            StartupMethod::Systemd,
            super::super::ArtifactOwnership::Unknown,
            true,
            None,
            selected,
        )
        .is_err());
        assert!(manager_restart_route(
            StartupMethod::Systemd,
            super::super::ArtifactOwnership::Foreign,
            true,
            None,
            selected,
        )
        .is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_restart_registration_preserves_scm_ownership_states() {
        use crate::service::{ServiceRegistration, ServiceState};

        let exe = Path::new(r"C:\Program Files\Gregg\greggd.exe");
        let owned = ServiceRegistration {
            state: ServiceState::Running,
            executable_path: Some(exe.to_path_buf()),
        };
        assert_eq!(
            windows_restart_registration_route(&owned, exe),
            Ok(RestartRoute::WindowsScm)
        );
        let foreign = ServiceRegistration {
            state: ServiceState::Stopped,
            executable_path: Some(PathBuf::from(r"C:\Other\greggd.exe")),
        };
        assert!(windows_restart_registration_route(&foreign, exe).is_err());
        let unknown = ServiceRegistration {
            state: ServiceState::Running,
            executable_path: None,
        };
        assert!(windows_restart_registration_route(&unknown, exe).is_err());
        let missing = ServiceRegistration {
            state: ServiceState::NotInstalled,
            executable_path: None,
        };
        assert!(windows_restart_registration_route(&missing, exe).is_err());
    }
    #[test]
    fn manager_permission_text_is_classified() {
        assert!(manager_error_is_permission(
            "Interactive authentication required"
        ));
        assert!(manager_error_is_permission("Access denied"));
        assert!(manager_error_is_permission("Operation not permitted"));
        assert!(manager_error_is_permission("operation not permitted"));
        assert!(!manager_error_is_permission("unit failed"));
    }
    #[test]
    #[cfg(unix)]
    fn repair_system_config_permissions_relaxes_old_0600() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("greggd_test_repair_perms_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("greggd.toml");
        // Simulate a pre-fix install: 0700 dir, 0600 file.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            &path,
            "name = \"greggd\"\nhost = \"0.0.0.0\"\nport = 11310\nsample_interval_ms = 1000\nstale_after_ms = 10000\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        repair_system_config_permissions(&path).unwrap();

        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o604,
            "system config gains only other-read for croncheck/status"
        );
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o705,
            "system config dir gains only other-read/traverse"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The permission repair adds the bits it needs and touches nothing else.
    ///
    /// The predicate only fires when other-read is missing, so a mode that is
    /// already group-tight (`0750` / `0640`) fails it — and replacing the mode
    /// outright would widen exactly the operator-managed permissions the
    /// function documents preserving.
    #[test]
    #[cfg(unix)]
    fn repair_system_config_permissions_preserves_group_only_modes() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("greggd_test_repair_group_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("greggd.toml");
        fs::write(&path, "name = \"greggd\"\n").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();

        repair_system_config_permissions(&path).unwrap();

        // Only other-read/traverse is added; the operator's group and owner
        // bits, and the absence of other-write, are all preserved.
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644,
            "a group-readable config must keep its group bits, gaining only other-read"
        );
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o755,
            "a group-traversable config dir must keep its group bits, gaining only other-traverse"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Permission repair preserves setuid/setgid/sticky and adds only the
    /// missing other-read/traverse bits.
    #[test]
    #[cfg(unix)]
    fn repair_system_config_permissions_preserves_special_bits_and_other_execute() {
        use std::os::unix::fs::PermissionsExt;

        let base =
            std::env::temp_dir().join(format!("greggd_test_repair_special_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let check =
            |name: &str, initial_dir: u32, initial_file: u32, expect_dir: u32, expect_file: u32| {
                let dir = base.join(name);
                fs::create_dir_all(&dir).unwrap();
                let path = dir.join("greggd.toml");
                fs::write(&path, "name = \"greggd\"\n").unwrap();
                fs::set_permissions(&dir, fs::Permissions::from_mode(initial_dir)).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(initial_file)).unwrap();

                repair_system_config_permissions(&path).unwrap();

                assert_eq!(
                    fs::metadata(&dir).unwrap().permissions().mode() & 0o7777,
                    expect_dir,
                    "directory mode for initial {initial_dir:o}"
                );
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
                    expect_file,
                    "file mode for initial {initial_file:o}"
                );
            };

        // 02750 needs other-read+traverse; setgid must survive.
        check("setgid", 0o2750, 0o4600, 0o2755, 0o4604);
        // 0701 already has other-execute; only other-read is added.
        check("otherexec", 0o0701, 0o0600, 0o0705, 0o0604);

        let _ = fs::remove_dir_all(&base);
    }

    /// An already-relaxed config is left completely untouched.
    #[test]
    #[cfg(unix)]
    fn repair_system_config_permissions_leaves_relaxed_modes_alone() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("greggd_test_repair_relaxed_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("greggd.toml");
        fs::write(&path, "name = \"greggd\"\n").unwrap();
        // Deliberately unusual but already other-readable: the predicate must
        // not fire, so even the other-write bit survives.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o757)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();

        repair_system_config_permissions(&path).unwrap();

        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o666
        );
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o757
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Direct restart must validate the selected config before any control
    /// socket stop side effect: a malformed config fails without contacting
    /// the daemon.
    #[cfg(unix)]
    #[test]
    fn restart_direct_validates_config_before_contacting_control_socket() {
        use std::os::unix::net::UnixListener;

        let dir =
            std::env::temp_dir().join(format!("greggd_test_restart_order_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config = dir.join("greggd.toml");
        fs::write(&config, "not = [valid").unwrap();
        let socket = crate::control::primary_control_path(&config)
            .expect("temp config path has a primary control socket");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();

        let error = restart_cron_direct(Path::new("/usr/local/bin/greggd"), &config, true)
            .expect_err("malformed config must fail restart");
        assert!(
            error.to_string().contains("failed to load restart config"),
            "{error}"
        );
        assert!(
            matches!(listener.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock),
            "config validation must precede control-socket stop"
        );

        drop(listener);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Both direct-restart permission branches name the same exact rerun,
    /// with the selected config quoted when it must be passed.
    #[cfg(unix)]
    #[test]
    fn direct_restart_permission_hint_quotes_explicit_config_with_spaces() {
        let exe = Path::new("/opt/My Tools/greggd");
        let cfg = Path::new("/opt/My Tools/custom config.toml");
        assert_eq!(
            direct_restart_rerun_command(exe, cfg, true),
            "sudo '/opt/My Tools/greggd' --config '/opt/My Tools/custom config.toml' restart"
        );
        assert_eq!(
            direct_restart_rerun_command(exe, &Config::default_path(), false),
            "sudo '/opt/My Tools/greggd' restart"
        );
    }
}
