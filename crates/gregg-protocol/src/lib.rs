//! `gregg-protocol` defines the versioned JSON wire contract shared by `greggd` and `gregg`.
//! V1/v2 values use raw units; capability flags distinguish unsupported metrics from missing samples.
//! Unknown additive JSON fields are ignored; required fields change only through an explicit compatibility decision.
//! See `architecture/protocol.md` and `architecture/gregg-protocol.md` for the governing wire rules.

#![forbid(unsafe_code)]

pub mod v2;

mod health;
mod scheduler;
mod snapshot;
mod validate;
mod validate_scheduler;
mod validate_v2;

#[cfg(feature = "test_support")]
pub mod test_support;

pub use health::{HealthCategory, HealthResponse, ReadinessState};
pub use scheduler::{
    json_escaped_len, output_text_from_bytes, truncate_to_escaped_budget, SchedulerEpochV2,
    SchedulerHistoryV2, SchedulerJobHistoryV2, SchedulerJobStateV2, SchedulerJobV2,
    SchedulerLoadGateV2, SchedulerOutcomeV2, SchedulerOutputV2, SchedulerRunRecordV2,
    SchedulerRunSummaryV2, SchedulerSummaryV2, DEFAULT_SCHEDULER_HISTORY_LIMIT,
    MAX_SCHEDULER_HISTORY_BODY_BYTES, MAX_SCHEDULER_HISTORY_LIMIT, MAX_SCHEDULER_JOBS,
    MAX_SCHEDULER_JOB_NAME_BYTES, MAX_SCHEDULER_OUTPUT_BYTES, MAX_SCHEDULER_OUTPUT_TEXT_BYTES,
    MAX_SCHEDULER_SCHEDULE_BYTES, MAX_SCHEDULER_SUMMARY_BODY_BYTES,
};
pub use snapshot::{
    CpuMetrics, LoadAverage, MemoryMetrics, MetricCapabilities, StatusSnapshot, SwapMetrics,
    SystemIdentity,
};
pub use validate::{ValidationViolation, ViolationKind};
pub use validate_scheduler::{
    history_body_exceeds_budget, validate_history, validate_summary, ValidationViolationScheduler,
    ViolationKindScheduler,
};
pub use validate_v2::{validate_payload_v2, validate_v2, ValidationViolationV2, ViolationKindV2};

/// Schema major version implemented by this crate (version 1).
///
/// Wire payloads whose `schema_version` does not match this value are
/// rejected by [`StatusSnapshot::validate`]. Additive changes within version 1
/// are allowed by the compatibility policy; breaking changes require a new
/// schema major and explicit migration handling.
pub const SCHEMA_VERSION_V1: u16 = 1;

/// Maximum sampling cadence accepted by the wire validation rules.
pub const MAX_SAMPLE_INTERVAL_MS: u64 = 86_400_000;

/// Maximum UTF-8 byte length accepted for any system identity field.
pub const MAX_IDENTITY_FIELD_BYTES: usize = 512;

/// Maximum UTF-8 byte length accepted for a health response `message`.
///
/// Health messages are short operator diagnostics ("collector warming up"),
/// never metric payloads. The bound keeps a hostile or buggy peer from
/// forcing an unbounded allocation before the response is classified.
pub const MAX_HEALTH_MESSAGE_BYTES: usize = 512;
