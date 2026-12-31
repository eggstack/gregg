//! launchd plist content, installation, and restart.

use super::install::{
    config_flag_required, config_path_utf8, elevated_command, ensure_config_preserved,
    is_privileged, manager_error_is_permission, parse_config_arg_tokens,
    repair_system_config_permissions, write_atomic_text, InstallError, ParsedConfigArg,
};
#[cfg(test)]
use super::method::standard_launchd_config;
use super::method::{
    launchd_label, standard_launchd_binary, standard_launchd_plist_path, StartupMethodArg,
};
use super::process::{run_bounded_command, MANAGER_COMMAND_TIMEOUT};
use super::ArtifactOwnership;
use std::fs;
use std::io::{self};
use std::path::{Path, PathBuf};

/// Canonical launchd plist. Keep synchronized with
/// `packaging/launchd/com.eggstack.greggd.plist`.
///
/// `config_path` is the resolved `--config` the daemon must load. It is
/// rendered into `ProgramArguments` so `greggd --config /custom.toml startup
/// install --method launchd` registers the job that actually reads that
/// file; the default installation passes the standard
/// `/Library/Application Support/gregg/greggd.toml` and produces the
/// packaged plist byte-for-byte.
///
/// The plist is rendered from the template below.
///
/// Returns an error when the config path is not valid UTF-8 or contains a
/// character XML 1.0 cannot represent (for example `U+0001`): a lossy or
/// invalid plist would register a job launchd cannot load or that points at a
/// different path than the operator selected.
pub fn launchd_plist_content(config_path: &Path) -> Result<String, InstallError> {
    let config_str = config_path_utf8(config_path, "launchd plist")?;
    validate_xml_path(config_path, config_str)?;
    Ok(LAUNCHD_PLIST_TEMPLATE.replace(
        "        <string>/Library/Application Support/gregg/greggd.toml</string>",
        &format!("        <string>{}</string>", xml_escape(config_str)),
    ))
}

/// XML 1.0 `Char` production: tab, LF, CR, printable ASCII and above, minus
/// the noncharacters U+FFFE/U+FFFF (Rust `char` cannot hold surrogates).
fn is_xml_1_0_char(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\r'
            | '\u{20}'..='\u{D7FF}'
            | '\u{E000}'..='\u{FFFD}'
            | '\u{10000}'..='\u{10FFFF}'
    )
}

/// Reject characters XML 1.0 cannot carry so the written plist always loads.
fn validate_xml_path(config_path: &Path, config_str: &str) -> Result<(), InstallError> {
    if let Some(invalid) = config_str.chars().find(|c| !is_xml_1_0_char(*c)) {
        return Err(InstallError::InvalidConfigPath {
            path: config_path.to_path_buf(),
            message: format!(
                "config path contains XML-1.0-invalid control character U+{:04X} and cannot be rendered into the launchd plist",
                u32::from(invalid)
            ),
        });
    }
    Ok(())
}

/// Minimal XML escape for plist string values (`&`, `<`, `>`, `"`, `'`).
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Plist template with the canonical `ProgramArguments` config substituted at
/// install time.
const LAUNCHD_PLIST_TEMPLATE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.eggstack.greggd</string>

    <key>ProgramArguments</key>
    <array>
        <string>/usr/local/bin/greggd</string>
        <string>run</string>
        <string>--config</string>
        <string>/Library/Application Support/gregg/greggd.toml</string>
    </array>

    <key>RunAtLoad</key>
    <true/>

    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
        <key>Crashed</key>
        <true/>
    </dict>

    <key>ThrottleInterval</key>
    <integer>10</integer>

    <key>StandardOutPath</key>
    <string>/var/log/greggd.log</string>

    <key>StandardErrorPath</key>
    <string>/var/log/greggd.log</string>

    <key>HardResourceLimits</key>
    <dict>
        <key>NumberOfFiles</key>
        <integer>1024</integer>
    </dict>

    <key>SoftResourceLimits</key>
    <dict>
        <key>NumberOfFiles</key>
        <integer>1024</integer>
    </dict>
</dict>
</plist>
"#;

#[allow(dead_code)]
pub(crate) fn launchd_plist_exists() -> bool {
    standard_launchd_plist_path().exists()
}
/// Exact label-column match for `launchctl list` output.
///
/// Each job line is `PID<TAB>Status<TAB>Label`. Matching the whole label
/// token (rather than a substring) keeps a similarly named job such as
/// `com.eggstack.greggd.helper` from being mistaken for the Gregg job.
fn launchctl_list_has_label(stdout: &str, label: &str) -> bool {
    stdout.lines().any(|line| {
        let mut fields = line.split_whitespace();
        matches!(
            (fields.next(), fields.next(), fields.next(), fields.next()),
            (Some(_), Some(_), Some(found), None) if found == label
        )
    })
}

#[allow(dead_code)]
pub(crate) fn launchd_is_loaded() -> bool {
    // `launchctl print system/com.eggstack.greggd` exits 0 when loaded on
    // modern macOS; fall back to `launchctl list | grep`.
    if matches!(
        run_bounded_command(
            "launchctl",
            &["print", &format!("system/{}", launchd_label())],
            MANAGER_COMMAND_TIMEOUT,
        ),
        Ok(output) if output.status.success()
    ) {
        return true;
    }
    // Fallback: `launchctl list` contains label
    if let Ok(output) = run_bounded_command("launchctl", &["list"], MANAGER_COMMAND_TIMEOUT) {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if launchctl_list_has_label(&stdout, launchd_label()) {
                return true;
            }
        }
    }
    false
}

/// Parse only the canonical `ProgramArguments` string list emitted by Gregg.
/// Missing or malformed arguments are intentionally treated as ambiguous.
pub fn parse_program_arguments(text: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    let section = text
        .split_once("<key>ProgramArguments</key>")?
        .1
        .split_once("</array>")?
        .0;
    let args: Vec<PathBuf> = section
        .split("<string>")
        .skip(1)
        .filter_map(|part| {
            part.split_once("</string>")
                .map(|(value, _)| xml_unescape(value))
        })
        .map(PathBuf::from)
        .collect();
    let target = args.first()?.clone();
    if target.as_os_str().is_empty() {
        return None;
    }
    let config = match parse_config_arg_tokens(&args) {
        ParsedConfigArg::Absent => None,
        ParsedConfigArg::Present(path) => Some(path),
        ParsedConfigArg::Unknown => return None,
    };
    Some((target, config))
}

/// Classify the canonical launchd plist relative to `exe`. A loaded job
/// without a readable plist is unknown, so it is never removed by guessing.
pub fn launchd_artifact_ownership(exe: &Path) -> (ArtifactOwnership, bool, Option<PathBuf>) {
    let plist_path = standard_launchd_plist_path();
    let plist_exists = plist_path.exists();
    let loaded = launchd_is_loaded();
    let Some(content) = plist_exists
        .then(|| fs::read_to_string(&plist_path).ok())
        .flatten()
    else {
        return (
            if plist_exists || loaded {
                ArtifactOwnership::Unknown
            } else {
                ArtifactOwnership::Absent
            },
            loaded,
            None,
        );
    };
    let (ownership, config) = classify_launchd_content(&content, exe);
    (ownership, loaded, config)
}

/// Classify plist content relative to `exe`, returning its config argument.
/// Pure, so ownership round-trips can be tested without the real plist path.
fn classify_launchd_content(text: &str, exe: &Path) -> (ArtifactOwnership, Option<PathBuf>) {
    let Some((target, config)) = parse_program_arguments(text) else {
        return (ArtifactOwnership::Unknown, None);
    };
    let ownership = if gregg_update::uninstall::paths_equivalent(&target, exe) {
        ArtifactOwnership::Owned
    } else {
        ArtifactOwnership::Foreign
    };
    (ownership, config)
}

/// Decode the five XML predefined entities and decimal/hex numeric character
/// references; unknown entities are preserved literally.
fn xml_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let after = &rest[index + 1..];
        if let Some((decoded, consumed)) = decode_xml_entity(after) {
            out.push(decoded);
            rest = &after[consumed..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn decode_xml_entity(after: &str) -> Option<(char, usize)> {
    let semicolon = after.find(';')?;
    let name = &after[..semicolon];
    let decoded = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            if let Some(digits) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
                    return None;
                }
                char::from_u32(u32::from_str_radix(digits, 16).ok()?)?
            } else {
                let digits = name.strip_prefix('#')?;
                if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                char::from_u32(digits.parse::<u32>().ok()?)?
            }
        }
    };
    Some((decoded, semicolon + 1))
}

// ── Launchd installation ──────────────────────────────────────────────────
#[allow(clippy::too_many_lines)]
///
/// `config_path` is the configuration the installed job must load; it is
/// rendered into `ProgramArguments` so `restart`/`update`/`uninstall`
/// ownership checks see the same config the operator selected.
pub fn install_launchd(exe: &Path, config_path: &Path, explicit: bool) -> Result<(), InstallError> {
    // Verify macOS
    if std::env::consts::OS != "macos" && std::env::consts::OS != "darwin" {
        return Err(InstallError::LaunchdNotDetected {
            message: "launchd is only available on macOS".into(),
        });
    }
    let bin_path = standard_launchd_binary();
    if !bin_path.exists() {
        return Err(InstallError::BinaryMissing { path: bin_path });
    }
    // ProgramArguments[0] names that same path verbatim. See the systemd
    // install path for why an install from a different binary must fail here
    // rather than register a service nobody owns.
    super::install::ensure_standard_binary(exe, &bin_path)?;
    if !is_privileged() {
        let cmd = elevated_command(exe, StartupMethodArg::Launchd, config_path, explicit);
        return Err(InstallError::Permission {
            message: format!("permission denied: rerun as root: {cmd}"),
        });
    }
    // Render before any install mutation so an unrenderable config path
    // (non-UTF-8 or XML-invalid) fails without creating files.
    let plist_content = launchd_plist_content(config_path)?;
    // Ensure the selected config dir and config exist. Using `config_path`
    // (not the hardcoded standard path) is what makes an explicit
    // `--config /custom.toml` install register the file the daemon reads.
    ensure_config_preserved(config_path).map_err(|e| InstallError::Io {
        path: config_path.to_path_buf(),
        source: e,
    })?;
    // Older installs left the system config 0600, which breaks
    // unprivileged `croncheck`/`status`/`configprint` with EACCES.
    repair_system_config_permissions(config_path).map_err(|e| InstallError::Io {
        path: config_path.to_path_buf(),
        source: e,
    })?;
    // Write plist atomically
    let plist_path = standard_launchd_plist_path();
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent).map_err(|e| InstallError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    write_atomic_text(&plist_path, &plist_content).map_err(|e| {
        if e.kind() == io::ErrorKind::PermissionDenied {
            InstallError::Permission {
                message: format!(
                    "permission denied writing {}: rerun as root: {}",
                    plist_path.display(),
                    elevated_command(exe, StartupMethodArg::Launchd, config_path, explicit)
                ),
            }
        } else {
            InstallError::Io {
                path: plist_path.clone(),
                source: e,
            }
        }
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&plist_path, fs::Permissions::from_mode(0o644));
    }
    // Create log file
    let log_path = Path::new("/var/log/greggd.log");
    let _ = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(log_path, fs::Permissions::from_mode(0o644));
    }
    // Manage launchd job: if already loaded, bootout then bootstrap; else bootstrap.
    let label = launchd_label();
    let loaded = launchd_is_loaded();
    if loaded {
        // Bootout existing job (best effort), but never allow a manager call
        // to hang indefinitely.
        let _ = run_bounded_command(
            "launchctl",
            &["bootout", &format!("system/{label}")],
            MANAGER_COMMAND_TIMEOUT,
        );
        let _ = run_bounded_command(
            "launchctl",
            &["bootout", "system", &plist_path.to_string_lossy()],
            MANAGER_COMMAND_TIMEOUT,
        );
    }
    // Bootstrap
    let bootstrap_args = ["bootstrap", "system", &plist_path.to_string_lossy()];
    let bootstrap = run_bounded_command("launchctl", &bootstrap_args, MANAGER_COMMAND_TIMEOUT)
        .map_err(|source| InstallError::Io {
            path: PathBuf::from("launchctl bootstrap"),
            source,
        })?;
    if !bootstrap.status.success() {
        let detail = String::from_utf8_lossy(&bootstrap.stderr)
            .trim()
            .to_string();
        if manager_error_is_permission(&detail) {
            return Err(InstallError::Permission {
                message: format!(
                    "launchctl bootstrap failed: {detail}; rerun as root: {}",
                    elevated_command(exe, StartupMethodArg::Launchd, config_path, explicit)
                ),
            });
        }
        return Err(InstallError::Other(format!(
            "launchctl bootstrap failed with status {:?}: {detail}",
            bootstrap.status.code()
        )));
    }
    // Kickstart if it was previously loaded (restart), otherwise bootstrap already started it (RunAtLoad).
    if loaded {
        let kick = run_bounded_command(
            "launchctl",
            &["kickstart", "-k", &format!("system/{label}")],
            MANAGER_COMMAND_TIMEOUT,
        )
        .map_err(|source| InstallError::Io {
            path: PathBuf::from("launchctl kickstart"),
            source,
        })?;
        if !kick.status.success() {
            let detail = String::from_utf8_lossy(&kick.stderr).trim().to_string();
            if manager_error_is_permission(&detail) {
                return Err(InstallError::Permission {
                    message: format!(
                        "launchctl kickstart failed: {detail}; rerun as root: {}",
                        elevated_command(exe, StartupMethodArg::Launchd, config_path, explicit)
                    ),
                });
            }
            return Err(InstallError::Other(format!(
                "launchctl kickstart failed with status {:?}: {detail}",
                kick.status.code()
            )));
        }
    }
    println!("greggd launchd service installed: {}", plist_path.display());
    println!("config: {}", config_path.display());
    println!("logs: log show --predicate 'process == \"greggd\"' --last 5m");
    Ok(())
}
pub(crate) fn restart_launchd(
    exe: &Path,
    config_path: &Path,
    explicit: bool,
) -> Result<(), InstallError> {
    let label = launchd_label();
    let args = ["kickstart", "-k", &format!("system/{label}")];
    let restart_command = gregg_update::elevated_rerun_command(
        exe,
        "restart",
        config_flag_required(config_path, explicit).then_some(config_path),
    );
    match run_bounded_command("launchctl", &args, MANAGER_COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => {
            println!("greggd restarted via launchd (kickstart -k system/{label})");
            Ok(())
        }
        Ok(output) if manager_error_is_permission(&String::from_utf8_lossy(&output.stderr)) => {
            Err(InstallError::Permission {
                message: format!("permission denied: rerun as root: {restart_command}"),
            })
        }
        Ok(output) => Err(InstallError::Io {
            path: PathBuf::from(format!("launchctl kickstart -k system/{label}")),
            source: io::Error::other(format!(
                "launchctl kickstart failed with status {:?}: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )),
        }),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Err(InstallError::Permission {
            message: format!("permission denied: rerun as root: {restart_command}"),
        }),
        Err(e) => Err(InstallError::Io {
            path: PathBuf::from(format!("launchctl kickstart -k system/{label}")),
            source: e,
        }),
    }
}
// ── launchd uninstall ──────────────────────────────────────────────────────

/// One teardown step of the canonical Gregg launchd uninstall, in
/// execution order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchdUninstallStep {
    /// `launchctl bootout system/<label>` when the job is loaded.
    Bootout,
    /// Remove the canonical plist file.
    RemovePlist,
}

/// Pure helper: ordered launchd teardown steps for injected discovery.
///
/// `plist_exists` mirrors the canonical plist path; `loaded` mirrors the
/// Gregg launchd label state. Missing/unloaded state yields no steps
/// (idempotent success, not an error). Only the canonical Gregg
/// label/plist is ever addressed.
#[must_use]
pub fn launchd_uninstall_steps(plist_exists: bool, loaded: bool) -> Vec<LaunchdUninstallStep> {
    let mut steps = Vec::with_capacity(2);
    if loaded {
        steps.push(LaunchdUninstallStep::Bootout);
    }
    if plist_exists {
        steps.push(LaunchdUninstallStep::RemovePlist);
    }
    steps
}

/// Remove Gregg launchd integration: boot out the Gregg label when
/// loaded, then remove only the canonical Gregg plist.
///
/// Missing/unloaded state is idempotent success. Daemon configuration
/// and logs are preserved here; `--purge` removal of those files is
/// owned by the uninstall command, not this primitive.
fn launchd_uninstall_hint(exe: &Path, config_path: &Path, explicit: bool, purge: bool) -> String {
    gregg_update::elevated_rerun_command(
        exe,
        if purge {
            "uninstall --purge"
        } else {
            "uninstall"
        },
        config_flag_required(config_path, explicit).then_some(config_path),
    )
}

pub fn uninstall_launchd(
    exe: &Path,
    config_path: &Path,
    explicit: bool,
    purge: bool,
) -> Result<(), InstallError> {
    let plist_path = standard_launchd_plist_path();
    let plist_exists = plist_path.exists();
    let (ownership, loaded, _) = launchd_artifact_ownership(exe);
    if !ownership.is_owned() {
        return Ok(());
    }
    let steps = launchd_uninstall_steps(plist_exists, loaded);
    if steps.is_empty() {
        return Ok(());
    }
    for step in steps {
        match step {
            LaunchdUninstallStep::Bootout => {
                let label = launchd_label();
                let target = format!("system/{label}");
                let args = ["bootout", target.as_str()];
                let output = run_bounded_command("launchctl", &args, MANAGER_COMMAND_TIMEOUT)
                    .map_err(|source| InstallError::Io {
                        path: PathBuf::from("launchctl bootout"),
                        source,
                    })?;
                if !output.status.success() {
                    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    if manager_error_is_permission(&detail) {
                        return Err(InstallError::Permission {
                            message: format!(
                                "launchctl bootout failed: {detail}; rerun as root: {}",
                                launchd_uninstall_hint(exe, config_path, explicit, purge)
                            ),
                        });
                    }
                    return Err(InstallError::Other(format!(
                        "launchctl bootout failed with status {:?}: {detail}",
                        output.status.code()
                    )));
                }
            }
            LaunchdUninstallStep::RemovePlist => match fs::remove_file(&plist_path) {
                Ok(()) => {}
                // Raced with another uninstall; removal is the goal.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    return Err(InstallError::Permission {
                        message: format!(
                            "permission denied removing {}: rerun as root: {}",
                            plist_path.display(),
                            launchd_uninstall_hint(exe, config_path, explicit, purge)
                        ),
                    });
                }
                Err(e) => {
                    return Err(InstallError::Io {
                        path: plist_path.clone(),
                        source: e,
                    });
                }
            },
        }
    }
    println!("greggd launchd integration removed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchd_plist_content_contains_label() {
        let content = launchd_plist_content(&standard_launchd_config()).unwrap();
        assert!(content.contains("com.eggstack.greggd"));
        assert!(content.contains("/usr/local/bin/greggd"));
        assert!(content.contains("KeepAlive"));
    }
    #[test]
    fn launchd_plist_renders_the_selected_config_path() {
        let content = launchd_plist_content(Path::new("/srv/gregg/custom.toml")).unwrap();
        assert!(content.contains("<string>/srv/gregg/custom.toml</string>"));
        assert!(!content.contains("/Library/Application Support/gregg/greggd.toml"));
        assert!(launchd_plist_content(&standard_launchd_config())
            .unwrap()
            .contains("<string>/Library/Application Support/gregg/greggd.toml</string>"));
    }

    #[test]
    fn launchd_plist_rejects_xml_invalid_control_characters_and_accepts_whitespace() {
        let invalid = launchd_plist_content(Path::new("/srv/gregg/ctrl\u{1}char/greggd.toml"))
            .expect_err("C0 control other than tab/LF/CR is not valid XML 1.0");
        assert!(matches!(invalid, InstallError::InvalidConfigPath { .. }));
        assert!(invalid.to_string().contains("U+0001"), "{invalid}");

        for valid_path in [
            "/srv/gregg/tab\there/greggd.toml",
            "/srv/gregg/lf\nhere/greggd.toml",
            "/srv/gregg/cr\rhere/greggd.toml",
        ] {
            let content = launchd_plist_content(Path::new(valid_path))
                .unwrap_or_else(|e| panic!("{valid_path:?} must render: {e}"));
            assert!(
                content.contains(valid_path),
                "valid XML whitespace must round-trip: {content}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn launchd_plist_rejects_non_utf8_config_path() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let path = PathBuf::from(OsString::from_vec(b"/srv/gregg/\xffcustom.toml".to_vec()));
        let error = launchd_plist_content(&path).expect_err("non-UTF-8 must fail");
        assert!(matches!(error, InstallError::InvalidConfigPath { .. }));
        assert!(error.to_string().contains("UTF-8"), "{error}");
    }

    #[test]
    fn embedded_launchd_plist_matches_packaging_file_when_present() {
        let packaging = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packaging/launchd/com.eggstack.greggd.plist");
        if let Ok(file) = std::fs::read_to_string(&packaging) {
            let mut file_norm = file.replace("\r\n", "\n");
            if !file_norm.ends_with('\n') {
                file_norm.push('\n');
            }
            assert_eq!(
                launchd_plist_content(&standard_launchd_config()).unwrap(),
                file_norm,
                "embedded launchd plist must stay synchronized with packaging/launchd/com.eggstack.greggd.plist"
            );
        }
    }

    #[test]
    fn uninstall_hint_quotes_the_executable() {
        assert_eq!(
            launchd_uninstall_hint(
                Path::new("/opt/My Tools/it's greggd"),
                &crate::config::Config::default_path(),
                false,
                false
            ),
            if cfg!(windows) {
                r"run from an Administrator terminal/PowerShell: & '/opt/My Tools/it''s greggd' uninstall"
            } else {
                "sudo '/opt/My Tools/it'\\''s greggd' uninstall"
            }
        );
    }

    #[test]
    fn uninstall_hint_preserves_selected_config_and_purge() {
        assert_eq!(
            launchd_uninstall_hint(
                Path::new("/opt/My Tools/it's greggd"),
                Path::new("/opt/My Tools/custom config.toml"),
                true,
                true
            ),
            if cfg!(windows) {
                r"run from an Administrator terminal/PowerShell: & '/opt/My Tools/it''s greggd' --config '/opt/My Tools/custom config.toml' uninstall --purge"
            } else {
                "sudo '/opt/My Tools/it'\\''s greggd' --config '/opt/My Tools/custom config.toml' uninstall --purge"
            }
        );
    }

    #[test]
    fn launchd_uninstall_orders_bootout_before_remove() {
        use LaunchdUninstallStep::{Bootout, RemovePlist};
        assert_eq!(
            launchd_uninstall_steps(true, true),
            vec![Bootout, RemovePlist]
        );
    }

    #[test]
    fn launchd_uninstall_missing_state_is_idempotent_noop() {
        assert_eq!(
            launchd_uninstall_steps(false, false),
            [] as [super::LaunchdUninstallStep; 0]
        );
        // Unloaded but present still removes the stale plist; loaded but
        // missing still boots out the stale job.
        assert_eq!(
            launchd_uninstall_steps(true, false),
            vec![LaunchdUninstallStep::RemovePlist]
        );
        assert_eq!(
            launchd_uninstall_steps(false, true),
            vec![LaunchdUninstallStep::Bootout]
        );
    }

    #[test]
    fn parses_program_arguments_and_config() {
        let content = "<key>ProgramArguments</key><array><string>/usr/local/bin/greggd</string><string>run</string><string>--config</string><string>/Library/Application Support/gregg/greggd.toml</string></array>";
        let parsed = parse_program_arguments(content).unwrap();
        assert_eq!(parsed.0, PathBuf::from("/usr/local/bin/greggd"));
        assert_eq!(
            parsed.1,
            Some(PathBuf::from(
                "/Library/Application Support/gregg/greggd.toml"
            ))
        );
    }

    #[test]
    fn malformed_program_arguments_are_unknown() {
        assert!(parse_program_arguments("<key>ProgramArguments</key><array></array>").is_none());
    }

    #[test]
    fn program_arguments_distinguish_absent_dangling_and_empty_config() {
        let absent = "<key>ProgramArguments</key><array><string>/usr/local/bin/greggd</string><string>run</string></array>";
        assert_eq!(
            parse_program_arguments(absent),
            Some((PathBuf::from("/usr/local/bin/greggd"), None)),
            "absent --config is the default-config form"
        );
        let dangling = "<key>ProgramArguments</key><array><string>/usr/local/bin/greggd</string><string>run</string><string>--config</string></array>";
        assert!(
            parse_program_arguments(dangling).is_none(),
            "trailing --config must be Unknown, not default"
        );
        let empty = "<key>ProgramArguments</key><array><string>/usr/local/bin/greggd</string><string>run</string><string>--config</string><string></string></array>";
        assert!(
            parse_program_arguments(empty).is_none(),
            "empty --config value must be Unknown, not default"
        );
        let repeated = "<key>ProgramArguments</key><array><string>/usr/local/bin/greggd</string><string>--config</string><string>/a.toml</string><string>--config</string><string>/b.toml</string></array>";
        assert!(
            parse_program_arguments(repeated).is_none(),
            "repeated --config must be Unknown"
        );
    }

    #[test]
    fn launchctl_list_matches_only_the_exact_label_column() {
        let label = "com.eggstack.greggd";
        assert!(launchctl_list_has_label(
            "PID\tStatus\tLabel\n123\t0\tcom.eggstack.greggd\n",
            label
        ));
        assert!(!launchctl_list_has_label(
            "123\t0\tprefix.com.eggstack.greggd\n",
            label
        ));
        assert!(!launchctl_list_has_label(
            "123\t0\tcom.eggstack.greggd.helper\n",
            label
        ));
        assert!(!launchctl_list_has_label("123\t0\n", label));
    }

    #[test]
    fn rendered_plist_round_trips_xml_entities_to_ownership() {
        let exe = Path::new("/usr/local/bin/greggd");
        let config =
            Path::new("/Library/Application Support/A&B <gregg> \"quoted\" 'single'/greggd.toml");
        let content = launchd_plist_content(config).unwrap();
        assert!(content.contains("&amp;"), "{content}");
        assert!(content.contains("&lt;"), "{content}");
        assert!(content.contains("&gt;"), "{content}");
        assert!(content.contains("&quot;"), "{content}");
        assert!(content.contains("&apos;"), "{content}");
        let (ownership, parsed_config) = classify_launchd_content(&content, exe);
        assert_eq!(ownership, ArtifactOwnership::Owned);
        assert_eq!(parsed_config.as_deref(), Some(config));
    }

    #[test]
    fn numeric_xml_entities_decode_and_unknown_entities_are_preserved() {
        let plist = "<key>ProgramArguments</key><array><string>/usr/local/bin/greggd</string><string>run</string><string>--config</string><string>/tmp/a&#38;b&#x3C;c&#X3E;d&quot;e&apos;f&unknown;g</string></array>";
        let (target, config) = parse_program_arguments(plist).expect("numeric entities parse");
        assert_eq!(target, PathBuf::from("/usr/local/bin/greggd"));
        assert_eq!(
            config,
            Some(PathBuf::from("/tmp/a&b<c>d\"e'f&unknown;g")),
            "numeric refs decode and unknown entities stay literal"
        );
    }
}
