//! systemd unit content, installation, and restart.

use super::install::{
    config_flag_required, config_path_utf8, elevated_command, ensure_config_preserved,
    ensure_standard_binary, is_privileged, manager_error_is_permission, parse_config_arg_tokens,
    repair_system_config_permissions, write_atomic_text, InstallError, ParsedConfigArg,
};
use super::method::{
    is_systemd_environment, standard_systemd_binary, standard_systemd_config_dir,
    standard_systemd_unit_path, StartupMethodArg,
};
use super::process::{run_bounded_command, MANAGER_COMMAND_TIMEOUT};
use super::ArtifactOwnership;
use std::fmt::Write as _;
use std::fs;
use std::io::{self};
use std::path::{Path, PathBuf};

// ── Canonical unit / plist content ────────────────────────────────────────

/// Canonical systemd unit. The installed binary can render this without a
/// checkout. Keep it synchronized with `packaging/systemd/greggd.service`.
///
/// `config_path` is the resolved `--config` the daemon must load. It is
/// rendered into `ExecStart` so `greggd --config /custom.toml startup install
/// --method systemd` registers the unit that actually reads that file; the
/// default installation passes the standard `/etc/gregg/greggd.toml` and
/// produces the packaged unit byte-for-byte.
///
/// A config whose resolved directory differs from the standard config
/// directory (including a symlinked default config) also derives the sandbox
/// hardening so the selected config stays readable and its control-socket
/// directories writable: `ReadWritePaths` names the resolved config directory
/// (the primary control socket lives beside the config) and `/tmp` (the
/// fallback control socket lives in the host temp dir), `PrivateTmp` is
/// disabled because the fallback control socket lives in the host temp dir
/// (and a config under `/tmp` would otherwise be hidden), and `ProtectHome`
/// is disabled when the resolved config lives under `/home`, `/root`, or
/// `/run/user`. A normal non-symlink standard config keeps the packaged unit
/// byte-for-byte.
pub fn systemd_unit_content(config_path: &Path) -> Result<String, InstallError> {
    let standard_dir = standard_systemd_config_dir();
    systemd_unit_content_for_standard_dir(config_path, &standard_dir)
}

/// Render the unit while injecting the comparison directory so tests can
/// exercise a symlinked standard config without writing to `/etc`.
fn systemd_unit_content_for_standard_dir(
    config_path: &Path,
    standard_config_dir: &Path,
) -> Result<String, InstallError> {
    let config_str = config_path_utf8(config_path, "systemd unit")?;
    let mut template = SYSTEMD_UNIT_TEMPLATE.replace(
        "ExecStart=/usr/local/bin/greggd run --config /etc/gregg/greggd.toml",
        &format!(
            "ExecStart=/usr/local/bin/greggd run --config {}",
            systemd_quote_path(config_str),
        ),
    );
    if let Some(config_dir) = systemd_config_write_dir(config_path)? {
        if config_dir != standard_config_dir {
            // The daemon's runtime environment is a clean systemd service
            // environment (no TMPDIR), so its fallback control socket is
            // under /tmp. With ProtectSystem=strict and PrivateTmp=false,
            // /tmp must be explicitly writable or that fallback bind fails.
            let mut write_dirs = vec![config_dir.clone()];
            let fallback_dir = PathBuf::from("/tmp");
            if config_dir != fallback_dir {
                write_dirs.push(fallback_dir);
            }
            let rendered_paths = write_dirs
                .iter()
                .map(|dir| {
                    dir.to_str()
                        .map(systemd_quote_path)
                        .ok_or_else(|| InstallError::InvalidConfigPath {
                            path: dir.clone(),
                            message: "config directory is not valid UTF-8 and cannot be rendered into the systemd unit".to_string(),
                        })
                })
                .collect::<Result<Vec<_>, _>>()?
                .join(" ");
            template = template.replace(
                "ReadWritePaths=/etc/gregg",
                &format!("ReadWritePaths={rendered_paths}"),
            );
            template = template.replace("PrivateTmp=true", "PrivateTmp=false");
            if systemd_path_is_home_managed(&config_dir) {
                template = template.replace("ProtectHome=true", "ProtectHome=false");
            }
        }
    }
    Ok(template)
}

/// Directory the unit must be able to write for the primary control socket.
/// Existing configs resolve through `canonicalize` so a symlinked config's
/// real parent is exposed. When the config file is not present yet, an
/// existing parent directory is still canonicalized so a symlinked directory
/// resolves to the real location; otherwise absolute-spelling paths are
/// preserved verbatim (including on non-Unix hosts where systemd units are only
/// rendered/tested).
fn systemd_config_write_dir(config_path: &Path) -> Result<Option<PathBuf>, InstallError> {
    let resolved = if let Ok(canonical) = fs::canonicalize(config_path) {
        canonical
    } else {
        let absolute = if config_path.is_absolute() || config_path.has_root() {
            config_path.to_path_buf()
        } else {
            std::env::current_dir()
                .map_or_else(|_| config_path.to_path_buf(), |cwd| cwd.join(config_path))
        };
        match (
            absolute
                .parent()
                .and_then(|parent| fs::canonicalize(parent).ok()),
            absolute.file_name(),
        ) {
            (Some(parent), Some(file_name)) => parent.join(file_name),
            _ => absolute,
        }
    };
    let Some(parent) = resolved.parent() else {
        return Ok(None);
    };
    if parent.as_os_str().is_empty() {
        return Ok(None);
    }
    if parent.to_str().is_none() {
        return Err(InstallError::InvalidConfigPath {
            path: parent.to_path_buf(),
            message:
                "config directory is not valid UTF-8 and cannot be rendered into the systemd unit"
                    .to_string(),
        });
    }
    Ok(Some(parent.to_path_buf()))
}

fn systemd_path_is_home_managed(path: &Path) -> bool {
    path.starts_with("/home") || path.starts_with("/root") || path.starts_with("/run/user")
}

/// Quote a path for systemd `ExecStart`.
///
/// The default config path stays byte-identical to the packaged unit
/// (bare `/etc/gregg/greggd.toml`). Anything containing whitespace, control
/// characters, or shell-quote-sensitive characters is double-quoted and
/// encoded with systemd's reversible escapes: `%` and `$` are doubled
/// because systemd expands specifiers and variables after unquoting,
/// backslash and double quote are escaped, and control characters use the
/// C escapes from `systemd.syntax`.
fn systemd_quote_path(path: &str) -> String {
    let s = path;
    let escaped = systemd_escape_value(s);
    if systemd_needs_quote(s) {
        format!("\"{escaped}\"")
    } else {
        escaped
    }
}

fn systemd_needs_quote(value: &str) -> bool {
    value.is_empty()
        || !value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ':' | '@' | ',')
        })
}

fn systemd_escape_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{b}' => out.push_str("\\v"),
            '\u{c}' => out.push_str("\\f"),
            c if c.is_control() => {
                let code = c as u32;
                if code <= 0xff {
                    let _ = write!(out, "\\x{code:02x}");
                } else {
                    let _ = write!(out, "\\u{code:04x}");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Unit template with the canonical `ExecStart` config path substituted at
/// install time.
const SYSTEMD_UNIT_TEMPLATE: &str = r"[Unit]
Description=Gregg metrics daemon
Documentation=https://github.com/eggstack/gregg
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=greggd
Group=greggd
RuntimeDirectory=gregg
ExecStart=/usr/local/bin/greggd run --config /etc/gregg/greggd.toml
Restart=on-failure
RestartSec=5
StartLimitIntervalSec=60
StartLimitBurst=5

# Security hardening
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
ReadOnlyPaths=/proc /sys
ReadWritePaths=/etc/gregg
PrivateTmp=true
ProtectKernelTunables=true
ProtectKernelModules=true
ProtectControlGroups=true
RestrictNamespaces=true
RestrictSUIDSGID=true
MemoryDenyWriteExecute=true
RestrictRealtime=true
LockPersonality=true
SystemCallFilter=@system-service
SystemCallArchitectures=native

# Network access
IPAddressAllow=any
IPAddressDeny=

# Capabilities
CapabilityBoundingSet=
AmbientCapabilities=

[Install]
WantedBy=multi-user.target
";

/// Canonical launchd plist. Keep synchronized with
/// `packaging/launchd/com.eggstack.greggd.plist`.
#[allow(dead_code)]
pub(crate) fn systemd_unit_exists() -> bool {
    standard_systemd_unit_path().exists()
}
#[allow(dead_code)]
pub(crate) fn systemd_is_active() -> bool {
    matches!(
        run_bounded_command(
            "systemctl",
            &["is-active", "--quiet", "greggd"],
            MANAGER_COMMAND_TIMEOUT,
        ),
        Ok(output) if output.status.success()
    )
}

/// Parse the narrow `ExecStart` shape emitted by Gregg's unit, or the
/// structured value `systemctl show` prints for an already-loaded unit.
///
/// Unit-file text is decoded with systemd's quoting/C-escape rules and its
/// literal `%%`/`$$` escapes; `systemctl show` output is already expanded, so
/// its `path=` and `argv[]=` fields are unquoted/unescaped without specifier
/// decoding. Anything ambiguous or malformed returns `None` so a hand-edited
/// unit is preserved rather than claimed.
pub fn parse_exec_start_target(text: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        return parse_systemctl_show_exec_start(trimmed);
    }
    let value = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("ExecStart="))?
        .trim();
    let tokens = tokenize_systemd_words(value)?;
    let tokens: Vec<String> = tokens
        .iter()
        .map(|token| decode_unit_specifiers(token))
        .collect();
    command_target_from_tokens(&tokens)
}

fn command_target_from_tokens(tokens: &[String]) -> Option<(PathBuf, Option<PathBuf>)> {
    let first = tokens.first()?;
    let target = first.strip_prefix('-').unwrap_or(first);
    if target.is_empty() || target.contains('=') || !target.starts_with('/') {
        return None;
    }
    let config = match parse_config_arg_tokens(tokens) {
        ParsedConfigArg::Absent => None,
        ParsedConfigArg::Present(path) => Some(path),
        ParsedConfigArg::Unknown => return None,
    };
    Some((PathBuf::from(target), config))
}

fn parse_systemctl_show_exec_start(text: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    let mut path: Option<String> = None;
    let mut argv: Option<Vec<String>> = None;
    for field in split_show_fields(inner)? {
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        let (key, value) = field.split_once('=')?;
        match key.trim() {
            "path" => {
                if path.is_some() {
                    return None;
                }
                path = Some(decode_show_scalar(value.trim())?);
            }
            "argv[]" => {
                if argv.is_some() {
                    return None;
                }
                argv = Some(tokenize_systemd_words(value.trim())?);
            }
            _ => {}
        }
    }
    let argv = argv.unwrap_or_default();
    let target = match path {
        Some(path) => path,
        None => argv.first()?.clone(),
    };
    let target = target.strip_prefix('-').unwrap_or(&target);
    if target.is_empty() || target.contains('=') || !target.starts_with('/') {
        return None;
    }
    let config = match parse_config_arg_tokens(&argv) {
        ParsedConfigArg::Absent => None,
        ParsedConfigArg::Present(path) => Some(path),
        ParsedConfigArg::Unknown => return None,
    };
    Some((PathBuf::from(target), config))
}

fn split_show_fields(inner: &str) -> Option<Vec<&str>> {
    let mut fields = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, c) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote == Some('\'') {
            if c == '\'' {
                quote = None;
            }
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if c == active {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            ';' => {
                fields.push(&inner[start..index]);
                start = index + 1;
            }
            '{' | '}' => return None,
            _ => {}
        }
    }
    if escaped || quote.is_some() {
        return None;
    }
    fields.push(&inner[start..]);
    Some(fields)
}

/// Decode one quoted/escaped scalar value (used for the show `path=` field),
/// preserving literal spaces in unquoted and quoted text.
fn decode_show_scalar(value: &str) -> Option<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\'' => {
                index += 1;
                let start = index;
                let mut closed = false;
                while index < chars.len() {
                    if chars[index] == '\'' {
                        for c in &chars[start..index] {
                            out.push(*c);
                        }
                        closed = true;
                        index += 1;
                        break;
                    }
                    index += 1;
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                index += 1;
                let mut closed = false;
                while index < chars.len() {
                    match chars[index] {
                        '"' => {
                            closed = true;
                            index += 1;
                            break;
                        }
                        '\\' => {
                            index += 1;
                            let (decoded, next) = decode_systemd_escape(&chars, index)?;
                            out.push(decoded);
                            index = next;
                        }
                        other => {
                            out.push(other);
                            index += 1;
                        }
                    }
                }
                if !closed {
                    return None;
                }
            }
            '\\' => {
                index += 1;
                let (decoded, next) = decode_systemd_escape(&chars, index)?;
                out.push(decoded);
                index = next;
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    Some(out)
}

fn decode_unit_specifiers(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if (c == '%' || c == '$') && chars.get(index + 1) == Some(&c) {
            out.push(c);
            index += 2;
        } else {
            out.push(c);
            index += 1;
        }
    }
    out
}

/// Tokenize a systemd command line using systemd.syntax quoting: single
/// quotes are literal, double quotes and unquoted text honor C escapes, and
/// adjacent quoted/unquoted segments form one word. Unknown escapes and
/// unterminated quotes are rejected rather than guessed.
fn tokenize_systemd_words(input: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = input.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c.is_whitespace() {
            if started {
                words.push(std::mem::take(&mut current));
                started = false;
            }
            index += 1;
        } else if c == '\'' {
            started = true;
            index += 1;
            let mut closed = false;
            while index < chars.len() {
                if chars[index] == '\'' {
                    closed = true;
                    index += 1;
                    break;
                }
                current.push(chars[index]);
                index += 1;
            }
            if !closed {
                return None;
            }
        } else if c == '"' {
            started = true;
            index += 1;
            let mut closed = false;
            while index < chars.len() {
                match chars[index] {
                    '"' => {
                        closed = true;
                        index += 1;
                        break;
                    }
                    '\\' => {
                        index += 1;
                        let (decoded, next) = decode_systemd_escape(&chars, index)?;
                        current.push(decoded);
                        index = next;
                    }
                    other => {
                        current.push(other);
                        index += 1;
                    }
                }
            }
            if !closed {
                return None;
            }
        } else if c == '\\' {
            started = true;
            index += 1;
            let (decoded, next) = decode_systemd_escape(&chars, index)?;
            current.push(decoded);
            index = next;
        } else {
            started = true;
            current.push(c);
            index += 1;
        }
    }
    if started {
        words.push(current);
    }
    Some(words)
}

/// Decode one C escape from `systemd.syntax` after the backslash. Returns the
/// decoded character and the next unread index.
fn decode_systemd_escape(chars: &[char], index: usize) -> Option<(char, usize)> {
    let c = *chars.get(index)?;
    let simple = |decoded: char| Some((decoded, index + 1));
    match c {
        'a' => simple('\u{7}'),
        'b' => simple('\u{8}'),
        'f' => simple('\u{c}'),
        'n' => simple('\n'),
        'r' => simple('\r'),
        't' => simple('\t'),
        'v' => simple('\u{b}'),
        '\\' => simple('\\'),
        '"' => simple('"'),
        '\'' => simple('\''),
        's' => simple(' '),
        'x' => decode_hex_escape(chars, index + 1, 2),
        'u' => decode_hex_escape(chars, index + 1, 4),
        'U' => decode_hex_escape(chars, index + 1, 8),
        '0'..='7' => decode_octal_escape(chars, index),
        _ => None,
    }
}

fn decode_hex_escape(chars: &[char], index: usize, count: usize) -> Option<(char, usize)> {
    let digits = chars.get(index..index + count)?;
    let mut value = 0u32;
    for &digit in digits {
        value = value.checked_mul(16)?.checked_add(digit.to_digit(16)?)?;
    }
    Some((char::from_u32(value)?, index + count))
}

fn decode_octal_escape(chars: &[char], index: usize) -> Option<(char, usize)> {
    let digits = chars.get(index..index + 3)?;
    let mut value = 0u32;
    for &digit in digits {
        value = value.checked_mul(8)?.checked_add(digit.to_digit(8)?)?;
    }
    if value > 0xff {
        return None;
    }
    Some((char::from_u32(value)?, index + 3))
}

/// Classify the canonical systemd artifact relative to `exe`. A present
/// unit whose target cannot be parsed is `Unknown`, never owned by name.
pub fn systemd_artifact_ownership(exe: &Path) -> (ArtifactOwnership, bool, Option<PathBuf>) {
    let unit_path = standard_systemd_unit_path();
    let unit_exists = unit_path.exists();
    let active = (unit_exists || is_systemd_environment()) && systemd_is_active();
    let command = if unit_exists {
        fs::read_to_string(&unit_path).ok()
    } else if active {
        run_bounded_command(
            "systemctl",
            &["show", "greggd", "--property=ExecStart", "--value"],
            MANAGER_COMMAND_TIMEOUT,
        )
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    };
    let Some(command) = command else {
        return (
            if unit_exists || active {
                ArtifactOwnership::Unknown
            } else {
                ArtifactOwnership::Absent
            },
            active,
            None,
        );
    };
    let Some((target, config)) = parse_exec_start_target(&command) else {
        return (ArtifactOwnership::Unknown, active, None);
    };
    let ownership = if gregg_update::uninstall::paths_equivalent(&target, exe) {
        ArtifactOwnership::Owned
    } else {
        ArtifactOwnership::Foreign
    };
    (ownership, active, config)
}
/// Pure parser for `/etc/group`: whether the `greggd` group entry exists.
fn etc_group_has_greggd(contents: &str) -> bool {
    contents
        .lines()
        .any(|line| line.split(':').next() == Some("greggd"))
}

/// Whether the system `greggd` group exists.
///
/// Prefers a bounded `getent group greggd` so groups stored outside
/// `/etc/group` are seen; if `getent` is unavailable or fails, falls back to
/// reading `/etc/group` directly.
fn greggd_group_exists() -> io::Result<bool> {
    if let Ok(output) = run_bounded_command("getent", &["group", "greggd"], MANAGER_COMMAND_TIMEOUT)
    {
        if output.status.success() {
            return Ok(true);
        }
        // `getent` exits 2 when the key does not exist.
        if output.status.code() == Some(2) {
            return Ok(false);
        }
    }
    match fs::read_to_string("/etc/group") {
        Ok(contents) => Ok(etc_group_has_greggd(&contents)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Ensure the `greggd` system group exists before the unit's `Group=greggd`
/// and `useradd --gid greggd` reference it.
fn ensure_greggd_group() -> io::Result<()> {
    if greggd_group_exists()? {
        return Ok(());
    }
    let output = run_bounded_command("groupadd", &["--system", "greggd"], MANAGER_COMMAND_TIMEOUT)?;
    if output.status.success() {
        return Ok(());
    }
    // A concurrent install may have created the group between the check and
    // `groupadd`; treat a now-present group as success.
    if greggd_group_exists().unwrap_or(false) {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "groupadd --system greggd failed with status {}",
        output.status
    )))
}

fn ensure_greggd_user() -> io::Result<()> {
    // The unit runs as `User=greggd` / `Group=greggd`, so both must exist.
    ensure_greggd_group()?;
    // Check if user exists via `id -u greggd`, bounded like every other
    // manager invocation so a hung NSS backend cannot stall install forever.
    let exists = matches!(
        run_bounded_command("id", &["-u", "greggd"], MANAGER_COMMAND_TIMEOUT),
        Ok(output) if output.status.success()
    );
    if exists {
        return Ok(());
    }
    // Create system user in the greggd group.
    let output = run_bounded_command(
        "useradd",
        &[
            "--system",
            "--gid",
            "greggd",
            "--no-create-home",
            "--shell",
            "/usr/sbin/nologin",
            "greggd",
        ],
        MANAGER_COMMAND_TIMEOUT,
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "useradd greggd failed with status {}",
            output.status
        )))
    }
}
fn set_config_ownership() -> io::Result<()> {
    // Best-effort: chown -R greggd:greggd /etc/gregg
    let dir = standard_systemd_config_dir();
    if !dir.exists() {
        return Ok(());
    }
    let dir_str = dir.to_string_lossy().to_string();
    let output = run_bounded_command(
        "chown",
        &["-R", "greggd:greggd", &dir_str],
        MANAGER_COMMAND_TIMEOUT,
    )?;
    if output.status.success() {
        Ok(())
    } else {
        // Not fatal for install; log and continue.
        eprintln!(
            "warning: chown greggd:greggd {} failed: {}",
            dir.display(),
            output.status
        );
        Ok(())
    }
}
fn run_systemctl(args: &[&str]) -> io::Result<()> {
    let output = run_bounded_command("systemctl", args, MANAGER_COMMAND_TIMEOUT)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "systemctl {} failed with status {:?}: {}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}
fn systemd_manager_error(
    exe: &Path,
    config_path: &Path,
    explicit: bool,
    args: &[&str],
    error: io::Error,
) -> InstallError {
    if error.kind() == io::ErrorKind::PermissionDenied
        || manager_error_is_permission(&error.to_string())
    {
        InstallError::Permission {
            message: format!(
                "systemctl {} was denied; rerun as root: {}",
                args.join(" "),
                elevated_command(exe, StartupMethodArg::Systemd, config_path, explicit)
            ),
        }
    } else {
        InstallError::Io {
            path: PathBuf::from(format!("systemctl {}", args.join(" "))),
            source: error,
        }
    }
}

/// Install systemd service. `exe` is the current executable for elevated message.
///
/// `config_path` is the configuration the installed unit must load; it is
/// rendered into `ExecStart` so `restart`/`update`/`uninstall` ownership
/// checks see the same config the operator selected.
pub fn install_systemd(exe: &Path, config_path: &Path, explicit: bool) -> Result<(), InstallError> {
    // Verify systemd environment.
    if !is_systemd_environment() {
        return Err(InstallError::SystemdNotDetected {
            message: "systemd not detected: /run/systemd/system missing or PID 1 is not systemd"
                .into(),
        });
    }
    // Verify standard binary exists.
    let bin_path = standard_systemd_binary();
    if !bin_path.exists() {
        return Err(InstallError::BinaryMissing { path: bin_path });
    }
    // The unit's ExecStart names that same path verbatim, so an install from
    // any other binary would register a service that does not run what the
    // operator invoked -- and that uninstall/restart then refuse to treat as
    // ours. Give the actionable error the check above promises.
    ensure_standard_binary(exe, &bin_path)?;
    // Privilege check: if not root, print elevated command and return PermissionDenied.
    if !is_privileged() {
        let cmd = elevated_command(exe, StartupMethodArg::Systemd, config_path, explicit);
        return Err(InstallError::Permission {
            message: format!("permission denied: rerun as root: {cmd}"),
        });
    }
    // Render the unit before any install mutation so an unrenderable config
    // path (non-UTF-8) fails without creating users or files.
    let unit_content = systemd_unit_content(config_path)?;
    // Device steps (idempotent)
    ensure_greggd_user().map_err(|e| InstallError::Io {
        path: PathBuf::from("greggd system user/group"),
        source: e,
    })?;
    // Ensure the selected config dir and config exist. Using `config_path`
    // (not the hardcoded standard path) is what makes an explicit
    // `--config /custom.toml` install register the file the daemon will read.
    ensure_config_preserved(config_path).map_err(|e| InstallError::Io {
        path: config_path.to_path_buf(),
        source: e,
    })?;
    set_config_ownership().map_err(|e| InstallError::Io {
        path: standard_systemd_config_dir(),
        source: e,
    })?;
    // Older installs left the system config 0600, which breaks
    // unprivileged `croncheck`/`status`/`configprint` with EACCES.
    // Normalize to 0644/0755 after chown (chown preserves mode).
    repair_system_config_permissions(config_path).map_err(|e| InstallError::Io {
        path: config_path.to_path_buf(),
        source: e,
    })?;
    // Write unit atomically.
    let unit_path = standard_systemd_unit_path();
    write_atomic_text(&unit_path, &unit_content).map_err(|e| {
        if e.kind() == io::ErrorKind::PermissionDenied {
            InstallError::Permission {
                message: format!(
                    "permission denied writing {}: rerun as root: {}",
                    unit_path.display(),
                    elevated_command(exe, StartupMethodArg::Systemd, config_path, explicit)
                ),
            }
        } else {
            InstallError::Io {
                path: unit_path.clone(),
                source: e,
            }
        }
    })?;
    // Ensure permissions 644
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&unit_path, fs::Permissions::from_mode(0o644));
    }
    // daemon-reload, enable, start/restart
    let daemon_reload = ["daemon-reload"];
    run_systemctl(&daemon_reload)
        .map_err(|e| systemd_manager_error(exe, config_path, explicit, &daemon_reload, e))?;
    let enable = ["enable", "greggd"];
    run_systemctl(&enable)
        .map_err(|e| systemd_manager_error(exe, config_path, explicit, &enable, e))?;
    // Decide start vs restart: if active, restart; else start.
    if systemd_is_active() {
        let restart = ["restart", "greggd"];
        run_systemctl(&restart)
            .map_err(|e| systemd_manager_error(exe, config_path, explicit, &restart, e))?;
    } else {
        // Try start; if it fails because already running, try restart.
        if let Err(e) = run_systemctl(&["start", "greggd"]) {
            eprintln!("systemctl start failed ({e}), trying restart...");
            let restart = ["restart", "greggd"];
            run_systemctl(&restart)
                .map_err(|e2| systemd_manager_error(exe, config_path, explicit, &restart, e2))?;
        }
    }
    println!("greggd systemd service installed: {}", unit_path.display());
    println!("config: {}", config_path.display());
    println!("status: systemctl status greggd");
    println!("logs:   journalctl -u greggd -f");
    Ok(())
}
pub(crate) fn restart_systemd(
    exe: &Path,
    config_path: &Path,
    explicit: bool,
) -> Result<(), InstallError> {
    if !systemd_unit_exists() {
        return Err(InstallError::Other(format!(
            "systemd unit not installed: run `{}`",
            elevated_command(exe, StartupMethodArg::Systemd, config_path, explicit)
        )));
    }
    match run_systemctl(&["restart", "greggd"]) {
        Ok(()) => {
            println!("greggd restarted via systemd");
            Ok(())
        }
        Err(e)
            if e.kind() == io::ErrorKind::PermissionDenied
                || manager_error_is_permission(&e.to_string()) =>
        {
            Err(InstallError::Permission {
                message: format!(
                    "permission denied: rerun as root: {}",
                    gregg_update::elevated_rerun_command(
                        exe,
                        "restart",
                        config_flag_required(config_path, explicit).then_some(config_path)
                    )
                ),
            })
        }
        Err(e) => Err(InstallError::Io {
            path: PathBuf::from("systemctl restart greggd"),
            source: e,
        }),
    }
}
// ── systemd uninstall ──────────────────────────────────────────────────────

/// One teardown step of the canonical Gregg systemd uninstall, in
/// execution order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemdUninstallStep {
    /// `systemctl stop greggd`.
    Stop,
    /// `systemctl disable greggd`.
    Disable,
    /// Remove the canonical unit file.
    RemoveUnit,
    /// `systemctl daemon-reload`.
    DaemonReload,
}

/// Pure helper: ordered systemd teardown steps for injected discovery.
///
/// `unit_exists` mirrors the canonical unit path; `active` mirrors the
/// manager's `greggd` state. Missing/stopped/disabled state yields no
/// steps (idempotent success, not an error). Only the canonical Gregg
/// unit/service identity is ever addressed.
#[must_use]
pub fn systemd_uninstall_steps(unit_exists: bool, active: bool) -> Vec<SystemdUninstallStep> {
    use SystemdUninstallStep::{DaemonReload, Disable, RemoveUnit, Stop};
    if !unit_exists && !active {
        return Vec::new();
    }
    let mut steps = Vec::with_capacity(4);
    if active {
        steps.push(Stop);
    }
    steps.push(Disable);
    if unit_exists {
        steps.push(RemoveUnit);
        steps.push(DaemonReload);
    }
    steps
}

/// Remove Gregg systemd integration: stop/disable only `greggd`, remove
/// the canonical unit, reload systemd.
///
/// Missing/stopped/disabled state is idempotent success. Genuine manager
/// failures and permission denials surface with the exact elevated
/// rerun hint (quoting the executable, selected config, and `--purge`). The
/// `greggd` system account is intentionally left in place.
pub fn uninstall_systemd(
    exe: &Path,
    config_path: &Path,
    explicit: bool,
    purge: bool,
) -> Result<(), InstallError> {
    let unit_path = standard_systemd_unit_path();
    let (ownership, active, _) = systemd_artifact_ownership(exe);
    if !ownership.is_owned() {
        return Ok(());
    }
    let unit_exists = unit_path.exists();
    let steps = systemd_uninstall_steps(unit_exists, active);
    if steps.is_empty() {
        return Ok(());
    }
    for step in steps {
        match step {
            SystemdUninstallStep::Stop => {
                let args = ["stop", "greggd"];
                run_systemctl(&args).map_err(|e| {
                    systemd_manager_error_for(exe, config_path, explicit, purge, &args, e)
                })?;
            }
            SystemdUninstallStep::Disable => {
                let args = ["disable", "greggd"];
                run_systemctl(&args).map_err(|e| {
                    systemd_manager_error_for(exe, config_path, explicit, purge, &args, e)
                })?;
            }
            SystemdUninstallStep::RemoveUnit => {
                match fs::remove_file(&unit_path) {
                    Ok(()) => {}
                    // Raced with another uninstall; removal is the goal.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        return Err(InstallError::Permission {
                            // Quoted for the same reason as `elevated_command`:
                            // this is a command the operator copies verbatim.
                            message: format!(
                                "permission denied removing {}: rerun as root: {}",
                                unit_path.display(),
                                systemd_uninstall_hint(exe, config_path, explicit, purge)
                            ),
                        });
                    }
                    Err(e) => {
                        return Err(InstallError::Io {
                            path: unit_path.clone(),
                            source: e,
                        });
                    }
                }
            }
            SystemdUninstallStep::DaemonReload => {
                let args = ["daemon-reload"];
                run_systemctl(&args).map_err(|e| {
                    systemd_manager_error_for(exe, config_path, explicit, purge, &args, e)
                })?;
            }
        }
    }
    println!("greggd systemd integration removed");
    Ok(())
}

fn systemd_uninstall_hint(exe: &Path, config_path: &Path, explicit: bool, purge: bool) -> String {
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

/// `systemd_manager_error` variant whose elevated hint names `uninstall`
/// instead of `startup install`.
fn systemd_manager_error_for(
    exe: &Path,
    config_path: &Path,
    explicit: bool,
    purge: bool,
    args: &[&str],
    error: io::Error,
) -> InstallError {
    if error.kind() == io::ErrorKind::PermissionDenied
        || manager_error_is_permission(&error.to_string())
    {
        InstallError::Permission {
            message: format!(
                "systemctl {} was denied; rerun as root: {}",
                args.join(" "),
                systemd_uninstall_hint(exe, config_path, explicit, purge)
            ),
        }
    } else {
        InstallError::Io {
            path: PathBuf::from(format!("systemctl {}", args.join(" "))),
            source: error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::startup::method::standard_systemd_config;

    #[test]
    fn systemd_unit_content_contains_hardening() {
        let content = systemd_unit_content(&standard_systemd_config()).unwrap();
        assert!(content.contains("ExecStart=/usr/local/bin/greggd"));
        assert!(content.contains("NoNewPrivileges"));
        assert!(content.contains("ProtectSystem"));
        assert!(content.contains("[Service]"));
        assert!(content.contains("[Unit]"));
        assert!(content.contains("ProtectHome=true"));
        assert!(content.contains("PrivateTmp=true"));
        assert!(content.contains("ReadWritePaths=/etc/gregg"));
    }
    #[test]
    fn systemd_unit_renders_the_selected_config_path() {
        let content = systemd_unit_content(Path::new("/srv/gregg/custom.toml")).unwrap();
        assert!(
            content.contains("ExecStart=/usr/local/bin/greggd run --config /srv/gregg/custom.toml")
        );
        assert!(!content.contains("/etc/gregg/greggd.toml"));
        // The default spelling must still be what the packaged unit has.
        assert!(systemd_unit_content(&standard_systemd_config())
            .unwrap()
            .contains("ExecStart=/usr/local/bin/greggd run --config /etc/gregg/greggd.toml"));
    }

    #[test]
    fn systemd_unit_derives_hardening_from_config_path() {
        let custom = systemd_unit_content(Path::new("/srv/gregg/custom.toml")).unwrap();
        assert!(
            custom.contains("ReadWritePaths=/srv/gregg /tmp"),
            "{custom}"
        );
        assert!(!custom.contains("ReadWritePaths=/etc/gregg"), "{custom}");
        assert!(custom.contains("PrivateTmp=false"), "{custom}");
        assert!(custom.contains("ProtectHome=true"), "{custom}");

        let home = systemd_unit_content(Path::new("/home/alice/greggd.toml")).unwrap();
        assert!(home.contains("ReadWritePaths=/home/alice /tmp"), "{home}");
        assert!(home.contains("ProtectHome=false"), "{home}");
        assert!(!home.contains("ProtectHome=true"), "{home}");
        assert!(home.contains("PrivateTmp=false"), "{home}");

        let root_home = systemd_unit_content(Path::new("/root/.gregg/greggd.toml")).unwrap();
        assert!(root_home.contains("ProtectHome=false"), "{root_home}");
        assert!(
            root_home.contains("ReadWritePaths=/root/.gregg /tmp"),
            "{root_home}"
        );

        let spaced = systemd_unit_content(Path::new("/srv/my gregg/custom.toml")).unwrap();
        assert!(
            spaced.contains("ReadWritePaths=\"/srv/my gregg\" /tmp"),
            "{spaced}"
        );

        // A config directly under /tmp needs only that directory, not a
        // duplicate entry.
        let under_tmp = systemd_unit_content(Path::new("/tmp/greggd.toml")).unwrap();
        assert!(under_tmp.contains("ReadWritePaths=/tmp\n"), "{under_tmp}");
        assert!(
            under_tmp.contains("PrivateTmp=false"),
            "a config under /tmp must not be hidden by a private tmpfs: {under_tmp}"
        );

        // A custom file in the standard config directory keeps the standard
        // hardening (only ExecStart changes).
        let standard_dir_custom =
            systemd_unit_content(Path::new("/etc/gregg/custom.toml")).unwrap();
        assert!(
            standard_dir_custom.contains("ReadWritePaths=/etc/gregg"),
            "{standard_dir_custom}"
        );
        assert!(
            standard_dir_custom.contains("ProtectHome=true"),
            "{standard_dir_custom}"
        );
        assert!(
            standard_dir_custom.contains("PrivateTmp=true"),
            "{standard_dir_custom}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn systemd_unit_hardens_resolved_directory_when_default_config_is_symlinked() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!(
            "greggd-systemd-symlink-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        let etc = root.join("etc");
        let real_dir = root.join("srv").join("gregg");
        fs::create_dir_all(&etc).expect("create etc");
        fs::create_dir_all(&real_dir).expect("create real dir");
        let target = real_dir.join("greggd.toml");
        fs::write(&target, "name = \"greggd\"\n").expect("write target config");
        let standard_config = etc.join("greggd.toml");
        symlink(&target, &standard_config).expect("symlink default config");

        let canonical_real = fs::canonicalize(&real_dir).expect("canonicalize real dir");
        let rendered_dir = systemd_quote_path(canonical_real.to_str().expect("UTF-8 temp path"));
        let content =
            systemd_unit_content_for_standard_dir(&standard_config, &etc).expect("renders unit");
        assert!(
            content.contains(&format!("ReadWritePaths={rendered_dir} /tmp")),
            "symlinked default config must expose the real socket directory: {content}"
        );
        assert!(content.contains("PrivateTmp=false"), "{content}");
        assert!(content.contains("ProtectHome=true"), "{content}");
        assert!(
            content.contains(&format!(
                "ExecStart=/usr/local/bin/greggd run --config {}",
                systemd_quote_path(standard_config.to_str().expect("UTF-8 temp path"))
            )),
            "ExecStart keeps the selected config path: {content}"
        );

        // A missing file under a symlinked directory still resolves its parent.
        let link_dir = root.join("etc-link");
        symlink(&real_dir, &link_dir).expect("symlink config directory");
        let missing = link_dir.join("future.toml");
        let content = systemd_unit_content_for_standard_dir(&missing, &etc).expect("renders unit");
        assert!(
            content.contains(&format!("ReadWritePaths={rendered_dir} /tmp")),
            "missing config under a symlinked directory must resolve the real parent: {content}"
        );
        assert!(content.contains("PrivateTmp=false"), "{content}");

        // A normal config directly in the standard directory stays packaged.
        let normal = etc.join("normal.toml");
        fs::write(&normal, "name = \"greggd\"\n").expect("write normal config");
        let content = systemd_unit_content_for_standard_dir(&normal, &etc).expect("renders unit");
        assert!(content.contains("ReadWritePaths=/etc/gregg"), "{content}");
        assert!(content.contains("PrivateTmp=true"), "{content}");
        assert!(content.contains("ProtectHome=true"), "{content}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn embedded_systemd_unit_matches_packaging_file_when_present() {
        let packaging =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/systemd/greggd.service");
        if let Ok(file) = std::fs::read_to_string(&packaging) {
            let mut file_norm = file.replace("\r\n", "\n");
            if !file_norm.ends_with('\n') {
                file_norm.push('\n');
            }
            assert_eq!(
                systemd_unit_content(&standard_systemd_config()).unwrap(),
                file_norm,
                "embedded systemd unit must stay synchronized with packaging/systemd/greggd.service"
            );
        }
    }

    #[test]
    fn systemd_uninstall_orders_stop_disable_remove_reload() {
        use SystemdUninstallStep::{DaemonReload, Disable, RemoveUnit, Stop};
        assert_eq!(
            systemd_uninstall_steps(true, true),
            vec![Stop, Disable, RemoveUnit, DaemonReload]
        );
    }

    #[test]
    fn systemd_uninstall_skips_stop_when_inactive() {
        use SystemdUninstallStep::{DaemonReload, Disable, RemoveUnit};
        assert_eq!(
            systemd_uninstall_steps(true, false),
            vec![Disable, RemoveUnit, DaemonReload]
        );
    }

    #[test]
    fn systemd_uninstall_missing_state_is_idempotent_noop() {
        assert_eq!(
            systemd_uninstall_steps(false, false),
            [] as [super::SystemdUninstallStep; 0]
        );
    }

    #[test]
    fn systemd_uninstall_active_without_unit_still_stops_and_disables() {
        use SystemdUninstallStep::{Disable, Stop};
        // A manager-reported active service without the canonical file
        // still gets stop/disable; there is nothing to remove or reload.
        assert_eq!(systemd_uninstall_steps(false, true), vec![Stop, Disable]);
    }

    #[test]
    fn permission_hint_quotes_the_executable() {
        let error = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        let err = systemd_manager_error_for(
            Path::new("/opt/My Tools/it's greggd"),
            &crate::config::Config::default_path(),
            false,
            false,
            &["stop", "greggd"],
            error,
        );
        match err {
            InstallError::Permission { message } => assert_eq!(
                message,
                if cfg!(windows) {
                    r"systemctl stop greggd was denied; rerun as root: run from an Administrator terminal/PowerShell: & '/opt/My Tools/it''s greggd' uninstall"
                } else {
                    "systemctl stop greggd was denied; rerun as root: sudo '/opt/My Tools/it'\\''s greggd' uninstall"
                }
            ),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn permission_hints_preserve_selected_config_and_purge() {
        let denied = || io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        let exe = Path::new("/opt/My Tools/it's greggd");
        let cfg = Path::new("/opt/My Tools/custom config.toml");
        let err = systemd_manager_error_for(exe, cfg, true, true, &["stop", "greggd"], denied());
        match err {
            InstallError::Permission { message } => assert_eq!(
                message,
                if cfg!(windows) {
                    r"systemctl stop greggd was denied; rerun as root: run from an Administrator terminal/PowerShell: & '/opt/My Tools/it''s greggd' --config '/opt/My Tools/custom config.toml' uninstall --purge"
                } else {
                    "systemctl stop greggd was denied; rerun as root: sudo '/opt/My Tools/it'\\''s greggd' --config '/opt/My Tools/custom config.toml' uninstall --purge"
                }
            ),
            other => panic!("unexpected error: {other:?}"),
        }
        let err = systemd_manager_error(exe, cfg, true, &["daemon-reload"], denied());
        match err {
            InstallError::Permission { message } => assert_eq!(
                message,
                "systemctl daemon-reload was denied; rerun as root: sudo '/opt/My Tools/it'\\''s greggd' startup install --method systemd --config '/opt/My Tools/custom config.toml'"
            ),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn etc_group_parser_matches_only_the_greggd_group_entry() {
        assert!(etc_group_has_greggd("root:x:0:\ngreggd:x:999:\n"));
        assert!(!etc_group_has_greggd("root:x:0:\ngreggdx:x:999:\n"));
        assert!(!etc_group_has_greggd("root:x:0:\n"));
        assert!(!etc_group_has_greggd(""));
    }

    #[test]
    fn systemd_unit_runs_with_the_greggd_group() {
        let content = systemd_unit_content(&standard_systemd_config()).unwrap();
        assert!(content.contains("User=greggd"));
        assert!(content.contains("Group=greggd"));
    }

    #[test]
    fn parses_canonical_exec_start_and_config() {
        let parsed = parse_exec_start_target(
            "ExecStart=/usr/local/bin/greggd run --config /etc/gregg/greggd.toml\n",
        )
        .unwrap();
        assert_eq!(parsed.0, PathBuf::from("/usr/local/bin/greggd"));
        assert_eq!(parsed.1, Some(PathBuf::from("/etc/gregg/greggd.toml")));
    }

    #[test]
    fn parses_systemctl_exec_start_shape() {
        let parsed = parse_exec_start_target(
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config /etc/gregg/greggd.toml ; }",
        )
        .unwrap();
        assert_eq!(parsed.0, PathBuf::from("/usr/local/bin/greggd"));
    }

    #[test]
    fn malformed_exec_start_is_not_owned() {
        assert!(parse_exec_start_target("ExecStart=\n").is_none());
        assert!(parse_exec_start_target("ExecStart=not a command =").is_none());
    }

    #[test]
    fn dangling_or_empty_config_argument_is_unknown_not_default() {
        let absent = parse_exec_start_target("ExecStart=/usr/local/bin/greggd run\n").unwrap();
        assert_eq!(absent.1, None, "no --config token is the default form");
        assert!(
            parse_exec_start_target("ExecStart=/usr/local/bin/greggd run --config").is_none(),
            "trailing --config must be Unknown/None, not default"
        );
        assert!(
            parse_exec_start_target("ExecStart=/usr/local/bin/greggd run --config \"\"").is_none(),
            "empty --config value must be Unknown/None, not default"
        );
        assert!(
            parse_exec_start_target(
                "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config ; }"
            )
            .is_none(),
            "dangling --config in systemctl show must be Unknown/None"
        );
        assert!(
            parse_exec_start_target(
                "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config \"\" ; }"
            )
            .is_none(),
            "empty --config in systemctl show must be Unknown/None"
        );
        let show_absent = parse_exec_start_target(
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run ; }",
        )
        .unwrap();
        assert_eq!(show_absent.1, None);
    }

    #[cfg(unix)]
    #[test]
    fn systemd_unit_rejects_non_utf8_config_path() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let path =
            std::path::PathBuf::from(OsString::from_vec(b"/srv/gregg/\xffcustom.toml".to_vec()));
        let error = systemd_unit_content(&path).expect_err("non-UTF-8 must fail");
        let message = error.to_string();
        assert!(matches!(error, InstallError::InvalidConfigPath { .. }));
        assert!(message.contains("UTF-8"), "{message}");
    }

    #[test]
    fn systemd_quoting_round_trips_special_paths_through_the_unit() {
        for raw in [
            "/srv/My Configs/greggd.toml",
            "/srv/od\"d/greggd.toml",
            "/srv/it's/greggd.toml",
            "/srv/back\\slash/greggd.toml",
            "/srv/100%/greggd.toml",
            "/srv/$HOME/greggd.toml",
            "/srv/a;b/greggd.toml",
            "/srv/line\nbreak/greggd.toml",
            "/srv/tab\there/greggd.toml",
            "/srv/ctrl\u{1}char/greggd.toml",
        ] {
            let path = PathBuf::from(raw);
            let content = systemd_unit_content(&path).unwrap();
            let (target, config) = parse_exec_start_target(&content)
                .unwrap_or_else(|| panic!("rendered unit must parse for {raw:?}: {content}"));
            assert_eq!(target, PathBuf::from("/usr/local/bin/greggd"));
            assert_eq!(
                config.as_deref(),
                Some(path.as_path()),
                "config round-trips for {raw:?}"
            );
        }
        let quoted = systemd_unit_content(Path::new("/srv/100%/greggd.toml")).unwrap();
        assert!(
            quoted.contains("%%"),
            "literal percent is doubled: {quoted}"
        );
        let quoted = systemd_unit_content(Path::new("/srv/$HOME/greggd.toml")).unwrap();
        assert!(quoted.contains("$$"), "literal dollar is doubled: {quoted}");
        let quoted = systemd_unit_content(Path::new("/srv/ctrl\u{1}char/greggd.toml")).unwrap();
        assert!(
            quoted.contains("\\x01"),
            "control char uses a C escape: {quoted}"
        );
    }

    #[test]
    fn exec_start_tokenizer_decodes_systemd_quotes_and_c_escapes() {
        let cases = [
            (
                "/usr/local/bin/greggd run --config \"/srv/my config.toml\"",
                PathBuf::from("/srv/my config.toml"),
            ),
            (
                "'/usr/local/bin/greggd' run --config '/srv/single config.toml'",
                PathBuf::from("/srv/single config.toml"),
            ),
            (
                "/usr/local/bin/greggd run --config /srv/my\\sconfig.toml",
                PathBuf::from("/srv/my config.toml"),
            ),
            (
                "/usr/local/bin/greggd run --config /srv/\\x6dy.toml",
                PathBuf::from("/srv/my.toml"),
            ),
            (
                "/usr/local/bin/greggd run --config /srv/\\155y.toml",
                PathBuf::from("/srv/my.toml"),
            ),
            (
                "/usr/local/bin/greggd run --config /srv/\\u006dy.toml",
                PathBuf::from("/srv/my.toml"),
            ),
            (
                "/usr/local/bin/greggd run --config /srv/\\U0000006dy.toml",
                PathBuf::from("/srv/my.toml"),
            ),
            (
                r#"/usr/local/bin/greggd run --config "/srv/a\"b.toml""#,
                PathBuf::from("/srv/a\"b.toml"),
            ),
            (
                "/usr/local/bin/greggd run --config '/srv/a\\b.toml'",
                PathBuf::from("/srv/a\\b.toml"),
            ),
            (
                "-/usr/local/bin/greggd run --config /etc/gregg/greggd.toml",
                PathBuf::from("/etc/gregg/greggd.toml"),
            ),
        ];
        for (line, expected_config) in cases {
            let text = format!("ExecStart={line}\n");
            let (target, config) =
                parse_exec_start_target(&text).unwrap_or_else(|| panic!("must parse: {line}"));
            assert_eq!(target, PathBuf::from("/usr/local/bin/greggd"));
            assert_eq!(config, Some(expected_config), "config for {line}");
        }
    }

    #[test]
    fn exec_start_tokenizer_rejects_malformed_input() {
        for text in [
            "ExecStart=\n",
            "ExecStart=\"/usr/local/bin/greggd run --config /x\n",
            "ExecStart='/usr/local/bin/greggd run --config /x\n",
            "ExecStart=/usr/local/bin/greggd run --config /srv/\\q.toml\n",
            "ExecStart=/usr/local/bin/greggd run --config /srv/trailing\\\n",
            "ExecStart=/usr/local/bin/greggd=bad run --config /x\n",
            "ExecStart=/usr/local/bin/greggd run --config /srv/\\xZZ.toml\n",
            "ExecStart=/usr/local/bin/greggd run --config /srv/\\u12.toml\n",
        ] {
            assert!(
                parse_exec_start_target(text).is_none(),
                "must reject malformed input: {text:?}"
            );
        }
    }

    #[test]
    fn structured_show_output_honors_quotes_escapes_and_spaces() {
        let parsed = parse_exec_start_target(
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config \"/srv/my config.toml\" ; ignore_errors=no ; status=0 }",
        )
        .expect("quoted argv parses");
        assert_eq!(parsed.0, PathBuf::from("/usr/local/bin/greggd"));
        assert_eq!(parsed.1, Some(PathBuf::from("/srv/my config.toml")));

        let parsed = parse_exec_start_target(
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config /srv/my\\x20config.toml ; }",
        )
        .expect("escaped argv parses");
        assert_eq!(parsed.1, Some(PathBuf::from("/srv/my config.toml")));

        let parsed = parse_exec_start_target(
            "{ path=\"/srv/my greggd\" ; argv[]=\"/srv/my greggd\" run --config /etc/gregg/greggd.toml ; }",
        )
        .expect("quoted show path parses");
        assert_eq!(parsed.0, PathBuf::from("/srv/my greggd"));
        assert_eq!(parsed.1, Some(PathBuf::from("/etc/gregg/greggd.toml")));

        let parsed = parse_exec_start_target(
            "{ path=/srv/my greggd ; argv[]=/srv/my greggd run --config /etc/gregg/greggd.toml ; }",
        )
        .expect("unquoted show path with spaces parses");
        assert_eq!(parsed.0, PathBuf::from("/srv/my greggd"));

        let parsed = parse_exec_start_target(
            "{ argv[]=/usr/local/bin/greggd run --config /etc/gregg/greggd.toml ; }",
        )
        .expect("argv fallback parses");
        assert_eq!(parsed.0, PathBuf::from("/usr/local/bin/greggd"));
        assert_eq!(parsed.1, Some(PathBuf::from("/etc/gregg/greggd.toml")));

        let parsed = parse_exec_start_target(
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config /srv/100%%/greggd.toml ; }",
        )
        .expect("show output parses");
        assert_eq!(
            parsed.1,
            Some(PathBuf::from("/srv/100%%/greggd.toml")),
            "already-expanded show output must not apply unit specifier decoding"
        );
    }

    #[test]
    fn structured_show_output_rejects_trailing_garbage_and_malformed_fields() {
        for text in [
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config /x ; } trailing",
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config /x ; ",
            "{ path=/usr/local/bin/greggd ; garbage ; }",
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config \"/unterminated ; }",
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config /srv/\\q ; }",
            "{ path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd run --config /x ; nested={ ; }",
            "{ path=/usr/local/bin/greggd ; path=/usr/local/bin/greggd ; argv[]=/usr/local/bin/greggd ; }",
        ] {
            assert!(
                parse_exec_start_target(text).is_none(),
                "must reject malformed show output: {text}"
            );
        }
    }
}
