# Platform collectors deep dive

Each platform collector implements the `SystemCollector` trait and reads only
native kernel interfaces. No external commands are executed for metric collection.

**Sources:** `crates/gregg-host/src/` (native acquisition and sampling state; Plans 134-136) with the `greggd::collector` compatibility facade at `crates/greggd/src/collector/` (Gregg-owned `SystemCollector` trait, `CollectedMetrics`, v1/v2 conversion, readiness mapping).

## Shared contract

### SystemCollector trait

```rust
pub trait SystemCollector: Send {
    fn identity(&self) -> Result<SystemIdentity, CollectError>;
    fn sample(&mut self) -> Result<CollectedMetrics, CollectError>;
    fn capabilities(&self) -> MetricCapabilities;      // v1
    fn capabilities_v2(&self) -> MetricCapabilitiesV2; // v2 (all three platforms override explicitly; Linux/macOS mirror the default)
    fn supports_v1_snapshot(&self) -> bool;             // default true, false on Windows
}
```

### CollectedMetrics

Daemon-internal normalized sample. One native `sample()` returns
`CollectedMetrics`; a separate `into_snapshot_pair()` conversion yields both
v1 `StatusSnapshot` and v2 `StatusPayloadV2` without duplicate collection.
All collector byte-ratio percentages use the shared
`collector::clamped_usage_pct` helper so v1 and v2 platform paths have the
same zero, clamp, and non-finite behavior.

A total of zero is never a measurement. Physical memory that reports a zero
total — a `GlobalMemoryStatusEx` total, an `hw.memsize`, a `vm.stats.vm.vnsizes`
total — is an error on every backend, so the memory family is omitted rather
than published as `0 / 0`, which would render as a confident `0.0%` used on a
machine the daemon could not measure. A swap total of zero is the one documented
exception, because "no swap device" is a real reading on Linux and is rendered
`—` rather than as a percentage.

Optional live telemetry uses the shared `gregg-host/src/rate.rs` baseline helper.
Cumulative two-direction counters are keyed by native identity and divided by
actual monotonic elapsed time. First observations, counter decreases, zero or
backward elapsed time, and identity disappearance/reappearance all establish a
fresh baseline. Rates never use the nominal sampler interval. Per-device and per-interface
rates and capacities are clamped into the wire bounds (`MAX_RATE_BYTES_PER_SEC`,
`MAX_CAPACITY_BITS_PER_SEC`), and a zero capacity is unknown (`None`) rather
than a measured zero. Every collector calls `HostSample::clamp_metric_text`
before publishing, so disk-I/O and network identifiers/names stay within
`CollectionLimits` byte bounds (UTF-8-boundary clipping, with blank or
duplicate clipped identities omitted; aggregate accounting is unchanged).

Identity fields are never empty: Linux treats empty or whitespace-only
`/proc/sys/kernel/*` and architecture content as absent and falls back to the
documented defaults (`Linux`, `unknown`), and macOS substitutes non-empty
fallbacks for empty native hostname, OS, kernel, and architecture fields.
Linux, macOS, Windows, and FreeBSD all fall back to the hostname when the
configured display name is blank after trimming; Windows and FreeBSD trim
before clipping so a long whitespace prefix cannot consume the 128-byte
budget, and FreeBSD also strips NUL bytes.

### CollectError taxonomy

| Kind | Meaning |
|------|---------|
| `Warming` | First sample; no delta available yet |
| `SourceUnavailable` | Kernel interface missing or unreadable (also used for unreadable identity fields) |
| `Parse` | Content present but unparseable |
| `CounterReset` | Kernel counter wrapped, decreased, or produced a zero delta (identical counters / suspend) since the last sample, invalidating the delta |
| `Numeric` | Arithmetic error (division by zero, overflow) |
| `IdentityFallback` | Reserved; currently unconstructed — identity failures surface as `SourceUnavailable`/`Parse` and sampling fails without publishing a fabricated identity |

### Common patterns

1. **Construct eagerly** — identity and static fields read in `new()`
2. **First `sample()` returns `Warming`** — CPU percentages require two readings
3. **Subsequent `sample()` returns `Ok(CollectedMetrics)`** — unless counter reset
4. **One native sample → both v1 and v2 wire representations**

### Drive normalization and refresh isolation

Drive enumeration is optional and never runs in the core `sample()` call. Each
platform collector owns at most one standard-thread refresh worker with an
immediate first request and a 30-second cadence. Core samples poll completed
results without waiting, retain the last successful list through failures, and
use `None` until the first result. A worker is detached during drop so a native
filesystem call cannot extend critical daemon shutdown.

### Drive normalization

`gregg-host/src/drives.rs` provides shared normalization (46 `test_fixtures/`
files under `crates/greggd/src/collector/test_fixtures/` for the facade freeze
suite; 39 tests in `greggd` facade `linux/tests.rs`, 16 in `gregg-host`
`linux/tests.rs`, plus source/drive helpers):
- Validate candidates (non-empty identity/name, name ≤512 bytes, positive total, `free ≤ total`, `available ≤ total`)
- Deduplicate by identity (`sort_by(identity,name)` → `dedup_by(identity)`, keeping the smallest name), then deduplicate exact names at the shared boundary — names are never trimmed, matching the validator's exact duplicate/association keys and the renderer's exact disk-I/O association; Linux mount selection keeps the topmost mount when stacked mounts share a mount point

Capacity candidates retain total filesystem free space and caller-available
space separately. Linux and macOS use `f_bfree`/`f_bavail`; Windows retains
both free values from `GetDiskFreeSpaceExW`. Used space is `total − total_free`
(not available), so reservations or quotas may make used plus available less than total.
- Sort and truncate to `MAX_DRIVE_ENTRIES` (32)

---

## Linux collector

**Source:** `crates/gregg-host/src/linux/` (facade: `crates/greggd/src/collector/linux/`)

| Module | File | Purpose |
|--------|------|---------|
| `mod` | `mod.rs` | `LinuxCollector` struct, `SystemCollector` impl |
| `source` | `source.rs` | `FileSource` trait, `HostSource` (prod inner), `ProcSource` wrapper, `MemorySource` (test) |
| `cpu` | `cpu.rs` | `/proc/stat` parsing, delta percentages |
| `memory` | `memory.rs` | `/proc/meminfo` parsing, memory + swap |
| `identity` | `identity.rs` | hostname, kernel, `/etc/os-release` |
| `drives` | `drives.rs` | `/proc/self/mountinfo` + `statvfs` |
| `fixtures` | `fixtures.rs` | Test fixture loader |
| `tests` | `tests.rs` | `#[cfg(test)]` fixture-driven collector tests |

### CPU (`/proc/stat`)

Parses cumulative ticks: `user`, `nice`, `system`, `idle`, `iowait`, `irq`,
`softirq`, `steal`. Computes delta percentages between two samples:

```
busy = user + nice + system + irq + softirq + steal
total = sum(all)
usage_pct = delta(busy) / delta(total) * 100
```

Guest counters are excluded from both busy and total to avoid double-counting.
A missing aggregate `cpu ` row is a parse error rather than an empty sample.
Every strict per-field counter (`user`, `nice`, `system`, `idle`, `irq`,
`softirq`, `steal`) is checked for a decrease before the aggregate deltas, so
a decrease masked by the busy/total sum cannot produce a bogus percentage.
Linux documents `iowait` as non-monotonic, so it is excluded from the strict
check and its delta saturates at zero; the total delta is reconstructed from
the per-field deltas so one `iowait` dip cannot discard a healthy CPU sample.

### Memory (`/proc/meminfo`)

Prefers `MemAvailable` (kernel-computed). Falls back to
`MemFree + Buffers + Cached + SReclaimable` on older kernels.

```
available = min(available, total)   # transient counter race
used = total - available
usage_pct = used / total * 100
```

`MemAvailable` can transiently exceed `MemTotal` (a counter reset between the
two reads). Linux clamps, matching the macOS, Windows, and FreeBSD collectors,
so one race never fails the whole `HostSample` and take CPU/load/disk/network
readiness with it. Swap uses the same formula with `SwapTotal`/`SwapFree` and
already clamps `SwapFree` to `SwapTotal`.

### Identity

- hostname: `/proc/sys/kernel/hostname` (empty → `SourceUnavailable`; no `gethostname()` fallback)
- kernel: `/proc/sys/kernel/osrelease`
- architecture: `/proc/sys/kernel/arch`, falling back to the `machine` field in `/proc/cpuinfo`
- OS: `/etc/os-release` (handles quoted/escaped values)
- All identifiers clipped to 128 bytes (protocol cap is 512)

### Drives

- Parses `/proc/self/mountinfo` from raw bytes on the optional refresh worker,
  decoding each record independently and skipping invalid-UTF-8 records so one
  malformed line never drops the valid drives
- Excludes pseudo, network, `autofs`, and generic FUSE filesystem types
- Ranks candidates so a record with `mount_point == "/"` or `root == "/"` wins over other mounts
- Uses `statvfs` for capacity (the contained `unsafe` FFI lives in
  `source.rs`, with a documented safety comment)
- Handles octal escapes in mount paths

### Capabilities

```rust
MetricCapabilities { cpu_iowait: true }
MetricCapabilitiesV2 { cpu_iowait: true, load_average: true, swap: true, memory_commit: false }
```

### Tests

40+ unit/property tests using fixture files from `test_fixtures/`:
- Ubuntu x86_64, arm64, container, high-memory, zero-swap
- Malformed inputs, CPU hotplug, suspend/resume
- Counter reset, swap changes, large uptime

---

### Linux live telemetry

CPU frequency reads CPUFreq policy files with hardware-current preference and
scaling-current fallback, converts kHz to Hz with checked arithmetic, and
weights valid policies by represented logical CPUs. CPUFreq CPU-list values are
accepted in the kernel's range, comma-separated, and whitespace-separated
forms. Disk rates use cumulative
sector fields from top-level /sys/block/*/stat with the kernel 512-byte unit;
loop, RAM, zram, and layered devices with slaves are excluded from the
accounting set. Network counters use /proc/net/dev and sysfs speed, state,
flags, and master membership. Slaves are not added to their master, down links
do not add capacity, and loopback is detail-only for capacity.

An unreadable or unparseable `flags` file leaves loopback status *unknown*, and
an unknown interface is **not** an aggregate member. Defaulting the failed read
to `0` classified it as a non-loopback member, and since `lo` has no `master`
symlink that folded loopback traffic into the fleet-wide aggregate on any host
where `/proc/net/dev` is readable but sysfs is masked, unmounted, or `EACCES`.
The record still publishes, reporting `is_loopback: false` — the value the
source could not disprove — and `aggregate_member: false` alongside it, which is
a combination the validator accepts. macOS (`macos/ffi.rs`) and Windows
(`windows/mod.rs`) derive loopback from native flags and cannot fail open.

**Tunnel and virtual adapters are excluded from the aggregate on every
platform.** Linux drops a slave (an interface with a `master`
symlink), which also removes VPN/VLAN members of a bond or bridge, and reads
`/sys/class/net/<if>/type` to exclude known tunnel/pseudo ARPHRD types
(`PPP`, `TUNNEL`, `TUNNEL6`, `LOOPBACK`, `SIT`, `IPGRE`, `IP6GRE`, `NONE`,
`VOID`). Windows `MIB_IF_ROW2.Type` (`IF_TYPE_PPP`,
`IF_TYPE_SOFTWARE_LOOPBACK`, `IF_TYPE_TUNNEL`) and Darwin/FreeBSD
`if_data.ifi_type` (`IFT_PPP`, `IFT_TUNNEL`/`IFT_GIF`/`IFT_ENC`, `IFT_STF`,
`IFT_PFLOG`/`IFT_PFSYNC`, WireGuard, and — on Darwin — `IFT_OTHER`, which is
what `utun*` reports) apply the same exclusion. Every membership decision is
exclusion-based on a closed set of known tunnel/pseudo types, so an unrecognised
type stays a member; a missing or unreadable Linux `type` file also leaves the
interface a member. This matters for the denominator as well as the numerator: the
directional capacities are summed from the same rows, so counting a tunnel's
encapsulated frames next to its underlay inflated the capacity that the
utilization is measured against.

**Malformed records are skipped per record, never per collection.** A mount
point or filesystem type that is not valid UTF-8 drops that one macOS drive, not
every drive; an interface name that is not valid UTF-8 drops that one interface,
not the whole `getifaddrs` list; an invalid UTF-16 logical-drive record drops
that one Windows drive rather than aborting the enumeration. Linux decodes mountinfo and `/proc/net/dev` records line-by-line
from raw bytes and skips invalid-UTF-8 records while keeping the valid drives or
interfaces.
A malformed FreeBSD mount record likewise drops only that record instead of
failing the whole mount list. The `getifaddrs` list itself is owned by a scope guard
installed immediately after the success check, so every exit path — including
the per-record skips — releases it exactly once.

`logical_cores` is the kernel's count, never the process's CPU allotment.
`std::thread::available_parallelism` honours a `taskset` mask or cpuset, so a
restricted daemon would publish `logical_cores: 1` on a many-core host and
disagree with the Windows collector's `GetActiveProcessorCount` total. The
Linux collector reads `/sys/devices/system/cpu/online` through the same cpulist
grammar the CPUFreq weighting uses, falls back to the `processor` entries in
`/proc/cpuinfo` when sysfs is masked, and only then falls back to the
process-allotment probe. A caller-supplied count (`collect_identity`'s cache)
still wins outright. `logical_cores` is a required wire field that must be `> 0`,
so it cannot express "unknown" as absence; reaching the required-field floor now
means procfs and sysfs were both unreadable, which every other read in the same
sample has already ruled out.

Swap fails closed on a truncated `/proc/meminfo`. An absent `SwapTotal` (or an
absent `SwapFree`, which would fabricate full usage) is a parse error, not a
zero, because the protocol requires `swap` to be `Some(_)` whenever the `swap`
capability is asserted — so there is no representation for "could not read
swap". This is the same bar `compute_memory` sets for an absent `MemTotal`. A
genuine `SwapTotal: 0` is a real reading and still yields the zero sample.

## macOS collector

**Source:** `crates/gregg-host/src/macos/` (facade: `crates/greggd/src/collector/macos/`)

| Module | File | Purpose |
|--------|------|---------|
| `mod` | `mod.rs` | `MacOsCollector` struct, `SystemCollector` impl |
| `ffi` | `ffi.rs` | Mach FFI, sysctl, RAII HostPort, `MacNativeQueries` trait |
| `cpu` | `cpu.rs` | Mach CPU tick deltas |
| `memory` | `memory.rs` | VM page counts → memory metrics |
| `swap` | `swap.rs` | sysctl `vm.swapusage` |
| `identity` | `identity.rs` | sysctl + SystemVersion.plist |
| `normalize` | `normalize.rs` | `percent()`, `clip_identifier()` |

### FFI seam

`MacNativeQueries` trait is the test seam. Production implementation
`FfiNativeQueries` wraps:

- `mach_host_self()` — RAII `HostPort` wrapper
- `host_statistics()` — `HOST_CPU_LOAD_INFO` (CPU ticks)
- `host_statistics64()` — `HOST_VM_INFO64` (VM page counts)
- `host_page_size()` — page size. Its out-parameter is a `vm_size_t *`,
  which on Darwin is `uintptr_t` and therefore pointer-sized (`usize` on
  modern LP64 macOS). Declaring it narrower would let the kernel overwrite
  adjacent stack memory. The returned value is bounds-converted to `u64`; a
  reported zero is treated as unavailable rather than divided by.
- `sysctlbyname()` — kernel parameters
- `getloadavg()` — load averages
- `libc::getmntinfo` with `libc::statfs` — mounted filesystems (libc owns the
  Darwin ABI and selects the architecture-correct `INODE64` symbol; Gregg keeps
  no private `StatFs` layout)
- `SystemVersion.plist` — marketing version

`MockNativeQueries` provides `auto_increment_cpu` for successive-sample testing.

### CPU

Mach `HOST_CPU_LOAD_INFO` ticks: `user`, `system`, `idle`, `nice`.

```
busy = user + system + nice
total = sum(all)
usage_pct = delta(busy) / delta(total) * 100
```

No I/O wait — macOS has no aggregate equivalent. Activity Monitor's per-thread
heuristic is not comparable.

### Memory

Availability-oriented definition (matches Linux `free` semantics):

```
available = (free_count + inactive_count) * page_size
used = total - min(available, total)
```

This reports **less** used memory than Activity Monitor because inactive memory
is counted as available. Compressed memory is not treated as available.

### Swap

From `sysctl vm.swapusage`. Clamps used ≤ total. A host with no swap reports
`total = 0, used = 0, usage_pct = 0.0`. Compressed pages are reported as swap
on macOS 10.6+.

### Load averages

From `getloadavg()` — same source as `top`. Values match exactly.

### Identity

- hostname: `kern.hostname` sysctl
- os_version: `SystemVersion.plist` ProductVersion
- kernel_release: `kern.osrelease` sysctl
- architecture: `hw.machine` sysctl (`x86_64` or `arm64`)

### Drives

From `libc::getmntinfo()` with `libc::statfs`. Requires `MNT_LOCAL` (implicit
network exclusion) plus `MNT_DONTBROWSE == 0`, non-empty mount,
`fstype != devfs/autofs`, positive block size, and
`total > 0 && free ≤ total && avail ≤ total`; identity is `fsid.0:fsid.1`
read from the opaque `fsid_t` value. APFS container free space is shared, not
unique per volume.

### Capabilities

```rust
MetricCapabilities { cpu_iowait: false }
MetricCapabilitiesV2 { cpu_iowait: false, load_average: true, swap: true, memory_commit: false }
```

Swap comes from `vm.swapusage`, so the explicit v2 override reports
`swap: true` (meaningful native swap accounting); Linux/macOS mirror the
`capabilities_v2()` default values with explicit overrides, only Windows differs.

### Tests

- Mock-based tests using `MockNativeQueries` for deterministic arithmetic
- Native FFI smoke tests (macOS-only): CPU, VM, swap, load, identity, drives
- Sleep/wake transitions, recovery, unbounded growth

---

Live disk records use IOKit block-storage statistics and stable registry-entry
identities. Network records prefer `NET_RT_IFLIST2` / `if_msghdr2` 64-bit
counters and `ifi_baudrate` with heterogeneous message walking (common
route-message prefix first, `if_msghdr2` size only for `RTM_IFINFO2`, shorter
unrelated records skipped by their own length), plus a correctly typed
`getifaddrs` / `if_data`
32-bit fallback for older or unsupported hosts; legacy counter wraps
re-baseline through the shared rate helper without spikes. Optional
drive/network/disk-I/O source failures log once per availability transition
with family and error context instead of warning per sample. Current CPU
frequency remains unavailable because no supported public unprivileged source
was found.

## Windows collector

**Source:** `crates/gregg-host/src/windows/` (facade: `crates/greggd/src/collector/windows/`)

| Module | File | Purpose |
|--------|------|---------|
| `mod` | `mod.rs` | `WindowsCollector` struct, `SystemCollector` impl |
| `source` | `source.rs` | `WindowsSource` trait, `NativeWindowsSource` (prod), `Mock` |
| `cpu` | `cpu.rs` | `GetSystemTimes` delta percentages |
| `memory` | `memory.rs` | `GlobalMemoryStatusEx` |
| `commit` | `commit.rs` | `GetPerformanceInfo` (commit charge) |
| `identity` | `identity.rs` | `GetComputerNameExW`, `RtlGetVersion` |

### FFI seam

`WindowsSource` trait is the test seam. Production implementation
`NativeWindowsSource` wraps:

- `GetSystemTimes` — CPU kernel/idle/user times
- `GlobalMemoryStatusEx` — physical memory
- `GetPerformanceInfo` — commit charge
- `GetActiveProcessorCount` / `GetActiveProcessorGroupCount` — topology
- `GetComputerNameExW` — hostname
- `RtlGetVersion` — OS version
- `GetLogicalDriveStringsW`, `GetDriveTypeW`, `GetDiskFreeSpaceExW` — drives

`MockWindowsSource` provides `auto_increment_cpu` for deterministic testing.

### CPU

`GetSystemTimes` returns cumulative `idle`, `kernel` (includes idle), `user`.

```
total = kernel + user
busy = total - idle
usage_pct = delta(busy) / delta(total) * 100
```

Note: Windows kernel time includes idle time, unlike Linux.

### Memory

From `GlobalMemoryStatusEx`:

```
available = min(available, total)   # transient counter race
used = total - available
usage_pct = used / total * 100
```

### Commit

From `GetPerformanceInfo`. Commit charge is distinct from swap:

```
used = commit_total_pages * page_size
limit = commit_limit_pages * page_size
usage_pct = used / limit * 100
```

A transient commit charge above the commit limit (pagefile resize windows,
kernel over-commit before expansion) is clamped to the limit for that sample
(`usage_pct` saturates at 100 %) instead of failing the entire collection
cycle; this also preserves the wire invariant that committed bytes never
exceed the reported limit.

### Identity

- hostname: `GetComputerNameExW(ComputerNameDnsHostname)`
- name: configured display name when supplied by daemon startup; otherwise the
  native hostname
- os_name: hardcoded `"windows"`
- os_version: `RtlGetVersion`
- kernel_name: hardcoded `"Windows NT"`
- architecture: compile target (`x86_64`/`aarch64`); processor topology only guards multi-group / >64-processor configurations

The successful `GetComputerNameExW` call reports the number of UTF-16 code
units written. The native source truncates its allocated buffer to that length
before decoding, so API padding cannot become a NUL in the published hostname.
Empty hostnames are rejected (returns error).

### Drives

From `GetLogicalDriveStringsW` + `GetDiskFreeSpaceExW`. Fixed and removable drives (`DRIVE_FIXED` and `DRIVE_REMOVABLE`) with positive capacity are candidates. Windows volume roots are case-insensitive, so case variants of one root (`C:\` / `c:\`) are collapsed before normalization; otherwise one volume would reach the wire twice and the protocol's duplicate-drive-name rule would reject the payload.

### Disk I/O

`IOCTL_DISK_PERFORMANCE` on a `\\.\PhysicalDriveN` handle, composed from its
published parts as `CTL_CODE(FILE_DEVICE_DISK, 0x08, METHOD_BUFFERED,
FILE_ANY_ACCESS)` = `0x00070020`. The handle is opened with `FILE_ANY_ACCESS`
(zero desired access), matching the control code's `RequiresFileAccess` bits
that the I/O manager checks against the handle *before* the driver sees the
request. `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` is function `0x28` and composes to
`0x000700A0` with `FILE_ANY_ACCESS` — a different request with a different
output structure, which can never populate `DISK_PERFORMANCE`. A mis-composed
code left `disk_io` empty on every host, and the collector then publishes
`disk_io: None` because the rule is "non-empty or absent", never a fabricated
zero.

### Capabilities

```rust
MetricCapabilities { cpu_iowait: false }
MetricCapabilitiesV2 { cpu_iowait: false, load_average: false, swap: false, memory_commit: true }
```

**`supports_v1_snapshot()` returns `false`** — v1 requires non-optional
load/swap which Windows cannot produce.

### Tests

- Normal delta, zero/full busy, identical counters, counter decrease
- Topology guards: multi-group, >64 processors
- Structural invariants: identity, cores, memory, warming, ready, commit
- Error propagation: cpu/memory/commit/drives
- v2 capabilities verification
- Windows foreground and SCM smokes: configured name, nonempty hostname, and
  NUL-free identity strings

---

Current frequency uses documented ProcessorInformation / CurrentMhz data. Disk
performance uses bounded direct physical-disk handles and closes each handle.
Network uses GetIfTable2 rows for InOctets, OutOctets, directional speeds,
operational state, and native loopback type. The `MIB_IF_ROW2` mirror declares
every SDK member, including the six `*Octets` fields this collector does not
read: a `#[repr(C)]` mirror that omits one shifts every member after it, so a
missing field silently renames a counter and shortens the stride used to walk the
API's own allocation. The struct size and the offsets of the members that are
read are asserted at compile time, so a divergence fails the build rather than
the numbers.

`PERFORMANCE_INFORMATION` gets the same treatment, and the *types* matter as much
as the member list: `cb`, `handles_count`, `process_count` and `thread_count` are
`DWORD`, everything else is `SIZE_T`. Widening the four counters to `usize`
misreports the size the API validates `cb` against and moves each of them by four
bytes, and the members must stay in the header's order — `PhysicalTotal` precedes
`PhysicalAvailable`. The mirror is seeded as a zeroed buffer rather than an
uninitialised one, so no member is ever read as uninitialised memory even if the
API wrote less than the whole struct. Failed optional queries are
omitted without changing core readiness.

## FreeBSD backend (Plan 136)

**Source:** `crates/gregg-host/src/freebsd/`

Explicit first post-extraction backend with its own `FreeBsdSource` /
`NativeFreeBsdSource` / `MockFreeBsdSource` seam. No generic Unix/BSD
abstraction; NetBSD/OpenBSD remain separate future backends.

| Area | Native source |
|------|---------------|
| CPU | `kern.cp_time` (user/nice/sys/intr/idle); busy excludes idle; no `iowait` mapping |
| Load | `getloadavg(3)` via libc |
| Memory | `hw.physmem` + `hw.pagesize` + `vm.stats.vm.v_{free,inactive,cache,laundry}_count`; `available = min((free+inactive+cache+laundry) * page_size, total)`. All four counters propagate a `sysctl` failure rather than defaulting to `0`, which would shrink `available` and overstate `usage_pct` — a fabricated measurement, not a missing family |
| Swap | Unsupported (truthful absence); `kvm_getswapinfo` unprivileged validation is a recorded follow-up |
| Frequency | Unsupported (no validated unprivileged source); recorded follow-up |
| Drives | `getmntinfo`/`statfs` via libc with `MNT_LOCAL` selection + shared normalization/slow-probe isolation |
| Disk I/O | Base `libdevstat` (`devstat_checkversion` gate, null-kvm `devstat_getdevs`, generation-aware — the generation header is read at native `long` width and the 64-bit byte counters at the ABI-aligned offset after `device_name`/`unit_number` with bounds checks, a generation change carried by the payload clears the disk baselines — plausibility-gated entries, shared reset-safe baselines; the layout is verified on 64-bit FreeBSD and native CI remains authority for other ABIs) |
| Network | `ifmib(4)` integer-MIB rows (`net.link.generic.system.ifcount` + `IFMIB_IFDATA` rows, sparse-tolerant, plausibility-gated, loopback detail-only). Each row is copied out of the `Vec<u8>` with `read_unaligned` before it is read, because that buffer only guarantees alignment 1 while `IfmibData` embeds `u64` counters — the same treatment the macOS collector gives its integer-struct reads. `ifmib_record` is unit tested against synthetic rows (name charset/length filtering, `IFF_UP` operational state, loopback by flag or `IFT_LOOP`, zero baudrate as unknown capacity) |

Capabilities: `cpu_iowait=false`, `load_average=true`, `swap=false`,
`memory_commit=false`, `drives/disk_io/network=true`, `cpu_frequency=false`.
Native CI proves identity/cores/CPU/memory/load/drives/network enumeration
plus disk-write activity and loopback counter-activity advancement; zero-rate
intervals remain valid. The native loopback smoke proves that the mapped
ifmib byte-counter fields are live and advance under known loopback traffic.
RX/TX semantic ordering is grounded in the field-for-field FreeBSD
`struct if_data` ABI mapping, not inferred from symmetric loopback traffic.
Full `greggd` FreeBSD service/install/release support is a later product
plan, not implied.

## Fixture files

Located in `crates/greggd/src/collector/test_fixtures/`:

40+ text files covering:
- Ubuntu x86_64 and arm64 `/proc/stat` and `/proc/meminfo`
- Container environments (cgroups-limited)
- High-memory (>128 GiB) systems
- Zero-swap configurations
- Malformed inputs (for parse error testing)
- CPU hotplug and suspend/resume scenarios
- Counter reset and swap change scenarios

## Extraction boundary (Plans 133-135 freeze and cutover)

Native collection, daemon sampling, and wire protocol have distinct owners:

- **Native collection** (`crates/gregg-host/src/`): acquisition,
  delta arithmetic, `CounterBaselines` rates with actual monotonic elapsed
  time, drive normalization/bounding, slow-probe isolation, and the typed
  `Warming`/`CounterReset`/source/parse/numeric taxonomy. No clock, cadence,
  HTTP, or schema-version decisions live here. `greggd` keeps the Gregg-owned
  `SystemCollector`/`CollectedMetrics`/`into_snapshot_pair` facade with
  `HostCollector`/`HostSample` underneath; there is no `collector/freebsd`
  adapter in the daemon (FreeBSD is `gregg-host`-only).
- **Daemon sampler** (`crates/greggd/src/sampler.rs`): cadence, wall-clock
  timestamps, readiness (`Warming`/`CounterReset` never fail; hard failures
  fail and preserve the last snapshot), v1/v2 conversion dispatch, and
  publication. It never triggers collection outside its cadence.
- **`gregg-protocol`**: schema types, JSON shapes, validation, and status
  codes. The collector never imports wire constants for behavior; v1/v2
  mapping stays in `greggd`.

Frozen by Plan 133 and preserved through the Plan 135 cutover (see
`crates/greggd/src/collector/compat_freeze.rs` for the characterization suite
and `crates/gregg-host/` for the reusable implementation):

- `SystemCollector`, `CollectedMetrics` (+ `into_snapshot*` pair) stay
  Gregg-owned in `greggd`; `CollectError`/`CollectErrorKind`,
  `clamped_usage_pct`/`finalize_percentage`, `CounterBaselines`,
  `DriveCandidate`/`normalize`, and `DriveRefreshCache` are re-exported
  from `gregg-host` at the same `greggd::collector` paths. Platform
  `linux`/`macos`/`windows` modules are compatibility facades: production
  sampling delegates to `gregg-host`, with Gregg-owned v1/v2/capability
  mapping in the adapter.
- Linux/macOS v1+v2 with `cpu_iowait`/`load`/`swap` flags as documented
  above; Windows v2-only with `memory_commit`.
- `drives: None` (unavailable) vs `Some(empty)` (successful empty) vs
  last-success retention; optional disk/network/frequency absence never
  fails core readiness; `Instant::now()` stays at the existing
  disk/network collection boundary until Plan 135 qualification.
