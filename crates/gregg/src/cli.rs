//! CLI argument parsing and subcommand dispatch for `gregg`.
//!
//! Uses `clap` derive macros for structured argument parsing. Each
//! subcommand has a stable help message and returns a meaningful exit code.

use std::fmt;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::config::{
    Config, ConfigError, ConfigStore, EggpoolEntry, EggpoolScheme, MAX_EGGPOOL_NAME_LEN,
    MAX_ENV_NAME_LEN,
};
use crate::eggpool_endpoint::{EggpoolEndpointError, EggpoolEndpointSpec};
use crate::endpoint::{EndpointError, EndpointSpec};

/// Compact keyboard-first terminal monitor for multiple remote systems.
#[derive(Parser)]
#[command(
    name = "gregg",
    version,
    about = "Compact terminal monitor for remote system metrics",
    long_about = "gregg polls configured greggd endpoints and renders each system \
                  in a compact five-row base block. Without a subcommand, it starts the TUI. \
                  Subcommands manage the persistent endpoint configuration."
)]
pub struct Cli {
    /// Path to the configuration file.
    #[arg(
        long,
        short = 'c',
        global = true,
        help = "Path to the TOML configuration file",
        value_name = "PATH"
    )]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Available subcommands.
#[derive(Subcommand)]
pub enum Command {
    /// Print the client version.
    Version,
    /// Add a monitored endpoint.
    ///
    /// Parses the endpoint, optionally extracts a `nickname@` prefix,
    /// requires an explicit port, assigns a stable UUID, and appends
    /// the entry to the configuration. Exact duplicates are rejected
    /// unless `--replace` is set.
    ///
    /// The add path accepts the following forms:
    ///
    /// ```text
    /// gregg add 192.168.182.146:11310
    /// gregg add server.local:11310
    /// gregg add [fd00::10]:11310
    /// gregg add http://server.local:11310/
    /// gregg add deadpool@192.168.182.146:11310
    /// gregg add deadpool@server.local:11310
    /// gregg add deadpool@http://server.local:11310/
    /// ```
    ///
    /// The last form (`nickname@` plus HTTP URL) is accepted: nickname
    /// becomes the display name, URL contributes only host:port.
    /// Forms that omit the port (`gregg add 192.168.182.146`,
    /// `gregg add host`, `gregg add ::1`, `gregg add http://host/`)
    /// are rejected. Supplying both `nickname@host:port` and `--name`
    /// is also rejected.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg add 192.168.182.146:11310
    /// gregg add macmini.local:11310 --name "Mac Mini"
    /// gregg add deadpool@10.0.0.5:8080
    /// gregg add 10.0.0.5:8080 --replace
    /// ```
    Add {
        /// Endpoint in `host:port`, bracketed IPv6, HTTP URL, or
        /// `nickname@host:port` form. The port is mandatory.
        endpoint: String,
        /// Optional display name for this endpoint.
        ///
        /// Mutually exclusive with the inline `nickname@host:port`
        /// nickname syntax.
        #[arg(long)]
        name: Option<String>,
        /// Replace an existing endpoint with the same host:port.
        #[arg(long)]
        replace: bool,
    },
    /// List all configured endpoints.
    ///
    /// Prints one endpoint per line in stable insertion order. With `--json`,
    /// emits a machine-readable JSON array.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg list
    /// gregg list --json
    /// ```
    List {
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Remove one or more monitored endpoints.
    ///
    /// Use host only to remove all entries for that host (regardless of port),
    /// or host:port to remove a specific endpoint.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg remove 192.168.1.8
    /// gregg remove 10.0.0.5:8080
    /// ```
    Remove {
        /// Endpoint to remove. Use host only to remove all entries for that host,
        /// or host:port to remove a specific endpoint.
        endpoint: String,
    },
    /// Set the global polling interval in seconds.
    ///
    /// Persists the interval to the configuration file. Does not trigger an
    /// immediate poll. Valid range is 1..=3600.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg refresh 5
    /// gregg refresh 30
    /// ```
    Refresh {
        /// Refresh interval in seconds (1-3600).
        #[arg(value_parser = clap::value_parser!(u64).range(1..=3600))]
        seconds: u64,
    },
    /// Open the configuration file in an editor.
    ///
    /// Resolves the editor from `$VISUAL`, `$EDITOR`, then fallbacks.
    /// On Unix: `hx`, `vim`, `vi`. On Windows: `hx`, `code`, `notepad`.
    /// Validates the file after the editor exits.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg edit
    /// gregg --config /tmp/test.toml edit
    /// ```
    Edit,
    /// Update the gregg binary to the latest stable crates.io version.
    ///
    /// The updater uses crates.io as the version authority and downloads the
    /// exact tagged GitHub Release asset when available. Checksum and
    /// candidate `version` are verified before any replacement. If no
    /// prebuilt asset exists for the current host (HTTP 404), Cargo is used
    /// as a fallback when available. A checksum or version mismatch is a
    /// hard error and does not fall back to Cargo. No `sudo` is invoked
    /// internally; rerun with `sudo gregg update` when the install location
    /// requires it (e.g., `/usr/local/bin`).
    Update,
    /// Uninstall the gregg client binary.
    ///
    /// Removes only the exact invoked executable; a sibling `greggd`
    /// binary sharing the install directory is never touched, and install
    /// directories are never removed recursively. Configuration is
    /// preserved by default; `--purge` additionally removes the resolved
    /// client config file. `--dry-run` prints the exact resources that
    /// would be removed without mutating anything. There is no interactive
    /// prompt; invoking `uninstall` is the explicit destructive action.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg uninstall --dry-run
    /// gregg uninstall
    /// gregg uninstall --purge
    /// ```
    Uninstall {
        /// Print the exact resources that would be removed without
        /// stopping, mutating, or deleting anything.
        #[arg(long)]
        dry_run: bool,
        /// Also remove the resolved client config file (destructive).
        /// Without this flag configuration is preserved.
        #[arg(long)]
        purge: bool,
    },
    /// Manage the optional `EggPool` statistics endpoint.
    Eggpool {
        #[command(subcommand)]
        command: EggpoolCommand,
    },
    /// Manage the per-configuration Gregg client daemon.
    ///
    /// The client daemon owns all remote polling for one configuration file
    /// and serves TUI windows over a same-user local endpoint. Bare `gregg`
    /// attaches to it; these commands are for running and inspecting it
    /// directly.
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
}

/// `gregg daemon` subcommands.
#[derive(Subcommand)]
pub enum DaemonCommand {
    /// Run the client daemon in the foreground.
    ///
    /// This is the supervisor-facing entry point: it never forks or
    /// self-daemonizes, so its lifetime is exactly its parent's. Both the
    /// default configuration and an explicit `--config` are supported, and two
    /// different configurations never share a daemon.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg daemon run
    /// gregg --config /tmp/team.toml daemon run
    /// ```
    Run,
    /// Report whether a matching client daemon is running.
    ///
    /// Read-only and bounded. Identity is established by completing the local
    /// protocol handshake, not by looking for a process name or a PID file, so
    /// the answer cannot be a guess about some unrelated process.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg daemon status
    /// gregg --config /tmp/team.toml daemon status
    /// ```
    Status,
    /// Stop the matching client daemon.
    ///
    /// Only a positively identified daemon for this same configuration is
    /// stopped. Two configurations can never stop each other. Returns once the
    /// endpoint is actually gone, not merely once the request was accepted.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg daemon stop
    /// ```
    Stop,
    /// Restart the matching client daemon.
    ///
    /// Stops the identified owned daemon and starts a fresh one with the
    /// current executable. A daemon that was not running is simply started,
    /// which is what a user startup manager wants to guarantee liveness.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg daemon restart
    /// ```
    Restart,
    /// User-scoped startup for the matching client daemon.
    ///
    /// Never creates a system service, never needs root, and never guesses
    /// which user owns a config.
    Startup {
        #[command(subcommand)]
        command: DaemonStartupCommand,
    },
}

/// `gregg daemon startup` subcommands.
#[derive(Subcommand)]
pub enum DaemonStartupCommand {
    /// Register a user-scoped startup entry for this config.
    ///
    /// Writes one artifact inside the calling user's own home and asks that
    /// manager to start it:
    ///
    /// - Linux: a `systemctl --user` unit, falling back to a managed user
    ///   crontab watchdog when user systemd is unavailable.
    /// - macOS: a `~/Library/LaunchAgents` agent, not
    ///   `/Library/LaunchDaemons`.
    /// - Windows: a current-user Startup-folder entry, not `LocalService` SCM.
    ///
    /// A registration that would overwrite someone else's entry is refused. A
    /// failure prints the exact `instructions` output rather than leaving a
    /// half-registered daemon, and the binary itself stays usable either way:
    /// bare `gregg` lazily starts the daemon regardless.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg daemon startup install
    /// gregg --config /tmp/team.toml daemon startup install
    /// ```
    Install,
    /// Print what `install` would do, without changing anything.
    ///
    /// Read-only and always actionable. This is the exact text the installer
    /// prints when its own registration attempt could not be completed.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg daemon startup instructions
    /// ```
    Instructions,
    /// Remove the startup registration for this config.
    ///
    /// Only an artifact that is provably Gregg's is removed. A foreign entry, or
    /// one that cannot be parsed, is reported and left exactly as it was:
    /// "I could not read it" is not a licence to delete it.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg daemon startup remove
    /// ```
    Remove,
    /// Report the current startup registration for this config.
    ///
    /// Read-only. Prints the method, the artifact path, and whether it is
    /// present, and whether it is provably Gregg's.
    ///
    /// # Examples
    ///
    /// ```text
    /// gregg daemon startup status
    /// ```
    Status,
}

/// `EggPool` configuration commands.
#[derive(Subcommand)]
pub enum EggpoolCommand {
    /// Add the one supported `EggPool` endpoint (default port 11300).
    Add {
        /// `EggPool` host, host:port, \[IPv6\]:port, or bare IPv6.
        endpoint: String,
        /// Optional display name (maximum 128 bytes).
        #[arg(long)]
        name: Option<String>,
        /// Use HTTPS instead of HTTP.
        #[arg(long)]
        https: bool,
        /// Environment-variable name containing the API key; only the name is stored.
        #[arg(long)]
        api_key_env: Option<String>,
        /// Replace the current `EggPool` entry.
        #[arg(long)]
        replace: bool,
    },
    /// List the configured `EggPool` endpoint, if present.
    List {
        /// Output a JSON array.
        #[arg(long)]
        json: bool,
    },
    /// Remove the configured `EggPool` endpoint.
    Remove {
        /// `EggPool` host or host:port. Host-only matching ignores the port.
        endpoint: String,
    },
}

/// Exit codes returned by gregg commands.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ExitCode {
    Success = 0,
    /// Configuration error (invalid, missing, or unwritable).
    ConfigError = 1,
    /// Endpoint parse or validation error.
    EndpointError = 2,
    /// The requested operation could not be completed.
    OperationError = 3,
    /// The config file or requested client daemon was not found.
    NotFound = 4,
    /// Editor could not be launched.
    EditorError = 5,
    /// The client-daemon status probe could not determine whether a daemon is running.
    DaemonStatusUncertain = 6,
}

/// Definite absence: no client daemon is running for this configuration.
///
/// Only a status probe that completed and proved plain absence produces this;
/// an ambiguous probe produces [`DaemonStatusUncertain`] and therefore a
/// different exit code.
#[derive(Debug, thiserror::Error)]
#[error("gregg daemon status: no client daemon is running for this config at {endpoint}")]
pub struct DaemonAbsent {
    /// The endpoint that was checked.
    pub endpoint: PathBuf,
}

/// The client-daemon status probe could not determine whether a daemon is running.
#[derive(Debug, thiserror::Error)]
#[error("gregg daemon status: could not determine whether a client daemon is running: {detail}")]
pub struct DaemonStatusUncertain {
    /// The underlying diagnostic.
    pub detail: String,
}

/// Classify an error returned by [`dispatch`] into the process exit code.
///
/// Keeping the mapping here makes the exit-code contract testable without
/// spawning the binary.
#[must_use]
pub fn exit_code_for_error(error: &(dyn std::error::Error + 'static)) -> ExitCode {
    if let Some(ce) = error.downcast_ref::<ConfigError>() {
        ExitCode::from(ce)
    } else if let Some(ee) = error.downcast_ref::<EndpointError>() {
        ExitCode::from(ee)
    } else if let Some(ee) = error.downcast_ref::<EggpoolEndpointError>() {
        ExitCode::from(ee)
    } else if error.downcast_ref::<DaemonAbsent>().is_some() {
        ExitCode::NotFound
    } else if error.downcast_ref::<DaemonStatusUncertain>().is_some() {
        ExitCode::DaemonStatusUncertain
    } else {
        // Uninstall permission failures surface as operational errors with the
        // exact elevated rerun already in the message.
        ExitCode::OperationError
    }
}

impl From<&ConfigError> for ExitCode {
    fn from(e: &ConfigError) -> Self {
        match e {
            ConfigError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
                Self::NotFound
            }
            ConfigError::Io { .. }
            | ConfigError::Parse { .. }
            | ConfigError::Validation(_)
            | ConfigError::AtomicWrite { .. } => Self::ConfigError,
            ConfigError::LockPoisoned | ConfigError::LockTimeout { .. } => Self::OperationError,
            ConfigError::EditorFailed { .. } => Self::EditorError,
        }
    }
}

impl From<&EndpointError> for ExitCode {
    fn from(_: &EndpointError) -> Self {
        Self::EndpointError
    }
}

impl From<&EggpoolEndpointError> for ExitCode {
    fn from(_: &EggpoolEndpointError) -> Self {
        Self::EndpointError
    }
}

/// Resolve the config path: explicit `--config` or platform default.
#[must_use]
pub fn resolve_config_path(explicit: Option<&PathBuf>) -> PathBuf {
    let path = explicit.cloned().unwrap_or_else(Config::default_path);
    if path.is_absolute() {
        path
    } else {
        // One absolute spelling keeps ConfigStore, the daemon identity, and
        // startup artifacts agreeing even when a process changes directories.
        std::path::absolute(&path).unwrap_or(path)
    }
}

/// Dispatch a subcommand.
///
/// # Errors
///
/// Returns a boxed error if the command fails.
pub fn dispatch(command: &Command, store: &ConfigStore) -> Result<(), Box<dyn std::error::Error>> {
    let result = dispatch_inner(command, store);
    // A successful mutation nudges a running daemon. Doing it here rather
    // than at each command's success return means a new mutating command
    // cannot forget, and a failing command never notifies.
    if result.is_ok() && mutates_config(command) {
        notify_running_daemon(store);
    }
    result
}

/// Whether this command can change the configuration file.
fn mutates_config(command: &Command) -> bool {
    match command {
        Command::Add { .. } | Command::Remove { .. } | Command::Refresh { .. } | Command::Edit => {
            true
        }
        Command::Eggpool { command } => matches!(
            command,
            EggpoolCommand::Add { .. } | EggpoolCommand::Remove { .. }
        ),
        Command::Version
        | Command::List { .. }
        | Command::Update
        | Command::Uninstall { .. }
        | Command::Daemon { .. } => false,
    }
}

fn dispatch_inner(
    command: &Command,
    store: &ConfigStore,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Command::Version => {
            println!("{}", version_string());
            Ok(())
        }
        Command::Add {
            endpoint,
            name,
            replace,
        } => cmd_add(store, endpoint, name.as_deref(), *replace),
        Command::List { json } => cmd_list(store, *json),
        Command::Remove { endpoint } => cmd_remove(store, endpoint),
        Command::Refresh { seconds } => cmd_refresh(store, *seconds),
        Command::Edit => cmd_edit(store),
        Command::Update => cmd_update(store),
        Command::Uninstall { dry_run, purge } => cmd_uninstall(store, *dry_run, *purge),
        Command::Eggpool { command } => dispatch_eggpool(command, store),
        Command::Daemon { command } => dispatch_daemon(command, store),
    }
}

/// Best-effort: ask a running client daemon to re-read the config file.
///
/// Called after a successful config mutation so a long-running daemon picks up
/// the change without the operator having to press `Ctrl-R`.
///
/// Every failure is silent, and that is the point. "No daemon is running" is
/// the overwhelmingly common case — a mutation from a script, a fresh install,
/// a config nobody has opened yet — and it must not turn a successful
/// `gregg add` into an error. A daemon that is running but wedged must not
/// block the mutation either, because the config file on disk is already
/// correct and the next explicit reload or restart will read it.
///
/// The notification is deliberately *not* a watcher: nothing observes the
/// config file, and nothing runs in the background waiting to. The daemon's
/// own reload boundary stays `Ctrl-R` plus these explicit nudges.
fn notify_running_daemon(store: &ConfigStore) {
    let identity = crate::clientd::ClientDaemonIdentity::for_path(store.path());
    let Ok(mut link) = crate::clientd::frontend::FrontendLink::connect(&identity.candidates())
    else {
        return;
    };
    if link.handshake(&identity, &version_string()).is_err() {
        return;
    }
    let _ = link.send(&crate::clientd::protocol::DaemonRequest::ReloadConfig { generation: 0 });
}

/// Map one client-daemon status probe result to the command's outcome.
///
/// Plain absence is [`DaemonAbsent`] (exit 4), an ambiguous probe is
/// [`DaemonStatusUncertain`] (exit 6), and a running daemon is success.
fn map_daemon_status(
    result: Result<crate::clientd::DaemonStatus, crate::clientd::AttachError>,
) -> Result<(), Box<dyn std::error::Error>> {
    match result {
        Ok(status) => {
            println!("{}", status.render());
            if status.running {
                Ok(())
            } else {
                Err(Box::new(DaemonAbsent {
                    endpoint: status.endpoint,
                }))
            }
        }
        Err(error) => Err(Box::new(DaemonStatusUncertain {
            detail: error.to_string(),
        })),
    }
}

/// The client daemon subcommands all need a runtime: they speak local IPC, and
/// [`ipc`] is synchronous socket code that must run outside the async poll
/// paths the daemon itself drives.
fn dispatch_daemon(
    command: &DaemonCommand,
    store: &ConfigStore,
) -> Result<(), Box<dyn std::error::Error>> {
    let identity = crate::clientd::ClientDaemonIdentity::for_path(store.path());
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let detail = format!("failed to start runtime: {error}");
            if matches!(command, DaemonCommand::Status) {
                return Err(Box::new(DaemonStatusUncertain { detail }));
            }
            return Err(format!("error: {detail}").into());
        }
    };
    match command {
        DaemonCommand::Run => {
            // A stop request and a supervisor signal are the same thing to this
            // process: unwind the engine loop, unlink the endpoint, exit.
            let cancel = tokio_util::sync::CancellationToken::new();
            runtime
                .block_on(async {
                    let daemon = crate::clientd::run_daemon(
                        ConfigStore::new(store.path().to_path_buf()),
                        identity,
                        cancel.clone(),
                    );
                    tokio::pin!(daemon);
                    tokio::select! {
                        result = &mut daemon => result,
                        () = shutdown_signal() => {
                            // Await the daemon instead of abandoning it. It owns
                            // the whole teardown — cancelling the worker tasks,
                            // interrupting the parked accept wait, unlinking the
                            // endpoint — and dropping its future here on signal
                            // would skip every one of those, leaving a process
                            // that acknowledged a stop and then hung.
                            cancel.cancel();
                            daemon.await
                        }
                    }
                })
                .map_err(|error| -> Box<dyn std::error::Error> { Box::new(error) })
        }
        DaemonCommand::Status => {
            map_daemon_status(runtime.block_on(crate::clientd::daemon::status(&identity)))
        }
        DaemonCommand::Stop => {
            runtime.block_on(crate::clientd::daemon::stop(&identity, &version_string()))?;
            Ok(())
        }
        DaemonCommand::Restart => {
            runtime.block_on(crate::clientd::restart(store))?;
            println!("client daemon {} restarted", identity.id());
            Ok(())
        }
        DaemonCommand::Startup { command } => dispatch_daemon_startup(command, store),
    }
}

/// `gregg daemon startup` needs no async runtime at all: every step is a file
/// write or a bounded manager call, both synchronous by design so a hung manager
/// cannot be parked on a task nobody awaits.
fn dispatch_daemon_startup(
    command: &DaemonStartupCommand,
    store: &ConfigStore,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::clientd::startup;

    let identity = crate::clientd::ClientDaemonIdentity::for_path(store.path());
    let executable = std::env::current_exe()?;
    let target = startup::StartupTarget::new(&executable, store.path(), identity.id());
    let method = startup::method_for(std::env::consts::OS, startup::user_systemd_available());

    match command {
        DaemonStartupCommand::Install => match startup::install_with(&target, method) {
            Ok(installed) => {
                println!(
                    "registered {} startup for {} at {}",
                    installed.method,
                    identity.id(),
                    installed.artifact.display()
                );
                if !installed.started {
                    println!("start it now with: gregg daemon restart");
                }
                Ok(())
            }
            Err(error) => {
                // The binary is still installed and usable either way (bare
                // `gregg` lazily starts the daemon), but registration failed:
                // return an operational error so scripts and installers see a
                // nonzero exit while the message carries the exact instructions.
                Err(Box::new(std::io::Error::other(
                    startup::install_failure_message(&error, method, &target),
                )))
            }
        },
        DaemonStartupCommand::Instructions => {
            print!("{}", startup::render_instructions(method, &target));
            Ok(())
        }
        DaemonStartupCommand::Status => {
            for entry in startup::inspect_all(&target) {
                println!(
                    "client daemon startup: method {}, artifact {}",
                    entry.method,
                    entry.step.artifact.display()
                );
                println!("  state: {}", describe_action(entry.step.action));
            }
            Ok(())
        }
        DaemonStartupCommand::Remove => {
            let outcome = startup::uninstall_all(&target);
            for removal in &outcome.removals {
                if let Some(error) = &removal.error {
                    println!(
                        "failed to remove Gregg's {} startup entry at {}: {error}",
                        removal.method,
                        removal.step.artifact.display()
                    );
                    continue;
                }
                println!(
                    "{}",
                    match removal.step.action {
                        startup::UninstallAction::RemoveOwned => format!(
                            "removed Gregg's {} startup entry at {}",
                            removal.method,
                            removal.step.artifact.display()
                        ),
                        startup::UninstallAction::AlreadyAbsent =>
                            format!("no Gregg {} startup entry was registered", removal.method),
                        startup::UninstallAction::PreservedForeign => format!(
                            "{} is not a Gregg entry and was left in place",
                            removal.step.artifact.display()
                        ),
                        startup::UninstallAction::PreservedUnknown => format!(
                            "{} could not be parsed as a Gregg entry and was left in place",
                            removal.step.artifact.display()
                        ),
                    }
                );
            }
            if let Some(error) = outcome.first_error {
                return Err(Box::new(error));
            }
            Ok(())
        }
    }
}

fn describe_action(action: crate::clientd::startup::UninstallAction) -> &'static str {
    use crate::clientd::startup::UninstallAction;
    match action {
        UninstallAction::AlreadyAbsent => "not registered",
        UninstallAction::RemoveOwned => "registered and owned by this executable",
        UninstallAction::PreservedForeign => "present, but not Gregg's (preserved)",
        UninstallAction::PreservedUnknown => "present, but ownership unprovable (preserved)",
    }
}

/// Wait for the signals that mean "stop cleanly".
///
/// `Ctrl-C` and `SIGTERM` are the ordinary ways a supervisor or a user ends a
/// foreground daemon. There is deliberately no self-daemonization: the process
/// lifetime is the supervisor's decision, not this process's.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            // Without a SIGTERM stream the process can still be ended with
            // Ctrl-C, which is enough to unwind cleanly.
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Return the compile-time version rendered for the client binary.
#[must_use]
pub fn version_string() -> String {
    format!("gregg {}", env!("CARGO_PKG_VERSION"))
}

fn dispatch_eggpool(
    command: &EggpoolCommand,
    store: &ConfigStore,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        EggpoolCommand::Add {
            endpoint,
            name,
            https,
            api_key_env,
            replace,
        } => cmd_eggpool_add(
            store,
            endpoint,
            name.as_deref(),
            *https,
            api_key_env.as_deref(),
            *replace,
        ),
        EggpoolCommand::List { json } => cmd_eggpool_list(store, *json),
        EggpoolCommand::Remove { endpoint } => cmd_eggpool_remove(store, endpoint),
    }
}

fn cmd_eggpool_add(
    store: &ConfigStore,
    endpoint_str: &str,
    name: Option<&str>,
    https: bool,
    api_key_env: Option<&str>,
    replace: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let spec = EggpoolEndpointSpec::parse(endpoint_str)?;
    if let Some(name) = name {
        validate_eggpool_name(name)?;
    }
    if let Some(value) = api_key_env {
        validate_eggpool_env(value)?;
    }
    let entry = EggpoolEntry {
        id: uuid::Uuid::new_v4().to_string(),
        host: spec.host,
        port: spec.port,
        scheme: if https {
            EggpoolScheme::Https
        } else {
            EggpoolScheme::Http
        },
        name: name.map(str::to_owned),
        api_key_env: api_key_env.map(str::to_owned),
    };
    store.mutate(|config| {
        if config.eggpool.is_some() && !replace {
            return Err(ConfigError::Validation(vec![
                crate::config::ConfigViolation::EggpoolAlreadyConfigured,
            ]));
        }
        // On `--replace`, keep the existing stable ID instead of minting a
        // new one: selection and memoization keys stay stable.
        if replace {
            if let Some(existing) = config.eggpool.as_ref() {
                let mut entry = entry;
                entry.id.clone_from(&existing.id);
                config.eggpool = Some(entry);
                return Ok(());
            }
        }
        config.eggpool = Some(entry);
        Ok(())
    })?;
    eprintln!("added EggPool endpoint");
    Ok(())
}

fn cmd_eggpool_list(store: &ConfigStore, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let config = store.load_or_default()?;
    if json {
        let entries = config.eggpool.into_iter().collect::<Vec<_>>();
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else if let Some(entry) = config.eggpool {
        let label = entry.name.as_deref().unwrap_or("EggPool");
        let auth = entry
            .api_key_env
            .as_deref()
            .map_or(String::new(), |env| format!("  auth-env={env}"));
        println!("{label}  {}{auth}", entry.display_address());
    }
    Ok(())
}

fn cmd_eggpool_remove(
    store: &ConfigStore,
    endpoint_str: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let spec = EggpoolEndpointSpec::parse(endpoint_str)?;
    let removed = store.mutate_with_result(|config| {
        let matches = config.eggpool.as_ref().is_some_and(|entry| {
            entry.host.eq_ignore_ascii_case(&spec.host)
                && (!spec.port_was_explicit || entry.port == spec.port)
        });
        if matches {
            config.eggpool = None;
            Ok(true)
        } else {
            Ok(false)
        }
    })?;
    if removed {
        eprintln!("removed EggPool endpoint");
    } else {
        eprintln!("no matching EggPool endpoint found: {endpoint_str}");
    }
    Ok(())
}

fn validate_eggpool_name(name: &str) -> Result<(), ConfigError> {
    let trimmed = name.trim();
    let reason = if trimmed.is_empty() {
        Some("name is empty".to_string())
    } else if trimmed != name {
        Some("name must not have surrounding whitespace".to_string())
    } else if name.len() > MAX_EGGPOOL_NAME_LEN {
        Some(format!(
            "name exceeds maximum length of {MAX_EGGPOOL_NAME_LEN}"
        ))
    } else {
        None
    };
    reason.map_or(Ok(()), |reason| {
        Err(ConfigError::Validation(vec![
            crate::config::ConfigViolation::InvalidEggpoolName { reason },
        ]))
    })
}

fn validate_eggpool_env(value: &str) -> Result<(), ConfigError> {
    let valid = !value.is_empty()
        && value.len() <= MAX_ENV_NAME_LEN
        && value
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(ConfigError::Validation(vec![
            crate::config::ConfigViolation::InvalidEggpoolApiKeyEnv {
                value: value.to_string(),
                reason: "name must match [A-Za-z_][A-Za-z0-9_]* and be at most 128 bytes"
                    .to_string(),
            },
        ]))
    }
}

/// Add a host to the configuration.
///
/// This is **the same code path `gregg add` takes** — the same endpoint
/// grammar, the same whole-config validation, the same lock and the same
/// atomic write — exposed on its own so that a frontend can reach it without
/// linking the whole command dispatcher.
///
/// The reason it is separate is a measured one. `dispatch` also reaches the
/// daemon commands, and the daemon reaches the HTTP client and its TLS
/// stack, so a GUI that called `dispatch` linked all of that into its binary
/// for two commands that never touch it. Calling the narrow entry point keeps
/// the rules and drops the weight.
///
/// Unlike [`dispatch`], this does **not** nudge a running daemon. A frontend
/// that is attached to a daemon asks that daemon to reload through its own
/// connection; a caller with no daemon is not worse off, because the
/// configuration on disk is already correct.
///
/// # Errors
///
/// Returns the reason the host was not added: a malformed endpoint, a
/// duplicate, or a configuration that does not validate.
pub fn add_host(
    store: &ConfigStore,
    endpoint: &str,
    name: Option<&str>,
    replace: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    cmd_add(store, endpoint, name, replace)
}

/// Remove a host from the configuration.
///
/// This is **the same code path `gregg remove` takes**, on the same terms as
/// [`add_host`].
///
/// # Errors
///
/// Returns the reason the host was not removed.
pub fn remove_host(store: &ConfigStore, endpoint: &str) -> Result<(), Box<dyn std::error::Error>> {
    cmd_remove(store, endpoint)
}

/// Point a configured host at a different endpoint in one transaction.
///
/// The new endpoint is added and the old one removed inside one
/// [`ConfigStore::mutate_with_result`] call, so a refusal — a malformed
/// endpoint, a target that is already configured, a source that is not — or a
/// failed validation or write leaves the configuration byte-identical. There is
/// no intermediate state in which both endpoints are configured.
///
/// The target is added with `replace = false`: colliding with another host is
/// a refusal, not a silent rename of that host.
///
/// # Errors
///
/// Returns the reason the host was not replaced.
pub fn replace_host(
    store: &ConfigStore,
    from: &str,
    to: &str,
    name: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let remove = parse_remove_request(from)?;
    let add = parse_add_request(to, name)?;
    let result = store.mutate_with_result(|config| {
        // The transaction's own refusal is carried through
        // [`ConfigError::AtomicWrite`] with
        // [`crate::config::AtomicWriteError::VerificationFailed`]:
        // `mutate_with_result`'s closure must return a `ConfigError`, and
        // that variant is the one that carries a caller-supplied reason
        // verbatim. Returning `Err` here skips validation and the write, so
        // the file stays untouched.
        if count_matching(config, &remove) == 0 {
            return Err(ConfigError::AtomicWrite {
                path: store.path().to_path_buf(),
                source: crate::config::AtomicWriteError::VerificationFailed(format!(
                    "{from} is not configured; nothing was replaced"
                )),
            });
        }
        add_request_to_config(config, &add, false)?;
        let removed = remove_request_from_config(config, &remove);
        let added_present = config
            .systems
            .iter()
            .any(|s| s.port == add.port && s.host.eq_ignore_ascii_case(&add.host));
        let source_present = config.systems.iter().any(|s| matches_remove(s, &remove));
        if removed == 0 || !added_present || source_present {
            return Err(ConfigError::AtomicWrite {
                path: store.path().to_path_buf(),
                source: crate::config::AtomicWriteError::VerificationFailed(format!(
                    "{from} could not be replaced by {to}; nothing was written"
                )),
            });
        }
        Ok(())
    });

    match result {
        Ok(()) => Ok(()),
        Err(e) => Err(Box::new(e)),
    }
}

fn cmd_add(
    store: &ConfigStore,
    endpoint_str: &str,
    name: Option<&str>,
    replace: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let request = parse_add_request(endpoint_str, name)?;
    let result =
        store.mutate_with_result(|config| add_request_to_config(config, &request, replace));

    match result {
        Ok(()) => {
            eprintln!("added endpoint {endpoint_str}");
            Ok(())
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Parse one `add` request: the endpoint with its explicit port, and the
/// configured name it carries.
fn parse_add_request(endpoint_str: &str, name: Option<&str>) -> Result<AddRequest, EndpointError> {
    let target = parse_add_target(endpoint_str)?;

    if let (Some(_), Some(_)) = (target.name.as_deref(), name) {
        return Err(EndpointError::AmbiguousName {
            input: endpoint_str.to_string(),
        });
    }

    if !target.endpoint.port_was_explicit {
        return Err(EndpointError::ExplicitPortRequired);
    }

    let final_name = target
        .name
        .clone()
        .or_else(|| name.map(std::string::ToString::to_string));

    if let Some(final_name) = final_name.as_deref() {
        crate::endpoint::validate_name(final_name)?;
    }

    Ok(AddRequest {
        host: target.endpoint.host,
        port: target.endpoint.port,
        name: final_name,
    })
}

/// Add one parsed request to a configuration in memory.
///
/// The caller owns the transaction: this only edits `config`; validation and
/// the atomic write happen when the enclosing mutation returns.
fn add_request_to_config(
    config: &mut Config,
    request: &AddRequest,
    replace: bool,
) -> Result<(), ConfigError> {
    let host = request.host.clone();
    let port = request.port;

    // Check for exact duplicate. DNS comparison is case-insensitive
    // (RFC 1035), matching `Config::validate` and `Endpoint::matches_host`.
    let existing = config
        .systems
        .iter()
        .enumerate()
        .find(|(_, s)| s.port == port && s.host.eq_ignore_ascii_case(&host))
        .map(|(idx, s)| (idx, s.id.clone()));

    if let Some((idx, existing_id)) = existing {
        if replace {
            // Preserve the stable ID and fleet position like EggPool
            // `--replace` so selection, memoization, and poll state
            // survive a replace instead of resetting.
            let entry = crate::config::SystemEntry {
                id: existing_id,
                host,
                port,
                name: request.name.clone(),
            };
            config.systems[idx] = entry;
            return Ok(());
        }
        return Err(ConfigError::Validation(vec![
            crate::config::ConfigViolation::DuplicateAddress {
                address: crate::endpoint::display_address(&host, port),
            },
        ]));
    }

    let entry = crate::config::SystemEntry {
        id: uuid::Uuid::new_v4().to_string(),
        host,
        port,
        name: request.name.clone(),
    };
    config.systems.push(entry);

    Ok(())
}

/// Parse the input accepted by `gregg add`.
///
/// Returns the optional configured name alongside the parsed endpoint
/// specification. Inline `nickname@host:port` syntax is extracted only
/// when the full input is **not** an HTTP URL, so HTTP URL credentials
/// remain rejected and never reinterpreted as a nickname.
///
/// # Errors
///
/// Returns [`EndpointError`] when the endpoint parser rejects the input,
/// when the inline nickname fails [`crate::endpoint::validate_name`], or when the
/// remainder contains `@` after the nickname split.
fn parse_add_target(input: &str) -> Result<AddTarget, EndpointError> {
    let trimmed = input.trim();

    // If the *full* input starts as an HTTP URL, do not attempt
    // nickname extraction. This preserves the existing credential
    // rejection for `http://user:password@host:port/` and forwards
    // missing-port URLs to the explicit-port check.
    if looks_like_http_url(trimmed) {
        let spec = EndpointSpec::parse_add_input(trimmed)?;
        return Ok(AddTarget {
            name: None,
            endpoint: spec,
        });
    }

    if let Some((nick, rest)) = trimmed.split_once('@') {
        if rest.contains('@') {
            // `a@b@c` style is ambiguous: refuse rather than guess.
            return Err(EndpointError::MultipleAtSeparators {
                input: trimmed.to_string(),
            });
        }
        let nick = nick.trim();
        if nick.is_empty() {
            return Err(EndpointError::InvalidName {
                reason: "nickname prefix is empty".to_string(),
            });
        }
        crate::endpoint::validate_name(nick)?;
        let spec = EndpointSpec::parse_add_input(rest)?;
        return Ok(AddTarget {
            name: Some(nick.to_string()),
            endpoint: spec,
        });
    }

    let spec = EndpointSpec::parse_add_input(trimmed)?;
    Ok(AddTarget {
        name: None,
        endpoint: spec,
    })
}

fn looks_like_http_url(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

#[derive(Debug)]
struct AddTarget {
    name: Option<String>,
    endpoint: EndpointSpec,
}

/// One parsed `add` request, ready to be applied to a configuration.
#[derive(Debug)]
struct AddRequest {
    host: String,
    port: u16,
    name: Option<String>,
}

/// One parsed `remove` request, ready to be applied to a configuration.
#[derive(Debug)]
struct RemoveRequest {
    host: String,
    /// The exact port when the input named one; `None` means host-wide.
    port: Option<u16>,
}

/// Parse the input accepted by `gregg remove`.
fn parse_remove_request(endpoint_str: &str) -> Result<RemoveRequest, EndpointError> {
    // `remove` takes a stored host on its own, so a bare IPv6 literal is read
    // as that host rather than as the ambiguous `ipv6:port` shape: the host
    // `gregg add [2001:db8::1:2]:11310` stored is removable by the very string
    // in the config. `add` keeps the stricter parse, where the ambiguity has to
    // be an error rather than a guess.
    let spec = EndpointSpec::parse_host_only(endpoint_str)?;
    Ok(RemoveRequest {
        host: spec.host,
        port: spec.port_was_explicit.then_some(spec.port),
    })
}

/// Whether one configured host is what a remove request names.
fn matches_remove(system: &crate::config::SystemEntry, request: &RemoveRequest) -> bool {
    system.host.eq_ignore_ascii_case(&request.host)
        && request.port.is_none_or(|port| system.port == port)
}

/// How many configured hosts a remove request names.
fn count_matching(config: &Config, request: &RemoveRequest) -> usize {
    config
        .systems
        .iter()
        .filter(|system| matches_remove(system, request))
        .count()
}

/// Remove the matching hosts from a configuration in memory.
///
/// Returns how many entries were removed.
fn remove_request_from_config(config: &mut Config, request: &RemoveRequest) -> usize {
    let original_len = config.systems.len();
    config
        .systems
        .retain(|system| !matches_remove(system, request));
    original_len - config.systems.len()
}

fn cmd_list(store: &ConfigStore, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let config = store.load_or_default()?;

    if json {
        let output = serde_json::to_string_pretty(&config.systems)?;
        println!("{output}");
    } else {
        if config.systems.is_empty() {
            // Print nothing for empty list.
            return Ok(());
        }
        for system in &config.systems {
            let ep = system.to_endpoint();
            println!("{ep}");
        }
    }

    Ok(())
}

fn cmd_remove(store: &ConfigStore, endpoint_str: &str) -> Result<(), Box<dyn std::error::Error>> {
    let request = parse_remove_request(endpoint_str)?;
    let result =
        store.mutate_with_result(|config| Ok(remove_request_from_config(config, &request)));

    match result {
        Ok(removed) => {
            if removed == 0 {
                eprintln!("no matching endpoint found: {endpoint_str}");
            } else {
                eprintln!("removed {removed} endpoint(s)");
            }
            Ok(())
        }
        Err(e) => Err(Box::new(e)),
    }
}

fn cmd_refresh(store: &ConfigStore, seconds: u64) -> Result<(), Box<dyn std::error::Error>> {
    store.mutate(|config| {
        config.refresh_seconds = seconds;
        Ok(())
    })?;
    eprintln!("refresh interval set to {seconds}s");
    Ok(())
}

fn cmd_edit(store: &ConfigStore) -> Result<(), Box<dyn std::error::Error>> {
    store.edit_transaction(|path| {
        // Resolve editor.
        let editor = resolve_editor().ok_or_else(|| ConfigError::EditorFailed {
            path: path.to_path_buf(),
            message: "no editor found; set $VISUAL or $EDITOR".to_string(),
        })?;

        // Launch editor on the temporary file (never the live file).
        let status =
            editor_command(&editor, path)?
                .status()
                .map_err(|e| ConfigError::EditorFailed {
                    path: path.to_path_buf(),
                    message: format!("failed to launch editor: {e}"),
                })?;

        if !status.success() {
            return Err(ConfigError::EditorFailed {
                path: path.to_path_buf(),
                message: format!("editor exited with status: {status}"),
            });
        }

        Ok(())
    })?;

    eprintln!("configuration validated successfully");
    Ok(())
}

fn cmd_update(store: &ConfigStore) -> Result<(), Box<dyn std::error::Error>> {
    // The client daemon is quiesced only if one is actually running
    // for this config, and only *after* the replacement candidate is fully
    // prepared and verified. Acquisition first, then stop, then relaunch --
    // never stop-then-discover-nothing-to-install.
    match crate::update::run_update_lifecycle(store) {
        Ok(outcome) => {
            println!("{outcome}");
            Ok(())
        }
        Err(e) => Err(Box::new(e)),
    }
}

fn cmd_uninstall(
    store: &ConfigStore,
    dry_run: bool,
    purge: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    // Probe the client daemon before planning: the plan has to say whether an
    // identified daemon is running, and it is the only place that decides the
    // order in which the daemon is stopped and the executable removed.
    let plan = crate::uninstall::plan_uninstall_probed(store.path(), purge, |config, _version| {
        let identity = crate::clientd::ClientDaemonIdentity::for_path(config);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| -> Box<dyn std::error::Error> {
                format!("failed to start runtime: {error}").into()
            })?;
        let status = runtime.block_on(crate::clientd::daemon::status(&identity))?;
        Ok(status.running)
    })?;
    if dry_run {
        println!("{}", plan.render());
        return Ok(());
    }
    match crate::uninstall::execute_plan(&plan, false) {
        Ok(()) => {
            if plan.cargo.is_some() {
                println!("uninstalled via Cargo");
            } else {
                println!("gregg uninstalled");
                if purge {
                    println!("configuration purged");
                } else {
                    println!("configuration preserved");
                }
            }
            Ok(())
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Build a direct editor command from a configured command string.
///
/// Whitespace separates arguments; single or double quotes group whitespace.
/// This is tokenization only: no shell, expansion, or command substitution is
/// performed. The file path is always appended as the final argument.
fn editor_command(
    editor: &str,
    path: &std::path::Path,
) -> Result<std::process::Command, ConfigError> {
    let tokens = split_editor_command(editor).map_err(|message| ConfigError::EditorFailed {
        path: path.to_path_buf(),
        message: format!("invalid editor command: {message}"),
    })?;
    let (program, args) = tokens
        .split_first()
        .ok_or_else(|| ConfigError::EditorFailed {
            path: path.to_path_buf(),
            message: "invalid editor command: command is empty".to_string(),
        })?;
    let mut command = std::process::Command::new(program);
    command.args(args).arg(path);
    Ok(command)
}

/// Split editor command text into argv without invoking a shell.
fn split_editor_command(editor: &str) -> Result<Vec<String>, &'static str> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut token_started = false;

    for character in editor.chars() {
        match quote {
            Some(delimiter) if character == delimiter => quote = None,
            Some(_) => token.push(character),
            None if character == '\'' || character == '"' => {
                quote = Some(character);
                token_started = true;
            }
            None if character.is_whitespace() => {
                if token_started {
                    tokens.push(std::mem::take(&mut token));
                    token_started = false;
                }
            }
            None => {
                token.push(character);
                token_started = true;
            }
        }
    }

    if quote.is_some() {
        return Err("unmatched quote");
    }
    if token_started {
        tokens.push(token);
    }
    if tokens.is_empty() {
        return Err("command is empty");
    }
    Ok(tokens)
}

/// Resolve the editor to use, checking $VISUAL, $EDITOR, then fallbacks.
///
/// On Unix, fallbacks are `hx`, `vim`, `vi` found via `PATH`.
/// On Windows, fallbacks are `hx`, `code`, `notepad` found via `PATH`
/// and `PATHEXT` extension resolution.
#[must_use]
pub fn resolve_editor() -> Option<String> {
    if let Ok(visual) = std::env::var("VISUAL") {
        let trimmed = visual.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    if let Ok(editor) = std::env::var("EDITOR") {
        let trimmed = editor.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    // Check fallbacks.
    #[cfg(windows)]
    {
        for fallback in &["hx", "code", "notepad"] {
            if executable_exists(fallback) {
                return Some((*fallback).to_string());
            }
        }
    }
    #[cfg(not(windows))]
    {
        for fallback in &["hx", "vim", "vi"] {
            if executable_exists(fallback) {
                return Some((*fallback).to_string());
            }
        }
    }
    None
}

/// Check whether an executable is available in `PATH`.
///
/// On both Unix and Windows, this searches `PATH` entries directly. Windows
/// also honours `PATHEXT` for extension resolution.
fn executable_exists(cmd: &str) -> bool {
    #[cfg(windows)]
    {
        executable_exists_windows(cmd)
    }
    #[cfg(not(windows))]
    {
        executable_exists_unix(cmd)
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn executable_exists_unix(cmd: &str) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let is_executable = |path: &std::path::Path| {
        if !path.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return false;
        }
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // The path is a valid NUL-free C string and access only reads the
        // kernel's execute permission result; it does not execute the file.
        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
    };

    let command_path = std::path::Path::new(cmd);
    if command_path.is_absolute() || cmd.contains('/') {
        return is_executable(command_path);
    }

    let Ok(path_var) = std::env::var("PATH") else {
        return false;
    };
    path_var
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(std::path::Path::new)
        .map(|dir| dir.join(cmd))
        .any(|path| is_executable(&path))
}

/// Windows-specific executable lookup using `PATH` and `PATHEXT`.
#[cfg(windows)]
fn executable_exists_windows(cmd: &str) -> bool {
    use std::path::PathBuf;

    // If the command is an absolute path, check it directly.
    if std::path::Path::new(cmd).is_absolute() {
        return std::path::Path::new(cmd).exists();
    }

    let path_ext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let extensions: Vec<String> = path_ext
        .split(';')
        .map(|e| e.trim().to_uppercase())
        .filter(|e| !e.is_empty())
        .collect();

    let Ok(path_var) = std::env::var("PATH") else {
        return false;
    };

    for dir in path_var.split(';') {
        let dir = dir.trim();
        if dir.is_empty() {
            continue;
        }
        let base = PathBuf::from(dir).join(cmd);

        // Check with each PATHEXT extension. Build the candidate path via
        // `OsString` push so non-UTF-8 directory or command components are
        // preserved (the prior `format!("{}{}", base.display(), ext)` was
        // lossy).
        for ext in &extensions {
            let mut candidate_os = base.clone().into_os_string();
            candidate_os.push(ext);
            if std::path::Path::new(&candidate_os).exists() {
                return true;
            }
        }
        // Also check the bare name (for commands already containing an extension).
        if base.exists() {
            return true;
        }
    }
    false
}

/// Error type wrapping config and endpoint errors.
#[derive(Debug)]
#[allow(dead_code)]
pub enum ClientError {
    Config(ConfigError),
    Endpoint(EndpointError),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(e) => write!(f, "{e}"),
            Self::Endpoint(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(e) => Some(e),
            Self::Endpoint(e) => Some(e),
        }
    }
}

impl From<ConfigError> for ClientError {
    fn from(e: ConfigError) -> Self {
        Self::Config(e)
    }
}

impl From<EndpointError> for ClientError {
    fn from(e: EndpointError) -> Self {
        Self::Endpoint(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::fs;

    fn tmp_dir(name: &str) -> PathBuf {
        crate::config::test_helpers::unique_tmp_dir("gregg_cli_test", name)
    }

    // --- CLI parsing ---

    #[test]
    fn daemon_status_exits_nonzero_when_no_daemon_is_running() {
        let dir = tmp_dir("daemon-status-absent");
        let store = ConfigStore::new(dir.join("gregg.toml"));
        let error = dispatch(
            &Command::Daemon {
                command: DaemonCommand::Status,
            },
            &store,
        )
        .expect_err("a stopped daemon must not report status success");
        assert!(
            error.to_string().contains("gregg daemon status"),
            "the error must name the failing command: {error}"
        );
        assert!(
            error.downcast_ref::<DaemonAbsent>().is_some(),
            "plain absence must be a typed absence error: {error}"
        );
        assert_eq!(
            exit_code_for_error(error.as_ref()),
            ExitCode::NotFound,
            "definite client-daemon absence maps to exit 4"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_status_probe_uncertainty_uses_the_dedicated_exit_code() {
        let error = map_daemon_status(Err(crate::clientd::AttachError::HandshakeTimeout))
            .expect_err("an ambiguous status probe must not report success");
        assert!(
            error.downcast_ref::<DaemonStatusUncertain>().is_some(),
            "an ambiguous probe must be a typed uncertainty error: {error}"
        );
        assert_eq!(
            exit_code_for_error(error.as_ref()),
            ExitCode::DaemonStatusUncertain,
            "an ambiguous status probe maps to exit 6, not definite absence"
        );
    }

    #[test]
    fn daemon_status_success_is_reported_as_success() {
        let status = crate::clientd::DaemonStatus {
            daemon_id: "daemon-id".to_owned(),
            running: true,
            version: Some("9.9.9".to_owned()),
            protocol_version: Some(1),
            endpoint: PathBuf::from("/tmp/gregg.sock"),
            detail: None,
        };
        assert!(map_daemon_status(Ok(status)).is_ok());
    }

    #[test]
    fn cli_parses_no_command() {
        let cli = Cli::try_parse_from(["gregg"]).unwrap();
        assert!(cli.command.is_none());
    }

    #[test]
    fn cli_parses_version_without_config() {
        let cli = Cli::try_parse_from(["gregg", "version"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Version)));
        assert_eq!(
            version_string(),
            format!("gregg {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn cli_parses_add() {
        let cli = Cli::try_parse_from(["gregg", "add", "192.168.1.1:11310"]).unwrap();
        match cli.command.unwrap() {
            Command::Add {
                endpoint,
                name,
                replace,
            } => {
                assert_eq!(endpoint, "192.168.1.1:11310");
                assert!(name.is_none());
                assert!(!replace);
            }
            _ => panic!("expected Add command"),
        }
    }

    #[test]
    fn cli_parses_add_with_name() {
        let cli =
            Cli::try_parse_from(["gregg", "add", "192.168.1.1:11310", "--name", "Server"]).unwrap();
        match cli.command.unwrap() {
            Command::Add { endpoint, name, .. } => {
                assert_eq!(endpoint, "192.168.1.1:11310");
                assert_eq!(name.as_deref(), Some("Server"));
            }
            _ => panic!("expected Add command"),
        }
    }

    #[test]
    fn cli_parses_add_with_replace() {
        let cli = Cli::try_parse_from(["gregg", "add", "192.168.1.1:11310", "--replace"]).unwrap();
        match cli.command.unwrap() {
            Command::Add { replace, .. } => {
                assert!(replace);
            }
            _ => panic!("expected Add command"),
        }
    }

    #[test]
    fn cli_parses_list() {
        let cli = Cli::try_parse_from(["gregg", "list"]).unwrap();
        assert!(matches!(
            cli.command.unwrap(),
            Command::List { json: false }
        ));
    }

    #[test]
    fn cli_parses_list_json() {
        let cli = Cli::try_parse_from(["gregg", "list", "--json"]).unwrap();
        assert!(matches!(cli.command.unwrap(), Command::List { json: true }));
    }

    #[test]
    fn cli_parses_remove() {
        let cli = Cli::try_parse_from(["gregg", "remove", "192.168.1.1"]).unwrap();
        match cli.command.unwrap() {
            Command::Remove { endpoint } => {
                assert_eq!(endpoint, "192.168.1.1");
            }
            _ => panic!("expected Remove command"),
        }
    }

    #[test]
    fn cli_parses_refresh() {
        let cli = Cli::try_parse_from(["gregg", "refresh", "30"]).unwrap();
        match cli.command.unwrap() {
            Command::Refresh { seconds } => {
                assert_eq!(seconds, 30);
            }
            _ => panic!("expected Refresh command"),
        }
    }

    #[test]
    fn cli_rejects_refresh_outside_valid_range() {
        // Clap enforces 1..=3600 at parse time so the error reads as CLI
        // usage, not a config-file violation.
        assert!(Cli::try_parse_from(["gregg", "refresh", "0"]).is_err());
        assert!(Cli::try_parse_from(["gregg", "refresh", "3601"]).is_err());
        assert!(Cli::try_parse_from(["gregg", "refresh", "1"]).is_ok());
        assert!(Cli::try_parse_from(["gregg", "refresh", "3600"]).is_ok());
    }

    #[test]
    fn cli_parses_edit() {
        let cli = Cli::try_parse_from(["gregg", "edit"]).unwrap();
        assert!(matches!(cli.command.unwrap(), Command::Edit));
    }

    #[test]
    fn cli_parses_uninstall_with_dry_run_and_purge() {
        let cli = Cli::try_parse_from(["gregg", "uninstall"]).unwrap();
        assert!(matches!(
            cli.command.unwrap(),
            Command::Uninstall {
                dry_run: false,
                purge: false
            }
        ));
        let cli = Cli::try_parse_from(["gregg", "uninstall", "--dry-run", "--purge"]).unwrap();
        assert!(matches!(
            cli.command.unwrap(),
            Command::Uninstall {
                dry_run: true,
                purge: true
            }
        ));
    }

    #[test]
    fn cli_parses_eggpool_add_and_global_config() {
        let cli = Cli::try_parse_from([
            "gregg",
            "--config",
            "/tmp/test.toml",
            "eggpool",
            "add",
            "pool.local",
            "--https",
            "--name",
            "Main",
            "--api-key-env",
            "POOL_KEY",
            "--replace",
        ])
        .unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("/tmp/test.toml")));
        match cli.command.unwrap() {
            Command::Eggpool {
                command:
                    EggpoolCommand::Add {
                        endpoint,
                        name,
                        https,
                        api_key_env,
                        replace,
                    },
            } => {
                assert_eq!(endpoint, "pool.local");
                assert_eq!(name.as_deref(), Some("Main"));
                assert!(https && replace);
                assert_eq!(api_key_env.as_deref(), Some("POOL_KEY"));
            }
            _ => panic!("expected EggPool add command"),
        }
    }

    #[test]
    fn cli_parses_config_flag() {
        let cli = Cli::try_parse_from(["gregg", "--config", "/tmp/test.toml", "list"]).unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("/tmp/test.toml")));
    }

    #[test]
    fn eggpool_add_reports_duplicate_as_configuration_conflict() {
        let dir = tmp_dir("eggpool_duplicate");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_eggpool_add(&store, "pool.local:11300", None, false, None, false).unwrap();
        let error = cmd_eggpool_add(&store, "other.local:11300", None, false, None, false)
            .unwrap_err()
            .downcast::<ConfigError>()
            .unwrap();

        assert!(matches!(
            *error,
            ConfigError::Validation(violations)
                if violations == vec![crate::config::ConfigViolation::EggpoolAlreadyConfigured]
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    // --- Add command ---

    #[test]
    fn add_first_endpoint() {
        let dir = tmp_dir("add_first");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:11310", None, false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].host, "192.168.1.1");
        assert_eq!(config.systems[0].port, 11310);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_named_endpoint() {
        let dir = tmp_dir("add_named");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:8080", Some("My Server"), false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].host, "192.168.1.1");
        assert_eq!(config.systems[0].port, 8080);
        assert_eq!(config.systems[0].name.as_deref(), Some("My Server"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_inline_nickname_is_persisted() {
        let dir = tmp_dir("add_inline_nickname");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "deadpool@192.168.1.1:11310", None, false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems[0].name.as_deref(), Some("deadpool"));

        let _ = fs::remove_dir_all(&dir);
    }

    fn assert_rejected_name_preserves_config(test_name: &str, endpoint: &str, name: Option<&str>) {
        let dir = tmp_dir(test_name);
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);
        cmd_add(&store, "existing.example:11310", Some("existing"), false).unwrap();
        let before = store.load_existing().unwrap();

        let result = cmd_add(&store, endpoint, name, false);
        assert!(
            result.is_err(),
            "invalid name should be rejected: {result:?}"
        );
        assert_eq!(
            store.load_existing().unwrap(),
            before,
            "rejected name must not mutate configuration"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_name_validation_has_inline_and_flag_parity() {
        let cases = [
            ("control_inline", "bad\nname@inline.example:11310", None),
            ("control_flag", "flag.example:11310", Some("bad\nname")),
            (
                "overlong_inline",
                "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx@inline.example:11310",
                None,
            ),
            (
                "overlong_flag",
                "flag.example:11310",
                Some("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
            ),
            ("empty_inline", "@inline.example:11310", None),
            ("empty_flag", "flag.example:11310", Some("")),
            ("whitespace_inline", "   @inline.example:11310", None),
            ("whitespace_flag", "flag.example:11310", Some("   ")),
        ];

        for (test_name, endpoint, name) in cases {
            assert_rejected_name_preserves_config(test_name, endpoint, name);
        }
    }

    #[test]
    fn add_inline_and_flag_names_are_ambiguous_without_mutation() {
        let dir = tmp_dir("add_ambiguous_name");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);
        cmd_add(&store, "existing.example:11310", Some("existing"), false).unwrap();
        let before = store.load_existing().unwrap();

        let result = cmd_add(
            &store,
            "inline.example@192.168.1.1:11310",
            Some("flag"),
            false,
        );
        assert!(result.is_err(), "inline and --name must be ambiguous");
        assert_eq!(store.load_existing().unwrap(), before);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_duplicate_rejects() {
        let dir = tmp_dir("add_dup");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:11310", None, false).unwrap();
        let result = cmd_add(&store, "192.168.1.1:11310", None, false);
        assert!(result.is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_replace_overwrites() {
        let dir = tmp_dir("add_replace");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:11310", Some("Old"), false).unwrap();
        cmd_add(&store, "192.168.1.1:11310", Some("New"), true).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].name.as_deref(), Some("New"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_without_explicit_port_is_rejected_after_phase_083() {
        let dir = tmp_dir("add_default_port");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        // Phase 083: `gregg add` requires an explicit port. The
        // historical `config.default_port` fallback is preserved for
        // configuration files but no longer auto-fills new add input.
        let result = cmd_add(&store, "192.168.1.1", None, false);
        assert!(
            result.is_err(),
            "portless input must be rejected, got {result:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_http_url_persists_only_canonical_authority() {
        let dir = tmp_dir("add_http_url");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(
            &store,
            "http://192.168.183.143:11310/v2/status",
            None,
            false,
        )
        .unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems[0].host, "192.168.183.143");
        assert_eq!(config.systems[0].port, 11310);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_http_url_without_port_is_rejected_after_phase_083() {
        let dir = tmp_dir("add_http_ports");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        store
            .mutate(|config| {
                config.default_port = 11320;
                Ok(())
            })
            .unwrap();
        let result = cmd_add(&store, "http://default.example/", None, false);
        assert!(
            result.is_err(),
            "URL input without a port must be rejected, got {result:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_http_url_with_explicit_port_keeps_explicit() {
        let dir = tmp_dir("add_http_explicit");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "http://explicit.example:80/", None, false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems[0].host, "explicit.example");
        assert_eq!(config.systems[0].port, 80);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_with_explicit_port_stores_port() {
        let dir = tmp_dir("add_explicit_port");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:8080", None, false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems[0].port, 8080);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_with_explicit_default_port_stores_port() {
        let dir = tmp_dir("add_explicit_default");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        // Explicitly specifying the default port should still store 11310.
        cmd_add(&store, "192.168.1.1:11310", None, false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems[0].port, 11310);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_portless_with_non_default_port_is_rejected_after_phase_083() {
        let dir = tmp_dir("add_non_default_port");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        // Set a non-default default_port to prove the historical
        // fallback is no longer honored by the add command.
        store
            .mutate(|config| {
                config.default_port = 12000;
                Ok(())
            })
            .unwrap();

        let result = cmd_add(&store, "192.168.1.1", None, false);
        assert!(
            result.is_err(),
            "portless input must be rejected regardless of default_port, got {result:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_explicit_port_overrides_non_default_configured_port() {
        let dir = tmp_dir("add_explicit_override");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        // Set a non-default default_port.
        store
            .mutate(|config| {
                config.default_port = 12000;
                Ok(())
            })
            .unwrap();

        // Add with explicit port — should store the explicit port, not the default.
        cmd_add(&store, "192.168.1.1:11310", None, false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems[0].port, 11310);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_detection_uses_explicit_port() {
        let dir = tmp_dir("dup_explicit_port");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:12000", None, false).unwrap();

        // Adding the same host without explicit port is now rejected.
        let portless = cmd_add(&store, "192.168.1.1", None, false);
        assert!(portless.is_err(), "portless add must be rejected");

        // Different explicit port is permitted.
        cmd_add(&store, "192.168.1.1:12001", None, false).unwrap();

        // Adding the same host:port without --replace is a duplicate.
        let exact = cmd_add(&store, "192.168.1.1:12000", None, false);
        assert!(exact.is_err(), "duplicate should be rejected");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_detection_is_case_insensitive_for_dns() {
        let dir = tmp_dir("dup_case_insensitive");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "Server.Local:11310", None, false).unwrap();

        // Same DNS host with different case is treated as a duplicate.
        let dup = cmd_add(&store, "server.local:11310", None, false);
        assert!(dup.is_err(), "case-insensitive duplicate must be rejected");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_matches_dns_host_case_insensitively() {
        let dir = tmp_dir("remove_case_insensitive");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "Server.Local:11310", None, false).unwrap();

        // Removing with a different case must still find the entry.
        cmd_remove(&store, "SERVER.local:11310").unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems, []);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_uses_explicit_port() {
        let dir = tmp_dir("replace_explicit_port");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:12000", None, false).unwrap();

        // Replace with a name — should replace the explicit address.
        cmd_add(&store, "192.168.1.1:12000", Some("Replaced"), true).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].name.as_deref(), Some("Replaced"));
        assert_eq!(config.systems[0].port, 12000);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_host_moves_one_host_to_a_new_endpoint() {
        let dir = tmp_dir("replace_host_moves");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:8080", Some("Old"), false).unwrap();
        let old_id = store.load_existing().unwrap().systems[0].id.clone();

        replace_host(&store, "192.168.1.1:8080", "192.168.1.2:9090", Some("New")).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].host, "192.168.1.2");
        assert_eq!(config.systems[0].port, 9090);
        assert_eq!(config.systems[0].name.as_deref(), Some("New"));
        assert_ne!(
            config.systems[0].id, old_id,
            "the endpoint is part of the host's identity"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_replace_leaves_the_configuration_byte_identical() {
        let dir = tmp_dir("replace_host_refused");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path.clone());

        cmd_add(&store, "192.168.1.1:8080", None, false).unwrap();
        cmd_add(&store, "192.168.1.2:9090", None, false).unwrap();
        let before = fs::read(&path).unwrap();

        // The target is already configured: the add half is refused, and
        // because both halves share one transaction the remove half did not
        // run either.
        assert!(replace_host(&store, "192.168.1.1:8080", "192.168.1.2:9090", None).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(store.load_existing().unwrap().systems.len(), 2);

        // A malformed target is refused before any mutation.
        assert!(replace_host(&store, "192.168.1.1:8080", "192.168.1.3", None).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replace_from_a_missing_source_does_not_add_the_target() {
        let dir = tmp_dir("replace_host_missing_source");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path.clone());

        cmd_add(&store, "192.168.1.1:8080", None, false).unwrap();
        let before = fs::read(&path).unwrap();

        // A separate add-then-remove would have written the new endpoint
        // before discovering the source was gone; the single transaction
        // rolls the add back so the file is unchanged.
        assert!(replace_host(&store, "192.168.1.9:8080", "192.168.1.2:9090", None).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].host, "192.168.1.1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_without_explicit_port_removes_all_for_host() {
        let dir = tmp_dir("remove_host_all");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:8080", None, false).unwrap();
        cmd_add(&store, "192.168.1.1:9090", None, false).unwrap();

        // Remove without explicit port — should remove both.
        cmd_remove(&store, "192.168.1.1").unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_with_explicit_port_removes_only_exact_match() {
        let dir = tmp_dir("remove_exact_port");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:8080", None, false).unwrap();
        cmd_add(&store, "192.168.1.1:9090", None, false).unwrap();

        // Remove with explicit port — should only remove 8080.
        cmd_remove(&store, "192.168.1.1:8080").unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].port, 9090);

        let _ = fs::remove_dir_all(&dir);
    }

    // --- List command ---

    #[test]
    fn list_empty_config() {
        let dir = tmp_dir("list_empty");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_list(&store, false).unwrap();
        // No output expected.

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_with_endpoints() {
        let dir = tmp_dir("list_endpoints");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:11310", Some("Server"), false).unwrap();
        cmd_add(&store, "10.0.0.1:8080", None, false).unwrap();

        // Just verify it doesn't panic.
        cmd_list(&store, false).unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_json() {
        let dir = tmp_dir("list_json");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:11310", None, false).unwrap();

        // Just verify it doesn't panic.
        cmd_list(&store, true).unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    // --- Remove command ---

    #[test]
    fn remove_exact_endpoint() {
        let dir = tmp_dir("remove_exact");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:8080", None, false).unwrap();
        cmd_add(&store, "192.168.1.1:9090", None, false).unwrap();

        cmd_remove(&store, "192.168.1.1:8080").unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].port, 9090);

        let _ = fs::remove_dir_all(&dir);
    }

    /// A stored IPv6 host is removable by the exact string in the config.
    ///
    /// `2001:db8::1:2` reads as both a host and `2001:db8::1` plus the port `2`,
    /// which `add` has to reject. `remove` takes a host on its own, so it must
    /// not inherit that rejection and force the operator to retype the
    /// bracketed form.
    #[test]
    fn remove_accepts_the_stored_form_of_an_ambiguous_bare_ipv6_host() {
        let dir = tmp_dir("remove_ipv6");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "[2001:db8::1:2]:11310", None, false).unwrap();
        cmd_add(&store, "[2001:db8::1:3]:11310", None, false).unwrap();
        assert_eq!(
            store.load_existing().unwrap().systems[0].host,
            "2001:db8::1:2",
            "the stored host is the bare literal"
        );

        cmd_remove(&store, "2001:db8::1:2").unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].host, "2001:db8::1:3");

        // The bracketed host-only and host:port forms keep working.
        cmd_remove(&store, "[2001:db8::1:3]:11310").unwrap();
        assert_eq!(store.load_existing().unwrap().systems.len(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_host_wide() {
        let dir = tmp_dir("remove_host");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:8080", None, false).unwrap();
        cmd_add(&store, "192.168.1.1:9090", None, false).unwrap();
        cmd_add(&store, "10.0.0.1:11310", None, false).unwrap();

        cmd_remove(&store, "192.168.1.1").unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].host, "10.0.0.1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_nonexistent_is_idempotent() {
        let dir = tmp_dir("remove_none");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        // Should succeed (no error, just a warning).
        cmd_remove(&store, "192.168.1.1").unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    // --- Refresh command ---

    #[test]
    fn refresh_sets_interval() {
        let dir = tmp_dir("refresh");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_refresh(&store, 30).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.refresh_seconds, 30);

        let _ = fs::remove_dir_all(&dir);
    }

    // --- Config path resolution ---

    #[test]
    fn resolve_config_path_explicit() {
        let explicit = std::env::current_dir()
            .unwrap()
            .join("custom")
            .join("path.toml");
        assert!(explicit.is_absolute(), "{explicit:?}");
        let resolved = resolve_config_path(Some(&explicit));
        assert_eq!(resolved, explicit);
    }

    #[test]
    fn resolve_config_path_absolutizes_relative_explicit_paths() {
        let explicit = PathBuf::from("relative/gregg.toml");
        let resolved = resolve_config_path(Some(&explicit));
        assert!(resolved.is_absolute(), "{resolved:?}");
        assert!(resolved.ends_with("relative/gregg.toml"));
    }

    #[test]
    fn eggpool_list_is_not_treated_as_a_config_mutation() {
        let list = Cli::try_parse_from(["gregg", "eggpool", "list"])
            .unwrap()
            .command
            .unwrap();
        assert!(!mutates_config(&list));
        let add = Cli::try_parse_from(["gregg", "eggpool", "add", "pool.local", "--https"])
            .unwrap()
            .command
            .unwrap();
        assert!(mutates_config(&add));
        let remove = Cli::try_parse_from(["gregg", "eggpool", "remove", "pool.local"])
            .unwrap()
            .command
            .unwrap();
        assert!(mutates_config(&remove));
    }

    #[test]
    fn resolve_config_path_default() {
        let resolved = resolve_config_path(None);
        assert_eq!(resolved, Config::default_path());
    }

    // --- Editor resolution ---

    #[test]
    fn editor_command_tokenizes_arguments_without_a_shell() {
        let path = PathBuf::from("/tmp/config with spaces.toml");
        let command = editor_command("code --wait", &path).unwrap();
        assert_eq!(command.get_program(), "code");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [std::ffi::OsStr::new("--wait"), path.as_os_str()]
        );
    }

    #[test]
    fn editor_command_preserves_quoted_program_paths_and_argument_order() {
        let path = PathBuf::from("/tmp/config.toml");
        let command = editor_command("\"/opt/My Editor/editor\" --reuse-window", &path).unwrap();
        assert_eq!(command.get_program(), "/opt/My Editor/editor");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [std::ffi::OsStr::new("--reuse-window"), path.as_os_str()]
        );
    }

    #[test]
    fn editor_command_rejects_unmatched_quotes_clearly() {
        let path = PathBuf::from("/tmp/config.toml");
        let error = editor_command("\"code --wait", &path).unwrap_err();
        assert!(error
            .to_string()
            .contains("invalid editor command: unmatched quote"));
    }

    #[test]
    fn resolve_editor_returns_something() {
        // On most systems, at least 'vi' should be available.
        // We just verify the function doesn't panic.
        let _ = resolve_editor();
    }

    // --- Endpoint ordering preserved ---

    #[test]
    fn add_preserves_order() {
        let dir = tmp_dir("order");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:11310", None, false).unwrap();
        cmd_add(&store, "10.0.0.1:11310", None, false).unwrap();
        cmd_add(&store, "172.16.0.1:11310", None, false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems[0].host, "192.168.1.1");
        assert_eq!(config.systems[1].host, "10.0.0.1");
        assert_eq!(config.systems[2].host, "172.16.0.1");

        let _ = fs::remove_dir_all(&dir);
    }

    // --- IDs are stable ---

    #[test]
    fn endpoint_ids_are_stable() {
        let dir = tmp_dir("ids");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:11310", None, false).unwrap();

        let config1 = store.load_existing().unwrap();
        let id1 = config1.systems[0].id.clone();

        // Reload and verify ID is stable.
        let config2 = store.load_existing().unwrap();
        assert_eq!(config2.systems[0].id, id1);

        let _ = fs::remove_dir_all(&dir);
    }

    // --- Non-TUI commands never initialize terminal ---

    #[test]
    fn subcommands_dont_panic() {
        let dir = tmp_dir("no_panic");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        // These should all complete without error.
        cmd_add(&store, "192.168.1.1:11310", None, false).unwrap();
        cmd_list(&store, false).unwrap();
        cmd_list(&store, true).unwrap();
        cmd_refresh(&store, 10).unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    // --- Inline nickname parsing ---

    #[test]
    fn parse_add_target_extracts_nickname_and_endpoint() {
        let target = parse_add_target("deadpool@192.168.182.146:11310").unwrap();
        assert_eq!(target.name.as_deref(), Some("deadpool"));
        assert_eq!(target.endpoint.host, "192.168.182.146");
        assert_eq!(target.endpoint.port, 11310);
        assert!(target.endpoint.port_was_explicit);
    }

    #[test]
    fn parse_add_target_does_not_split_inside_http_url() {
        // The userinfo `@` in an HTTP URL is still a URL credential and
        // must not be reinterpreted as a nickname.
        let target = parse_add_target("http://user:password@host:11310/");
        assert!(
            target.is_err(),
            "URL credentials must continue to be rejected"
        );

        // And a URL with explicit port still parses cleanly with no name.
        let target = parse_add_target("http://server.local:11310/").unwrap();
        assert!(target.name.is_none());
        assert_eq!(target.endpoint.host, "server.local");
        assert_eq!(target.endpoint.port, 11310);
    }

    #[test]
    fn parse_add_target_rejects_empty_nickname() {
        let result = parse_add_target("@192.168.1.1:11310");
        assert!(
            matches!(result, Err(EndpointError::InvalidName { .. })),
            "empty nickname must be rejected, got {result:?}"
        );
    }

    #[test]
    fn parse_add_target_reports_multiple_at_signs_without_bracket_error() {
        let result = parse_add_target("a@b@c");
        assert!(
            matches!(result, Err(EndpointError::MultipleAtSeparators { .. })),
            "multiple '@' separators must not be reported as bracket errors, got {result:?}"
        );
    }

    #[test]
    fn parse_add_target_rejects_trailing_at() {
        let result = parse_add_target("deadpool@");
        assert!(
            result.is_err(),
            "trailing '@' must leave the parser with no endpoint"
        );
    }

    #[test]
    fn cmd_add_accepts_nickname_at_host_port() {
        let dir = tmp_dir("add_nickname_at");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "deadpool@192.168.182.146:11310", None, false).unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems.len(), 1);
        assert_eq!(config.systems[0].host, "192.168.182.146");
        assert_eq!(config.systems[0].port, 11310);
        assert_eq!(config.systems[0].name.as_deref(), Some("deadpool"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmd_add_rejects_inline_nickname_with_flag_name() {
        let dir = tmp_dir("add_inline_flag_ambiguity");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        let result = cmd_add(
            &store,
            "deadpool@192.168.182.146:11310",
            Some("other-name"),
            false,
        );
        assert!(result.is_err(), "two name sources must be rejected");

        let config = store.load_existing().unwrap_or_default();
        assert_eq!(config.systems, []);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmd_add_rejects_portless_host_input() {
        let dir = tmp_dir("add_no_port_reject");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        let result = cmd_add(&store, "192.168.1.1", None, false);
        assert!(
            matches!(
                result
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<EndpointError>()),
                Some(EndpointError::ExplicitPortRequired)
            ),
            "portless host must trigger ExplicitPortRequired, got {result:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmd_add_rejects_bare_ipv6_without_bracketed_port() {
        let dir = tmp_dir("add_ipv6_default");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        let result = cmd_add(&store, "::1", None, false);
        assert!(
            matches!(
                result
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<EndpointError>()),
                Some(EndpointError::ExplicitPortRequired)
            ),
            "bare IPv6 default port must trigger ExplicitPortRequired, got {result:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmd_add_rejects_url_without_port() {
        let dir = tmp_dir("add_url_no_port");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        let result = cmd_add(&store, "http://host.example/", None, false);
        assert!(
            matches!(
                result
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<EndpointError>()),
                Some(EndpointError::ExplicitPortRequired)
            ),
            "URL without explicit port must trigger ExplicitPortRequired, got {result:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmd_add_rejects_bracketed_ipv6_url_without_port() {
        let dir = tmp_dir("add_ipv6_url_no_port");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        let result = cmd_add(&store, "http://[::1]/", None, false);
        assert!(
            matches!(
                result
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<EndpointError>()),
                Some(EndpointError::ExplicitPortRequired)
            ),
            "bracketed IPv6 URL without port must trigger ExplicitPortRequired, got {result:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmd_remove_still_accepts_host_only_after_phase_083() {
        let dir = tmp_dir("remove_host_only_phase083");
        let path = dir.join("config.toml");
        let store = ConfigStore::new(path);

        cmd_add(&store, "192.168.1.1:8080", None, false).unwrap();
        cmd_add(&store, "192.168.1.1:9090", None, false).unwrap();

        // Host-only `gregg remove` semantics are preserved unchanged
        // because the endpoint parser (not the add parser) accepts
        // host-only inputs.
        cmd_remove(&store, "192.168.1.1").unwrap();

        let config = store.load_existing().unwrap();
        assert_eq!(config.systems, []);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn executable_lookup_checks_path_without_spawning_which() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tmp_dir("executable_lookup");
        let executable = dir.join("editor");
        fs::write(&executable, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(executable_exists_unix(executable.to_str().unwrap()));

        fs::set_permissions(&executable, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!executable_exists_unix(executable.to_str().unwrap()));
        let _ = fs::remove_dir_all(&dir);
    }
}
