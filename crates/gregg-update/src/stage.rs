//! Private staging, current-executable resolution, permission probes,
//! and atomic replacement.
//!
//! Staging uses an exclusive owner-private `tempfile::TempDir` that is
//! removed on drop, so a failed prepared update never mutates the installed
//! executable. Replacement uses `self-replace` (same-filesystem atomic
//! rename on Unix, running-image-safe replacement on Windows).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tempfile::{Builder, TempDir};

use crate::error::UpdateError;

/// Per-process probe sequence so two probes within the same nanosecond (or on
/// a pre-epoch clock that always yields `0`) never share a name.
static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Quote a path for a POSIX shell command line.
///
/// Wraps in single quotes and escapes an embedded `'` as `'\''`, so a path
/// with a space stays one word and `$`, backticks, globs, and every other
/// metacharacter stay literal. Same convention as the `shell_quote` helper in
/// `greggd`'s startup writer; it is duplicated rather than imported because
/// the crate dependency is one-way (`greggd` depends on `gregg-update`).
///
/// Display-only, so this is the one place a path may be rendered lossy: bytes
/// that are not UTF-8 cannot be spelled as a single-quoted literal. Command
/// arguments and filesystem paths in this crate are never lossy-converted.
#[must_use]
pub fn unix_shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// Quote a path for a Windows command line using the `CommandLineToArgvW`
/// rules: surround in double quotes, double each backslash that precedes a
/// quote plus one literal-quote backslash, and double trailing backslashes
/// before the closing quote.
#[must_use]
pub fn windows_shell_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in text.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes.saturating_mul(2).saturating_add(1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                out.push(ch);
                backslashes = 0;
            }
        }
    }
    // Trailing backslashes precede the closing quote, so CommandLineToArgvW
    // requires them doubled.
    for _ in 0..backslashes {
        out.push('\\');
        out.push('\\');
    }
    out.push('"');
    out
}

/// Quote a path as a PowerShell single-quoted literal.
///
/// Inside single quotes PowerShell expands neither `$`, backticks nor `%`;
/// an embedded `'` is represented by doubling it. This is for copy-paste
/// PowerShell invocations, not for a command line parsed by
/// `CommandLineToArgvW` (see [`windows_shell_quote`]).
#[must_use]
pub fn windows_powershell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "''"))
}

/// Render a copy-paste PowerShell invocation for `exe` with `operation`.
///
/// PowerShell needs the call operator (`&`) before a quoted executable path;
/// a leading quoted word is a string expression, not a command. The
/// executable and any selected config are single-quoted literals.
#[must_use]
pub fn windows_powershell_command(exe: &Path, operation: &str, config: Option<&Path>) -> String {
    let exe = windows_powershell_quote(exe);
    let config = config.map(|path| format!(" --config {}", windows_powershell_quote(path)));
    format!("& {exe}{} {operation}", config.unwrap_or_default())
}

/// Render the exact command an operator should rerun with the privilege level
/// required by the host platform, naming the selected config when one differs
/// from the default placement. The updater never performs elevation itself.
///
/// `operation` is deliberately left unquoted: every call site passes a
/// controlled literal from this crate's own vocabulary (`update`, `uninstall`,
/// `uninstall --purge`) — verbs and flags, never a path or other input — so it
/// carries no metacharacter. The executable and config are real data and are
/// quoted for the platform shell: POSIX single quotes on Unix, and a
/// PowerShell `&` invocation with single-quoted literals on Windows.
#[must_use]
pub fn elevated_rerun_command(exe: &Path, operation: &str, config: Option<&Path>) -> String {
    #[cfg(windows)]
    {
        format!(
            "run from an Administrator terminal/PowerShell: {}",
            windows_powershell_command(exe, operation, config)
        )
    }
    #[cfg(not(windows))]
    {
        let exe = unix_shell_quote(exe);
        let config = config.map(|path| format!(" --config {}", unix_shell_quote(path)));
        format!("sudo {exe}{} {operation}", config.unwrap_or_default())
    }
}

/// Render the exact elevated rerun hint for the default configuration.
///
/// Kept as the config-free convenience wrapper over
/// [`elevated_rerun_command`]; callers with a selected config pass it through
/// the config-aware form so the hint stays copy-paste rerunnable.
#[must_use]
pub fn elevated_rerun_hint(exe: &Path, operation: &str) -> String {
    elevated_rerun_command(exe, operation, None)
}

/// Create an exclusive owner-private temp dir for update staging.
/// On Unix the directory mode is `0o700`.
pub fn create_temp_dir(prefix: &str) -> Result<TempDir, UpdateError> {
    let temp_dir = Builder::new()
        .prefix(prefix)
        .tempdir()
        .map_err(|e| UpdateError::Io(format!("failed to create private temp dir: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp_dir.path(), fs::Permissions::from_mode(0o700))
            .map_err(|e| UpdateError::Io(format!("failed to secure private temp dir: {e}")))?;
    }
    Ok(temp_dir)
}

/// A fully prepared, verified update candidate.
///
/// Holds the staging directory guard so the candidate is removed if the
/// caller drops it without replacing.
pub struct StagedCandidate {
    _temp_dir: TempDir,
    path: PathBuf,
}

impl StagedCandidate {
    /// Create a staged candidate from an already-prepared temp dir.
    #[must_use]
    pub fn new(temp_dir: TempDir, path: PathBuf) -> Self {
        Self {
            _temp_dir: temp_dir,
            path,
        }
    }

    /// Path of the verified candidate executable.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl std::fmt::Debug for StagedCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedCandidate")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Resolve the current executable, canonicalizing symlinks so
/// replacement targets the real installed file (mirroring `self-replace`
/// semantics).
pub fn current_exe_path() -> Result<PathBuf, UpdateError> {
    let exe = std::env::current_exe()
        .map_err(|e| UpdateError::CurrentExe(format!("current_exe failed: {e}")))?;
    // On Unix, current_exe may be via /proc/self/exe which is already canonical.
    // Try canonicalize for symlink handling; fallback to original if fails.
    if let Ok(canonical) = exe.canonicalize() {
        Ok(canonical)
    } else {
        // Fallback: check symlink one level like self-replace does.
        if fs::symlink_metadata(&exe).is_ok_and(|m| m.file_type().is_symlink()) {
            if let Ok(target) = fs::read_link(&exe) {
                if target.is_relative() {
                    if let Some(parent) = exe.parent() {
                        return Ok(normalize_lexically(&parent.join(target)));
                    }
                }
                return Ok(target);
            }
        }
        Ok(exe)
    }
}

/// Lexically normalize `.`/`..` segments without I/O (the target may not
/// exist, so `canonicalize` is not an option on this fallback path).
///
/// Shared with `crate::uninstall` (made `pub(crate)` for that purpose):
/// there is intentionally one lexical normalizer for both the update
/// permission probe and the uninstall path-identity fallback.
pub(crate) fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // Pop a trailing normal segment; never pop the filesystem
                // root, and preserve leading `..` on relative paths.
                // Use `has_root` (not `is_absolute`): on Windows a
                // drive-relative root like `\` has a root but is not
                // absolute (no drive prefix), and `..` above it must still
                // stay at the root.
                if out.file_name().is_some() {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Probe whether the install location is writable by attempting to create
/// an exclusive probe file in the executable's parent directory.
///
/// Must run before any download so permission failures fail fast with an
/// actionable elevated command instead of after minutes of fetching.
/// `operation` is the CLI verb rendered in the rerun hint (`update` or
/// `uninstall [--purge]`); it never changes what is probed.
///
/// The probe checks directory creatability (not file append writability)
/// deliberately: replacement is a same-filesystem atomic rename via
/// `self-replace`, which requires parent-directory write permission.
/// Opening the existing file with `append(true)` would test a different
/// operation and remains TOCTOU either way, so it is not probed.
/// Probe whether `dir` accepts a temporary file, failing with the exact
/// elevated rerun hint when it does not.
///
/// Shared by executable replacement/uninstall and by callers that must prove
/// a config or startup-artifact directory is writable before tearing anything
/// down. `original_exe` and `operation` only shape the rerun hint
/// (`update`, `uninstall`, `uninstall --purge`).
pub fn check_directory_writable_for(
    dir: &Path,
    original_exe: &Path,
    config: Option<&Path>,
    operation: &str,
) -> Result<(), UpdateError> {
    // Retry on `AlreadyExists`: mix timestamp, per-process sequence, and
    // attempt index so a pre-epoch clock (timestamp `0`) or same-nanosecond
    // probes never collide deterministically.
    let pid = std::process::id();
    for attempt in 0..3 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
        let probe = dir.join(format!(
            ".gregg-update-perm-{pid}-{nanos}-{seq}-{attempt}.tmp",
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(_) => {
                let _ = fs::remove_file(&probe);
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                return Err(UpdateError::PermissionDenied {
                    message: format!("permission denied writing to {}", dir.display()),
                    elevated: elevated_rerun_command(original_exe, operation, config),
                });
            }
            Err(e) => {
                return Err(UpdateError::Io(format!(
                    "permission probe failed for {}: {e}",
                    dir.display()
                )));
            }
        }
    }
    Err(UpdateError::Io(format!(
        "permission probe collided for {}",
        dir.display()
    )))
}

pub fn check_write_permission_for(
    exe_path: &Path,
    original_exe: &Path,
    config: Option<&Path>,
    operation: &str,
) -> Result<(), UpdateError> {
    let parent = exe_path.parent().ok_or_else(|| {
        UpdateError::Io(format!(
            "executable has no parent directory: {}",
            exe_path.display()
        ))
    })?;
    check_directory_writable_for(parent, original_exe, config, operation)
}

/// Probe whether the install location is writable, with the elevated
/// rerun hint naming the `update` operation.
///
/// Thin wrapper over [`check_write_permission_for`] preserving the
/// established update-contract hint.
pub fn check_write_permission(exe_path: &Path, original_exe: &Path) -> Result<(), UpdateError> {
    check_write_permission_for(exe_path, original_exe, None, "update")
}

/// Replace the current executable with a verified candidate.
///
/// On Unix this is a same-filesystem atomic rename where practical and
/// preserves symlink targets; on Windows it handles the running-image
/// semantics. Never overwrites a symlink file itself.
pub fn replace_current_exe(
    candidate: &Path,
    program: &str,
    config: Option<&Path>,
) -> Result<(), UpdateError> {
    self_replace::self_replace(candidate).map_err(|e| {
        if e.kind() == io::ErrorKind::PermissionDenied {
            UpdateError::PermissionDenied {
                message: format!("permission denied replacing executable: {e}"),
                elevated: elevated_rerun_command(
                    &std::env::current_exe().unwrap_or_else(|_| PathBuf::from(program)),
                    "update",
                    config,
                ),
            }
        } else {
            UpdateError::Replacement(format!("self-replace failed: {e}"))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_staging_is_exclusive_and_cleans_up() {
        let first = create_temp_dir("gregg-update-test-stage").unwrap();
        let second = create_temp_dir("gregg-update-test-stage").unwrap();
        assert_ne!(first.path(), second.path());
        assert!(first.path().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(first.path()).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let path = first.path().join("candidate");
        fs::write(&path, b"candidate").unwrap();
        let first_path = first.path().to_path_buf();
        drop(first);
        assert!(!first_path.exists());
        drop(second);
    }

    #[test]
    fn permission_error_contains_elevated_command() {
        let err = UpdateError::PermissionDenied {
            message: "permission denied writing to /usr/local/bin".to_string(),
            elevated: elevated_rerun_hint(Path::new("/usr/local/bin/gregg"), "update"),
        };
        let msg = err.to_string();
        #[cfg(not(windows))]
        assert!(msg.contains("sudo '/usr/local/bin/gregg' update"));
        #[cfg(windows)]
        {
            assert!(msg.contains("Administrator"));
            assert!(msg.contains("update"));
            assert!(!msg.contains("sudo"));
        }
    }

    #[test]
    fn directory_probe_succeeds_and_rejects_a_non_directory_path() {
        let dir = create_temp_dir("gregg-update-test-probe").unwrap();
        check_directory_writable_for(
            dir.path(),
            Path::new("/usr/local/bin/gregg"),
            None,
            "uninstall --purge",
        )
        .expect("a fresh private directory is writable");
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            0,
            "the probe must remove its temporary file"
        );

        let blocker = dir.path().join("not-a-dir");
        fs::write(&blocker, b"x").unwrap();
        let error = check_directory_writable_for(
            &blocker,
            Path::new("/usr/local/bin/gregg"),
            None,
            "uninstall",
        )
        .expect_err("a regular file is not a writable directory");
        assert!(
            matches!(error, UpdateError::Io(_)),
            "unexpected probe error: {error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn directory_probe_permission_failure_carries_the_uninstall_hint() {
        use std::os::unix::fs::PermissionsExt;
        let parent = create_temp_dir("gregg-update-test-probe-perm").unwrap();
        let dir = parent.path().join("locked");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let result = check_directory_writable_for(
            &dir,
            Path::new("/usr/local/bin/gregg"),
            None,
            "uninstall --purge",
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        // Root can still write into a 0555 directory; assert the denial shape
        // only when the probe actually observed one.
        if let Err(UpdateError::PermissionDenied { message, elevated }) = result {
            assert!(message.contains("permission denied writing to"));
            assert!(elevated.contains("uninstall --purge"));
            assert!(elevated.contains("sudo '/usr/local/bin/gregg'"));
        } else if let Err(other) = result {
            panic!("unexpected probe error: {other}");
        }
    }

    #[test]
    fn elevated_hint_preserves_exact_operation() {
        let hint = elevated_rerun_hint(Path::new("/tmp/greggd"), "uninstall --purge");
        assert!(hint.contains("uninstall --purge"));
        #[cfg(not(windows))]
        assert!(hint.starts_with("sudo '/tmp/greggd'"));
        #[cfg(windows)]
        {
            assert!(hint.contains("Administrator"));
            assert!(!hint.contains("sudo"));
        }
    }

    #[test]
    fn shell_quote_renders_posix_single_quoted_literal() {
        // Plain path: quoted, so the shape can never depend on the content.
        assert_eq!(
            unix_shell_quote(Path::new("/usr/local/bin/greggd")),
            "'/usr/local/bin/greggd'"
        );
        // The reported bug: an install path with a space.
        assert_eq!(
            unix_shell_quote(Path::new("/opt/My Tools/greggd")),
            "'/opt/My Tools/greggd'"
        );
        // An embedded single quote closes and reopens the literal: `'\''`.
        assert_eq!(
            unix_shell_quote(Path::new("/opt/it's here/greggd")),
            "'/opt/it'\\''s here/greggd'"
        );
        // Metacharacters are inert inside single quotes — no `$` or backtick
        // expansion reaches the shell.
        let inert = unix_shell_quote(Path::new("/opt/$HOME `id` */greggd"));
        assert_eq!(inert, "'/opt/$HOME `id` */greggd'");
        assert!(inert.starts_with('\'') && inert.ends_with('\''));
        // Empty input still yields a valid (empty) quoted word.
        assert_eq!(unix_shell_quote(Path::new("")), "''");
    }

    #[test]
    fn elevated_hint_quotes_a_path_with_spaces() {
        // The operator pastes this verbatim: an unquoted path here runs
        // `/opt/My` with `Tools/greggd` as arguments and silently fails.
        let hint = elevated_rerun_hint(Path::new("/opt/My Tools/greggd"), "update");
        #[cfg(not(windows))]
        assert_eq!(hint, "sudo '/opt/My Tools/greggd' update");
        #[cfg(windows)]
        assert_eq!(
            hint,
            "run from an Administrator terminal/PowerShell: & '/opt/My Tools/greggd' update"
        );
        // A hostile path cannot escape the literal.
        #[cfg_attr(windows, allow(unused_variables))]
        let hostile = elevated_rerun_hint(Path::new("/tmp/a;rm -rf ~/'x"), "uninstall");
        #[cfg(not(windows))]
        assert_eq!(hostile, "sudo '/tmp/a;rm -rf ~/'\\''x' uninstall");
    }

    #[test]
    fn elevated_hint_carries_selected_config() {
        let hint = elevated_rerun_command(
            Path::new("/opt/My Tools/gregg"),
            "uninstall --purge",
            Some(Path::new("/home/u/custom config/gregg.toml")),
        );
        #[cfg(not(windows))]
        assert_eq!(
            hint,
            "sudo '/opt/My Tools/gregg' --config '/home/u/custom config/gregg.toml' uninstall --purge"
        );
        #[cfg(windows)]
        {
            assert!(hint.contains("Administrator"));
            assert!(!hint.contains("sudo"));
            assert!(hint.contains("--config '/home/u/custom config/gregg.toml'"));
            assert!(hint.contains("uninstall --purge"));
        }
    }

    #[test]
    fn windows_quoting_escapes_quotes_and_trailing_backslashes() {
        assert_eq!(
            windows_shell_quote(Path::new("C:\\Program Files\\gregg.exe")),
            "\"C:\\Program Files\\gregg.exe\""
        );
        assert_eq!(windows_shell_quote(Path::new("C:\\a\\")), "\"C:\\a\\\\\"");
        assert_eq!(
            windows_shell_quote(Path::new("C:\\say \"hi\".exe")),
            "\"C:\\say \\\"hi\\\".exe\""
        );
        // Backslashes immediately before an embedded quote double plus one
        // so the quote stays literal instead of closing the argument.
        assert_eq!(
            windows_shell_quote(Path::new("C:\\a\\\"b")),
            r#""C:\a\\\"b""#
        );
    }

    #[test]
    fn windows_powershell_quote_uses_single_quoted_literals() {
        assert_eq!(
            windows_powershell_quote(Path::new("C:\\Program Files\\gregg.exe")),
            "'C:\\Program Files\\gregg.exe'"
        );
        assert_eq!(
            windows_powershell_quote(Path::new("C:\\Users\\O'Brien\\gregg.exe")),
            "'C:\\Users\\O''Brien\\gregg.exe'"
        );
        assert_eq!(
            windows_powershell_quote(Path::new("C:\\$HOME %TEMP% `id`\\gregg.exe")),
            "'C:\\$HOME %TEMP% `id`\\gregg.exe'",
            "single quotes keep PowerShell expansions literal"
        );
    }

    #[test]
    fn windows_powershell_command_uses_the_call_operator() {
        assert_eq!(
            windows_powershell_command(Path::new("C:\\Program Files\\greggd.exe"), "update", None),
            "& 'C:\\Program Files\\greggd.exe' update"
        );
        assert_eq!(
            windows_powershell_command(
                Path::new("C:\\Program Files\\it's greggd.exe"),
                "uninstall --purge",
                Some(Path::new("C:\\Program Data\\it's greggd.toml"))
            ),
            "& 'C:\\Program Files\\it''s greggd.exe' --config 'C:\\Program Data\\it''s greggd.toml' uninstall --purge"
        );
        assert_eq!(
            elevated_rerun_command(Path::new("C:\\gregg.exe"), "update", None),
            {
                #[cfg(windows)]
                {
                    "run from an Administrator terminal/PowerShell: & 'C:\\gregg.exe' update"
                }
                #[cfg(not(windows))]
                {
                    "sudo 'C:\\gregg.exe' update"
                }
            }
        );
    }

    #[test]
    fn lexical_normalization_collapses_dot_segments() {
        assert_eq!(
            normalize_lexically(Path::new("/a/b/../c")),
            PathBuf::from("/a/c")
        );
        assert_eq!(
            normalize_lexically(Path::new("/a/./b/../../c")),
            PathBuf::from("/c")
        );
        assert_eq!(normalize_lexically(Path::new("a/../b")), PathBuf::from("b"));
        // Leading `..` on relative paths is preserved; `..` above the
        // filesystem root stays at the root.
        assert_eq!(
            normalize_lexically(Path::new("../a")),
            PathBuf::from("../a")
        );
        assert_eq!(normalize_lexically(Path::new("/../a")), PathBuf::from("/a"));
    }
}
