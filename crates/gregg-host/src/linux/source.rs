//! Procfs/sysfs source seam for Linux collection and fixture-driven tests.
//! Metrics are read in-process; CPU-list identities remain bounded and are not treated as dense indexes.
//! See `architecture/collectors.md`.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{CollectError, CollectErrorKind};

/// Maximum number of distinct CPU identities Gregg will materialize
/// from a single CPU-list source file.
///
/// This is a *cardinality* bound, not a maximum numeric CPU ID. Linux CPU
/// numbers are identities and need not be dense `0..N-1`, so a sparse list
/// such as `0,2,10000` is valid and must keep its exact identities. Reusing
/// the collector's existing logical-core safety target keeps one number for
/// "how much CPU topology Gregg accepts".
const MAX_CPU_SET_MEMBERS: usize = crate::linux::MAX_LOGICAL_CORES;

/// Lowest-level read trait used by the Linux collector.
///
/// `read_to_string` returns the file contents or a structured
/// [`CollectError`] distinguishing "missing" from "permission denied" via the
/// kind. `available_parallelism` is the last-resort core count used only when
/// the affinity-independent sysfs and procfs enumerations are both unreadable;
/// [`ProcSource::logical_core_count`] prefers those. It reports `None` if the
/// platform refuses to provide one.
pub trait FileSource: Send + Sync + std::fmt::Debug {
    /// Read the entire contents of the named file.
    fn read_to_string(&self, path: &Path) -> Result<String, CollectError>;

    /// Read the entire contents of the named file as raw bytes.
    ///
    /// Defaults to the UTF-8 text path so existing sources stay compatible;
    /// byte-oriented parsers override it to tolerate non-UTF-8 records.
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, CollectError> {
        self.read_to_string(path).map(String::into_bytes)
    }

    /// Enumerate immediate children of a native directory.
    fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, CollectError>;

    /// Test whether a native path exists, including a sysfs symlink.
    fn path_exists(&self, path: &Path) -> bool;

    /// Return a fallback logical core count, if known.
    ///
    /// Last-resort only. This is the *calling process's* CPU allotment, which
    /// a `taskset` mask or cpuset narrows, so it is not the kernel core count
    /// the wire field is documented as;
    /// [`ProcSource::logical_core_count`] reaches this only after both
    /// affinity-independent enumerations have failed.
    fn available_parallelism(&self) -> Option<usize>;

    /// Read native filesystem capacity for a mounted path.
    fn statvfs(&self, path: &Path) -> Result<RawStatvfs, CollectError>;

    /// Downcast helper used by tests to mutate fixture content after the
    /// source has been wrapped in an `Arc`. Production implementations return
    /// `None`.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any>
    where
        Self: 'static,
    {
        None
    }
}

/// Parsed CPU identity set, bounded by [`MAX_CPU_SET_MEMBERS`].
///
/// Implements the cpulist grammar accepted by `affected_cpus`,
/// `related_cpus`, and `online`: single IDs, comma- or whitespace-separated
/// values, and inclusive ranges. Identities are preserved exactly, so a
/// sparse Linux CPU numbering is represented without remapping or clamping.
/// The set keeps its members sorted so intersections are deterministic.
///
/// This type is private to the Linux source implementation. It is
/// an internal representation detail, not part of Gregg's reusable API.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct CpuIdSet {
    ids: BTreeSet<u32>,
}

impl CpuIdSet {
    /// Number of identities in the set.
    #[must_use]
    fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether `id` is a member of the set.
    #[must_use]
    fn contains(&self, id: u32) -> bool {
        self.ids.contains(&id)
    }

    /// Iterate identities in ascending order.
    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.ids.iter().copied()
    }
}

/// Cached Linux `CPUFreq` policy structure.
///
/// Membership is structural (the `related_cpus` identity set) while
/// `cpuinfo_cur_freq` / `scaling_cur_freq` are current values read every
/// sample. The cache stores `related_cpus` once per policy while the
/// policy directory set is unchanged; the live `online` set is read once
/// per sample and intersected with the cached `related_cpus` to derive
/// the dynamic policy weight, so same-cardinality online membership
/// changes are visible without re-reading structural membership files.
#[derive(Debug, Clone, Default)]
pub struct CpuFreqStructuralCache {
    /// Policy directory paths in deterministic order; refreshed every sample
    /// so add/remove is observable immediately.
    policies: Vec<PathBuf>,
    /// Structural `related_cpus` identity sets per policy. Refreshed only
    /// when the policy set or a per-policy structural read fails.
    related: std::collections::HashMap<PathBuf, CpuIdSet>,
    /// Last successful global online-CPU identity read. Retained for
    /// in-module tests and internal diagnostics; there is no production
    /// reader.
    online: Option<CpuIdSet>,
}

impl CpuFreqStructuralCache {
    /// Count shared identities by iterating the smaller set.
    fn intersection_count(a: &CpuIdSet, b: &CpuIdSet) -> usize {
        if a.len() <= b.len() {
            a.iter().filter(|id| b.contains(*id)).count()
        } else {
            b.iter().filter(|id| a.contains(*id)).count()
        }
    }
}

/// Procfs-flavoured [`FileSource`].
///
/// Holds an inner [`FileSource`] that performs actual I/O and caches the
/// contents of `/etc/os-release` and the logical core count so identity reads
/// are cheap on the hot path. Tests inject a [`MemorySource`] to feed fixture
/// content.
#[derive(Clone, Debug)]
pub struct ProcSource {
    inner: Arc<dyn FileSource>,
    os_release_override: Option<PathBuf>,
    logical_cores: Option<usize>,
    stat_path: PathBuf,
    loadavg_path: PathBuf,
    meminfo_path: PathBuf,
}

impl ProcSource {
    /// Construct a procfs source pointing at the live host filesystem.
    #[must_use]
    pub fn production() -> Self {
        Self {
            inner: Arc::new(HostSource),
            os_release_override: None,
            logical_cores: None,
            stat_path: PathBuf::from("/proc/stat"),
            loadavg_path: PathBuf::from("/proc/loadavg"),
            meminfo_path: PathBuf::from("/proc/meminfo"),
        }
    }

    /// Read-only access to the inner [`FileSource`].
    #[must_use]
    pub fn inner(&self) -> &Arc<dyn FileSource> {
        &self.inner
    }

    /// Construct a procfs source backed by an arbitrary [`FileSource`].
    ///
    /// Tests typically pass a [`MemorySource`] seeded with fixture contents.
    #[must_use]
    pub fn for_source(inner: Arc<dyn FileSource>) -> Self {
        Self {
            inner,
            os_release_override: None,
            logical_cores: None,
            stat_path: PathBuf::from("/proc/stat"),
            loadavg_path: PathBuf::from("/proc/loadavg"),
            meminfo_path: PathBuf::from("/proc/meminfo"),
        }
    }

    /// Convenience: build a procfs source directly from a [`MemorySource`].
    /// Avoids the `Arc` dance for tests.
    #[must_use]
    pub fn for_memory(inner: MemorySource) -> Self {
        Self::for_source(Arc::new(inner))
    }

    /// Borrow the underlying [`MemorySource`] when one was supplied. Used
    /// by tests to populate additional files after construction.
    #[must_use]
    pub fn memory_source_mut(&mut self) -> Option<&mut MemorySource> {
        let arc = Arc::get_mut(&mut self.inner)?;
        arc.as_any_mut()?.downcast_mut::<MemorySource>()
    }

    /// Override the `/etc/os-release` path. Production uses the well-known
    /// absolute path; tests usually substitute a fixture file.
    #[must_use]
    pub fn with_os_release_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.os_release_override = Some(path.into());
        self
    }

    /// Override the logical core count cached by the source. When `None` the
    /// collector falls back to [`FileSource::available_parallelism`].
    #[must_use]
    pub fn with_logical_cores(mut self, cores: usize) -> Self {
        self.logical_cores = Some(cores);
        self
    }

    /// Override the `/proc/stat` path. Tests use this to inject malformed
    /// or unusual content.
    #[must_use]
    pub fn with_stat_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.stat_path = path.into();
        self
    }

    /// Switch the stat path on a live collector without
    /// requiring unique ownership of the inner fixture source.
    #[cfg(test)]
    pub fn set_stat_path(&mut self, path: PathBuf) {
        self.stat_path = path;
    }

    /// Override the `/proc/loadavg` path.
    #[must_use]
    pub fn with_loadavg_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.loadavg_path = path.into();
        self
    }

    /// Override the `/proc/meminfo` path.
    #[must_use]
    pub fn with_meminfo_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.meminfo_path = path.into();
        self
    }

    /// Read the contents of `/proc/stat` for CPU sampling.
    pub fn read_proc_stat(&self) -> Result<ParsedProcStat, CollectError> {
        let raw = self.read_path(&self.stat_path)?;
        cpu::parse_proc_stat(&raw)
    }

    /// Read the contents of `/proc/loadavg` and return the raw string.
    pub fn read_proc_loadavg(&self) -> Result<String, CollectError> {
        self.read_path(&self.loadavg_path)
    }

    /// Read the contents of `/proc/meminfo` for memory and swap sampling.
    pub fn read_proc_meminfo(&self) -> Result<ParsedMeminfo, CollectError> {
        let raw = self.read_path(&self.meminfo_path)?;
        memory::parse_meminfo(&raw)
    }

    /// Read current `CPUFreq` policy frequencies, preferring hardware-reported
    /// `cpuinfo_cur_freq` and falling back to `scaling_cur_freq`.
    pub fn cpu_frequency_hz(&self) -> Option<u64> {
        let mut cold_cache = CpuFreqStructuralCache::default();
        self.cpu_frequency_hz_with_cache(&mut cold_cache)
    }

    /// Structural `CPUFreq` cache with live online-membership.
    ///
    /// Policy-root enumeration and current-frequency reads stay live every
    /// sample. The cached `related_cpus` identity set is reused only while
    /// the policy directory set is unchanged; the global
    /// `/sys/devices/system/cpu/online` set is read once per sample and
    /// intersected with the cached structural membership, so
    /// same-cardinality online membership changes are immediately visible
    /// without re-reading `related_cpus`. If the global online source is
    /// unavailable, the sample fails closed to the live membership path.
    pub fn cpu_frequency_hz_with_cache(&self, cache: &mut CpuFreqStructuralCache) -> Option<u64> {
        let root = Path::new("/sys/devices/system/cpu/cpufreq");
        let policies = self.inner.read_dir(root).ok()?;
        let mut eligible: Vec<PathBuf> = policies
            .into_iter()
            .filter(|policy| {
                policy
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("policy"))
            })
            .collect();
        eligible.sort();

        // The global online set is the single live dynamic input;
        // a failed read fails closed to the legacy membership path so we
        // never reuse stale dynamic weights.
        let Some(online) = self.read_online_cpus() else {
            cache.online = None;
            cache.related.clear();
            cache.policies.clear();
            return self.cpu_frequency_hz_live_fallback(&eligible);
        };
        cache.online = Some(online.clone());

        // Refresh structural membership only when the policy directory set
        // changes or a previously-unreadable policy becomes readable.
        if cache.policies == eligible {
            for policy in &eligible {
                if !cache.related.contains_key(policy) {
                    if let Some(set) = self.read_related_cpus(policy) {
                        cache.related.insert(policy.clone(), set);
                    }
                }
            }
        } else {
            cache.policies.clone_from(&eligible);
            cache.related.clear();
            for policy in &eligible {
                if let Some(set) = self.read_related_cpus(policy) {
                    cache.related.insert(policy.clone(), set);
                }
            }
        }

        let mut weighted_sum = 0u128;
        let mut weight_sum = 0u128;
        for policy in &eligible {
            let weight = match cache.related.get(policy) {
                Some(related) => CpuFreqStructuralCache::intersection_count(related, &online),
                // Per-policy fail-closed fallback when structural
                // membership cannot be read or parsed.
                None => self.cpufreq_policy_weight(policy),
            };
            if weight == 0 {
                continue;
            }
            let Some(khz) = self.cpufreq_current_khz(policy) else {
                continue;
            };
            let Some(hz) = khz.checked_mul(1_000) else {
                continue;
            };
            weighted_sum = weighted_sum.checked_add(u128::from(hz) * weight as u128)?;
            weight_sum = weight_sum.checked_add(weight as u128)?;
        }
        u64::try_from(weighted_sum.checked_div(weight_sum)?).ok()
    }

    /// Legacy live-membership fallback.
    ///
    /// Used when the global online source is unreadable so we never reuse
    /// stale dynamic weights after the authoritative input is missing.
    fn cpu_frequency_hz_live_fallback(&self, eligible: &[PathBuf]) -> Option<u64> {
        let mut weighted_sum = 0u128;
        let mut weight_sum = 0u128;
        for policy in eligible {
            let weight = self.cpufreq_policy_weight(policy);
            if weight == 0 {
                continue;
            }
            let Some(khz) = self.cpufreq_current_khz(policy) else {
                continue;
            };
            let Some(hz) = khz.checked_mul(1_000) else {
                continue;
            };
            weighted_sum = weighted_sum.checked_add(u128::from(hz) * weight as u128)?;
            weight_sum = weight_sum.checked_add(weight as u128)?;
        }
        u64::try_from(weighted_sum.checked_div(weight_sum)?).ok()
    }

    /// Read the global `/sys/devices/system/cpu/online` set.
    fn read_online_cpus(&self) -> Option<CpuIdSet> {
        let raw = self
            .inner
            .read_to_string(Path::new("/sys/devices/system/cpu/online"))
            .ok()?;
        parse_cpu_list_ids(&raw)
    }

    /// Read a policy's structural `related_cpus` membership.
    fn read_related_cpus(&self, policy: &Path) -> Option<CpuIdSet> {
        let raw = self
            .inner
            .read_to_string(&policy.join("related_cpus"))
            .ok()?;
        parse_cpu_list_ids(&raw)
    }

    /// Legacy live-membership policy weight.
    ///
    /// Preserves the pre-Plan-141 sequence `affected_cpus -> related_cpus ->
    /// bounded default`, but derives each weight from the parsed identity set
    /// instead of reinterpreting ranges as dense CPU IDs bounded by the host
    /// core count. A policy whose `affected_cpus` cannot be read at all keeps
    /// the existing bounded default weight of 1; a readable but unusable
    /// `affected_cpus` with no usable `related_cpus` contributes 0.
    fn cpufreq_policy_weight(&self, policy: &Path) -> usize {
        let affected = self.inner.read_to_string(&policy.join("affected_cpus"));
        match affected {
            Ok(raw) => parse_cpu_list_ids(&raw)
                .map(|ids| ids.len())
                .or_else(|| self.cpufreq_related_cpus_weight(policy))
                .unwrap_or(0),
            Err(_) => self.cpufreq_related_cpus_weight(policy).unwrap_or(1),
        }
    }

    /// Membership weight taken from a policy's `related_cpus`.
    fn cpufreq_related_cpus_weight(&self, policy: &Path) -> Option<usize> {
        let raw = self
            .inner
            .read_to_string(&policy.join("related_cpus"))
            .ok()?;
        parse_cpu_list_ids(&raw).map(|ids| ids.len())
    }

    fn cpufreq_current_khz(&self, policy: &Path) -> Option<u64> {
        self.inner
            .read_to_string(&policy.join("cpuinfo_cur_freq"))
            .ok()
            .and_then(|raw| parse_positive_u64(&raw))
            .or_else(|| {
                self.inner
                    .read_to_string(&policy.join("scaling_cur_freq"))
                    .ok()
                    .and_then(|raw| parse_positive_u64(&raw))
            })
    }

    /// Read top-level Linux block-device sector counters. Partitions are not
    /// enumerated separately, and layered devices with slaves are omitted so
    /// one physical accounting layer is selected deterministically.
    pub fn disk_io(&self) -> Result<Vec<RawDiskIo>, CollectError> {
        let root = Path::new("/sys/block");
        let devices = self.inner.read_dir(root)?;
        let mut records = Vec::new();
        for device in devices {
            let Some(name) = device.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
                continue;
            }
            // Single `read_dir` attempt: a missing `slaves` directory means
            // a leaf device. A separate `path_exists` probe first would be
            // a TOCTOU pair (the directory can appear/disappear between
            // the two syscalls); any read error is treated as "no slaves".
            if self
                .inner
                .read_dir(&device.join("slaves"))
                .is_ok_and(|slaves| !slaves.is_empty())
            {
                continue;
            }
            let Ok(raw) = self.inner.read_to_string(&device.join("stat")) else {
                continue;
            };
            // Walk fields without a per-line `Vec` allocation.
            let mut fields = raw.split_whitespace();
            let (Some(read_str), Some(write_str)) = (fields.nth(2), fields.nth(3)) else {
                continue;
            };
            let Ok(read_sectors) = read_str.parse::<u64>() else {
                continue;
            };
            let Ok(write_sectors) = write_str.parse::<u64>() else {
                continue;
            };
            // One corrupt counter must skip only its device, never abort the
            // whole list (mirrors the parse-failure arms above).
            let (Some(read_bytes), Some(write_bytes)) = (
                read_sectors.checked_mul(512),
                write_sectors.checked_mul(512),
            ) else {
                continue;
            };
            records.push(RawDiskIo {
                id: name.to_owned(),
                name: name.to_owned(),
                read_bytes,
                write_bytes,
            });
        }
        records.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(records)
    }

    /// Read byte counters and link metadata from procfs/sysfs.
    pub fn network_interfaces(&self) -> Result<Vec<RawNetworkInterface>, CollectError> {
        let raw = self.inner.read_bytes(Path::new("/proc/net/dev"))?;
        let mut records = Vec::new();
        // Decode each record independently so one non-UTF-8 interface name
        // skips that record rather than failing the whole family.
        for bytes in raw.split(|byte| *byte == b'\n').skip(2) {
            let Ok(line) = std::str::from_utf8(bytes) else {
                continue;
            };
            let Some((name, values)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim();
            // Walk fields without a per-line `Vec` allocation: field 0 is
            // rx bytes, field 8 is tx bytes.
            let mut fields = values.split_whitespace();
            let (Some(rx_str), Some(tx_str)) = (fields.next(), fields.nth(7)) else {
                continue;
            };
            let (Ok(rx_bytes), Ok(tx_bytes)) = (rx_str.parse(), tx_str.parse()) else {
                continue;
            };
            let path = Path::new("/sys/class/net").join(name);
            // A `flags` read that fails or does not parse leaves loopback
            // status *unknown*. Defaulting it to `0` classified every such
            // interface as a non-loopback member — and because `lo` has no
            // `master` symlink, that folded loopback traffic into the
            // fleet-wide aggregate on any host where `/proc/net/dev` is
            // readable but `/sys/class/net/<if>/flags` is not (`/sys` masked
            // or unmounted, `EACCES` on a hardened host). An unknown flag
            // set instead drops the interface from aggregation; the record
            // still publishes, reporting `is_loopback: false` because that is
            // what the source could not disprove, and `aggregate_member: false`
            // is a combination the validator accepts.
            let flags = self
                .inner
                .read_to_string(&path.join("flags"))
                .ok()
                .and_then(|value| {
                    let trimmed = value.trim();
                    let hex = trimmed
                        .strip_prefix("0x")
                        .or_else(|| trimmed.strip_prefix("0X"))
                        .unwrap_or(trimmed);
                    u32::from_str_radix(hex, 16).ok()
                });
            let is_loopback = flags.is_some_and(|flags| flags & 0x8 != 0);
            let rx_capacity_bps =
                parse_link_speed(self.inner.read_to_string(&path.join("speed")).ok());
            let tx_capacity_bps = rx_capacity_bps;
            let operational = self
                .inner
                .read_to_string(&path.join("operstate"))
                .is_ok_and(|state| state.trim() == "up");
            let slave = self.inner.path_exists(&path.join("master"));
            // Known tunnel/pseudo types are detail-only, matching the
            // closed-set exclusion the other platforms apply. A missing or
            // unrecognised type remains an aggregate member.
            let interface_type = self
                .inner
                .read_to_string(&path.join("type"))
                .ok()
                .and_then(|value| value.trim().parse::<u32>().ok());
            let aggregate_type = match interface_type {
                Some(kind) => is_aggregate_member_type(kind),
                None => true,
            };
            records.push(RawNetworkInterface {
                id: name.to_owned(),
                name: name.to_owned(),
                rx_bytes,
                tx_bytes,
                rx_capacity_bps,
                tx_capacity_bps,
                is_loopback,
                operational,
                aggregate_member: flags.is_some() && !is_loopback && !slave && aggregate_type,
            });
        }
        records.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(records)
    }

    /// Read Linux mount records from `/proc/self/mountinfo` as raw bytes.
    ///
    /// Bytes are kept raw so one non-UTF-8 record can be skipped per line
    /// instead of failing the whole drive collection.
    pub fn read_mountinfo(&self) -> Result<Vec<u8>, CollectError> {
        self.inner.read_bytes(Path::new("/proc/self/mountinfo"))
    }

    /// Read native capacity for one mount point.
    pub fn statvfs(&self, path: &Path) -> Result<RawStatvfs, CollectError> {
        self.inner.statvfs(path)
    }

    /// Read `/etc/os-release`. Missing file yields `Ok(None)` so identity
    /// collection can fall back to a generic Linux identity.
    pub fn read_os_release(&self) -> Result<Option<String>, CollectError> {
        let path = self
            .os_release_override
            .clone()
            .unwrap_or_else(|| PathBuf::from("/etc/os-release"));
        match self.inner.read_to_string(&path) {
            Ok(s) => Ok(Some(s)),
            Err(err) if err.kind == CollectErrorKind::SourceUnavailable => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Read the kernel name and release from `/proc/sys/kernel/osrelease` and
    /// `/proc/sys/kernel/ostype`.
    pub fn kernel_identity(&self) -> Result<KernelIdentity, CollectError> {
        let sysname = self
            .read_optional("/proc/sys/kernel/ostype")?
            .unwrap_or_else(|| "Linux".to_string());
        let release = self
            .read_optional("/proc/sys/kernel/osrelease")?
            .unwrap_or_else(|| "unknown".to_string());
        Ok(KernelIdentity { sysname, release })
    }

    /// Read the architecture string from `/proc/sys/kernel/arch` or
    /// `/proc/cpuinfo`. Falls back to "unknown" when neither is present.
    pub fn architecture(&self) -> String {
        if let Ok(Some(arch)) = self.read_optional("/proc/sys/kernel/arch") {
            let arch = arch.trim();
            if !arch.is_empty() {
                return arch.to_string();
            }
        }
        if let Ok(raw) = self.read_path(Path::new("/proc/cpuinfo")) {
            for line in raw.lines() {
                if let Some(rest) = line.strip_prefix("machine") {
                    let value = rest.trim_start_matches(|c: char| c == ':' || c.is_whitespace());
                    if !value.is_empty() {
                        return value.to_string();
                    }
                }
            }
        }
        "unknown".to_string()
    }

    /// Read the hostname from `/proc/sys/kernel/hostname`.
    pub fn hostname(&self) -> Result<String, CollectError> {
        let raw = self
            .read_path(Path::new("/proc/sys/kernel/hostname"))?
            .trim()
            .to_string();
        if raw.is_empty() {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                "hostname from /proc/sys/kernel/hostname was empty",
            ));
        }
        Ok(raw)
    }

    /// Logical core count, with the cached value preferred over the kernel
    /// hint.
    ///
    /// The wire field is documented as *"Number of logical CPU cores available
    /// to the kernel"*, so every candidate here must be affinity-independent.
    /// `/sys/devices/system/cpu/online` is the kernel's own online-CPU list and
    /// `/proc/cpuinfo` enumerates every kernel-visible processor; neither is
    /// narrowed by a per-process CPU affinity mask or cpuset. Only if both are
    /// unreadable does this fall back to
    /// [`FileSource::available_parallelism`], which *is* process-narrowed.
    #[must_use]
    pub fn logical_core_count(&self) -> Option<usize> {
        self.logical_cores
            .or_else(|| self.kernel_logical_cores())
            .or_else(|| self.inner.available_parallelism())
    }

    /// Kernel-visible logical core count, read from sysfs then procfs.
    ///
    /// Returns `None` when neither enumeration is readable or parseable. Both
    /// reads are independent of the calling process's CPU affinity, unlike
    /// [`FileSource::available_parallelism`], which reported a
    /// `taskset`-pinned daemon as single-core on a many-core host and so
    /// disagreed with the Windows collector's kernel total.
    fn kernel_logical_cores(&self) -> Option<usize> {
        if let Some(online) = self.read_online_cpus().filter(|set| set.len() > 0) {
            return Some(online.len());
        }
        // `/sys` masked or unmounted (some container and chroot setups): the
        // collector already requires procfs for `/proc/stat`, `/proc/meminfo`,
        // and `/proc/loadavg`, so this fallback is available exactly where the
        // rest of a Linux sample is.
        let raw = self.inner.read_to_string(Path::new("/proc/cpuinfo")).ok()?;
        let cores = raw
            .lines()
            .filter(|line| {
                line.split(':')
                    .next()
                    .is_some_and(|key| key.trim() == "processor")
            })
            .count();
        (cores > 0).then_some(cores)
    }

    fn read_path(&self, path: &Path) -> Result<String, CollectError> {
        self.inner.read_to_string(path)
    }

    fn read_optional(&self, path: &str) -> Result<Option<String>, CollectError> {
        match self.inner.read_to_string(Path::new(path)) {
            Ok(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed.to_string()))
                }
            }
            Err(err) if err.kind == CollectErrorKind::SourceUnavailable => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// Live-host source backed by `std::fs`, with `std::thread::available_parallelism`
/// only as the fallback core-count probe.
#[derive(Debug)]
struct HostSource;

#[allow(unsafe_code)]
impl FileSource for HostSource {
    fn read_to_string(&self, path: &Path) -> Result<String, CollectError> {
        match fs::read_to_string(path) {
            Ok(s) => Ok(s),
            Err(err) => Err(map_io_error(path, err)),
        }
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, CollectError> {
        fs::read(path).map_err(|err| map_io_error(path, err))
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, CollectError> {
        fs::read_dir(path)
            .map_err(|err| map_io_error(path, err))?
            .map(|entry| {
                entry
                    .map(|entry| entry.path())
                    .map_err(|err| map_io_error(path, err))
            })
            .collect()
    }

    fn path_exists(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok()
    }

    fn available_parallelism(&self) -> Option<usize> {
        std::thread::available_parallelism()
            .ok()
            .map(std::num::NonZeroUsize::get)
    }

    fn statvfs(&self, path: &Path) -> Result<RawStatvfs, CollectError> {
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| CollectError::new(CollectErrorKind::Parse, "mount path contains NUL"))?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // Safety: c_path is NUL-terminated and stat points to writable,
        // correctly sized storage. The return code is checked before reading.
        let result = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
        if result != 0 {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                format!("statvfs failed for {}", path.display()),
            ));
        }
        // Safety: statvfs initialized the structure when it returned success.
        let stat = unsafe { stat.assume_init() };
        Ok(RawStatvfs {
            blocks: stat.f_blocks,
            free_blocks: stat.f_bfree,
            available_blocks: stat.f_bavail,
            fragment_size: stat.f_frsize,
            block_size: stat.f_bsize,
        })
    }
}

fn map_io_error(path: &Path, err: io::Error) -> CollectError {
    use io::ErrorKind;
    let path_display = path.display().to_string();
    match err.kind() {
        ErrorKind::NotFound => CollectError::new(
            CollectErrorKind::SourceUnavailable,
            format!("source file not found: {path_display}"),
        )
        .with_source(err),
        ErrorKind::PermissionDenied => CollectError::new(
            CollectErrorKind::SourceUnavailable,
            format!("source file permission denied: {path_display}"),
        )
        .with_source(err),
        _ => CollectError::new(
            CollectErrorKind::SourceUnavailable,
            format!("source read error: {err}"),
        )
        .with_source(err),
    }
}

/// Deterministic source-call accounting.
///
/// Counts fixture reads per absolute path so steady-state versus
/// topology-change behavior can be asserted structurally without timing.
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub struct CallCounts {
    reads: std::collections::HashMap<PathBuf, usize>,
    dirs: std::collections::HashMap<PathBuf, usize>,
}

#[cfg(test)]
impl CallCounts {
    fn record_read(&mut self, path: &Path) {
        *self.reads.entry(path.to_path_buf()).or_insert(0) += 1;
    }

    fn record_dir(&mut self, path: &Path) {
        *self.dirs.entry(path.to_path_buf()).or_insert(0) += 1;
    }

    /// Total `read_to_string` calls for paths containing `needle`.
    pub fn reads_containing(&self, needle: &str) -> usize {
        self.reads
            .iter()
            .filter(|(path, _)| path.to_string_lossy().contains(needle))
            .map(|(_, count)| *count)
            .sum()
    }

    /// Total `read_dir` calls for exactly `path`.
    pub fn dirs_for(&self, path: &str) -> usize {
        self.dirs.get(Path::new(path)).copied().unwrap_or(0)
    }

    /// Total `read_to_string` calls for exactly `path`.
    pub fn reads_for(&self, path: &str) -> usize {
        self.reads.get(Path::new(path)).copied().unwrap_or(0)
    }
}

/// In-memory fixture source for tests.
///
/// `MemorySource` is the workhorse of source-level tests. Each constructor
/// accepts `(path, content)` pairs and serves them from a map without
/// touching the filesystem. `logical_cores` is supplied by the caller so the
/// collector's fallback logic can be exercised.
#[derive(Debug, Clone, Default)]
pub struct MemorySource {
    files: std::collections::HashMap<PathBuf, String>,
    raw_files: std::collections::HashMap<PathBuf, Vec<u8>>,
    stats: std::collections::HashMap<PathBuf, RawStatvfs>,
    logical_cores: Option<usize>,
    #[cfg(test)]
    counts: std::sync::Arc<std::sync::Mutex<CallCounts>>,
}

impl MemorySource {
    /// Construct an empty memory source.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add or replace a file entry.
    #[must_use]
    pub fn with_file(mut self, path: impl Into<PathBuf>, content: impl Into<String>) -> Self {
        self.files.insert(path.into(), content.into());
        self
    }

    /// Add or replace a raw-byte fixture entry.
    #[must_use]
    pub fn with_bytes(mut self, path: impl Into<PathBuf>, content: impl Into<Vec<u8>>) -> Self {
        self.raw_files.insert(path.into(), content.into());
        self
    }

    /// Add or replace a file entry on an already-constructed source. Used by
    /// tests that share a [`ProcSource`] between fixtures.
    pub fn add_file(&mut self, path: impl Into<PathBuf>, content: impl Into<String>) {
        self.files.insert(path.into(), content.into());
    }

    /// Remove a file entry on an already-constructed source. Used by tests
    /// that simulate a policy disappearing between samples.
    pub fn remove_file(&mut self, path: impl Into<PathBuf>) -> bool {
        self.files.remove(&path.into()).is_some()
    }

    /// Add native filesystem statistics for a fixture mount point.
    pub fn add_statvfs(&mut self, path: impl Into<PathBuf>, stats: RawStatvfs) {
        self.stats.insert(path.into(), stats);
    }

    /// Returns `true` if the given path has been registered as a fixture.
    #[must_use]
    pub fn has_file(&self, path: &str) -> bool {
        self.files.contains_key(Path::new(path))
    }

    /// Set the logical core count returned by [`Self::available_parallelism`].
    #[must_use]
    pub fn with_logical_cores(mut self, cores: usize) -> Self {
        self.logical_cores = Some(cores);
        self
    }

    /// Replace the logical core count on an already-constructed source. Used
    /// by tests that simulate CPU hotplug between samples.
    pub fn set_logical_cores(&mut self, cores: usize) {
        self.logical_cores = Some(cores);
    }

    /// Snapshot of deterministic fixture call counts.
    #[cfg(test)]
    #[must_use]
    pub fn call_counts(&self) -> CallCounts {
        self.counts
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl FileSource for MemorySource {
    fn read_to_string(&self, path: &Path) -> Result<String, CollectError> {
        #[cfg(test)]
        if let Ok(mut guard) = self.counts.lock() {
            guard.record_read(path);
        }
        if let Some(content) = self.files.get(path) {
            Ok(content.clone())
        } else {
            let display = path.display().to_string();
            Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                format!("fixture missing: {display}"),
            ))
        }
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, CollectError> {
        #[cfg(test)]
        if let Ok(mut guard) = self.counts.lock() {
            guard.record_read(path);
        }
        if let Some(content) = self.raw_files.get(path) {
            Ok(content.clone())
        } else if let Some(content) = self.files.get(path) {
            Ok(content.as_bytes().to_vec())
        } else {
            let display = path.display().to_string();
            Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                format!("fixture missing: {display}"),
            ))
        }
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, CollectError> {
        #[cfg(test)]
        if let Ok(mut guard) = self.counts.lock() {
            guard.record_dir(path);
        }
        let mut children = std::collections::BTreeSet::new();
        for candidate in self.files.keys() {
            if let Ok(relative) = candidate.strip_prefix(path) {
                if let Some(first) = relative.components().next() {
                    children.insert(path.join(first.as_os_str()));
                }
            }
        }
        if children.is_empty() {
            Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                format!("fixture directory missing: {}", path.display()),
            ))
        } else {
            Ok(children.into_iter().collect())
        }
    }

    fn path_exists(&self, path: &Path) -> bool {
        self.files.contains_key(path)
            || self
                .files
                .keys()
                .any(|candidate| candidate.starts_with(path))
    }

    fn available_parallelism(&self) -> Option<usize> {
        self.logical_cores
    }

    fn statvfs(&self, path: &Path) -> Result<RawStatvfs, CollectError> {
        self.stats.get(path).copied().ok_or_else(|| {
            CollectError::new(
                CollectErrorKind::SourceUnavailable,
                format!("fixture statvfs missing: {}", path.display()),
            )
        })
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any>
    where
        Self: 'static,
    {
        Some(self)
    }
}

/// Owned subset of Linux `statvfs` needed for capacity arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawStatvfs {
    pub blocks: u64,
    pub free_blocks: u64,
    pub available_blocks: u64,
    pub fragment_size: u64,
    pub block_size: u64,
}

/// Cumulative Linux block-device byte counters after sector conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDiskIo {
    pub id: String,
    pub name: String,
    pub read_bytes: u64,
    pub write_bytes: u64,
}

/// Cumulative Linux interface counters and native link metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNetworkInterface {
    pub id: String,
    pub name: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_capacity_bps: Option<u64>,
    pub tx_capacity_bps: Option<u64>,
    pub is_loopback: bool,
    pub operational: bool,
    pub aggregate_member: bool,
}

// Linux ARPHRD_* interface types from <linux/if_arp.h>. Linux exposes the type
// in sysfs; this closed set mirrors the other platforms' exclusion of tunnel
// and pseudo adapters from the aggregate.
const ARPHRD_PPP: u32 = 512;
const ARPHRD_TUNNEL: u32 = 768;
const ARPHRD_TUNNEL6: u32 = 769;
const ARPHRD_LOOPBACK: u32 = 772;
const ARPHRD_SIT: u32 = 776;
const ARPHRD_IPGRE: u32 = 778;
const ARPHRD_IP6GRE: u32 = 823;
const ARPHRD_NONE: u32 = 0xFFFE;
const ARPHRD_VOID: u32 = 0xFFFF;

/// Closed-set exclusion of known tunnel/pseudo types from the aggregate; an
/// unrecognised type stays a member.
const fn is_aggregate_member_type(interface_type: u32) -> bool {
    !matches!(
        interface_type,
        ARPHRD_PPP
            | ARPHRD_TUNNEL
            | ARPHRD_TUNNEL6
            | ARPHRD_LOOPBACK
            | ARPHRD_SIT
            | ARPHRD_IPGRE
            | ARPHRD_IP6GRE
            | ARPHRD_VOID
            | ARPHRD_NONE
    )
}

fn parse_positive_u64(raw: &str) -> Option<u64> {
    let value = raw.trim().parse::<u64>().ok()?;
    (value > 0).then_some(value)
}

fn parse_link_speed(raw: Option<String>) -> Option<u64> {
    let mbps = raw?.trim().parse::<u64>().ok()?;
    // Some drivers report 65535 for unknown (only -1 previously yielded
    // None via parse failure); treat it as unknown too.
    if mbps == 0 || mbps == 65535 {
        return None;
    }
    mbps.checked_mul(1_000_000)
}

/// Parse Linux cpulist syntax into at most [`MAX_CPU_SET_MEMBERS`] exact CPU identities.
/// Reject malformed/reversed/overflowing ranges and oversized spans without truncation or materializing excess members.
fn parse_cpu_list_ids(raw: &str) -> Option<CpuIdSet> {
    let mut ids = BTreeSet::new();
    let bound = MAX_CPU_SET_MEMBERS as u64;
    for item in raw
        .trim()
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|item| !item.is_empty())
    {
        let (start, end) = item.split_once('-').map_or_else(
            || item.parse::<u32>().ok().map(|value| (value, value)),
            |(start, end)| Some((start.parse().ok()?, end.parse().ok()?)),
        )?;
        if end < start {
            return None;
        }
        let span = u64::from(end - start) + 1;
        // Reject an oversized declared range from its span alone, before
        // any iteration or allocation proportional to it.
        if span > bound {
            return None;
        }
        if ids.len() as u64 + span <= bound {
            ids.extend(start..=end);
            continue;
        }
        // The range overlaps existing members, so count only the identities
        // it would actually add: repeated IDs and ranges must neither inflate
        // nor bypass the member bound.
        let fresh = span - ids.range(start..=end).count() as u64;
        if fresh == 0 {
            continue;
        }
        if ids.len() as u64 + fresh > bound {
            return None;
        }
        ids.extend(start..=end);
    }
    (!ids.is_empty()).then_some(CpuIdSet { ids })
}

/// Output of [`ProcSource::read_proc_stat`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ParsedProcStat {
    /// Aggregate `cpu` line counters, if present. `None` if `/proc/stat` is
    /// missing the canonical `cpu` row.
    pub aggregate: Option<crate::linux::CpuCounters>,
}

/// Output of [`ProcSource::read_proc_meminfo`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ParsedMeminfo {
    pub mem_total_kb: Option<u64>,
    pub mem_available_kb: Option<u64>,
    pub mem_free_kb: Option<u64>,
    pub buffers_kb: Option<u64>,
    pub cached_kb: Option<u64>,
    pub s_reclaimable_kb: Option<u64>,
    pub swap_total_kb: Option<u64>,
    pub swap_free_kb: Option<u64>,
}

/// Output of [`ProcSource::kernel_identity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelIdentity {
    pub sysname: String,
    pub release: String,
}

// Pull the cpu and memory submodules in so the public helpers referenced
// above are defined.
use crate::linux::{cpu, memory};

#[cfg(test)]
mod tests {
    use super::*;

    fn source_with(files: &[(&str, &str)]) -> ProcSource {
        let mut source = MemorySource::new().with_logical_cores(4);
        for (path, content) in files {
            source.add_file(*path, *content);
        }
        ProcSource::for_memory(source)
    }

    #[test]
    fn empty_kernel_identity_files_use_non_empty_fallbacks() {
        let source = source_with(&[
            ("/proc/sys/kernel/ostype", "\n"),
            ("/proc/sys/kernel/osrelease", "   "),
            ("/proc/sys/kernel/arch", "\t\n"),
        ]);
        let identity = source.kernel_identity().expect("identity");
        assert_eq!(identity.sysname, "Linux");
        assert_eq!(identity.release, "unknown");
        assert_eq!(source.architecture(), "unknown");
    }

    #[test]
    fn cpufreq_prefers_hardware_current_and_weights_policy_membership() {
        let source = source_with(&[
            (
                "/sys/devices/system/cpu/cpufreq/policy0/affected_cpus",
                "0-1\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
                "2000000\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy1/affected_cpus",
                "2-3\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
                "1000000\n",
            ),
        ]);
        assert_eq!(source.cpu_frequency_hz(), Some(1_500_000_000));
    }

    #[test]
    fn cpufreq_falls_back_to_scaling_current_and_ignores_bad_policy() {
        let source = source_with(&[
            (
                "/sys/devices/system/cpu/cpufreq/policy0/affected_cpus",
                "0\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
                "not-a-frequency\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_cur_freq",
                "1800000\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy1/affected_cpus",
                "1\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
                "0\n",
            ),
        ]);
        assert_eq!(source.cpu_frequency_hz(), Some(1_800_000_000));
    }

    #[test]
    fn cpufreq_accepts_kernel_space_separated_cpu_lists() {
        let source = source_with(&[
            (
                "/sys/devices/system/cpu/cpufreq/policy0/affected_cpus",
                "0 1 2 3\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_cur_freq",
                "2100000\n",
            ),
        ]);
        assert_eq!(source.cpu_frequency_hz(), Some(2_100_000_000));
    }

    #[test]
    fn disk_stats_convert_sectors_and_select_one_layer() {
        let source = source_with(&[
            ("/sys/block/sda/stat", "1 2 10 4 5 6 20 8 9 10 11\n"),
            ("/sys/block/dm-0/stat", "1 2 100 4 5 6 200 8 9 10 11\n"),
            ("/sys/block/dm-0/slaves/sda", "\n"),
        ]);
        let disks = source.disk_io().expect("disk fixtures");
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0].read_bytes, 5_120);
        assert_eq!(disks[0].write_bytes, 10_240);
    }

    #[test]
    fn network_keeps_loopback_detail_and_excludes_slave_capacity() {
        let source = source_with(&[
            ("/proc/net/dev", "Inter-| Receive | Transmit\n face |bytes packets errs drop fifo frame compressed multicast |bytes packets errs drop fifo colls carrier compressed\nlo: 100 0 0 0 0 0 0 0 200 0 0 0 0 0 0 0\neth0: 300 0 0 0 0 0 0 0 400 0 0 0 0 0 0 0\neth1: 500 0 0 0 0 0 0 0 600 0 0 0 0 0 0 0\n"),
            ("/sys/class/net/lo/flags", "0x9\n"),
            ("/sys/class/net/lo/operstate", "unknown\n"),
            ("/sys/class/net/eth0/flags", "0x1\n"),
            ("/sys/class/net/eth0/operstate", "up\n"),
            ("/sys/class/net/eth0/speed", "1000\n"),
            ("/sys/class/net/eth1/flags", "0x1\n"),
            ("/sys/class/net/eth1/operstate", "down\n"),
            ("/sys/class/net/eth1/speed", "1000\n"),
            ("/sys/class/net/eth1/master", "\n"),
        ]);
        let interfaces = source.network_interfaces().expect("network fixtures");
        assert_eq!(interfaces.len(), 3);
        assert!(
            interfaces
                .iter()
                .find(|i| i.id == "lo")
                .unwrap()
                .is_loopback
        );
        assert!(
            interfaces
                .iter()
                .find(|i| i.id == "eth0")
                .unwrap()
                .aggregate_member
        );
        assert!(
            !interfaces
                .iter()
                .find(|i| i.id == "eth1")
                .unwrap()
                .aggregate_member
        );
        assert_eq!(
            interfaces
                .iter()
                .find(|i| i.id == "eth0")
                .unwrap()
                .rx_capacity_bps,
            Some(1_000_000_000)
        );
    }

    #[test]
    fn linux_tunnel_and_pseudo_interface_types_are_not_aggregate_members() {
        for interface_type in [512, 768, 769, 772, 776, 778, 823, 0xFFFE, 0xFFFF] {
            assert!(
                !is_aggregate_member_type(interface_type),
                "type {interface_type} must stay detail-only"
            );
        }
        assert!(is_aggregate_member_type(1));
        assert!(is_aggregate_member_type(999));
    }

    #[test]
    fn network_interfaces_exclude_known_tunnel_types_but_keep_unknown_members() {
        let source = source_with(&[
            (
                "/proc/net/dev",
                "Inter-| Receive | Transmit\n face |bytes packets errs drop fifo frame compressed multicast |bytes packets errs drop fifo colls carrier compressed\nwg0: 100 0 0 0 0 0 0 0 200 0 0 0 0 0 0 0\neth0: 300 0 0 0 0 0 0 0 400 0 0 0 0 0 0 0\nodd0: 500 0 0 0 0 0 0 0 600 0 0 0 0 0 0 0\n",
            ),
            ("/sys/class/net/wg0/flags", "0x1\n"),
            ("/sys/class/net/wg0/type", "65534\n"),
            ("/sys/class/net/eth0/flags", "0x1\n"),
            ("/sys/class/net/eth0/type", "1\n"),
            ("/sys/class/net/odd0/flags", "0x1\n"),
            ("/sys/class/net/odd0/type", "999\n"),
        ]);
        let interfaces = source.network_interfaces().expect("network fixtures");
        assert_eq!(interfaces.len(), 3, "the tunnel stays detail-only");
        assert!(
            !interfaces
                .iter()
                .find(|i| i.id == "wg0")
                .unwrap()
                .aggregate_member
        );
        assert!(
            interfaces
                .iter()
                .find(|i| i.id == "eth0")
                .unwrap()
                .aggregate_member
        );
        assert!(
            interfaces
                .iter()
                .find(|i| i.id == "odd0")
                .unwrap()
                .aggregate_member,
            "an unrecognised type stays an aggregate member"
        );
    }

    #[test]
    fn network_skips_non_utf8_interface_records_and_keeps_valid_ones() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"Inter-| Receive | Transmit\n face |bytes packets errs drop fifo frame compressed multicast |bytes packets errs drop fifo colls carrier compressed\n",
        );
        raw.extend_from_slice(b"eth0: 100 0 0 0 0 0 0 0 200 0 0 0 0 0 0 0\n");
        raw.extend_from_slice(b"eth\xff: 300 0 0 0 0 0 0 0 400 0 0 0 0 0 0 0\n");
        raw.extend_from_slice(b"eth1: 500 0 0 0 0 0 0 0 600 0 0 0 0 0 0 0\n");
        let mut memory = MemorySource::new().with_bytes("/proc/net/dev", raw);
        memory.add_file("/sys/class/net/eth0/flags", "0x1\n");
        memory.add_file("/sys/class/net/eth0/type", "1\n");
        memory.add_file("/sys/class/net/eth1/flags", "0x1\n");
        memory.add_file("/sys/class/net/eth1/type", "1\n");
        let source = ProcSource::for_memory(memory);
        let interfaces = source
            .network_interfaces()
            .expect("valid records survive one invalid record");
        let ids: Vec<&str> = interfaces.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["eth0", "eth1"]);
    }

    /// Unreadable flags leave loopback status unknown; unknown interfaces must not join aggregate capacity.
    #[test]
    fn unreadable_interface_flags_do_not_make_an_unknown_link_an_aggregate_member() {
        let net_dev = "Inter-| Receive | Transmit\n face |bytes packets errs drop fifo frame compressed multicast |bytes packets errs drop fifo colls carrier compressed\nlo: 100 0 0 0 0 0 0 0 200 0 0 0 0 0 0 0\neth0: 300 0 0 0 0 0 0 0 400 0 0 0 0 0 0 0\n";

        // Absent `flags`, for both interfaces.
        let interfaces = source_with(&[("/proc/net/dev", net_dev)])
            .network_interfaces()
            .expect("network fixtures");
        assert_eq!(interfaces.len(), 2, "records are still produced");
        for id in ["lo", "eth0"] {
            let record = interfaces.iter().find(|i| i.id == id).unwrap();
            assert!(
                !record.aggregate_member,
                "{id} has unreadable flags, so it cannot be trusted as an aggregate member"
            );
        }

        // Present but unparseable is the same unknown, not a zero flag set.
        let interfaces = source_with(&[
            ("/proc/net/dev", net_dev),
            ("/sys/class/net/lo/flags", "not a number\n"),
            ("/sys/class/net/eth0/flags", "\n"),
        ])
        .network_interfaces()
        .expect("network fixtures");
        for id in ["lo", "eth0"] {
            assert!(
                !interfaces
                    .iter()
                    .find(|i| i.id == id)
                    .unwrap()
                    .aggregate_member,
                "{id} has unparseable flags, so it cannot be trusted as an aggregate member"
            );
        }

        // Reading works again as soon as one interface's flags are readable,
        // which is the difference between "unknown" and "not loopback": a
        // bridge port with no `master` still joins the aggregate.
        let interfaces = source_with(&[
            ("/proc/net/dev", net_dev),
            ("/sys/class/net/lo/flags", "0x9\n"),
            ("/sys/class/net/eth0/flags", "0x1\n"),
        ])
        .network_interfaces()
        .expect("network fixtures");
        assert!(
            interfaces
                .iter()
                .find(|i| i.id == "lo")
                .unwrap()
                .is_loopback
        );
        assert!(
            !interfaces
                .iter()
                .find(|i| i.id == "lo")
                .unwrap()
                .aggregate_member
        );
        assert!(
            interfaces
                .iter()
                .find(|i| i.id == "eth0")
                .unwrap()
                .aggregate_member
        );
    }

    /// `logical_cores` is the kernel-visible count, independent of `taskset` or cpuset process limits.
    #[test]
    fn logical_core_count_ignores_the_process_cpu_allotment() {
        // sysfs: the kernel's own online-CPU list wins over the allotment.
        let mut mem = MemorySource::new().with_logical_cores(1);
        mem.add_file("/sys/devices/system/cpu/online", "0-7\n");
        assert_eq!(ProcSource::for_memory(mem).logical_core_count(), Some(8));

        // `/sys` masked: procfs is the same kernel-visible enumeration, so it
        // wins over the allotment too.
        let mut mem = MemorySource::new().with_logical_cores(1);
        mem.add_file("/proc/cpuinfo", cpuinfo_with_processors(8));
        assert_eq!(ProcSource::for_memory(mem).logical_core_count(), Some(8));

        // A sparse online list counts identities, not the range span.
        let mut mem = MemorySource::new().with_logical_cores(1);
        mem.add_file("/sys/devices/system/cpu/online", "0,4,9\n");
        assert_eq!(ProcSource::for_memory(mem).logical_core_count(), Some(3));

        // An empty online list is "unknown", not "zero cores": procfs answers.
        let mut mem = MemorySource::new().with_logical_cores(1);
        mem.add_file("/sys/devices/system/cpu/online", "   \n");
        mem.add_file("/proc/cpuinfo", cpuinfo_with_processors(4));
        assert_eq!(ProcSource::for_memory(mem).logical_core_count(), Some(4));

        // With neither enumeration readable the process allotment is the last
        // resort, unchanged from before.
        let mem = MemorySource::new().with_logical_cores(3);
        assert_eq!(ProcSource::for_memory(mem).logical_core_count(), Some(3));

        // Neither enumeration nor a fallback probe: absent, so the caller's
        // required-field floor applies rather than a measured zero.
        let mut mem = MemorySource::new();
        mem.add_file("/sys/devices/system/cpu/online", "");
        mem.add_file("/proc/cpuinfo", "");
        assert_eq!(ProcSource::for_memory(mem).logical_core_count(), None);

        // A caller-supplied count still wins outright. This is the cache
        // `collect_identity` seeds, so identity and the hot path agree.
        let mut mem = MemorySource::new().with_logical_cores(1);
        mem.add_file("/sys/devices/system/cpu/online", "0-15\n");
        assert_eq!(
            ProcSource::for_memory(mem)
                .with_logical_cores(2)
                .logical_core_count(),
            Some(2)
        );
    }

    fn cpuinfo_with_processors(count: usize) -> String {
        use std::fmt::Write as _;
        let mut raw = String::new();
        for index in 0..count {
            let _ = write!(raw, "processor\t: {index}\nmodel name\t: Fixture CPU\n\n");
        }
        raw
    }

    // ===== Source-call accounting and CPUFreq structural cache =====

    #[test]
    fn source_call_accounting_covers_hot_paths() {
        let mut mem = MemorySource::new().with_logical_cores(4);
        for (path, content) in [
            ("/proc/stat", "cpu  100 0 50 8000 30 5 2 1 0 0\n"),
            ("/proc/loadavg", "0.10 0.20 0.30 1/50 1\n"),
            (
                "/proc/meminfo",
                "MemTotal:        8000000 kB\nMemAvailable:     4000000 kB\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy0/affected_cpus",
                "0-1\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
                "2000000\n",
            ),
            ("/sys/block/sda/stat", "1 2 10 4 5 6 20 8 9 10 11\n"),
            ("/proc/net/dev", "Inter-| Receive | Transmit\n face |bytes packets errs drop fifo frame compressed multicast |bytes packets errs drop fifo colls carrier compressed\neth0: 300 0 0 0 0 0 0 0 400 0 0 0 0 0 0 0\n"),
            ("/sys/class/net/eth0/flags", "0x1\n"),
            ("/sys/class/net/eth0/operstate", "up\n"),
            ("/sys/class/net/eth0/speed", "1000\n"),
        ] {
            mem.add_file(path, content);
        }
        let probe = mem.clone();
        let source = ProcSource::for_memory(mem);
        let _ = source.read_proc_stat();
        let _ = source.read_proc_loadavg();
        let _ = source.read_proc_meminfo();
        let _ = source.cpu_frequency_hz();
        let _ = source.disk_io();
        let _ = source.network_interfaces();
        let counts = probe.call_counts();
        assert_eq!(counts.reads_for("/proc/stat"), 1);
        assert_eq!(counts.reads_for("/proc/loadavg"), 1);
        assert_eq!(counts.reads_for("/proc/meminfo"), 1);
        assert_eq!(
            counts.dirs_for("/sys/devices/system/cpu/cpufreq"),
            1,
            "CPUFreq root enumeration must be accounted"
        );
        assert!(counts.reads_containing("affected_cpus") >= 1);
        assert!(counts.reads_containing("cpuinfo_cur_freq") >= 1);
        assert_eq!(counts.dirs_for("/sys/block"), 1);
        assert!(counts.reads_containing("/sys/block/sda/stat") >= 1);
        assert_eq!(counts.reads_for("/proc/net/dev"), 1);
        assert!(counts.reads_containing("/sys/class/net/eth0/flags") >= 1);
    }

    #[test]
    fn steady_cpufreq_avoids_membership_reads_but_stays_live() {
        // Rebuild the CPUFreq fixture here with a shared probe so call
        // counts stay observable (`source_with` moves its map).
        // shape is the canonical one: two policies, each with its own
        // `related_cpus` set, over a fully online machine.
        let mut mem = MemorySource::new().with_logical_cores(4);
        for (path, content) in [
            ("/sys/devices/system/cpu/online", "0-3\n"),
            (
                "/sys/devices/system/cpu/cpufreq/policy0/related_cpus",
                "0-1\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
                "2000000\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy1/related_cpus",
                "2-3\n",
            ),
            (
                "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
                "1000000\n",
            ),
        ] {
            mem.add_file(path, content);
        }
        let probe = mem.clone();
        let source = ProcSource::for_memory(mem);
        let mut cache = CpuFreqStructuralCache::default();
        let first = source.cpu_frequency_hz_with_cache(&mut cache);
        assert_eq!(first, Some(1_500_000_000));
        let after_first = probe.call_counts();
        let related_first = after_first.reads_containing("related_cpus");
        let freq_first = after_first.reads_containing("cpuinfo_cur_freq")
            + after_first.reads_containing("scaling_cur_freq");
        let online_first = after_first.reads_for("/sys/devices/system/cpu/online");
        assert!(related_first >= 2);
        assert!(freq_first >= 2);
        assert!(online_first >= 1, "online set must be read each sample");

        // Steady topology: membership files must not be re-read while
        // current frequency and online membership stay live.
        let second = source.cpu_frequency_hz_with_cache(&mut cache);
        assert_eq!(second, first);
        let after_second = probe.call_counts();
        let related_second = after_second.reads_containing("related_cpus");
        let freq_second = after_second.reads_containing("cpuinfo_cur_freq")
            + after_second.reads_containing("scaling_cur_freq");
        let online_second = after_second.reads_for("/sys/devices/system/cpu/online");
        assert_eq!(
            related_second, related_first,
            "steady state must avoid repeated structural membership reads"
        );
        assert!(
            freq_second > freq_first,
            "current frequency must remain sampled every cycle"
        );
        assert!(
            online_second > online_first,
            "online set must be re-read every sample to drive policy weights"
        );
        // Root enumeration stays live for immediate policy visibility.
        assert!(after_second.dirs_for("/sys/devices/system/cpu/cpufreq") >= 2);
    }

    #[test]
    fn cpufreq_policy_and_core_changes_force_refresh() {
        let mut mem = MemorySource::new().with_logical_cores(4);
        mem.add_file("/sys/devices/system/cpu/online", "0-3\n");
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/related_cpus",
            "0-1\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
            "2000000\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/related_cpus",
            "2-3\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
            "1000000\n",
        );
        let mut source = ProcSource::for_memory(mem);
        let mut cache = CpuFreqStructuralCache::default();
        let first = source.cpu_frequency_hz_with_cache(&mut cache);
        assert_eq!(first, Some(1_500_000_000));

        // Policy add/remove is visible immediately and matches a cold query.
        source.memory_source_mut().expect("memory source").add_file(
            "/sys/devices/system/cpu/cpufreq/policy2/related_cpus",
            "0-3\n",
        );
        source.memory_source_mut().expect("memory source").add_file(
            "/sys/devices/system/cpu/cpufreq/policy2/cpuinfo_cur_freq",
            "3000000\n",
        );
        let after_add = source.cpu_frequency_hz_with_cache(&mut cache);
        let cold_after_add = {
            let mut cold = CpuFreqStructuralCache::default();
            source.cpu_frequency_hz_with_cache(&mut cold)
        };
        // Cold comparison uses a fresh cache on the same fixture; both must
        // observe the new policy without a stale window.
        assert_eq!(after_add, cold_after_add);

        // Online-set change is reflected in the next sample without
        // structural membership refresh.
        source
            .memory_source_mut()
            .expect("memory source")
            .add_file("/sys/devices/system/cpu/online", "0-1\n");
        let after_online_change = source.cpu_frequency_hz_with_cache(&mut cache);
        let mut cold_online = CpuFreqStructuralCache::default();
        let cold_online_value = source.cpu_frequency_hz_with_cache(&mut cold_online);
        assert_eq!(after_online_change, cold_online_value);
    }

    #[test]
    fn once_lock_pattern_retries_failure_then_caches_success() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let cell: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let read_once = || -> Result<u64, &'static str> {
            let attempt = CALLS.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                return Err("first query fails");
            }
            if let Some(cached) = cell.get() {
                return Ok(*cached);
            }
            let fresh = 16_384u64;
            let _ = cell.set(fresh);
            Ok(*cell.get().unwrap_or(&fresh))
        };
        assert!(read_once().is_err(), "failed first query must be retryable");
        assert_eq!(read_once(), Ok(16_384));
        let calls_after_success = CALLS.load(Ordering::SeqCst);
        assert_eq!(read_once(), Ok(16_384));
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            calls_after_success + 1,
            "cached success must not re-run FFI, only the wrapper call counts"
        );
        assert_eq!(cell.get(), Some(&16_384));
    }

    // ===== CPUFreq online-membership freshness =====

    fn cpufreq_two_policy_fixture() -> MemorySource {
        let mut mem = MemorySource::new().with_logical_cores(4);
        // Policies with overlapping related membership and divergent
        // frequencies so weight changes change the weighted average.
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/related_cpus",
            "0-2\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
            "1000000\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/related_cpus",
            "0-1,3\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
            "3000000\n",
        );
        mem
    }

    #[test]
    fn same_count_membership_swap_changes_weighted_average() {
        let mut mem = cpufreq_two_policy_fixture();
        mem.add_file("/sys/devices/system/cpu/online", "0-1\n");
        let mut source = ProcSource::for_memory(mem);
        let mut cache = CpuFreqStructuralCache::default();

        let first = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        // online = {0,1}; policy0 related ∩ online = {0,1}, weight 2;
        // policy1 related ∩ online = {0,1}, weight 2;
        // weighted = (1e9*2 + 3e9*2) / 4 = 2_000_000_000
        assert_eq!(first, 2_000_000_000);

        let after_first = source
            .memory_source_mut()
            .expect("memory source")
            .call_counts();
        let related_first = after_first.reads_containing("related_cpus");

        // Same-cardinality swap: online moves to {0,2}. The policy set
        // and `related_cpus` membership are unchanged.
        source
            .memory_source_mut()
            .expect("memory source")
            .add_file("/sys/devices/system/cpu/online", "0,2\n");
        let second = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        let after_second = source
            .memory_source_mut()
            .expect("memory source")
            .call_counts();
        let related_second = after_second.reads_containing("related_cpus");

        // online = {0,2}; policy0 related ∩ online = {0,2}, weight 2;
        // policy1 related ∩ online = {0}, weight 1;
        // weighted = (1e9*2 + 3e9*1) / 3 = 1_666_666_666
        assert_eq!(second, 1_666_666_666);
        assert_ne!(
            first, second,
            "same-cardinality swap must change the weighted average"
        );
        assert_eq!(
            related_second, related_first,
            "structural membership must not be re-read for the swap"
        );
        assert!(
            after_second.reads_for("/sys/devices/system/cpu/online")
                > after_first.reads_for("/sys/devices/system/cpu/online"),
            "online set must be re-read every sample"
        );
    }

    #[test]
    fn ordinary_steady_state_keeps_live_current_freq_and_online() {
        let mut mem = cpufreq_two_policy_fixture();
        mem.add_file("/sys/devices/system/cpu/online", "0-3\n");
        let probe = mem.clone();
        let source = ProcSource::for_memory(mem);
        let mut cache = CpuFreqStructuralCache::default();

        // First sample seeds the cache.
        let first = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        let after_first = probe.call_counts();
        let related_first = after_first.reads_containing("related_cpus");
        let online_first = after_first.reads_for("/sys/devices/system/cpu/online");
        let freq_first = after_first.reads_containing("cpuinfo_cur_freq");

        // Second sample: same topology, same online, same frequencies.
        let second = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        assert_eq!(second, first);
        let after_second = probe.call_counts();
        let related_second = after_second.reads_containing("related_cpus");
        let online_second = after_second.reads_for("/sys/devices/system/cpu/online");
        let freq_second = after_second.reads_containing("cpuinfo_cur_freq");

        assert_eq!(
            related_second, related_first,
            "structural membership must not advance in steady state"
        );
        assert!(
            online_second > online_first,
            "online must be re-read every sample"
        );
        assert!(
            freq_second > freq_first,
            "current frequency must be sampled every cycle"
        );
        assert!(
            after_second.reads_containing("affected_cpus")
                == after_first.reads_containing("affected_cpus"),
            "no dynamic membership reads must occur when the cache and online set are healthy"
        );
    }

    #[test]
    fn policy_topology_change_invalidates_structural_cache() {
        let mut mem = cpufreq_two_policy_fixture();
        mem.add_file("/sys/devices/system/cpu/online", "0-3\n");
        let mut source = ProcSource::for_memory(mem);
        let mut cache = CpuFreqStructuralCache::default();

        let first = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");

        // Add a new policy path.
        source.memory_source_mut().expect("memory source").add_file(
            "/sys/devices/system/cpu/cpufreq/policy2/related_cpus",
            "0-3\n",
        );
        source.memory_source_mut().expect("memory source").add_file(
            "/sys/devices/system/cpu/cpufreq/policy2/cpuinfo_cur_freq",
            "5000000\n",
        );

        let after_add = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        let cold = {
            let mut cold = CpuFreqStructuralCache::default();
            source.cpu_frequency_hz_with_cache(&mut cold)
        };
        // Online = {0,1,2,3}; policy0 related = {0,1,2}, weight 3;
        // policy1 related = {0,1,3}, weight 3; policy2 related = {0..3}, weight 4.
        // weighted = (1*3 + 3*3 + 5*4) / (3+3+4) = (3 + 9 + 20) / 10 = 3_200_000_000
        assert_eq!(after_add, 3_200_000_000);
        assert_eq!(
            after_add,
            cold.expect("cold value"),
            "structural cache must match a cold query after a topology change"
        );
        assert_ne!(after_add, first);

        // Remove a policy by deleting its directory entry: the cache must
        // refresh and yield the same value as a cold query.
        source
            .memory_source_mut()
            .expect("memory source")
            .remove_file("/sys/devices/system/cpu/cpufreq/policy2/related_cpus");
        source
            .memory_source_mut()
            .expect("memory source")
            .remove_file("/sys/devices/system/cpu/cpufreq/policy2/cpuinfo_cur_freq");
        let after_remove = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        let mut cold2 = CpuFreqStructuralCache::default();
        let cold_remove = source.cpu_frequency_hz_with_cache(&mut cold2);
        assert_eq!(after_remove, cold_remove.expect("cold remove"));
        assert_eq!(after_remove, first);
    }

    #[test]
    fn online_set_failure_falls_back_to_live_membership() {
        let mut mem = cpufreq_two_policy_fixture();
        mem.add_file("/sys/devices/system/cpu/online", "0-3\n");
        let mut source = ProcSource::for_memory(mem);
        let mut cache = CpuFreqStructuralCache::default();
        let first = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        // Populated cache proves the structural path was used.
        assert!(cache.online.is_some());

        // Malformed online content forces the fallback path. The fallback
        // must not reuse stale dynamic weights from the cache.
        source
            .memory_source_mut()
            .expect("memory source")
            .add_file("/sys/devices/system/cpu/online", "not a cpu list\n");
        let fallback = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("fallback weighted hz");
        let live_cold = {
            let mut cold = CpuFreqStructuralCache::default();
            source.cpu_frequency_hz_with_cache(&mut cold)
        };
        assert_eq!(fallback, live_cold.expect("live cold"));
        assert_eq!(fallback, first, "fallback must read affected_cpus live");

        // Cache state must be cleared so a stale online cannot re-enter
        // the structural path until the source is readable again.
        assert!(cache.online.is_none());

        // Restoring the online file must succeed again and re-populate the cache.
        source
            .memory_source_mut()
            .expect("memory source")
            .add_file("/sys/devices/system/cpu/online", "0-3\n");
        let recovered = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("recovered weighted hz");
        assert_eq!(recovered, first);
        assert!(cache.online.is_some());
    }

    #[test]
    fn zero_online_policy_does_not_distort_weighted_average() {
        let mut mem = MemorySource::new().with_logical_cores(4);
        mem.add_file("/sys/devices/system/cpu/online", "0-1\n");
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/related_cpus",
            "0-1\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
            "1000000\n",
        );
        // policy1's structural CPUs are all offline under the live set.
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/related_cpus",
            "2-3\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
            "5000000\n",
        );
        let source = ProcSource::for_memory(mem);
        let mut cache = CpuFreqStructuralCache::default();
        let value = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        // Only policy0 contributes (weight 2); policy1 contributes 0.
        assert_eq!(value, 1_000_000_000);
        // The structural entry remains cached for policy1 so its identity
        // is preserved when the online set changes.
        assert_eq!(cache.related.len(), 2);
    }

    #[test]
    fn per_policy_related_cpus_failure_uses_legacy_weight() {
        let mut mem = cpufreq_two_policy_fixture();
        mem.add_file("/sys/devices/system/cpu/online", "0-3\n");
        // Drop policy0's related_cpus so the cache cannot use it; the
        // legacy per-policy path reads affected_cpus.
        mem.remove_file("/sys/devices/system/cpu/cpufreq/policy0/related_cpus");
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/affected_cpus",
            "0-2\n",
        );
        let source = ProcSource::for_memory(mem);
        let mut cache = CpuFreqStructuralCache::default();
        let value = source
            .cpu_frequency_hz_with_cache(&mut cache)
            .expect("weighted hz");
        // policy0 weight from affected_cpus = 3, freq 1e9;
        // policy1 weight = |{0,1,3} ∩ {0,1,2,3}| = 3, freq 3e9;
        // weighted = (1*3 + 3*3) / 6 = 12 / 6 = 2_000_000_000
        assert_eq!(value, 2_000_000_000);
    }

    #[test]
    fn cpulist_parser_supports_single_id_comma_range_whitespace() {
        let ids = parse_cpu_list_ids("0-3\n").expect("parseable");
        assert_eq!(ids.len(), 4);
        assert!(ids.contains(0));
        assert!(ids.contains(3));

        let comma = parse_cpu_list_ids("0,2,4").expect("parseable");
        assert_eq!(comma.len(), 3);
        assert!(comma.contains(0) && comma.contains(2) && comma.contains(4));

        let whitespace = parse_cpu_list_ids("0 1 2 3").expect("parseable");
        assert_eq!(whitespace.len(), 4);
        assert_eq!(whitespace.iter().collect::<Vec<_>>(), vec![0, 1, 2, 3]);

        let mixed = parse_cpu_list_ids("0-1,3 5-6").expect("parseable");
        assert_eq!(mixed.len(), 5);
        assert!(mixed.contains(1) && mixed.contains(3) && mixed.contains(6));

        assert!(parse_cpu_list_ids("").is_none());
        assert!(parse_cpu_list_ids("not a cpu list").is_none());
        assert!(parse_cpu_list_ids("5-2").is_none());
    }

    // ===== Bounded CPU-set cardinality boundary =====

    fn dense_range_list(start: u32, end: u32) -> String {
        (start..=end)
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn cpulist_accepts_exactly_max_members_and_rejects_one_more() {
        let at_bound = parse_cpu_list_ids(&dense_range_list(0, 8_191)).expect("bounded accept");
        assert_eq!(at_bound.len(), MAX_CPU_SET_MEMBERS);

        let over_bound = parse_cpu_list_ids(&dense_range_list(0, 8_192));
        assert!(
            over_bound.is_none(),
            "8193 distinct identities must fail instead of truncating"
        );
    }

    #[test]
    fn cpulist_preserves_sparse_high_cpu_identities() {
        let sparse = parse_cpu_list_ids("0,2,10000").expect("sparse list parses");
        assert_eq!(sparse.len(), 3);
        assert_eq!(sparse.iter().collect::<Vec<_>>(), vec![0, 2, 10_000]);

        let mixed = parse_cpu_list_ids("0-1,3 5-6,1000000").expect("mixed list parses");
        assert_eq!(mixed.len(), 6);
        assert!(mixed.contains(1) && mixed.contains(3) && mixed.contains(6));
        assert!(mixed.contains(1_000_000));

        // The largest representable Linux CPU index is still one identity,
        // so it is accepted rather than treated as an oversized declaration.
        let highest = parse_cpu_list_ids(&u32::MAX.to_string()).expect("u32::MAX is one id");
        assert_eq!(highest.len(), 1);
        assert!(highest.contains(u32::MAX));
    }

    #[test]
    fn cpulist_rejects_oversized_range_without_materializing_members() {
        // A declared range far beyond the member bound fails from its span,
        // so no 8192/8193-member partial set is ever constructed.
        assert!(parse_cpu_list_ids("0-999999").is_none());
        assert!(parse_cpu_list_ids(&format!("0-{},5", u32::MAX)).is_none());
        assert!(parse_cpu_list_ids(&format!("{}-{}", u32::MAX - 100_000, u32::MAX)).is_none());

        // A range that fits alone but overflows the bound when combined with
        // the identities already parsed is rejected atomically.
        let at_bound = parse_cpu_list_ids(&dense_range_list(0, 8_191)).expect("bounded accept");
        assert_eq!(at_bound.len(), MAX_CPU_SET_MEMBERS);
        assert!(parse_cpu_list_ids("0-8191,1000000").is_none());
        assert!(parse_cpu_list_ids("0-8191,1-8192").is_none());
    }

    #[test]
    fn cpulist_rejects_reversed_overflow_and_malformed_input() {
        assert!(parse_cpu_list_ids("5-2").is_none());
        assert!(parse_cpu_list_ids("0-1,4-3").is_none());
        // Values beyond the ordinary Linux CPU index width are rejected
        // instead of wrapping.
        assert!(parse_cpu_list_ids(&(u64::from(u32::MAX) + 1).to_string()).is_none());
        assert!(parse_cpu_list_ids("99999999999999999999").is_none());
        assert!(parse_cpu_list_ids("0-99999999999999999999").is_none());
        assert!(parse_cpu_list_ids("-1").is_none());
        assert!(parse_cpu_list_ids("0-").is_none());
        assert!(parse_cpu_list_ids(",,,").is_none());
        assert!(parse_cpu_list_ids("   \n  ").is_none());
        // Empty separators stay tolerated exactly as before: they are not
        // identities, so `0,,1` is still the two-member list `0,1`.
        assert_eq!(parse_cpu_list_ids("0,,1").expect("tolerated").len(), 2);
    }

    #[test]
    fn cpulist_duplicates_count_distinct_members_only() {
        let repeated = parse_cpu_list_ids("0-3,0-3,2,2-3").expect("duplicates parse");
        assert_eq!(repeated.len(), 4);
        assert_eq!(repeated.iter().collect::<Vec<_>>(), vec![0, 1, 2, 3]);

        // Repeating the full bound keeps the distinct cardinality inside the
        // limit instead of being rejected as inflated declared membership.
        let repeated_bound =
            parse_cpu_list_ids("0-8191,0-8191").expect("duplicate bound list parses");
        assert_eq!(repeated_bound.len(), MAX_CPU_SET_MEMBERS);

        // Duplicates cannot be used to smuggle an over-bound list through.
        assert!(parse_cpu_list_ids("0-8191,0-8191,8192").is_none());
        assert!(parse_cpu_list_ids("0-8191,0-8191,0-8191,0-8191").is_some());
    }

    #[test]
    fn legacy_fallback_weight_is_unbounded_by_core_count() {
        // Sparse membership whose identities exceed the online/logical core
        // count must not be dropped: the fallback weight is the distinct
        // identity count, not a clamp to the core count.
        let mut mem = MemorySource::new().with_logical_cores(2);
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/affected_cpus",
            "0,2,10000\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
            "1500000\n",
        );
        let source = ProcSource::for_memory(mem);
        assert_eq!(source.cpu_frequency_hz(), Some(1_500_000_000));

        // Dense ordinary fixtures keep the pre-Plan-141 `affected_cpus`
        // weight, and the documented fallback order is unchanged.
        let mut dense = MemorySource::new().with_logical_cores(4);
        dense.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/affected_cpus",
            "0-1\n",
        );
        dense.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
            "2000000\n",
        );
        dense.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/affected_cpus",
            "2-3\n",
        );
        dense.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
            "1000000\n",
        );
        assert_eq!(
            ProcSource::for_memory(dense).cpu_frequency_hz(),
            Some(1_500_000_000)
        );

        // Malformed `affected_cpus` still falls back to `related_cpus` and
        // then to the existing bounded default weight of 1.
        let mut fallbacks = MemorySource::new().with_logical_cores(4);
        fallbacks.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/affected_cpus",
            "not a cpu list\n",
        );
        fallbacks.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/related_cpus",
            "0-2\n",
        );
        fallbacks.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
            "2000000\n",
        );
        let source = ProcSource::for_memory(fallbacks);
        assert_eq!(source.cpu_frequency_hz(), Some(2_000_000_000));

        let mut bounded_default = MemorySource::new().with_logical_cores(4);
        bounded_default.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
            "2000000\n",
        );
        bounded_default.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
            "1000000\n",
        );
        // Neither policy exposes membership, so each keeps the bounded
        // default weight of 1 and the average is the plain mean.
        assert_eq!(
            ProcSource::for_memory(bounded_default).cpu_frequency_hz(),
            Some(1_500_000_000)
        );
    }

    #[test]
    fn sparse_related_cpus_keeps_identity_weight_in_structural_path() {
        // Structural membership with sparse identities intersects against the
        // live online set by identity, so a CPU whose number exceeds the
        // host core count still contributes its own weight.
        let mut mem = MemorySource::new().with_logical_cores(2);
        mem.add_file("/sys/devices/system/cpu/online", "0,2,10000\n");
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/related_cpus",
            "0,2,10000\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
            "1000000\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/related_cpus",
            "0,2,10000\n",
        );
        mem.add_file(
            "/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq",
            "3000000\n",
        );
        let mut cache = CpuFreqStructuralCache::default();
        assert_eq!(
            ProcSource::for_memory(mem).cpu_frequency_hz_with_cache(&mut cache),
            Some(2_000_000_000)
        );
    }
}
