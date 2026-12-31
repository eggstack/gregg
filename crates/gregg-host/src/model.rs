//! Protocol-neutral host telemetry model.
//!
//! These types mirror the fields Gregg collects today without importing
//! `gregg-protocol`. Unsupported metrics are `None`, never fabricated zeros
//! (the Windows zeroed load/swap v1 convention lives in the `greggd`
//! adapter, not here).

/// Stable host identity collected once per process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostIdentity {
    /// User-facing display name (configured name or hostname).
    pub name: String,
    /// Native hostname.
    pub hostname: String,
    /// Operating system name.
    pub os_name: String,
    /// Operating system version.
    pub os_version: String,
    /// Kernel name.
    pub kernel_name: String,
    /// Kernel release.
    pub kernel_release: String,
    /// Machine architecture.
    pub architecture: String,
}

/// One/five/fifteen-minute load averages.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadAverage {
    /// One-minute average.
    pub one: f32,
    /// Five-minute average.
    pub five: f32,
    /// Fifteen-minute average.
    pub fifteen: f32,
}

/// Physical memory utilization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryMetrics {
    /// Used bytes.
    pub used_bytes: u64,
    /// Total bytes.
    pub total_bytes: u64,
    /// Usage percentage in `0.0..=100.0`.
    pub usage_pct: f32,
}

/// Swap utilization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwapMetrics {
    /// Used bytes.
    pub used_bytes: u64,
    /// Total bytes.
    pub total_bytes: u64,
    /// Usage percentage in `0.0..=100.0`.
    pub usage_pct: f32,
}

/// Windows commit charge (Windows-specific; other platforms use `None`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CommitMetrics {
    /// Committed bytes.
    pub used_bytes: u64,
    /// Commit limit bytes.
    pub limit_bytes: u64,
    /// Usage percentage in `0.0..=100.0`.
    pub usage_pct: f32,
}

/// Capacity for one operator-visible mounted filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveMetrics {
    /// Display name supplied by the platform collector.
    pub name: String,
    /// Bytes currently used (`total - total_free`).
    pub used_bytes: u64,
    /// Total capacity in bytes.
    pub total_bytes: u64,
    /// Caller-available bytes, when known.
    pub available_bytes: Option<u64>,
}

/// Disk throughput for one stable device identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskIoMetrics {
    /// Stable identity used for baseline handling.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Read throughput in bytes per second.
    pub read_bytes_per_sec: u64,
    /// Write throughput in bytes per second.
    pub write_bytes_per_sec: u64,
    /// Optional association with an existing drive name.
    pub drive_name: Option<String>,
}

/// Aggregate and per-device disk throughput.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskIoPayload {
    /// De-duplicated aggregate read throughput in bytes per second.
    pub aggregate_read_bytes_per_sec: u64,
    /// De-duplicated aggregate write throughput in bytes per second.
    pub aggregate_write_bytes_per_sec: u64,
    /// Bounded device detail records.
    pub devices: Vec<DiskIoMetrics>,
}

/// Network throughput and capacity for one interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterfaceMetrics {
    /// Stable native interface identity.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Receive throughput in bytes per second.
    pub rx_bytes_per_sec: u64,
    /// Transmit throughput in bytes per second.
    pub tx_bytes_per_sec: u64,
    /// Receive capacity in bits per second, when known.
    pub rx_capacity_bps: Option<u64>,
    /// Transmit capacity in bits per second, when known.
    pub tx_capacity_bps: Option<u64>,
    /// Whether this interface is loopback.
    pub is_loopback: bool,
    /// Whether this interface joins the aggregate.
    pub aggregate_member: bool,
}

/// Aggregate and per-interface network throughput and capacity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkPayload {
    /// Aggregate receive throughput in bytes per second.
    pub aggregate_rx_bytes_per_sec: u64,
    /// Aggregate transmit throughput in bytes per second.
    pub aggregate_tx_bytes_per_sec: u64,
    /// Aggregate receive capacity in bits per second, when known.
    pub aggregate_rx_capacity_bps: Option<u64>,
    /// Aggregate transmit capacity in bits per second, when known.
    pub aggregate_tx_capacity_bps: Option<u64>,
    /// Bounded interface detail records.
    pub interfaces: Vec<NetworkInterfaceMetrics>,
}

/// What the host backend actually supports.
///
/// Capability flags describe support; transient source failure is distinct
/// from permanent unsupported status and is represented by `None` payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct HostCapabilities {
    /// Aggregate CPU I/O-wait percentage available.
    pub cpu_iowait: bool,
    /// Load averages available.
    pub load_average: bool,
    /// Swap accounting available.
    pub swap: bool,
    /// Windows commit charge available.
    pub memory_commit: bool,
    /// Drive enumeration available.
    pub drives: bool,
    /// CPU frequency available.
    pub cpu_frequency: bool,
    /// Disk-I/O counters available.
    pub disk_io: bool,
    /// Network counters available.
    pub network: bool,
}

/// One normalized host sample.
///
/// Optional families are `None` when unsupported or transiently unavailable.
/// The sampler/adapter decides readiness; this type never fabricates zeros.
#[derive(Debug, Clone, PartialEq)]
pub struct HostSample {
    /// Logical CPU core count, always `> 0` on success.
    pub logical_cores: u32,
    /// Aggregate CPU busy percentage. `None` while warming or after reset.
    pub cpu_usage_pct: Option<f32>,
    /// Aggregate CPU I/O-wait percentage, when supported and warmed.
    pub cpu_iowait_pct: Option<f32>,
    /// Load averages, when supported.
    pub load: Option<LoadAverage>,
    /// Physical memory utilization.
    pub memory: MemoryMetrics,
    /// Swap utilization, when supported.
    pub swap: Option<SwapMetrics>,
    /// Windows commit charge, when supported.
    pub commit: Option<CommitMetrics>,
    /// Bounded drive capacity. `None` means unavailable; `Some(empty)` means
    /// a successful enumeration with no eligible filesystems.
    pub drives: Option<Vec<DriveMetrics>>,
    /// Current CPU frequency in Hz, when supported.
    pub cpu_frequency_hz: Option<u64>,
    /// Disk throughput rates, when a valid interval exists.
    pub disk_io: Option<DiskIoPayload>,
    /// Network throughput rates, when a valid interval exists.
    pub network: Option<NetworkPayload>,
}

/// Protocol-neutral collection bounds.
///
/// `greggd` constructs these from the current `gregg-protocol` constants so
/// wire behavior does not change. Defaults match those constants for
/// external consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionLimits {
    /// Maximum drive records.
    pub max_drive_entries: usize,
    /// Maximum drive-name bytes.
    pub max_drive_name_bytes: usize,
    /// Maximum disk-I/O detail records.
    pub max_disk_io_entries: usize,
    /// Maximum disk stable-identity bytes.
    pub max_disk_id_bytes: usize,
    /// Maximum disk display-name bytes.
    pub max_disk_name_bytes: usize,
    /// Maximum network-interface records.
    pub max_network_interface_entries: usize,
    /// Maximum interface stable-identity bytes.
    pub max_network_id_bytes: usize,
    /// Maximum interface display-name bytes.
    pub max_network_name_bytes: usize,
}

impl Default for CollectionLimits {
    fn default() -> Self {
        Self::gregg_defaults()
    }
}

/// Maximum plausible aggregate or per-device throughput in bytes per second.
///
/// Mirrors the wire bound so detail truncation can never trip validation
/// via a saturated aggregate.
pub const MAX_RATE_BYTES_PER_SEC: u64 = 1 << 40;

/// Maximum plausible link capacity in bits per second.
///
/// Mirrors the wire bound so a native capacity reading can never trip v2
/// validation; zero is treated as unknown rather than as a zero capacity.
pub const MAX_CAPACITY_BITS_PER_SEC: u64 = 1 << 48;

/// Clamp one optional native capacity into the validated wire shape.
#[must_use]
pub fn bounded_capacity(capacity: Option<u64>) -> Option<u64> {
    capacity
        .filter(|bps| *bps > 0)
        .map(|bps| bps.min(MAX_CAPACITY_BITS_PER_SEC))
}

impl CollectionLimits {
    /// Bounds matching Gregg's current wire constants.
    #[must_use]
    pub const fn gregg_defaults() -> Self {
        Self {
            max_drive_entries: 32,
            max_drive_name_bytes: 512,
            max_disk_io_entries: 32,
            max_disk_id_bytes: 512,
            max_disk_name_bytes: 512,
            max_network_interface_entries: 32,
            max_network_id_bytes: 512,
            max_network_name_bytes: 512,
        }
    }
}

/// Clip a metric identifier or display name to `max_bytes` on a UTF-8
/// boundary. Returns `None` when the limit is zero or the clipped value is
/// blank, matching the protocol's non-blank identifier rules.
#[must_use]
pub fn clip_metric_text(value: &str, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 || value.trim().is_empty() {
        return None;
    }
    let mut end = value.len().min(max_bytes);
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    let clipped = &value[..end];
    (!clipped.trim().is_empty()).then(|| clipped.to_string())
}

impl HostSample {
    /// Enforce [`CollectionLimits`] byte bounds on emitted disk-I/O and
    /// network identifiers and names without altering aggregate accounting.
    ///
    /// Native values longer than the configured limit are clipped on a UTF-8
    /// boundary. A record whose clipped identity is blank, or duplicates an
    /// earlier emitted clipped identity, is omitted so the bounded payload
    /// still satisfies the protocol's non-blank and uniqueness rules.
    pub fn clamp_metric_text(&mut self, limits: &CollectionLimits) {
        if let Some(disk_io) = &mut self.disk_io {
            let mut seen = std::collections::HashSet::new();
            disk_io.devices.retain_mut(|device| {
                let Some(id) = clip_metric_text(&device.id, limits.max_disk_id_bytes) else {
                    return false;
                };
                let Some(name) = clip_metric_text(&device.name, limits.max_disk_name_bytes) else {
                    return false;
                };
                if !seen.insert(id.trim().to_string()) {
                    return false;
                }
                device.id = id;
                device.name = name;
                true
            });
        }
        if let Some(network) = &mut self.network {
            let mut seen = std::collections::HashSet::new();
            network.interfaces.retain_mut(|interface| {
                let Some(id) = clip_metric_text(&interface.id, limits.max_network_id_bytes) else {
                    return false;
                };
                let Some(name) = clip_metric_text(&interface.name, limits.max_network_name_bytes)
                else {
                    return false;
                };
                if !seen.insert(id.trim().to_string()) {
                    return false;
                }
                interface.id = id;
                interface.name = name;
                true
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_capacity_drops_zero_and_clamps_high_values() {
        assert_eq!(bounded_capacity(None), None);
        assert_eq!(bounded_capacity(Some(0)), None);
        assert_eq!(bounded_capacity(Some(1)), Some(1));
        assert_eq!(
            bounded_capacity(Some(MAX_CAPACITY_BITS_PER_SEC + 1)),
            Some(MAX_CAPACITY_BITS_PER_SEC)
        );
    }

    #[test]
    fn clip_metric_text_respects_utf8_and_blank_rules() {
        assert_eq!(clip_metric_text("abcdef", 4).as_deref(), Some("abcd"));
        assert_eq!(clip_metric_text("a\u{00e9}bc", 2).as_deref(), Some("a"));
        assert_eq!(
            clip_metric_text("a\u{00e9}", 3).as_deref(),
            Some("a\u{00e9}")
        );
        assert_eq!(clip_metric_text("   ", 4), None);
        assert_eq!(clip_metric_text("abc", 0), None);
    }

    #[test]
    fn clamp_metric_text_enforces_limits_and_dedupes() {
        let mut sample = HostSample {
            logical_cores: 1,
            cpu_usage_pct: Some(0.0),
            cpu_iowait_pct: None,
            load: None,
            memory: MemoryMetrics {
                used_bytes: 1,
                total_bytes: 2,
                usage_pct: 50.0,
            },
            swap: None,
            commit: None,
            drives: None,
            cpu_frequency_hz: None,
            disk_io: Some(DiskIoPayload {
                aggregate_read_bytes_per_sec: 0,
                aggregate_write_bytes_per_sec: 0,
                devices: vec![
                    DiskIoMetrics {
                        id: "longdevice".to_string(),
                        name: "longdisk".to_string(),
                        read_bytes_per_sec: 0,
                        write_bytes_per_sec: 0,
                        drive_name: None,
                    },
                    DiskIoMetrics {
                        id: "longe".to_string(),
                        name: "other".to_string(),
                        read_bytes_per_sec: 0,
                        write_bytes_per_sec: 0,
                        drive_name: None,
                    },
                ],
            }),
            network: Some(NetworkPayload {
                aggregate_rx_bytes_per_sec: 0,
                aggregate_tx_bytes_per_sec: 0,
                aggregate_rx_capacity_bps: None,
                aggregate_tx_capacity_bps: None,
                interfaces: vec![NetworkInterfaceMetrics {
                    id: "longiface".to_string(),
                    name: "longname".to_string(),
                    rx_bytes_per_sec: 0,
                    tx_bytes_per_sec: 0,
                    rx_capacity_bps: None,
                    tx_capacity_bps: None,
                    is_loopback: false,
                    aggregate_member: false,
                }],
            }),
        };
        let limits = CollectionLimits {
            max_disk_id_bytes: 4,
            max_disk_name_bytes: 4,
            max_network_id_bytes: 4,
            max_network_name_bytes: 4,
            ..CollectionLimits::gregg_defaults()
        };
        sample.clamp_metric_text(&limits);
        let disk = sample.disk_io.expect("disk payload");
        assert_eq!(disk.devices.len(), 1);
        assert_eq!(disk.devices[0].id, "long");
        assert_eq!(disk.devices[0].name, "long");
        let network = sample.network.expect("network payload");
        assert_eq!(network.interfaces.len(), 1);
        assert_eq!(network.interfaces[0].id, "long");
        assert_eq!(network.interfaces[0].name, "long");
    }
}
