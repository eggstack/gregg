//! Shared executable-resolution, preflight, self-deletion, and Cargo-ownership primitives.
//! Startup integration and config/data teardown remain application-owned. See `architecture/gregg-update.md`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::UpdateError;
use crate::stage::{check_write_permission_for, current_exe_path, elevated_rerun_command};

/// Re-exported resolution so both binaries remove the exact invoked
/// executable rather than an assumed install prefix.
pub use crate::stage::current_exe_path as resolve_uninstall_target;

/// Compare two executable paths using filesystem identity when both paths
/// exist, with a lexical absolute fallback for staged or already-removed
/// targets. This is deliberately basename-independent: two `greggd` files
/// in different installation scopes are different installations.
#[must_use]
pub fn paths_equivalent(left: &Path, right: &Path) -> bool {
    let left = fs::canonicalize(left).unwrap_or_else(|_| absolute_lexical(left));
    let right = fs::canonicalize(right).unwrap_or_else(|_| absolute_lexical(right));
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn absolute_lexical(path: &Path) -> PathBuf {
    // Lexical core is shared with `stage::normalize_lexically` (single
    // normalizer); this wrapper only prepends `current_dir` for relative
    // inputs before delegating, so the `.`/`..` rules cannot drift.
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    crate::stage::normalize_lexically(&absolute)
}

/// Preflight that the install location of `exe_path` is writable before
/// any teardown mutation.
///
/// `operation` is the CLI verb for the elevated rerun hint (`update` or
/// `uninstall`); `purge` appends the destructive flag to the hint so the
/// printed command matches the operator's intent.
pub fn preflight_uninstall_writable(
    exe_path: &Path,
    original_exe: &Path,
    config: Option<&Path>,
    purge: bool,
) -> Result<(), UpdateError> {
    let operation = if purge {
        "uninstall --purge"
    } else {
        "uninstall"
    };
    check_write_permission_for(exe_path, original_exe, config, operation)
}

/// Delete the currently running executable using the already-present
/// `self-replace` dependency (same-filesystem unlink on Unix,
/// deferred running-image delete on Windows).
///
/// The caller must exit promptly afterwards so the Windows deferred
/// delete can complete. Never removes a directory, only the executable.
pub fn self_delete_current_exe(purge: bool, config: Option<&Path>) -> Result<(), UpdateError> {
    let exe = current_exe_path()?;
    self_replace::self_delete_at(&exe).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            let operation = if purge {
                "uninstall --purge"
            } else {
                "uninstall"
            };
            UpdateError::PermissionDenied {
                message: format!("permission denied deleting executable: {e}"),
                elevated: elevated_rerun_command(&exe, operation, config),
            }
        } else {
            UpdateError::Replacement(format!("self-delete failed: {e}"))
        }
    })
}

/// Positive Cargo ownership of an installed executable.
///
/// `root` is the Cargo root whose `bin/<program>[.exe]` is the running
/// binary; `package` is the crate name to hand off to
/// `cargo uninstall --root <root> <package>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoOwnership {
    /// Cargo root owning the installation (parent of `bin/`).
    pub root: PathBuf,
    /// Crate/package name (the Cargo uninstall key).
    pub package: String,
}

impl CargoOwnership {
    /// Exact operator command that removes the package without leaving
    /// stale Cargo tracking metadata.
    ///
    /// The root is quoted for the shell the text is destined for — POSIX
    /// single quotes on Unix, double quotes on Windows — so a Cargo root under
    /// `/home/user name/.cargo` pastes back as one path. `package` is a crate
    /// name, which never contains a space or a quote, and is rendered bare.
    #[must_use]
    pub fn uninstall_command(&self) -> String {
        cargo_uninstall_command(&self.root, &self.package, cfg!(windows))
    }
}

fn cargo_uninstall_command(root: &Path, package: &str, windows: bool) -> String {
    let root = if windows {
        crate::windows_shell_quote(root)
    } else {
        crate::stage::unix_shell_quote(root)
    };
    format!("cargo uninstall --root {root} {package}")
}

/// Derive the candidate Cargo root for an executable path without
/// contacting Cargo.
///
/// Returns the grandparent when the executable sits directly in a `bin`
/// directory (`<root>/bin/<program>[.exe]`); otherwise `None`. This is
/// only a candidate: callers must confirm via [`cargo_lists_package`]
/// (Cargo's own supported interface) before treating the binary as
/// Cargo-owned. A path merely containing `.cargo` is never sufficient.
#[must_use]
pub fn candidate_cargo_root_for_exe(exe_path: &Path, program: &str) -> Option<PathBuf> {
    let file_name = exe_path.file_name()?;
    let expected = if cfg!(windows) {
        format!("{program}.exe")
    } else {
        program.to_string()
    };
    let file_matches = if cfg!(windows) {
        file_name.to_string_lossy().eq_ignore_ascii_case(&expected)
    } else {
        file_name == std::ffi::OsStr::new(&expected)
    };
    if !file_matches {
        return None;
    }
    let bin_dir = exe_path.parent()?;
    let bin_matches = if cfg!(windows) {
        bin_dir
            .file_name()
            .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("bin"))
    } else {
        bin_dir
            .file_name()
            .is_some_and(|name| name == std::ffi::OsStr::new("bin"))
    };
    if !bin_matches {
        return None;
    }
    bin_dir.parent().map(Path::to_path_buf)
}

/// Pure helper: does `cargo install --list [--root <root>]` stdout show
/// `package` as an installed root package?
///
/// Only a line starting with `<package> v` (the stable
/// `cargo install --list` entry shape, e.g. `greggd v1.0.13:`) counts;
/// mentions in dependency lines or similarly-named packages
/// (`greggd-foo`) never count.
#[must_use]
pub fn cargo_list_contains_package(list_stdout: &str, package: &str) -> bool {
    let prefix = format!("{package} v");
    list_stdout.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with(&prefix)
            && trimmed[prefix.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
    })
}

/// Confirm via Cargo's supported interface that `root` has `package`
/// installed.
///
/// Runs bounded `cargo install --list --root <root>` (stdout capped at
/// [`crate::exec::MAX_CARGO_LIST_BYTES`]) and applies
/// [`cargo_list_contains_package`]. Any failure (missing `cargo`,
/// timeout, nonzero exit) means "not positively identified" (`false`),
/// never an error: ordinary bootstrap/manual-binary uninstall must not
/// require Cargo.
pub fn cargo_lists_package(cargo_bin: &str, root: &Path, package: &str) -> bool {
    use std::process::Command;
    use std::time::Duration;

    const LIST_TIMEOUT: Duration = Duration::from_secs(30);
    let mut cmd = Command::new(cargo_bin);
    // The root is passed as a path: a lossy conversion could ask Cargo about
    // a root that is not the one ownership was proven against.
    cmd.args(["install", "--list", "--root"])
        .arg(root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let Ok(output) = crate::exec::run_child_with_timeout_capped(
        cmd,
        LIST_TIMEOUT,
        crate::exec::MAX_CARGO_LIST_BYTES,
    ) else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    cargo_list_contains_package(&String::from_utf8_lossy(&output.stdout), package)
}

/// Detect Cargo ownership of an executable using Cargo's own supported
/// interface.
///
/// The executable path only selects a candidate root (see
/// [`candidate_cargo_root_for_exe`]); ownership is confirmed by
/// `confirm(root, package)`, which the public path wires to
/// [`cargo_lists_package`]. Returns `None` unless confirmation
/// succeeds, so a path merely containing `.cargo` never implies
/// ownership and ordinary bootstrap/manual installs never require
/// Cargo.
pub fn detect_cargo_ownership_with(
    exe_path: &Path,
    program: &str,
    package: &str,
    confirm: impl Fn(&Path, &str) -> bool,
) -> Option<CargoOwnership> {
    let root = candidate_cargo_root_for_exe(exe_path, program)?;
    if confirm(&root, package) {
        Some(CargoOwnership {
            root,
            package: package.to_string(),
        })
    } else {
        None
    }
}

/// Detect Cargo ownership of the currently running executable.
///
/// See [`detect_cargo_ownership_with`] for the ownership boundary.
pub fn detect_cargo_ownership(
    exe_path: &Path,
    program: &str,
    package: &str,
) -> Option<CargoOwnership> {
    let cargo_bin = crate::exec::find_cargo().ok()?;
    detect_cargo_ownership_with(exe_path, program, package, |root, package| {
        cargo_lists_package(&cargo_bin, root, package)
    })
}

/// Run the Cargo-owned handoff: `cargo uninstall --root <root> <package>`
/// with a bounded deadline.
///
/// Removal is metadata-only: stdio is discarded (`Stdio::null`, never
/// buffered) and the deadline is [`crate::exec::CARGO_UNINSTALL_TIMEOUT`]
/// (120s), not the 600s build bound.
///
/// Used only on platforms where removing the running image synchronously
/// is known to work (Unix). Windows callers must fail before mutation
/// with [`CargoOwnership::uninstall_command`] instead, because the
/// running `.exe` cannot be removed while the process is alive.
pub fn cargo_uninstall(ownership: &CargoOwnership) -> Result<(), UpdateError> {
    use std::process::Command;

    let cargo_bin = crate::exec::find_cargo()?;
    let mut cmd = Command::new(&cargo_bin);
    // The root is the exact path the ownership check proved, passed as a path:
    // a lossy conversion could remove a *different* installation of the same
    // package than the one that was identified as owned.
    cmd.args(["uninstall", "--root"])
        .arg(&ownership.root)
        .arg(&ownership.package)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let output = crate::exec::run_command_with_timeout_for_cargo(
        cmd,
        crate::exec::CARGO_UNINSTALL_TIMEOUT,
        "uninstall",
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(UpdateError::CargoFallback(format!(
            "cargo uninstall {} --root {} failed (status {:?})",
            ownership.package,
            ownership.root.display(),
            output.status.code()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Platform-expected executable file name for tests.
    fn exe_name(program: &str) -> String {
        if cfg!(windows) {
            format!("{program}.exe")
        } else {
            program.to_string()
        }
    }

    #[test]
    fn candidate_root_requires_bin_layout_and_program_name() {
        let cargo_exe = PathBuf::from("/home/u/.cargo")
            .join("bin")
            .join(exe_name("greggd"));
        assert_eq!(
            candidate_cargo_root_for_exe(&cargo_exe, "greggd"),
            Some(PathBuf::from("/home/u/.cargo"))
        );
        // Wrong program name is never a candidate.
        let other_exe = PathBuf::from("/home/u/.cargo")
            .join("bin")
            .join(exe_name("gregg"));
        assert_eq!(candidate_cargo_root_for_exe(&other_exe, "greggd"), None);
        // A system prefix still matches the `<root>/bin/<program>` layout.
        let system_exe = PathBuf::from("/usr/local")
            .join("bin")
            .join(exe_name("greggd"));
        assert_eq!(
            candidate_cargo_root_for_exe(&system_exe, "greggd"),
            Some(PathBuf::from("/usr/local"))
        );
        // Not under a `bin` directory: no candidate.
        let nested_exe = PathBuf::from("/opt/greggd").join(exe_name("greggd"));
        assert_eq!(candidate_cargo_root_for_exe(&nested_exe, "greggd"), None);
        // A path merely containing `.cargo` without the bin layout is
        // not a candidate.
        let bare_exe = PathBuf::from("/home/u/.cargo").join(exe_name("greggd"));
        assert_eq!(candidate_cargo_root_for_exe(&bare_exe, "greggd"), None);
    }

    #[test]
    fn cargo_list_matching_requires_package_version_entry() {
        let listing = "greggd v1.0.13:\n    greggd\n";
        assert!(cargo_list_contains_package(listing, "greggd"));
        assert!(!cargo_list_contains_package(listing, "gregg"));
        // Similarly-named packages never count.
        assert!(!cargo_list_contains_package(
            "greggd-foo v1.0.0:\n    greggd-foo\n",
            "greggd"
        ));
        // Dependency mentions and prose never count.
        assert!(!cargo_list_contains_package(
            "some tool (uses greggd v1 internally)\n",
            "greggd"
        ));
        assert!(!cargo_list_contains_package("", "greggd"));
    }

    #[test]
    fn ownership_never_guessed_from_pathname_alone() {
        let exe = PathBuf::from("/home/u/.cargo")
            .join("bin")
            .join(exe_name("greggd"));
        // Even a textbook Cargo path is not owned without Cargo's own
        // confirmation.
        assert_eq!(
            detect_cargo_ownership_with(&exe, "greggd", "greggd", |_, _| false),
            None
        );
        assert_eq!(
            detect_cargo_ownership_with(&exe, "greggd", "greggd", |_, _| true),
            Some(CargoOwnership {
                root: PathBuf::from("/home/u/.cargo"),
                package: "greggd".to_string(),
            })
        );
        // Layout-matching paths confirm through Cargo; anything else is
        // never owned regardless of confirmation.
        let system_exe = PathBuf::from("/usr/local")
            .join("bin")
            .join(exe_name("greggd"));
        assert_eq!(
            detect_cargo_ownership_with(&system_exe, "greggd", "greggd", |_, _| true),
            Some(CargoOwnership {
                root: PathBuf::from("/usr/local"),
                package: "greggd".to_string(),
            })
        );
        let nested_exe = PathBuf::from("/opt/greggd").join(exe_name("greggd"));
        assert_eq!(
            detect_cargo_ownership_with(&nested_exe, "greggd", "greggd", |_, _| true),
            None
        );
    }

    #[test]
    fn handoff_command_quotes_the_cargo_root() {
        let ownership = CargoOwnership {
            root: PathBuf::from("/home/u/.cargo"),
            package: "greggd".to_string(),
        };
        #[cfg(not(windows))]
        assert_eq!(
            ownership.uninstall_command(),
            "cargo uninstall --root '/home/u/.cargo' greggd"
        );
        #[cfg(windows)]
        assert_eq!(
            ownership.uninstall_command(),
            "cargo uninstall --root \"/home/u/.cargo\" greggd"
        );

        // A Cargo root under a home directory with a space is one argument,
        // not two — this string is the operator's documented handoff.
        let spaced = CargoOwnership {
            root: PathBuf::from("/home/user name/.cargo"),
            package: "greggd".to_string(),
        };
        #[cfg(not(windows))]
        assert_eq!(
            spaced.uninstall_command(),
            "cargo uninstall --root '/home/user name/.cargo' greggd"
        );
        #[cfg(windows)]
        assert_eq!(
            spaced.uninstall_command(),
            "cargo uninstall --root \"/home/user name/.cargo\" greggd"
        );
    }

    #[test]
    fn cargo_candidate_compares_case_sensitively_on_unix() {
        #[cfg(not(windows))]
        {
            let upper_bin = PathBuf::from("/root/BIN/greggd");
            assert_eq!(candidate_cargo_root_for_exe(&upper_bin, "greggd"), None);
            let upper_exe = PathBuf::from("/root/bin/Greggd");
            assert_eq!(candidate_cargo_root_for_exe(&upper_exe, "greggd"), None);
            let exact = PathBuf::from("/root/bin/greggd");
            assert_eq!(
                candidate_cargo_root_for_exe(&exact, "greggd"),
                Some(PathBuf::from("/root"))
            );
        }
        #[cfg(windows)]
        {
            let upper_bin = PathBuf::from(r"C:\root\BIN\greggd.exe");
            assert_eq!(
                candidate_cargo_root_for_exe(&upper_bin, "greggd"),
                Some(PathBuf::from(r"C:\root"))
            );
            let upper_exe = PathBuf::from(r"C:\root\bin\Greggd.EXE");
            assert_eq!(
                candidate_cargo_root_for_exe(&upper_exe, "greggd"),
                Some(PathBuf::from(r"C:\root"))
            );
        }
    }

    #[test]
    fn windows_cargo_hint_quotes_quotes_and_trailing_backslashes() {
        assert_eq!(
            cargo_uninstall_command(Path::new("C:\\say \"hi\"\\greggd\\"), "greggd", true),
            r#"cargo uninstall --root "C:\say \"hi\"\greggd\\" greggd"#
        );
        assert_eq!(
            cargo_uninstall_command(Path::new("C:\\Users\\a'b\\"), "greggd", true),
            r#"cargo uninstall --root "C:\Users\a'b\\" greggd"#
        );
    }

    #[test]
    fn preflight_hint_names_uninstall_operation() {
        // A read-only directory deterministically denies the probe file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = crate::stage::create_temp_dir("gregg-uninstall-preflight").unwrap();
            let dir_path = dir.path().to_path_buf();
            let exe = dir_path.join("greggd");
            std::fs::write(&exe, b"x").unwrap();
            std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o555)).unwrap();
            let err = preflight_uninstall_writable(&exe, &exe, None, false).unwrap_err();
            // Root can still write; only assert when denial actually occurs.
            if let UpdateError::PermissionDenied { elevated, .. } = err {
                assert!(elevated.contains("uninstall"));
                assert!(!elevated.contains("update"));
            }
            std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    #[test]
    fn paths_equivalent_normalizes_lexical_spellings() {
        let path = std::env::temp_dir().join("gregg-path-identity");
        assert!(paths_equivalent(&path, &path.join("child").join("..")));
        assert!(!paths_equivalent(&path, &path.with_file_name("other")));
    }

    #[test]
    fn elevated_hint_carries_purge_flag() {
        let err = UpdateError::PermissionDenied {
            message: "permission denied writing to /usr/local/bin".to_string(),
            elevated: "sudo /usr/local/bin/greggd uninstall --purge".to_string(),
        };
        assert!(err.to_string().contains("uninstall --purge"));
    }
}
