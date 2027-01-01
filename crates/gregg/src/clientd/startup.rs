//! User-scoped startup registration for per-config client daemons. Artifacts
//! encode config identity and are mutated only when ownership can be parsed.
//! Rules and supported managers are in `architecture/gregg-client.md`.

use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The manager a client daemon's startup registration uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupMethod {
    /// A `systemctl --user` unit. User scope only; no system unit, no root.
    SystemdUser,
    /// A `~/Library/LaunchAgents` agent, not `/Library/LaunchDaemons`.
    LaunchdUser,
    /// A current-user Startup-folder entry.
    ///
    /// Chosen over Task Scheduler deliberately: it needs no extra Windows API
    /// surface, no admin, and no service account, and its ownership is provable
    /// by parsing a file we wrote. Task Scheduler would need registry or COM
    /// bindings, and its ownership story ("is this task ours?") is weaker for a
    /// `cmd.exe` line.
    WindowsStartupFolder,
    /// A managed user crontab watchdog, used only when user systemd is absent.
    Cron,
}

impl fmt::Display for StartupMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::SystemdUser => "systemd-user",
            Self::LaunchdUser => "launchd-user",
            Self::WindowsStartupFolder => "windows-startup-folder",
            Self::Cron => "user-cron",
        };
        f.write_str(text)
    }
}

/// Whether a discovered manager artifact is Gregg's to remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactOwnership {
    /// The artifact names this exact executable and config.
    Owned,
    /// The artifact exists and is parseable, but names something else.
    Foreign,
    /// The artifact exists and could not be parsed, so it is not provably ours.
    ///
    /// Treated exactly like [`Self::Foreign`] everywhere. "I could not read it"
    /// is not a licence to delete it.
    Unknown,
    /// Nothing is there.
    Absent,
}

/// What a startup registration should run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupTarget {
    /// The exact executable to run.
    pub executable: PathBuf,
    /// The config it must serve. Always passed explicitly, so a manager restart
    /// can never pick up a different default than the one registered.
    pub config: PathBuf,
    /// The config identity digest, used in every artifact name.
    pub identity: String,
}

impl StartupTarget {
    /// Build a target for one config.
    #[must_use]
    pub fn new(executable: &Path, config: &Path, identity: &str) -> Self {
        Self {
            executable: executable.to_path_buf(),
            config: config.to_path_buf(),
            identity: identity.to_owned(),
        }
    }

    /// The manager-native name for this config, e.g.
    /// `gregg-client-1a2b3c4d5e6f7081.service`.
    #[must_use]
    pub fn artifact_name(&self, suffix: &str) -> String {
        format!("gregg-client-{}{suffix}", self.identity)
    }
}

/// Why a startup registration could not be performed.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    /// The chosen manager is not available on this host.
    #[error("user startup is not available here ({0})")]
    Unavailable(&'static str),
    /// The manager command failed.
    #[error("`{command}` failed: {message}")]
    Manager {
        /// The command that was run.
        command: String,
        /// What it reported.
        message: String,
    },
    /// A filesystem step failed.
    #[error("failed to write {path}: {source}")]
    Io {
        /// The path being written.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A manager binary is not on this host.
    #[error("{0} is not installed on this system")]
    MissingManager(&'static str),
    /// A target path cannot be represented losslessly by the chosen manager.
    #[error("cannot register {method} startup: {reason}")]
    UnrepresentablePath {
        /// The startup method whose artifact would carry the path.
        method: StartupMethod,
        /// Why the executable or config path cannot be represented.
        reason: String,
    },
}

/// How many manager invocations may block.
const MANAGER_TIMEOUT: Duration = Duration::from_secs(20);

// ── Pure selection ───────────────────────────────────────────────────────

/// Pick a startup method for a host.
///
/// `user_systemd` is the caller's already-probed answer to "is `systemctl
/// --user` usable here", injected so the decision is testable without touching
/// the real system.
#[must_use]
pub fn method_for(os: &str, user_systemd: bool) -> StartupMethod {
    match os {
        "windows" => StartupMethod::WindowsStartupFolder,
        "macos" | "darwin" => StartupMethod::LaunchdUser,
        // Linux without user systemd still needs *something*, and a managed
        // user crontab is the one watchdog that never needs root. It is bounded
        // and greggd-independent, which is the point.
        "linux" | "freebsd" | "openbsd" | "netbsd" => {
            if user_systemd {
                StartupMethod::SystemdUser
            } else {
                StartupMethod::Cron
            }
        }
        _ => StartupMethod::Cron,
    }
}

/// Every startup method that can hold a registration for this config on a
/// host, in inspection order.
///
/// `method_for` chooses what a fresh install writes, but a config may have
/// been registered earlier in a session where that choice was different (user
/// systemd available then, absent now, or the reverse). Status and removal
/// therefore inspect every OS-appropriate method instead of only the current
/// preference, so a stale registration is still found and owned entries are
/// still removed.
#[must_use]
pub fn candidate_methods(os: &str) -> &'static [StartupMethod] {
    match os {
        "windows" => &[StartupMethod::WindowsStartupFolder],
        "macos" | "darwin" => &[StartupMethod::LaunchdUser],
        "linux" | "freebsd" | "openbsd" | "netbsd" => {
            &[StartupMethod::SystemdUser, StartupMethod::Cron]
        }
        _ => &[StartupMethod::Cron],
    }
}

// ── Linux: systemd user unit ─────────────────────────────────────────────

/// The user-scoped unit path for an explicit config home. Never under `/etc`.
#[must_use]
fn systemd_user_unit_path_in(config_home: &Path, target: &StartupTarget) -> PathBuf {
    let mut base = config_home.to_path_buf();
    base.push("systemd");
    base.push("user");
    base.push(target.artifact_name(".service"));
    base
}

/// The user-scoped unit path. Never under `/etc`.
#[must_use]
pub fn systemd_user_unit_path(target: &StartupTarget) -> PathBuf {
    systemd_user_unit_path_in(&user_config_home(), target)
}

/// Render a user unit for the client daemon.
#[must_use]
pub fn render_systemd_user_unit(target: &StartupTarget) -> String {
    let exec = format!(
        "{} --config {} daemon run",
        quote_systemd(&target.executable.to_string_lossy()),
        quote_systemd(&target.config.to_string_lossy()),
    );
    // `[Install] WantedBy=default.target` is the user-session equivalent of a
    // system `multi-user.target`: it starts at graphical/login session start
    // without any root involvement.
    format!(
        "[Unit]\n\
         Description=Gregg client daemon ({identity})\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec}\n\
         # Restarts on failure; the daemon is a long-lived background observer.\n\
         Restart=always\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        identity = target.identity,
    )
}

/// Escape one value for a systemd unit line.
///
/// systemd expands `%` specifiers and `$` variables after unquoting, doubles
/// literal percent/dollar signs, and decodes C escapes (including hex, octal,
/// and Unicode forms) in quoted and unquoted words. A path containing a
/// newline, tab, or other control character therefore has to be written as one
/// escaped token rather than raw bytes that would split the directive line.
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

/// Quote one argument for a systemd `ExecStart` line.
///
/// systemd's own escaping is not shell quoting, so a path with a space must be
/// double-quoted and a literal backslash, quote, specifier, or control byte
/// escaped — the reverse of what a shell would do.
#[must_use]
pub fn quote_systemd(value: &str) -> String {
    format!("\"{}\"", systemd_escape_value(value))
}

/// Parse an `ExecStart=` line into the executable and its `--config` value.
///
/// The whole line is decoded with systemd's quoting/C-escape rules and literal
/// `%%`/`$$` escapes. Anything ambiguous or malformed returns `None` so a
/// hand-edited unit is preserved rather than claimed.
fn systemd_exec_words(text: &str) -> Option<Vec<String>> {
    let value = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("ExecStart="))?
        .trim();
    let words = tokenize_systemd_words(value)?;
    let tokens: Vec<String> = words
        .iter()
        .map(|word| decode_unit_specifiers(word))
        .collect();
    if tokens.first().is_none_or(String::is_empty) {
        return None;
    }
    Some(tokens)
}

#[must_use]
pub fn parse_systemd_exec_start(text: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    let tokens = systemd_exec_words(text)?;
    let executable = tokens.first()?;
    let config = tokens
        .windows(2)
        .find(|pair| pair[0] == "--config")
        .and_then(|pair| pair.get(1))
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    Some((PathBuf::from(executable.as_str()), config))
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

/// Decide whether a unit file is Gregg's.
#[must_use]
pub fn systemd_unit_ownership(text: &str, executable: &Path, config: &Path) -> ArtifactOwnership {
    let Some(tokens) = systemd_exec_words(text) else {
        return ArtifactOwnership::Unknown;
    };
    // Ownership requires exactly the rendered argument shape: `--config <path>`
    // in its position, `daemon run` in theirs, and no unexpected trailing args.
    let rendered_shape = tokens.len() == 5
        && tokens[1] == "--config"
        && !tokens[2].is_empty()
        && tokens[3] == "daemon"
        && tokens[4] == "run";
    if !rendered_shape {
        return ArtifactOwnership::Foreign;
    }
    if Path::new(&tokens[0]) == executable && Path::new(&tokens[2]) == config {
        ArtifactOwnership::Owned
    } else {
        ArtifactOwnership::Foreign
    }
}

// ── Linux fallback: managed user crontab ─────────────────────────────────

/// The exact marker line that identifies this config's managed cron block.
#[must_use]
pub fn cron_marker(identity: &str) -> String {
    format!("# gregg-client-daemon {identity}")
}

fn is_gregg_cron_marker(line: &str) -> bool {
    line.trim_end()
        .strip_prefix("# gregg-client-daemon ")
        .is_some_and(|identity| !identity.is_empty() && !identity.chars().any(char::is_whitespace))
}

/// Split one cron command line into POSIX shell words.
///
/// Single quotes are literal (including the renderer's `'\''` embedded-quote
/// spelling), double quotes honor backslash escapes, and a trailing backslash
/// or unterminated quote is rejected rather than guessed.
fn split_shell_words(input: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = input.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character.is_whitespace() {
            if started {
                words.push(std::mem::take(&mut current));
                started = false;
            }
            index += 1;
            continue;
        }
        started = true;
        match character {
            '\'' => {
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
                            let escaped = *chars.get(index)?;
                            match escaped {
                                '"' | '\\' | '$' | '`' => {
                                    current.push(escaped);
                                    index += 1;
                                }
                                '\n' => index += 1,
                                other => {
                                    current.push('\\');
                                    current.push(other);
                                    index += 1;
                                }
                            }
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
            }
            '\\' => {
                index += 1;
                let escaped = *chars.get(index)?;
                if escaped != '\n' {
                    current.push(escaped);
                }
                index += 1;
            }
            other => {
                current.push(other);
                index += 1;
            }
        }
    }
    if started {
        words.push(current);
    }
    Some(words)
}

/// Parse the strict managed `@reboot <exe> --config <config> daemon run` shape
/// (with or without the full `>> /dev/null 2>&1` redirect the renderer
/// emits). Anything else is not our command line.
fn parse_managed_cron_command(line: &str) -> Option<(PathBuf, PathBuf)> {
    let command = line.trim_end().strip_prefix("@reboot ")?;
    let words = split_shell_words(command)?;
    let redirect =
        words.len() == 8 && words[5] == ">>" && words[6] == "/dev/null" && words[7] == "2>&1";
    if words.len() != 5 && !redirect {
        return None;
    }
    if words[1] != "--config" || words[3] != "daemon" || words[4] != "run" {
        return None;
    }
    if words[0].is_empty() || words[2].is_empty() {
        return None;
    }
    Some((PathBuf::from(&words[0]), PathBuf::from(&words[2])))
}

/// Whether a line is a managed command for this exact target (decoded shell
/// words compared with path equivalence).
fn cron_command_matches_target(line: &str, executable: &Path, config: &Path) -> bool {
    parse_managed_cron_command(line).is_some_and(|(found_executable, found_config)| {
        gregg_update::uninstall::paths_equivalent(&found_executable, executable)
            && gregg_update::uninstall::paths_equivalent(&found_config, config)
    })
}

fn cron_command_words(executable: &Path, config: &Path) -> String {
    format!(
        "{} --config {} daemon run",
        shell_quote(&executable.to_string_lossy()),
        shell_quote(&config.to_string_lossy()),
    )
}

fn cron_command_line(executable: &Path, config: &Path) -> String {
    format!(
        "@reboot {} >> /dev/null 2>&1",
        cron_command_words(executable, config)
    )
}

/// Whether a line is one of the exact command forms this target renders,
/// without requiring the marker line.
fn is_owned_cron_command(line: &str, executable: &Path, config: &Path) -> bool {
    let words = cron_command_words(executable, config);
    line == words
        || line == format!("@reboot {words}")
        || line == format!("@reboot {words} >> /dev/null 2>&1")
}

/// The `@reboot` line that starts the client daemon for this config.
#[must_use]
pub fn render_cron_watchdog(target: &StartupTarget) -> String {
    format!(
        "{}\n{}\n",
        cron_marker(&target.identity),
        cron_command_line(&target.executable, &target.config),
    )
}

/// Single-quote one path for a POSIX shell command line.
#[must_use]
pub fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c))
    {
        return value.to_owned();
    }
    // A single quote cannot appear inside single quotes, so close, escape, and
    // reopen. This is the only correct POSIX quoting for arbitrary bytes.
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Decide whether a crontab block is Gregg's.
#[must_use]
pub fn cron_block_ownership(crontab: &str, executable: &Path, config: &Path) -> ArtifactOwnership {
    if crontab.is_empty() {
        return ArtifactOwnership::Absent;
    }
    let lines: Vec<&str> = crontab.lines().collect();
    let mut saw_marker = false;
    for (index, line) in lines.iter().enumerate() {
        if is_gregg_cron_marker(line) {
            saw_marker = true;
            if let Some(next) = lines.get(index + 1) {
                if !is_gregg_cron_marker(next)
                    && cron_command_matches_target(next, executable, config)
                {
                    return ArtifactOwnership::Owned;
                }
            }
        } else if (index == 0 || !is_gregg_cron_marker(lines[index - 1]))
            && is_owned_cron_command(line, executable, config)
        {
            // The exact expected command line is ownership evidence whether it
            // carries our marker or was written by hand without one. A line
            // announced by another marker belongs to that block, not to us.
            return ArtifactOwnership::Owned;
        }
    }
    if saw_marker {
        ArtifactOwnership::Foreign
    } else {
        ArtifactOwnership::Unknown
    }
}

// ── macOS: LaunchAgent ───────────────────────────────────────────────────

/// The user `LaunchAgent` path. Never under `/Library/LaunchDaemons`.
#[must_use]
pub fn launchagent_path(target: &StartupTarget) -> PathBuf {
    let mut base = user_home();
    base.push("Library/LaunchAgents");
    base.push(format!("com.eggstack.{}.plist", target.artifact_name("")));
    base
}

/// Render a user `LaunchAgent`.
#[must_use]
pub fn render_launchagent(target: &StartupTarget) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20 <key>Label</key>\n\
         \x20 <string>com.eggstack.{label}</string>\n\
         \x20 <key>ProgramArguments</key>\n\
         \x20 <array>\n\
         \x20   <string>{exe}</string>\n\
         \x20   <string>--config</string>\n\
         \x20   <string>{config}</string>\n\
         \x20   <string>daemon</string>\n\
         \x20   <string>run</string>\n\
         \x20 </array>\n\
         \x20 <key>RunAtLoad</key>\n\
         \x20 <true/>\n\
         \x20 <key>KeepAlive</key>\n\
         \x20 <true/>\n\
         \x20 <key>ProcessType</key>\n\
         \x20 <string>Background</string>\n\
         </dict>\n\
         </plist>\n",
        label = target.artifact_name(""),
        exe = xml_escape(&target.executable.to_string_lossy()),
        config = xml_escape(&target.config.to_string_lossy()),
    )
}

/// Escape the five XML predefined entities.
#[must_use]
pub fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Parse the `ProgramArguments` array back out of a plist.
///
/// The ownership proof is the *argument vector*, not the label: a foreign agent
/// can carry any label it likes, but only our own shape has `--config <path>
/// daemon run` with the executable first.
#[must_use]
pub fn parse_launchagent_program_arguments(text: &str) -> Option<Vec<PathBuf>> {
    let start = text.find("<key>ProgramArguments</key>")?;
    let rest = &text[start..];
    let open = rest.find("<array>")?;
    let close = rest.find("</array>")?;
    if close < open {
        return None;
    }
    let mut arguments = Vec::new();
    for value in rest[open..close].split("<string>").skip(1) {
        let end = value.find("</string>")?;
        arguments.push(PathBuf::from(xml_unescape(&value[..end])));
    }
    if arguments.is_empty() {
        None
    } else {
        Some(arguments)
    }
}

/// Decode the five XML predefined entities and decimal/hex numeric character
/// references; unknown entities are preserved literally.
fn xml_unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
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

/// Decide whether a plist is Gregg's.
#[must_use]
pub fn launchagent_ownership(text: &str, executable: &Path, config: &Path) -> ArtifactOwnership {
    let Some(arguments) = parse_launchagent_program_arguments(text) else {
        return ArtifactOwnership::Unknown;
    };
    // The rendered vector has exactly five arguments; a trailing argument or a
    // different verb is not our registration.
    let owned = arguments.len() == 5
        && arguments.first().map(PathBuf::as_path) == Some(executable)
        && arguments.get(1).map(PathBuf::as_path) == Some(Path::new("--config"))
        && arguments.get(2).map(PathBuf::as_path) == Some(config)
        && arguments.get(3).map(PathBuf::as_path) == Some(Path::new("daemon"))
        && arguments.get(4).map(PathBuf::as_path) == Some(Path::new("run"));
    if owned {
        ArtifactOwnership::Owned
    } else {
        ArtifactOwnership::Foreign
    }
}

// ── Windows: current-user Startup folder ─────────────────────────────────

/// The Startup-folder entry path, or `None` outside a Windows user profile.
///
/// Purely a filesystem location under `%APPDATA%`, which is why this needs no
/// registry or COM bindings and needs no elevation.
#[must_use]
pub fn windows_startup_entry_path(target: &StartupTarget) -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let mut path = PathBuf::from(appdata);
    path.push("Microsoft");
    path.push("Windows");
    path.push("Start Menu");
    path.push("Programs");
    path.push("Startup");
    path.push(format!("{}.cmd", target.artifact_name("")));
    Some(path)
}

/// Escape a value for a batch file.
///
/// `cmd.exe` expands `%VAR%` in batch files even inside double quotes, so a
/// literal percent sign is written `%%`.
fn escape_batch_percent(value: &str) -> String {
    value.replace('%', "%%")
}

/// Undo [`escape_batch_percent`] after parsing a batch token.
fn unescape_batch_percent(value: &str) -> String {
    value.replace("%%", "%")
}

/// The `start` command shared by the rendered `.cmd` entry and the hand-copy
/// Windows instructions.
fn windows_startup_command(executable: &Path, config: &Path) -> String {
    format!(
        "start \"\" \"{}\" --config \"{}\" daemon run",
        escape_batch_percent(&executable.to_string_lossy()),
        escape_batch_percent(&config.to_string_lossy()),
    )
}

/// Render the Startup-folder entry.
#[must_use]
pub fn render_windows_startup_entry(target: &StartupTarget) -> String {
    // `@echo off` then the single invocation. A `.cmd` file is used because the
    // Startup folder runs it directly and `cmd.exe` is guaranteed present,
    // whereas a bare path to the executable would also work but leaves no room
    // for a comment that records ownership.
    format!(
        "@echo off\r\n\
         REM gregg-client-daemon {identity}\r\n\
         {command}\r\n",
        identity = target.identity,
        command = windows_startup_command(&target.executable, &target.config),
    )
}

/// Tokenize the `start` invocation in a Startup-folder entry.
fn windows_startup_tokens(text: &str) -> Option<Vec<String>> {
    let line = text
        .lines()
        .find(|line| line.trim_start().to_ascii_lowercase().starts_with("start "))?;
    let rest = line.trim_start().get(6..)?;
    // `start "" "<exe>" <args...>`: the first quoted token is the window title,
    // not a path. Tokenize the whole line, quoted and bare alike, so an
    // unquoted `--config` keeps its value.
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut quoted_run = false;
    for character in rest.chars() {
        if character == '"' {
            if in_quotes {
                tokens.push(std::mem::take(&mut current));
                // The run ends with the closing quote, so the whitespace after
                // it must not emit a second empty token.
                quoted_run = false;
            } else {
                current.clear();
                quoted_run = true;
            }
            in_quotes = !in_quotes;
        } else if character.is_whitespace() && !in_quotes {
            if quoted_run || !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
                quoted_run = false;
            }
        } else {
            current.push(character);
        }
    }
    if quoted_run || !current.is_empty() {
        tokens.push(current);
    }
    Some(tokens)
}

/// Parse the `start` invocation back out of a Startup-folder entry.
#[must_use]
pub fn parse_windows_startup_entry(text: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    let tokens = windows_startup_tokens(text)?;
    // The first token is always `start`'s window title argument. Undo the
    // batch-file percent escape so an owned path round-trips.
    let executable = PathBuf::from(unescape_batch_percent(tokens.get(1)?));
    let config = tokens
        .windows(2)
        .find(|pair| pair[0] == "--config")
        .and_then(|pair| pair.get(1))
        .map(|value| PathBuf::from(unescape_batch_percent(value)));
    Some((executable, config))
}

/// The exact rendered `start "" "<exe>" --config "<config>" daemon run` shape.
fn windows_rendered_startup_shape(tokens: &[String]) -> Option<(PathBuf, PathBuf)> {
    if tokens.len() != 6
        || !tokens[0].is_empty()
        || tokens[2] != "--config"
        || tokens[4] != "daemon"
        || tokens[5] != "run"
        || tokens[1].is_empty()
        || tokens[3].is_empty()
    {
        return None;
    }
    Some((
        PathBuf::from(unescape_batch_percent(&tokens[1])),
        PathBuf::from(unescape_batch_percent(&tokens[3])),
    ))
}

/// Decide whether a Startup-folder entry is Gregg's.
#[must_use]
pub fn windows_entry_ownership(text: &str, executable: &Path, config: &Path) -> ArtifactOwnership {
    if !text.contains("gregg-client-daemon ") {
        return ArtifactOwnership::Unknown;
    }
    let Some(tokens) = windows_startup_tokens(text) else {
        return ArtifactOwnership::Unknown;
    };
    let Some((found_exe, found_config)) = windows_rendered_startup_shape(&tokens) else {
        return ArtifactOwnership::Foreign;
    };
    if found_exe == executable && found_config == config {
        ArtifactOwnership::Owned
    } else {
        ArtifactOwnership::Foreign
    }
}

// ── Instructions ─────────────────────────────────────────────────────────

/// What `gregg daemon startup instructions` prints.
///
/// Always actionable and never privileged: it is the fallback the installer
/// points at when its own registration attempt could not be completed.
#[must_use]
pub fn render_instructions(method: StartupMethod, target: &StartupTarget) -> String {
    let exe = shell_quote(&target.executable.to_string_lossy());
    let config = shell_quote(&target.config.to_string_lossy());
    match method {
        StartupMethod::SystemdUser => {
            let unit_path = systemd_user_unit_path(target);
            let unit_display = unit_path.display();
            let unit = shell_quote(&unit_path.to_string_lossy());
            let unit_dir = unit_path
                .parent()
                .map_or_else(String::new, |path| shell_quote(&path.to_string_lossy()));
            let name = shell_quote(&target.artifact_name(".service"));
            let unit_body = render_systemd_user_unit(target);
            format!(
                "Register a user-scoped systemd unit (no root, no system service):\n\n\
                 \x20 gregg daemon startup install\n\n\
                 Or manage it by hand:\n\n\
                 \x20 mkdir -p {unit_dir}\n\
                 \x20 # save the unit below as {unit_display}\n\
                 \x20\n\
                 {unit_body}\x20\n\
                 \x20 systemctl --user daemon-reload\n\
                 \x20 systemctl --user enable --now {name}\n\n\
                 It runs exactly:\n\
                 \x20 {exe} --config {config} daemon run\n\
                 \n\
                 Verify with: gregg daemon status\n\
                 Remove with:  systemctl --user disable --now {name}; rm {unit}\n"
            )
        }
        StartupMethod::LaunchdUser => {
            let plist_path = launchagent_path(target);
            let plist_display = plist_path.display();
            let plist = shell_quote(&plist_path.to_string_lossy());
            let plist_body = render_launchagent(target);
            format!(
                "Register a user LaunchAgent (no root; this is NOT /Library/LaunchDaemons):\n\n\
                 \x20 gregg daemon startup install\n\n\
                 Or manage it by hand:\n\n\
                 \x20 # save the plist below as {plist_display}\n\
                 \x20\n\
                 {plist_body}\x20\n\
                 \x20 launchctl load -w {plist}\n\n\
                 It runs exactly:\n\
                 \x20 {exe} --config {config} daemon run\n\
                 \n\
                 Verify with: gregg daemon status\n\
                 Remove with:  launchctl unload {plist}; rm {plist}\n"
            )
        }
        StartupMethod::WindowsStartupFolder => {
            let windows_exe = gregg_update::windows_shell_quote(&target.executable);
            let windows_config = gregg_update::windows_shell_quote(&target.config);
            let entry = windows_startup_entry_path(target).map_or_else(
                || "(APPDATA is not set)".to_owned(),
                |p| p.display().to_string(),
            );
            let command = windows_startup_command(&target.executable, &target.config);
            format!(
                "Register a current-user Startup-folder entry (no admin, no service account):\n\n\
                 \x20 gregg daemon startup install\n\n\
                 Or place this file by hand in your Startup folder:\n\n\
                 \x20 {entry}\n\n\
                 \x20 @echo off\n\
                 \x20 {command}\n\n\
                 It runs exactly:\n\
                 \x20 {windows_exe} --config {windows_config} daemon run\n\
                 \n\
                 Verify with: gregg daemon status\n"
            )
        }
        StartupMethod::Cron => {
            let line = render_cron_watchdog(target).trim_end().to_owned();
            format!(
                "User systemd is unavailable here, so Gregg uses a managed user crontab watchdog.\n\n\
                 \x20 gregg daemon startup install\n\n\
                 Or add this line to your own user crontab (`crontab -e`):\n\n\
                 \x20 {line}\n\n\
                 That runs:\n\
                 \x20 {exe} --config {config} daemon run\n\n\
                 Verify with: gregg daemon status\n"
            )
        }
    }
}

/// Format the actionable failure diagnostic for `gregg daemon startup install`.
///
/// Returned as an error so the CLI exits nonzero; installers gate their
/// fallback messaging on that exit status.
#[must_use]
pub fn install_failure_message(
    error: &StartupError,
    method: StartupMethod,
    target: &StartupTarget,
) -> String {
    format!(
        "could not register user startup: {error}\n\n{}",
        render_instructions(method, target)
    )
}

// ── Environment probes ───────────────────────────────────────────────────

/// The user's home directory, or an error if it is not determinable.
fn user_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// `XDG_CONFIG_HOME`, or the documented `~/.config` default.
fn user_config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| user_home().join(".config"), PathBuf::from)
}

/// Whether `systemctl --user` can actually manage a user unit here.
///
/// Probed, not assumed: a container or a session without a user manager has the
/// binary but not the capability, and writing a unit that can never be enabled
/// would leave the operator with a registration that silently does nothing.
#[must_use]
pub fn user_systemd_available() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    crate::startup_support::run_bounded(
        "systemctl",
        &["--user", "is-system-running"],
        MANAGER_TIMEOUT,
    )
    .is_some_and(|output| {
        // `running` and `degraded` both mean a user manager is there. Any other
        // state — including the non-zero exit from "no bus" — means it is not.
        matches!(
            output.stdout.trim(),
            "running" | "degraded" | "starting" | "initializing"
        )
    })
}

// ── Execution ────────────────────────────────────────────────────────────

/// What a completed installation did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The method used.
    pub method: StartupMethod,
    /// The artifact that now holds the registration.
    pub artifact: PathBuf,
    /// Whether the manager was also asked to start it now.
    pub started: bool,
}

/// What an uninstall would do, or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallStep {
    /// The artifact involved.
    pub artifact: PathBuf,
    /// What will happen to it.
    pub action: UninstallAction,
}

/// The bounded set of things uninstall may do to one artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UninstallAction {
    /// Nothing is there.
    AlreadyAbsent,
    /// A Gregg-owned artifact; it will be removed.
    RemoveOwned,
    /// Something else; it is being left alone.
    PreservedForeign,
    /// Something unreadable; it is being left alone because ownership could
    /// not be proven.
    PreservedUnknown,
}

/// One candidate method and what inspecting its artifact found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodInspection {
    /// The method inspected.
    pub method: StartupMethod,
    /// What is at that method's artifact.
    pub step: UninstallStep,
}

/// One candidate method's removal attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodRemoval {
    /// The method attempted.
    pub method: StartupMethod,
    /// The step observed, or the completed step after a successful removal.
    /// On a failed attempt this is the inspected step that named the artifact.
    pub step: UninstallStep,
    /// The manager or filesystem failure message, if this method failed.
    pub error: Option<String>,
}

/// The outcome of attempting every candidate startup method.
#[derive(Debug)]
pub struct UninstallAll {
    /// One entry per candidate method, in candidate order.
    pub removals: Vec<MethodRemoval>,
    /// The first failure encountered, retained after every candidate was
    /// attempted so one failing manager cannot hide another owned entry.
    pub first_error: Option<StartupError>,
}

/// Install the user-scoped startup registration for one config.
///
/// Every branch follows the same rule: write exactly one artifact inside the
/// user's own home, then ask that same manager to start it. A manager that is
/// not available is an error the caller can print `instructions` for — never a
/// silent partial success, and never a fallback that reaches outside the user's
/// scope.
///
/// # Errors
///
/// Returns a [`StartupError`] naming the manager step that failed.
pub fn install(target: &StartupTarget) -> Result<Installed, StartupError> {
    let method = method_for(std::env::consts::OS, user_systemd_available());
    install_with(target, method)
}

/// XML 1.0 `Char` production: tab, LF, CR, printable ASCII and above, minus
/// the noncharacters U+FFFE/U+FFFF (Rust `char` cannot hold surrogates).
fn is_xml_1_0_char(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\r'
            | '\u{20}'..='\u{D7FF}'
            | '\u{E000}'..='\u{FFFD}'
            | '\u{10000}'..='\u{10FFFF}'
    )
}

/// Validate that both target paths can be rendered losslessly before any
/// startup artifact is read or written.
///
/// Every renderer needs valid UTF-8 instead of a lossy replacement that would
/// point the manager at a different path, and launchd's XML plist additionally
/// cannot carry XML 1.0 control characters.
fn validate_startup_paths(
    target: &StartupTarget,
    method: StartupMethod,
) -> Result<(), StartupError> {
    let executable =
        target
            .executable
            .to_str()
            .ok_or_else(|| StartupError::UnrepresentablePath {
                method,
                reason: format!(
                    "the executable path {} is not valid UTF-8",
                    target.executable.display()
                ),
            })?;
    let config = target
        .config
        .to_str()
        .ok_or_else(|| StartupError::UnrepresentablePath {
            method,
            reason: format!(
                "the config path {} is not valid UTF-8",
                target.config.display()
            ),
        })?;
    if method == StartupMethod::LaunchdUser {
        for (field, value) in [("executable", executable), ("config", config)] {
            if let Some(invalid) = value.chars().find(|c| !is_xml_1_0_char(*c)) {
                return Err(StartupError::UnrepresentablePath {
                    method,
                    reason: format!(
                        "the {field} path contains XML-1.0-invalid control character U+{:04X} and cannot be rendered into the launchd plist",
                        u32::from(invalid)
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Install using a specific method, so the choice is testable.
pub fn install_with(
    target: &StartupTarget,
    method: StartupMethod,
) -> Result<Installed, StartupError> {
    validate_startup_paths(target, method)?;
    match method {
        StartupMethod::SystemdUser => install_systemd_user(target),
        StartupMethod::LaunchdUser => install_launchagent(target),
        StartupMethod::WindowsStartupFolder => install_windows_entry(target),
        StartupMethod::Cron => install_cron(target),
    }
}

fn write_artifact(path: &Path, contents: &str) -> Result<(), StartupError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| StartupError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    std::fs::write(path, contents).map_err(|source| StartupError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn manager_failure(
    program: &str,
    output: Option<crate::startup_support::ManagerOutput>,
) -> StartupError {
    match output {
        Some(output) => StartupError::Manager {
            command: program.to_owned(),
            message: output.diagnostics().trim().to_owned(),
        },
        None => StartupError::MissingManager(""),
    }
}

fn install_systemd_user(target: &StartupTarget) -> Result<Installed, StartupError> {
    let unit = systemd_user_unit_path(target);
    write_artifact(&unit, &render_systemd_user_unit(target))?;
    // Re-verifying ownership of what we just wrote is cheap and turns a
    // silently-corrupted artifact (a truncated write, a racing writer) into a
    // loud failure instead of a registration that never starts.
    let text = crate::startup_support::read_artifact(&unit)
        .map_err(|source| StartupError::Io {
            path: unit.clone(),
            source,
        })?
        .unwrap_or_default();
    if systemd_unit_ownership(&text, &target.executable, &target.config) != ArtifactOwnership::Owned
    {
        return Err(StartupError::Manager {
            command: "self-check".to_owned(),
            message: format!("the unit at {} did not read back as owned", unit.display()),
        });
    }
    let name = target.artifact_name(".service");
    let reloaded = crate::startup_support::run("systemctl", &["--user", "daemon-reload"])
        .ok_or(StartupError::MissingManager("systemctl --user"))?;
    if !reloaded.succeeded() {
        return Err(manager_failure(
            "systemctl --user daemon-reload",
            Some(reloaded),
        ));
    }
    let enabled = crate::startup_support::run("systemctl", &["--user", "enable", "--now", &name])
        .ok_or(StartupError::MissingManager("systemctl --user"))?;
    if !enabled.succeeded() {
        return Err(manager_failure("systemctl --user enable", Some(enabled)));
    }
    Ok(Installed {
        method: StartupMethod::SystemdUser,
        artifact: unit,
        started: true,
    })
}

fn install_launchagent(target: &StartupTarget) -> Result<Installed, StartupError> {
    let plist = launchagent_path(target);
    write_artifact(&plist, &render_launchagent(target))?;
    let text = crate::startup_support::read_artifact(&plist)
        .map_err(|source| StartupError::Io {
            path: plist.clone(),
            source,
        })?
        .unwrap_or_default();
    if launchagent_ownership(&text, &target.executable, &target.config) != ArtifactOwnership::Owned
    {
        return Err(StartupError::Manager {
            command: "self-check".to_owned(),
            message: format!(
                "the plist at {} did not read back as owned",
                plist.display()
            ),
        });
    }
    // `bootstrap` targets a specific user agent domain. An older `load -w` is
    // used as a fallback because it is what older macOS still supports; the
    // user domain is explicit either way, never `system`.
    let bootstrapped = crate::startup_support::run(
        "launchctl",
        &[
            "bootstrap",
            &format!("gui/{}", current_uid()),
            &plist.to_string_lossy(),
        ],
    );
    let started = match bootstrapped {
        Some(output) if output.succeeded() => true,
        _ => {
            let loaded =
                crate::startup_support::run("launchctl", &["load", "-w", &plist.to_string_lossy()])
                    .ok_or(StartupError::MissingManager("launchctl"))?;
            if !loaded.succeeded() {
                return Err(manager_failure("launchctl load", Some(loaded)));
            }
            true
        }
    };
    Ok(Installed {
        method: StartupMethod::LaunchdUser,
        artifact: plist,
        started,
    })
}

fn install_windows_entry(target: &StartupTarget) -> Result<Installed, StartupError> {
    let entry = windows_startup_entry_path(target).ok_or(StartupError::Unavailable(
        "the current-user Startup folder could not be located (APPDATA is unset)",
    ))?;
    write_artifact(&entry, &render_windows_startup_entry(target))?;
    let text = crate::startup_support::read_artifact(&entry)
        .map_err(|source| StartupError::Io {
            path: entry.clone(),
            source,
        })?
        .unwrap_or_default();
    if windows_entry_ownership(&text, &target.executable, &target.config)
        != ArtifactOwnership::Owned
    {
        return Err(StartupError::Manager {
            command: "self-check".to_owned(),
            message: format!(
                "the entry at {} did not read back as owned",
                entry.display()
            ),
        });
    }
    // A Startup-folder entry is started by the shell at login; there is no
    // manager to ask. The daemon may still not be running yet, which is what
    // lazy activation is for.
    Ok(Installed {
        method: StartupMethod::WindowsStartupFolder,
        artifact: entry,
        started: false,
    })
}

/// Whether a crontab with this ownership may be merged.
///
/// `Foreign` here is a known Gregg-managed block for a *different* config
/// marker: the merge is identity-scoped and preserves it. `Unknown` is an
/// unmanaged/non-Gregg table that Gregg must not rewrite by guesswork.
fn cron_install_may_merge(ownership: &ArtifactOwnership) -> bool {
    !matches!(ownership, ArtifactOwnership::Unknown)
}

fn install_cron(target: &StartupTarget) -> Result<Installed, StartupError> {
    install_cron_with(target, &run_crontab, &write_crontab)
}

/// Install the managed cron block through injectable read/write seams so the
/// unparseable-block error and post-write self-check are testable without a
/// real crontab.
fn install_cron_with(
    target: &StartupTarget,
    read_crontab: &dyn Fn() -> Result<String, StartupError>,
    write_crontab: &dyn Fn(&str) -> Result<(), StartupError>,
) -> Result<Installed, StartupError> {
    validate_startup_paths(target, StartupMethod::Cron)?;
    let existing = read_crontab()?;
    let ownership = cron_block_ownership(&existing, &target.executable, &target.config);
    if !cron_install_may_merge(&ownership) {
        return Err(StartupError::Manager {
            command: "crontab".to_owned(),
            message: "this crontab is not Gregg-managed, so Gregg will not rewrite it; \
                      add the line from `gregg daemon startup instructions` yourself"
                .to_owned(),
        });
    }
    let block = render_cron_watchdog(target);
    // A newline in either path cannot live in a line-based crontab command. If
    // the rendered block does not parse back into its target, fail loudly
    // instead of merging the unchanged table and claiming an install.
    let Some((marker, executable, config)) = cron_block_target(&block) else {
        return Err(StartupError::Manager {
            command: "crontab".to_owned(),
            message: "the rendered watchdog block could not be parsed back (a newline in the \
                      executable or config path breaks the line-based crontab grammar), so \
                      nothing was written; add the line from `gregg daemon startup \
                      instructions` yourself"
                .to_owned(),
        });
    };
    let merged = merge_cron_block_inner(&existing, &block, &marker, &executable, &config);
    write_crontab(&merged)?;
    // Re-read after writing: a manager that exits zero but silently drops the
    // block must not be reported as an installed registration.
    let written = read_crontab()?;
    if cron_block_ownership(&written, &target.executable, &target.config)
        != ArtifactOwnership::Owned
        || !cron_managed_block_present(&written, target)
    {
        return Err(StartupError::Manager {
            command: "self-check".to_owned(),
            message: "the crontab did not read back as the owned managed block after writing"
                .to_owned(),
        });
    }
    Ok(Installed {
        method: StartupMethod::Cron,
        artifact: PathBuf::from("(user crontab)"),
        started: false,
    })
}

/// Whether the exact marker + managed command pair for this target is present.
fn cron_managed_block_present(crontab: &str, target: &StartupTarget) -> bool {
    let marker = cron_marker(&target.identity);
    let lines: Vec<&str> = crontab.lines().collect();
    lines.windows(2).any(|pair| {
        pair[0].trim_end() == marker
            && !is_gregg_cron_marker(pair[1])
            && cron_command_matches_target(pair[1], &target.executable, &target.config)
    })
}

fn run_crontab() -> Result<String, StartupError> {
    // A crontab is one shared file that `crontab -` *replaces whole*, so this read
    // is the only thing standing between a manager hiccup and the loss of every
    // unrelated job the user has. It therefore fails closed: only two outcomes
    // are trusted, and everything else is an error rather than an empty table.
    let Some(output) = crate::startup_support::run("crontab", &["-l"]) else {
        // Spawn failure or the bounded timeout. `None` used to collapse into
        // "you have no crontab", which is how a `crontab -l` that blocked writing
        // a large table used to be rewritten from scratch.
        return Err(StartupError::Manager {
            command: "crontab -l".to_owned(),
            message: "reading the crontab timed out or could not be started, so it will not \
                      be rewritten; add the line from `gregg daemon startup instructions` \
                      yourself"
                .to_owned(),
        });
    };
    crontab_read_outcome(&output)
}

/// Decide what a finished `crontab -l` read means.
///
/// Pure, so the stdout/stderr separation is testable without a crontab: a
/// manager warning on stderr is diagnostic only and must never become part of
/// the table that gets written back.
fn crontab_read_outcome(
    output: &crate::startup_support::ManagerOutput,
) -> Result<String, StartupError> {
    if !output.lossless {
        return Err(StartupError::Manager {
            command: "crontab -l".to_owned(),
            message: "the crontab is not readable as text, so it will not be rewritten; add \
                      the line from `gregg daemon startup instructions` yourself"
                .to_owned(),
        });
    }
    if output.succeeded() {
        // Only stdout is the table; a warning on stderr is diagnostics.
        return Ok(output.stdout.clone());
    }
    // A non-zero exit is the ordinary "you have no jobs" case, but it is also
    // what an unreadable spool looks like. Only the standard absence diagnostic
    // is treated as an empty table; every other failure — and every locale whose
    // message is not this one — fails closed toward the manual instruction.
    let diagnostics = output.diagnostics();
    if crontab_reports_absence(&diagnostics) {
        Ok(String::new())
    } else {
        Err(StartupError::Manager {
            command: "crontab -l".to_owned(),
            message: format!(
                "the crontab could not be read ({}), so it will not be rewritten; add the line \
                 from `gregg daemon startup instructions` yourself",
                diagnostics.trim()
            ),
        })
    }
}

/// Whether a failed `crontab -l` reported the standard "no crontab" diagnostic.
///
/// This is deliberately a conservative match: an unrecognised message means the
/// table is treated as unreadable rather than empty, so a localized `crontab`
/// degrades to "install by hand" instead of to data loss.
fn crontab_reports_absence(diagnostics: &str) -> bool {
    diagnostics.to_ascii_lowercase().contains("no crontab")
}

fn write_crontab(contents: &str) -> Result<(), StartupError> {
    use crate::startup_support::{run_with_stdin, ManagerCallError};
    let result =
        run_with_stdin("crontab", &["-"], contents.as_bytes()).map_err(|error| match error {
            ManagerCallError::Unavailable => StartupError::MissingManager("crontab"),
            ManagerCallError::TimedOut => StartupError::Manager {
                command: "crontab -".to_owned(),
                message: "the crontab manager did not finish within the bound".to_owned(),
            },
        })?;
    crontab_write_outcome(&result)
}

/// Whether a finished `crontab -` call installed the table.
///
/// Pure, so the two ways the call can fail are testable without a crontab:
/// the manager refused the table, or it exited without ever reading the body.
/// The exit status alone cannot tell the second apart from a successful
/// install, and reporting success there would claim a table that was never
/// written.
fn crontab_write_outcome(
    result: &crate::startup_support::ManagerWriteOutput,
) -> Result<(), StartupError> {
    if !result.output.succeeded() {
        return Err(StartupError::Manager {
            command: "crontab -".to_owned(),
            message: result.output.diagnostics().trim().to_owned(),
        });
    }
    if !result.body_delivered {
        return Err(StartupError::Manager {
            command: "crontab -".to_owned(),
            message: "the crontab body was not delivered in full".to_owned(),
        });
    }
    Ok(())
}

/// Parse the marker and target out of a rendered managed block.
fn cron_block_target(block: &str) -> Option<(String, PathBuf, PathBuf)> {
    let mut lines = block.lines();
    let marker = lines
        .next()
        .filter(|line| is_gregg_cron_marker(line))
        .map(str::trim_end)?;
    let (executable, config) = parse_managed_cron_command(lines.next()?)?;
    Some((marker.to_owned(), executable, config))
}

/// Whether the line announced by our marker still belongs to the target.
///
/// With a target the decoded paths are compared with path equivalence; the
/// marker-only API has no target to compare against, so it accepts only the
/// exact rendered forms of the command it parses.
fn claimed_command_matches(line: &str, target: Option<(&Path, &Path)>) -> bool {
    match target {
        Some((executable, config)) => cron_command_matches_target(line, executable, config),
        None => parse_managed_cron_command(line)
            .is_some_and(|(executable, config)| is_owned_cron_command(line, &executable, &config)),
    }
}

/// One crontab line with its line terminator peeled off for matching only.
///
/// Retained lines are kept as raw `split_inclusive('\n')` slices so their
/// original LF or CRLF terminator survives the rewrite byte-for-byte. Matching
/// still sees the bare line, including a CRLF-terminated unmarked owned
/// command, which `.lines()` used to hide from the exact comparison.
fn cron_line_text(line: &str) -> &str {
    line.strip_suffix('\n')
        .map_or(line, |text| text.strip_suffix('\r').unwrap_or(text))
}

/// Remove this target's marker block and exact unmarked owned command lines
/// while preserving every unrelated line and every other managed block.
///
/// A marker owns only the single command line that follows it, and only when
/// that line still has the strict managed shape and matches the target. An
/// orphaned or edited marker therefore never swallows the operator's next job.
fn strip_owned_cron_lines<'a>(
    existing: &'a str,
    marker: &str,
    target: Option<(&Path, &Path)>,
) -> (Vec<&'a str>, bool) {
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let mut kept = Vec::new();
    let mut removed = false;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let text = cron_line_text(line);
        if is_gregg_cron_marker(text) {
            let next_is_command =
                index + 1 < lines.len() && !is_gregg_cron_marker(cron_line_text(lines[index + 1]));
            if text.trim_end() == marker {
                removed = true;
                index += 1;
                if next_is_command && claimed_command_matches(cron_line_text(lines[index]), target)
                {
                    index += 1;
                }
                continue;
            }
            // Another config's managed block is preserved byte-for-byte,
            // including the line its marker announced.
            kept.push(line);
            index += 1;
            if next_is_command {
                kept.push(lines[index]);
                index += 1;
            }
            continue;
        }
        if target
            .is_some_and(|(executable, config)| is_owned_cron_command(text, executable, config))
        {
            removed = true;
            index += 1;
            continue;
        }
        kept.push(line);
        index += 1;
    }
    (kept, removed)
}

/// Replace or append this config's managed cron block, leaving everything else
/// alone. Pure, so the merge is testable without a crontab.
#[must_use]
pub fn merge_cron_block(existing: &str, block: &str) -> String {
    let Some((marker, executable, config)) = cron_block_target(block) else {
        return existing.to_owned();
    };
    merge_cron_block_inner(existing, block, &marker, &executable, &config)
}

fn merge_cron_block_inner(
    existing: &str,
    block: &str,
    marker: &str,
    executable: &Path,
    config: &Path,
) -> String {
    let (kept, _removed) = strip_owned_cron_lines(existing, marker, Some((executable, config)));
    // Retained lines carry their original terminators, so only the boundary
    // before the rendered block may need a newline. Trailing blank lines the
    // operator wrote are content and must survive the merge unchanged.
    let mut merged = kept.concat();
    if !merged.is_empty() && !merged.ends_with('\n') {
        merged.push('\n');
    }
    merged.push_str(block);
    if !merged.ends_with('\n') {
        merged.push('\n');
    }
    merged
}

/// Remove only the marker-owned block for this identity, leaving everything
/// else alone.
///
/// This is identity-scoped and cannot remove an unmarked line, because it does
/// not know the target executable or config; uninstall uses
/// [`remove_cron_block_for`] instead.
#[must_use]
pub fn remove_cron_block(existing: &str, identity: &str) -> (String, bool) {
    remove_cron_block_inner(existing, &cron_marker(identity), None)
}

/// Remove this target's exact marker-owned block and any exact unmarked
/// owned command line, leaving every other job alone.
#[must_use]
pub fn remove_cron_block_for(existing: &str, target: &StartupTarget) -> (String, bool) {
    remove_cron_block_inner(
        existing,
        &cron_marker(&target.identity),
        Some((&target.executable, &target.config)),
    )
}

fn remove_cron_block_inner(
    existing: &str,
    marker: &str,
    target: Option<(&Path, &Path)>,
) -> (String, bool) {
    let (kept, removed) = strip_owned_cron_lines(existing, marker, target);
    // Byte-for-byte preservation: every retained slice still carries its own
    // original LF or CRLF terminator.
    (kept.concat(), removed)
}

/// The current user's uid, for the launchd `gui/<uid>` domain.
///
/// Read from `id -u` rather than through an `unsafe` `getuid` call. The client
/// crate's unsafe allowlist does not cover this, and the architecture prefers
/// not to widen it for a value `std` cannot supply: the `id` binary is on the
/// startup allowlist and its output is advisory only, because a wrong number
/// here makes `launchctl bootstrap` fail loudly rather than register anything
/// in the wrong domain.
fn current_uid() -> String {
    crate::startup_support::run("id", &["-u"])
        .filter(crate::startup_support::ManagerOutput::succeeded)
        .map(|output| output.stdout.trim().to_owned())
        .filter(|value| !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or_else(|| "501".to_owned())
}

/// Inspect the startup artifacts for one config without changing anything.
///
/// This is what `uninstall --dry-run` and `daemon startup` status both read, and
/// it is the single place ownership is decided. A manager that cannot be
/// inspected reports `Unknown`, which every caller treats as "do not touch".
#[must_use]
pub fn inspect(target: &StartupTarget) -> UninstallStep {
    let method = method_for(std::env::consts::OS, user_systemd_available());
    inspect_with(target, method)
}

/// Inspect every OS-appropriate candidate startup method for one config.
#[must_use]
pub fn inspect_all(target: &StartupTarget) -> Vec<MethodInspection> {
    inspect_all_with(target, candidate_methods(std::env::consts::OS))
}

/// Inspect a specific list of methods, so candidate selection is testable.
#[must_use]
pub fn inspect_all_with(
    target: &StartupTarget,
    methods: &[StartupMethod],
) -> Vec<MethodInspection> {
    inspect_all_with_reader(target, methods, &run_crontab)
}

fn inspect_all_with_reader(
    target: &StartupTarget,
    methods: &[StartupMethod],
    read_crontab: &dyn Fn() -> Result<String, StartupError>,
) -> Vec<MethodInspection> {
    methods
        .iter()
        .map(|&method| MethodInspection {
            method,
            step: inspect_with_crontab(target, method, read_crontab),
        })
        .collect()
}

/// Inspect using a specific method, so the choice is testable.
#[must_use]
pub fn inspect_with(target: &StartupTarget, method: StartupMethod) -> UninstallStep {
    inspect_with_crontab(target, method, &run_crontab)
}

fn inspect_with_crontab(
    target: &StartupTarget,
    method: StartupMethod,
    read_crontab: &dyn Fn() -> Result<String, StartupError>,
) -> UninstallStep {
    let (artifact, ownership) = match method {
        StartupMethod::SystemdUser => {
            let path = systemd_user_unit_path(target);
            let ownership = read_and_classify(&path, |text| {
                systemd_unit_ownership(text, &target.executable, &target.config)
            });
            (path, ownership)
        }
        StartupMethod::LaunchdUser => {
            let path = launchagent_path(target);
            let ownership = read_and_classify(&path, |text| {
                launchagent_ownership(text, &target.executable, &target.config)
            });
            (path, ownership)
        }
        StartupMethod::WindowsStartupFolder => {
            let Some(path) = windows_startup_entry_path(target) else {
                return UninstallStep {
                    artifact: PathBuf::from("(windows startup folder)"),
                    action: UninstallAction::AlreadyAbsent,
                };
            };
            let ownership = read_and_classify(&path, |text| {
                windows_entry_ownership(text, &target.executable, &target.config)
            });
            (path, ownership)
        }
        StartupMethod::Cron => {
            // An unreadable crontab is not an absent one. Reporting `Absent`
            // here would tell the operator their jobs are already gone when in
            // fact Gregg simply could not read the file, so it reports the
            // "could not prove this is ours" verdict instead.
            let ownership = match read_crontab() {
                Ok(existing) => cron_block_ownership(&existing, &target.executable, &target.config),
                Err(_) => ArtifactOwnership::Unknown,
            };
            return UninstallStep {
                artifact: PathBuf::from("(user crontab)"),
                // A crontab is one shared file, but removal rewrites it only
                // for the exact owned block or exact owned command line.
                // Foreign and unknown tables are both preserved, with their
                // distinct actions so a diagnostic can tell them apart.
                action: action_for(&ownership),
            };
        }
    };
    UninstallStep {
        artifact,
        action: action_for(&ownership),
    }
}

/// Map an ownership verdict to the action uninstall may take.
///
/// Pure, and the only place that decision is made. `Unknown` maps to
/// `PreservedUnknown` rather than to `PreservedForeign` so a diagnostic can
/// tell the operator "we could not prove this is ours" apart from "this is
/// definitively not ours" — the two need different fixes.
#[must_use]
pub fn action_for(ownership: &ArtifactOwnership) -> UninstallAction {
    match ownership {
        ArtifactOwnership::Owned => UninstallAction::RemoveOwned,
        ArtifactOwnership::Absent => UninstallAction::AlreadyAbsent,
        ArtifactOwnership::Foreign => UninstallAction::PreservedForeign,
        ArtifactOwnership::Unknown => UninstallAction::PreservedUnknown,
    }
}

fn read_and_classify(
    path: &Path,
    classify: impl Fn(&str) -> ArtifactOwnership,
) -> ArtifactOwnership {
    match crate::startup_support::read_artifact(path) {
        Ok(Some(text)) => classify(&text),
        Ok(None) => ArtifactOwnership::Absent,
        // An unreadable artifact is not provably ours.
        Err(_) => ArtifactOwnership::Unknown,
    }
}

/// Remove a startup registration, but only if it is provably ours.
///
/// # Errors
///
/// Returns a [`StartupError`] if the manager step needed to remove the
/// registration failed. An artifact that is foreign or unreadable is reported
/// and left in place rather than deleted.
pub fn uninstall(target: &StartupTarget) -> Result<UninstallStep, StartupError> {
    let method = method_for(std::env::consts::OS, user_systemd_available());
    uninstall_with(target, method)
}

/// Attempt removal for every OS-appropriate candidate startup method.
///
/// Every candidate is attempted even if one manager fails, so an unavailable
/// manager for one method cannot leave another owned artifact behind.
#[must_use]
pub fn uninstall_all(target: &StartupTarget) -> UninstallAll {
    uninstall_all_with(target, candidate_methods(std::env::consts::OS))
}

/// Attempt every method in `methods`, mutating only provably owned
/// artifacts, and retain the first failure after all were processed.
#[must_use]
pub fn uninstall_all_with(target: &StartupTarget, methods: &[StartupMethod]) -> UninstallAll {
    accumulate_uninstall_attempts(methods, |method| {
        let inspected = inspect_with(target, method);
        if inspected.action != UninstallAction::RemoveOwned {
            return (inspected, Ok(()));
        }
        match remove_owned_step(target, method, inspected.clone()) {
            Ok(step) => (step, Ok(())),
            Err(error) => (inspected, Err(error)),
        }
    })
}

fn accumulate_uninstall_attempts(
    methods: &[StartupMethod],
    mut attempt: impl FnMut(StartupMethod) -> (UninstallStep, Result<(), StartupError>),
) -> UninstallAll {
    let mut removals = Vec::with_capacity(methods.len());
    let mut first_error = None;
    for &method in methods {
        let (step, outcome) = attempt(method);
        match outcome {
            Ok(()) => removals.push(MethodRemoval {
                method,
                step,
                error: None,
            }),
            Err(error) => {
                removals.push(MethodRemoval {
                    method,
                    step,
                    error: Some(error.to_string()),
                });
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    UninstallAll {
        removals,
        first_error,
    }
}

/// Remove using a specific method, so the choice is testable.
pub fn uninstall_with(
    target: &StartupTarget,
    method: StartupMethod,
) -> Result<UninstallStep, StartupError> {
    let step = inspect_with(target, method);
    remove_owned_step(target, method, step)
}

/// Convert one removal manager step's outcome into an error when it failed.
fn manager_step_outcome(
    command: &str,
    missing: &'static str,
    result: Result<crate::startup_support::ManagerOutput, crate::startup_support::ManagerCallError>,
) -> Result<(), StartupError> {
    match result {
        Ok(output) if output.succeeded() => Ok(()),
        Ok(output) => Err(StartupError::Manager {
            command: command.to_owned(),
            message: output.diagnostics().trim().to_owned(),
        }),
        Err(crate::startup_support::ManagerCallError::Unavailable) => {
            Err(StartupError::MissingManager(missing))
        }
        Err(crate::startup_support::ManagerCallError::TimedOut) => Err(StartupError::Manager {
            command: command.to_owned(),
            message: "the manager did not finish within the bound".to_owned(),
        }),
    }
}

fn run_manager_step(
    program: &str,
    args: &[&str],
) -> Result<crate::startup_support::ManagerOutput, crate::startup_support::ManagerCallError> {
    crate::startup_support::run_bounded_detailed(program, args, MANAGER_TIMEOUT)
}

type ManagerStepRunner<'a> = &'a dyn Fn(
    &str,
    &[&str],
) -> Result<
    crate::startup_support::ManagerOutput,
    crate::startup_support::ManagerCallError,
>;

fn remove_owned_step(
    target: &StartupTarget,
    method: StartupMethod,
    step: UninstallStep,
) -> Result<UninstallStep, StartupError> {
    remove_owned_step_with(
        target,
        method,
        step,
        &run_manager_step,
        &run_crontab,
        &write_crontab,
    )
}

fn remove_owned_step_with(
    target: &StartupTarget,
    method: StartupMethod,
    step: UninstallStep,
    run_manager: ManagerStepRunner<'_>,
    read_crontab: &dyn Fn() -> Result<String, StartupError>,
    write_crontab: &dyn Fn(&str) -> Result<(), StartupError>,
) -> Result<UninstallStep, StartupError> {
    if step.action != UninstallAction::RemoveOwned {
        return Ok(step);
    }
    match method {
        StartupMethod::SystemdUser => {
            let name = target.artifact_name(".service");
            // Capture every step's result, still attempt the remaining steps,
            // and return the first failure.
            let disabled = manager_step_outcome(
                "systemctl --user disable",
                "systemctl --user",
                run_manager("systemctl", &["--user", "disable", "--now", &name]),
            );
            let removed = std::fs::remove_file(&step.artifact).map_err(|source| StartupError::Io {
                path: step.artifact.clone(),
                source,
            });
            let reloaded = manager_step_outcome(
                "systemctl --user daemon-reload",
                "systemctl --user",
                run_manager("systemctl", &["--user", "daemon-reload"]),
            );
            disabled.and(removed).and(reloaded)?;
        }
        StartupMethod::LaunchdUser => {
            let domain = format!("gui/{}", current_uid());
            let artifact = step.artifact.to_string_lossy();
            let artifact = artifact.as_ref();
            let booted_out = manager_step_outcome(
                "launchctl bootout",
                "launchctl",
                run_manager("launchctl", &["bootout", &domain, artifact]),
            );
            let unloaded = manager_step_outcome(
                "launchctl unload",
                "launchctl",
                run_manager("launchctl", &["unload", "-w", artifact]),
            );
            let removed = std::fs::remove_file(&step.artifact).map_err(|source| StartupError::Io {
                path: step.artifact.clone(),
                source,
            });
            booted_out.and(unloaded).and(removed)?;
        }
        StartupMethod::WindowsStartupFolder => {
            std::fs::remove_file(&step.artifact).map_err(|source| StartupError::Io {
                path: step.artifact.clone(),
                source,
            })?;
        }
        StartupMethod::Cron => {
            let existing = read_crontab()?;
            let (remaining, removed) = remove_cron_block_for(&existing, target);
            if removed {
                write_crontab(&remaining)?;
            }
            if !removed {
                return Ok(UninstallStep {
                    artifact: step.artifact,
                    action: UninstallAction::AlreadyAbsent,
                });
            }
        }
    }
    Ok(step)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clientd::startup::{
        ArtifactOwnership, StartupMethod, StartupTarget, UninstallAction,
    };

    /// A `crontab -` call that never delivered its body installed nothing.
    ///
    /// The old path discarded the write error, so a manager that exited
    /// successfully without reading the table reported a successful install.
    #[test]
    fn a_crontab_body_that_never_landed_is_an_error_not_a_success() {
        use crate::startup_support::{ManagerOutput, ManagerWriteOutput};
        let ok = ManagerOutput {
            stdout: String::new(),
            stderr: String::new(),
            code: Some(0),
            lossless: true,
        };

        let undelivered = ManagerWriteOutput {
            output: ok.clone(),
            body_delivered: false,
        };
        assert!(
            crontab_write_outcome(&undelivered).is_err(),
            "a body that never reached the manager is not an installed table"
        );

        let delivered = ManagerWriteOutput {
            output: ok.clone(),
            body_delivered: true,
        };
        assert!(crontab_write_outcome(&delivered).is_ok());

        let refused = ManagerWriteOutput {
            output: ManagerOutput {
                stdout: String::new(),
                stderr: "no crontab for user".to_owned(),
                code: Some(1),
                lossless: true,
            },
            body_delivered: true,
        };
        assert!(
            crontab_write_outcome(&refused).is_err(),
            "a refused table is an error"
        );
    }

    fn target(identity: &str) -> StartupTarget {
        StartupTarget::new(
            Path::new("/home/ann/bin/gregg"),
            Path::new("/home/ann/.config/gregg/gregg.toml"),
            identity,
        )
    }

    // ── Method selection ──────────────────────────────────────────────

    #[test]
    fn method_selection_is_user_scoped_on_every_platform() {
        assert_eq!(
            method_for("linux", true),
            StartupMethod::SystemdUser,
            "user systemd when it is actually usable"
        );
        assert_eq!(
            method_for("linux", false),
            StartupMethod::Cron,
            "a user crontab, never a system unit, when user systemd is absent"
        );
        assert_eq!(method_for("macos", false), StartupMethod::LaunchdUser);
        assert_eq!(
            method_for("windows", false),
            StartupMethod::WindowsStartupFolder,
            "a Startup-folder entry, never LocalService SCM"
        );
    }

    #[test]
    fn no_artifact_path_can_ever_escape_the_users_own_home() {
        let target = target("0123456789abcdef");
        // The names embed the config identity, so two configs never collide.
        assert!(target
            .artifact_name(".service")
            .contains("0123456789abcdef"));

        // These are computed against the real environment, so the assertion is
        // about the *shape*: every path is under the user home, and none is
        // under a system manager directory.
        for path in [systemd_user_unit_path(&target), launchagent_path(&target)] {
            let text = path.to_string_lossy().to_string();
            assert!(
                !text.contains("/etc/systemd/system"),
                "must never be a system unit: {text}"
            );
            assert!(
                !text.contains("/Library/LaunchDaemons"),
                "must never be a system LaunchDaemon: {text}"
            );
            assert!(text.contains(".service") || text.to_ascii_lowercase().ends_with(".plist"));
        }
    }

    // ── systemd user unit ─────────────────────────────────────────────

    #[test]
    fn systemd_unit_path_is_directly_under_the_xdg_config_home() {
        let target = target("0123456789abcdef");
        assert_eq!(
            systemd_user_unit_path_in(Path::new("/home/ann/.config"), &target),
            PathBuf::from("/home/ann/.config/systemd/user/gregg-client-0123456789abcdef.service")
        );
        assert_eq!(
            systemd_user_unit_path_in(Path::new("/home/ann/xdg"), &target),
            PathBuf::from("/home/ann/xdg/systemd/user/gregg-client-0123456789abcdef.service")
        );
    }

    #[test]
    fn a_rendered_unit_round_trips_back_to_its_owner() {
        let target = target("0123456789abcdef");
        let unit = render_systemd_user_unit(&target);
        assert_eq!(
            systemd_unit_ownership(&unit, &target.executable, &target.config),
            ArtifactOwnership::Owned
        );
        // The unit is user-scoped and restarts itself from the service
        // section, where systemd actually reads Restart=/RestartSec=.
        assert!(unit.contains("WantedBy=default.target"));
        let unit_section = unit
            .split("[Unit]")
            .nth(1)
            .and_then(|rest| rest.split("[Service]").next())
            .expect("unit section is present");
        let service_section = unit
            .split("[Service]")
            .nth(1)
            .and_then(|rest| rest.split("[Install]").next())
            .expect("service section is present");
        assert!(
            !unit_section.contains("Restart="),
            "Restart directives belong in [Service]: {unit}"
        );
        assert!(service_section.contains("Restart=always"));
        assert!(service_section.contains("RestartSec=5"));
    }

    #[test]
    fn a_unit_for_another_executable_or_config_is_foreign_not_owned() {
        let base = target("0123456789abcdef");
        let unit = render_systemd_user_unit(&base);

        let mut other_exe = base.clone();
        other_exe.executable = PathBuf::from("/opt/gregg/bin/gregg");
        assert_eq!(
            systemd_unit_ownership(&unit, &other_exe.executable, &other_exe.config),
            ArtifactOwnership::Foreign,
            "a unit naming a different executable must be preserved"
        );

        let mut other_config = base.clone();
        other_config.config = PathBuf::from("/home/ann/other.toml");
        assert_eq!(
            systemd_unit_ownership(&unit, &other_config.executable, &other_config.config),
            ArtifactOwnership::Foreign,
            "a unit naming a different config must be preserved"
        );
    }

    #[test]
    fn an_unparseable_unit_is_unknown_and_therefore_never_removed() {
        let target = target("0123456789abcdef");
        for text in [
            "",
            "not a unit at all",
            "[Service]\nExecStart=",
            "# truncated",
        ] {
            assert_eq!(
                systemd_unit_ownership(text, &target.executable, &target.config),
                ArtifactOwnership::Unknown,
                "unreadable must never read as owned: {text:?}"
            );
        }
    }

    #[test]
    fn systemd_quoting_survives_spaces_quotes_and_backslashes() {
        // The three shapes that break naive whitespace splitting.
        for raw in [
            "/home/ann/My Configs/gregg",
            "/home/ann/od\"d/gregg",
            r"C:\Users\ann\gregg.exe",
        ] {
            let quoted = quote_systemd(raw);
            let expected = PathBuf::from(&quoted);
            let target = StartupTarget::new(&expected, &expected, "0123456789abcdef");
            let unit = render_systemd_user_unit(&target);
            let (parsed_exe, parsed_config) = parse_systemd_exec_start(&unit).expect("round trips");
            assert_eq!(parsed_exe, expected, "executable survives {raw:?}");
            assert_eq!(parsed_config, Some(expected), "config survives {raw:?}");
        }
    }

    #[test]
    fn systemd_quoting_escapes_specifiers_and_variables() {
        let specifiers = "/home/ann/%h/$USER/%%/$$";
        let quoted = quote_systemd(specifiers);
        assert!(quoted.contains("%%h"), "% must be doubled: {quoted}");
        assert!(quoted.contains("$$USER"), "$ must be doubled: {quoted}");
        assert!(quoted.contains("%%%%"), "each % doubles: {quoted}");
        assert!(quoted.contains("$$"), "each $ doubles: {quoted}");
        for raw in [
            "/home/ann/100%%/gregg",
            "/home/ann/$HOME/gregg",
            "/home/ann/%h/$$/gregg",
        ] {
            let quoted = quote_systemd(raw);
            let unit = format!("[Service]\nExecStart={quoted} --config {quoted} daemon run\n");
            let (parsed_exe, parsed_config) =
                parse_systemd_exec_start(&unit).expect("systemd escapes round trip");
            assert_eq!(parsed_exe, PathBuf::from(raw));
            assert_eq!(parsed_config, Some(PathBuf::from(raw)));
        }
    }

    #[test]
    fn a_unit_without_an_explicit_config_is_foreign() {
        // A unit that would read the *default* config is not ours: it would
        // silently serve a different fleet than the one registered.
        let unit = "[Service]\nExecStart=\"/usr/bin/gregg\" daemon run\n";
        let target = target("0123456789abcdef");
        assert_eq!(
            systemd_unit_ownership(unit, &target.executable, &target.config),
            ArtifactOwnership::Foreign
        );
    }

    // ── macOS LaunchAgent ─────────────────────────────────────────────

    #[test]
    fn a_rendered_launchagent_round_trips_and_escapes_xml() {
        let mut odd = target("0123456789abcdef");
        odd.executable = PathBuf::from("/Users/ann/A&B <\"gregg\">");
        let plist = render_launchagent(&odd);
        assert!(plist.contains("&amp;"));
        let arguments = parse_launchagent_program_arguments(&plist).expect("round trips");
        assert_eq!(
            arguments[0], odd.executable,
            "xml entities are undone on parse"
        );
        assert_eq!(arguments[1], Path::new("--config"));
        assert_eq!(arguments[2], odd.config);
        assert_eq!(arguments[3], Path::new("daemon"));
        assert_eq!(arguments[4], Path::new("run"));
        assert_eq!(
            launchagent_ownership(&plist, &odd.executable, &odd.config),
            ArtifactOwnership::Owned
        );
    }

    #[test]
    fn a_rendered_launchagent_round_trips_numeric_xml_entities_to_ownership() {
        let mut odd = target("0123456789abcdef");
        odd.config = PathBuf::from("/Users/ann/A&B <gregg> \"quoted\" 'single'/greggd.toml");
        let plist = render_launchagent(&odd);
        assert_eq!(
            launchagent_ownership(&plist, &odd.executable, &odd.config),
            ArtifactOwnership::Owned
        );
        let numeric = plist
            .replace("&amp;", "&#38;")
            .replace("&lt;", "&#x3C;")
            .replace("&gt;", "&#X3E;");
        let arguments = parse_launchagent_program_arguments(&numeric).expect("round trips");
        assert_eq!(arguments[2], odd.config);
        assert_eq!(
            launchagent_ownership(&numeric, &odd.executable, &odd.config),
            ArtifactOwnership::Owned,
            "numeric character references decode to the same path"
        );
        let with_unknown = "<key>ProgramArguments</key><array><string>/usr/local/bin/gregg</string><string>--config</string><string>/tmp/a&#38;b&#x26;c&bogus;d</string><string>daemon</string><string>run</string></array>";
        let arguments =
            parse_launchagent_program_arguments(with_unknown).expect("unknown entity preserved");
        assert_eq!(arguments[2], PathBuf::from("/tmp/a&b&c&bogus;d"));
    }

    #[test]
    fn a_foreign_plist_with_our_label_is_still_preserved() {
        let target = target("0123456789abcdef");
        // A hostile artifact can carry any label; only the argument vector is
        // the ownership proof.
        let plist = "<?xml version=\"1.0\"?>\n<plist><dict>\n\
             <key>Label</key><string>com.eggstack.gregg-client-0123456789abcdef</string>\n\
             <key>ProgramArguments</key><array><string>/usr/bin/other</string></array>\n\
             </dict></plist>";
        assert_eq!(
            launchagent_ownership(plist, &target.executable, &target.config),
            ArtifactOwnership::Foreign
        );
    }

    #[test]
    fn a_plist_without_program_arguments_is_unknown() {
        let target = target("0123456789abcdef");
        assert_eq!(
            launchagent_ownership(
                "<plist><dict><key>Label</key><string>x</string></dict></plist>",
                &target.executable,
                &target.config
            ),
            ArtifactOwnership::Unknown
        );
    }

    // ── Windows Startup folder ────────────────────────────────────────

    #[test]
    fn a_rendered_startup_entry_round_trips_with_spaces_in_paths() {
        let mut odd = target("0123456789abcdef");
        odd.executable = PathBuf::from(r"C:\Program Files\Gregg\gregg.exe");
        odd.config = PathBuf::from(r"C:\Users\ann My Data\gregg.toml");
        let entry = render_windows_startup_entry(&odd);
        let (parsed_exe, parsed_config) = parse_windows_startup_entry(&entry).expect("round trips");
        assert_eq!(parsed_exe, odd.executable);
        assert_eq!(parsed_config, Some(odd.config.clone()));
        assert_eq!(
            windows_entry_ownership(&entry, &odd.executable, &odd.config),
            ArtifactOwnership::Owned
        );
    }

    #[test]
    fn a_rendered_startup_entry_round_trips_percent_paths() {
        let mut odd = target("0123456789abcdef");
        odd.executable = PathBuf::from(r"C:\100% Gregg\gregg.exe");
        odd.config = PathBuf::from(r"C:\Users\ann\100% data\gregg.toml");
        let entry = render_windows_startup_entry(&odd);
        assert!(
            entry.contains("100%% Gregg"),
            "rendered batch escapes %: {entry}"
        );
        assert!(
            entry.contains("100%% data"),
            "rendered batch escapes %: {entry}"
        );
        let (parsed_exe, parsed_config) = parse_windows_startup_entry(&entry).expect("round trips");
        assert_eq!(parsed_exe, odd.executable);
        assert_eq!(parsed_config, Some(odd.config.clone()));
        assert_eq!(
            windows_entry_ownership(&entry, &odd.executable, &odd.config),
            ArtifactOwnership::Owned
        );
        let instructions = render_instructions(StartupMethod::WindowsStartupFolder, &odd);
        assert!(
            instructions.contains("100%% Gregg"),
            "hand-copy instructions use the same batch escaping: {instructions}"
        );
    }

    #[test]
    fn a_startup_entry_without_our_marker_is_unknown_not_owned() {
        let target = target("0123456789abcdef");
        let foreign = "@echo off\r\nstart \"\" \"C:\\Windows\\System32\\calc.exe\"\r\n";
        assert_eq!(
            windows_entry_ownership(foreign, &target.executable, &target.config),
            ArtifactOwnership::Unknown
        );
    }

    #[test]
    fn startup_execution_cannot_reach_a_privileged_or_shell_program() {
        // The allowlist is the entire safety argument for "no internal sudo",
        // so it is asserted rather than trusted.
        for forbidden in [
            "sudo",
            "su",
            "doas",
            "pkexec",
            "sh",
            "bash",
            "powershell",
            "cmd",
        ] {
            assert!(
                !crate::startup_support::is_allowed(forbidden),
                "{forbidden} must never be executable from the startup path"
            );
            assert!(
                crate::startup_support::run_bounded(
                    forbidden,
                    &["-c", "echo should-not-run"],
                    Duration::from_secs(1)
                )
                .is_none(),
                "{forbidden} must not be spawned even when asked"
            );
        }
        // The managers that *are* allowed are exactly the user-scoped ones.
        for allowed in ["systemctl", "launchctl", "crontab", "schtasks", "id"] {
            assert!(crate::startup_support::is_allowed(allowed));
        }
    }

    // ── Cron fallback ─────────────────────────────────────────────────

    #[test]
    fn the_cron_watchdog_merges_without_disturbing_other_jobs() {
        let target = target("0123456789abcdef");
        let existing = "0 5 * * * /usr/bin/backup --nightly\n";
        let merged = merge_cron_block(existing, &render_cron_watchdog(&target));
        assert!(
            merged.contains("/usr/bin/backup --nightly"),
            "an unrelated job must survive: {merged}"
        );
        assert!(merged.contains("daemon run"));
        assert_eq!(
            cron_block_ownership(&merged, &target.executable, &target.config),
            ArtifactOwnership::Owned
        );
    }

    #[test]
    fn cron_ownership_requires_an_exact_command_not_a_substring() {
        let target = target("0123456789abcdef");
        let words = format!(
            "{} --config {} daemon run",
            shell_quote(&target.executable.to_string_lossy()),
            shell_quote(&target.config.to_string_lossy()),
        );
        let commented = format!("# note: {words}\n");
        assert_eq!(
            cron_block_ownership(&commented, &target.executable, &target.config),
            ArtifactOwnership::Unknown,
            "a comment mentioning the command is not ownership evidence"
        );
        for claimed in [
            words.clone(),
            format!("@reboot {words}"),
            format!("@reboot {words} >> /dev/null 2>&1"),
        ] {
            let table = format!("0 5 * * * /usr/bin/backup\n{claimed}\n");
            assert_eq!(
                cron_block_ownership(&table, &target.executable, &target.config),
                ArtifactOwnership::Owned,
                "an exact unmarked owned command line is ours: {claimed}"
            );
            let (remaining, removed) = remove_cron_block_for(&table, &target);
            assert!(removed, "the exact unmarked command line is removable");
            assert!(remaining.contains("/usr/bin/backup"));
            assert!(!remaining.contains("daemon run"));
        }
    }

    #[test]
    fn a_prefix_identity_does_not_own_a_longer_identity_block() {
        let short = target("abc");
        let long = target("abcdef");
        let block = render_cron_watchdog(&long);
        let (remaining, removed) = remove_cron_block(&block, &short.identity);
        assert!(!removed, "a longer identity is a different config");
        assert!(remaining.contains(&long.identity));
        assert!(remaining.contains("daemon run"));

        let merged = merge_cron_block(&block, &render_cron_watchdog(&short));
        assert_eq!(
            merged.matches("daemon run").count(),
            2,
            "the longer-identity block must survive a merge for the shorter one: {merged}"
        );
        assert!(merged.contains(&format!("# gregg-client-daemon {}", long.identity)));
        assert!(merged.contains(&format!("# gregg-client-daemon {}", short.identity)));
    }

    #[test]
    fn a_job_after_an_orphaned_marker_survives_merge_and_removal() {
        let target = target("0123456789abcdef");
        let orphaned = format!(
            "# gregg-client-daemon {}\n0 5 * * * /usr/bin/backup\n",
            target.identity
        );
        let merged = merge_cron_block(&orphaned, &render_cron_watchdog(&target));
        assert!(
            merged.contains("/usr/bin/backup"),
            "an edited/orphaned marker must not swallow the operator's job: {merged}"
        );
        let (remaining, changed) = remove_cron_block(&orphaned, &target.identity);
        assert!(changed);
        assert!(
            remaining.contains("/usr/bin/backup"),
            "removal must preserve the job after an orphaned marker: {remaining}"
        );
    }

    #[test]
    fn re_installing_replaces_only_our_own_block() {
        let target = target("0123456789abcdef");
        let mut merged = merge_cron_block(
            "0 5 * * * /usr/bin/backup\n",
            &render_cron_watchdog(&target),
        );
        let once = merged.matches("daemon run").count();
        merged = merge_cron_block(&merged, &render_cron_watchdog(&target));
        assert_eq!(
            merged.matches("daemon run").count(),
            once,
            "a rerun must not accumulate duplicate watchdog lines"
        );
        assert!(merged.contains("/usr/bin/backup"));
    }

    #[test]
    fn crlf_crontab_lines_keep_their_terminators_through_merge_and_removal() {
        let target = target("0123456789abcdef");
        let unrelated = "0 5 * * * /usr/bin/backup --nightly\r\nOTHER=1\r\n\r\n";
        let block = render_cron_watchdog(&target);
        let merged = merge_cron_block(unrelated, &block);
        assert!(
            merged.starts_with(unrelated),
            "unrelated CRLF lines and trailing blank line survive byte-for-byte: {merged:?}"
        );
        assert!(
            merged.ends_with(&block),
            "the managed block is appended: {merged:?}"
        );
        assert_eq!(
            merged.matches("daemon run").count(),
            1,
            "the rendered block is appended once: {merged:?}"
        );
        let rerun = merge_cron_block(&merged, &block);
        assert_eq!(rerun, merged, "a rerun is byte-idempotent over CRLF lines");
        let (removed, changed) = remove_cron_block_for(&merged, &target);
        assert!(changed);
        assert_eq!(
            removed, unrelated,
            "removal restores the unrelated lines byte-for-byte"
        );

        // An unmarked managed command terminated with CRLF is recognized,
        // replaced by the marker block, and never duplicated.
        let backup = "0 5 * * * /usr/bin/backup\r\n";
        let crlf_command = format!(
            "{backup}{}\r\n",
            cron_command_line(&target.executable, &target.config)
        );
        assert_eq!(
            cron_block_ownership(&crlf_command, &target.executable, &target.config),
            ArtifactOwnership::Owned,
            "a CRLF-terminated exact command is ownership evidence"
        );
        let replaced = merge_cron_block(&crlf_command, &block);
        assert!(
            replaced.starts_with(backup),
            "the unrelated CRLF line survives replacement: {replaced:?}"
        );
        assert_eq!(
            replaced.matches("daemon run").count(),
            1,
            "the CRLF unmarked command is replaced, not duplicated: {replaced:?}"
        );
        assert_eq!(replaced.matches(&cron_marker(&target.identity)).count(), 1);
        let (removed_command, changed) = remove_cron_block_for(&crlf_command, &target);
        assert!(changed);
        assert_eq!(removed_command, backup);
    }

    #[test]
    fn removing_our_cron_block_leaves_every_other_job_and_is_idempotent() {
        let target = target("0123456789abcdef");
        let merged = merge_cron_block(
            "0 5 * * * /usr/bin/backup\n30 1 * * * /usr/bin/rotate\n",
            &render_cron_watchdog(&target),
        );
        let (removed, changed) = remove_cron_block(&merged, &target.identity);
        assert!(changed);
        assert!(removed.contains("/usr/bin/backup"));
        assert!(removed.contains("/usr/bin/rotate"));
        assert!(!removed.contains("daemon run"));
        let (_, again) = remove_cron_block(&removed, &target.identity);
        assert!(!again, "removal is idempotent");
    }

    #[test]
    fn a_user_job_added_after_our_block_survives_a_rerun_and_an_uninstall() {
        let target = target("0123456789abcdef");
        let before = "0 3 * * * /usr/bin/backup.sh\n";
        let merged = merge_cron_block(before, &render_cron_watchdog(&target));
        // `crontab -e` after install: the operator's own job lands after the
        // block, and the managed block is the tail with no blank line after it.
        let edited = format!("{merged}*/5 * * * * /usr/bin/my-own-job.sh\n");
        assert_eq!(
            cron_block_ownership(&edited, &target.executable, &target.config),
            ArtifactOwnership::Owned,
            "the edited table is still ours to rewrite"
        );

        let rerun = merge_cron_block(&edited, &render_cron_watchdog(&target));
        assert!(
            rerun.contains("/usr/bin/my-own-job.sh"),
            "a rerun must not destroy a job added after the block: {rerun}"
        );
        assert!(
            rerun.contains("/usr/bin/backup.sh"),
            "a rerun must not disturb a job before the block: {rerun}"
        );

        let (uninstalled, removed) = remove_cron_block(&edited, &target.identity);
        assert!(removed);
        assert!(
            uninstalled.contains("/usr/bin/my-own-job.sh"),
            "an uninstall must not destroy a job added after the block: {uninstalled}"
        );
        assert!(uninstalled.contains("/usr/bin/backup.sh"));
        assert!(!uninstalled.contains("daemon run"));
    }

    #[test]
    fn a_second_config_merges_over_a_foreign_block_and_keeps_jobs() {
        let a = target("0123456789abcdef");
        let mut b = target("fedcba9876543210");
        b.config = PathBuf::from("/home/ann/other.toml");
        let first = merge_cron_block("0 5 * * * /usr/bin/backup\n", &render_cron_watchdog(&a));
        let ownership_a = cron_block_ownership(&first, &a.executable, &a.config);
        let ownership_b = cron_block_ownership(&first, &b.executable, &b.config);
        assert_eq!(ownership_a, ArtifactOwnership::Owned);
        assert_eq!(ownership_b, ArtifactOwnership::Foreign);
        assert!(
            cron_install_may_merge(&ownership_b),
            "another config's managed block is merged, not refused"
        );
        assert!(!cron_install_may_merge(&ArtifactOwnership::Unknown));
        let merged = merge_cron_block(&first, &render_cron_watchdog(&b));
        assert_eq!(merged.matches("daemon run").count(), 2, "{merged}");
        assert!(merged.contains("/usr/bin/backup"));
        assert!(merged.contains(&format!("# gregg-client-daemon {}", a.identity)));
        assert!(merged.contains(&format!("# gregg-client-daemon {}", b.identity)));
        assert_eq!(
            cron_block_ownership(&merged, &b.executable, &b.config),
            ArtifactOwnership::Owned
        );
    }

    #[test]
    fn another_configs_cron_block_is_foreign_to_this_one() {
        let a = target("0123456789abcdef");
        // A different config *path* is what makes this a different config; the
        // identity digest is derived from that path, so the two cannot agree by
        // accident.
        let mut b = target("fedcba9876543210");
        b.config = PathBuf::from("/home/ann/other.toml");
        let block = render_cron_watchdog(&a);
        assert_eq!(
            cron_block_ownership(&block, &b.executable, &b.config),
            ArtifactOwnership::Foreign,
            "one config's watchdog must not be removable by another"
        );
        let (_, removed) = remove_cron_block(&block, &b.identity);
        assert!(!removed);
    }

    #[test]
    fn an_untouched_crontab_is_unknown_and_never_rewritten() {
        let target = target("0123456789abcdef");
        assert_eq!(
            cron_block_ownership(
                "0 5 * * * /usr/bin/backup\n",
                &target.executable,
                &target.config
            ),
            ArtifactOwnership::Unknown,
            "a crontab with no Gregg marker is not ours to rewrite"
        );
        assert_eq!(
            cron_block_ownership("", &target.executable, &target.config),
            ArtifactOwnership::Absent
        );
    }

    #[test]
    fn shell_quoting_neutralizes_injection_shaped_paths() {
        // A config path is attacker-influenced only through the operator, but
        // a startup registration is executed by a shell or a manager, so the
        // quoting has to be right regardless.
        let hostile = "/tmp/a;rm -rf ~/$(whoami)'\"x";
        let quoted = shell_quote(hostile);
        assert!(quoted.starts_with('\'') && quoted.ends_with('\''));
        assert!(!quoted[1..quoted.len() - 1].contains("';'"));
    }

    // ── Inspection and removal decisions ──────────────────────────────

    #[test]
    fn only_a_proven_owner_is_ever_removed() {
        // The ownership-to-action decision is pure, so it is tested directly
        // rather than by probing the developer's real crontab — a unit test
        // must never depend on, or read, real manager state.
        assert_eq!(
            action_for(&ArtifactOwnership::Owned),
            UninstallAction::RemoveOwned
        );
        assert_eq!(
            action_for(&ArtifactOwnership::Absent),
            UninstallAction::AlreadyAbsent
        );
        assert_eq!(
            action_for(&ArtifactOwnership::Foreign),
            UninstallAction::PreservedForeign
        );
        assert_eq!(
            action_for(&ArtifactOwnership::Unknown),
            UninstallAction::PreservedUnknown,
            "unprovable ownership must never become a removal"
        );
    }

    #[test]
    fn instructions_are_never_privileged_and_always_name_the_config() {
        let target = target("0123456789abcdef");
        for method in [
            StartupMethod::SystemdUser,
            StartupMethod::LaunchdUser,
            StartupMethod::WindowsStartupFolder,
            StartupMethod::Cron,
        ] {
            let text = render_instructions(method, &target);
            assert!(
                !text.contains("sudo"),
                "{method} instructions must never suggest elevation: {text}"
            );
            assert!(
                text.contains("gregg daemon status"),
                "{method} instructions must say how to verify"
            );
            assert!(
                text.contains("daemon run"),
                "{method} must show the command"
            );
        }
        // The systemd text must be scoped to the user manager and include the
        // unit it tells the operator to save.
        let systemd = render_instructions(StartupMethod::SystemdUser, &target);
        assert!(systemd.contains("systemctl --user"));
        assert!(!systemd.contains("sudo systemctl"));
        assert!(systemd.contains("[Unit]"), "unit body present: {systemd}");
        assert!(
            systemd.contains("ExecStart="),
            "unit body present: {systemd}"
        );
        let launchd = render_instructions(StartupMethod::LaunchdUser, &target);
        assert!(launchd.contains("<plist"), "plist body present: {launchd}");
        assert!(
            launchd.contains("ProgramArguments"),
            "plist body present: {launchd}"
        );
    }

    #[test]
    fn startup_install_failure_returns_instructions_in_the_error() {
        let target = target("0123456789abcdef");
        let message = install_failure_message(
            &StartupError::Manager {
                command: "systemctl".to_owned(),
                message: "boom".to_owned(),
            },
            StartupMethod::SystemdUser,
            &target,
        );
        assert!(message.contains("could not register user startup"));
        assert!(message.contains("boom"));
        assert!(message.contains("[Unit]"));
        assert!(message.contains("gregg daemon status"));
    }

    // ── Multi-method inspection and removal ───────────────────────────

    #[test]
    fn candidate_methods_cover_both_sessions_on_linux_and_bsd() {
        assert_eq!(
            candidate_methods("linux"),
            &[StartupMethod::SystemdUser, StartupMethod::Cron],
            "a systemd-available session must still look for a stale cron block"
        );
        for os in ["freebsd", "openbsd", "netbsd"] {
            assert_eq!(
                candidate_methods(os),
                &[StartupMethod::SystemdUser, StartupMethod::Cron],
                "{os} must inspect both user systemd and cron"
            );
        }
        assert_eq!(candidate_methods("macos"), &[StartupMethod::LaunchdUser]);
        assert_eq!(
            candidate_methods("windows"),
            &[StartupMethod::WindowsStartupFolder]
        );
        assert_eq!(candidate_methods("plan9"), &[StartupMethod::Cron]);
    }

    #[test]
    fn an_owned_cron_block_is_found_when_the_session_prefers_systemd() {
        let target = target("0123456789abcdef");
        assert_eq!(
            method_for("linux", true),
            StartupMethod::SystemdUser,
            "a fresh install would pick user systemd"
        );
        let crontab = render_cron_watchdog(&target);
        let inspected =
            inspect_all_with_reader(&target, candidate_methods("linux"), &|| Ok(crontab.clone()));
        assert_eq!(inspected.len(), 2);
        assert_eq!(inspected[0].method, StartupMethod::SystemdUser);
        assert_eq!(inspected[1].method, StartupMethod::Cron);
        assert_eq!(
            inspected[1].step.action,
            UninstallAction::RemoveOwned,
            "the stale cron registration is still found"
        );
        assert_eq!(inspected[1].step.artifact, PathBuf::from("(user crontab)"));
    }

    #[cfg(unix)]
    #[test]
    fn an_owned_systemd_unit_is_found_when_the_session_prefers_cron() {
        let identity = format!("t4drift{}", std::process::id());
        let target = StartupTarget::new(
            Path::new("/tmp/t4drift/gregg"),
            Path::new("/tmp/t4drift/gregg.toml"),
            &identity,
        );
        assert_eq!(
            method_for("linux", false),
            StartupMethod::Cron,
            "a fresh install would pick cron"
        );
        let unit = systemd_user_unit_path(&target);
        if let Some(parent) = unit.parent() {
            std::fs::create_dir_all(parent).expect("unit parent");
        }
        std::fs::write(&unit, render_systemd_user_unit(&target)).expect("writes unit");
        let inspected =
            inspect_all_with_reader(&target, candidate_methods("linux"), &|| Ok(String::new()));
        let _ = std::fs::remove_file(&unit);
        assert_eq!(inspected.len(), 2);
        assert_eq!(
            inspected[0].step.action,
            UninstallAction::RemoveOwned,
            "the stale systemd registration is still found"
        );
        assert_eq!(inspected[0].step.artifact, unit);
        assert_eq!(
            inspected[1].step.action,
            UninstallAction::AlreadyAbsent,
            "the empty crontab reports absence without touching the manager"
        );
    }

    #[test]
    fn removing_all_candidates_continues_after_failures_and_returns_the_first_error() {
        let mut attempted = Vec::new();
        let outcome = accumulate_uninstall_attempts(
            &[
                StartupMethod::SystemdUser,
                StartupMethod::Cron,
                StartupMethod::LaunchdUser,
            ],
            |method| {
                attempted.push(method);
                let step = UninstallStep {
                    artifact: PathBuf::from(format!("artifact-{method}")),
                    action: match method {
                        StartupMethod::SystemdUser | StartupMethod::Cron => {
                            UninstallAction::RemoveOwned
                        }
                        StartupMethod::LaunchdUser => UninstallAction::PreservedForeign,
                        StartupMethod::WindowsStartupFolder => UninstallAction::AlreadyAbsent,
                    },
                };
                match method {
                    StartupMethod::SystemdUser => (
                        step,
                        Err(StartupError::Manager {
                            command: "systemctl --user".to_owned(),
                            message: "first manager down".to_owned(),
                        }),
                    ),
                    StartupMethod::Cron => (
                        step,
                        Err(StartupError::Manager {
                            command: "crontab -".to_owned(),
                            message: "second manager down".to_owned(),
                        }),
                    ),
                    _ => (step, Ok(())),
                }
            },
        );
        assert_eq!(
            attempted,
            [
                StartupMethod::SystemdUser,
                StartupMethod::Cron,
                StartupMethod::LaunchdUser
            ],
            "a failure must not stop later candidates from being attempted"
        );
        assert_eq!(outcome.removals.len(), 3);
        assert!(outcome.removals[0]
            .error
            .as_deref()
            .is_some_and(|message| message.contains("first manager down")));
        assert!(outcome.removals[1]
            .error
            .as_deref()
            .is_some_and(|message| message.contains("second manager down")));
        assert_eq!(outcome.removals[2].error, None);
        assert_eq!(
            outcome.removals[2].step.action,
            UninstallAction::PreservedForeign,
            "foreign artifacts stay reported as preserved"
        );
        let first = outcome
            .first_error
            .expect("the first failure is retained after all attempts");
        assert!(
            first.to_string().contains("first manager down"),
            "the returned error must be the first failure: {first}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn uninstall_all_with_reports_each_candidate_without_touching_absent_artifacts() {
        let identity = format!("t4absent{}", std::process::id());
        let target = StartupTarget::new(
            Path::new("/tmp/t4absent/gregg"),
            Path::new("/tmp/t4absent/gregg.toml"),
            &identity,
        );
        let outcome = uninstall_all_with(
            &target,
            &[StartupMethod::LaunchdUser, StartupMethod::SystemdUser],
        );
        assert_eq!(outcome.removals.len(), 2);
        assert!(outcome.first_error.is_none());
        for removal in outcome.removals {
            assert_eq!(
                removal.step.action,
                UninstallAction::AlreadyAbsent,
                "{} had no artifact to remove",
                removal.method
            );
        }
    }
    // ── Cycle-5 regression coverage ──────────────────────────────────

    #[test]
    fn an_orphaned_marker_never_swallows_a_managed_shaped_operator_job() {
        let target = target("0123456789abcdef");
        let operator_job =
            "@reboot /usr/bin/backup --config /etc/backup.toml daemon run >> /dev/null 2>&1";
        let orphaned = format!(
            "# gregg-client-daemon {}\n{operator_job}\n",
            target.identity
        );
        let block = render_cron_watchdog(&target);

        let merged = merge_cron_block(&orphaned, &block);
        assert!(
            merged.contains(operator_job),
            "a strict managed-shaped job for another target survives a merge: {merged}"
        );
        assert_eq!(
            merged.matches("daemon run").count(),
            2,
            "the operator's job and the new watchdog both exist: {merged}"
        );

        let (remaining, removed) = remove_cron_block_for(&orphaned, &target);
        assert!(removed, "the target marker itself is removed");
        assert!(
            remaining.contains(operator_job),
            "a job after an orphaned marker survives removal: {remaining}"
        );

        // An edited line that no longer has the managed grammar is preserved
        // too, even though the marker itself is ours.
        let edited = format!(
            "# gregg-client-daemon {}\n@reboot \"/unterminated --config x daemon run\n",
            target.identity
        );
        let (remaining, removed) = remove_cron_block_for(&edited, &target);
        assert!(removed);
        assert!(
            remaining.contains("@reboot \"/unterminated"),
            "malformed operator text is not swallowed: {remaining}"
        );
    }

    #[test]
    fn installing_removes_an_existing_exact_unmarked_owned_command() {
        let target = target("0123456789abcdef");
        let words = cron_command_words(&target.executable, &target.config);
        for unmarked in [
            words.clone(),
            format!("@reboot {words}"),
            cron_command_line(&target.executable, &target.config),
        ] {
            let existing = format!("0 5 * * * /usr/bin/backup\n{unmarked}\n");
            assert_eq!(
                cron_block_ownership(&existing, &target.executable, &target.config),
                ArtifactOwnership::Owned,
                "the exact unmarked line is ownership evidence"
            );
            let merged = merge_cron_block(&existing, &render_cron_watchdog(&target));
            assert!(merged.contains("/usr/bin/backup"));
            assert_eq!(
                merged.matches("daemon run").count(),
                1,
                "install replaces the unmarked line instead of duplicating it: {merged}"
            );
            assert_eq!(
                merged.matches(&cron_marker(&target.identity)).count(),
                1,
                "the managed marker is present once: {merged}"
            );
            let rerun = merge_cron_block(&merged, &render_cron_watchdog(&target));
            assert_eq!(
                rerun.matches("daemon run").count(),
                1,
                "a rerun remains idempotent: {rerun}"
            );
        }
    }

    #[cfg(unix)]
    struct TempTree(PathBuf);

    #[cfg(unix)]
    impl TempTree {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "gregg-client-startup-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("temp dir");
            Self(path)
        }
    }

    #[cfg(unix)]
    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn cron_ownership_uses_path_equivalence_and_keeps_a_foreign_config() {
        use std::os::unix::fs::symlink;

        let tree = TempTree::new("cron-symlink");
        let real_executable = tree.0.join("real-gregg");
        let real_config = tree.0.join("real.toml");
        std::fs::write(&real_executable, b"#!/bin/sh\n").expect("exe");
        std::fs::write(&real_config, b"").expect("config");
        let link_executable = tree.0.join("link-gregg");
        let link_config = tree.0.join("link.toml");
        symlink(&real_executable, &link_executable).expect("exe symlink");
        symlink(&real_config, &link_config).expect("config symlink");

        let identity = "0123456789abcdef";
        let rendered = StartupTarget::new(&real_executable, &real_config, identity);
        let linked = StartupTarget::new(&link_executable, &link_config, identity);
        let block = render_cron_watchdog(&rendered);
        assert_eq!(
            cron_block_ownership(&block, &linked.executable, &linked.config),
            ArtifactOwnership::Owned,
            "symlink and real path name the same managed block"
        );

        let mut foreign = linked.clone();
        foreign.config = tree.0.join("other.toml");
        assert_eq!(
            cron_block_ownership(&block, &foreign.executable, &foreign.config),
            ArtifactOwnership::Foreign,
            "a different config path stays foreign"
        );

        let (remaining, removed) = remove_cron_block_for(&block, &linked);
        assert!(removed, "equivalent paths remove the managed block");
        assert!(
            !remaining.contains("daemon run"),
            "the managed command is gone: {remaining}"
        );
    }

    #[test]
    fn systemd_control_characters_round_trip_in_one_unit_line() {
        let mut odd = target("0123456789abcdef");
        odd.executable = PathBuf::from("/home/ann/a\nb\tc\u{7}\u{8}\u{b}\u{c}\r\u{85}\\\"g/gregg");
        odd.config = PathBuf::from("/home/ann/c\nfig\t\u{1b}[31m/gregg.toml");
        let unit = render_systemd_user_unit(&odd);
        let exec_lines: Vec<&str> = unit
            .lines()
            .filter(|line| line.trim().starts_with("ExecStart="))
            .collect();
        assert_eq!(exec_lines.len(), 1, "the unit has one ExecStart line");
        let exec_line = exec_lines[0];
        assert!(
            !exec_line.contains('\t') && !exec_line.contains('\u{1b}'),
            "control bytes are escaped into the single line: {exec_line}"
        );
        assert!(exec_line.contains("\\n"), "newline escape: {exec_line}");
        assert!(exec_line.contains("\\t"), "tab escape: {exec_line}");
        assert!(exec_line.contains("\\a"), "bell escape: {exec_line}");
        assert!(exec_line.contains("\\x1b"), "hex escape: {exec_line}");
        assert!(exec_line.contains("\\x85"), "control escape: {exec_line}");
        let (parsed_exe, parsed_config) =
            parse_systemd_exec_start(&unit).expect("control characters round trip");
        assert_eq!(parsed_exe, odd.executable);
        assert_eq!(parsed_config, Some(odd.config.clone()));
        assert_eq!(
            systemd_unit_ownership(&unit, &odd.executable, &odd.config),
            ArtifactOwnership::Owned
        );
    }

    #[test]
    fn systemd_exec_start_decodes_hand_written_c_and_numeric_escapes() {
        let unit = "[Service]\nExecStart=/usr/bin/gr\\x65\\u0067\\147 --config /tmp/a\\sb\\t\\x41\\u0042\\103 daemon run\n";
        let (parsed_exe, parsed_config) =
            parse_systemd_exec_start(unit).expect("all systemd escapes decode");
        assert_eq!(parsed_exe, PathBuf::from("/usr/bin/gregg"));
        assert_eq!(parsed_config, Some(PathBuf::from("/tmp/a b\tABC")));
    }

    #[test]
    fn malformed_systemd_artifacts_are_unknown_and_never_owned() {
        let target = target("0123456789abcdef");
        for text in [
            "[Service]\nExecStart=\"/usr/bin/gregg --config /home/ann/.config/gregg/gregg.toml daemon run\n",
            "[Service]\nExecStart=\"/usr/bin/gregg\\q --config /home/ann/.config/gregg/gregg.toml daemon run\"\n",
            "[Service]\nExecStart=\"/usr/bin/gregg\\xZZ --config /home/ann/.config/gregg/gregg.toml daemon run\"\n",
            "[Service]\nExecStart=\"/usr/bin/gregg\\777 --config /home/ann/.config/gregg/gregg.toml daemon run\"\n",
            "[Service]\nExecStart=\"/usr/bin/gregg\\u12 --config /home/ann/.config/gregg/gregg.toml daemon run\"\n",
            "[Service]\nExecStart=/usr/bin/gregg \\\n",
        ] {
            assert_eq!(
                systemd_unit_ownership(text, &target.executable, &target.config),
                ArtifactOwnership::Unknown,
                "malformed ExecStart must stay unknown: {text:?}"
            );
        }
    }

    #[test]
    fn instructions_quote_paths_where_they_are_command_words() {
        let mut odd = target("0123456789abcdef");
        odd.executable = PathBuf::from("/home/ann/My Apps/gregg");
        odd.config = PathBuf::from("/home/ann/My Configs/gregg'o.toml");
        let quoted_exe = shell_quote(&odd.executable.to_string_lossy());
        let quoted_config = shell_quote(&odd.config.to_string_lossy());
        let exact_command = format!("{quoted_exe} --config {quoted_config} daemon run");

        for method in [
            StartupMethod::SystemdUser,
            StartupMethod::LaunchdUser,
            StartupMethod::Cron,
        ] {
            let text = render_instructions(method, &odd);
            assert!(
                text.contains(&exact_command),
                "{method} must quote the executable and config as command words: {text}"
            );
        }

        let systemd = render_instructions(StartupMethod::SystemdUser, &odd);
        let unit_path = systemd_user_unit_path(&odd);
        let unit_dir = unit_path.parent().expect("unit parent");
        assert!(systemd.contains(&format!(
            "mkdir -p {}",
            shell_quote(&unit_dir.to_string_lossy())
        )));
        assert!(systemd.contains(&format!("rm {}", shell_quote(&unit_path.to_string_lossy()))));
        assert!(systemd.contains(&render_systemd_user_unit(&odd)));

        let launchd = render_instructions(StartupMethod::LaunchdUser, &odd);
        let plist_path = launchagent_path(&odd);
        let quoted_plist = shell_quote(&plist_path.to_string_lossy());
        assert!(launchd.contains(&format!("launchctl load -w {quoted_plist}")));
        assert!(launchd.contains(&format!("rm {quoted_plist}")));
        assert!(launchd.contains(&render_launchagent(&odd)));

        let mut windows = target("0123456789abcdef");
        windows.executable = PathBuf::from(r"C:\Program Files\Gregg\gregg.exe");
        windows.config = PathBuf::from(r"C:\Users\ann My Data\gregg.toml");
        let instructions = render_instructions(StartupMethod::WindowsStartupFolder, &windows);
        let windows_command = format!(
            "{} --config {} daemon run",
            gregg_update::windows_shell_quote(&windows.executable),
            gregg_update::windows_shell_quote(&windows.config)
        );
        assert!(
            instructions.contains(&windows_command),
            "Windows instructions use double-quoted command words: {instructions}"
        );
    }

    // ── Cycle-6 corrective-pass regressions (F23–F27) ─────────────────

    #[test]
    fn crontab_stdout_is_content_and_stderr_is_only_diagnostics() {
        let warning = crate::startup_support::ManagerOutput {
            stdout: "0 5 * * * /usr/bin/backup\n".to_owned(),
            stderr: "warning: crontab spool deprecated\n".to_owned(),
            code: Some(0),
            lossless: true,
        };
        assert_eq!(
            crontab_read_outcome(&warning).expect("a warning does not fail the read"),
            "0 5 * * * /usr/bin/backup\n",
            "a warning on stderr must never be written into the table"
        );

        let absent = crate::startup_support::ManagerOutput {
            stdout: String::new(),
            stderr: "no crontab for ann\n".to_owned(),
            code: Some(1),
            lossless: true,
        };
        assert_eq!(
            crontab_read_outcome(&absent).expect("absence is an empty table"),
            ""
        );

        let refused = crate::startup_support::ManagerOutput {
            stdout: String::new(),
            stderr: "permission denied\n".to_owned(),
            code: Some(1),
            lossless: true,
        };
        let error =
            crontab_read_outcome(&refused).expect_err("an unexplained failure fails closed");
        assert!(error.to_string().contains("permission denied"), "{error}");
    }

    #[test]
    fn a_newline_path_fails_loudly_instead_of_claiming_an_install() {
        for newline_in_executable in [false, true] {
            let mut odd = target("0123456789abcdef");
            if newline_in_executable {
                odd.executable = PathBuf::from("/home/ann/bin/gre\ngg");
            } else {
                odd.config = PathBuf::from("/home/ann/a\nb/gregg.toml");
            }
            let state = std::cell::RefCell::new(String::new());
            let writes = std::cell::Cell::new(0usize);
            let result = install_cron_with(&odd, &|| Ok(state.borrow().clone()), &|contents| {
                writes.set(writes.get() + 1);
                *state.borrow_mut() = contents.to_owned();
                Ok(())
            });
            let error = result.expect_err("an unparseable rendered block must not be Installed");
            assert!(
                error.to_string().contains("could not be parsed"),
                "the error names the parse failure: {error}"
            );
            assert_eq!(
                writes.get(),
                0,
                "nothing is written when the rendered block cannot be merged"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_startup_paths_fail_before_any_cron_access() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        for in_executable in [false, true] {
            let mut odd = target("0123456789abcdef");
            let bad = PathBuf::from(OsString::from_vec(b"/home/ann/bad-\xff.toml".to_vec()));
            if in_executable {
                odd.executable = bad;
            } else {
                odd.config = bad;
            }
            let reads = std::cell::Cell::new(0usize);
            let writes = std::cell::Cell::new(0usize);
            let result = install_cron_with(
                &odd,
                &|| {
                    reads.set(reads.get() + 1);
                    Ok(String::new())
                },
                &|_contents| {
                    writes.set(writes.get() + 1);
                    Ok(())
                },
            );
            let error = result.expect_err("a non-UTF-8 path must fail before cron access");
            let message = error.to_string();
            assert!(message.contains("not valid UTF-8"), "{message}");
            assert_eq!(reads.get(), 0, "crontab must not be read");
            assert_eq!(writes.get(), 0, "crontab must not be written");
        }
    }

    #[test]
    fn xml_invalid_launchd_paths_fail_before_the_plist_is_written() {
        for in_executable in [false, true] {
            let identity = format!("cycle8xml{}-{in_executable}", std::process::id());
            let mut odd = StartupTarget::new(
                Path::new("/home/ann/bin/gregg"),
                Path::new("/home/ann/.config/gregg/gregg.toml"),
                &identity,
            );
            if in_executable {
                odd.executable = PathBuf::from("/home/ann/bin/gregg-\u{1}");
            } else {
                odd.config = PathBuf::from("/home/ann/bad-\u{1}.toml");
            }
            let artifact = launchagent_path(&odd);
            let _ = std::fs::remove_file(&artifact);
            assert!(!artifact.exists());
            let error = install_with(&odd, StartupMethod::LaunchdUser)
                .expect_err("an XML-1.0-invalid path must not write a plist");
            let message = error.to_string();
            assert!(message.contains("XML-1.0-invalid"), "{message}");
            assert!(
                message.contains(if in_executable {
                    "executable"
                } else {
                    "config"
                }),
                "the error names the offending path: {message}"
            );
            let written = artifact.exists();
            if written {
                let _ = std::fs::remove_file(&artifact);
            }
            assert!(!written, "nothing is written before validation");
        }
    }

    #[test]
    fn a_cron_install_self_checks_the_written_table() {
        let target = target("0123456789abcdef");
        let state = std::cell::RefCell::new(String::new());
        let installed = install_cron_with(&target, &|| Ok(state.borrow().clone()), &|contents| {
            *state.borrow_mut() = contents.to_owned();
            Ok(())
        })
        .expect("the written block reads back as owned");
        assert_eq!(installed.method, StartupMethod::Cron);
        assert!(state.borrow().contains("daemon run"));

        // A manager that exits zero but drops the table must fail the self-check.
        let unchanged = std::cell::RefCell::new(String::new());
        let error = install_cron_with(&target, &|| Ok(unchanged.borrow().clone()), &|_contents| {
            Ok(())
        })
        .expect_err("a table that never landed must not be reported as installed");
        let message = error.to_string();
        assert!(
            message.contains("self-check"),
            "the error names the self-check: {message}"
        );
        assert!(
            message.contains("did not read back"),
            "the error explains the failed read-back: {message}"
        );
    }

    #[test]
    fn ownership_requires_the_exact_rendered_daemon_run_shape() {
        let target = target("0123456789abcdef");
        let unit = render_systemd_user_unit(&target);
        assert_eq!(
            systemd_unit_ownership(&unit, &target.executable, &target.config),
            ArtifactOwnership::Owned
        );
        for wrong in [
            unit.replace("daemon run", "daemon stop"),
            unit.replace("daemon run", "daemon run --extra"),
            unit.replace("daemon run", "run daemon"),
        ] {
            assert_eq!(
                systemd_unit_ownership(&wrong, &target.executable, &target.config),
                ArtifactOwnership::Foreign,
                "a non-rendered systemd shape is foreign: {wrong:?}"
            );
        }

        let plist = render_launchagent(&target);
        assert_eq!(
            launchagent_ownership(&plist, &target.executable, &target.config),
            ArtifactOwnership::Owned
        );
        for wrong in [
            plist.replace(
                "<string>run</string>",
                "<string>run</string><string>--extra</string>",
            ),
            plist.replace("<string>run</string>", "<string>stop</string>"),
        ] {
            assert_eq!(
                launchagent_ownership(&wrong, &target.executable, &target.config),
                ArtifactOwnership::Foreign,
                "a non-rendered launchd shape is foreign: {wrong:?}"
            );
        }

        let entry = render_windows_startup_entry(&target);
        assert_eq!(
            windows_entry_ownership(&entry, &target.executable, &target.config),
            ArtifactOwnership::Owned
        );
        for wrong in [
            entry.replace(" daemon run\r\n", " daemon run --extra\r\n"),
            entry.replace(" daemon run\r\n", " daemon stop\r\n"),
        ] {
            assert_eq!(
                windows_entry_ownership(&wrong, &target.executable, &target.config),
                ArtifactOwnership::Foreign,
                "a non-rendered Windows startup shape is foreign: {wrong:?}"
            );
        }
    }

    #[cfg(unix)]
    fn removal_output(code: i32, stderr: &str) -> crate::startup_support::ManagerOutput {
        crate::startup_support::ManagerOutput {
            stdout: String::new(),
            stderr: stderr.to_owned(),
            code: Some(code),
            lossless: true,
        }
    }

    #[cfg(unix)]
    #[test]
    fn systemd_removal_captures_every_step_and_returns_the_first_error() {
        type Outcome =
            Result<crate::startup_support::ManagerOutput, crate::startup_support::ManagerCallError>;
        let target = target("0123456789abcdef");
        let tree = TempTree::new("systemd-removal");
        let unit = tree.0.join(target.artifact_name(".service"));
        std::fs::write(&unit, "unit").expect("unit fixture");
        let step = UninstallStep {
            artifact: unit.clone(),
            action: UninstallAction::RemoveOwned,
        };
        let calls = std::cell::RefCell::new(Vec::new());
        let runner = |program: &str, args: &[&str]| -> Outcome {
            calls
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            if args.contains(&"disable") {
                Ok(removal_output(1, "disable refused"))
            } else {
                Ok(removal_output(1, "reload refused"))
            }
        };
        let error = remove_owned_step_with(
            &target,
            StartupMethod::SystemdUser,
            step,
            &runner,
            &|| Ok(String::new()),
            &|_| Ok(()),
        )
        .expect_err("the first failing manager step is returned");
        assert!(!unit.exists(), "the owned unit file is still removed");
        let calls = calls.borrow();
        assert_eq!(
            calls.len(),
            2,
            "both manager steps were attempted: {calls:?}"
        );
        assert!(
            calls[0].starts_with("systemctl --user disable --now"),
            "{calls:?}"
        );
        assert_eq!(calls[1], "systemctl --user daemon-reload");
        let rendered = error.to_string();
        assert!(rendered.contains("systemctl --user disable"), "{rendered}");
        assert!(rendered.contains("disable refused"), "{rendered}");
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_removal_step_is_reported_without_skipping_the_rest() {
        type Outcome =
            Result<crate::startup_support::ManagerOutput, crate::startup_support::ManagerCallError>;
        let target = target("0123456789abcdef");
        let tree = TempTree::new("systemd-timeout");
        let unit = tree.0.join(target.artifact_name(".service"));
        std::fs::write(&unit, "unit").expect("unit fixture");
        let step = UninstallStep {
            artifact: unit.clone(),
            action: UninstallAction::RemoveOwned,
        };
        let calls = std::cell::RefCell::new(Vec::new());
        let runner = |program: &str, args: &[&str]| -> Outcome {
            calls
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            if args.contains(&"disable") {
                Err(crate::startup_support::ManagerCallError::TimedOut)
            } else {
                Ok(removal_output(0, ""))
            }
        };
        let error = remove_owned_step_with(
            &target,
            StartupMethod::SystemdUser,
            step,
            &runner,
            &|| Ok(String::new()),
            &|_| Ok(()),
        )
        .expect_err("a timed-out disable fails the removal");
        assert!(!unit.exists(), "the owned unit file is still removed");
        assert_eq!(calls.borrow().len(), 2, "daemon-reload still ran");
        assert!(
            error
                .to_string()
                .contains("did not finish within the bound"),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn launchd_removal_captures_bootout_and_unload_and_removes_the_file() {
        type Outcome =
            Result<crate::startup_support::ManagerOutput, crate::startup_support::ManagerCallError>;
        let target = target("0123456789abcdef");
        let tree = TempTree::new("launchd-removal");
        let plist = tree
            .0
            .join("com.eggstack.gregg-client-0123456789abcdef.plist");
        std::fs::write(&plist, "plist").expect("plist fixture");
        let step = UninstallStep {
            artifact: plist.clone(),
            action: UninstallAction::RemoveOwned,
        };
        let calls = std::cell::RefCell::new(Vec::new());
        let runner = |program: &str, args: &[&str]| -> Outcome {
            calls
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            if args.first().copied() == Some("bootout") {
                Ok(removal_output(3, "bootout failed"))
            } else {
                Ok(removal_output(3, "unload failed"))
            }
        };
        let error = remove_owned_step_with(
            &target,
            StartupMethod::LaunchdUser,
            step,
            &runner,
            &|| Ok(String::new()),
            &|_| Ok(()),
        )
        .expect_err("a failed launchctl removal is reported");
        assert!(!plist.exists(), "the owned plist is still removed");
        let calls = calls.borrow();
        assert_eq!(
            calls.len(),
            2,
            "both launchctl steps were attempted: {calls:?}"
        );
        assert!(calls[0].starts_with("launchctl bootout gui/"), "{calls:?}");
        assert!(calls[1].starts_with("launchctl unload -w "), "{calls:?}");
        let rendered = error.to_string();
        assert!(rendered.contains("launchctl bootout"), "{rendered}");
        assert!(rendered.contains("bootout failed"), "{rendered}");
    }
}
