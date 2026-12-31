//! Schema-version-2 wire types, including additive live telemetry and capability-aware optional metrics.
//! A supported metric may be temporarily absent while warming; unsupported metrics remain `None`.
//! See `architecture/protocol.md` and `architecture/gregg-protocol.md` for compatibility rules.

use serde::{Deserialize, Serialize};

pub use crate::{LoadAverage, MemoryMetrics, SystemIdentity};

/// Schema major version 2.
pub const SCHEMA_VERSION_V2: u16 = 2;

/// Maximum number of drive records in a v2 status payload.
pub const MAX_DRIVE_ENTRIES: usize = 32;

/// Maximum UTF-8 byte length of a drive display name.
pub const MAX_DRIVE_NAME_BYTES: usize = 512;

/// Maximum number of disk-I/O device records in a v2 status payload.
pub const MAX_DISK_IO_ENTRIES: usize = 32;

/// Maximum number of network interface records in a v2 status payload.
pub const MAX_NETWORK_INTERFACE_ENTRIES: usize = 32;

/// Maximum UTF-8 byte length of a live-metrics stable identity.
pub const MAX_LIVE_METRIC_ID_BYTES: usize = 512;

/// Maximum UTF-8 byte length of a live-metrics display name or association.
pub const MAX_LIVE_METRIC_NAME_BYTES: usize = 512;

/// Maximum plausible aggregate or per-device throughput in bytes per second.
///
/// 1 TiB/s (≈ 8.8 Tbps) is well above any real disk or NIC, so values above
/// it are rejected as a buggy daemon rather than displayed. Aggregates are
/// daemon-computed (de-duplicated, not summed by the client), so an absurd
/// aggregate is more likely a collector bug than a real link. Rejected
/// loudly instead of silently clamped.
pub const MAX_RATE_BYTES_PER_SEC: u64 = 1 << 40;

/// Maximum plausible link capacity in bits per second.
///
/// 2^48 bps (≈ 281 Tbps) is many orders of magnitude above any real link
/// (the fastest shipping silicon is ~1.6 Tbps), so a larger value is a
/// collector bug rather than a capacity reading. `None` still means
/// "unknown" and remains valid.
pub const MAX_CAPACITY_BITS_PER_SEC: u64 = 1 << 48;

/// Maximum plausible host CPU frequency in Hz.
///
/// 2^34 Hz (≈ 17.2 GHz) is far above any current core clock, so a larger
/// value is a collector bug rather than a frequency reading. `None` still
/// means "unknown" and remains valid.
pub const MAX_CPU_FREQUENCY_HZ: u64 = 1 << 34;

/// Hard deserialization bound for drive/disk-I/O/network collections.
///
/// Twice the validation bound ([`MAX_DRIVE_ENTRIES`], etc.) so slightly
/// over-limit payloads still deserialize and receive detailed `validate()`
/// diagnostics, while attacker-sized lists are rejected during serde with a
/// bounded allocation.
const MAX_DESERIALIZE_ENTRIES: usize = 64;

/// Deserialize a vector while rejecting more than [`MAX_DESERIALIZE_ENTRIES`] elements before allocation grows further.
fn deserialize_capped_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct CappedVecVisitor<T>(std::marker::PhantomData<T>);

    impl<'de, T> serde::de::Visitor<'de> for CappedVecVisitor<T>
    where
        T: Deserialize<'de>,
    {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "a sequence of at most {MAX_DESERIALIZE_ENTRIES} entries")
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut values = Vec::new();
            while let Some(item) = seq.next_element()? {
                if values.len() >= MAX_DESERIALIZE_ENTRIES {
                    return Err(serde::de::Error::custom(format!(
                        "collection exceeds maximum length of {MAX_DESERIALIZE_ENTRIES} entries"
                    )));
                }
                values.push(item);
            }
            Ok(values)
        }
    }

    deserializer.deserialize_seq(CappedVecVisitor(std::marker::PhantomData))
}

/// Deserialize an optional vector with the same streaming length cap; explicit `null` maps to `None`.
fn deserialize_capped_opt_vec<'de, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct CappedOptVecVisitor<T>(std::marker::PhantomData<T>);

    impl<'de, T> serde::de::Visitor<'de> for CappedOptVecVisitor<T>
    where
        T: Deserialize<'de>,
    {
        type Value = Option<Vec<T>>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "null or a sequence of at most {MAX_DESERIALIZE_ENTRIES} entries"
            )
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_some<D2>(self, deserializer: D2) -> Result<Self::Value, D2::Error>
        where
            D2: serde::Deserializer<'de>,
        {
            deserialize_capped_vec(deserializer).map(Some)
        }
    }

    deserializer.deserialize_option(CappedOptVecVisitor(std::marker::PhantomData))
}

/// Capacity metrics for one operator-visible mounted filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DriveMetrics {
    /// Owned display name supplied by the platform collector.
    pub name: String,
    /// Bytes currently used.
    pub used_bytes: u64,
    /// Total capacity in bytes.
    pub total_bytes: u64,
    /// `available_bytes` may exceed `total_bytes - used_bytes` because of
    /// filesystem reservations, quotas, or sparse layouts; the field is not
    /// required to complement `used_bytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_bytes: Option<u64>,
}

/// Aggregate and per-device disk throughput for a sampling interval.
///
/// Aggregate values are selected and de-duplicated by the daemon. Clients
/// must not derive them by summing detail records, because display records can
/// overlap the daemon's accounting set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DiskIoPayload {
    /// De-duplicated aggregate read throughput in bytes per second.
    pub aggregate_read_bytes_per_sec: u64,
    /// De-duplicated aggregate write throughput in bytes per second.
    pub aggregate_write_bytes_per_sec: u64,
    /// Bounded device or logical-device detail records.
    #[serde(deserialize_with = "deserialize_capped_vec")]
    pub devices: Vec<DiskIoMetrics>,
}

/// Disk throughput for one stable device or logical-device identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DiskIoMetrics {
    /// Stable identity used by the daemon for baseline handling.
    pub id: String,
    /// Source-provided display name.
    pub name: String,
    /// Read throughput in bytes per second.
    pub read_bytes_per_sec: u64,
    /// Write throughput in bytes per second.
    pub write_bytes_per_sec: u64,
    /// Optional trustworthy association with an existing drive name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive_name: Option<String>,
}

/// Aggregate and per-interface network throughput and link capacity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct NetworkPayload {
    /// Aggregate receive throughput in bytes per second.
    pub aggregate_rx_bytes_per_sec: u64,
    /// Aggregate transmit throughput in bytes per second.
    pub aggregate_tx_bytes_per_sec: u64,
    /// Aggregate receive capacity in bits per second, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_rx_capacity_bps: Option<u64>,
    /// Aggregate transmit capacity in bits per second, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_tx_capacity_bps: Option<u64>,
    /// Bounded interface detail records.
    #[serde(deserialize_with = "deserialize_capped_vec")]
    pub interfaces: Vec<NetworkInterfaceMetrics>,
}

/// Network throughput and directional capacity for one interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct NetworkInterfaceMetrics {
    /// Stable native interface identity used for baseline handling.
    pub id: String,
    /// Source-provided display name.
    pub name: String,
    /// Receive throughput in bytes per second.
    pub rx_bytes_per_sec: u64,
    /// Transmit throughput in bytes per second.
    pub tx_bytes_per_sec: u64,
    /// Current receive link capacity in bits per second, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_capacity_bps: Option<u64>,
    /// Current transmit link capacity in bits per second, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_capacity_bps: Option<u64>,
    /// Whether this is a loopback interface. Loopback is detail-only for
    /// aggregate capacity purposes.
    pub is_loopback: bool,
    /// Whether the daemon selected this interface for aggregate accounting.
    pub aggregate_member: bool,
}

/// Flat v2 status response with optional capacity and live-metrics data.
///
/// The base snapshot is flattened so the JSON shape remains compatible with
/// existing v2 clients. Keeping optional data in this wrapper also preserves
/// source compatibility for downstream Rust code that constructs
/// `StatusSnapshotV2` literals. Missing or null fields mean unavailable,
/// unsupported, or legacy daemon data; an empty collection means successful
/// enumeration with no eligible records.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct StatusPayloadV2 {
    #[serde(flatten)]
    pub snapshot: StatusSnapshotV2,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_capped_opt_vec"
    )]
    pub drives: Option<Vec<DriveMetrics>>,
    /// Host-level current CPU frequency in Hz, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_frequency_hz: Option<u64>,
    /// Optional disk throughput data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_io: Option<DiskIoPayload>,
    /// Optional network throughput and capacity data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkPayload>,
}

impl StatusPayloadV2 {
    /// Validate the base snapshot and every optional capacity/live-metrics
    /// record.
    pub fn validate(&self) -> Result<(), Vec<crate::ValidationViolationV2>> {
        crate::validate_v2::validate_payload_v2(self)
    }
}

/// Top-level daemon snapshot for schema version 2.
///
/// V2 extends v1 by making `load`, `swap`, and `commit` optional with
/// explicit capability flags. Platforms that do not support a metric report
/// `false` for the capability and `None` for the value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct StatusSnapshotV2 {
    /// Schema major version. Must equal [`SCHEMA_VERSION_V2`].
    pub schema_version: u16,
    /// Unix epoch in milliseconds at which the snapshot was produced.
    pub observed_at_unix_ms: u64,
    /// Sampling cadence in milliseconds used to derive percentage metrics.
    pub sample_interval_ms: u64,
    /// Per-metric capability flags for v2.
    pub capabilities: MetricCapabilitiesV2,
    /// Stable identity fields.
    pub system: SystemIdentity,
    /// CPU utilization.
    pub cpu: CpuMetricsV2,
    /// Load averages. `None` when `capabilities.load_average` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<LoadAverage>,
    /// Physical memory utilization.
    pub memory: MemoryMetrics,
    /// Swap utilization. `None` when `capabilities.swap` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap: Option<SwapMetrics>,
    /// Windows commit charge (or similar commit accounting).
    /// `None` when `capabilities.memory_commit` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitMetrics>,
}

impl StatusSnapshotV2 {
    /// Validate that every field satisfies the version-2 protocol invariants.
    ///
    /// Returns `Ok(())` or a list of structured violations. Each violation
    /// carries a field path and a [`crate::ViolationKindV2`].
    pub fn validate(&self) -> Result<(), Vec<crate::ValidationViolationV2>> {
        crate::validate_v2::validate_v2(self)
    }
}

/// Per-metric capability flags for schema version 2.
///
/// A `false` flag means the metric is **unsupported on this platform**.
/// Servers must report `None` for the corresponding value rather than
/// fabricating a zero or placeholder.
///
/// All four capability keys are required when deserializing a v2 payload.
/// An explicit `false` is meaningful and must not be confused with a missing
/// key in a truncated capabilities object.
///
/// There is deliberately no `Default` impl: `Default` would yield all-`false`,
/// which fails `validate()` for any snapshot carrying telemetry. Use
/// [`MetricCapabilitiesV2::new`] so the four flags stay explicit at
/// construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::struct_excessive_bools)]
pub struct MetricCapabilitiesV2 {
    /// Whether aggregate CPU I/O wait is reported.
    pub cpu_iowait: bool,
    /// Whether one-/five-/fifteen-minute load averages are reported.
    pub load_average: bool,
    /// Whether swap utilization is reported.
    pub swap: bool,
    /// Whether memory commit charge is reported.
    pub memory_commit: bool,
}

impl MetricCapabilitiesV2 {
    /// Build all four capability flags explicitly.
    #[must_use]
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn new(cpu_iowait: bool, load_average: bool, swap: bool, memory_commit: bool) -> Self {
        Self {
            cpu_iowait,
            load_average,
            swap,
            memory_commit,
        }
    }
}

/// CPU utilization snapshot for schema version 2.
///
/// Identical to v1 `CpuMetrics` but placed in the v2 module for
/// independent evolution.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CpuMetricsV2 {
    /// Number of logical CPU cores available to the kernel.
    pub logical_cores: u32,
    /// Total CPU busy percentage, `0.0..=100.0`.
    pub usage_pct: f32,
    /// Aggregate CPU I/O-wait percentage, `0.0..=100.0`. `None` when
    /// [`MetricCapabilitiesV2::cpu_iowait`] is `false`.
    pub iowait_pct: Option<f32>,
}

/// Swap utilization for schema version 2.
///
/// When `total_bytes` is zero, `usage_pct` is `0.0` rather than `NaN`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SwapMetrics {
    /// Used swap in bytes. Never exceeds `total_bytes`.
    pub used_bytes: u64,
    /// Total swap in bytes.
    pub total_bytes: u64,
    /// Swap utilization percentage, `0.0..=100.0`.
    pub usage_pct: f32,
}

/// Commit charge metrics (Windows memory commit accounting).
///
/// Represents the system's commit charge: the total bytes committed by all
/// processes, the commit limit, and the derived percentage. This is
/// conceptually distinct from swap and must not be serialized as swap.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CommitMetrics {
    /// Committed bytes in use.
    pub used_bytes: u64,
    /// Maximum commit limit in bytes.
    pub limit_bytes: u64,
    /// Commit utilization percentage, `0.0..=100.0`.
    pub usage_pct: f32,
}

/// Health and readiness response for schema version 2.
///
/// Do not construct non-Ready responses with struct literals (fields are `pub`
/// for serialization); use `warming()`/`warming_with_message()`/`failed()` so
/// `category`/`message` stay populated.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct HealthResponseV2 {
    /// Daemon schema version, always [`SCHEMA_VERSION_V2`].
    pub schema_version: u16,
    /// Current readiness state.
    pub state: crate::ReadinessState,
    /// Coarse category for non-ready responses. `None` when `state == Ready`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<crate::HealthCategory>,
    /// Short human-readable message. Never includes filesystem paths or
    /// internal error chains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Cached v2 snapshot, present only when `state == Ready`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<StatusSnapshotV2>,
}

/// Deserialization checks envelope invariants (schema version, snapshot
/// presence per readiness state) but deliberately does **not** validate the
/// embedded snapshot. Callers must invoke
/// `StatusSnapshotV2::validate` on the
/// received snapshot themselves.
impl<'de> Deserialize<'de> for HealthResponseV2 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        struct RawHealthResponseV2 {
            schema_version: u16,
            state: crate::ReadinessState,
            #[serde(default)]
            category: Option<crate::HealthCategory>,
            #[serde(default)]
            message: Option<String>,
            #[serde(default)]
            snapshot: Option<StatusSnapshotV2>,
        }

        let raw = RawHealthResponseV2::deserialize(deserializer)?;
        if raw.schema_version != SCHEMA_VERSION_V2 {
            return Err(serde::de::Error::custom(format!(
                "unsupported schema_version {} (expected {})",
                raw.schema_version, SCHEMA_VERSION_V2
            )));
        }
        match raw.state {
            crate::ReadinessState::Ready => {
                if raw.snapshot.is_none() {
                    return Err(serde::de::Error::custom(
                        "ready health response must include a snapshot",
                    ));
                }
                if raw.category.is_some() {
                    return Err(serde::de::Error::custom(
                        "ready health response must not include a category",
                    ));
                }
                if raw.message.is_some() {
                    return Err(serde::de::Error::custom(
                        "ready health response must not include a message",
                    ));
                }
            }
            crate::ReadinessState::Failed => {
                if raw.snapshot.is_some() {
                    return Err(serde::de::Error::custom(
                        "non-ready health response must not include a snapshot",
                    ));
                }
                if !crate::health::category_allowed(raw.state, raw.category) {
                    return Err(serde::de::Error::custom(
                        "failed health response must include a failure category",
                    ));
                }
            }
            crate::ReadinessState::Warming => {
                if raw.snapshot.is_some() {
                    return Err(serde::de::Error::custom(
                        "non-ready health response must not include a snapshot",
                    ));
                }
                if !crate::health::category_allowed(raw.state, raw.category) {
                    return Err(serde::de::Error::custom(
                        "warming health response must include the warming category",
                    ));
                }
            }
        }
        if let Some(message) = raw.message.as_deref() {
            if let Some(reason) = crate::health::message_violation(message) {
                return Err(serde::de::Error::custom(reason));
            }
        }
        Ok(Self {
            schema_version: raw.schema_version,
            state: raw.state,
            category: raw.category,
            message: raw.message,
            snapshot: raw.snapshot,
        })
    }
}

impl HealthResponseV2 {
    /// A `Ready` response wrapping the supplied v2 snapshot.
    ///
    /// Validated input only: the caller must ensure `snapshot` already
    /// passed [`StatusSnapshotV2::validate`]. Prefer [`Self::try_ready`]
    /// when the snapshot comes from an untrusted source: this constructor
    /// asserts the invariant in debug builds and publishes the snapshot
    /// as-is in release builds.
    #[must_use]
    pub fn ready(snapshot: StatusSnapshotV2) -> Self {
        debug_assert!(
            snapshot.validate().is_ok(),
            "ready v2 health responses require a validated snapshot"
        );
        Self {
            schema_version: SCHEMA_VERSION_V2,
            state: crate::ReadinessState::Ready,
            category: None,
            message: None,
            snapshot: Some(snapshot),
        }
    }

    /// A `Ready` response for a snapshot that is validated first.
    ///
    /// # Errors
    ///
    /// Returns the structured
    /// [`ValidationViolationV2`](crate::ValidationViolationV2) list from
    /// [`StatusSnapshotV2::validate`] so an invalid snapshot can never be
    /// advertised as `Ready`.
    pub fn try_ready(
        snapshot: StatusSnapshotV2,
    ) -> Result<Self, Vec<crate::ValidationViolationV2>> {
        snapshot.validate()?;
        Ok(Self::ready(snapshot))
    }

    /// A `Warming` response with a default message.
    #[must_use]
    pub fn warming() -> Self {
        Self::warming_with_message("collector warming up")
    }

    /// A `Warming` response with a custom message.
    ///
    /// The message is clamped into the wire bounds (NUL replaced, truncated
    /// to [`crate::MAX_HEALTH_MESSAGE_BYTES`] bytes). Use
    /// [`Self::try_warming_with_message`] to reject invalid messages instead.
    #[must_use]
    pub fn warming_with_message(message: impl Into<String>) -> Self {
        let message: String = message.into();
        let sanitized = crate::health::sanitize_health_message(&message);
        debug_assert!(
            crate::health::message_violation(&sanitized).is_none(),
            "sanitized health message must be wire-valid"
        );
        Self {
            schema_version: SCHEMA_VERSION_V2,
            state: crate::ReadinessState::Warming,
            category: Some(crate::HealthCategory::Warming),
            message: Some(sanitized),
            snapshot: None,
        }
    }

    /// A `Warming` response with a custom message, rejected when invalid.
    ///
    /// # Errors
    ///
    /// Returns the wire violation reason when the message exceeds
    /// [`crate::MAX_HEALTH_MESSAGE_BYTES`] bytes or contains NUL.
    pub fn try_warming_with_message(message: impl Into<String>) -> Result<Self, &'static str> {
        let message = message.into();
        if let Some(reason) = crate::health::message_violation(&message) {
            return Err(reason);
        }
        Ok(Self {
            schema_version: SCHEMA_VERSION_V2,
            state: crate::ReadinessState::Warming,
            category: Some(crate::HealthCategory::Warming),
            message: Some(message),
            snapshot: None,
        })
    }

    /// A `Failed` response with the given category and message.
    ///
    /// `HealthCategory::Warming` is normalized to
    /// `HealthCategory::CollectorFailure` because a `Failed` response carries a
    /// terminal cause and a `failed`+`warming` pair is rejected by this crate's
    /// own deserializer. Use [`Self::try_failed`] to reject that category
    /// instead. The message is clamped into the wire bounds (NUL replaced,
    /// truncated to [`crate::MAX_HEALTH_MESSAGE_BYTES`] bytes).
    #[must_use]
    pub fn failed(category: crate::HealthCategory, message: impl Into<String>) -> Self {
        let category = match category {
            crate::HealthCategory::Warming => crate::HealthCategory::CollectorFailure,
            terminal => terminal,
        };
        let message: String = message.into();
        let sanitized = crate::health::sanitize_health_message(&message);
        debug_assert!(
            crate::health::message_violation(&sanitized).is_none(),
            "sanitized health message must be wire-valid"
        );
        Self {
            schema_version: SCHEMA_VERSION_V2,
            state: crate::ReadinessState::Failed,
            category: Some(category),
            message: Some(sanitized),
            snapshot: None,
        }
    }

    /// A `Failed` response with the given category and message, rejected when invalid.
    ///
    /// # Errors
    ///
    /// Returns the wire violation reason when the category is `Warming`, the
    /// message exceeds [`crate::MAX_HEALTH_MESSAGE_BYTES`] bytes, or contains NUL.
    pub fn try_failed(
        category: crate::HealthCategory,
        message: impl Into<String>,
    ) -> Result<Self, &'static str> {
        if category == crate::HealthCategory::Warming {
            return Err("failed health responses require a terminal category");
        }
        let message = message.into();
        if let Some(reason) = crate::health::message_violation(&message) {
            return Err(reason);
        }
        Ok(Self {
            schema_version: SCHEMA_VERSION_V2,
            state: crate::ReadinessState::Failed,
            category: Some(category),
            message: Some(message),
            snapshot: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HealthCategory, ReadinessState};

    fn v2_identity() -> SystemIdentity {
        SystemIdentity {
            name: "test".into(),
            hostname: "test.local".into(),
            os_name: "linux".into(),
            os_version: "1.0".into(),
            kernel_name: "Linux".into(),
            kernel_release: "6.0.0".into(),
            architecture: "x86_64".into(),
        }
    }

    /// A minimal, fully valid v2 snapshot for envelope-level tests.
    fn v2_valid_snapshot() -> StatusSnapshotV2 {
        StatusSnapshotV2 {
            schema_version: SCHEMA_VERSION_V2,
            observed_at_unix_ms: 1,
            sample_interval_ms: 1000,
            capabilities: MetricCapabilitiesV2 {
                cpu_iowait: false,
                load_average: false,
                swap: false,
                memory_commit: false,
            },
            system: v2_identity(),
            cpu: CpuMetricsV2 {
                logical_cores: 2,
                usage_pct: 1.0,
                iowait_pct: None,
            },
            load: None,
            memory: crate::MemoryMetrics {
                used_bytes: 1,
                total_bytes: 2,
                usage_pct: 50.0,
            },
            swap: None,
            commit: None,
        }
    }

    #[test]
    fn v2_linux_snapshot_round_trips() {
        let snap = StatusSnapshotV2 {
            schema_version: SCHEMA_VERSION_V2,
            observed_at_unix_ms: 1_716_460_800_000,
            sample_interval_ms: 1000,
            capabilities: MetricCapabilitiesV2 {
                cpu_iowait: true,
                load_average: true,
                swap: true,
                memory_commit: false,
            },
            system: v2_identity(),
            cpu: CpuMetricsV2 {
                logical_cores: 8,
                usage_pct: 25.2,
                iowait_pct: Some(0.4),
            },
            load: Some(LoadAverage {
                one: 1.32,
                five: 0.91,
                fifteen: 0.62,
            }),
            memory: crate::MemoryMetrics {
                used_bytes: 5_900_000_000,
                total_bytes: 15_600_000_000,
                usage_pct: 37.8,
            },
            swap: Some(SwapMetrics {
                used_bytes: 0,
                total_bytes: 4_000_000_000,
                usage_pct: 0.0,
            }),
            commit: None,
        };
        let json = serde_json::to_string(&snap).unwrap();
        let parsed: StatusSnapshotV2 = serde_json::from_str(&json).unwrap();
        assert_eq!(snap, parsed);
    }

    #[test]
    fn v2_windows_snapshot_no_load_no_swap() {
        let snap = StatusSnapshotV2 {
            schema_version: SCHEMA_VERSION_V2,
            observed_at_unix_ms: 1_716_460_800_000,
            sample_interval_ms: 1000,
            capabilities: MetricCapabilitiesV2 {
                cpu_iowait: false,
                load_average: false,
                swap: false,
                memory_commit: true,
            },
            system: v2_identity(),
            cpu: CpuMetricsV2 {
                logical_cores: 4,
                usage_pct: 12.5,
                iowait_pct: None,
            },
            load: None,
            memory: crate::MemoryMetrics {
                used_bytes: 2_000_000_000,
                total_bytes: 8_000_000_000,
                usage_pct: 25.0,
            },
            swap: None,
            commit: Some(CommitMetrics {
                used_bytes: 3_000_000_000,
                limit_bytes: 8_000_000_000,
                usage_pct: 37.5,
            }),
        };
        let json = serde_json::to_string(&snap).unwrap();
        assert!(json.contains("\"load_average\":false"));
        assert!(json.contains("\"swap\":false"));
        assert!(json.contains("\"memory_commit\":true"));
        assert!(!json.contains("\"load\":"));
        assert!(!json.contains("\"swap_used_bytes\""));
        assert!(json.contains("\"commit\""));
        assert!(json.contains("\"used_bytes\""));

        let parsed: StatusSnapshotV2 = serde_json::from_str(&json).unwrap();
        assert_eq!(snap, parsed);
    }

    #[test]
    fn v2_health_ready_round_trips() {
        let snap = StatusSnapshotV2 {
            schema_version: SCHEMA_VERSION_V2,
            observed_at_unix_ms: 1,
            sample_interval_ms: 1000,
            capabilities: MetricCapabilitiesV2 {
                cpu_iowait: false,
                load_average: true,
                swap: false,
                memory_commit: true,
            },
            system: v2_identity(),
            cpu: CpuMetricsV2 {
                logical_cores: 4,
                usage_pct: 10.0,
                iowait_pct: None,
            },
            load: Some(LoadAverage {
                one: 1.0,
                five: 0.5,
                fifteen: 0.3,
            }),
            memory: crate::MemoryMetrics {
                used_bytes: 1_000_000_000,
                total_bytes: 4_000_000_000,
                usage_pct: 25.0,
            },
            swap: None,
            commit: Some(CommitMetrics {
                used_bytes: 2_000_000_000,
                limit_bytes: 8_000_000_000,
                usage_pct: 25.0,
            }),
        };
        let health = HealthResponseV2::ready(snap);
        let json = serde_json::to_string(&health).unwrap();
        let parsed: HealthResponseV2 = serde_json::from_str(&json).unwrap();
        assert_eq!(health, parsed);
        assert_eq!(parsed.state, ReadinessState::Ready);
        assert!(parsed.snapshot.is_some());
    }

    #[test]
    fn v2_health_warming_round_trips() {
        let health = HealthResponseV2::warming();
        let json = serde_json::to_string(&health).unwrap();
        let parsed: HealthResponseV2 = serde_json::from_str(&json).unwrap();
        assert_eq!(health, parsed);
        assert_eq!(parsed.state, ReadinessState::Warming);
        assert!(parsed.snapshot.is_none());
    }

    #[test]
    fn v2_failed_constructor_normalizes_warming_category() {
        assert!(HealthResponseV2::try_failed(HealthCategory::Warming, "still warming").is_err());
        let failed = HealthResponseV2::failed(HealthCategory::Warming, "still warming");
        assert_eq!(failed.category, Some(HealthCategory::CollectorFailure));
        let json = serde_json::to_string(&failed).expect("serialize");
        let parsed: HealthResponseV2 = serde_json::from_str(&json).expect("wire-valid failed pair");
        assert_eq!(parsed, failed);
        assert_eq!(
            HealthResponseV2::failed(HealthCategory::NotServing, "stopping").category,
            Some(HealthCategory::NotServing)
        );
    }

    #[test]
    fn v2_health_failed_round_trips() {
        let health = HealthResponseV2::failed(HealthCategory::CollectorFailure, "boom");
        let json = serde_json::to_string(&health).unwrap();
        let parsed: HealthResponseV2 = serde_json::from_str(&json).unwrap();
        assert_eq!(health, parsed);
        assert_eq!(parsed.state, ReadinessState::Failed);
        assert_eq!(parsed.message.as_deref(), Some("boom"));
    }

    #[test]
    fn v2_ready_health_requires_snapshot() {
        let json = r#"{"schema_version":2,"state":"ready","snapshot":null}"#;
        assert!(serde_json::from_str::<HealthResponseV2>(json).is_err());
    }

    #[test]
    fn v2_ready_health_rejects_category() {
        let snap = StatusSnapshotV2 {
            schema_version: SCHEMA_VERSION_V2,
            observed_at_unix_ms: 1,
            sample_interval_ms: 1000,
            capabilities: MetricCapabilitiesV2 {
                cpu_iowait: false,
                load_average: true,
                swap: false,
                memory_commit: true,
            },
            system: v2_identity(),
            cpu: CpuMetricsV2 {
                logical_cores: 4,
                usage_pct: 10.0,
                iowait_pct: None,
            },
            load: Some(LoadAverage {
                one: 1.0,
                five: 0.5,
                fifteen: 0.3,
            }),
            memory: crate::MemoryMetrics {
                used_bytes: 1_000_000_000,
                total_bytes: 4_000_000_000,
                usage_pct: 25.0,
            },
            swap: None,
            commit: Some(CommitMetrics {
                used_bytes: 2_000_000_000,
                limit_bytes: 8_000_000_000,
                usage_pct: 25.0,
            }),
        };
        let mut json = serde_json::to_value(HealthResponseV2::ready(snap)).unwrap();
        json["category"] = serde_json::json!("warming");
        let body = serde_json::to_string(&json).unwrap();
        assert!(serde_json::from_str::<HealthResponseV2>(&body).is_err());
    }

    #[test]
    fn v2_health_rejects_unsupported_schema_version() {
        let json = r#"{"schema_version":99,"state":"warming"}"#;
        assert!(serde_json::from_str::<HealthResponseV2>(json).is_err());
        let json = r#"{"schema_version":1,"state":"warming"}"#;
        assert!(serde_json::from_str::<HealthResponseV2>(json).is_err());
    }

    #[test]
    fn v2_non_ready_health_forbids_snapshot() {
        // Any snapshot body is enough to trip the invariant; it is rejected
        // before the snapshot itself is inspected.
        let json = r#"{"schema_version":2,"state":"warming","snapshot":{"schema_version":2,"observed_at_unix_ms":0,"sample_interval_ms":0,"capabilities":{"cpu_iowait":false,"load_average":false,"swap":false,"memory_commit":false},"system":{"name":"","hostname":"","os_name":"","os_version":"","kernel_name":"","kernel_release":"","architecture":""},"cpu":{"logical_cores":0,"usage_pct":0.0,"iowait_pct":null},"load":null,"memory":{"used_bytes":0,"total_bytes":0,"usage_pct":0.0},"swap":null,"commit":null}}"#;
        assert!(serde_json::from_str::<HealthResponseV2>(json).is_err());
    }

    #[test]
    fn v2_failed_health_requires_category() {
        let json = r#"{"schema_version":2,"state":"failed","message":"collector failed"}"#;
        assert!(serde_json::from_str::<HealthResponseV2>(json).is_err());
    }

    #[test]
    fn v2_warming_health_requires_category() {
        let json = r#"{"schema_version":2,"state":"warming","message":"warming"}"#;
        assert!(serde_json::from_str::<HealthResponseV2>(json).is_err());
    }

    #[test]
    fn v2_non_ready_states_reject_contradictory_categories() {
        for (state, category) in [
            ("warming", "collector_failure"),
            ("warming", "not_serving"),
            ("failed", "warming"),
        ] {
            let json = format!(
                r#"{{"schema_version":2,"state":"{state}","category":"{category}","message":"x"}}"#
            );
            assert!(
                serde_json::from_str::<HealthResponseV2>(&json).is_err(),
                "{state} + {category} must be rejected"
            );
        }
        for (state, category) in [
            ("warming", "warming"),
            ("failed", "collector_failure"),
            ("failed", "not_serving"),
        ] {
            let json = format!(
                r#"{{"schema_version":2,"state":"{state}","category":"{category}","message":"x"}}"#
            );
            let parsed: HealthResponseV2 = serde_json::from_str(&json).expect("valid pairing");
            assert_eq!(
                parsed.category,
                Some(match category {
                    "warming" => HealthCategory::Warming,
                    "collector_failure" => HealthCategory::CollectorFailure,
                    _ => HealthCategory::NotServing,
                })
            );
        }
    }

    #[test]
    fn v2_ready_health_rejects_a_message() {
        let mut json = serde_json::to_value(HealthResponseV2::ready(v2_valid_snapshot())).unwrap();
        json["message"] = serde_json::json!("hi");
        let body = serde_json::to_string(&json).unwrap();
        assert!(serde_json::from_str::<HealthResponseV2>(&body).is_err());
    }

    #[test]
    fn v2_health_messages_are_bounded_and_nul_free() {
        let oversize = "x".repeat(crate::MAX_HEALTH_MESSAGE_BYTES + 1);
        let raw = serde_json::json!({
            "schema_version": 2,
            "state": "failed",
            "category": "collector_failure",
            "message": oversize,
        });
        assert!(serde_json::from_value::<HealthResponseV2>(raw).is_err());
        assert!(HealthResponseV2::try_failed(HealthCategory::CollectorFailure, &oversize).is_err());
        assert!(HealthResponseV2::try_warming_with_message(&oversize).is_err());

        let json = r#"{"schema_version":2,"state":"failed","category":"collector_failure","message":"a\u0000b"}"#;
        assert!(serde_json::from_str::<HealthResponseV2>(json).is_err());
        assert!(HealthResponseV2::try_failed(HealthCategory::CollectorFailure, "a\0b").is_err());

        let clamped = HealthResponseV2::failed(HealthCategory::CollectorFailure, &oversize);
        let message = clamped.message.as_deref().expect("message");
        assert_eq!(message.len(), crate::MAX_HEALTH_MESSAGE_BYTES);
        let json = serde_json::to_string(&clamped).expect("serialize");
        assert!(serde_json::from_str::<HealthResponseV2>(&json).is_ok());

        let nul_clamped = HealthResponseV2::failed(HealthCategory::CollectorFailure, "a\0b");
        assert!(!nul_clamped
            .message
            .as_deref()
            .expect("message")
            .contains('\0'));
        let json = serde_json::to_string(&nul_clamped).expect("serialize");
        assert!(serde_json::from_str::<HealthResponseV2>(&json).is_ok());
    }

    #[test]
    fn v2_health_message_sanitize_truncates_on_char_boundary() {
        // `é` is 2 bytes; 511 `x` + `é` would be 513 bytes, so the clamp
        // must drop the trailing `é` rather than split it.
        let message = format!("{}{}", "x".repeat(511), "é");
        assert_eq!(message.len(), 513);
        let clamped = HealthResponseV2::failed(HealthCategory::CollectorFailure, message);
        let out = clamped.message.as_deref().expect("message");
        assert!(out.len() <= crate::MAX_HEALTH_MESSAGE_BYTES);
        let json = serde_json::to_string(&clamped).expect("serialize");
        assert!(serde_json::from_str::<HealthResponseV2>(&json).is_ok());
    }

    #[test]
    fn oversized_collections_are_rejected_during_deserialization() {
        let base = serde_json::to_value(v2_valid_snapshot()).expect("snapshot value");
        // `drives` lives on the flat payload, not the base snapshot.
        let drive = serde_json::json!({"name": "/", "used_bytes": 0, "total_bytes": 1});
        let many_drives: Vec<_> = (0..65).map(|_| drive.clone()).collect();
        let mut payload = base.clone();
        payload["drives"] = serde_json::Value::Array(many_drives);
        assert!(
            serde_json::from_value::<StatusPayloadV2>(payload).is_err(),
            "65 drives must be rejected during deserialization"
        );

        let device = serde_json::json!({
            "id": "sda", "name": "sda",
            "read_bytes_per_sec": 1, "write_bytes_per_sec": 2
        });
        let many_devices: Vec<_> = (0..65).map(|_| device.clone()).collect();
        let mut payload = base.clone();
        payload["disk_io"] = serde_json::json!({
            "aggregate_read_bytes_per_sec": 1,
            "aggregate_write_bytes_per_sec": 2,
            "devices": many_devices,
        });
        assert!(
            serde_json::from_value::<StatusPayloadV2>(payload).is_err(),
            "65 disk devices must be rejected during deserialization"
        );

        let iface = serde_json::json!({
            "id": "eth0", "name": "eth0",
            "rx_bytes_per_sec": 1, "tx_bytes_per_sec": 2,
            "is_loopback": false, "aggregate_member": false
        });
        let many_ifaces: Vec<_> = (0..65).map(|_| iface.clone()).collect();
        let mut payload = base.clone();
        payload["network"] = serde_json::json!({
            "aggregate_rx_bytes_per_sec": 1,
            "aggregate_tx_bytes_per_sec": 2,
            "interfaces": many_ifaces,
        });
        assert!(
            serde_json::from_value::<StatusPayloadV2>(payload).is_err(),
            "65 network interfaces must be rejected during deserialization"
        );

        // At the validation bound (32) deserialization still succeeds.
        let few_drives: Vec<_> = (0..32)
            .map(
                |i| serde_json::json!({"name": format!("/{i}"), "used_bytes": 0, "total_bytes": 1}),
            )
            .collect();
        let mut payload = base.clone();
        payload["drives"] = serde_json::Value::Array(few_drives);
        let parsed: StatusPayloadV2 =
            serde_json::from_value(payload).expect("32 drives deserialize");
        parsed.validate().expect("32 drives validate");
    }

    #[test]
    fn v2_try_ready_refuses_an_invalid_snapshot() {
        let snapshot = v2_valid_snapshot();
        HealthResponseV2::try_ready(snapshot.clone()).expect("valid snapshot is ready");

        let mut invalid = snapshot;
        invalid.cpu.logical_cores = 0;
        assert!(HealthResponseV2::try_ready(invalid).is_err());
    }

    #[test]
    fn v2_schema_version_constant() {
        assert_eq!(SCHEMA_VERSION_V2, 2);
    }

    #[test]
    fn capabilities_new_requires_explicit_flags() {
        let caps = MetricCapabilitiesV2::new(true, false, true, false);
        assert!(caps.cpu_iowait);
        assert!(!caps.load_average);
        assert!(caps.swap);
        assert!(!caps.memory_commit);
    }
}
