//! Shell quoting, cron watchdog block rendering/merging, and cron installation.

use super::install::{ensure_config_preserved, InstallError};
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
    NotUtf8 { path: std::path::PathBuf },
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
            Self::NotUtf8 { path } => {
                write!(
                    f,
                    "path is not valid UTF-8 and cannot be shell-quoted: {}",
                    path.display()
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
    let s = path
        .to_str()
        .ok_or_else(|| ShellQuoteError::NotUtf8 {
            path: path.to_path_buf(),
        })?
        .to_string();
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

/// Classify the managed cron blocks by the executable they actually invoke.
/// The marker alone is not ownership evidence.
///
/// Every marker-delimited block is classified independently: any well-formed
/// block naming `exe` makes the table `Owned`; otherwise any malformed block
/// makes it `Unknown`; otherwise any well-formed foreign block makes it
/// `Foreign`; a table with no marker is `Absent`.
///
/// NOTE: this is exe-scoped ownership only — a block invoking the same
/// executable with a *different* `--config` still classifies `Owned`.
/// Callers that must not remove another config's watchdog should use
/// [`cron_block_ownership_for_config`], which additionally compares the
/// block's config identity.
pub fn cron_block_ownership(crontab: &str, exe: &Path) -> ArtifactOwnership {
    let lines: Vec<&str> = crontab.lines().collect();
    let blocks = scan_cron_blocks(&lines);
    if blocks.is_empty() {
        return ArtifactOwnership::Absent;
    }
    let mut any_unknown = false;
    let mut any_foreign = false;
    for block in blocks {
        match parse_cron_block(&lines[block.marker + 1..block.end]) {
            None => any_unknown = true,
            Some((block_exe, _)) => {
                if gregg_update::uninstall::paths_equivalent(&block_exe, exe) {
                    return ArtifactOwnership::Owned;
                }
                any_foreign = true;
            }
        }
    }
    if any_unknown {
        ArtifactOwnership::Unknown
    } else if any_foreign {
        ArtifactOwnership::Foreign
    } else {
        ArtifactOwnership::Unknown
    }
}

/// One marker plus its immediately following writer-grammar command lines.
struct CronBlock {
    marker: usize,
    end: usize,
}

/// Scan every managed block: a marker line plus the immediately following
/// lines matching the exact writer grammar (`parse_cron_command_parts`).
///
/// Scanning stops at the first line that does not parse as a managed command,
/// so an unrelated comment or cron job mentioning `croncheck` after the block
/// stays outside it. A block with fewer or more than two command lines remains
/// malformed when handed to `parse_cron_block`.
fn scan_cron_blocks(lines: &[&str]) -> Vec<CronBlock> {
    let mut blocks = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if lines[index].trim() != CRON_MANAGED_MARKER {
            index += 1;
            continue;
        }
        let mut end = index + 1;
        while end < lines.len() && parse_cron_command_parts(lines[end]).is_ok() {
            end += 1;
        }
        blocks.push(CronBlock { marker: index, end });
        index = end;
    }
    blocks
}

/// A well-formed managed block: exactly two parseable command lines that
/// agree on equivalent executable and config paths. Returns the shared
/// identity; malformed or disagreeing blocks return `None`.
fn parse_cron_block(block: &[&str]) -> Option<(PathBuf, Option<PathBuf>)> {
    if block.len() != 2 {
        return None;
    }
    let (first_exe, first_config) = parse_cron_command_parts(block[0]).ok()?;
    let (second_exe, second_config) = parse_cron_command_parts(block[1]).ok()?;
    if !gregg_update::uninstall::paths_equivalent(&first_exe, &second_exe) {
        return None;
    }
    let configs_agree = match (&first_config, &second_config) {
        (Some(first), Some(second)) => gregg_update::uninstall::paths_equivalent(first, second),
        (None, None) => true,
        _ => false,
    };
    if !configs_agree {
        return None;
    }
    Some((first_exe, first_config))
}

fn parsed_block_matches_selected(
    block_exe: &Path,
    block_config: Option<&PathBuf>,
    exe: &Path,
    config: &Path,
) -> bool {
    if !gregg_update::uninstall::paths_equivalent(block_exe, exe) {
        return false;
    }
    // A managed block may omit `--config` (the implicit default form) or
    // name the default path explicitly. Both select the same config, and a
    // custom config must match the block's explicit path. Compare resolved
    // paths with the same equivalence rule used to classify manager configs
    // so ownership never depends on whether `--config` was printed.
    match block_config {
        Some(block_config) => gregg_update::uninstall::paths_equivalent(block_config, config),
        None => gregg_update::uninstall::paths_equivalent(
            &crate::config::Config::default_path(),
            config,
        ),
    }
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
/// `--config` identity.
///
/// The grammar is exactly what [`cron_block`] renders: a schedule prefix
/// (`@reboot` or five whitespace-separated fields), a required whitespace
/// separator, a single-quoted executable word, required whitespace, and then
/// either the exact `croncheck` verb or `--config` + required whitespace +
/// a single-quoted config word + required whitespace + exact `croncheck`.
/// Only trailing whitespace may follow. Concatenated tokens, extra arguments,
/// unquoted words, and malformed shell quoting are rejected.
fn parse_cron_command_parts(line: &str) -> Result<(PathBuf, Option<PathBuf>), ()> {
    let command = strip_cron_schedule(line)?;
    let (target, remainder) = decode_shell_quoted_word(command).ok_or(())?;
    if target.is_empty() {
        return Err(());
    }
    let (args, separated) = strip_required_whitespace(remainder);
    if !separated {
        return Err(());
    }
    let args = args.trim_end_matches(char::is_whitespace);
    if args == "croncheck" {
        return Ok((PathBuf::from(target), None));
    }
    let after_flag = args.strip_prefix("--config").ok_or(())?;
    let (after_flag, separated) = strip_required_whitespace(after_flag);
    if !separated {
        return Err(());
    }
    let (config, remainder) = decode_shell_quoted_word(after_flag).ok_or(())?;
    if config.is_empty() {
        return Err(());
    }
    let (after_config, separated) = strip_required_whitespace(remainder);
    if !separated {
        return Err(());
    }
    if after_config.trim_end_matches(char::is_whitespace) != "croncheck" {
        return Err(());
    }
    Ok((PathBuf::from(target), Some(PathBuf::from(config))))
}

fn strip_required_whitespace(input: &str) -> (&str, bool) {
    let trimmed = input.trim_start_matches(char::is_whitespace);
    (trimmed, trimmed.len() != input.len())
}

fn strip_cron_schedule(line: &str) -> Result<&str, ()> {
    let line = line.trim_start_matches(char::is_whitespace);
    if let Some(rest) = line.strip_prefix("@reboot") {
        let (command, separated) = strip_required_whitespace(rest);
        if !separated || command.is_empty() {
            return Err(());
        }
        return Ok(command);
    }
    let mut rest = line;
    for _ in 0..5 {
        let end = rest.find(char::is_whitespace).ok_or(())?;
        if end == 0 {
            return Err(());
        }
        rest = &rest[end..];
        let (next, separated) = strip_required_whitespace(rest);
        if !separated {
            return Err(());
        }
        rest = next;
    }
    if rest.is_empty() {
        return Err(());
    }
    Ok(rest)
}

/// Config-aware ownership over every managed block.
///
/// `Owned` when any well-formed block invokes `exe` *and* its config identity
/// matches the selected config; otherwise `Unknown` when any block is
/// malformed; otherwise `Foreign` when any well-formed block belongs to
/// something else; `Absent` when there is no marker. A block without
/// `--config` selects the default config path, and an explicit default path
/// is equivalent to it; `explicit` is retained for call-site compatibility
/// and no longer selects the expected block form.
pub fn cron_block_ownership_for_config(
    crontab: &str,
    exe: &Path,
    config: &Path,
    _explicit: bool,
) -> ArtifactOwnership {
    let lines: Vec<&str> = crontab.lines().collect();
    let blocks = scan_cron_blocks(&lines);
    if blocks.is_empty() {
        return ArtifactOwnership::Absent;
    }
    let mut any_unknown = false;
    let mut any_foreign = false;
    for block in blocks {
        match parse_cron_block(&lines[block.marker + 1..block.end]) {
            None => any_unknown = true,
            Some((block_exe, block_config)) => {
                if parsed_block_matches_selected(&block_exe, block_config.as_ref(), exe, config) {
                    return ArtifactOwnership::Owned;
                }
                any_foreign = true;
            }
        }
    }
    if any_unknown {
        ArtifactOwnership::Unknown
    } else if any_foreign {
        ArtifactOwnership::Foreign
    } else {
        ArtifactOwnership::Unknown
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
/// The block is identified by the marker line `CRON_MANAGED_MARKER` and the
/// immediately following command lines matching the bounded writer grammar
/// (the two cron schedule lines). Scanning uses the same `scan_cron_blocks`
/// bounds as config-aware removal, so an unrelated line mentioning
/// `croncheck` after the block is preserved. Byte-for-byte preservation of
/// unrelated lines is the goal.
pub fn remove_managed_cron_block(crontab: &str) -> String {
    // Keep each line's original terminator; unrelated lines must survive
    // byte-for-byte, including CRLF crontabs.
    let lines: Vec<&str> = crontab.split_inclusive('\n').collect();
    let mut removed = vec![false; lines.len()];
    for block in scan_cron_blocks(&lines) {
        for slot in &mut removed[block.marker..block.end] {
            *slot = true;
        }
    }
    // Also handle BEGIN/END style if somehow present (defensive).
    let mut index = 0;
    while index < lines.len() {
        if removed[index] {
            index += 1;
            continue;
        }
        if lines[index].trim() == "# BEGIN greggd managed watchdog" {
            removed[index] = true;
            let mut end = index + 1;
            while end < lines.len() {
                let finished = lines[end].trim() == "# END greggd managed watchdog";
                removed[end] = true;
                end += 1;
                if finished {
                    break;
                }
            }
            index = end;
            continue;
        }
        index += 1;
    }
    let out: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| !removed[*index])
        .map(|(_, line)| *line)
        .collect();
    out.join("")
}

/// True when this managed block is well-formed and invokes `exe` with the
/// selected config identity, so it is the one this install/uninstall owns.
///
/// A block whose lines disagree with each other or that cannot be parsed is
/// not provably owned by anything and is preserved.
fn block_is_owned_by(exe: &Path, config: &Path, _explicit: bool, block: &[&str]) -> bool {
    let Some((block_exe, block_config)) = parse_cron_block(block) else {
        return false;
    };
    parsed_block_matches_selected(&block_exe, block_config.as_ref(), exe, config)
}

/// Remove blocks selected by `should_remove`, preserving every other line and
/// every other managed block byte-for-byte.
fn remove_cron_blocks_with(
    crontab: &str,
    mut should_remove: impl FnMut(&[&str]) -> bool,
) -> String {
    // Preserve every retained line's original terminator, not just its text.
    let lines: Vec<&str> = crontab.split_inclusive('\n').collect();
    let blocks = scan_cron_blocks(&lines);
    let mut out: Vec<&str> = Vec::new();
    let mut cursor = 0;
    for block in blocks {
        out.extend_from_slice(&lines[cursor..block.marker]);
        if !should_remove(&lines[block.marker + 1..block.end]) {
            out.extend_from_slice(&lines[block.marker..block.end]);
        }
        cursor = block.end;
    }
    out.extend_from_slice(&lines[cursor..]);
    out.join("")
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
    remove_cron_blocks_with(crontab, |block| {
        block_is_owned_by(exe, config, explicit, block)
    })
}

/// Merge an existing crontab with a new canonical block idempotently.
///
/// Preserves unrelated entries byte-for-byte — including each retained line's
/// LF/CRLF terminator and trailing blank lines — and ensures exactly one block
/// *for this config* at the end. Any other config's managed block survives.
/// `existing` may be empty (no crontab).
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
    // Retained lines carry their original terminators, so preserve every
    // retained byte (including trailing blank lines) and only add the boundary
    // newline when the remaining content does not end with one.
    let mut out = stripped;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    // Ensure exactly one block for this config at the end; new_block already
    // starts with its marker.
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
        decode_crontab_list(output.stdout)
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
/// Decode a `crontab -l` stdout table without losing bytes.
///
/// The table is written back with `crontab -`, so decoding it lossily would
/// silently rewrite unrelated non-UTF-8 entries into replacement characters.
/// Fail closed like the client's lossless crontab read instead: an unreadable
/// table is reported rather than rewritten.
fn decode_crontab_list(stdout: Vec<u8>) -> io::Result<String> {
    String::from_utf8(stdout).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "crontab -l output is not valid UTF-8 ({error}), so the crontab will not be rewritten"
            ),
        )
    })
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
    install_cron_with(exe, config, explicit, run_crontab_list, run_crontab_install)
}

fn install_cron_with(
    exe: &Path,
    config: &Path,
    explicit: bool,
    list: impl FnOnce() -> io::Result<String>,
    write: impl FnOnce(&str) -> io::Result<()>,
) -> Result<(), InstallError> {
    let block = cron_block(exe, config, explicit)?;
    // Check crontab availability by trying to list.
    let existing = match list() {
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
    // The watchdog cannot start a daemon it cannot configure: create the
    // selected config before writing the crontab block (preserving an
    // existing file), matching the systemd and launchd install paths.
    ensure_config_preserved(config).map_err(|e| InstallError::Io {
        path: config.to_path_buf(),
        source: e,
    })?;
    write(&merged).map_err(|e| {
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

/// Return the stripped crontab when any managed block targets `exe`,
/// removing only those blocks. Foreign and ambiguous blocks are preserved.
///
/// NOTE: exe-scoped; see [`cron_uninstall_changed_for_config`] for the
/// config-aware variant.
#[must_use]
pub fn cron_uninstall_changed_for(existing: &str, exe: &Path) -> Option<String> {
    let stripped = remove_cron_blocks_with(existing, |block| {
        parse_cron_block(block).is_some_and(|(block_exe, _)| {
            gregg_update::uninstall::paths_equivalent(&block_exe, exe)
        })
    });
    (stripped != existing).then_some(stripped)
}

/// Config-aware variant: strips only the block that targets `exe` with the
/// selected config identity.
///
/// Uses the same per-block removal as install, so uninstall still works after a
/// second config's block is present. Foreign, malformed, and other-config
/// blocks are preserved.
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
    #[cfg(unix)]
    #[test]
    fn shell_quote_rejects_non_utf8_path() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let path = PathBuf::from(OsString::from_vec(b"/tmp/\xffgreggd".to_vec()));
        let error = shell_quote(&path).expect_err("non-UTF-8 must not render lossily");
        assert!(matches!(error, ShellQuoteError::NotUtf8 { .. }));
        let cfg = Path::new("/etc/gregg/greggd.toml");
        assert!(matches!(
            cron_block_with_config(Path::new("/usr/local/bin/greggd"), &path),
            Err(ShellQuoteError::NotUtf8 { .. })
        ));
        assert!(cron_block(Path::new("/usr/local/bin/greggd"), cfg, true).is_ok());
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
    fn trailing_unrelated_croncheck_lines_are_preserved_and_merge_stays_idempotent() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        let trailing =
            "# note: croncheck is the watchdog\n0 2 * * * /usr/bin/other-tool croncheck\n";
        let existing = format!("FOO=bar\n{block}{trailing}OTHER=1\n");

        assert_eq!(
            cron_block_ownership_for_config(&existing, exe, cfg, true),
            ArtifactOwnership::Owned,
            "a trailing croncheck comment/job must not make the block malformed"
        );

        let merged = merge_crontab(&existing, &block, exe, cfg, true);
        assert_eq!(merged.matches(CRON_MANAGED_MARKER).count(), 1, "{merged}");
        assert!(merged.contains(trailing.trim_end()), "{merged}");
        assert!(merged.contains("FOO=bar"), "{merged}");
        assert!(merged.contains("OTHER=1"), "{merged}");
        assert_eq!(
            merge_crontab(&merged, &block, exe, cfg, true),
            merged,
            "merging again must not append a duplicate block"
        );

        let expected_remaining = format!("FOO=bar\n{trailing}OTHER=1\n");
        let scoped = cron_uninstall_changed_for_config(&existing, exe, cfg, true)
            .expect("the block is provably owned");
        assert_eq!(scoped, expected_remaining);
        assert_eq!(
            remove_managed_cron_block(&existing),
            expected_remaining,
            "legacy removal must use the same bounded scanner"
        );
    }

    #[test]
    fn crlf_unrelated_lines_survive_removal_and_merge_byte_for_byte() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        let unrelated = "FOO=bar\r\nOTHER=1\r\n";
        let existing = format!("{unrelated}{block}");

        assert_eq!(
            remove_managed_cron_block_for_config(&existing, exe, cfg, true),
            unrelated,
            "config-scoped removal must keep CRLF terminators on unrelated lines"
        );
        assert_eq!(
            remove_managed_cron_block(&existing),
            unrelated,
            "legacy removal must keep CRLF terminators on unrelated lines"
        );

        let merged = merge_crontab(&existing, &block, exe, cfg, true);
        assert!(merged.starts_with(unrelated), "{merged:?}");
        assert_eq!(merged.matches(CRON_MANAGED_MARKER).count(), 1, "{merged:?}");
        assert_eq!(
            merge_crontab(&merged, &block, exe, cfg, true),
            merged,
            "merging a CRLF table again must stay idempotent"
        );
    }

    #[test]
    fn trailing_lf_blank_lines_survive_merge_byte_for_byte() {
        let exe = Path::new("/usr/local/bin/greggd");
        let cfg = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, cfg).unwrap();
        let unrelated = "FOO=bar\n\n\n";
        let existing = format!("{unrelated}{block}");

        assert_eq!(
            remove_managed_cron_block_for_config(&existing, exe, cfg, true),
            unrelated,
            "config-scoped removal keeps trailing LF blank lines"
        );
        let merged = merge_crontab(&existing, &block, exe, cfg, true);
        assert!(
            merged.starts_with(unrelated),
            "trailing LF blank lines survive byte-for-byte: {merged:?}"
        );
        assert_eq!(merged.matches(CRON_MANAGED_MARKER).count(), 1, "{merged:?}");
        assert_eq!(
            merge_crontab(&merged, &block, exe, cfg, true),
            merged,
            "merging again must stay byte-idempotent"
        );

        // A table that is only blank lines still keeps them ahead of the block.
        let blank_only = "\n\n";
        let merged_blank = merge_crontab(blank_only, &block, exe, cfg, true);
        assert!(
            merged_blank.starts_with(blank_only),
            "blank-only content is preserved: {merged_blank:?}"
        );
        assert_eq!(
            merge_crontab(&merged_blank, &block, exe, cfg, true),
            merged_blank,
            "merging a blank-only table again stays byte-idempotent"
        );
    }

    #[test]
    fn install_cron_creates_selected_config_before_crontab_write() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let dir = std::env::temp_dir().join(format!(
            "greggd_test_install_cron_config_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("selected config.toml");
        let observed = Rc::new(RefCell::new(None));
        let observed_in_write = Rc::clone(&observed);
        let config_for_write = config.clone();
        install_cron_with(
            Path::new("/usr/local/bin/greggd"),
            &config,
            true,
            || Ok(String::new()),
            move |written| {
                *observed_in_write.borrow_mut() = Some((
                    config_for_write.exists(),
                    written.contains("selected config.toml"),
                ));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            observed.borrow().as_ref(),
            Some(&(true, true)),
            "config must exist before the crontab write and the block must name it"
        );
        assert!(config.exists());
        crate::config::Config::load(&config).expect("created config must be valid");
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn cron_quoting_round_trips_shell_metacharacters_and_quotes() {
        let exe = Path::new(r#"/tmp/my greggd; | & $ ` \ " '"#);
        let cfg = Path::new(r#"/tmp/config; | & $ ` \ " ' [x]*?.toml"#);
        let block = cron_block_with_config(exe, cfg).unwrap();
        for (index, line) in block.lines().skip(1).enumerate() {
            assert_eq!(
                parse_cron_command_parts(line),
                Ok((exe.to_path_buf(), Some(cfg.to_path_buf()))),
                "line {index}: {line}"
            );
        }
        assert_eq!(cron_block_ownership(&block, exe), ArtifactOwnership::Owned);
        assert_eq!(
            cron_block_ownership_for_config(&block, exe, cfg, true),
            ArtifactOwnership::Owned
        );
        assert!(cron_uninstall_changed_for_config(&block, exe, cfg, true).is_some());
    }

    #[test]
    fn cron_parser_accepts_only_the_exact_managed_grammar() {
        let good = [
            "@reboot '/usr/local/bin/greggd' croncheck",
            "@reboot '/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml' croncheck",
            "* * * * * '/usr/local/bin/greggd' croncheck",
            "1\t2\t3\t4\t5\t'/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml' croncheck   ",
            "  @reboot '/tmp/my greggd' --config '/tmp/it'\\''s.toml' croncheck",
        ];
        for line in good {
            assert!(
                parse_cron_command_parts(line).is_ok(),
                "must accept {line:?}"
            );
        }
        let bad = [
            "",
            "@reboot",
            "@reboot'/usr/local/bin/greggd' croncheck",
            "@reboot '/usr/local/bin/greggd'croncheck",
            "@reboot '/usr/local/bin/greggd' --config'/etc/gregg/greggd.toml' croncheck",
            "@reboot '/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml'croncheck",
            "@reboot '/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml' croncheck extra",
            "@reboot '/usr/local/bin/greggd' --config /etc/gregg/greggd.toml croncheck",
            "@reboot '/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml' croncheck;",
            "@reboot /usr/local/bin/greggd croncheck",
            "@reboot '/usr/local/bin/greggd",
            "* * * * '/usr/local/bin/greggd' croncheck",
            "* * * * * '/usr/local/bin/greggd'",
            "* * * * * '/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml'",
            "@reboot '/usr/local/bin/greggd' --config '/etc/gregg/greggd.toml' --config '/x' croncheck",
        ];
        for line in bad {
            assert!(
                parse_cron_command_parts(line).is_err(),
                "must reject {line:?}"
            );
        }
    }

    #[test]
    fn multi_block_ownership_finds_owned_and_reports_malformed_unknown() {
        let exe = Path::new("/usr/local/bin/greggd");
        let first = Path::new("/etc/gregg/first.toml");
        let second = Path::new("/etc/gregg/second.toml");
        let third = Path::new("/etc/gregg/third.toml");
        let first_block = cron_block_with_config(exe, first).unwrap();
        let second_block = cron_block_with_config(exe, second).unwrap();
        let table = format!("FOO=bar\n{first_block}{second_block}");
        assert_eq!(
            cron_block_ownership_for_config(&table, exe, first, true),
            ArtifactOwnership::Owned
        );
        assert_eq!(
            cron_block_ownership_for_config(&table, exe, second, true),
            ArtifactOwnership::Owned
        );
        assert_eq!(
            cron_block_ownership_for_config(&table, exe, third, true),
            ArtifactOwnership::Foreign
        );
        assert_eq!(cron_block_ownership(&table, exe), ArtifactOwnership::Owned);
        assert_eq!(
            cron_block_ownership_for_config("FOO=bar\n", exe, first, true),
            ArtifactOwnership::Absent
        );

        let malformed =
            format!("{CRON_MANAGED_MARKER}\n@reboot '/usr/local/bin/greggd' croncheck\n");
        let with_owned = format!("{table}{malformed}");
        assert_eq!(
            cron_block_ownership_for_config(&with_owned, exe, first, true),
            ArtifactOwnership::Owned,
            "an owned block outranks a malformed one"
        );
        assert_eq!(
            cron_block_ownership_for_config(&with_owned, exe, third, true),
            ArtifactOwnership::Unknown,
            "without a matching block, any malformed block makes it Unknown"
        );

        let other_exe = Path::new("/opt/oracle/greggd");
        let foreign_block = cron_block_with_config(other_exe, first).unwrap();
        let foreign_only = foreign_block.clone();
        assert_eq!(
            cron_block_ownership(&foreign_only, exe),
            ArtifactOwnership::Foreign
        );
        let fully_foreign = format!("{foreign_block}{second_block}");
        assert_eq!(
            cron_block_ownership_for_config(&fully_foreign, exe, third, true),
            ArtifactOwnership::Foreign
        );
        let foreign_malformed = format!("{foreign_block}{malformed}");
        assert_eq!(
            cron_block_ownership_for_config(&foreign_malformed, exe, first, true),
            ArtifactOwnership::Unknown
        );
        assert_eq!(
            cron_block_ownership(&foreign_malformed, exe),
            ArtifactOwnership::Unknown
        );
    }

    #[test]
    fn equivalent_config_and_executable_spellings_are_owned() {
        let exe = Path::new("/usr/local/bin/greggd");
        let config = Path::new("/etc/gregg/greggd.toml");
        let block = cron_block_with_config(exe, config).unwrap();
        assert_eq!(
            cron_block_ownership_for_config(
                &block,
                Path::new("/usr/local/bin/./greggd"),
                Path::new("/etc/gregg/../gregg/greggd.toml"),
                true
            ),
            ArtifactOwnership::Owned,
            "lexical spellings resolve to the same path"
        );
        let odd_block = cron_block_with_config(
            Path::new("/usr/local/bin/./greggd"),
            Path::new("/etc/gregg/../gregg/greggd.toml"),
        )
        .unwrap();
        assert_eq!(
            cron_block_ownership_for_config(&odd_block, exe, config, true),
            ArtifactOwnership::Owned
        );
        assert_eq!(
            cron_block_ownership(&odd_block, exe),
            ArtifactOwnership::Owned
        );
        assert!(cron_uninstall_changed_for_config(&odd_block, exe, config, true).is_some());
    }

    #[test]
    fn block_shape_requires_two_agreeing_command_lines() {
        let exe = Path::new("/usr/local/bin/greggd");
        let first = Path::new("/etc/gregg/a.toml");
        let block = cron_block_with_config(exe, first).unwrap();
        let lines: Vec<&str> = block.lines().collect();
        let marker = lines[0];
        let line = lines[1];
        let disagree = format!(
            "{marker}\n{line}\n{}\n",
            lines[2].replace("a.toml", "b.toml")
        );
        assert_eq!(
            cron_block_ownership(&disagree, exe),
            ArtifactOwnership::Unknown
        );
        assert_eq!(
            cron_block_ownership_for_config(&disagree, exe, first, true),
            ArtifactOwnership::Unknown
        );
        assert_eq!(
            remove_managed_cron_block_for_config(&disagree, exe, first, true),
            disagree,
            "disagreeing lines are not provably owned and must be preserved"
        );
        assert!(cron_uninstall_changed_for(&disagree, exe).is_none());

        let extra = format!("{marker}\n{line}\n{line}\n{line}\n");
        assert_eq!(
            cron_block_ownership(&extra, exe),
            ArtifactOwnership::Unknown
        );
        assert_eq!(
            remove_managed_cron_block_for_config(&extra, exe, first, true),
            extra
        );

        let short = format!("{marker}\n{line}\n");
        assert_eq!(
            cron_block_ownership(&short, exe),
            ArtifactOwnership::Unknown
        );
        assert_eq!(
            remove_managed_cron_block_for_config(&short, exe, first, true),
            short
        );
    }

    #[test]
    fn implicit_default_block_and_explicit_default_path_are_equivalent_ownership() {
        let exe = Path::new("/usr/local/bin/greggd");
        let default = crate::config::Config::default_path();
        let implicit = cron_block(exe, &default, false).unwrap();
        let explicit_default = cron_block(exe, &default, true).unwrap();
        assert!(!implicit.contains("--config"), "{implicit}");
        assert!(explicit_default.contains("--config"), "{explicit_default}");

        // Implicit block + explicit default selection.
        assert_eq!(
            cron_block_ownership_for_config(&implicit, exe, &default, true),
            ArtifactOwnership::Owned
        );
        // Explicit default block + implicit default selection.
        assert_eq!(
            cron_block_ownership_for_config(&explicit_default, exe, &default, false),
            ArtifactOwnership::Owned
        );
        // Both forms are removable from either selection form.
        assert!(cron_uninstall_changed_for_config(&implicit, exe, &default, true).is_some());
        assert!(
            cron_uninstall_changed_for_config(&explicit_default, exe, &default, false).is_some()
        );
        assert!(
            remove_managed_cron_block_for_config(&implicit, exe, &default, true).is_empty(),
            "the implicit default block is provably owned and removed"
        );
        assert!(
            remove_managed_cron_block_for_config(&explicit_default, exe, &default, false)
                .is_empty(),
            "the explicit default block is provably owned and removed"
        );

        // A block omitting --config selects the default config, never a
        // custom one; a custom explicit block does not match the default.
        let custom = Path::new("/tmp/operator/custom.toml");
        assert_eq!(
            cron_block_ownership_for_config(&implicit, exe, custom, true),
            ArtifactOwnership::Foreign
        );
        let custom_block = cron_block(exe, custom, true).unwrap();
        assert_eq!(
            cron_block_ownership_for_config(&custom_block, exe, &default, true),
            ArtifactOwnership::Foreign
        );
    }

    #[test]
    fn config_aware_uninstall_preserves_other_and_malformed_blocks() {
        let exe = Path::new("/usr/local/bin/greggd");
        let first = Path::new("/etc/gregg/a.toml");
        let second = Path::new("/etc/gregg/b.toml");
        let first_block = cron_block_with_config(exe, first).unwrap();
        let second_block = cron_block_with_config(exe, second).unwrap();
        let malformed =
            format!("{CRON_MANAGED_MARKER}\n@reboot '/usr/local/bin/greggd' croncheck\n");
        let combined = format!("{first_block}{second_block}{malformed}");
        let stripped = cron_uninstall_changed_for_config(&combined, exe, second, true)
            .expect("config B's block is provably owned");
        assert!(!stripped.contains(&format!("--config '{}'", second.display())));
        assert!(
            stripped.contains(&format!("--config '{}'", first.display())),
            "another config's block survives: {stripped}"
        );
        assert!(
            stripped.contains("@reboot '/usr/local/bin/greggd' croncheck"),
            "the malformed block is preserved: {stripped}"
        );
    }

    #[test]
    fn exe_scoped_uninstall_removes_only_matching_blocks() {
        let exe = Path::new("/usr/local/bin/greggd");
        let other_exe = Path::new("/opt/other/greggd");
        let first_block = cron_block_with_config(exe, Path::new("/etc/gregg/a.toml")).unwrap();
        let second_block = cron_block_with_config(exe, Path::new("/etc/gregg/b.toml")).unwrap();
        let foreign_block =
            cron_block_with_config(other_exe, Path::new("/etc/gregg/c.toml")).unwrap();
        let table = format!("{first_block}{second_block}{foreign_block}");
        let stripped = cron_uninstall_changed_for(&table, exe).expect("owned blocks removed");
        assert!(!stripped.contains("--config '/etc/gregg/a.toml'"));
        assert!(!stripped.contains("--config '/etc/gregg/b.toml'"));
        assert!(
            stripped.contains("--config '/etc/gregg/c.toml'"),
            "another executable's block survives: {stripped}"
        );
    }

    #[test]
    fn crontab_list_output_must_be_lossless_utf8() {
        assert_eq!(
            decode_crontab_list(b"MAILTO=ops\n* * * * * true\n".to_vec()).unwrap(),
            "MAILTO=ops\n* * * * * true\n"
        );
        let error =
            decode_crontab_list(vec![b'\xff', b'\xfe']).expect_err("invalid UTF-8 rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("will not be rewritten"));
    }
}
