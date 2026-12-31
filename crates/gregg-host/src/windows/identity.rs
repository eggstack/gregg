//! Windows identity from native APIs; no external commands are used.
//! The configured display name is separate from the native hostname. See `architecture/collectors.md`.

use crate::model::HostIdentity;

use crate::error::CollectError;
use crate::windows::source::WindowsSource;

/// Maximum input length for identity fields. Longer strings are clipped
/// on a valid UTF-8 boundary.
const MAX_IDENTITY_LEN: usize = 128;

/// Collect identity from a [`WindowsSource`] source.
///
/// `display_name`, when provided, overrides the user-facing `name` field.
pub fn collect_identity(
    source: &dyn WindowsSource,
    display_name: Option<&str>,
) -> Result<HostIdentity, CollectError> {
    let raw = source.identity()?;

    let hostname = clip_identifier(&raw.hostname, MAX_IDENTITY_LEN);
    if hostname.is_empty() {
        return Err(CollectError::new(
            crate::error::CollectErrorKind::Parse,
            "hostname is empty after normalization",
        ));
    }

    let name = display_name
        .map(|value| clip_identifier(value, MAX_IDENTITY_LEN))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| hostname.clone());

    Ok(HostIdentity {
        name,
        hostname,
        os_name: "windows".to_string(),
        os_version: clip_identifier(&raw.os_version, MAX_IDENTITY_LEN),
        kernel_name: "Windows NT".to_string(),
        kernel_release: clip_identifier(&raw.os_version, MAX_IDENTITY_LEN),
        architecture: clip_identifier(&raw.architecture, MAX_IDENTITY_LEN),
    })
}

/// Clip an identifier string to the maximum length on a valid UTF-8
/// boundary.
fn clip_identifier(value: &str, max_len: usize) -> String {
    // Trim before clipping so a long whitespace prefix cannot consume the
    // budget and leave an empty display value.
    let trimmed = value.trim();
    if trimmed.len() <= max_len {
        return trimmed.to_string();
    }
    // Find a valid UTF-8 boundary at or before max_len.
    let mut end = max_len;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::source::MockWindowsSource;

    #[test]
    fn normal_identity() {
        let mock = MockWindowsSource::success();
        let identity = collect_identity(&mock, None).expect("identity");
        assert_eq!(identity.hostname, "win-server");
        assert_eq!(identity.os_name, "windows");
        assert_eq!(identity.kernel_name, "Windows NT");
        assert_eq!(identity.architecture, "x86_64");
    }

    #[test]
    fn display_name_overrides() {
        let mock = MockWindowsSource::success();
        let identity = collect_identity(&mock, Some("my-server")).expect("identity");
        assert_eq!(identity.name, "my-server");
        assert_eq!(identity.hostname, "win-server");
    }

    #[test]
    fn fallback_to_hostname_when_no_display_name() {
        let mock = MockWindowsSource::success();
        let identity = collect_identity(&mock, None).expect("identity");
        assert_eq!(identity.name, identity.hostname);
    }

    #[test]
    fn error_propagated() {
        let mut mock = MockWindowsSource::success();
        mock.identity_error = true;
        let err = collect_identity(&mock, None).expect_err("must fail");
        assert_eq!(err.kind, crate::error::CollectErrorKind::SourceUnavailable);
    }

    #[test]
    fn unicode_hostname() {
        let mut mock = MockWindowsSource::success();
        mock.identity.hostname = "sv\u{00e4}r".to_string();
        let identity = collect_identity(&mock, None).expect("identity");
        assert_eq!(identity.hostname, "sv\u{00e4}r");
    }

    #[test]
    fn empty_hostname_rejected() {
        let mut mock = MockWindowsSource::success();
        mock.identity.hostname = String::new();
        let err = collect_identity(&mock, None).expect_err("empty hostname");
        assert_eq!(err.kind, crate::error::CollectErrorKind::Parse);
    }

    #[test]
    fn whitespace_only_hostname_rejected() {
        let mut mock = MockWindowsSource::success();
        mock.identity.hostname = "   ".to_string();
        let err = collect_identity(&mock, None).expect_err("whitespace hostname");
        assert_eq!(err.kind, crate::error::CollectErrorKind::Parse);
    }

    #[test]
    fn oversized_hostname_is_clipped() {
        let mut mock = MockWindowsSource::success();
        mock.identity.hostname = "a".repeat(200);
        let identity = collect_identity(&mock, None).expect("identity");
        assert!(identity.hostname.len() <= MAX_IDENTITY_LEN);
    }

    #[test]
    fn architecture_preserved() {
        let mut mock = MockWindowsSource::success();
        mock.identity.architecture = "x86_64".to_string();
        let identity = collect_identity(&mock, None).expect("identity");
        assert_eq!(identity.architecture, "x86_64");
    }

    #[test]
    fn clip_identifier_basic() {
        assert_eq!(clip_identifier("hello", 10), "hello");
        assert_eq!(clip_identifier("hello", 3), "hel");
    }

    #[test]
    fn clip_identifier_trims_whitespace() {
        assert_eq!(clip_identifier("  hello  ", 10), "hello");
    }

    #[test]
    fn whitespace_only_display_name_falls_back_to_hostname() {
        let mock = MockWindowsSource::success();
        let identity = collect_identity(&mock, Some("   \t ")).expect("identity");
        assert_eq!(identity.name, identity.hostname);
    }

    #[test]
    fn long_whitespace_prefix_still_keeps_visible_name() {
        let mock = MockWindowsSource::success();
        let value = format!("{}visible", " ".repeat(200));
        let identity = collect_identity(&mock, Some(&value)).expect("identity");
        assert_eq!(identity.name, "visible");
    }
}
