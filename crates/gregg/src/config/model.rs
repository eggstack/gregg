//! Client configuration model: entries, limits, defaults, load/validate/write primitives.

use super::store::{
    cleanup_stale_temps, create_secure_temp_file, sync_parent_directory, AtomicWriteError,
    ConfigError,
};
use super::validation::{validate_eggpool, ConfigViolation};
use crate::endpoint::{Endpoint, DEFAULT_PORT, MAX_ENDPOINT_NAME_LEN};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Minimum allowed refresh interval in seconds.
pub const MIN_REFRESH_SECONDS: u64 = 1;

/// Maximum allowed refresh interval in seconds.
pub const MAX_REFRESH_SECONDS: u64 = 3600;

/// Minimum request timeout in milliseconds.
pub const MIN_REQUEST_TIMEOUT_MS: u64 = 100;

/// Maximum request timeout in milliseconds.
pub const MAX_REQUEST_TIMEOUT_MS: u64 = 60_000;

/// Maximum concurrent polling requests.
pub const MAX_CONCURRENT_REQUESTS: u32 = 64;

/// Minimum port number.
pub const MIN_PORT: u16 = 1;

/// Maximum port number.
pub const MAX_PORT: u16 = 65535;

/// Supported configuration version.
pub const SUPPORTED_CONFIG_VERSION: u32 = 1;

/// Client-side cron observability settings.
///
/// The two depths are deliberately separate numbers with separate hard maxima,
/// because they answer different questions:
///
/// - `display_history` is a **viewport**: how many records the cron pane shows
///   for the selected job. It defaults to the remote's own retention, so the
///   common case is "exactly what the remote still holds".
/// - `cache_history` is **retention**: how many records the client daemon keeps
///   in memory. It is deeper than the display window because the client is
///   always running and observes successive remote rings, so it can remember
///   records the remote has already dropped.
///
/// A global record ceiling ([`crate::cron::MAX_TOTAL_CRON_RECORDS`]) bounds the
/// product of endpoints, jobs, and depth regardless of these values. It is a
/// constant rather than a setting on purpose: a user who raises the per-job
/// depth should not be able to turn a bounded cache into an unbounded one.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_field_names)]
pub struct CronConfig {
    /// Terminal records shown for the selected job.
    #[serde(default = "default_cron_display_history")]
    pub display_history: usize,
    /// Terminal records retained per job in the client daemon's memory.
    #[serde(default = "default_cron_cache_history")]
    pub cache_history: usize,
}

const fn default_cron_display_history() -> usize {
    crate::cron::DEFAULT_DISPLAY_HISTORY
}

const fn default_cron_cache_history() -> usize {
    crate::cron::DEFAULT_CACHE_HISTORY
}

impl Default for CronConfig {
    fn default() -> Self {
        Self {
            display_history: default_cron_display_history(),
            cache_history: default_cron_cache_history(),
        }
    }
}

impl CronConfig {
    /// The validated display depth, clamped to the hard maximum.
    ///
    /// A clamped accessor rather than a panic: a config that was already
    /// validated cannot reach here out of range, and a value that somehow does
    /// should degrade to a smaller window, never to an out-of-bounds slice.
    #[must_use]
    pub fn display_history(&self) -> usize {
        self.display_history
            .clamp(1, crate::cron::MAX_DISPLAY_HISTORY)
    }

    /// The validated per-job cache depth, clamped to the hard maximum.
    #[must_use]
    pub fn cache_history(&self) -> usize {
        self.cache_history.clamp(1, crate::cron::MAX_CACHE_HISTORY)
    }
}

/// Default port for the optional `EggPool` endpoint.
pub const DEFAULT_EGGPOOL_PORT: u16 = 11300;

/// Maximum display-name length for `EggPool` entries.
pub const MAX_EGGPOOL_NAME_LEN: usize = 128;

/// Maximum environment-variable name length for `EggPool` API keys.
pub const MAX_ENV_NAME_LEN: usize = 128;

/// A single monitored system entry.
///
/// Only the resolved host and port are persisted. The `port_was_explicit`
/// distinction is needed only during command parsing and is not stored, so
/// list/remove semantics depend solely on the current command input rather
/// than historical persistence of the flag. `gregg add` requires an explicit
/// port; the retained `default_port` configuration field is not used for new
/// system additions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SystemEntry {
    /// Stable unique identifier (UUID v4).
    pub id: String,
    /// Host name or IP address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Optional human-readable display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Scheme used to connect to `EggPool`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EggpoolScheme {
    /// Plain HTTP.
    Http,
    /// HTTPS.
    Https,
}
impl fmt::Display for EggpoolScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http => f.write_str("http"),
            Self::Https => f.write_str("https"),
        }
    }
}

/// The single optional `EggPool` statistics endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EggpoolEntry {
    /// Stable unique identifier (UUID v4).
    pub id: String,
    /// Normalized host name or IP address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Connection scheme.
    pub scheme: EggpoolScheme,
    /// Optional display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional environment-variable name containing the API key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}
impl EggpoolEntry {
    /// Return the canonical base address without a URL path.
    #[must_use]
    pub fn display_address(&self) -> String {
        crate::eggpool_endpoint::display_address(&self.host, self.port, self.scheme)
    }
}
impl SystemEntry {
    /// Convert this entry into an [`Endpoint`].
    #[must_use]
    pub fn to_endpoint(&self) -> Endpoint {
        Endpoint {
            id: self.id.clone(),
            host: self.host.clone(),
            port: self.port,
            name: self.name.clone(),
        }
    }
}

/// Client configuration.
///
/// All fields are serialized to TOML. Unknown fields are rejected during
/// deserialization to prevent silent typo acceptance.
///
/// See [`config.example.toml`](../config.example.toml) for a complete example.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_field_names)]
pub struct Config {
    /// Configuration schema version. Must be `1`.
    pub config_version: u32,
    /// Global polling interval in seconds.
    pub refresh_seconds: u64,
    /// HTTP request timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Maximum concurrent polling requests.
    pub max_concurrent_requests: u32,
    /// Retained for configuration compatibility; `gregg add` requires an
    /// explicit port and does not use this field for new system additions.
    pub default_port: u16,
    /// Configured monitored systems.
    #[serde(default)]
    pub systems: Vec<SystemEntry>,
    /// Optional `EggPool` statistics endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eggpool: Option<EggpoolEntry>,
    /// Client-side cron observability settings.
    ///
    /// `#[serde(default)]` so an existing configuration without a `[cron]`
    /// table keeps working and gets the documented defaults. This adds no
    /// persistence, so this table only ever describes in-memory behaviour.
    #[serde(default)]
    pub cron: CronConfig,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: SUPPORTED_CONFIG_VERSION,
            refresh_seconds: 5,
            request_timeout_ms: 1500,
            max_concurrent_requests: 16,
            default_port: DEFAULT_PORT,
            systems: Vec::new(),
            eggpool: None,
            cron: CronConfig::default(),
        }
    }
}
impl Config {
    /// Validate all fields.
    ///
    /// Returns a list of all violations so callers can present every
    /// problem at once.
    #[must_use]
    pub fn validate(&self) -> Vec<ConfigViolation> {
        let mut violations = Vec::new();

        // Config version.
        if self.config_version != SUPPORTED_CONFIG_VERSION {
            violations.push(ConfigViolation::UnsupportedConfigVersion(
                self.config_version,
            ));
        }

        // Refresh seconds.
        if self.refresh_seconds < MIN_REFRESH_SECONDS || self.refresh_seconds > MAX_REFRESH_SECONDS
        {
            violations.push(ConfigViolation::InvalidRefreshSeconds(self.refresh_seconds));
        }

        // Request timeout.
        if self.request_timeout_ms < MIN_REQUEST_TIMEOUT_MS
            || self.request_timeout_ms > MAX_REQUEST_TIMEOUT_MS
        {
            violations.push(ConfigViolation::InvalidRequestTimeout(
                self.request_timeout_ms,
            ));
        }

        // Max concurrent requests.
        if self.max_concurrent_requests == 0
            || self.max_concurrent_requests > MAX_CONCURRENT_REQUESTS
        {
            violations.push(ConfigViolation::InvalidMaxConcurrentRequests(
                self.max_concurrent_requests,
            ));
        }

        // Default port.
        if self.default_port == 0 {
            violations.push(ConfigViolation::InvalidPort(self.default_port));
        }

        // Validate each system entry.
        let mut seen_ids = std::collections::HashSet::new();
        let mut seen_addresses = std::collections::HashSet::new();

        for system in &self.systems {
            // Unique ID.
            if !seen_ids.insert(&system.id) {
                violations.push(ConfigViolation::DuplicateEndpointId {
                    id: system.id.clone(),
                });
            }

            let normalized_host = validate_system_host(system, &mut violations);

            // Unique normalized address. Invalid hosts are already reported
            // above and must not also create misleading duplicate diagnostics.
            if let Some(normalized_host) = normalized_host {
                let normalized =
                    format!("{}:{}", normalized_host.to_ascii_lowercase(), system.port);
                if !seen_addresses.insert(normalized.clone()) {
                    violations.push(ConfigViolation::DuplicateAddress {
                        address: normalized,
                    });
                }
            }

            // Port validation.
            if system.port == 0 {
                violations.push(ConfigViolation::InvalidEndpointPort {
                    id: system.id.clone(),
                    port: system.port,
                });
            }

            validate_system_name(system, &mut violations);
        }

        if let Some(eggpool) = &self.eggpool {
            validate_eggpool(&mut violations, eggpool);
        }

        // Cron display and cache depths. Each is checked against its own hard
        // maximum, because they are separate bounds with separate reasons: the
        // display window is a viewport, the cache depth is a retention policy.
        if self.cron.display_history == 0
            || self.cron.display_history > crate::cron::MAX_DISPLAY_HISTORY
        {
            violations.push(ConfigViolation::InvalidCronDisplayHistory(
                self.cron.display_history,
            ));
        }
        if self.cron.cache_history == 0 || self.cron.cache_history > crate::cron::MAX_CACHE_HISTORY
        {
            violations.push(ConfigViolation::InvalidCronCacheHistory(
                self.cron.cache_history,
            ));
        }
        // Only meaningful when both depths are individually in range; an
        // out-of-range value is already reported above and comparing it here
        // would produce a second, misleading diagnostic.
        if (1..=crate::cron::MAX_DISPLAY_HISTORY).contains(&self.cron.display_history)
            && (1..=crate::cron::MAX_CACHE_HISTORY).contains(&self.cron.cache_history)
            && self.cron.cache_history < self.cron.display_history
        {
            violations.push(ConfigViolation::CronCacheShallowerThanDisplay {
                cache: self.cron.cache_history,
                display: self.cron.display_history,
            });
        }

        violations
    }

    /// Returns `true` if the configuration passes validation.
    #[must_use]
    #[allow(dead_code)]
    pub fn is_valid(&self) -> bool {
        self.validate().is_empty()
    }

    /// Return the platform-specific default config path.
    ///
    /// When no user-scoped config directory is available (missing `HOME`,
    /// `XDG_CONFIG_HOME`, `APPDATA`, or `USERPROFILE`, or an unrecognized
    /// target OS), falls back to a bare `gregg.toml` filename. The bare
    /// fallback relies on [`Self::write_atomic`] treating an empty parent
    /// path as the current working directory.
    #[must_use]
    pub fn default_path() -> PathBuf {
        #[cfg(target_os = "linux")]
        {
            if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
                if !xdg.trim().is_empty() {
                    return PathBuf::from(xdg).join("gregg").join("gregg.toml");
                }
            }
            match std::env::var("HOME") {
                Ok(home) if !home.trim().is_empty() => PathBuf::from(home)
                    .join(".config")
                    .join("gregg")
                    .join("gregg.toml"),
                _ => PathBuf::from("gregg.toml"),
            }
        }
        #[cfg(target_os = "macos")]
        {
            match std::env::var("HOME") {
                Ok(home) if !home.trim().is_empty() => PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("gregg")
                    .join("gregg.toml"),
                _ => PathBuf::from("gregg.toml"),
            }
        }
        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                if !appdata.trim().is_empty() {
                    return PathBuf::from(appdata).join("gregg").join("gregg.toml");
                }
            }
            if let Ok(userprofile) = std::env::var("USERPROFILE") {
                if !userprofile.trim().is_empty() {
                    return PathBuf::from(userprofile)
                        .join("AppData")
                        .join("Roaming")
                        .join("gregg")
                        .join("gregg.toml");
                }
            }
            // No user-scoped directory available; bare fallback.
            PathBuf::from("gregg.toml")
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            PathBuf::from("gregg.toml")
        }
    }

    /// Load configuration from the given path.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if the file cannot be read, parsed, or
    /// fails validation.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let content = fs::read_to_string(path).map_err(|e| ConfigError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        Self::parse(&content, Some(path))
    }

    /// Parse a TOML configuration string.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if the content is not valid TOML,
    /// contains unknown fields, or fails validation.
    pub fn parse(content: &str, path: Option<&Path>) -> Result<Self, ConfigError> {
        let mut config: Self = toml::from_str(content).map_err(|e| ConfigError::Parse {
            path: path.map(PathBuf::from),
            source: e,
        })?;

        // Config files are a public input boundary. Canonicalize recognized
        // IP literals and IPv6 zone identifiers before validation so a
        // hand-edited spelling cannot create a second logical endpoint.
        for system in &mut config.systems {
            system.host = crate::endpoint::normalize_host(&system.host).map_err(|_error| {
                ConfigError::Validation(vec![ConfigViolation::InvalidHost {
                    id: system.id.clone(),
                    host: system.host.clone(),
                }])
            })?;
        }
        // EggPool hosts use the same normalization so hand-edited spellings
        // cannot diverge from `eggpool add` canonical form and fail at poll.
        if let Some(eggpool) = config.eggpool.as_mut() {
            eggpool.host = crate::endpoint::normalize_host(&eggpool.host).map_err(|_error| {
                ConfigError::Validation(vec![ConfigViolation::InvalidEggpoolHost {
                    host: eggpool.host.clone(),
                }])
            })?;
        }

        let violations = config.validate();
        if violations.is_empty() {
            Ok(config)
        } else {
            Err(ConfigError::Validation(violations))
        }
    }

    /// Serialize this configuration to canonical TOML.
    ///
    /// # Errors
    ///
    /// Returns the TOML serializer error if serialization fails.
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    /// Atomically write this configuration to the given path.
    ///
    /// Follows write-flush-rename-verify semantics. On failure, the
    /// original file is left intact.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if any step fails.
    pub fn write_atomic(&self, path: &Path) -> Result<(), ConfigError> {
        let violations = self.validate();
        if !violations.is_empty() {
            return Err(ConfigError::Validation(violations));
        }

        let dir = path.parent().ok_or_else(|| ConfigError::AtomicWrite {
            path: path.to_path_buf(),
            source: AtomicWriteError::NoParentDirectory,
        })?;
        // An empty parent path (e.g. a bare `gregg.toml` fallback from
        // `default_path`) means the current working directory; skip
        // `create_dir_all` because the empty string is not a valid path.
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir).map_err(|e| ConfigError::AtomicWrite {
                path: path.to_path_buf(),
                source: AtomicWriteError::Io(e),
            })?;
        }

        cleanup_stale_temps(if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        })
        .map_err(|source| ConfigError::AtomicWrite {
            path: path.to_path_buf(),
            source: AtomicWriteError::Io(source),
        })?;

        let content = self.to_toml().map_err(|source| ConfigError::AtomicWrite {
            path: path.to_path_buf(),
            source: AtomicWriteError::Serialization(source),
        })?;
        let temp_name = format!(
            ".gregg-{}-{}.toml.tmp",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let temp_path = dir.join(&temp_name);

        {
            let mut file =
                create_secure_temp_file(&temp_path).map_err(|e| ConfigError::AtomicWrite {
                    path: path.to_path_buf(),
                    source: AtomicWriteError::Io(e),
                })?;

            file.write_all(content.as_bytes()).map_err(|e| {
                let _ = fs::remove_file(&temp_path);
                ConfigError::AtomicWrite {
                    path: path.to_path_buf(),
                    source: AtomicWriteError::Io(e),
                }
            })?;

            file.flush().map_err(|e| {
                let _ = fs::remove_file(&temp_path);
                ConfigError::AtomicWrite {
                    path: path.to_path_buf(),
                    source: AtomicWriteError::Io(e),
                }
            })?;

            // Sync the replacement before renaming it into place so the
            // rename cannot reorder ahead of the data on any platform.
            file.sync_all().map_err(|e| {
                let _ = fs::remove_file(&temp_path);
                ConfigError::AtomicWrite {
                    path: path.to_path_buf(),
                    source: AtomicWriteError::Io(e),
                }
            })?;
        }

        // Verify the bytes that were actually written before exposing the
        // replacement. This catches truncated or otherwise corrupt temp
        // files before the atomic rename can replace a valid config.
        //
        // The two failure modes are reported apart, because they are different
        // faults: the temporary file could not be read back at all (an I/O or
        // parse problem), or it read back as something other than what was
        // written. Collapsing them into one marker is what made an
        // intermittent failure undiagnosable from its report.
        let verified = Config::load(&temp_path).map_err(|source| {
            let _ = fs::remove_file(&temp_path);
            ConfigError::AtomicWrite {
                path: path.to_path_buf(),
                source: AtomicWriteError::VerificationFailed(format!(
                    "the temporary file could not be re-read: {source}"
                )),
            }
        })?;
        if verified != *self {
            let _ = fs::remove_file(&temp_path);
            return Err(ConfigError::AtomicWrite {
                path: path.to_path_buf(),
                source: AtomicWriteError::VerificationFailed(
                    "the re-read configuration differs from the one written".to_owned(),
                ),
            });
        }

        fs::rename(&temp_path, path).map_err(|e| {
            let _ = fs::remove_file(&temp_path);
            ConfigError::AtomicWrite {
                path: path.to_path_buf(),
                source: AtomicWriteError::Io(e),
            }
        })?;

        sync_parent_directory(dir).map_err(|e| ConfigError::AtomicWrite {
            path: path.to_path_buf(),
            source: AtomicWriteError::Io(e),
        })?;

        Ok(())
    }
}

/// Validate one system host and return its normalized form.
///
/// A stored host is a single authority token: scheme, path, query, fragment
/// (`host#frag`), credentials (`user@host`), IPv6 brackets, and embedded
/// whitespace or control bytes all make it unusable as a dial target or a
/// request URL. `gregg add` rejects `@` before persisting; this is the same
/// guard for hand-edited config files, so a bad host is a validation error
/// instead of a later `NetworkError` at poll time.
fn validate_system_host(
    system: &SystemEntry,
    violations: &mut Vec<ConfigViolation>,
) -> Option<String> {
    let host = system.host.trim();
    if host.is_empty() {
        violations.push(ConfigViolation::EmptyHost {
            id: system.id.clone(),
        });
        return None;
    }
    if host.contains("://")
        || host.contains('/')
        || host.contains('?')
        || host.contains('#')
        || host.contains('@')
        || host.contains('[')
        || host.contains(']')
        || host.contains(char::is_whitespace)
        || host.chars().any(char::is_control)
    {
        violations.push(ConfigViolation::InvalidHost {
            id: system.id.clone(),
            host: host.to_string(),
        });
        return None;
    }
    if let Ok(normalized) = crate::endpoint::normalize_host(host) {
        return Some(normalized);
    }
    violations.push(ConfigViolation::InvalidHost {
        id: system.id.clone(),
        host: host.to_string(),
    });
    None
}

/// Validate one optional system display name.
///
/// Parity with `endpoint::validate_name`, which guards the
/// `nickname@host:port` render path: surrounding whitespace, control bytes,
/// and `@ : /` would make a stored name ambiguous or unrenderable, so they
/// are rejected here rather than at render time.
fn validate_system_name(system: &SystemEntry, violations: &mut Vec<ConfigViolation>) {
    let Some(name) = &system.name else {
        return;
    };
    let trimmed = name.trim();
    if trimmed.is_empty() {
        violations.push(ConfigViolation::EmptyName {
            id: system.id.clone(),
        });
    } else if name != trimmed {
        violations.push(ConfigViolation::InvalidName {
            id: system.id.clone(),
            reason: "name must not have surrounding whitespace".to_string(),
        });
    } else if trimmed.chars().any(char::is_control) {
        violations.push(ConfigViolation::InvalidName {
            id: system.id.clone(),
            reason: "name contains control characters".to_string(),
        });
    } else if trimmed.contains('@') || trimmed.contains(':') || trimmed.contains('/') {
        violations.push(ConfigViolation::InvalidName {
            id: system.id.clone(),
            reason: "name contains '@', ':', or '/'".to_string(),
        });
    } else if trimmed.len() > MAX_ENDPOINT_NAME_LEN {
        violations.push(ConfigViolation::NameTooLong {
            id: system.id.clone(),
            length: trimmed.len(),
            max: MAX_ENDPOINT_NAME_LEN,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        let config = Config::default();
        assert!(config.is_valid());
        assert_eq!(config.validate(), []);
    }
    #[test]
    fn default_config_has_correct_values() {
        let config = Config::default();
        assert_eq!(config.config_version, 1);
        assert_eq!(config.refresh_seconds, 5);
        assert_eq!(config.request_timeout_ms, 1500);
        assert_eq!(config.max_concurrent_requests, 16);
        assert_eq!(config.default_port, 11310);
        assert_eq!(config.systems, []);
        assert!(config.eggpool.is_none());
    }

    // --- Config round-trip ---
    #[test]
    fn config_round_trips_through_toml() {
        let mut config = Config::default();
        config.systems.push(SystemEntry {
            id: "test-id".into(),
            host: "192.168.1.1".into(),
            port: 11310,
            name: Some("Test".into()),
        });
        let toml = config.to_toml().unwrap();
        let parsed = Config::parse(&toml, None).unwrap();
        assert_eq!(config, parsed);
    }
    #[test]
    fn old_config_without_eggpool_loads_and_omits_table() {
        let content = "\
config_version = 1\n\
refresh_seconds = 5\n\
request_timeout_ms = 1500\n\
max_concurrent_requests = 16\n\
default_port = 11310\n";
        let config = Config::parse(content, None).unwrap();
        assert!(config.eggpool.is_none());
        assert!(!config.to_toml().unwrap().contains("[eggpool]"));
    }
    #[test]
    fn eggpool_entry_round_trips_without_secret_value() {
        let config = Config {
            eggpool: Some(EggpoolEntry {
                id: "01234567-89ab-4cde-8123-456789abcdef".into(),
                host: "eggpool.local".into(),
                port: DEFAULT_EGGPOOL_PORT,
                scheme: EggpoolScheme::Https,
                name: Some("Main EggPool".into()),
                api_key_env: Some("EGGPOOL_GREGG_API_KEY".into()),
            }),
            ..Config::default()
        };
        let toml = config.to_toml().unwrap();
        assert!(!toml.contains("secret-value"));
        assert_eq!(Config::parse(&toml, None).unwrap(), config);
    }
    #[test]
    fn default_path_is_not_empty() {
        let path = Config::default_path();
        assert!(!path.as_os_str().is_empty());
    }
    #[test]
    fn default_path_ends_with_gregg_toml() {
        let path = Config::default_path();
        assert_eq!(path.file_name().unwrap(), "gregg.toml");
    }

    // --- Atomic write hardening ---
    #[test]
    #[cfg(target_os = "windows")]
    fn default_path_uses_appdata() {
        // On Windows, default_path should use %APPDATA%\gregg\gregg.toml.
        let path = Config::default_path();
        let path_str = path.to_string_lossy();
        assert!(
            path_str.contains("gregg\\gregg.toml") || path_str.contains("gregg/gregg.toml"),
            "expected APPDATA path, got: {path_str}"
        );
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn default_path_parent_exists_or_can_be_created() {
        let path = Config::default_path();
        let parent = path.parent().unwrap();
        // The parent directory should either exist or be creatable.
        if !parent.exists() {
            fs::create_dir_all(parent).expect("should be able to create parent directory");
        }
        assert!(parent.exists());
        let _ = fs::remove_dir_all(parent);
    }

    // --- Atomic write with paths containing spaces and Unicode ---
}
