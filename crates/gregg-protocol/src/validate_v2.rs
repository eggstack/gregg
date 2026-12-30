//! Semantic validation for schema-version-2 snapshots, separate from serde decoding.
//! Derived percentages and their byte counts are validated independently. See `architecture/gregg-protocol.md`.

use std::collections::HashSet;
use std::fmt;

use thiserror::Error;

use crate::v2::{
    CommitMetrics, DiskIoMetrics, NetworkInterfaceMetrics, StatusPayloadV2, StatusSnapshotV2,
    SwapMetrics, MAX_CAPACITY_BITS_PER_SEC, MAX_CPU_FREQUENCY_HZ, MAX_DISK_IO_ENTRIES,
    MAX_DRIVE_ENTRIES, MAX_DRIVE_NAME_BYTES, MAX_LIVE_METRIC_ID_BYTES, MAX_LIVE_METRIC_NAME_BYTES,
    MAX_NETWORK_INTERFACE_ENTRIES, MAX_RATE_BYTES_PER_SEC, SCHEMA_VERSION_V2,
};
use crate::{
    LoadAverage, MemoryMetrics, SystemIdentity, MAX_IDENTITY_FIELD_BYTES, MAX_SAMPLE_INTERVAL_MS,
};

/// A single protocol-invariant violation for v2 snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{kind}")]
pub struct ValidationViolationV2 {
    /// Field-level violation kind.
    pub kind: ViolationKindV2,
    /// JSON path to the offending field, in dotted lowercase form.
    pub field: String,
}

impl ValidationViolationV2 {
    fn new(kind: ViolationKindV2, field: impl Into<String>) -> Self {
        Self {
            kind,
            field: field.into(),
        }
    }
}

/// The kind of a single protocol-invariant violation for v2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViolationKindV2 {
    /// `schema_version` did not match the supported version.
    UnsupportedSchemaVersion { found: u16 },
    /// An integer count that must be positive was zero.
    ZeroNotAllowed,
    /// The sampling cadence exceeded the protocol maximum.
    SampleIntervalOutOfRange { max_ms: u64 },
    /// A percentage value was not finite (NaN or infinite).
    PercentageNotFinite,
    /// A percentage value was outside the closed `0.0..=100.0` interval.
    PercentageOutOfRange,
    /// A load average was non-finite or negative.
    LoadValueOutOfRange,
    /// `used_bytes` exceeded `total_bytes` or `limit_bytes`.
    UsedExceedsTotal,
    /// `available_bytes` exceeded `total_bytes`.
    AvailableExceedsTotal,
    /// `cpu_iowait` capability and `iowait_pct` presence disagreed.
    IowaitCapabilityMismatch,
    /// `load_average` capability and `load` presence disagreed.
    LoadCapabilityMismatch,
    /// `swap` capability and `swap` presence disagreed.
    SwapCapabilityMismatch,
    /// `memory_commit` capability and `commit` presence disagreed.
    CommitCapabilityMismatch,
    /// A drive display name was empty, whitespace-only, or NUL-padded.
    EmptyDriveName,
    /// A drive display name exceeded the protocol bound.
    DriveNameTooLong { max_bytes: usize },
    /// A drive display name occurred more than once.
    DuplicateDriveName,
    /// A disk-I/O `drive_name` association does not match any drive in the payload.
    UnknownDriveAssociation,
    /// The drive collection exceeded the protocol bound.
    TooManyDrives { max_entries: usize },
    /// CPU frequency was explicitly reported as zero.
    CpuFrequencyZero,
    /// CPU frequency exceeded the plausible maximum.
    CpuFrequencyExceedsMaximum { max_hz: u64 },
    /// The disk-I/O collection exceeded the protocol bound.
    TooManyDiskIoDevices { max_entries: usize },
    /// A disk-I/O identity was empty or contained a NUL character.
    DiskIoIdInvalid,
    /// A disk-I/O identity exceeded the protocol bound.
    DiskIoIdTooLong { max_bytes: usize },
    /// A disk-I/O display name or association was empty or contained NUL.
    DiskIoNameInvalid,
    /// A disk-I/O display name or association exceeded the protocol bound.
    DiskIoNameTooLong { max_bytes: usize },
    /// A disk-I/O identity occurred more than once.
    DuplicateDiskIoId,
    /// The network interface collection exceeded the protocol bound.
    TooManyNetworkInterfaces { max_entries: usize },
    /// A network interface identity was empty or contained a NUL character.
    NetworkInterfaceIdInvalid,
    /// A network interface identity exceeded the protocol bound.
    NetworkInterfaceIdTooLong { max_bytes: usize },
    /// A network interface display name was empty or contained NUL.
    NetworkInterfaceNameInvalid,
    /// A network interface display name exceeded the protocol bound.
    NetworkInterfaceNameTooLong { max_bytes: usize },
    /// A network interface identity occurred more than once.
    DuplicateNetworkInterfaceId,
    /// A link capacity was explicitly reported as zero.
    ZeroCapacity,
    /// A link capacity exceeded the plausible maximum.
    CapacityExceedsMaximum { max_bits_per_sec: u64 },
    /// A loopback interface was incorrectly selected for aggregate capacity.
    LoopbackAggregateMember,
    /// A throughput rate exceeded the plausible maximum.
    RateExceedsMaximum { max_bytes_per_sec: u64 },
    /// An identity string was empty or contained NUL padding.
    InvalidIdentityField,
}

impl fmt::Display for ViolationKindV2 {
    #[allow(clippy::too_many_lines)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSchemaVersion { found } => write!(
                f,
                "unsupported schema_version {found} (expected {SCHEMA_VERSION_V2})"
            ),
            Self::ZeroNotAllowed => f.write_str("value must be positive"),
            Self::SampleIntervalOutOfRange { max_ms } => {
                write!(f, "sample interval must be at most {max_ms} ms")
            }
            Self::PercentageNotFinite => f.write_str("percentage must be finite"),
            Self::PercentageOutOfRange => f.write_str("percentage must be in 0.0..=100.0"),
            Self::LoadValueOutOfRange => {
                f.write_str("load average must be finite and non-negative")
            }
            Self::UsedExceedsTotal => f.write_str("used exceeds total/limit"),
            Self::AvailableExceedsTotal => f.write_str("available exceeds total"),
            Self::IowaitCapabilityMismatch => {
                f.write_str("iowait_pct must be Some(_) iff cpu_iowait capability is true")
            }
            Self::LoadCapabilityMismatch => {
                f.write_str("load must be Some(_) iff load_average capability is true")
            }
            Self::SwapCapabilityMismatch => {
                f.write_str("swap must be Some(_) iff swap capability is true")
            }
            Self::CommitCapabilityMismatch => {
                f.write_str("commit must be Some(_) iff memory_commit capability is true")
            }
            Self::EmptyDriveName => {
                f.write_str("drive name must be non-empty, non-blank, and NUL-free")
            }
            Self::DriveNameTooLong { max_bytes } => {
                write!(f, "drive name exceeds maximum length of {max_bytes} bytes")
            }
            Self::DuplicateDriveName => f.write_str("drive names must be unique"),
            Self::UnknownDriveAssociation => {
                f.write_str("disk-I/O drive association must match a payload drive")
            }
            Self::TooManyDrives { max_entries } => {
                write!(
                    f,
                    "drive list exceeds maximum length of {max_entries} entries"
                )
            }
            Self::CpuFrequencyZero => f.write_str("cpu frequency must be positive"),
            Self::CpuFrequencyExceedsMaximum { max_hz } => {
                write!(f, "cpu frequency exceeds maximum of {max_hz} Hz")
            }
            Self::TooManyDiskIoDevices { max_entries } => write!(
                f,
                "disk-I/O device list exceeds maximum length of {max_entries} entries"
            ),
            Self::DiskIoIdInvalid => {
                f.write_str("disk-I/O identity must be non-empty and contain no NUL characters")
            }
            Self::DiskIoIdTooLong { max_bytes } => {
                write!(f, "disk-I/O identity exceeds maximum length of {max_bytes} bytes")
            }
            Self::DiskIoNameInvalid => f.write_str(
                "disk-I/O display name or association must be non-empty and contain no NUL characters",
            ),
            Self::DiskIoNameTooLong { max_bytes } => write!(
                f,
                "disk-I/O display name or association exceeds maximum length of {max_bytes} bytes"
            ),
            Self::DuplicateDiskIoId => f.write_str("disk-I/O identities must be unique"),
            Self::TooManyNetworkInterfaces { max_entries } => write!(
                f,
                "network interface list exceeds maximum length of {max_entries} entries"
            ),
            Self::NetworkInterfaceIdInvalid => f.write_str(
                "network interface identity must be non-empty and contain no NUL characters",
            ),
            Self::NetworkInterfaceIdTooLong { max_bytes } => write!(
                f,
                "network interface identity exceeds maximum length of {max_bytes} bytes"
            ),
            Self::NetworkInterfaceNameInvalid => f.write_str(
                "network interface display name must be non-empty and contain no NUL characters",
            ),
            Self::NetworkInterfaceNameTooLong { max_bytes } => write!(
                f,
                "network interface display name exceeds maximum length of {max_bytes} bytes"
            ),
            Self::DuplicateNetworkInterfaceId => {
                f.write_str("network interface identities must be unique")
            }
            Self::ZeroCapacity => f.write_str("capacity must be positive when present"),
            Self::CapacityExceedsMaximum { max_bits_per_sec } => write!(
                f,
                "capacity exceeds maximum of {max_bits_per_sec} bits per second"
            ),
            Self::LoopbackAggregateMember => {
                f.write_str("loopback interfaces must not be aggregate members")
            }
            Self::RateExceedsMaximum { max_bytes_per_sec } => write!(
                f,
                "throughput rate exceeds maximum of {max_bytes_per_sec} bytes per second"
            ),
            Self::InvalidIdentityField => {
                write!(
                    f,
                    "identity field must be non-empty, NUL-free, and at most {MAX_IDENTITY_FIELD_BYTES} bytes"
                )
            }
        }
    }
}

/// Validate a v2 snapshot against every version-2 invariant.
///
/// Returns `Ok(())` or a list of structured violations.
pub fn validate_v2(snap: &StatusSnapshotV2) -> Result<(), Vec<ValidationViolationV2>> {
    let mut violations = Vec::new();

    if snap.schema_version != SCHEMA_VERSION_V2 {
        violations.push(ValidationViolationV2::new(
            ViolationKindV2::UnsupportedSchemaVersion {
                found: snap.schema_version,
            },
            "schema_version",
        ));
    }

    if snap.observed_at_unix_ms == 0 {
        violations.push(ValidationViolationV2::new(
            ViolationKindV2::ZeroNotAllowed,
            "observed_at_unix_ms",
        ));
    }
    if snap.sample_interval_ms == 0 {
        violations.push(ValidationViolationV2::new(
            ViolationKindV2::ZeroNotAllowed,
            "sample_interval_ms",
        ));
    } else if snap.sample_interval_ms > MAX_SAMPLE_INTERVAL_MS {
        violations.push(ValidationViolationV2::new(
            ViolationKindV2::SampleIntervalOutOfRange {
                max_ms: MAX_SAMPLE_INTERVAL_MS,
            },
            "sample_interval_ms",
        ));
    }

    validate_identity_v2(&snap.system, &mut violations);
    validate_cpu_v2(&snap.cpu, snap.capabilities.cpu_iowait, &mut violations);
    validate_load_v2(
        snap.load.as_ref(),
        snap.capabilities.load_average,
        &mut violations,
    );
    validate_memory_v2(&snap.memory, &mut violations);
    validate_swap_v2(snap.swap.as_ref(), snap.capabilities.swap, &mut violations);
    validate_commit_v2(
        snap.commit.as_ref(),
        snap.capabilities.memory_commit,
        &mut violations,
    );

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// Validate a flat v2 status payload, including its optional drive data.
pub fn validate_payload_v2(payload: &StatusPayloadV2) -> Result<(), Vec<ValidationViolationV2>> {
    let mut violations = match validate_v2(&payload.snapshot) {
        Ok(()) => Vec::new(),
        Err(violations) => violations,
    };

    if let Some(drives) = &payload.drives {
        if drives.len() > MAX_DRIVE_ENTRIES {
            violations.push(ValidationViolationV2::new(
                ViolationKindV2::TooManyDrives {
                    max_entries: MAX_DRIVE_ENTRIES,
                },
                "drives",
            ));
        }
        // Validate every entry even when the payload exceeds the protocol
        // bound: `TooManyDrives` rejects the payload as a whole, while the
        // per-entry violations give diagnostics visibility into problems in
        // the excess entries. Duplicate detection uses a set so an
        // attacker-sized list stays linear instead of quadratic.
        let mut drive_names: HashSet<&str> = HashSet::new();
        for (index, drive) in drives.iter().enumerate() {
            // A drive name is a display-only mount label, so it keeps its
            // historical tolerance for unusual bytes, but it must still be
            // a usable label: not empty, not whitespace-only, and free of
            // the NUL padding that identity fields reject.
            if drive.name.trim().is_empty() || drive.name.contains('\0') {
                violations.push(ValidationViolationV2::new(
                    ViolationKindV2::EmptyDriveName,
                    format!("drives[{index}].name"),
                ));
            }
            if drive.name.len() > MAX_DRIVE_NAME_BYTES {
                violations.push(ValidationViolationV2::new(
                    ViolationKindV2::DriveNameTooLong {
                        max_bytes: MAX_DRIVE_NAME_BYTES,
                    },
                    format!("drives[{index}].name"),
                ));
            }
            // An all-zero drive is a legitimate empty or placeholder volume
            // (a zero-length tmpfs mount, a not-yet-populated device), so
            // only reject a zero total that claims non-zero content. This
            // mirrors `validate_memory_v2`/`validate_swap_v2`/
            // `validate_commit_v2`.
            if drive.total_bytes == 0
                && (drive.used_bytes > 0 || drive.available_bytes.is_some_and(|a| a > 0))
            {
                violations.push(ValidationViolationV2::new(
                    ViolationKindV2::ZeroNotAllowed,
                    format!("drives[{index}].total_bytes"),
                ));
            }
            if drive.used_bytes > drive.total_bytes {
                violations.push(ValidationViolationV2::new(
                    ViolationKindV2::UsedExceedsTotal,
                    format!("drives[{index}].used_bytes"),
                ));
            }
            if drive
                .available_bytes
                .is_some_and(|available| available > drive.total_bytes)
            {
                violations.push(ValidationViolationV2::new(
                    ViolationKindV2::AvailableExceedsTotal,
                    format!("drives[{index}].available_bytes"),
                ));
            }
            if !drive_names.insert(drive.name.as_str()) {
                violations.push(ValidationViolationV2::new(
                    ViolationKindV2::DuplicateDriveName,
                    format!("drives[{index}].name"),
                ));
            }
        }
    }

    if payload.cpu_frequency_hz.is_some_and(|hz| hz == 0) {
        violations.push(ValidationViolationV2::new(
            ViolationKindV2::CpuFrequencyZero,
            "cpu_frequency_hz",
        ));
    }
    if payload
        .cpu_frequency_hz
        .is_some_and(|hz| hz > MAX_CPU_FREQUENCY_HZ)
    {
        violations.push(ValidationViolationV2::new(
            ViolationKindV2::CpuFrequencyExceedsMaximum {
                max_hz: MAX_CPU_FREQUENCY_HZ,
            },
            "cpu_frequency_hz",
        ));
    }
    if let Some(disk_io) = &payload.disk_io {
        validate_disk_io(disk_io, payload.drives.as_deref(), &mut violations);
    }
    if let Some(network) = &payload.network {
        validate_network(network, &mut violations);
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

fn validate_disk_io(
    disk_io: &crate::v2::DiskIoPayload,
    drives: Option<&[crate::v2::DriveMetrics]>,
    out: &mut Vec<ValidationViolationV2>,
) {
    check_rate(
        disk_io.aggregate_read_bytes_per_sec,
        "disk_io.aggregate_read_bytes_per_sec",
        out,
    );
    check_rate(
        disk_io.aggregate_write_bytes_per_sec,
        "disk_io.aggregate_write_bytes_per_sec",
        out,
    );
    if disk_io.devices.len() > MAX_DISK_IO_ENTRIES {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::TooManyDiskIoDevices {
                max_entries: MAX_DISK_IO_ENTRIES,
            },
            "disk_io.devices",
        ));
    }
    // One membership set instead of a per-device linear scan: the
    // `TooManyDiskIoDevices` violation does not stop per-entry validation,
    // so the scan must stay linear over an attacker-sized list.
    let known_drives: Option<HashSet<&str>> =
        drives.map(|drives| drives.iter().map(|drive| drive.name.as_str()).collect());
    let mut seen_ids: HashSet<&str> = HashSet::new();
    for (index, device) in disk_io.devices.iter().enumerate() {
        validate_disk_io_device(index, device, known_drives.as_ref(), out);
        if !seen_ids.insert(device.id.trim()) {
            out.push(ValidationViolationV2::new(
                ViolationKindV2::DuplicateDiskIoId,
                format!("disk_io.devices[{index}].id"),
            ));
        }
    }
}

fn validate_disk_io_device(
    index: usize,
    device: &DiskIoMetrics,
    known_drives: Option<&HashSet<&str>>,
    out: &mut Vec<ValidationViolationV2>,
) {
    if device.id.trim().is_empty() || device.id.contains('\0') {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::DiskIoIdInvalid,
            format!("disk_io.devices[{index}].id"),
        ));
    }
    if device.id.len() > MAX_LIVE_METRIC_ID_BYTES {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::DiskIoIdTooLong {
                max_bytes: MAX_LIVE_METRIC_ID_BYTES,
            },
            format!("disk_io.devices[{index}].id"),
        ));
    }
    validate_disk_io_name(
        &device.name,
        || format!("disk_io.devices[{index}].name"),
        out,
    );
    if let Some(drive_name) = &device.drive_name {
        validate_disk_io_name(
            drive_name,
            || format!("disk_io.devices[{index}].drive_name"),
            out,
        );
        // Only enforce the association when the payload actually carries a
        // drive list. `drives == None` means unavailable/legacy, where the
        // reference cannot be verified; `Some([])` means "enumerated, none
        // eligible", so any association is dangling.
        if let Some(known_drives) = known_drives {
            if !known_drives.contains(drive_name.as_str()) {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::UnknownDriveAssociation,
                    format!("disk_io.devices[{index}].drive_name"),
                ));
            }
        }
    }
    if device.read_bytes_per_sec > MAX_RATE_BYTES_PER_SEC {
        check_rate(
            device.read_bytes_per_sec,
            &format!("disk_io.devices[{index}].read_bytes_per_sec"),
            out,
        );
    }
    if device.write_bytes_per_sec > MAX_RATE_BYTES_PER_SEC {
        check_rate(
            device.write_bytes_per_sec,
            &format!("disk_io.devices[{index}].write_bytes_per_sec"),
            out,
        );
    }
}

fn validate_disk_io_name(
    name: &str,
    field: impl FnOnce() -> String,
    out: &mut Vec<ValidationViolationV2>,
) {
    // Unlike drive names (mount-path labels that historically contained odd
    // bytes and are length-only checked), disk-I/O names are protocol
    // identifiers and reject NUL like identity fields. The field string is
    // built lazily so the valid path allocates nothing.
    let invalid = name.trim().is_empty() || name.contains('\0');
    let too_long = name.len() > MAX_LIVE_METRIC_NAME_BYTES;
    if !invalid && !too_long {
        return;
    }
    let f = field();
    if invalid {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::DiskIoNameInvalid,
            f.clone(),
        ));
    }
    if too_long {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::DiskIoNameTooLong {
                max_bytes: MAX_LIVE_METRIC_NAME_BYTES,
            },
            f,
        ));
    }
}

fn validate_network(network: &crate::v2::NetworkPayload, out: &mut Vec<ValidationViolationV2>) {
    check_rate(
        network.aggregate_rx_bytes_per_sec,
        "network.aggregate_rx_bytes_per_sec",
        out,
    );
    check_rate(
        network.aggregate_tx_bytes_per_sec,
        "network.aggregate_tx_bytes_per_sec",
        out,
    );
    validate_capacity(
        network.aggregate_rx_capacity_bps,
        "network.aggregate_rx_capacity_bps",
        out,
    );
    validate_capacity(
        network.aggregate_tx_capacity_bps,
        "network.aggregate_tx_capacity_bps",
        out,
    );
    if network.interfaces.len() > MAX_NETWORK_INTERFACE_ENTRIES {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::TooManyNetworkInterfaces {
                max_entries: MAX_NETWORK_INTERFACE_ENTRIES,
            },
            "network.interfaces",
        ));
    }
    let mut seen_ids: HashSet<&str> = HashSet::new();
    for (index, interface) in network.interfaces.iter().enumerate() {
        validate_network_interface(index, interface, out);
        if !seen_ids.insert(interface.id.trim()) {
            out.push(ValidationViolationV2::new(
                ViolationKindV2::DuplicateNetworkInterfaceId,
                format!("network.interfaces[{index}].id"),
            ));
        }
    }
}

fn validate_network_interface(
    index: usize,
    interface: &NetworkInterfaceMetrics,
    out: &mut Vec<ValidationViolationV2>,
) {
    if interface.id.trim().is_empty() || interface.id.contains('\0') {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::NetworkInterfaceIdInvalid,
            format!("network.interfaces[{index}].id"),
        ));
    }
    if interface.id.len() > MAX_LIVE_METRIC_ID_BYTES {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::NetworkInterfaceIdTooLong {
                max_bytes: MAX_LIVE_METRIC_ID_BYTES,
            },
            format!("network.interfaces[{index}].id"),
        ));
    }
    if interface.name.trim().is_empty() || interface.name.contains('\0') {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::NetworkInterfaceNameInvalid,
            format!("network.interfaces[{index}].name"),
        ));
    }
    if interface.name.len() > MAX_LIVE_METRIC_NAME_BYTES {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::NetworkInterfaceNameTooLong {
                max_bytes: MAX_LIVE_METRIC_NAME_BYTES,
            },
            format!("network.interfaces[{index}].name"),
        ));
    }
    if interface
        .rx_capacity_bps
        .is_some_and(|bps| bps == 0 || bps > MAX_CAPACITY_BITS_PER_SEC)
    {
        validate_capacity(
            interface.rx_capacity_bps,
            &format!("network.interfaces[{index}].rx_capacity_bps"),
            out,
        );
    }
    if interface
        .tx_capacity_bps
        .is_some_and(|bps| bps == 0 || bps > MAX_CAPACITY_BITS_PER_SEC)
    {
        validate_capacity(
            interface.tx_capacity_bps,
            &format!("network.interfaces[{index}].tx_capacity_bps"),
            out,
        );
    }
    if interface.rx_bytes_per_sec > MAX_RATE_BYTES_PER_SEC {
        check_rate(
            interface.rx_bytes_per_sec,
            &format!("network.interfaces[{index}].rx_bytes_per_sec"),
            out,
        );
    }
    if interface.tx_bytes_per_sec > MAX_RATE_BYTES_PER_SEC {
        check_rate(
            interface.tx_bytes_per_sec,
            &format!("network.interfaces[{index}].tx_bytes_per_sec"),
            out,
        );
    }
    if interface.is_loopback && interface.aggregate_member {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::LoopbackAggregateMember,
            format!("network.interfaces[{index}].aggregate_member"),
        ));
    }
}

fn validate_capacity(capacity: Option<u64>, field: &str, out: &mut Vec<ValidationViolationV2>) {
    match capacity {
        Some(0) => out.push(ValidationViolationV2::new(
            ViolationKindV2::ZeroCapacity,
            field,
        )),
        Some(bps) if bps > MAX_CAPACITY_BITS_PER_SEC => out.push(ValidationViolationV2::new(
            ViolationKindV2::CapacityExceedsMaximum {
                max_bits_per_sec: MAX_CAPACITY_BITS_PER_SEC,
            },
            field,
        )),
        Some(_) | None => {}
    }
}

fn check_rate(rate: u64, field: &str, out: &mut Vec<ValidationViolationV2>) {
    if rate > MAX_RATE_BYTES_PER_SEC {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::RateExceedsMaximum {
                max_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
            },
            field,
        ));
    }
}

fn validate_identity_v2(system: &SystemIdentity, out: &mut Vec<ValidationViolationV2>) {
    let fields = [
        ("system.name", &system.name),
        ("system.hostname", &system.hostname),
        ("system.os_name", &system.os_name),
        ("system.os_version", &system.os_version),
        ("system.kernel_name", &system.kernel_name),
        ("system.kernel_release", &system.kernel_release),
        ("system.architecture", &system.architecture),
    ];
    for (field, value) in fields {
        if value.trim().is_empty() || value.contains('\0') || value.len() > MAX_IDENTITY_FIELD_BYTES
        {
            out.push(ValidationViolationV2::new(
                ViolationKindV2::InvalidIdentityField,
                field,
            ));
        }
    }
}

fn validate_cpu_v2(
    cpu: &crate::v2::CpuMetricsV2,
    cpu_iowait: bool,
    out: &mut Vec<ValidationViolationV2>,
) {
    if cpu.logical_cores == 0 {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::ZeroNotAllowed,
            "cpu.logical_cores",
        ));
    }
    check_percentage_v2(cpu.usage_pct, "cpu.usage_pct", out);
    match cpu.iowait_pct {
        None => {
            if cpu_iowait {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::IowaitCapabilityMismatch,
                    "cpu.iowait_pct",
                ));
            }
        }
        Some(value) => {
            check_percentage_v2(value, "cpu.iowait_pct", out);
            if !cpu_iowait {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::IowaitCapabilityMismatch,
                    "cpu.iowait_pct",
                ));
            }
        }
    }
}

fn validate_load_v2(
    load: Option<&LoadAverage>,
    load_average_capable: bool,
    out: &mut Vec<ValidationViolationV2>,
) {
    match load {
        None => {
            if load_average_capable {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::LoadCapabilityMismatch,
                    "load",
                ));
            }
        }
        Some(l) => {
            check_load_v2(l.one, "load.one", out);
            check_load_v2(l.five, "load.five", out);
            check_load_v2(l.fifteen, "load.fifteen", out);
            if !load_average_capable {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::LoadCapabilityMismatch,
                    "load",
                ));
            }
        }
    }
}

fn check_load_v2(value: f32, field: &str, out: &mut Vec<ValidationViolationV2>) {
    if !value.is_finite() || value < 0.0 {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::LoadValueOutOfRange,
            field,
        ));
    }
}

fn validate_memory_v2(memory: &MemoryMetrics, out: &mut Vec<ValidationViolationV2>) {
    let before = out.len();
    check_percentage_v2(memory.usage_pct, "memory.usage_pct", out);
    let pct_flagged = out.len() > before;
    if memory.used_bytes > memory.total_bytes {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::UsedExceedsTotal,
            "memory.used_bytes",
        ));
    }
    if memory.total_bytes == 0 && (memory.used_bytes > 0 || memory.usage_pct != 0.0) {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::ZeroNotAllowed,
            "memory.total_bytes",
        ));
        if !pct_flagged && memory.usage_pct != 0.0 {
            out.push(ValidationViolationV2::new(
                ViolationKindV2::PercentageOutOfRange,
                "memory.usage_pct",
            ));
        }
    }
}

fn validate_swap_v2(
    swap: Option<&SwapMetrics>,
    swap_capable: bool,
    out: &mut Vec<ValidationViolationV2>,
) {
    match swap {
        None => {
            if swap_capable {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::SwapCapabilityMismatch,
                    "swap",
                ));
            }
        }
        Some(s) => {
            let before = out.len();
            check_percentage_v2(s.usage_pct, "swap.usage_pct", out);
            let pct_flagged = out.len() > before;
            if s.used_bytes > s.total_bytes {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::UsedExceedsTotal,
                    "swap.used_bytes",
                ));
            }
            if s.total_bytes == 0 && (s.used_bytes > 0 || s.usage_pct != 0.0) {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::ZeroNotAllowed,
                    "swap.total_bytes",
                ));
                if !pct_flagged && s.usage_pct != 0.0 {
                    out.push(ValidationViolationV2::new(
                        ViolationKindV2::PercentageOutOfRange,
                        "swap.usage_pct",
                    ));
                }
            }
            if !swap_capable {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::SwapCapabilityMismatch,
                    "swap",
                ));
            }
        }
    }
}

fn validate_commit_v2(
    commit: Option<&CommitMetrics>,
    commit_capable: bool,
    out: &mut Vec<ValidationViolationV2>,
) {
    match commit {
        None => {
            if commit_capable {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::CommitCapabilityMismatch,
                    "commit",
                ));
            }
        }
        Some(c) => {
            let before = out.len();
            check_percentage_v2(c.usage_pct, "commit.usage_pct", out);
            let pct_flagged = out.len() > before;
            if c.used_bytes > c.limit_bytes {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::UsedExceedsTotal,
                    "commit.used_bytes",
                ));
            }
            if c.limit_bytes == 0 && (c.used_bytes > 0 || c.usage_pct != 0.0) {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::ZeroNotAllowed,
                    "commit.limit_bytes",
                ));
                if !pct_flagged && c.usage_pct != 0.0 {
                    out.push(ValidationViolationV2::new(
                        ViolationKindV2::PercentageOutOfRange,
                        "commit.usage_pct",
                    ));
                }
            }
            if !commit_capable {
                out.push(ValidationViolationV2::new(
                    ViolationKindV2::CommitCapabilityMismatch,
                    "commit",
                ));
            }
        }
    }
}

fn check_percentage_v2(value: f32, field: &str, out: &mut Vec<ValidationViolationV2>) {
    if !value.is_finite() {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::PercentageNotFinite,
            field,
        ));
        return;
    }
    if !(0.0..=100.0).contains(&value) {
        out.push(ValidationViolationV2::new(
            ViolationKindV2::PercentageOutOfRange,
            field,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v2::{
        CommitMetrics, CpuMetricsV2, DiskIoMetrics, DiskIoPayload, DriveMetrics,
        MetricCapabilitiesV2, NetworkInterfaceMetrics, NetworkPayload, StatusPayloadV2,
        StatusSnapshotV2, SwapMetrics, MAX_DISK_IO_ENTRIES, MAX_DRIVE_ENTRIES,
        MAX_DRIVE_NAME_BYTES, MAX_LIVE_METRIC_ID_BYTES, MAX_LIVE_METRIC_NAME_BYTES,
        MAX_NETWORK_INTERFACE_ENTRIES, SCHEMA_VERSION_V2,
    };
    use crate::{LoadAverage, MemoryMetrics, SystemIdentity};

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

    fn valid_linux_v2() -> StatusSnapshotV2 {
        StatusSnapshotV2 {
            schema_version: SCHEMA_VERSION_V2,
            observed_at_unix_ms: 1,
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
            memory: MemoryMetrics {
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
        }
    }

    fn valid_payload(drives: Option<Vec<DriveMetrics>>) -> StatusPayloadV2 {
        StatusPayloadV2 {
            snapshot: valid_linux_v2(),
            drives,
            cpu_frequency_hz: None,
            disk_io: None,
            network: None,
        }
    }

    fn valid_disk_io(devices: Vec<DiskIoMetrics>) -> DiskIoPayload {
        DiskIoPayload {
            aggregate_read_bytes_per_sec: 100,
            aggregate_write_bytes_per_sec: 200,
            devices,
        }
    }

    fn disk_device(id: &str, name: &str) -> DiskIoMetrics {
        DiskIoMetrics {
            id: id.into(),
            name: name.into(),
            read_bytes_per_sec: 1,
            write_bytes_per_sec: 2,
            drive_name: None,
        }
    }

    fn valid_network(interfaces: Vec<NetworkInterfaceMetrics>) -> NetworkPayload {
        NetworkPayload {
            aggregate_rx_bytes_per_sec: 100,
            aggregate_tx_bytes_per_sec: 200,
            aggregate_rx_capacity_bps: Some(800),
            aggregate_tx_capacity_bps: Some(1600),
            interfaces,
        }
    }

    fn network_interface(id: &str, name: &str) -> NetworkInterfaceMetrics {
        NetworkInterfaceMetrics {
            id: id.into(),
            name: name.into(),
            rx_bytes_per_sec: 1,
            tx_bytes_per_sec: 2,
            rx_capacity_bps: Some(8),
            tx_capacity_bps: Some(16),
            is_loopback: false,
            aggregate_member: true,
        }
    }

    #[test]
    fn valid_drive_payloads_include_unavailable_empty_and_populated_states() {
        assert!(valid_payload(None).validate().is_ok());
        assert!(valid_payload(Some(Vec::new())).validate().is_ok());
        assert!(valid_payload(Some(vec![DriveMetrics {
            name: "C:\\".into(),
            used_bytes: 1,
            total_bytes: 2,
            available_bytes: None,
        }]))
        .validate()
        .is_ok());
    }

    #[test]
    fn drive_validation_reports_indexed_fields_and_bounds() {
        let payload = valid_payload(Some(vec![DriveMetrics {
            name: String::new(),
            used_bytes: 3,
            total_bytes: 2,
            available_bytes: None,
        }]));
        let err = payload.validate().unwrap_err();
        assert!(err.iter().any(|v| v.field == "drives[0].name"));
        assert!(err.iter().any(|v| v.field == "drives[0].used_bytes"));

        let too_long = valid_payload(Some(vec![DriveMetrics {
            name: "x".repeat(MAX_DRIVE_NAME_BYTES + 1),
            used_bytes: 0,
            total_bytes: 1,
            available_bytes: None,
        }]));
        assert!(too_long
            .validate()
            .unwrap_err()
            .iter()
            .any(|v| v.field == "drives[0].name"));

        let too_many = valid_payload(Some(
            (0..=MAX_DRIVE_ENTRIES)
                .map(|index| DriveMetrics {
                    name: format!("/{index}"),
                    used_bytes: 0,
                    total_bytes: 1,
                    available_bytes: None,
                })
                .collect(),
        ));
        assert!(too_many
            .validate()
            .unwrap_err()
            .iter()
            .any(|v| v.field == "drives"));
    }

    #[test]
    fn drive_boundaries_at_the_exact_limits_are_valid() {
        // Name length exactly at the bound.
        let max_name = valid_payload(Some(vec![DriveMetrics {
            name: "x".repeat(MAX_DRIVE_NAME_BYTES),
            used_bytes: 0,
            total_bytes: 1,
            available_bytes: None,
        }]));
        max_name.validate().expect("512-byte name is valid");

        // Exactly the maximum number of drives.
        let max_entries = valid_payload(Some(
            (0..MAX_DRIVE_ENTRIES)
                .map(|index| DriveMetrics {
                    name: format!("/{index}"),
                    used_bytes: 0,
                    total_bytes: 1,
                    available_bytes: None,
                })
                .collect(),
        ));
        max_entries.validate().expect("32 drives are valid");

        // `available_bytes` exactly equal to `total_bytes`.
        let available_eq_total = valid_payload(Some(vec![DriveMetrics {
            name: "/".into(),
            used_bytes: 0,
            total_bytes: 10,
            available_bytes: Some(10),
        }]));
        available_eq_total
            .validate()
            .expect("available == total is valid");
    }

    #[test]
    fn excess_drives_beyond_the_limit_are_still_individually_validated() {
        // The last entry (index 32, one past the bound) has an empty name and
        // inverted byte counts. Both must surface as indexed violations even
        // though `TooManyDrives` already rejects the payload.
        let mut drives: Vec<DriveMetrics> = (0..MAX_DRIVE_ENTRIES)
            .map(|index| DriveMetrics {
                name: format!("/{index}"),
                used_bytes: 0,
                total_bytes: 1,
                available_bytes: None,
            })
            .collect();
        drives.push(DriveMetrics {
            name: String::new(),
            used_bytes: 5,
            total_bytes: 1,
            available_bytes: None,
        });
        let err = valid_payload(Some(drives)).validate().unwrap_err();
        assert!(err.iter().any(
            |v| v.field == "drives" && matches!(v.kind, ViolationKindV2::TooManyDrives { .. })
        ));
        assert!(err
            .iter()
            .any(|v| v.field == format!("drives[{MAX_DRIVE_ENTRIES}].name")
                && v.kind == ViolationKindV2::EmptyDriveName));
        assert!(err.iter().any(
            |v| v.field == format!("drives[{MAX_DRIVE_ENTRIES}].used_bytes")
                && v.kind == ViolationKindV2::UsedExceedsTotal
        ));
    }

    #[test]
    fn drive_names_accept_unicode_and_windows_roots() {
        let payload = valid_payload(Some(vec![
            DriveMetrics {
                name: "データ /home".into(),
                used_bytes: 1,
                total_bytes: 2,
                available_bytes: None,
            },
            DriveMetrics {
                name: "C:\\".into(),
                used_bytes: 1,
                total_bytes: 2,
                available_bytes: None,
            },
        ]));
        payload.validate().unwrap();
    }

    #[test]
    fn explicit_availability_is_optional_and_bounded_independently() {
        let mut payload = valid_payload(Some(vec![DriveMetrics {
            name: "/".into(),
            used_bytes: 8,
            total_bytes: 10,
            available_bytes: Some(1),
        }]));
        payload.validate().unwrap();
        payload.drives.as_mut().unwrap()[0].available_bytes = Some(11);
        let error = payload.validate().unwrap_err();
        assert!(error.iter().any(|violation| {
            violation.kind == ViolationKindV2::AvailableExceedsTotal
                && violation.field == "drives[0].available_bytes"
        }));
    }

    #[test]
    fn live_metric_bounds_and_duplicate_ids_are_validated() {
        let mut payload = valid_payload(None);
        payload.cpu_frequency_hz = Some(0);
        payload.disk_io = Some(valid_disk_io(vec![
            disk_device("same", "disk"),
            disk_device("same", "disk-2"),
        ]));
        payload.network = Some(valid_network(vec![
            network_interface("same", "eth0"),
            network_interface("same", "eth1"),
        ]));
        let error = payload.validate().unwrap_err();
        assert!(error
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::CpuFrequencyZero));
        assert!(error
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::DuplicateDiskIoId));
        assert!(error
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::DuplicateNetworkInterfaceId));
    }

    #[test]
    fn live_metric_ids_and_names_are_bounded_and_nul_free() {
        let mut payload = valid_payload(None);
        payload.disk_io = Some(valid_disk_io(vec![DiskIoMetrics {
            id: "x".repeat(MAX_LIVE_METRIC_ID_BYTES + 1),
            name: format!("bad\0{}", "x".repeat(MAX_LIVE_METRIC_NAME_BYTES)),
            read_bytes_per_sec: 0,
            write_bytes_per_sec: 0,
            drive_name: Some("x".repeat(MAX_LIVE_METRIC_NAME_BYTES + 1)),
        }]));
        payload.network = Some(valid_network(vec![NetworkInterfaceMetrics {
            id: String::new(),
            name: "x".repeat(MAX_LIVE_METRIC_NAME_BYTES + 1),
            rx_bytes_per_sec: 0,
            tx_bytes_per_sec: 0,
            rx_capacity_bps: None,
            tx_capacity_bps: None,
            is_loopback: false,
            aggregate_member: false,
        }]));
        let error = payload.validate().unwrap_err();
        assert!(error.iter().any(|violation| violation.kind
            == ViolationKindV2::DiskIoIdTooLong {
                max_bytes: MAX_LIVE_METRIC_ID_BYTES
            }));
        assert!(error
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::DiskIoNameInvalid));
        assert!(error
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::NetworkInterfaceIdInvalid));
        assert!(error.iter().any(|violation| violation.kind
            == ViolationKindV2::NetworkInterfaceNameTooLong {
                max_bytes: MAX_LIVE_METRIC_NAME_BYTES
            }));
    }

    #[test]
    fn network_capacity_zero_and_loopback_membership_are_rejected() {
        let mut payload = valid_payload(None);
        payload.network = Some(NetworkPayload {
            aggregate_rx_bytes_per_sec: 0,
            aggregate_tx_bytes_per_sec: 0,
            aggregate_rx_capacity_bps: Some(0),
            aggregate_tx_capacity_bps: None,
            interfaces: vec![NetworkInterfaceMetrics {
                is_loopback: true,
                aggregate_member: true,
                ..network_interface("lo", "lo")
            }],
        });
        let error = payload.validate().unwrap_err();
        assert!(error
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::ZeroCapacity));
        assert!(error
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::LoopbackAggregateMember));
    }

    #[test]
    fn absurd_aggregate_throughput_is_rejected() {
        use crate::v2::MAX_RATE_BYTES_PER_SEC;
        // At the bound: valid.
        let mut payload = valid_payload(None);
        payload.disk_io = Some(DiskIoPayload {
            aggregate_read_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
            aggregate_write_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
            devices: Vec::new(),
        });
        payload.network = Some(NetworkPayload {
            aggregate_rx_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
            aggregate_tx_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
            aggregate_rx_capacity_bps: None,
            aggregate_tx_capacity_bps: None,
            interfaces: Vec::new(),
        });
        payload.validate().expect("rates at the bound validate");

        // Above the bound: rejected loudly, not clamped.
        let mut payload = valid_payload(None);
        payload.disk_io = Some(DiskIoPayload {
            aggregate_read_bytes_per_sec: MAX_RATE_BYTES_PER_SEC + 1,
            aggregate_write_bytes_per_sec: u64::MAX,
            devices: Vec::new(),
        });
        payload.network = Some(NetworkPayload {
            aggregate_rx_bytes_per_sec: u64::MAX,
            aggregate_tx_bytes_per_sec: MAX_RATE_BYTES_PER_SEC + 1,
            aggregate_rx_capacity_bps: None,
            aggregate_tx_capacity_bps: None,
            interfaces: Vec::new(),
        });
        let error = payload.validate().unwrap_err();
        for field in [
            "disk_io.aggregate_read_bytes_per_sec",
            "disk_io.aggregate_write_bytes_per_sec",
            "network.aggregate_rx_bytes_per_sec",
            "network.aggregate_tx_bytes_per_sec",
        ] {
            assert!(
                error.iter().any(|violation| violation.field == field
                    && matches!(violation.kind, ViolationKindV2::RateExceedsMaximum { .. })),
                "missing RateExceedsMaximum for {field}"
            );
        }
    }

    #[test]
    fn absurd_per_device_throughput_is_rejected() {
        use crate::v2::MAX_RATE_BYTES_PER_SEC;
        let mut payload = valid_payload(None);
        payload.disk_io = Some(valid_disk_io(vec![DiskIoMetrics {
            id: "sda".into(),
            name: "sda".into(),
            read_bytes_per_sec: MAX_RATE_BYTES_PER_SEC + 1,
            write_bytes_per_sec: u64::MAX,
            drive_name: None,
        }]));
        payload.network = Some(valid_network(vec![NetworkInterfaceMetrics {
            id: "eth0".into(),
            name: "eth0".into(),
            rx_bytes_per_sec: u64::MAX,
            tx_bytes_per_sec: MAX_RATE_BYTES_PER_SEC + 1,
            rx_capacity_bps: None,
            tx_capacity_bps: None,
            is_loopback: false,
            aggregate_member: false,
        }]));
        let error = payload.validate().unwrap_err();
        for field in [
            "disk_io.devices[0].read_bytes_per_sec",
            "disk_io.devices[0].write_bytes_per_sec",
            "network.interfaces[0].rx_bytes_per_sec",
            "network.interfaces[0].tx_bytes_per_sec",
        ] {
            assert!(
                error.iter().any(|violation| violation.field == field
                    && matches!(violation.kind, ViolationKindV2::RateExceedsMaximum { .. })),
                "missing RateExceedsMaximum for {field}"
            );
        }
    }

    #[test]
    fn duplicate_drive_names_are_rejected() {
        let payload = valid_payload(Some(vec![
            DriveMetrics {
                name: "/".into(),
                used_bytes: 1,
                total_bytes: 2,
                available_bytes: None,
            },
            DriveMetrics {
                name: "/".into(),
                used_bytes: 1,
                total_bytes: 2,
                available_bytes: None,
            },
        ]));
        let error = payload.validate().unwrap_err();
        assert!(error
            .iter()
            .any(|violation| violation.field == "drives[1].name"
                && violation.kind == ViolationKindV2::DuplicateDriveName));
    }

    #[test]
    fn drive_names_and_associations_are_exact_not_trimmed() {
        // The renderer associates disk I/O with a drive by exact string
        // equality; the validator must not accept a trimmed match the
        // renderer would miss, nor reject two exact distinct names.
        let drives = vec![
            DriveMetrics {
                name: "/".into(),
                used_bytes: 1,
                total_bytes: 2,
                available_bytes: None,
            },
            DriveMetrics {
                name: " /".into(),
                used_bytes: 1,
                total_bytes: 2,
                available_bytes: None,
            },
        ];
        let payload = valid_payload(Some(drives.clone()));
        payload.validate().expect("exact distinct names validate");

        let mut payload = valid_payload(Some(drives));
        payload.disk_io = Some(valid_disk_io(vec![DiskIoMetrics {
            id: "sda".into(),
            name: "sda".into(),
            read_bytes_per_sec: 1,
            write_bytes_per_sec: 2,
            // Only the first drive ("/") matches exactly; trimming would
            // have accepted " /" as the same drive.
            drive_name: Some(" /".into()),
        }]));
        payload
            .validate()
            .expect("exact association with the spaced drive validates");

        let mut payload = valid_payload(Some(vec![DriveMetrics {
            name: " /".into(),
            used_bytes: 1,
            total_bytes: 2,
            available_bytes: None,
        }]));
        payload.disk_io = Some(valid_disk_io(vec![DiskIoMetrics {
            id: "sda".into(),
            name: "sda".into(),
            read_bytes_per_sec: 1,
            write_bytes_per_sec: 2,
            drive_name: Some("/".into()),
        }]));
        let error = payload.validate().unwrap_err();
        assert!(error.iter().any(
            |violation| violation.field == "disk_io.devices[0].drive_name"
                && violation.kind == ViolationKindV2::UnknownDriveAssociation
        ));
    }

    #[test]
    fn dangling_drive_association_is_rejected() {
        let mut payload = valid_payload(Some(vec![DriveMetrics {
            name: "/".into(),
            used_bytes: 1,
            total_bytes: 2,
            available_bytes: None,
        }]));
        payload.disk_io = Some(valid_disk_io(vec![DiskIoMetrics {
            id: "sda".into(),
            name: "sda".into(),
            read_bytes_per_sec: 1,
            write_bytes_per_sec: 2,
            drive_name: Some("/missing".into()),
        }]));
        let error = payload.validate().unwrap_err();
        assert!(error.iter().any(
            |violation| violation.field == "disk_io.devices[0].drive_name"
                && violation.kind == ViolationKindV2::UnknownDriveAssociation
        ));
        // Matching association passes.
        let mut ok = valid_payload(Some(vec![DriveMetrics {
            name: "/".into(),
            used_bytes: 1,
            total_bytes: 2,
            available_bytes: None,
        }]));
        ok.disk_io = Some(valid_disk_io(vec![DiskIoMetrics {
            id: "sda".into(),
            name: "sda".into(),
            read_bytes_per_sec: 1,
            write_bytes_per_sec: 2,
            drive_name: Some("/".into()),
        }]));
        ok.validate().expect("matching drive association validates");
    }

    #[test]
    fn live_metric_entry_boundaries_are_inclusive() {
        let mut payload = valid_payload(None);
        payload.disk_io = Some(valid_disk_io(
            (0..MAX_DISK_IO_ENTRIES)
                .map(|index| disk_device(&format!("disk-{index}"), "disk"))
                .collect(),
        ));
        payload.network = Some(valid_network(
            (0..MAX_NETWORK_INTERFACE_ENTRIES)
                .map(|index| network_interface(&format!("if-{index}"), "if"))
                .collect(),
        ));
        payload
            .validate()
            .expect("maximum live metric lists validate");

        payload
            .disk_io
            .as_mut()
            .unwrap()
            .devices
            .push(disk_device("disk-over", "disk"));
        payload
            .network
            .as_mut()
            .unwrap()
            .interfaces
            .push(network_interface("if-over", "if"));
        let error = payload.validate().unwrap_err();
        assert!(error.iter().any(|violation| matches!(
            violation.kind,
            ViolationKindV2::TooManyDiskIoDevices { .. }
        )));
        assert!(error.iter().any(|violation| matches!(
            violation.kind,
            ViolationKindV2::TooManyNetworkInterfaces { .. }
        )));
    }

    #[test]
    fn valid_linux_v2_passes() {
        let snap = valid_linux_v2();
        validate_v2(&snap).expect("linux v2 validates");
    }

    #[test]
    fn valid_windows_v2_passes() {
        let snap = StatusSnapshotV2 {
            schema_version: SCHEMA_VERSION_V2,
            observed_at_unix_ms: 1,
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
            memory: MemoryMetrics {
                used_bytes: 2_000_000_000,
                total_bytes: 8_000_000_000,
                usage_pct: 25.0,
            },
            swap: None,
            commit: Some(crate::v2::CommitMetrics {
                used_bytes: 3_000_000_000,
                limit_bytes: 8_000_000_000,
                usage_pct: 37.5,
            }),
        };
        validate_v2(&snap).expect("windows v2 validates");
    }

    #[test]
    fn valid_macos_v2_passes() {
        let snap = StatusSnapshotV2 {
            schema_version: SCHEMA_VERSION_V2,
            observed_at_unix_ms: 1,
            sample_interval_ms: 1000,
            capabilities: MetricCapabilitiesV2 {
                cpu_iowait: false,
                load_average: true,
                swap: false,
                memory_commit: false,
            },
            system: v2_identity(),
            cpu: CpuMetricsV2 {
                logical_cores: 8,
                usage_pct: 18.7,
                iowait_pct: None,
            },
            load: Some(LoadAverage {
                one: 2.10,
                five: 1.85,
                fifteen: 1.40,
            }),
            memory: MemoryMetrics {
                used_bytes: 9_000_000_000,
                total_bytes: 16_000_000_000,
                usage_pct: 56.25,
            },
            swap: None,
            commit: None,
        };
        validate_v2(&snap).expect("macos v2 validates");
    }

    #[test]
    fn rejects_wrong_schema_version() {
        let mut snap = valid_linux_v2();
        snap.schema_version = 1;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| matches!(
            v.kind,
            ViolationKindV2::UnsupportedSchemaVersion { found: 1 }
        )));
    }

    #[test]
    fn rejects_zero_observed_at() {
        let mut snap = valid_linux_v2();
        snap.observed_at_unix_ms = 0;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "observed_at_unix_ms"));
    }

    #[test]
    fn rejects_zero_sample_interval() {
        let mut snap = valid_linux_v2();
        snap.sample_interval_ms = 0;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "sample_interval_ms"));
    }

    #[test]
    fn rejects_sample_interval_above_protocol_limit() {
        let mut snap = valid_linux_v2();
        snap.sample_interval_ms = MAX_SAMPLE_INTERVAL_MS + 1;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "sample_interval_ms"
                && matches!(
                    violation.kind,
                    ViolationKindV2::SampleIntervalOutOfRange { .. }
                )
        }));
    }

    #[test]
    fn rejects_invalid_load_value_with_load_specific_violation() {
        let mut snap = valid_linux_v2();
        snap.load.as_mut().unwrap().one = -1.0;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "load.one" && violation.kind == ViolationKindV2::LoadValueOutOfRange
        }));
    }

    #[test]
    fn rejects_nonzero_memory_usage_with_zero_total() {
        let mut snap = valid_linux_v2();
        snap.memory.total_bytes = 0;
        snap.memory.usage_pct = 1.0;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "memory.total_bytes"
                && violation.kind == ViolationKindV2::ZeroNotAllowed
        }));
        assert!(err.iter().any(|violation| {
            violation.field == "memory.usage_pct"
                && violation.kind == ViolationKindV2::PercentageOutOfRange
        }));
    }

    #[test]
    fn rejects_zero_commit_limit_and_nonzero_usage() {
        let snap = StatusSnapshotV2 {
            capabilities: MetricCapabilitiesV2 {
                memory_commit: true,
                ..valid_linux_v2().capabilities
            },
            commit: Some(crate::v2::CommitMetrics {
                used_bytes: 0,
                limit_bytes: 0,
                usage_pct: 1.0,
            }),
            ..valid_linux_v2()
        };
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "commit.limit_bytes"
                && violation.kind == ViolationKindV2::ZeroNotAllowed
        }));
        assert!(err.iter().any(|violation| {
            violation.field == "commit.usage_pct"
                && violation.kind == ViolationKindV2::PercentageOutOfRange
        }));
    }

    #[test]
    fn zero_total_fields_do_not_duplicate_percentage_violations() {
        for swap_capable in [true, false] {
            let mut snap = valid_linux_v2();
            snap.capabilities.swap = swap_capable;
            snap.memory.total_bytes = 0;
            snap.memory.usage_pct = 150.0;
            if let Some(swap) = snap.swap.as_mut() {
                swap.total_bytes = 0;
                swap.usage_pct = 150.0;
            }
            let err = validate_v2(&snap).unwrap_err();
            for field in ["memory.usage_pct", "swap.usage_pct"] {
                let count = err
                    .iter()
                    .filter(|v| v.field == field && v.kind == ViolationKindV2::PercentageOutOfRange)
                    .count();
                assert_eq!(count, 1, "duplicate PercentageOutOfRange for {field}");
            }
        }
    }

    #[test]
    fn zero_commit_limit_does_not_duplicate_percentage_violation() {
        for commit_capable in [true, false] {
            let snap = StatusSnapshotV2 {
                capabilities: MetricCapabilitiesV2 {
                    memory_commit: commit_capable,
                    ..valid_linux_v2().capabilities
                },
                commit: Some(crate::v2::CommitMetrics {
                    used_bytes: 0,
                    limit_bytes: 0,
                    usage_pct: 150.0,
                }),
                ..valid_linux_v2()
            };
            let err = validate_v2(&snap).unwrap_err();
            let count = err
                .iter()
                .filter(|v| {
                    v.field == "commit.usage_pct" && v.kind == ViolationKindV2::PercentageOutOfRange
                })
                .count();
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn rejects_zero_logical_cores() {
        let mut snap = valid_linux_v2();
        snap.cpu.logical_cores = 0;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "cpu.logical_cores"));
    }

    #[test]
    fn rejects_whitespace_only_identity_fields() {
        let mut snap = valid_linux_v2();
        snap.system.name = "   ".into();
        snap.system.hostname = "\t\n".into();
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "system.name"));
        assert!(err.iter().any(|v| v.field == "system.hostname"));
    }

    #[test]
    fn rejects_nan_cpu_usage() {
        let mut snap = valid_linux_v2();
        snap.cpu.usage_pct = f32::NAN;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "cpu.usage_pct"));
    }

    #[test]
    fn zero_total_with_nonzero_used_reports_zero_not_allowed() {
        let mut snap = valid_linux_v2();
        snap.memory.total_bytes = 0;
        snap.memory.used_bytes = 5;
        snap.memory.usage_pct = 0.0;
        if let Some(swap) = snap.swap.as_mut() {
            swap.total_bytes = 0;
            swap.used_bytes = 5;
            swap.usage_pct = 0.0;
        }
        let err = validate_v2(&snap).unwrap_err();
        for field in ["memory.total_bytes", "swap.total_bytes"] {
            assert!(
                err.iter()
                    .any(|v| v.field == field && v.kind == ViolationKindV2::ZeroNotAllowed),
                "missing ZeroNotAllowed for {field}"
            );
        }
    }

    #[test]
    fn zero_commit_limit_with_nonzero_used_reports_zero_not_allowed() {
        let snap = StatusSnapshotV2 {
            capabilities: MetricCapabilitiesV2 {
                memory_commit: true,
                ..valid_linux_v2().capabilities
            },
            commit: Some(CommitMetrics {
                used_bytes: 5,
                limit_bytes: 0,
                usage_pct: 0.0,
            }),
            ..valid_linux_v2()
        };
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| v.field == "commit.limit_bytes" && v.kind == ViolationKindV2::ZeroNotAllowed));
    }

    #[test]
    fn rejects_iowait_none_when_capability_true() {
        let mut snap = valid_linux_v2();
        snap.cpu.iowait_pct = None;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::IowaitCapabilityMismatch)));
    }

    #[test]
    fn rejects_iowait_some_when_capability_false() {
        let mut snap = valid_linux_v2();
        snap.capabilities.cpu_iowait = false;
        snap.cpu.iowait_pct = Some(f32::NAN);
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::IowaitCapabilityMismatch)));
        assert!(err.iter().any(|v| {
            v.field == "cpu.iowait_pct" && v.kind == ViolationKindV2::PercentageNotFinite
        }));
    }

    #[test]
    fn rejects_load_none_when_capability_true() {
        let mut snap = valid_linux_v2();
        snap.load = None;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::LoadCapabilityMismatch)));
    }

    #[test]
    fn rejects_load_some_when_capability_false() {
        let mut snap = valid_linux_v2();
        snap.capabilities.load_average = false;
        snap.load.as_mut().unwrap().one = f32::NAN;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::LoadCapabilityMismatch)));
        assert!(err
            .iter()
            .any(|v| v.field == "load.one" && v.kind == ViolationKindV2::LoadValueOutOfRange));
    }

    #[test]
    fn rejects_swap_none_when_capability_true() {
        let mut snap = valid_linux_v2();
        snap.swap = None;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::SwapCapabilityMismatch)));
    }

    #[test]
    fn rejects_swap_some_when_capability_false() {
        let mut snap = valid_linux_v2();
        snap.capabilities.swap = false;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::SwapCapabilityMismatch)));
    }

    #[test]
    fn accepts_zero_commit_metrics_when_capable() {
        // The Windows collector treats a zero commit limit as a legitimate
        // runtime state and reports all-zero commit metrics for it.
        let snap = StatusSnapshotV2 {
            capabilities: MetricCapabilitiesV2 {
                memory_commit: true,
                ..valid_linux_v2().capabilities
            },
            commit: Some(CommitMetrics {
                used_bytes: 0,
                limit_bytes: 0,
                usage_pct: 0.0,
            }),
            ..valid_linux_v2()
        };
        assert!(validate_v2(&snap).is_ok());
    }

    #[test]
    fn rejects_commit_zero_limit_with_nonzero_percentage() {
        let snap = StatusSnapshotV2 {
            capabilities: MetricCapabilitiesV2 {
                memory_commit: true,
                ..valid_linux_v2().capabilities
            },
            commit: Some(CommitMetrics {
                used_bytes: 0,
                limit_bytes: 0,
                usage_pct: 25.0,
            }),
            ..valid_linux_v2()
        };
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| v.field == "commit.limit_bytes" && v.kind == ViolationKindV2::ZeroNotAllowed));
        assert!(err
            .iter()
            .any(|v| v.field == "commit.usage_pct"
                && v.kind == ViolationKindV2::PercentageOutOfRange));
    }

    #[test]
    fn capability_mismatch_with_consistent_zeros_reports_only_the_mismatch() {
        let mut snap = valid_linux_v2();
        snap.capabilities.swap = false;
        snap.swap = Some(SwapMetrics {
            used_bytes: 0,
            total_bytes: 0,
            usage_pct: 0.0,
        });
        let err = validate_v2(&snap).unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].kind, ViolationKindV2::SwapCapabilityMismatch);

        let snap = StatusSnapshotV2 {
            capabilities: MetricCapabilitiesV2 {
                memory_commit: false,
                ..valid_linux_v2().capabilities
            },
            commit: Some(CommitMetrics {
                used_bytes: 0,
                limit_bytes: 0,
                usage_pct: 0.0,
            }),
            ..valid_linux_v2()
        };
        let err = validate_v2(&snap).unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].kind, ViolationKindV2::CommitCapabilityMismatch);
    }

    #[test]
    fn rejects_identity_fields_that_are_empty_or_nul_padded() {
        let mut snap = valid_linux_v2();
        snap.system.name = String::new();
        snap.system.hostname = "host\0".into();
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| v.field == "system.name" && v.kind == ViolationKindV2::InvalidIdentityField));
        assert!(err.iter().any(
            |v| v.field == "system.hostname" && v.kind == ViolationKindV2::InvalidIdentityField
        ));
    }

    #[test]
    fn rejects_identity_fields_that_are_too_long() {
        let mut snap = valid_linux_v2();
        snap.system.hostname = "x".repeat(MAX_IDENTITY_FIELD_BYTES + 1);
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| {
            v.field == "system.hostname" && v.kind == ViolationKindV2::InvalidIdentityField
        }));
    }

    #[test]
    fn rejects_commit_none_when_capability_true() {
        let mut snap = StatusSnapshotV2 {
            capabilities: MetricCapabilitiesV2 {
                memory_commit: true,
                ..valid_linux_v2().capabilities
            },
            ..valid_linux_v2()
        };
        snap.commit = None;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::CommitCapabilityMismatch)));
    }

    #[test]
    fn rejects_commit_some_when_capability_false() {
        let mut snap = valid_linux_v2();
        snap.commit = Some(crate::v2::CommitMetrics {
            used_bytes: 1_000_000_000,
            limit_bytes: 4_000_000_000,
            usage_pct: 25.0,
        });
        let err = validate_v2(&snap).unwrap_err();
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::CommitCapabilityMismatch)));
    }

    #[test]
    fn rejects_used_exceeds_limit_in_commit() {
        let snap = StatusSnapshotV2 {
            capabilities: MetricCapabilitiesV2 {
                memory_commit: true,
                ..valid_linux_v2().capabilities
            },
            commit: Some(crate::v2::CommitMetrics {
                used_bytes: 9_000_000_000,
                limit_bytes: 4_000_000_000,
                usage_pct: 25.0,
            }),
            ..valid_linux_v2()
        };
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "commit.used_bytes"));
    }

    #[test]
    fn rejects_used_exceeds_total_in_swap() {
        let mut snap = valid_linux_v2();
        snap.swap = Some(SwapMetrics {
            used_bytes: 5_000_000_000,
            total_bytes: 4_000_000_000,
            usage_pct: 25.0,
        });
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "swap.used_bytes"));
    }

    #[test]
    fn rejects_used_exceeds_total_in_memory() {
        let mut snap = valid_linux_v2();
        snap.memory.used_bytes = 20_000_000_000;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "memory.used_bytes"));
    }

    #[test]
    fn rejects_percentage_over_100() {
        let mut snap = valid_linux_v2();
        snap.cpu.usage_pct = 101.0;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "cpu.usage_pct"));
    }

    #[test]
    fn rejects_infinite_percentage() {
        let mut snap = valid_linux_v2();
        snap.cpu.usage_pct = f32::INFINITY;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "cpu.usage_pct"));
    }

    #[test]
    fn multiple_violations_all_reported() {
        let mut snap = valid_linux_v2();
        snap.schema_version = 99;
        snap.observed_at_unix_ms = 0;
        snap.cpu.logical_cores = 0;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.len() >= 3);
    }

    #[test]
    fn zero_total_drive_is_valid_only_when_completely_empty() {
        // An all-zero drive is a legitimate empty or placeholder volume,
        // matching memory/swap/commit. Only a zero total that also claims
        // content is rejected.
        valid_payload(Some(vec![DriveMetrics {
            name: "/".into(),
            used_bytes: 0,
            total_bytes: 0,
            available_bytes: None,
        }]))
        .validate()
        .expect("all-zero drive is valid");

        for (used, available) in [(1, None), (0, Some(1))] {
            let payload = valid_payload(Some(vec![DriveMetrics {
                name: "/".into(),
                used_bytes: used,
                total_bytes: 0,
                available_bytes: available,
            }]));
            let err = payload.validate().unwrap_err();
            assert!(err.iter().any(|violation| {
                violation.field == "drives[0].total_bytes"
                    && violation.kind == ViolationKindV2::ZeroNotAllowed
            }));
        }
    }

    #[test]
    fn blank_and_nul_padded_drive_names_are_rejected() {
        for name in ["   ", "\t", "C:\\\0"] {
            let payload = valid_payload(Some(vec![DriveMetrics {
                name: name.into(),
                used_bytes: 0,
                total_bytes: 1,
                available_bytes: None,
            }]));
            let err = payload.validate().unwrap_err();
            assert!(
                err.iter()
                    .any(|violation| violation.field == "drives[0].name"
                        && violation.kind == ViolationKindV2::EmptyDriveName),
                "expected EmptyDriveName for {name:?}"
            );
        }
    }

    #[test]
    fn blank_live_metric_identities_are_rejected() {
        let mut payload = valid_payload(None);
        payload.disk_io = Some(valid_disk_io(vec![DiskIoMetrics {
            id: "   ".into(),
            name: "   ".into(),
            read_bytes_per_sec: 0,
            write_bytes_per_sec: 0,
            drive_name: Some("   ".into()),
        }]));
        payload.network = Some(valid_network(vec![NetworkInterfaceMetrics {
            id: "   ".into(),
            name: "   ".into(),
            rx_bytes_per_sec: 0,
            tx_bytes_per_sec: 0,
            rx_capacity_bps: None,
            tx_capacity_bps: None,
            is_loopback: false,
            aggregate_member: false,
        }]));
        let err = payload.validate().unwrap_err();
        assert!(err
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::DiskIoIdInvalid));
        assert!(err
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::DiskIoNameInvalid));
        assert!(err
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::NetworkInterfaceIdInvalid));
        assert!(err
            .iter()
            .any(|violation| violation.kind == ViolationKindV2::NetworkInterfaceNameInvalid));
    }

    #[test]
    fn empty_drive_list_makes_every_association_dangling() {
        // `drives: Some([])` is "enumerated, nothing eligible", so any
        // `drive_name` is a dangling reference. Only `drives: None`
        // (unavailable/legacy) may carry an unverifiable association.
        let mut payload = valid_payload(Some(Vec::new()));
        payload.disk_io = Some(valid_disk_io(vec![DiskIoMetrics {
            id: "sda".into(),
            name: "sda".into(),
            read_bytes_per_sec: 1,
            write_bytes_per_sec: 2,
            drive_name: Some("/".into()),
        }]));
        let err = payload.validate().unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "disk_io.devices[0].drive_name"
                && violation.kind == ViolationKindV2::UnknownDriveAssociation
        }));

        let mut legacy = valid_payload(None);
        legacy.disk_io = payload.disk_io;
        legacy
            .validate()
            .expect("absent drive list cannot be checked for associations");
    }

    #[test]
    fn capacity_and_cpu_frequency_are_upper_bounded() {
        use crate::v2::{MAX_CAPACITY_BITS_PER_SEC, MAX_CPU_FREQUENCY_HZ};

        let mut payload = valid_payload(None);
        payload.cpu_frequency_hz = Some(MAX_CPU_FREQUENCY_HZ);
        payload.network = Some(NetworkPayload {
            aggregate_rx_bytes_per_sec: 0,
            aggregate_tx_bytes_per_sec: 0,
            aggregate_rx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC),
            aggregate_tx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC),
            interfaces: vec![NetworkInterfaceMetrics {
                rx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC),
                tx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC),
                ..network_interface("eth0", "eth0")
            }],
        });
        payload
            .validate()
            .expect("values at the upper bound validate");

        let mut payload = valid_payload(None);
        payload.cpu_frequency_hz = Some(u64::MAX);
        payload.network = Some(NetworkPayload {
            aggregate_rx_bytes_per_sec: 0,
            aggregate_tx_bytes_per_sec: 0,
            aggregate_rx_capacity_bps: Some(u64::MAX),
            aggregate_tx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC + 1),
            interfaces: vec![NetworkInterfaceMetrics {
                rx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC + 1),
                ..network_interface("eth0", "eth0")
            }],
        });
        let err = payload.validate().unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "cpu_frequency_hz"
                && matches!(
                    violation.kind,
                    ViolationKindV2::CpuFrequencyExceedsMaximum { .. }
                )
        }));
        for field in [
            "network.aggregate_rx_capacity_bps",
            "network.aggregate_tx_capacity_bps",
            "network.interfaces[0].rx_capacity_bps",
        ] {
            assert!(
                err.iter().any(|violation| violation.field == field
                    && matches!(
                        violation.kind,
                        ViolationKindV2::CapacityExceedsMaximum { .. }
                    )),
                "missing CapacityExceedsMaximum for {field}"
            );
        }
    }

    #[test]
    fn oversized_collections_stay_linear() {
        // Duplicate detection must not be quadratic: an attacker-sized list
        // is still validated (per-entry diagnostics survive the collection
        // bound) without an O(n^2) scan. A generous wall-clock budget keeps
        // the test honest without making it flaky.
        let count = 200_000;
        let mut drives: Vec<DriveMetrics> = (0..count)
            .map(|index| DriveMetrics {
                name: format!("/{index}"),
                used_bytes: 0,
                total_bytes: 1,
                available_bytes: None,
            })
            .collect();
        drives.push(DriveMetrics {
            name: "/0".into(),
            used_bytes: 0,
            total_bytes: 1,
            available_bytes: None,
        });
        let started = std::time::Instant::now();
        let err = valid_payload(Some(drives)).validate().unwrap_err();
        assert!(err.iter().any(
            |v| v.field == "drives" && matches!(v.kind, ViolationKindV2::TooManyDrives { .. })
        ));
        assert!(err
            .iter()
            .any(|v| v.field == format!("drives[{count}].name")
                && v.kind == ViolationKindV2::DuplicateDriveName));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "validation of {count} drives took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn rejects_negative_memory_swap_and_commit_percentages() {
        let mut snap = valid_linux_v2();
        snap.memory.usage_pct = -0.1;
        snap.swap.as_mut().unwrap().usage_pct = -0.1;
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "memory.usage_pct"
                && violation.kind == ViolationKindV2::PercentageOutOfRange
        }));
        assert!(err.iter().any(|violation| {
            violation.field == "swap.usage_pct"
                && violation.kind == ViolationKindV2::PercentageOutOfRange
        }));

        let snap = StatusSnapshotV2 {
            capabilities: MetricCapabilitiesV2 {
                memory_commit: true,
                ..valid_linux_v2().capabilities
            },
            commit: Some(CommitMetrics {
                used_bytes: 0,
                limit_bytes: 4_000_000_000,
                usage_pct: -0.1,
            }),
            ..valid_linux_v2()
        };
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "commit.usage_pct"
                && violation.kind == ViolationKindV2::PercentageOutOfRange
        }));
    }

    #[test]
    fn rejects_negative_iowait() {
        let mut snap = valid_linux_v2();
        snap.cpu.iowait_pct = Some(-0.5);
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|v| v.field == "cpu.iowait_pct"));

        snap.capabilities.cpu_iowait = false;
        snap.cpu.iowait_pct = Some(-0.5);
        let err = validate_v2(&snap).unwrap_err();
        assert!(err.iter().any(|violation| {
            violation.field == "cpu.iowait_pct"
                && violation.kind == ViolationKindV2::PercentageOutOfRange
        }));
        assert!(err
            .iter()
            .any(|v| matches!(v.kind, ViolationKindV2::IowaitCapabilityMismatch)));
    }
}
