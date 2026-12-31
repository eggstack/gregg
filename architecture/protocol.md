# Protocol schema

This document captures the versioned wire contract implemented by
`gregg-protocol` and the compatibility rules that govern additive changes
within each version.

The authoritative description lives in the rustdoc on each public type and
constant in [`crates/gregg-protocol/src/lib.rs`](../crates/gregg-protocol/src/lib.rs).
This file is a higher-level summary intended for cross-platform contributors
and reviewers.

## Schema versions

### Version 1

Version 1 is the original wire format for Linux and macOS daemons. It
carries required load averages and swap metrics, with a single capability
flag for CPU I/O wait.

### Version 2

Version 2 extends the protocol with explicit capability flags for load
average, swap, and memory commit. This allows the protocol to truthfully
represent Linux, macOS, and Windows metric differences without fabricating
unsupported values.

Key differences from v1:

- `load`, `swap`, and `commit` are `Option` fields with capability flags.
- `MetricCapabilitiesV2` has four flags: `cpu_iowait`, `load_average`,
  `swap`, and `memory_commit`.
- Windows can report `commit` without fabricating load or swap.
- `/v2/status` uses a flat `StatusPayloadV2` wrapper with optional `drives`,
  current CPU frequency, disk-I/O throughput, and network telemetry.
  The wrapper preserves source compatibility for public Rust code that uses
  `StatusSnapshotV2` struct literals while keeping the JSON shape flat.
- Clients prefer v2 but fall back to v1 on 404 Not Found.

## Carried values

Every snapshot carries:

- `schema_version: u16` — schema major. Currently `1` or `2`. Any
  non-matching value is rejected by validation.
- `observed_at_unix_ms: u64` — Unix epoch in milliseconds when the counters
  were sampled.
- `sample_interval_ms: u64` — sampling cadence used to derive percentages;
  validation accepts values from 1 ms through 24 hours.
- `capabilities` — per-metric support flags. A `false` flag means the metric
  is unsupported on this platform; servers must report `None` (null) for
  unsupported values rather than zero. V2 payloads must include all four
  capability keys; omitted keys are not treated as explicit `false`.
- `system: SystemIdentity` — name, hostname, OS name and version, kernel
  name and release, architecture. Fields are transported separately so the
  TUI can degrade by width priority.
- `cpu` — `logical_cores: u32`, `usage_pct: f32` (delta-derived,
  not instantaneous), `iowait_pct: Option<f32>`.
- `memory` — `used_bytes: u64`, `total_bytes: u64`, `usage_pct: f32`.

V1 additional required fields:
- `load: LoadAverage` — one-, five-, fifteen-minute averages as `f32`.
- `swap: SwapMetrics` — same shape as memory; `usage_pct` is `0.0` when
  `total_bytes == 0`.

V2 additional optional fields:
- `load: Option<LoadAverage>` — `None` when `capabilities.load_average` is
  `false`.
- `swap: Option<SwapMetrics>` — `None` when `capabilities.swap` is `false`.
- `commit: Option<CommitMetrics>` — Windows commit charge; `None` when
  `capabilities.memory_commit` is `false`.

The flat v2 payload additionally carries these additive optional fields:

- `cpu_frequency_hz: Option<u64>` — host-level current frequency in Hz;
  zero is invalid and formatted units never cross the wire.
- `disk_io: Option<DiskIoPayload>` — daemon-selected aggregate read/write
  bytes per second plus bounded stable device records. The aggregate is not
  derived by the client from potentially overlapping display rows.
- `network: Option<NetworkPayload>` — directional aggregate receive/transmit
  bytes per second and optional directional capacities in bits per second,
  plus bounded interface records. `aggregate_member` is daemon-selected;
  clients do not rediscover topology. Loopback may appear in detail but may
  not be an aggregate member.

All disk and network rates are integer bytes per second. Missing capacity does
not remove throughput, but makes that direction unavailable for utilization.
Utilization is `max(rx_bits / rx_capacity, tx_bits / tx_capacity)`, clamped to
`0..=100`, so full-duplex traffic cannot exceed 100% merely by combining both
directions.

V2 status may also carry `drives: Option<Vec<DriveMetrics>>`. Each record has
an owned display `name`, `used_bytes`, `total_bytes`, and optional
`available_bytes`. `used_bytes` is derived from total filesystem free space;
`available_bytes`, when present, is the amount allocatable to the daemon or
service identity. Reservations or quotas can make used plus available less
than total. Older v2 daemons omit the field and clients use
`total_bytes - used_bytes` as a compatibility fallback. The list is
bounded to 32 entries and names to 512 UTF-8 bytes. A missing or null field
means unavailable/legacy; an empty list means successful enumeration with no
eligible filesystems. The daemon does not serialize aggregate totals or
percentages; the client derives them with checked arithmetic. A maximum-bound
valid payload — every collection at its cap, with full-length names and ids — is
tested against the client's response-body cap: it measures 111_465 bytes, so the
cap is 256 KiB. The cap is a hostile-input ceiling, not a wire-format limit, and
it has to clear the maximum valid payload: a daemon that is entirely within
these bounds must not be shown as offline for being well-formed.

Percentages are reported in the closed interval `0.0..=100.0`. Values
outside that interval — and `NaN` / `±∞` — are rejected by validation.
macOS has no Linux-equivalent aggregate CPU I/O-wait accounting; it sets
`capabilities.cpu_iowait = false` and `cpu.iowait_pct = null`. The TUI
renders this distinction rather than treating it as zero.

## Health response

The daemon exposes health endpoints that distinguish three states:

- `Ready` — the daemon has a valid cached snapshot.
- `Warming` — the daemon is alive but the first counter delta is not yet
  available. No snapshot is included.
- `Failed` — the native collector reported an error. No snapshot is
  included. The response carries a coarse `HealthCategory` and a short
  human-readable message. Wire responses never embed filesystem paths,
  internal error chains, or platform-private structures.

Version-specific health responses (`HealthResponse` for v1,
`HealthResponseV2` for v2) carry the corresponding schema version and
snapshot type. A v2 health response cannot accidentally embed a v1
snapshot. The infallible `failed()` constructors (`HealthResponse::failed`,
`HealthResponseV2::failed`) always emit a wire-valid pair: a `Warming`
category is normalized to `CollectorFailure` because a `failed`+`warming` pair
violates the deserializer allowlist. `try_failed` stays strict and rejects
`Warming` instead of normalizing it.

## Validation

Validation is intentionally separate from serde deserialization. Adding
fields that serde does not know about must not change the strictness of
validation for fields that serde does know about, so callers can use
`serde_json::from_slice` and then call `validate()` explicitly.

Serde deserialization necessarily allocates owned identity and drive-name
strings before semantic validation can reject oversized values. The protocol
crate therefore does not promise a serde-level per-string allocation limit;
callers deserializing untrusted bytes directly must bound the input first.
The shipped HTTP client enforces its response-body limit before invoking
serde.

### V1 validation

`StatusSnapshot::validate()` returns `Ok(())` or `Err(Vec<ValidationViolation>)`.
Each violation carries a field path and a `ViolationKind`. The current kinds
are:

- `UnsupportedSchemaVersion { found: u16 }`
- `ZeroNotAllowed` (for `observed_at_unix_ms`, `sample_interval_ms`,
  `cpu.logical_cores`, plus `memory`/`swap.total_bytes == 0` with nonzero
  used/usage)
- `SampleIntervalOutOfRange` — `sample_interval_ms` exceeds 24 hours
- `PercentageNotFinite`
- `PercentageOutOfRange`
- `LoadValueOutOfRange`
- `UsedExceedsTotal` (memory or swap)
- `IowaitCapabilityMismatch`
- `InvalidIdentityField` — identity string is empty or whitespace-only,
  contains NUL, or exceeds 512 UTF-8 bytes

### V2 validation

`StatusSnapshotV2::validate()` returns `Ok(())` or
`Err(Vec<ValidationViolationV2>)`. In addition to v1 kinds, v2 adds:

- `AvailableExceedsTotal` — `available_bytes` exceeded `total_bytes`
- `LoadCapabilityMismatch` — load presence disagrees with capability
- `SwapCapabilityMismatch` — swap presence disagrees with capability
- `CommitCapabilityMismatch` — commit presence disagrees with capability
- `EmptyDriveName` — drive name is empty, whitespace-only, or NUL-padded
- `DriveNameTooLong` — drive name exceeds 512 UTF-8 bytes
- `TooManyDrives` — more than 32 drive entries

The base v2 contract has 16 violation kinds (9 from v1 + 7 additional);
live-metrics validation adds 20 structured kinds (`CpuFrequencyZero`,
`CpuFrequencyExceedsMaximum`, `TooManyDiskIoDevices`, `DiskIoIdInvalid`/`TooLong`,
`DiskIoNameInvalid`/`TooLong`, `DuplicateDiskIoId`, `DuplicateDriveName`,
`UnknownDriveAssociation`, `TooManyNetworkInterfaces`,
`NetworkInterfaceIdInvalid`/`TooLong`, `NetworkInterfaceNameInvalid`/`TooLong`,
`DuplicateNetworkInterfaceId`, `ZeroCapacity`, `CapacityExceedsMaximum`,
`LoopbackAggregateMember`, `RateExceedsMaximum`, plus identity/collection
bounds), for 36 `ViolationKindV2` variants total.

The additive live-metrics validation extends this with bounded collection and
string checks (disk/net IDs and names reject NUL and blank values; drive names
reject blank and NUL-padded labels), duplicate-ID checks, positive and bounded
CPU frequency/capacity checks (`MAX_CPU_FREQUENCY_HZ` = 2^34 Hz,
`MAX_CAPACITY_BITS_PER_SEC` = 2^48 bps, rejected as
`CpuFrequencyExceedsMaximum`/`CapacityExceedsMaximum` instead of clamped),
plausible aggregate throughput (`MAX_RATE_BYTES_PER_SEC` = 1 TiB/s, rejected
as `RateExceedsMaximum` instead of clamped), and the loopback
aggregate-member invariant. It does not require aggregate
rates to equal the sum of detail records.

Duplicate detection uses hash sets, not pairwise scans, so an
attacker-sized collection is validated in linear time. Every entry is still
validated individually after the `TooMany*` bound fires, so diagnostics for
the excess entries are preserved. A disk-I/O `drive_name` association is
required to match a payload drive whenever `drives` is `Some` (an empty
`Some([])` makes any association dangling); only `drives: None`
(unavailable/legacy) skips the check. A drive with `total_bytes == 0` is a
legitimate empty or placeholder volume and is only rejected when it also
claims non-zero `used_bytes`/`available_bytes`, matching memory/swap/commit.

V2 validation rejects capability/value contradictions in both directions
(`false` requires `None`, `true` requires `Some`; `None` + `true` is rejected —
warming uses the health endpoints, not a status `None`):
- `cpu_iowait == false` requires `iowait_pct == None`
- `load_average == false` requires `load == None`
- `swap == false` requires `swap == None`
- `memory_commit == false` requires `commit == None`

## Compatibility policy

Within each schema version:

- Unknown additive JSON fields are ignored by default.
- Required v1 fields remain required unless explicitly changed to optional
  under an additive compatibility decision.
- The client rejects unsupported schema majors per host rather than
  terminating the entire TUI.
- Capability flags control interpretation of optional metrics.
- V1 and v2 types coexist in the same release without breaking downstream
  source compatibility.

Breaking schema changes require a new schema major and explicit migration
handling.

## Compatibility fixtures

Canonical fixtures live at:

### V1
- `crates/gregg-protocol/tests/fixtures/linux-v1.json`
- `crates/gregg-protocol/tests/fixtures/macos-v1.json`
- `crates/gregg-protocol/tests/fixtures/health-ready-v1.json`
- `crates/gregg-protocol/tests/fixtures/health-warming-v1.json`
- `crates/gregg-protocol/tests/fixtures/health-collector-failure-v1.json`

### V2
- `crates/gregg-protocol/tests/fixtures/linux-v2.json`
- `crates/gregg-protocol/tests/fixtures/macos-v2.json`
- `crates/gregg-protocol/tests/fixtures/windows-v2.json`
- `crates/gregg-protocol/tests/fixtures/health-ready-v2.json`
- `crates/gregg-protocol/tests/fixtures/live-metrics-v2.json`

These fixtures deserialise into the corresponding types, validate cleanly,
and re-serialise value-stable (key-order-independent JSON equality). The v2
Windows fixture demonstrates the
`memory_commit: true` / `commit: Some(...)` pattern with no load or swap.
The v2 macOS fixture demonstrates `load_average: true` and `swap: true`,
with load and swap populated (from `getloadavg` and `vm.swapusage`) and
iowait absent per the native collector capabilities.

## Collector contract

The shared `SystemCollector` trait lives in
`crates/greggd/src/collector/mod.rs`. It exposes five methods:
`identity()`, `sample()`, `capabilities()`, `capabilities_v2()`, and
`supports_v1_snapshot()`. `sample()` returns a `CollectedMetrics` value.

`CollectedMetrics` is a daemon-internal normalised sample. It maps
losslessly to both `StatusSnapshot` (v1) and `StatusSnapshotV2` (v2) once
the daemon stamps `observed_at_unix_ms` and `sample_interval_ms`. One
native sample produces both wire representations without duplicate
collection.

The Linux implementation lives behind `cfg(target_os = "linux")` and
reads procfs/sysfs only. No external commands are executed. The macOS
implementation lives behind `cfg(target_os = "macos")` and uses Mach
host statistics and sysctl APIs through a contained FFI module. The
Windows implementation lives behind `cfg(target_os = "windows")` and
uses native Windows APIs (`GetSystemTimes`, `GlobalMemoryStatusEx`,
`GetPerformanceInfo`, `GetComputerNameExW`, `RtlGetVersion`) through
raw `extern "system"` FFI. No external commands are executed.
Native acquisition lives in `gregg-host` (`linux/`/`macos/`/`windows/` plus
`freebsd/` for host-only coverage); `greggd` keeps the Gregg-owned
`SystemCollector` facade with `HostCollector` underneath. Full `greggd`
remains Linux/macOS/Windows; FreeBSD is `gregg-host`-only.

For collector semantics and acceptance criteria, see the
collector phase plans under [`plans/`](../plans/).

## Sampler and HTTP server

The sampler owns cadence and clock. It periodically calls the collector,
computes deltas, and produces immutable v1 and v2 status values, including
the flat v2 `StatusPayloadV2` drive wrapper, that are cached by the HTTP server. The HTTP server serves these cached
snapshots and never triggers metric collection. This separation ensures
collection cadence is decoupled from request handling.

## Client polling

The client implements v2-first/v1-fallback negotiation:

1. Request `/v2/status`.
2. If v2 succeeds (200 OK), validate and use the v2 snapshot.
3. If v2 returns 404 Not Found, fall back to `/v1/status`; this is the only fallback condition.
4. If v2 returns malformed, invalid, or wrong-schema data, report the error without
   falling back.
5. If v2 returns warming/failure (503), represent that state without
   falling back.

On Windows, step 3 is not reachable because `/v2/status` is always
available. The daemon serves 503 for v1 when the collector does not
produce a v1 snapshot (the Windows path). Clients always use v2 on
Windows.

Both v1 and v2 snapshots are normalized into an internal
`NormalizedSnapshot` type that the state reducer and TUI consume. This
eliminates version-branching throughout the rendering code. V1 and legacy v2
normalization sets CPU frequency, disk I/O, and network telemetry to `None`;
new v2 values are copied into client-owned normalized structures without
formatting. The pure network helper evaluates directional capacities
independently and returns no percentage when neither direction has a valid
capacity.
Normalized drive records preserve source order and exact names. Duplicate
drive-name checks and disk-I/O device-to-drive associations compare names
with exact string equality (never trimmed), and the protocol validator and
host-side deduplication use the same exact keys. `aggregate_drives` owns the
used/total/available/percentage calculation: it skips invalid or overflowing
individual drives (zero total, used above total, available above total, or an
addition that would overflow) and aggregates the remaining valid drives,
returning no aggregate only when none is valid or the summed total is zero.
Live disk-I/O and network aggregates are daemon-provided and remain separate
from their detail lists; the client does not sum overlapping records or
rediscover network topology. Formatting (`GHz`, `MiB/s`, and percentage
text) remains in the renderer layer.

## Scheduler observability routes

Two additive, read-only routes expose the maintenance scheduler. They are
deliberately **not** merged into `/v2/status`: metrics are polled at a high
cadence while history carries bounded command output, so merging them would
make every ordinary metrics poll materially larger.

~~~text
GET/HEAD /v2/scheduler            -> SchedulerSummaryV2
GET/HEAD /v2/scheduler/history    -> SchedulerHistoryV2
~~~

| Property | Value |
| --- | --- |
| Methods | `GET` and `HEAD` only; any other method is `405` |
| Unknown paths (including `/v2/scheduler/run`, `/v2/scheduler/jobs`) | `404` |
| Daemon with no configured jobs | `200` with a valid empty document |

Both routes are validated by `validate_summary` / `validate_history`, which
return structured `ValidationViolationScheduler` entries rather than serde
errors. Kinds: `UnsupportedSchemaVersion`, `TooManyJobs`, `TooManyRecords`,
`FieldTooLong` (job name and schedule **JSON-escaped** byte bounds), `EmptyJobName`,
`NonFiniteLoad`, `InconsistentLoadDecision`, `ConflictingChildStatus` (a child
outcome may not carry both `exit_code` and `signal`), `RunningTimestampMismatch`
(`running_since_unix_ms` is present exactly on a `running` row),
`PendingTimestampMismatch` (`pending_since_unix_ms` is absent on `idle` and
present on `waiting_for_slot`/`load_high`/`load_unavailable`; a `running` row
may carry either value), `StatusWithoutChild`, `DurationWithoutChild`,
`NonMonotonicSequence`,
`DuplicateJobName`, `TimestampOutOfRange`, and `UnknownLoadWindow`.
`InconsistentLoadDecision` covers a load-deferred row with no gate, a
`load_high` row without a finite observed reading **strictly above** its
threshold, a `load_unavailable` row with an observed reading, a deferred row
marked running, and `next_retry_unix_ms` on a non-deferred row; retained gates
on idle/running/slot-waiting rows are valid. **A job name must be non-empty on
both routes** (`EmptyJobName`).
This is a separate rule from the byte bound and not reachable through it —
`""` is within any length limit — because the client keys cron rows by job name
and skips an empty one, so an empty name would silently drop published
records. The kind mirrors v2's `EmptyDriveName` for the same reason: an empty
string is inside the bound, not over it.
| Pre-feature daemon | `404`, which a client reads as *scheduler observability unsupported* |
| Mutation | none: no create/edit/delete/start/cancel route exists |

**Summary** carries per job: operator-facing name, configured schedule, next
civil occurrence, an explicit live `state`, the optional load gate with its
window/threshold/observed reading, pending-since while pending, next retry
while load-deferred, running-since while running, and the most recent terminal
result summary. The `last` summary is what lets a frontend show a job's last
result without fetching history.

**History** carries the retained terminal records, each with the scheduler-
lifetime `sequence`, the scheduled occurrence, the start time when a child
ran, the terminal time, delay, duration, coalesced indicator, exit code and
Unix signal when meaningful, and independent bounded stdout/stderr tails with
their own `truncated` flags.

### Live-state vocabulary

`idle` | `waiting_for_slot` | `load_high` | `load_unavailable` | `running`

`load_unavailable` is validated to carry no `observed` reading, so a warming,
failed, or missing load source can never be rendered as a zero or a low load.
`waiting_for_slot` is distinct from both load-deferred states so a job waiting
for the single global child slot is never mislabelled as load-delayed.

### Terminal-outcome vocabulary

`success` | `failed` | `spawn_failed` | `wait_failed` | `load_expired` |
`cancelled`

Validation rejects an `exit_code`, `signal`, `started_unix_ms`, or
`duration_ms` on any outcome that never ran a child, so an expired or
failed-to-start occurrence cannot masquerade as an executed one. `cancelled` is
reserved: greggd clears memory-only history at exit, so a remote client may
never observe the final occurrence of a scheduler lifetime.

### Identity and deduplication

A record's dedup identity is the pair `(SchedulerEpochV2, sequence)`. The epoch
is a `started_at_unix_ms` plus an FNV-1a `nonce` over the process id, start
time, and a process-lifetime counter — dependency-free, and distinct for two
restarts in the same millisecond. It is a deduplication aid, never an
authentication token. The summary's `history_revision` changes **only** when
retained terminal history changes, so a live transition such as a job moving to
load-delayed does not force a client history refetch. With retention disabled
(`0`), a terminal occurrence still advances `sequence` but `history_revision`
stays unchanged because nothing was retained.

### Bounded resources

~~~text
MAX_SCHEDULER_JOBS               64      (mirrors the daemon's MAX_JOBS)
DEFAULT_SCHEDULER_HISTORY_LIMIT   5      per-job retained records
MAX_SCHEDULER_HISTORY_LIMIT      10      hard per-job maximum
MAX_SCHEDULER_OUTPUT_BYTES      1024      raw captured tail, per stream
MAX_SCHEDULER_OUTPUT_TEXT_BYTES  512      published text, per stream,
                                            measured in JSON-ESCAPED bytes
MAX_SCHEDULER_JOB_NAME_BYTES     128      job name, JSON-escaped UTF-8 bytes
MAX_SCHEDULER_SCHEDULE_BYTES     128      schedule, JSON-escaped UTF-8 bytes
MAX_SCHEDULER_HISTORY_BODY_BYTES  1 MiB   client cap
MAX_SCHEDULER_SUMMARY_BODY_BYTES 64 KiB   client cap
~~~

The text cap is measured in JSON-escaped bytes on purpose: `serde_json` renders
a C0 control byte as six bytes, so a naive text cap could still emit three times
that to the wire. `json_escaped_len` and `truncate_to_escaped_budget` make the
published length an exact function of the character sequence, so the maximum
history body is bounded *by construction*. The measured worst case — 64 jobs at
depth 10 with every stream filled to the escaped budget — is 832,022 bytes,
about 21% below the 1 MiB client cap, and a test pins that figure. The same
escaped-byte accounting bounds job names and schedules, so a maximal valid
64-job summary serializes under the 64 KiB summary cap by construction (pinned
by `maximal_valid_summary_serializes_inside_the_body_budget`).

### Security boundary

Scheduler output is more sensitive than CPU or memory telemetry. The configured
`greggd` HTTP listener is unauthenticated, so **any principal that can reach it
can read job output** through `/v2/scheduler/history`. Command `argv` and
working directory are never published — the job name and schedule are enough to
identify a job — and output is bounded before serialization, but the trust
model is the existing private-LAN model. This line adds no authentication, TLS,
tokens, or per-client ACL.

## Platform-specific endpoint behavior

The daemon always exposes all five metrics routes (`/`, `/v1/status`,
`/v2/status`, `/healthz`, `/v2/healthz`) plus the two additive scheduler
routes below. On platforms where a
truthful v1 snapshot cannot be produced, the v1 endpoint returns
`503 Service Unavailable` with a v1 health response:

- **Windows**: v1 is unsupported because load, swap, and CPU I/O-wait
  are absent and cannot be represented as non-optional zero values.
  `/v1/status`, `/`, and `/healthz` return 503 with a failed
  `HealthResponse` in the `NotServing` category and a stable unavailable
  message. Clients should prefer `/v2/status` on Windows.
- **Linux/macOS**: Both v1 and v2 return 200 OK when ready.

The client polling logic (`v2-first, v1-fallback on 404`) handles
mixed-version fleets correctly: a Linux daemon serves v2 (200), and
a Windows daemon serves v2 (200) while v1 returns 503.

### Live-metrics compatibility matrix

The additive fields are intentionally independent of the base snapshot:

| Peer daemon | Client result |
| --- | --- |
| v1-only | v2 request receives 404, v1 fallback succeeds; live fields stay absent |
| pre-feature v2 | v2 succeeds with legacy drives when present; omitted live fields stay absent |
| current v2 | each available live family is normalized independently |

The client and renderer consume normalized optional values rather than branching
on wire version. In a mixed fleet, NET becomes a fleet-wide row/column only
when at least one online system supplies network telemetry; older systems show
unavailable in that aligned position. Unknown additive JSON fields are ignored
by older v2 clients, preserving the old-client compatibility contract.

CPU frequency is a current OS-reported value, not a base/max frequency claim.
Disk `R/s`/`W/s` and network `Rx/s`/`Tx/s` are byte rates. Disk capacity and
disk-I/O accounting remain separate. Network utilization compares Rx and Tx
independently with their directional capacities and takes the maximum; it does
not sum full-duplex directions. Loopback can remain in interface detail but is
never an aggregate-capacity member. Daemon-version transport remains deferred.
