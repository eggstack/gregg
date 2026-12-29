//! macOS identity from native sysctl APIs and `SystemVersion.plist`; no external commands are used.
//! Missing product-version metadata remains `unknown`, not a fabricated version. See `architecture/collectors.md`.

use crate::model::HostIdentity;

use crate::error::CollectError;
use crate::macos::ffi::MacNativeQueries;
use crate::macos::normalize::clip_identifier;

/// Maximum input length for identity fields. Longer strings are clipped
/// on a valid UTF-8 boundary.
const MAX_IDENTITY_LEN: usize = 128;

fn identity_field(value: &str, fallback: &str) -> String {
    let clipped = clip_identifier(value, MAX_IDENTITY_LEN);
    if clipped.is_empty() {
        fallback.to_string()
    } else {
        clipped
    }
}

/// Collect identity from a [`MacNativeQueries`] source.
///
/// `display_name`, when provided, overrides the user-facing `name` field.
pub fn collect_identity(
    source: &dyn MacNativeQueries,
    display_name: Option<&str>,
) -> Result<HostIdentity, CollectError> {
    let raw = source.identity()?;

    let hostname = identity_field(&raw.hostname, "unknown");
    let name = display_name
        .map(|value| clip_identifier(value, MAX_IDENTITY_LEN))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| hostname.clone());

    Ok(HostIdentity {
        name,
        hostname,
        os_name: identity_field(&raw.os_name, "macos"),
        os_version: identity_field(&raw.os_version, "unknown"),
        kernel_name: identity_field(&raw.kernel_name, "Darwin"),
        kernel_release: identity_field(&raw.kernel_release, "unknown"),
        architecture: identity_field(&raw.architecture, "unknown"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::ffi::MockNativeQueries;

    #[test]
    fn normal_identity() {
        let mock = MockNativeQueries::success();
        let identity = collect_identity(&mock, None).expect("identity");
        assert_eq!(identity.hostname, "test-mac.local");
        assert_eq!(identity.os_name, "macos");
        assert_eq!(identity.kernel_name, "Darwin");
        assert_eq!(identity.architecture, "arm64");
    }

    #[test]
    fn display_name_overrides() {
        let mock = MockNativeQueries::success();
        let identity = collect_identity(&mock, Some("my-mac")).expect("identity");
        assert_eq!(identity.name, "my-mac");
        assert_eq!(identity.hostname, "test-mac.local");
    }

    #[test]
    fn fallback_to_hostname_when_no_display_name() {
        let mock = MockNativeQueries::success();
        let identity = collect_identity(&mock, None).expect("identity");
        assert_eq!(identity.name, identity.hostname);
    }

    #[test]
    fn empty_native_fields_use_non_empty_fallbacks() {
        let mut mock = MockNativeQueries::success();
        mock.identity.hostname = "  ".to_string();
        mock.identity.os_name = String::new();
        mock.identity.os_version = "\t".to_string();
        mock.identity.kernel_name = String::new();
        mock.identity.kernel_release = String::new();
        mock.identity.architecture = "   ".to_string();
        let identity = collect_identity(&mock, Some(" ")).expect("identity");
        assert_eq!(identity.name, "unknown");
        assert_eq!(identity.hostname, "unknown");
        assert_eq!(identity.os_name, "macos");
        assert_eq!(identity.os_version, "unknown");
        assert_eq!(identity.kernel_name, "Darwin");
        assert_eq!(identity.kernel_release, "unknown");
        assert_eq!(identity.architecture, "unknown");
    }

    #[test]
    fn error_propagated() {
        let mut mock = MockNativeQueries::success();
        mock.identity_error = true;
        let err = collect_identity(&mock, None).expect_err("must fail");
        assert_eq!(err.kind, crate::error::CollectErrorKind::SourceUnavailable);
    }
}
