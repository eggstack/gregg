//! Shell quoting, cron watchdog block rendering/merging, and cron installation.

use super::install::InstallError;
use super::process::{
    run_bounded_command, run_bounded_command_with_stdin, MANAGER_COMMAND_TIMEOUT,
};
use super::ArtifactOwnership;
use std::fmt;
use std::fmt::Write as FmtWrite;
use std::io::{self};
use std::path::{Path, PathBuf};

// ── Shell quoting ─────────────────────────────────────────────────────────
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellQuoteError {
    ContainsControl { path: String },
    ContainsNewline { path: String },
}
impl fmt::Display for ShellQuoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContainsControl { path } => {
                write!(
                    f,
                    "path contains control character and cannot be shell-quoted: {path:?}"
                )
            }
            Self::ContainsNewline { path } => {
                write!(
                    f,
                    "path contains newline and cannot be shell-quoted: {path:?}"
                )
            }
        }
    }
}
impl std::error::Error for ShellQuoteError {}

/// Quote a path for safe inclusion in a POSIX shell cron line.
///
/// Wraps in single quotes and escapes embedded single quotes as `'\''`.
/// Rejects paths containing newlines or control characters.
pub fn shell_quote(path: &Path) -> Result<String, ShellQuoteError> {
    let s = path.to_string_lossy().to_string();
    if s.contains('\n') || s.contains('\r') {
        return Err(ShellQuoteError::ContainsNewline { path: s });
    }
    if s.chars().any(char::is_control) {
        return Err(ShellQuoteError::ContainsControl { path: s });
    }
    // Escape single quotes: ' -> '\''
    let escaped = s.replace('\'', "'\\''");
    Ok(format!("'{escaped}'"))
}
// ── Cron block rendering ──────────────────────────────────────────────────
pub const CRON_MANAGED_MARKER: &str = "# greggd managed watchdog";

/// Classify the managed cron block by the executable it actually invokes.
/// The marker alone is not ownership evidence.
///
/// NOTE: this is exe-scoped ownership only — a block invoking the same
/// executable with a *different* `--config` still classifies `Owned`.
/// Callers that must not remove another config's watchdog should use
/// [`cron_block_ownership_for_config`], which additionally compares the
/// block's config identity.
pub fn cron_block_ownership(crontab: &str, exe: &Path) -> ArtifactOwnership {
    let lines: Vec<&str> = crontab.lines().collect();
    let markers: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| (line.trim() == CRON_MANAGED_MARKER).then_some(index))
        .collect();
    let Some(&marker) = markers.first() else {
        return ArtifactOwnership::Absent;
    };
    if markers.len() != 1 || marker + 2 >= lines.len() {
        return ArtifactOwnership::Unknown;
    }
    let first = parse_cron_command_target(lines[marker + 1]);
    let second = parse_cron_command_target(lines[marker + 2]);
    let (Ok(first), Ok(second)) = (first, second) else {
        return ArtifactOwnership::Unknown;
    };
    if lines
        .get(marker + 3)
        .is_some_and(|line| line.contains("croncheck"))
    {
        return ArtifactOwnership::Unknown;
    }
    if first != second {
        return ArtifactOwnership::Unknown;
    }
    if gregg_update::uninstall::paths_equivalent(&first, exe) {
        ArtifactOwnership::Owned
    } else {
        ArtifactOwnership::Foreign
    }
}

fn parse_cron_command_target(line: &str) -> Result<PathBuf, ()> {
    parse_cron_command_parts(line).map(|(exe, _)| exe)
}

/// Decode the leading shell-quoted word emitted by [`shell_quote`].
///
/// An embedded `'` is encoded as `'\''`, so one quoted path spans several
/// single-quoted segments joined by `\'`. Returns the decoded word and the
/// untouched remainder after it.
fn decode_shell_quoted_word(input: &str) -> Option<(String, &str)> {
    let mut rest = input;
    let mut decoded = String::new();
    loop {
        let after_quote = rest.strip_prefix('\'')?;
        let end = after_quote.find('\'')?;
        decoded.push_str(&after_quote[..end]);
        rest = &after_quote[end + 1..];
        if let Some(after_escape) = rest.strip_prefix("\\'") {
            decoded.push('\'');
            rest = after_escape;
        } else {
            return Some((decoded, rest));
        }
    }
}

/// Parse a managed cron command line into its executable and optional
/// `--config` identity. Returns `(exe, config)` where `config` is `None`
/// for implicit-default blocks (no `--config` flag).
fn parse_cron_command_parts(line: &str) -> Result<(PathBuf, Option<PathBuf>), ()> {
    let command = if let Some(rest) = line.strip_prefix("@reboot ") {
        rest
    } else {
        let mut fields = line.splitn(6, char::is_whitespace);
        for _ in 0..5 {
            fields.next().ok_or(())?;
        }
        fields.next().ok_or(())?.trim_start()
    };
    let (target, remainder) = decode_shell_quoted_word(command).ok_or(())?;
    let remainder = remainder.trim();
    if target.is_empty()
        || remainder.contains([';', '|', '&', '$', '\n', '\r'])
        || !(remainder == "croncheck" || remainder.ends_with(" croncheck"))
    {
        return Err(());
    }
    // Strip the trailing `croncheck` verb to isolate `--config '...'`.
    let args = remainder.strip_suffix("croncheck").ok_or(())?.trim();
    let config = if args.is_empty() {
        None
    } else {
        let cfg_quoted = args.strip_prefix("--config").ok_or(())?.trim();
        let (decoded, rest) = decode_shell_quoted_word(cfg_quoted).ok_or(())?;
        if !rest.trim().is_empty() || decoded.is_empty() {
            return Err(());
        }
        Some(PathBuf::from(decoded))
    };
    Ok((PathBuf::from(target), config))
}

/// Config-aware ownership: `Owned` only when the block invokes `exe` *and*
/// its config identity matches the selected config (`explicit` selects
/// whether `--config <config>` or an implicit block is expected).
pub fn cron_block_ownership_for_config(
    crontab: &str,
    exe: &Path,
    config: &Path,
    explicit: bool,
) -> ArtifactOwnership {
    match cron_block_ownership(crontab, exe) {
        ArtifactOwnership::Owned => {}
        other => return other,
    }
    let lines: Vec<&str> = crontab.lines().collect();
    let Some(marker) = lines
        .iter()
        .enumerate()
        .find_map(|(index, line)| (line.trim() == CRON_MANAGED_MARKER).then_some(index))
    else {
        return ArtifactOwnership::Absent;
    };
    // `cron_block_ownership` already validated shape (two matching exe
    // targets); re-parse configs here.
    let Ok((_, first_cfg)) = parse_cron_command_parts(lines.get(marker + 1).unwrap_or(&"")) else {
        return ArtifactOwnership::Unknown;
    };
    let Ok((_, second_cfg)) = parse_cron_command_parts(lines.get(marker + 2).unwrap_or(&"")) else {
        return ArtifactOwnership::Unknown;
    };
    if first_cfg != second_cfg {
        return ArtifactOwnership::Unknown;
    }
    let matches_selected = match (&first_cfg, explicit) {
        (Some(block_cfg), true) => block_cfg == config,
        (None, false) => true,
        _ => false,
    };
    if matches_selected {
        ArtifactOwnership::Owned
    } else {
        ArtifactOwnership::Foreign
    }
}

/// Render the canonical cron block for the given executable and config.
///
/// Returns a string with trailing newline after each line, including final.
pub fn cron_block(exe: &Path, config: &Path, explicit: bool) -> Result<String, ShellQuoteError> {
    let exe_q = shell_quote(exe)?;
    let mut block = String::new();
    block.push_str(CRON_MANAGED_MARKER);
    block.push('\n');
    if explicit {
        let cfg_q = shell_quote(config)?;
        let _ = writeln!(block, "@reboot {exe_q} --config {cfg_q} croncheck");
        let _ = writeln!(block, "* * * * * {exe_q} --config {cfg_q} croncheck");
    } else {
        // For implicit default config, omit --config so daemon can use
        // default-path logic (missing file -> defaults). However cron is
        // user-owned and we want deterministic behavior; we still support
        // implicit by not adding --config. Callers that want explicit config
        // should pass explicit = true.
        let _ = writeln!(block, "@reboot {exe_q} croncheck");
        let _ = writeln!(block, "* * * * * {exe_q} croncheck");
    }
    Ok(block)
}

/// Convenience that always includes --config (the common Linux cron path).
pub fn cron_block_with_config(exe: &Path, config: &Path) -> Result<String, ShellQuoteError> {
    cron_block(exe, config, true)
}
// ── Crontab merging ───────────────────────────────────────────────────────

/// Remove any previously installed Gregg managed block from a crontab.
///
/// The block is identified by the marker line `CRON_MANAGED_MARKER` and any
/// following lines that contain `croncheck` (the two cron
/// schedule lines). Byte-for-byte preservation of unrelated lines is the goal.
pub fn remove_managed_cron_block(crontab: &str) -> String {
    let mut out = Vec::new();
    let mut lines = crontab.lines().peekable();
    while let Some(line) = lines.next() {
        if line.trim() == CRON_MANAGED_MARKER {
            // Skip this marker and any immediately following croncheck lines.
            while let Some(next) = lines.peek() {
                if next.contains("croncheck") {
                    lines.next();
                } else {
                    break;
                }
            }
            continue;
        }
        // Also handle BEGIN/END style if somehow present (defensive).
        if line.trim() == "# BEGIN greggd managed watchdog" {
            for next in lines.by_ref() {
                if next.trim() == "# END greggd managed watchdog" {
                    break;
                }
            }
            continue;
        }
        out.push(line);
    }
    // Reconstruct with trailing newline handling: preserve original's final
    // newline semantics, but ensure we don't produce spurious blank lines at end.
    // `lines()` strips trailing newline, so we need to decide.
    let mut result = out.join("\n");
    if !crontab.is_empty() && crontab.ends_with('\n') && !result.is_empty() {
        result.push('\n');
    } else if result.is_empty() && !out.is_empty() {
        // Empty but had lines? keep as is.
    }
    // If original had no trailing newline but we removed block, keep no extra.
    // Ensure we don't leave double newlines from removal: out.join already does.
    result
}

/// True when this managed block invokes `exe` with the selected config
/// identity, so it is the one this install/uninstall owns.
///
/// Every command in the block must parse and agree: a block whose lines
/// disagree with each other is not provably owned by anything and is preserved.
fn block_is_owned_by(exe: &Path, config: &Path, explicit: bool, block: &[&str]) -> bool {
    let Some(first) = block.first() else {
        return false;
    };
    let Ok((block_exe, block_config)) = parse_cron_command_parts(first) else {
        return false;
    };
    if !gregg_update::uninstall::paths_equivalent(&block_exe, exe) {
        return false;
    }
    let all_agree = block.iter().all(|line| {
        parse_cron_command_parts(line).is_ok_and(|(line_exe, line_config)| {
            gregg_update::uninstall::paths_equivalent(&line_exe, exe) && line_config == block_config
        })
    });
    all_agree
        && match (&block_config, explicit) {
            (Some(block_config), true) => block_config == config,
            (None, false) => true,
            _ => false,
        }
}

/// Remove only the managed block that names `exe` with the selected config
/// identity, preserving every other managed block and every unrelated line.
///
/// This is the config-aware counterpart of [`remove_managed_cron_block`], which
/// is marker-scoped and would take *every* Gregg block with it. Ownership is
/// proven by parsing each block rather than assumed from its marker: a block
/// belonging to another config, another executable, or one that cannot be
/// parsed at all is preserved byte-for-byte. It is what lets two configs on one
/// account each install and later uninstall their own watchdog.
pub fn remove_managed_cron_block_for_config(
    crontab: &str,
    exe: &Path,
    config: &Path,
    explicit: bool,
) -> String {
    let lines: Vec<&str> = crontab.lines().collect();
    let mut out: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if line.trim() != CRON_MANAGED_MARKER {
            out.push(line);
            index += 1;
            continue;
        }
        // The block is the marker plus every immediately following croncheck
        // line, exactly as the marker-scoped removal defines it.
        let mut end = index + 1;
        while end < lines.len() && lines[end].contains("croncheck") {
            end += 1;
        }
        if block_is_owned_by(exe, config, explicit, &lines[index + 1..end]) {
            index = end;
            continue;
        }
        out.extend_from_slice(&lines[index..end]);
        index = end;
    }
    let mut result = out.join("\n");
    if !crontab.is_empty() && crontab.ends_with('\n') && !result.is_empty() {
        result.push('\n');
    }
    result
}

/// Merge an existing crontab with a new canonical block idempotently.
///
/// Preserves unrelated entries byte-for-byte where practical, and ensures
/// exactly one block *for this config* at the end. Any other config's managed
/// block survives. `existing` may be empty (no crontab).
///
/// Removal is scoped through [`remove_managed_cron_block_for_config`] rather
/// than by marker, so installing one config's watchdog can never delete
/// another's — and so repeated installs stay idempotent for the block they own.
pub fn merge_crontab(
    existing: &str,
    new_block: &str,
    exe: &Path,
    config: &Path,
    explicit: bool,
) -> String {
    let stripped = remove_managed_cron_block_for_config(existing, exe, config, explicit);
    let stripped_trim = stripped.trim_end_matches('\n');
    if stripped_trim.is_empty() {
        // No existing content: just the new block.
        let mut s = new_block.to_string();
        if !s.ends_with('\n') {
            s.push('\n');
        }
        return s;
    }
    // Existing content plus exactly one blank separator if needed, then new block.
    let mut out = String::new();
    out.push_str(stripped_trim);
    out.push('\n');
    // Ensure exactly one newline separation; new_block already starts with marker.
    out.push_str(new_block);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}
// ── Cron installation ─────────────────────────────────────────────────────
// The 4 MiB output cap lives in `process::MAX_CHILD_OUTPUT_BYTES`, so both
// crontab calls inherit it from the shared bounded-exec helper instead of
// re-implementing a weaker post-hoc length check.

pub(crate) fn run_crontab_list() -> io::Result<String> {
    // Bounded like every other manager call: a `crontab -l` that blocks on a
    // locked/NFS spool or a hung cron daemon must not hang an operator command
    // forever, and the helper also caps output before it is buffered.
    let output = run_bounded_command("crontab", &["-l"], MANAGER_COMMAND_TIMEOUT)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
        if stderr.contains("no crontab") || stderr.contains("no crontab for") {
            Ok(String::new())
        } else if output.status.code() == Some(1) && stderr.trim().is_empty() {
            // Some crontab implementations exit 1 with empty stderr for no crontab.
            // Treat as empty if stdout is empty.
            if output.stdout.is_empty() {
                Ok(String::new())
            } else {
                Err(io::Error::other(format!(
                    "crontab -l failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )))
            }
        } else {
            Err(io::Error::other(format!(
                "crontab -l failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )))
        }
    }
}
pub(crate) fn run_crontab_install(content: &str) -> io::Result<()> {
    let output = run_bounded_command_with_stdin(
        "crontab",
        &["-"],
        MANAGER_COMMAND_TIMEOUT,
        Some(content.as_bytes()),
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "crontab - failed with status {}",
            output.status
        )))
    }
}

/// Install cron watchdog. Works for both privileged and unprivileged users.
/// No privilege check; cron is user-local.
pub fn install_cron(exe: &Path, config: &Path, explicit: bool) -> Result<(), InstallError> {
    let block = cron_block(exe, config, explicit)?;
    // Check crontab availability by trying to list.
    let existing = match run_crontab_list() {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(InstallError::CrontabUnavailable {
                message: format!(
                    "crontab not found: install cron or add manually:\n{block}\n\
                     Reminder: croncheck is the watchdog; no PID file required."
                ),
            });
        }
        Err(e) => {
            // If crontab exists but list failed for other reason, surface it
            // with manual instructions.
            return Err(InstallError::Other(format!(
                "crontab -l failed ({e}); add manually:\n{block}"
            )));
        }
    };
    // Removal is scoped to this config's own block, proven by parsing it: a
    // block belonging to another config — or one that cannot be parsed — is
    // preserved rather than destroyed by installing ours.
    let merged = merge_crontab(&existing, &block, exe, config, explicit);
    run_crontab_install(&merged).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            InstallError::CrontabUnavailable {
                message: format!("crontab not found; add manually:\n{block}"),
            }
        } else {
            InstallError::Io {
                path: PathBuf::from("crontab -"),
                source: e,
            }
        }
    })?;
    println!("greggd cron watchdog installed");
    println!("entries:\n{block}");
    println!("Verify with: crontab -l");
    Ok(())
}
// ── Cron uninstall ───────────────────────────────────────────────────────────

/// Pure helper: stripped crontab after Gregg managed-block removal, or
/// `None` when the crontab has no Gregg block and must be left untouched.
///
/// The caller installs the returned content only when `Some`, so a
/// block-free crontab never triggers a redundant `crontab -` write.
#[must_use]
pub fn cron_uninstall_changed(existing: &str) -> Option<String> {
    let stripped = remove_managed_cron_block(existing);
    if stripped == existing {
        None
    } else {
        Some(stripped)
    }
}

/// Return the stripped crontab only when the managed block targets `exe`.
/// Foreign and ambiguous blocks are preserved.
///
/// NOTE: exe-scoped; see [`cron_block_ownership`] for the config-aware
/// variant.
#[must_use]
pub fn cron_uninstall_changed_for(existing: &str, exe: &Path) -> Option<String> {
    (cron_block_ownership(existing, exe) == ArtifactOwnership::Owned)
        .then(|| remove_managed_cron_block(existing))
}

/// Config-aware variant: strips only the block that targets `exe` with the
/// selected config identity.
///
/// Uses the same per-block removal as install, so uninstall still works after a
/// second config's block is present: a crontab carrying several managed blocks
/// is `Unknown` to the whole-table classifier, but each block is still
/// individually provable. Foreign and ambiguous blocks are preserved.
#[must_use]
pub fn cron_uninstall_changed_for_config(
    existing: &str,
    exe: &Path,
    config: &Path,
    explicit: bool,
) -> Option<String> {
    let stripped = remove_managed_cron_block_for_config(existing, exe, config, explicit);
    (stripped != existing).then_some(stripped)
}

/// Remove only the Gregg managed watchdog block from the current
/// account's crontab, preserving unrelated entries byte-for-byte where
/// [`remove_managed_cron_block`] already guarantees that behavior.
///
/// Returns `true` when a managed block was removed. No crontab or no
/// Gregg marker is a successful no-op (`false`). A missing `crontab`
/// executable is only an error when listing proves there is nothing to
/// conclude from — without the binary there is no positive evidence of
/// Gregg cron integration, so removal is a no-op rather than a blocker
/// for the rest of the uninstall. Scoped to the current account only;
/// never enumerates other users or edits `/var/spool/cron` directly.
pub fn uninstall_cron() -> Result<bool, InstallError> {
    let existing = match run_crontab_list() {
        Ok(content) => content,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(InstallError::Io {
                path: PathBuf::from("crontab -l"),
                source: e,
            });
        }
    };
    let Some(stripped) = cron_uninstall_changed(&existing) else {
        return Ok(false);
    };
    run_crontab_install(&stripped).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            InstallError::CrontabUnavailable {
                message: "crontab not found while removing the Gregg managed block".to_string(),
            }
        } else {
            InstallError::Io {
                path: PathBuf::from("crontab -"),
                source: e,
            }
        }
    })?;
    println!("greggd cron watchdog removed");
    Ok(true)
}

/// Remove the managed block only when its command targets `exe`.
pub fn uninstall_cron_for(exe: &Path) -> Result<bool, InstallError> {
    let existing = match run_crontab_list() {
        Ok(content) => content,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(InstallError::Io {
                path: PathBuf::from("crontab -l"),
                source: e,
            });
        }
    };
    let Some(stripped) = cron_uninstall_changed_for(&existing, exe) else {
        return Ok(false);
    };
    run_crontab_install(&stripped).map_err(|e| InstallError::Io {
        path: PathBuf::from("crontab -"),
        source: e,
    })?;
    println!("greggd cron watchdog removed");
    Ok(true)
}

/// Config-aware removal: only strips when the block targets `exe` with the
/// selected config identity. A same-exe/different-config block is preserved.
pub fn uninstall_cron_for_config(
    exe: &Path,
    config: &Path,
    explicit: bool,
) -> Result<bool, InstallError> {
    let existing = match run_crontab_list() {
        Ok(content) => content,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(InstallError::Io {
                path: PathBuf::from("crontab -l"),
                source: e,
            });
        }
    };
    let Some(stripped) = cron_uninstall_changed_for_config(&existing, exe, config, explicit) else {
        return Ok(false);
    };
    run_crontab_install(&stripped).map_err(|e| InstallError::Io {
        path: PathBuf::from("crontab -"),
        source: e,
    })?;
    println!("greggd cron watchdog removed");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_simple() {
        assert_eq!(
            shell_quote(Path::new("/usr/local/bin/greggd")).unwrap(),
            "'/usr/local/bin/greggd'"
        );
    }
    #[test]
    fn shell_quote_with_spaces() {
        assert_eq!(
            shell_quote(Path::new("/tmp/my path/greggd")).unwrap(),
            "'/tmp/my path/greggd'"
        );
    }
    #[test]
    fn shell_quote_with_single_quote() {
        assert_eq!(
            shell_quote(Path::new("/tmp/a'b/greggd")).unwrap(),
            "'/tmp/a'\\''b/greggd'"
        );
    }
    #[test]
    fn shell_quote_rejects_newline() {
        assert!(shell_quote(Path::new("/tmp/a\nb")).is_err());
        assert!(shell_quote(Path::new("/tmp/a\rb")).is_err());
    }
    #[test]
    fn shell_quote_rejects_control() {
        assert!(shell_quote(Path::new("/tmp/a\x01b")).is_err());
    }
    #[test]
    fn cron_block_renders_with_quoted_paths() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        assert!(block.starts_with(CRON_MANAGED_MARKER));
        assert!(block.contains(
            "@reboot '/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml' croncheck"
        ));
        assert!(block.contains(
            "* * * * * '/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml' croncheck"
        ));
    }
    #[test]
    fn cron_block_with_spaces_is_quoted() {
        let exe = Path::new("/tmp/my greggd");
        let cfg = Path::new("/tmp/my config.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        assert!(block.contains("'/tmp/my greggd'"));
        assert!(block.contains("'/tmp/my config.toml'"));
    }
    #[test]
    fn cron_block_rejects_unsafe_paths() {
        let exe = Path::new("/tmp/a\nb");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        assert!(cron_block_with_config(exe, cfg).is_err());
    }
    #[test]
    fn remove_managed_block_is_idempotent_and_preserves_unrelated() {
        let existing = "FOO=bar\n# greggd managed watchdog\n@reboot '/a' --config '/b' croncheck\n* * * * * '/a' --config '/b' croncheck\nOTHER=1\n";
        let stripped = remove_managed_cron_block(existing);
        assert_eq!(stripped, "FOO=bar\nOTHER=1\n");
        // Stripping again is idempotent
        assert_eq!(remove_managed_cron_block(&stripped), stripped);
    }
    #[test]
    fn merge_crontab_appends_and_is_idempotent() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        let existing = "FOO=bar\n";
        let merged = merge_crontab(existing, &block, exe, cfg, true);
        assert!(merged.contains("FOO=bar"));
        assert!(merged.contains(CRON_MANAGED_MARKER));
        // Merging again should not duplicate
        let merged2 = merge_crontab(&merged, &block, exe, cfg, true);
        assert_eq!(merged, merged2);
        // Count occurrences of marker
        assert_eq!(merged.matches(CRON_MANAGED_MARKER).count(), 1);
    }

    /// Two configs on one account each keep their own watchdog: installing the
    /// second must not delete the first, and installing it again must still be
    /// idempotent for its own block.
    #[test]
    fn merge_never_removes_a_block_another_config_owns() {
        let exe = Path::new("/usr/local/bin/greggd");
        let first = Path::new("/etc/gregg/a.toml");
        let second = Path::new("/etc/gregg/b.toml");
        let first_block = cron_block_with_config(exe, first).unwrap();
        let second_block = cron_block_with_config(exe, second).unwrap();

        let merged = merge_crontab(&first_block, &second_block, exe, second, true);
        assert!(
            merged.contains(&format!("--config '{}'", first.display())),
            "config A's watchdog must survive installing config B's: {merged}"
        );
        assert!(merged.contains(&format!("--config '{}'", second.display())));
        assert_eq!(merged.matches(CRON_MANAGED_MARKER).count(), 2, "{merged}");

        // Re-installing B replaces only B's block.
        let again = merge_crontab(&merged, &second_block, exe, second, true);
        assert_eq!(again, merged, "re-install must stay idempotent");
        assert_eq!(again.matches(CRON_MANAGED_MARKER).count(), 2, "{again}");

        // And each config can still be uninstalled on its own.
        let without_second = cron_uninstall_changed_for_config(&merged, exe, second, true)
            .expect("config B's block is provably owned");
        assert!(
            !without_second.contains(&format!("--config '{}'", second.display())),
            "{without_second}"
        );
        assert!(without_second.contains(&format!("--config '{}'", first.display())));
    }

    /// A block we could not parse is preserved, and one naming another
    /// executable is preserved too.
    #[test]
    fn merge_preserves_a_block_it_cannot_prove_ownership_of() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        let unparsable = format!("FOO=bar\n{CRON_MANAGED_MARKER}\n@reboot croncheck\n");
        let merged = merge_crontab(&unparsable, &block, exe, cfg, true);
        assert!(merged.starts_with("FOO=bar\n"), "{merged}");
        assert_eq!(merged.matches(CRON_MANAGED_MARKER).count(), 2, "{merged}");

        let other_exe = cron_block_with_config(Path::new("/opt/other/greggd"), cfg).unwrap();
        let mixed = merge_crontab(&other_exe, &block, exe, cfg, true);
        assert!(
            mixed.contains("--config '/etc/gregg/greggd.toml' croncheck"),
            "{mixed}"
        );
        assert_eq!(mixed.matches(CRON_MANAGED_MARKER).count(), 2, "{mixed}");
    }

    #[test]
    fn merge_empty_crontab() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        let merged = merge_crontab("", &block, exe, cfg, true);
        assert_eq!(merged, block);
    }
    #[test]
    fn cron_uninstall_reports_change_only_for_managed_block() {
        assert_eq!(cron_uninstall_changed(""), None);
        assert_eq!(cron_uninstall_changed("FOO=bar\n"), None);
        let existing = "FOO=bar\n# greggd managed watchdog\n@reboot '/a' --config '/b' croncheck\n* * * * * '/a' --config '/b' croncheck\nOTHER=1\n";
        assert_eq!(
            cron_uninstall_changed(existing),
            Some("FOO=bar\nOTHER=1\n".to_string())
        );
    }
    #[test]
    fn cron_uninstall_block_only_strips_to_empty() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        assert_eq!(cron_uninstall_changed(&block), Some(String::new()));
    }

    #[test]
    fn cron_ownership_requires_exact_executable_target() {
        let current = Path::new("/tmp/current/greggd");
        let foreign = Path::new("/usr/local/bin/greggd");
        let block = cron_block_with_config(current, Path::new("/tmp/current/greggd.toml")).unwrap();
        assert_eq!(
            cron_block_ownership(&block, current),
            ArtifactOwnership::Owned
        );
        assert_eq!(
            cron_block_ownership(&block, foreign),
            ArtifactOwnership::Foreign
        );
        assert_eq!(
            cron_uninstall_changed_for(&block, foreign),
            None,
            "foreign cron blocks must be preserved"
        );
    }

    #[test]
    fn quoted_paths_with_embedded_single_quotes_round_trip_through_ownership() {
        let exe = Path::new("/tmp/it's greggd");
        let cfg = Path::new("/tmp/it's config.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        assert!(block.contains("'\\''"), "{block}");
        assert_eq!(cron_block_ownership(&block, exe), ArtifactOwnership::Owned);
        assert_eq!(
            cron_block_ownership_for_config(&block, exe, cfg, true),
            ArtifactOwnership::Owned
        );
        assert!(cron_uninstall_changed_for_config(&block, exe, cfg, true).is_some());
        assert_eq!(
            parse_cron_command_parts(block.lines().nth(1).unwrap()),
            Ok((exe.to_path_buf(), Some(cfg.to_path_buf())))
        );
    }

    #[test]
    fn malformed_cron_ownership_is_not_guessed() {
        let malformed = format!("{CRON_MANAGED_MARKER}\n@reboot '/tmp/greggd' croncheck\n");
        assert_eq!(
            cron_block_ownership(&malformed, Path::new("/tmp/greggd")),
            ArtifactOwnership::Unknown
        );
    }
}
