//! Client adapter for the shared binary-first update mechanism. The candidate
//! is prepared and verified before replacing the executable; this module also
//! reconciles the selected config's client daemon. See `architecture/gregg-client.md`.

pub use gregg_update::UpdateError;

use std::fmt;

/// Outcome of a successful `gregg update` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// Already at the latest stable version.
    AlreadyCurrent {
        /// Installed version.
        version: String,
    },
    /// Replaced via the exact tagged GitHub Release asset.
    UpdatedBinary {
        /// Previous version.
        from: String,
        /// Installed version.
        to: String,
    },
    /// Replaced via the Cargo fallback.
    UpdatedFromCargo {
        /// Previous version.
        from: String,
        /// Installed version.
        to: String,
    },
}

impl fmt::Display for UpdateOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyCurrent { version } => {
                write!(f, "gregg {version} is already the latest stable version")
            }
            Self::UpdatedBinary { from, to } => {
                write!(f, "updated gregg {from} -> {to} (GitHub binary)")
            }
            Self::UpdatedFromCargo { from, to } => {
                write!(f, "updated gregg {from} -> {to} (Cargo)")
            }
        }
    }
}

const CRATE_NAME: &str = "gregg";
const PROGRAM: &str = "gregg";
const CURR_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The shared update identity for this program.
#[must_use]
pub fn update_spec() -> gregg_update::UpdateSpec {
    gregg_update::UpdateSpec::new(CRATE_NAME, PROGRAM, CURR_VERSION)
}

/// What an update did to the client daemon for this config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonLifecycle {
    /// No daemon was running for this config, so none was touched.
    NoneWasRunning,
    /// A daemon was running, was stopped, and came back on the new binary.
    Relaunched {
        /// The config identity it serves.
        id: String,
    },
    /// The replacement succeeded but the daemon did not come back.
    ///
    /// This is reported rather than hidden. A removed-then-failed daemon is
    /// still recoverable -- bare `gregg` lazily starts one -- but the operator
    /// should know their continuous background polling stopped.
    RelaunchFailed {
        /// The config identity it serves.
        id: String,
        /// Why the relaunch did not take.
        reason: String,
    },
}

impl fmt::Display for DaemonLifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoneWasRunning => write!(f, "no client daemon was running for this config"),
            Self::Relaunched { id } => {
                write!(f, "relaunched the client daemon for {id} on the new binary")
            }
            Self::RelaunchFailed { id, reason } => write!(
                f,
                "the client daemon for {id} did not come back after the update ({reason}). \
                 Bare `gregg` will start it again, or run `gregg daemon restart`"
            ),
        }
    }
}

/// An update plus what it did to the client daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReport {
    /// What the binary replacement did.
    pub outcome: UpdateOutcome,
    /// What happened to the daemon for the selected config.
    pub daemon: DaemonLifecycle,
}

impl fmt::Display for UpdateReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.outcome)?;
        if !matches!(self.daemon, DaemonLifecycle::NoneWasRunning) {
            write!(f, "\n{}", self.daemon)?;
        }
        Ok(())
    }
}

/// Update the client and reconcile the daemon for `store`'s config. The
/// candidate is prepared and verified before the identified daemon is stopped;
/// only a real replacement triggers stop and relaunch. Other config-specific
/// daemons sharing the executable are left alone and detect version changes on
/// their next handshake.
pub fn run_update_lifecycle(
    store: &crate::config::ConfigStore,
) -> Result<UpdateReport, UpdateError> {
    let identity = crate::clientd::ClientDaemonIdentity::for_path(store.path());
    // Capture the executable before replacement: on some platforms
    // `current_exe` keeps resolving to the old running image after
    // `self-replace`, so the relaunch must use the exact path captured here.
    let executable = std::env::current_exe()
        .map_err(|error| UpdateError::Io(format!("could not locate this executable: {error}")))?;

    let runtime = runtime()?;
    let was_running = runtime
        .block_on(crate::clientd::daemon::status(&identity))
        .is_ok_and(|status| status.running);

    // Acquisition and verification happen first, untouched by the daemon.
    let (from, to, from_cargo, staged) = match prepare_update()? {
        PreparedUpdate::AlreadyCurrent { version } => {
            return Ok(UpdateReport {
                outcome: UpdateOutcome::AlreadyCurrent { version },
                daemon: DaemonLifecycle::NoneWasRunning,
            });
        }
        PreparedUpdate::Ready {
            from,
            to,
            from_cargo,
            staged,
        } => (from, to, from_cargo, staged),
    };

    // Only a real replacement stops the daemon. The stop happens after the
    // candidate is verified and before the executable is replaced, with the
    // launch lock held across the whole stop -> replace -> relaunch window.
    let transaction = if was_running {
        Some(
            runtime
                .block_on(crate::clientd::launch::quiesce_for_update(store))
                .map_err(|error| {
                    UpdateError::Io(format!(
                        "could not stop the client daemon before replacement: {error}"
                    ))
                })?,
        )
    } else {
        None
    };

    let outcome = install_prepared(from, to, from_cargo, &staged)?;
    let id = identity.id().to_owned();
    let daemon = match transaction {
        Some(transaction) => {
            // This process is the *old* binary and the executable it just
            // replaced is the new one, so the relaunch goes through the exact
            // path captured before replacement.
            match runtime.block_on(transaction.relaunch(store, &executable)) {
                Ok(()) => DaemonLifecycle::Relaunched { id },
                Err(error) => DaemonLifecycle::RelaunchFailed {
                    id,
                    reason: error.to_string(),
                },
            }
        }
        None => DaemonLifecycle::NoneWasRunning,
    };

    Ok(UpdateReport { outcome, daemon })
}

/// A fully prepared update candidate, or the nothing-newer outcome.
enum PreparedUpdate {
    /// Nothing newer exists, so the daemon is never touched.
    AlreadyCurrent {
        /// Installed version.
        version: String,
    },
    /// A verified candidate staged off to the side.
    Ready {
        /// Previous version.
        from: String,
        /// Version being installed.
        to: String,
        /// Whether the candidate came from the Cargo fallback.
        from_cargo: bool,
        /// The verified executable, still in its private staging directory.
        staged: gregg_update::StagedCandidate,
    },
}

/// Resolve the update plan, preflight the executable, and stage and verify the
/// candidate. Performs no replacement and stops nothing.
fn prepare_update() -> Result<PreparedUpdate, UpdateError> {
    let spec = update_spec();
    let (current, latest, target) = match gregg_update::resolve_plan(&spec)? {
        gregg_update::UpdatePlan::AlreadyCurrent { version } => {
            return Ok(PreparedUpdate::AlreadyCurrent { version });
        }
        gregg_update::UpdatePlan::Available {
            current,
            latest,
            target,
        } => (current, latest, target),
    };

    // Permission check before any download.
    let _ = gregg_update::preflight_exe_writable(PROGRAM)?;
    let (from_cargo, staged) =
        gregg_update::prepare_candidate(&spec, &current, &latest, target.as_deref())?;
    Ok(PreparedUpdate::Ready {
        from: current,
        to: latest,
        from_cargo,
        staged,
    })
}

/// Replace the installed executable with the verified staged candidate.
fn install_prepared(
    from: String,
    to: String,
    from_cargo: bool,
    staged: &gregg_update::StagedCandidate,
) -> Result<UpdateOutcome, UpdateError> {
    gregg_update::stage::replace_current_exe(staged.path(), PROGRAM)?;
    if from_cargo {
        eprintln!("Updated {PROGRAM} {from} -> {to} via Cargo");
        Ok(UpdateOutcome::UpdatedFromCargo { from, to })
    } else {
        eprintln!("Updated {PROGRAM} {from} -> {to} via GitHub binary");
        Ok(UpdateOutcome::UpdatedBinary { from, to })
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, UpdateError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| UpdateError::Io(error.to_string()))
}

/// Run the full `gregg update` flow synchronously. Must not be called from
/// an async runtime. Prints progress to stderr and returns an outcome or
/// error.
pub fn run_update() -> Result<UpdateOutcome, UpdateError> {
    match prepare_update()? {
        PreparedUpdate::AlreadyCurrent { version } => Ok(UpdateOutcome::AlreadyCurrent { version }),
        PreparedUpdate::Ready {
            from,
            to,
            from_cargo,
            staged,
        } => install_prepared(from, to, from_cargo, &staged),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_binds_gregg_identity() {
        let spec = update_spec();
        assert_eq!(spec.crate_name, "gregg");
        assert_eq!(spec.program_name, "gregg");
        assert_eq!(spec.current_version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn outcome_strings_keep_program_prefix() {
        assert_eq!(
            UpdateOutcome::AlreadyCurrent {
                version: "1.0.12".to_string()
            }
            .to_string(),
            "gregg 1.0.12 is already the latest stable version"
        );
        assert_eq!(
            UpdateOutcome::UpdatedBinary {
                from: "1.0.11".to_string(),
                to: "1.0.12".to_string()
            }
            .to_string(),
            "updated gregg 1.0.11 -> 1.0.12 (GitHub binary)"
        );
        assert_eq!(
            UpdateOutcome::UpdatedFromCargo {
                from: "1.0.11".to_string(),
                to: "1.0.12".to_string()
            }
            .to_string(),
            "updated gregg 1.0.11 -> 1.0.12 (Cargo)"
        );
    }

    #[test]
    fn shared_helpers_reachable_through_dependency() {
        // The adapter owns no version/target/asset logic; the shared crate does.
        assert!(gregg_update::is_supported_binary_target(
            "x86_64-unknown-linux-gnu"
        ));
        assert_eq!(
            gregg_update::asset_name("gregg", "x86_64-pc-windows-msvc"),
            "gregg-x86_64-pc-windows-msvc.exe"
        );
    }
}
