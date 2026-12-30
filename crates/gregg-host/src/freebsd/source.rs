//! FreeBSD native source seam over sysctl/libc, base `libdevstat`, and `ifmib(4)`.
//! Unsupported telemetry stays absent; malformed native data never becomes a fabricated zero.
//! See `architecture/collectors.md` for backend and platform-support rules.

#![allow(unsafe_code)]

use crate::error::{CollectError, CollectErrorKind};

/// Cumulative CPU states from `kern.cp_time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawCpuTimes {
    /// User state ticks.
    pub user: u64,
    /// Nice state ticks.
    pub nice: u64,
    /// System state ticks.
    pub sys: u64,
    /// Interrupt state ticks.
    pub intr: u64,
    /// Idle state ticks.
    pub idle: u64,
}

impl RawCpuTimes {
    /// Sum of every state.
    #[must_use]
    pub fn total(self) -> u64 {
        self.user
            .saturating_add(self.nice)
            .saturating_add(self.sys)
            .saturating_add(self.intr)
            .saturating_add(self.idle)
    }

    /// Busy states (everything except idle).
    #[must_use]
    pub fn busy(self) -> u64 {
        self.user
            .saturating_add(self.nice)
            .saturating_add(self.sys)
            .saturating_add(self.intr)
    }
}

/// Physical memory inputs from FreeBSD VM sysctls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawPhysicalMemory {
    /// Total physical bytes from `hw.physmem`.
    pub total_bytes: u64,
    /// Page size from `hw.pagesize`.
    pub page_size: u64,
    /// Free page count.
    pub free_count: u64,
    /// Inactive page count.
    pub inactive_count: u64,
    /// Cache page count.
    pub cache_count: u64,
    /// Laundry page count.
    pub laundry_count: u64,
}

/// System identity fields from FreeBSD sysctls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawIdentity {
    /// Hostname.
    pub hostname: String,
    /// OS version string.
    pub os_version: String,
    /// Kernel release string.
    pub kernel_release: String,
    /// Machine architecture.
    pub architecture: String,
    /// Logical CPU count.
    pub logical_cores: u32,
    /// Physical memory bytes.
    pub physical_memory_bytes: u64,
}

/// Owned mounted-filesystem record from `getmntinfo`/`statfs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMountedFilesystem {
    /// Mount point.
    pub mount_point: String,
    /// Filesystem type name.
    pub filesystem_type: String,
    /// Stable (fsid) identity text.
    pub fsid: (i32, i32),
    /// Mount flags (`f_flags`).
    pub flags: u32,
    /// Total blocks.
    pub total_blocks: u64,
    /// Free blocks.
    pub free_blocks: u64,
    /// Caller-available blocks.
    pub available_blocks: u64,
    /// Fundamental block size.
    pub block_size: u64,
}

/// Cumulative disk byte counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDiskIo {
    /// Stable device identity.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Cumulative read bytes.
    pub read_bytes: u64,
    /// Cumulative write bytes.
    pub write_bytes: u64,
}

/// One devstat generation's cumulative disk counters.
///
/// The generation changes whenever the kernel device table changes; every
/// baseline from an older generation is meaningless and must be discarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDiskIoSnapshot {
    /// `kern.devstat.all` generation for this snapshot.
    pub generation: u64,
    /// Cumulative counters for the matching devices.
    pub records: Vec<RawDiskIo>,
}

/// Cumulative interface counters and link metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNetworkInterface {
    /// Stable interface identity.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Cumulative receive bytes.
    pub rx_bytes: u64,
    /// Cumulative transmit bytes.
    pub tx_bytes: u64,
    /// Receive capacity in bits per second, when known.
    pub rx_capacity_bps: Option<u64>,
    /// Transmit capacity in bits per second, when known.
    pub tx_capacity_bps: Option<u64>,
    /// Whether this interface is loopback.
    pub is_loopback: bool,
    /// Whether the link is operational.
    pub operational: bool,
    /// Whether this interface joins the aggregate.
    pub aggregate_member: bool,
}

/// Abstraction over native FreeBSD system queries.
pub trait FreeBsdSource: Send + Sync + std::fmt::Debug {
    /// Read cumulative CPU states from `kern.cp_time`.
    fn cpu_times(&self) -> Result<RawCpuTimes, CollectError>;
    /// Read one/five/fifteen-minute load averages.
    fn load_averages(&self) -> Result<[f64; 3], CollectError>;
    /// Read physical memory inputs.
    fn physical_memory(&self) -> Result<RawPhysicalMemory, CollectError>;
    /// Read system identity fields.
    fn identity(&self) -> Result<RawIdentity, CollectError>;
    /// Enumerate mounted filesystems.
    fn mounted_filesystems(&self) -> Result<Vec<RawMountedFilesystem>, CollectError>;
    /// Read cumulative per-disk byte counters (optional family).
    fn disk_io(&self) -> Result<RawDiskIoSnapshot, CollectError> {
        Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "disk I/O source unavailable",
        ))
    }
    /// Read cumulative interface counters (optional family).
    fn network_interfaces(&self) -> Result<Vec<RawNetworkInterface>, CollectError> {
        Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "network source unavailable",
        ))
    }
    /// Read current CPU frequency in Hz, when a supported source exists.
    fn cpu_frequency_hz(&self) -> Option<u64> {
        None
    }
}

/// Mock FreeBSD source for deterministic tests.
#[derive(Debug)]
pub struct MockFreeBsdSource {
    /// CPU states returned by `cpu_times`.
    pub cpu: RawCpuTimes,
    /// Load averages.
    pub load: [f64; 3],
    /// Memory inputs.
    pub memory: RawPhysicalMemory,
    /// Identity.
    pub identity: RawIdentity,
    /// Mounted filesystems.
    pub mounted: Vec<RawMountedFilesystem>,
    /// Disk records.
    pub disk: Vec<RawDiskIo>,
    /// Devstat generation for `disk`.
    pub disk_generation: u64,
    /// Network records.
    pub network: Vec<RawNetworkInterface>,
    /// When true, CPU advances a small delta per call.
    pub auto_increment_cpu: bool,
    pub cpu_call_count: std::sync::atomic::AtomicU32,
    /// Error injection flags.
    pub cpu_error: bool,
    /// Error injection flags.
    pub memory_error: bool,
    /// Error injection flags.
    pub load_error: bool,
    /// Error injection flags.
    pub identity_error: bool,
    /// Error injection flags.
    pub mounted_error: bool,
    /// Error injection flags.
    pub disk_error: bool,
    /// Error injection flags.
    pub network_error: bool,
}

impl Clone for MockFreeBsdSource {
    fn clone(&self) -> Self {
        Self {
            cpu: self.cpu,
            load: self.load,
            memory: self.memory,
            identity: self.identity.clone(),
            mounted: self.mounted.clone(),
            disk: self.disk.clone(),
            disk_generation: self.disk_generation,
            network: self.network.clone(),
            auto_increment_cpu: self.auto_increment_cpu,
            cpu_call_count: std::sync::atomic::AtomicU32::new(
                self.cpu_call_count
                    .load(std::sync::atomic::Ordering::Relaxed),
            ),
            cpu_error: self.cpu_error,
            memory_error: self.memory_error,
            load_error: self.load_error,
            identity_error: self.identity_error,
            mounted_error: self.mounted_error,
            disk_error: self.disk_error,
            network_error: self.network_error,
        }
    }
}

impl MockFreeBsdSource {
    /// Build a mock returning sensible default values.
    #[must_use]
    pub fn success() -> Self {
        Self {
            cpu: RawCpuTimes {
                user: 1000,
                nice: 100,
                sys: 500,
                intr: 50,
                idle: 8000,
            },
            load: [0.5, 0.4, 0.3],
            memory: RawPhysicalMemory {
                total_bytes: 16_000_000_000,
                page_size: 4096,
                free_count: 500_000,
                inactive_count: 300_000,
                cache_count: 200_000,
                laundry_count: 50_000,
            },
            identity: RawIdentity {
                hostname: "freebsd-host".to_string(),
                os_version: "14.2-RELEASE".to_string(),
                kernel_release: "14.2-RELEASE".to_string(),
                architecture: "amd64".to_string(),
                logical_cores: 4,
                physical_memory_bytes: 16_000_000_000,
            },
            mounted: vec![RawMountedFilesystem {
                mount_point: "/".to_string(),
                filesystem_type: "ufs".to_string(),
                fsid: (1, 1),
                flags: MNT_LOCAL,
                total_blocks: 1_000_000,
                free_blocks: 400_000,
                available_blocks: 350_000,
                block_size: 32768,
            }],
            disk: Vec::new(),
            disk_generation: 0,
            network: Vec::new(),
            auto_increment_cpu: false,
            cpu_call_count: std::sync::atomic::AtomicU32::new(0),
            cpu_error: false,
            memory_error: false,
            load_error: false,
            identity_error: false,
            mounted_error: false,
            disk_error: false,
            network_error: false,
        }
    }
}

impl FreeBsdSource for MockFreeBsdSource {
    fn cpu_times(&self) -> Result<RawCpuTimes, CollectError> {
        if self.cpu_error {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                "mock cpu error",
            ));
        }
        if self.auto_increment_cpu {
            use std::sync::atomic::Ordering;
            let call = self.cpu_call_count.fetch_add(1, Ordering::Relaxed);
            let offset = u64::from(call) * 100;
            return Ok(RawCpuTimes {
                user: self.cpu.user + offset,
                nice: self.cpu.nice,
                sys: self.cpu.sys,
                intr: self.cpu.intr,
                idle: self.cpu.idle + offset / 2,
            });
        }
        Ok(self.cpu)
    }

    fn load_averages(&self) -> Result<[f64; 3], CollectError> {
        if self.load_error {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                "mock load error",
            ));
        }
        Ok(self.load)
    }

    fn physical_memory(&self) -> Result<RawPhysicalMemory, CollectError> {
        if self.memory_error {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                "mock memory error",
            ));
        }
        Ok(self.memory)
    }

    fn identity(&self) -> Result<RawIdentity, CollectError> {
        if self.identity_error {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                "mock identity error",
            ));
        }
        Ok(self.identity.clone())
    }

    fn mounted_filesystems(&self) -> Result<Vec<RawMountedFilesystem>, CollectError> {
        if self.mounted_error {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                "mock mounted filesystem error",
            ));
        }
        Ok(self.mounted.clone())
    }

    fn disk_io(&self) -> Result<RawDiskIoSnapshot, CollectError> {
        if self.disk_error {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                "mock disk error",
            ));
        }
        Ok(RawDiskIoSnapshot {
            generation: self.disk_generation,
            records: self.disk.clone(),
        })
    }

    fn network_interfaces(&self) -> Result<Vec<RawNetworkInterface>, CollectError> {
        if self.network_error {
            return Err(CollectError::new(
                CollectErrorKind::SourceUnavailable,
                "mock network error",
            ));
        }
        Ok(self.network.clone())
    }
}

/// Production implementation backed by FreeBSD sysctl/libc/libdevstat.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeFreeBsdSource;

impl FreeBsdSource for NativeFreeBsdSource {
    fn cpu_times(&self) -> Result<RawCpuTimes, CollectError> {
        cpu_times()
    }

    fn load_averages(&self) -> Result<[f64; 3], CollectError> {
        load_averages()
    }

    fn physical_memory(&self) -> Result<RawPhysicalMemory, CollectError> {
        physical_memory()
    }

    fn identity(&self) -> Result<RawIdentity, CollectError> {
        native_identity()
    }

    fn mounted_filesystems(&self) -> Result<Vec<RawMountedFilesystem>, CollectError> {
        mounted_filesystems()
    }

    fn disk_io(&self) -> Result<RawDiskIoSnapshot, CollectError> {
        disk_io()
    }

    fn network_interfaces(&self) -> Result<Vec<RawNetworkInterface>, CollectError> {
        network_interfaces()
    }
}

// ---------------------------------------------------------------------------
// Native helpers (FreeBSD only)
// ---------------------------------------------------------------------------

/// Mount flag for local filesystems (mirrors the system header).
#[cfg(target_os = "freebsd")]
pub(crate) const MNT_LOCAL: u32 = libc::MNT_LOCAL as u32;
/// Fallback when not compiling for FreeBSD (mock tests still exercise logic).
#[cfg(not(target_os = "freebsd"))]
pub(crate) const MNT_LOCAL: u32 = 0x1000;

#[cfg(target_os = "freebsd")]
fn sysctl_string(name: &str) -> Result<String, CollectError> {
    use std::ffi::CString;
    let cname = CString::new(name)
        .map_err(|_| CollectError::new(CollectErrorKind::Parse, "bad sysctl name"))?;
    let mut len: libc::size_t = 0;
    // Safety: querying the required length with a null buffer is the
    // documented two-step sysctlbyname pattern; return code checked.
    let queried = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            std::ptr::null_mut(),
            &raw mut len,
            std::ptr::null(),
            0,
        )
    };
    if queried != 0 || len == 0 || len > 4096 {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            format!("sysctl {name} length query failed"),
        ));
    }
    let mut buf = vec![0u8; len];
    // Safety: buffer is sized from the length query; return checked.
    let fetched = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr().cast(),
            &raw mut len,
            std::ptr::null(),
            0,
        )
    };
    if fetched != 0 {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            format!("sysctl {name} read failed"),
        ));
    }
    buf.truncate(len);
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf8(buf).map_err(|_| {
        CollectError::new(
            CollectErrorKind::Parse,
            format!("sysctl {name} is not valid UTF-8"),
        )
    })
}

#[cfg(target_os = "freebsd")]
fn sysctl_u32(name: &str) -> Result<u32, CollectError> {
    sysctl_fixed::<u32>(name)
}

#[cfg(target_os = "freebsd")]
fn sysctl_u64(name: &str) -> Result<u64, CollectError> {
    sysctl_fixed::<u64>(name)
}

#[cfg(target_os = "freebsd")]
fn sysctl_fixed<T: Copy + Default>(name: &str) -> Result<T, CollectError> {
    use std::ffi::CString;
    let cname = CString::new(name)
        .map_err(|_| CollectError::new(CollectErrorKind::Parse, "bad sysctl name"))?;
    let mut value = T::default();
    let mut len = std::mem::size_of::<T>() as libc::size_t;
    // Safety: value points to valid typed storage of exactly `len` bytes.
    let fetched = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            (&raw mut value).cast(),
            &raw mut len,
            std::ptr::null(),
            0,
        )
    };
    if fetched != 0 || len != std::mem::size_of::<T>() as libc::size_t {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            format!("sysctl {name} read failed"),
        ));
    }
    Ok(value)
}

#[cfg(target_os = "freebsd")]
fn cpu_times() -> Result<RawCpuTimes, CollectError> {
    use std::ffi::CString;
    let name = CString::new("kern.cp_time").expect("static name");
    // Five `long` states: user, nice, sys, intr, idle.
    let mut states = [0 as libc::c_long; 5];
    let mut len = std::mem::size_of_val(&states) as libc::size_t;
    // Safety: states is valid for five longs; length validated below.
    let fetched = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            states.as_mut_ptr().cast(),
            &raw mut len,
            std::ptr::null(),
            0,
        )
    };
    if fetched != 0 || len != std::mem::size_of_val(&states) as libc::size_t {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "kern.cp_time read failed",
        ));
    }
    let widen = |value: libc::c_long| -> Result<u64, CollectError> {
        u64::try_from(value).map_err(|_| {
            CollectError::new(CollectErrorKind::Parse, "kern.cp_time state is negative")
        })
    };
    Ok(RawCpuTimes {
        user: widen(states[0])?,
        nice: widen(states[1])?,
        sys: widen(states[2])?,
        intr: widen(states[3])?,
        idle: widen(states[4])?,
    })
}

#[cfg(not(target_os = "freebsd"))]
fn cpu_times() -> Result<RawCpuTimes, CollectError> {
    Err(CollectError::new(
        CollectErrorKind::SourceUnavailable,
        "FreeBSD CPU source requires a FreeBSD host",
    ))
}

#[cfg(target_os = "freebsd")]
fn load_averages() -> Result<[f64; 3], CollectError> {
    let mut loads = [0f64; 3];
    // Safety: loads holds three doubles; return is the count stored.
    let count = unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) };
    if count != 3 {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "getloadavg did not return three samples",
        ));
    }
    Ok(loads)
}

#[cfg(not(target_os = "freebsd"))]
fn load_averages() -> Result<[f64; 3], CollectError> {
    Err(CollectError::new(
        CollectErrorKind::SourceUnavailable,
        "FreeBSD load source requires a FreeBSD host",
    ))
}

#[cfg(target_os = "freebsd")]
fn physical_memory() -> Result<RawPhysicalMemory, CollectError> {
    // Total from hw.physmem (u_long); page size from hw.pagesize.
    let total = sysctl_u64("hw.physmem").or_else(|_| sysctl_u32("hw.physmem").map(u64::from))?;
    let page_size = u64::from(sysctl_u32("hw.pagesize")?);
    if page_size == 0 {
        return Err(CollectError::new(
            CollectErrorKind::Parse,
            "hw.pagesize is zero",
        ));
    }
    // All four page counters are read the same way and propagate their error:
    // substituting `0` for a counter the kernel did not return would silently
    // shrink `available_bytes` and overstate `usage_pct`, which is a fabricated
    // measurement rather than a missing family.
    let free_count = u64::from(sysctl_u32("vm.stats.vm.v_free_count")?);
    let inactive_count = u64::from(sysctl_u32("vm.stats.vm.v_inactive_count")?);
    let cache_count = sysctl_u32("vm.stats.vm.v_cache_count")?;
    let laundry_count = sysctl_u32("vm.stats.vm.v_laundry_count")?;
    Ok(RawPhysicalMemory {
        total_bytes: total,
        page_size,
        free_count,
        inactive_count,
        cache_count: u64::from(cache_count),
        laundry_count: u64::from(laundry_count),
    })
}

#[cfg(not(target_os = "freebsd"))]
fn physical_memory() -> Result<RawPhysicalMemory, CollectError> {
    Err(CollectError::new(
        CollectErrorKind::SourceUnavailable,
        "FreeBSD memory source requires a FreeBSD host",
    ))
}

#[cfg(target_os = "freebsd")]
fn native_identity() -> Result<RawIdentity, CollectError> {
    let hostname = sysctl_string("kern.hostname")?;
    if hostname.trim().is_empty() {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "kern.hostname is empty",
        ));
    }
    let kernel_release = sysctl_string("kern.osrelease").unwrap_or_else(|_| "unknown".to_string());
    let os_version = kernel_release.clone();
    let architecture = sysctl_string("hw.machine").unwrap_or_else(|_| "unknown".to_string());
    let logical = sysctl_u32("hw.ncpu").unwrap_or(1).max(1);
    let total_bytes = sysctl_u64("hw.physmem")
        .or_else(|_| sysctl_u32("hw.physmem").map(u64::from))
        .unwrap_or(0);
    Ok(RawIdentity {
        hostname,
        os_version,
        kernel_release,
        architecture,
        logical_cores: logical,
        physical_memory_bytes: total_bytes,
    })
}

#[cfg(not(target_os = "freebsd"))]
fn native_identity() -> Result<RawIdentity, CollectError> {
    Err(CollectError::new(
        CollectErrorKind::SourceUnavailable,
        "FreeBSD identity source requires a FreeBSD host",
    ))
}

#[cfg(target_os = "freebsd")]
fn mounted_filesystems() -> Result<Vec<RawMountedFilesystem>, CollectError> {
    // Safety: getmntinfo manages its own buffer and sets the out-pointer;
    // count and pointer are both validated before the slice is formed;
    // records are copied out before return.
    let mut buf: *mut libc::statfs = std::ptr::null_mut();
    let count = unsafe { libc::getmntinfo(&raw mut buf, libc::MNT_WAIT) };
    if count <= 0 || buf.is_null() {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "getmntinfo returned no filesystems",
        ));
    }
    let records = unsafe { std::slice::from_raw_parts(buf.cast_const(), count as usize) };
    let mut out = Vec::new();
    for stat in records {
        // Malformed records are skipped per record, never per collection:
        // one non-UTF-8 mount or negative block count must not erase every
        // other valid drive.
        let Ok(mount) = native_c_string(&stat.f_mntonname) else {
            continue;
        };
        let Ok(fstype) = native_c_string(&stat.f_fstypename) else {
            continue;
        };
        let fsid = fsid_pair(&stat.f_fsid);
        let Ok(free_blocks) = u64::try_from(stat.f_bfree) else {
            continue;
        };
        let Ok(available_blocks) = u64::try_from(stat.f_bavail) else {
            continue;
        };
        #[allow(clippy::cast_possible_truncation)]
        let flags = stat.f_flags as u32;
        out.push(RawMountedFilesystem {
            mount_point: mount,
            filesystem_type: fstype,
            fsid,
            flags,
            total_blocks: stat.f_blocks,
            free_blocks,
            available_blocks,
            block_size: u64::from(stat.f_bsize),
        });
    }
    Ok(out)
}

#[cfg(not(target_os = "freebsd"))]
fn mounted_filesystems() -> Result<Vec<RawMountedFilesystem>, CollectError> {
    Err(CollectError::new(
        CollectErrorKind::SourceUnavailable,
        "FreeBSD mount source requires a FreeBSD host",
    ))
}

#[cfg(target_os = "freebsd")]
fn native_c_string(bytes: &[libc::c_char]) -> Result<String, CollectError> {
    let len = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
    let slice: Vec<u8> = bytes[..len].iter().map(|&c| c as u8).collect();
    String::from_utf8(slice)
        .map_err(|_| CollectError::new(CollectErrorKind::Parse, "mount string is not UTF-8"))
}

#[cfg(target_os = "freebsd")]
fn fsid_pair(fsid: &libc::fsid_t) -> (i32, i32) {
    // Safety: FreeBSD fsid_t is two i32 values; size asserted.
    debug_assert_eq!(std::mem::size_of::<libc::fsid_t>(), 8);
    let raw: [i32; 2] = unsafe { std::ptr::read_unaligned(std::ptr::from_ref(fsid).cast()) };
    (raw[0], raw[1])
}

// --- Disk I/O via the devstat sysctl -----------------------------------------------
// `devstat_checkversion(NULL)` gates ABI drift; `kern.devstat.all` supplies the generation and device records without a version-sensitive `devinfo` walk.
// The leading generation header is one native `long`; entry stride/name offset vary by release, so records are located dynamically and the 64-bit byte counters are read at the ABI-aligned offset after name/unit with bounds checks. The name/unit/byte-counter adjacency is verified on 64-bit FreeBSD; native FreeBSD CI remains authority for other ABIs.
// Transaction indices are stable. Accept only entries matching `kern.disks` name and unit. Unmatched data is absent, `pass*` duplicates are excluded, and generation changes or counter decreases re-baseline.

#[cfg(target_os = "freebsd")]
#[link(name = "devstat")]
extern "C" {
    fn devstat_checkversion(kd: *mut std::ffi::c_void) -> libc::c_int;
}
// NOTE: libdevstat provides no public release helper (see BUGS in man
// `devstat(3)`); the sysctl-direct read below needs no release at all.

/// Transaction indices from `devstat_trans_flags` (stable ABI).
#[cfg(target_os = "freebsd")]
const DEVSTAT_READ_INDEX: usize = 1;
/// Transaction indices from `devstat_trans_flags` (stable ABI).
#[cfg(target_os = "freebsd")]
const DEVSTAT_WRITE_INDEX: usize = 2;
/// NUL-padded device-name field length (`DEVSTAT_NAME_LEN`; stable ABI).
#[cfg(any(target_os = "freebsd", test))]
const DEVSTAT_NAME_LEN: usize = 16;
/// Native `int unit_number` field width.
#[cfg(any(target_os = "freebsd", test))]
const DEVSTAT_UNIT_LEN: usize = std::mem::size_of::<i32>();

#[cfg(target_os = "freebsd")]
fn disk_io() -> Result<RawDiskIoSnapshot, CollectError> {
    // Safety: version gate first; sysctl buffers are length-queried, then
    // read into exactly sized storage; only validated bytes are interpreted.
    if unsafe { devstat_checkversion(std::ptr::null_mut()) } != 0 {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "devstat userland/kernel version mismatch",
        ));
    }
    let disks = kernel_disk_list()?;
    let (generation, payload) = read_devstat_payload()?;
    let mut out = Vec::new();
    for (prefix, unit) in &disks {
        if prefix == "pass" {
            continue;
        }
        if let Some(record) = find_devstat_entry(&payload, prefix, *unit) {
            out.push(record);
        }
    }
    if out.is_empty() {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "no devstat entries matched the disk list",
        ));
    }
    out.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(RawDiskIoSnapshot {
        generation,
        records: out,
    })
}

/// Read the `kern.disks` name list as `(prefix, unit)` pairs.
#[cfg(target_os = "freebsd")]
fn kernel_disk_list() -> Result<Vec<(String, i32)>, CollectError> {
    let raw = sysctl_string("kern.disks")?;
    let mut disks = Vec::new();
    for token in raw.split_whitespace().take(1024) {
        let split = token
            .char_indices()
            .rev()
            .take_while(|(_, c)| c.is_ascii_digit())
            .last()
            .map(|(i, _)| i);
        let Some(at) = split else { continue };
        if at == 0 {
            continue;
        }
        let (prefix, digits) = token.split_at(at);
        if prefix.is_empty()
            || prefix.len() > 15
            || !prefix.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            continue;
        }
        let Ok(unit) = digits.parse::<i32>() else {
            continue;
        };
        if unit < 0 || unit > 65535 {
            continue;
        }
        disks.push((prefix.to_string(), unit));
    }
    if disks.is_empty() {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "kern.disks has no parseable devices",
        ));
    }
    Ok(disks)
}

/// Decode the leading `long generation` from a raw `kern.devstat.all` payload.
///
/// The header width tracks the native `long` ABI instead of assuming eight
/// bytes; the returned slice starts at the first `struct devstat` byte.
#[cfg(any(target_os = "freebsd", test))]
fn split_devstat_generation(payload: &[u8]) -> Option<(u64, &[u8])> {
    let header_len = std::mem::size_of::<libc::c_long>();
    let header = payload.get(..header_len)?;
    let bytes: [u8; std::mem::size_of::<libc::c_long>()] = header.try_into().ok()?;
    let raw_generation = libc::c_long::from_ne_bytes(bytes);
    let generation = u64::from_ne_bytes(i64::from(raw_generation).to_ne_bytes());
    Some((generation, &payload[header_len..]))
}

/// ABI-aligned offset of the first 64-bit transaction counter after the
/// fixed `device_name` and `unit_number` fields.
#[cfg(any(target_os = "freebsd", test))]
fn devstat_counter_offset(name_offset: usize) -> Option<usize> {
    let after_unit = name_offset
        .checked_add(DEVSTAT_NAME_LEN)?
        .checked_add(DEVSTAT_UNIT_LEN)?;
    let align = std::mem::align_of::<u64>();
    after_unit
        .checked_add(align - 1)
        .map(|value| value & !(align - 1))
}

/// Read one 64-bit transaction counter at `index` from the aligned byte block.
#[cfg(any(target_os = "freebsd", test))]
fn read_devstat_counter(payload: &[u8], bytes_off: usize, index: usize) -> Option<u64> {
    let relative = index.checked_mul(std::mem::size_of::<u64>())?;
    let start = bytes_off.checked_add(relative)?;
    let end = start.checked_add(std::mem::size_of::<u64>())?;
    let bytes: [u8; std::mem::size_of::<u64>()] = payload.get(start..end)?.try_into().ok()?;
    Some(u64::from_ne_bytes(bytes))
}

/// Read the raw `kern.devstat.all` payload and its leading generation head.
#[cfg(target_os = "freebsd")]
fn read_devstat_payload() -> Result<(u64, Vec<u8>), CollectError> {
    use std::ffi::CString;
    let name = CString::new("kern.devstat.all").expect("static name");
    let header_len = std::mem::size_of::<libc::c_long>();
    let mut len: libc::size_t = 0;
    // Safety: length query with a null buffer; return checked.
    let queried = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null(),
            0,
        )
    };
    if queried != 0 || len <= header_len || len > 10_000_000 {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "kern.devstat.all length query failed",
        ));
    }
    let mut buf = vec![0u8; len];
    let mut got = len;
    // Safety: buffer sized from the length query; return checked.
    let fetched = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut got,
            std::ptr::null(),
            0,
        )
    };
    if fetched != 0 || got <= header_len || got > buf.len() {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "kern.devstat.all read failed",
        ));
    }
    buf.truncate(got);
    let Some((generation, payload)) = split_devstat_generation(&buf) else {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "kern.devstat.all generation header unreadable",
        ));
    };
    Ok((generation, payload.to_vec()))
}

/// Locate a devstat entry by its NUL-padded name and adjacent unit, then copy validated byte counters.
#[cfg(target_os = "freebsd")]
fn find_devstat_entry(payload: &[u8], prefix: &str, unit: i32) -> Option<RawDiskIo> {
    let prefix_bytes = prefix.as_bytes();
    if prefix_bytes.len() >= DEVSTAT_NAME_LEN {
        return None;
    }
    // Byte-wise scan: the entry stride and name offset differ across releases
    // (observed 44 on 14.2 versus 52 in newer headers), so no entry alignment
    // is assumed. Payloads are small (bounded by the sysctl length cap above).
    // On a unit mismatch the scan continues: several same-prefix disks
    // (vtbd0, vtbd1, ...) share one prefix window each.
    let mut offset = 0;
    while offset + DEVSTAT_NAME_LEN <= payload.len() {
        let name = &payload[offset..offset + DEVSTAT_NAME_LEN];
        if name.starts_with(prefix_bytes)
            && name[prefix_bytes.len()] == 0
            && name[prefix_bytes.len() + 1..].iter().all(|b| *b == 0)
        {
            let unit_start = offset + DEVSTAT_NAME_LEN;
            let unit_end = unit_start + DEVSTAT_UNIT_LEN;
            let unit_bytes: [u8; DEVSTAT_UNIT_LEN] =
                payload.get(unit_start..unit_end)?.try_into().ok()?;
            if i32::from_ne_bytes(unit_bytes) == unit {
                let bytes_off = devstat_counter_offset(offset)?;
                let read = read_devstat_counter(payload, bytes_off, DEVSTAT_READ_INDEX)?;
                let write = read_devstat_counter(payload, bytes_off, DEVSTAT_WRITE_INDEX)?;
                let id = format!("{prefix}{unit}");
                return Some(RawDiskIo {
                    id: id.clone(),
                    name: id,
                    read_bytes: read,
                    write_bytes: write,
                });
            }
        }
        offset += 1;
    }
    None
}

#[cfg(not(target_os = "freebsd"))]
fn disk_io() -> Result<RawDiskIoSnapshot, CollectError> {
    Err(CollectError::new(
        CollectErrorKind::SourceUnavailable,
        "FreeBSD disk source requires a FreeBSD host",
    ))
}

// --- Network via ifmib -----------------------------------------------------------
//
// Documented access (man `ifmib(4)`): integer MIB
// `[CTL_NET, PF_LINK, NETLINK_GENERIC, IFMIB_IFDATA, row, IFDATA_GENERAL]`
// returns one `struct ifmibdata` per row; the table may be sparse (ENOENT
// rows are skipped). `struct ifmibdata` leading fields: `ifmd_name[16]`,
// `ifmd_pcount` (int), `ifmd_flags` (int), `ifmd_snd_len`/`ifmd_snd_drops`
// (int), then `ifmd_data` (`struct if_data`). Only the name, flags, byte
// counters, baudrate, and type fields used here are mapped; rows are
// accepted only with a printable nonempty name. Loopback follows
// `IFF_LOOPBACK`/`IFT_LOOP`; aggregate membership excludes loopback.
// The native loopback smoke proves that the mapped ifmib byte-counter
// fields are live and advance under known loopback traffic. RX/TX semantic
// ordering is grounded in the field-for-field FreeBSD `struct if_data` ABI
// mapping, not inferred from symmetric loopback traffic.

/// sysctl MIB constants for ifmib (net/if_mib.h; stable ABI).
#[cfg(target_os = "freebsd")]
const CTL_NET: libc::c_int = 4;
/// sysctl MIB constants for ifmib (net/if_mib.h; stable ABI).
#[cfg(target_os = "freebsd")]
const PF_LINK: libc::c_int = 18;
/// sysctl MIB branch for type-independent interfaces (net/if_mib.h).
#[cfg(target_os = "freebsd")]
const NETLINK_GENERIC: libc::c_int = 0;
/// sysctl MIB constants for ifmib (net/if_mib.h; stable ABI).
#[cfg(any(target_os = "freebsd", test))]
const IFMIB_IFDATA: libc::c_int = 2;
/// sysctl MIB constants for ifmib (net/if_mib.h; stable ABI).
#[cfg(any(target_os = "freebsd", test))]
const IFDATA_GENERAL: libc::c_int = 1;
/// Interface flag for loopback (net/if.h; stable ABI).
#[cfg(any(target_os = "freebsd", test))]
const IFF_LOOPBACK_FLAG: u32 = 0x8;
/// Interface flag for administratively up (net/if.h; stable ABI).
#[cfg(any(target_os = "freebsd", test))]
const IFF_UP_FLAG: u32 = 0x1;
/// Interface type for loopback (net/if_types.h; stable ABI).
const IFT_LOOP_TYPE: u8 = 24;
/// Interface type for PPP (net/if_types.h; stable ABI).
const IFT_PPP_TYPE: u8 = 0x17;
/// Interface type for SLIP (net/if_types.h; stable ABI).
const IFT_SLIP_TYPE: u8 = 0x1c;
/// Interface type for a generic tunnel, which is what `tun0`/`tap0` report
/// (net/if_types.h; stable ABI).
const IFT_TUNNEL_TYPE: u8 = 0x83;
/// Interface type for the 6to4 pseudo-interface (net/if_types.h; stable ABI).
const IFT_STF_TYPE: u8 = 0xd7;
/// Interface type for the generic tunnel interface (net/if_types.h).
const IFT_GIF_TYPE: u8 = 0xf0;
/// Interface type for an encapsulating interface (net/if_types.h).
const IFT_ENC_TYPE: u8 = 0xf4;
/// Interface type for the packet-filter logging interface (net/if_types.h).
const IFT_PFLOG_TYPE: u8 = 0xf6;
/// Interface type for the packet-filter state-sync interface (net/if_types.h).
const IFT_PFSYNC_TYPE: u8 = 0xf7;
/// Interface type for the WireGuard tunnel (net/if_types.h).
const IFT_WIREGUARD_TYPE: u8 = 0xf8;

/// Whether an `if_data.ifi_type` may contribute to the network aggregate.
///
/// A tunnel row counts the same bytes twice whenever its underlay link is also
/// aggregated: the tunnel counters hold the encapsulated frames and the
/// physical NIC counts the identical frames again, and the directional
/// capacities summed from the same rows inflate the utilization denominator
/// with it. Linux already excludes this class through a slave interface's
/// `master` symlink; FreeBSD exposes it as `ifi_type`.
///
/// Bridge (`0xd1`), L2 VLAN (`0x87`) and link-aggregate (`0xa1`) masters stay
/// members — their member ports are what Linux drops, mirroring Linux's own
/// treatment of `bridge0`/`bond0`.
#[cfg(any(target_os = "freebsd", test))]
const fn is_aggregate_member_type(interface_type: u8) -> bool {
    !matches!(
        interface_type,
        IFT_PPP_TYPE
            | IFT_SLIP_TYPE
            | IFT_TUNNEL_TYPE
            | IFT_STF_TYPE
            | IFT_GIF_TYPE
            | IFT_ENC_TYPE
            | IFT_PFLOG_TYPE
            | IFT_PFSYNC_TYPE
            | IFT_WIREGUARD_TYPE
    )
}

/// Interface name length (net/if.h `IFNAMSIZ`; stable ABI).
#[cfg(any(target_os = "freebsd", test))]
const IFNAMSIZ: usize = 16;

/// `struct if_data` prefix through the byte counters, field-for-field
/// from sys/net/if.h (stable ABI): six `u8` (type, physical, addrlen,
/// hdrlen, link_state, vhid), `u16` datalen, `u32` mtu/metric, then `u64`
/// baudrate and counters. Later kernel fields are not mapped; the row
/// length is validated before the prefix is interpreted.
#[cfg(any(target_os = "freebsd", test))]
#[repr(C)]
struct IfDataPrefix {
    ifi_type: u8,
    ifi_physical: u8,
    ifi_addrlen: u8,
    ifi_hdrlen: u8,
    ifi_link_state: u8,
    ifi_vhid: u8,
    ifi_datalen: u16,
    ifi_mtu: u32,
    ifi_metric: u32,
    ifi_baudrate: u64,
    ifi_ipackets: u64,
    ifi_ierrors: u64,
    ifi_opackets: u64,
    ifi_oerrors: u64,
    ifi_collisions: u64,
    ifi_ibytes: u64,
    ifi_obytes: u64,
}

/// `struct ifmibdata` through `ifmd_data`, field-for-field from
/// sys/net/if_mib.h (stable ABI): name, pcount, flags, snd_len,
/// snd_maxlen, snd_drops, four filler ints, then `if_data`.
#[cfg(any(target_os = "freebsd", test))]
#[repr(C)]
struct IfmibData {
    ifmd_name: [libc::c_char; IFNAMSIZ],
    ifmd_pcount: libc::c_int,
    ifmd_flags: libc::c_int,
    ifmd_snd_len: libc::c_int,
    ifmd_snd_maxlen: libc::c_int,
    ifmd_snd_drops: libc::c_int,
    ifmd_filler: [libc::c_int; 4],
    ifmd_data: IfDataPrefix,
}

#[cfg(target_os = "freebsd")]
fn network_interfaces() -> Result<Vec<RawNetworkInterface>, CollectError> {
    let count = sysctl_u32("net.link.generic.system.ifcount").unwrap_or(0);
    if count == 0 || count > 1024 {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "ifmib interface count unavailable",
        ));
    }
    let prefix = std::mem::size_of::<IfmibData>();
    // The kernel `struct ifmibdata` may be larger than the mapped prefix
    // (later fields are not used here). Read into a generous buffer and
    // interpret only the validated leading prefix.
    let mut out = Vec::new();
    for row in 1..=count {
        let mib = [
            CTL_NET,
            PF_LINK,
            NETLINK_GENERIC,
            IFMIB_IFDATA,
            row as libc::c_int,
            IFDATA_GENERAL,
        ];
        let mut buffer = vec![0u8; 1024];
        let mut len = buffer.len() as libc::size_t;
        // Safety: buffer is valid for its length; MIB addresses a single
        // sparse-tolerant row; ENOENT rows are skipped; only the validated
        // prefix (through the byte counters) is interpreted below.
        let fetched = unsafe {
            libc::sysctl(
                mib.as_ptr(),
                mib.len() as libc::c_uint,
                buffer.as_mut_ptr().cast(),
                &raw mut len,
                std::ptr::null(),
                0,
            )
        };
        if fetched != 0 || len < prefix as libc::size_t {
            continue;
        }
        // Safety: the first `prefix` bytes were initialized by sysctl, and
        // `len >= prefix` was checked above. `Vec<u8>` only guarantees
        // alignment 1 while `IfmibData` embeds `u64` counters, so the row is
        // copied out with `read_unaligned` into an owned, aligned value
        // rather than dereferenced in place.
        let row_data: IfmibData = unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast()) };
        if let Some(record) = ifmib_record(row, &row_data) {
            out.push(record);
        }
    }
    if out.is_empty() {
        return Err(CollectError::new(
            CollectErrorKind::SourceUnavailable,
            "no plausible ifmib interfaces",
        ));
    }
    out.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(out)
}

#[cfg(any(target_os = "freebsd", test))]
fn ifmib_record(row: u32, data: &IfmibData) -> Option<RawNetworkInterface> {
    let name_len = data
        .ifmd_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(data.ifmd_name.len());
    if name_len == 0 || name_len >= IFNAMSIZ {
        return None;
    }
    let name_bytes: Vec<u8> = data.ifmd_name[..name_len]
        .iter()
        .map(|&c| c as u8)
        .collect();
    if !name_bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.')
    {
        return None;
    }
    let name = String::from_utf8(name_bytes).ok()?;
    let flags = data.ifmd_flags as u32;
    let is_loopback = flags & IFF_LOOPBACK_FLAG != 0 || data.ifmd_data.ifi_type == IFT_LOOP_TYPE;
    let operational = flags & IFF_UP_FLAG != 0;
    let baudrate = (data.ifmd_data.ifi_baudrate > 0).then_some(data.ifmd_data.ifi_baudrate);
    Some(RawNetworkInterface {
        id: format!("if{row}"),
        name,
        rx_bytes: data.ifmd_data.ifi_ibytes,
        tx_bytes: data.ifmd_data.ifi_obytes,
        rx_capacity_bps: baudrate,
        tx_capacity_bps: baudrate,
        is_loopback,
        operational,
        aggregate_member: !is_loopback && is_aggregate_member_type(data.ifmd_data.ifi_type),
    })
}

#[cfg(not(target_os = "freebsd"))]
fn network_interfaces() -> Result<Vec<RawNetworkInterface>, CollectError> {
    Err(CollectError::new(
        CollectErrorKind::SourceUnavailable,
        "FreeBSD network source requires a FreeBSD host",
    ))
}

/// Normalize one ifmib row into an owned record (pure, host-independent).
/// Kept small and total so mock tests prove sparse/loopback/reset handling
/// while native decoding is validated.
#[cfg(test)]
fn synthetic_ifmib_row(
    name: &str,
    flags: u32,
    if_type: u8,
    rx_bytes: u64,
    tx_bytes: u64,
    baudrate: u64,
) -> IfmibData {
    let mut ifmd_name = [0 as libc::c_char; IFNAMSIZ];
    for (slot, byte) in ifmd_name.iter_mut().zip(name.bytes()) {
        *slot = libc::c_char::from(byte.cast_signed());
    }
    IfmibData {
        ifmd_name,
        ifmd_pcount: 0,
        ifmd_flags: flags.cast_signed(),
        ifmd_snd_len: 0,
        ifmd_snd_maxlen: 0,
        ifmd_snd_drops: 0,
        ifmd_filler: [0; 4],
        ifmd_data: IfDataPrefix {
            ifi_type: if_type,
            ifi_physical: 0,
            ifi_addrlen: 0,
            ifi_hdrlen: 0,
            ifi_link_state: 0,
            ifi_vhid: 0,
            ifi_datalen: 0,
            ifi_mtu: 1500,
            ifi_metric: 0,
            ifi_baudrate: baudrate,
            ifi_ipackets: 0,
            ifi_ierrors: 0,
            ifi_opackets: 0,
            ifi_oerrors: 0,
            ifi_collisions: 0,
            ifi_ibytes: rx_bytes,
            ifi_obytes: tx_bytes,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_busy_excludes_idle() {
        let ticks = RawCpuTimes {
            user: 1000,
            nice: 100,
            sys: 500,
            intr: 50,
            idle: 8000,
        };
        assert_eq!(ticks.busy(), 1650);
        assert_eq!(ticks.total(), 9650);
    }

    #[test]
    fn ifmib_record_rejects_unusable_names() {
        // Empty name.
        assert!(ifmib_record(1, &synthetic_ifmib_row("", 0, 6, 0, 0, 0)).is_none());
        // Name with no NUL terminator: the full `IFNAMSIZ` buffer is used,
        // which the production decoder refuses because it cannot be a
        // NUL-terminated name.
        let mut data = synthetic_ifmib_row("x", 0, 6, 0, 0, 0);
        data.ifmd_name = [b'x'.cast_signed(); IFNAMSIZ];
        assert!(ifmib_record(1, &data).is_none());
        // Characters outside the allowed interface-name set.
        assert!(ifmib_record(1, &synthetic_ifmib_row("em 0", 0, 6, 0, 0, 0)).is_none());
        assert!(ifmib_record(1, &synthetic_ifmib_row("a/b", 0, 6, 0, 0, 0)).is_none());
        // A valid name is accepted, proving the guards above are the
        // reason for the rejection rather than an always-empty result.
        assert!(ifmib_record(1, &synthetic_ifmib_row("vtnet0", 0, 6, 0, 0, 0)).is_some());
    }

    #[test]
    fn ifmib_record_flags_loopback_and_operational_state() {
        let by_flag =
            ifmib_record(1, &synthetic_ifmib_row("lo0", 0x8, 6, 10, 20, 0)).expect("loopback row");
        assert!(by_flag.is_loopback);
        assert!(!by_flag.aggregate_member);
        assert!(!by_flag.operational, "IFF_UP is not set");

        let by_type = ifmib_record(2, &synthetic_ifmib_row("gif0", 0x1, 24, 1, 2, 0))
            .expect("loopback by type row");
        assert!(by_type.is_loopback, "IFT_LOOP implies loopback");
        assert!(!by_type.aggregate_member);
        assert!(by_type.operational, "IFF_UP is set");

        let ether = ifmib_record(
            3,
            &synthetic_ifmib_row("em0", 0x1, 6, 30, 40, 1_000_000_000),
        )
        .expect("ethernet row");
        assert!(!ether.is_loopback);
        assert!(ether.aggregate_member);
        assert!(ether.operational);
        assert_eq!(ether.id, "if3");
        assert_eq!(ether.rx_bytes, 30);
        assert_eq!(ether.tx_bytes, 40);
        assert_eq!(ether.rx_capacity_bps, Some(1_000_000_000));
        assert_eq!(ether.tx_capacity_bps, Some(1_000_000_000));

        let down = ifmib_record(4, &synthetic_ifmib_row("em1", 0x0, 6, 0, 0, 0)).expect("row");
        assert!(
            !down.operational,
            "IFF_UP clear means administratively down"
        );
        assert_eq!(
            down.rx_capacity_bps, None,
            "a zero baudrate is reported as unknown capacity"
        );
    }

    #[test]
    fn ifmib_record_excludes_tunnel_and_virtual_types_from_the_aggregate() {
        // `tun0`/`tap0` report `IFT_TUNNEL`, and the encrypted frames they
        // count are counted again by the physical NIC underneath.
        let tun =
            ifmib_record(1, &synthetic_ifmib_row("tun0", 0x1, 131, 10, 20, 0)).expect("tunnel row");
        assert!(!tun.is_loopback, "a tunnel is not loopback");
        assert!(
            !tun.aggregate_member,
            "a tunnel double-counts its underlay link"
        );
        // WireGuard and GIF are the same class.
        assert!(
            !ifmib_record(2, &synthetic_ifmib_row("wg0", 0x1, 248, 1, 2, 0))
                .expect("wireguard row")
                .aggregate_member
        );
        assert!(
            !ifmib_record(3, &synthetic_ifmib_row("gif0", 0x1, 240, 1, 2, 0))
                .expect("gif row")
                .aggregate_member
        );
        // PPP is a tunnel too.
        assert!(
            !ifmib_record(4, &synthetic_ifmib_row("ppp0", 0x1, 23, 1, 2, 0))
                .expect("ppp row")
                .aggregate_member
        );
        // Physical Ethernet stays an aggregate member; the row is still
        // published in detail either way.
        let ether =
            ifmib_record(5, &synthetic_ifmib_row("em0", 0x1, 6, 30, 40, 0)).expect("ethernet row");
        assert!(ether.aggregate_member);
        assert!(!ether.is_loopback);
    }

    #[test]
    fn mock_source_reports_success_defaults() {
        let mock = MockFreeBsdSource::success();
        assert!(mock.cpu_times().is_ok());
        assert!(mock.load_averages().is_ok());
        assert!(mock.physical_memory().is_ok());
        assert!(mock.identity().is_ok());
        assert!(!mock.mounted_filesystems().expect("mounts").is_empty());
    }

    #[test]
    fn devstat_generation_header_tracks_native_long_width() {
        let value: libc::c_long = 7;
        let mut payload = value.to_ne_bytes().to_vec();
        payload.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        let (generation, rest) =
            split_devstat_generation(&payload).expect("native long header decodes");
        assert_eq!(generation, 7);
        assert_eq!(rest, &[0xAA, 0xBB, 0xCC]);
        let header_len = std::mem::size_of::<libc::c_long>();
        assert!(
            split_devstat_generation(&payload[..header_len - 1]).is_none(),
            "a header shorter than one native long is rejected"
        );
    }

    #[test]
    fn devstat_counter_offset_is_aligned_after_name_and_unit() {
        let align = std::mem::align_of::<u64>();
        let after_unit = 44 + DEVSTAT_NAME_LEN + DEVSTAT_UNIT_LEN;
        assert_eq!(
            devstat_counter_offset(44),
            Some(after_unit.next_multiple_of(align))
        );
        assert_eq!(devstat_counter_offset(44).unwrap() % align, 0);
        assert_eq!(devstat_counter_offset(52), Some(72));
        let unaligned = 45;
        let after_unaligned = unaligned + DEVSTAT_NAME_LEN + DEVSTAT_UNIT_LEN;
        assert_eq!(
            devstat_counter_offset(unaligned),
            Some(after_unaligned.next_multiple_of(align))
        );
        assert_eq!(devstat_counter_offset(usize::MAX), None);
    }

    #[test]
    fn devstat_entry_reads_aligned_counters_and_rejects_truncated_input() {
        let name_offset = 44usize;
        let unit = 7i32;
        let bytes_off = devstat_counter_offset(name_offset).expect("offset fits");
        let counter_len = std::mem::size_of::<u64>();
        let write_offset = bytes_off + DEVSTAT_WRITE_INDEX * counter_len;
        let mut payload = vec![0u8; write_offset + counter_len];
        payload[name_offset..name_offset + 3].copy_from_slice(b"ada");
        let unit_start = name_offset + DEVSTAT_NAME_LEN;
        payload[unit_start..unit_start + DEVSTAT_UNIT_LEN].copy_from_slice(&unit.to_ne_bytes());
        let read_offset = bytes_off + DEVSTAT_READ_INDEX * counter_len;
        payload[read_offset..read_offset + counter_len].copy_from_slice(&1234u64.to_ne_bytes());
        payload[write_offset..write_offset + counter_len].copy_from_slice(&5678u64.to_ne_bytes());

        let record = find_devstat_entry(&payload, "ada", unit).expect("aligned entry");
        assert_eq!(record.id, "ada7");
        assert_eq!(record.read_bytes, 1234);
        assert_eq!(record.write_bytes, 5678);
        assert!(find_devstat_entry(&payload, "ada", unit + 1).is_none());
        assert!(
            find_devstat_entry(&payload[..write_offset + 4], "ada", unit).is_none(),
            "a truncated counter cannot be read past the payload bounds"
        );
        assert!(
            find_devstat_entry(&payload[..name_offset + DEVSTAT_NAME_LEN], "ada", unit).is_none(),
            "a missing unit field rejects the candidate"
        );
    }
}
