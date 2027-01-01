# Workspace and crate boundaries

The repository is a Cargo workspace with five members under `crates/`
(three user-facing plus two shared libraries):

```text
crates/gregg-protocol    library    versioned wire types and compatibility rules
crates/gregg-update      library    shared binary-first self-update mechanics (internal, Plan 104)
crates/gregg-host        library    native host telemetry (Linux/macOS/Windows/FreeBSD, rate math, slow probe)
crates/greggd           bin + lib  Linux/macOS/Windows metrics daemon + service-management CLI (lib exposes the collector for integration tests)
crates/gregg            lib + bin (+ lock_helper test helper)  endpoint-management CLI + polling/state engine + Ratatui TUI
```

The `gregg` client compiles and runs natively on Windows x86-64, Linux, and macOS. The `greggd` daemon compiles and runs on Linux, macOS, and Windows x86-64. `gregg-host` additionally carries a FreeBSD backend (Plan 136), qualified on FreeBSD CI; the full `greggd` product remains Linux/macOS/Windows.

## Dependency direction

```text
gregg-protocol  ◄── greggd
gregg-protocol  ◄── gregg
gregg-host      ◄── greggd
gregg-update    ◄── greggd
gregg-update    ◄── gregg
```

Allowed:

- `gregg-protocol` depends only on narrow serialization and error crates.
- `gregg-host` is runtime-neutral and protocol-neutral; native collectors
  (`linux/macos/windows/freebsd/`), shared rate math (`src/rate.rs`), and
  the `DriveRefreshCache` slow probe. Never depends on app crates, service
  managers, or the protocol; re-exported via `greggd::collector`.
- `gregg-update` depends only on transport/staging/replacement crates
  (`serde_json`, `thiserror`, `sha2`, `self-replace`, `tempfile`); no
  protocol, TUI, EggPool, or service-manager concepts.
- `greggd` and `gregg` may each depend on `gregg-protocol` and `gregg-update`; `greggd` additionally depends on `gregg-host`.

Forbidden:

- `gregg-protocol` depending on any other workspace crate.
- `gregg-host` depending on either application crate, on service-manager
  concepts, or on the wire protocol.
- `gregg-update` depending on either application crate, on service-manager
  concepts, or on the wire protocol.
- `greggd` depending on `gregg`, or vice versa.
- Sharing implementation code through `gregg-protocol` to avoid creating a new
  internal module in the consuming crate.

## Internal module boundaries

Within each binary crate, the following are kept separate:

- Native collection is distinct from sampling and HTTP serving.
- Service management is distinct from the foreground daemon process.
- Client polling is distinct from application-state reduction.
- The renderer reads state; it does not perform I/O or mutate polling internals.
- Platform-specific code remains under narrow `cfg(target_os = ...)` modules.
- Self-update mechanics live once in `gregg-update`; `gregg` adapts CLI
  outcomes and `greggd` coordinates daemon activation/restart around the
  shared prepare/replace calls. Neither application crate keeps copied
  version/target/asset/download/checksum/staging helpers.

## Collector module boundary

Native telemetry lives in `gregg-host` (`src/linux/`, `src/macos/`,
`src/windows/`, `src/freebsd/` plus shared `src/rate.rs` and
`src/slow_probe.rs`). The daemon's thin adapters live under
`crates/greggd/src/collector/` (`linux`/`macos`/`windows` only; there is no
`collector/freebsd` adapter — FreeBSD coverage is `gregg-host`-only on
FreeBSD CI). Platform-specific
collectors are `cfg(target_os = ...)`-gated and share the `SystemCollector` trait
defined in `collector/mod.rs` (re-exporting `gregg_host::DriveRefreshCache`). Only one platform module is compiled per target.

## HTTP server module

The daemon uses EggServe 0.5's direct H1 runtime (`eggserve-server = "0.5.4"`)
and canonical transport values from `eggserve-primitives = "0.2.6"`; it does
not depend on EggServe core/static compatibility crates or direct Hyper. The
server lives under `crates/greggd/src/server/` and serves seven read-only
endpoints:

- `/` and `/v1/status` — return the cached v1 `StatusSnapshot` as JSON on
  Linux/macOS. On Windows they return `503 Service Unavailable` with a
  v1 health response because a truthful v1 snapshot cannot be produced
  (load, swap, and CPU I/O wait are absent). `/v1/status` is retained
  for compatibility with v1-only clients.
- `/v2/status` — returns the cached flat v2 `StatusPayloadV2` on every
  platform, including Windows. It contains the existing `StatusSnapshotV2`
  fields plus optional bounded drive records. This is the universal
  cross-platform status endpoint.
- `/healthz` and `/v2/healthz` — return readiness/health as compact JSON
  indicating `Ready`, `Warming`, or `Failed`.
- `/v2/scheduler` and `/v2/scheduler/history` — serve the daemon's separately
  published, already-serialized scheduler summary and bounded in-memory
  execution history (read-only; never merged into `/v2/status`).

The server serves cached immutable snapshots and never triggers metric
collection.

## Sampler module

The sampler lives at `crates/greggd/src/sampler.rs`. It owns the sampling cadence
and a `Clock` trait for time abstraction. The periodic sampling loop calls the
collector, computes deltas, and stamps `observed_at_unix_ms` and
`sample_interval_ms` on the resulting `StatusSnapshot`. The sampler manages the
readiness lifecycle: `Warming` until the first delta is available, then `Ready`.
On collector error the sampler transitions to `Failed`.

## Daemon entry point

The `run()` entry point in `crates/greggd/src/run.rs` wires together the collector,
sampler, HTTP server, Unix control socket, Windows SCM entry, and signal handlers (SIGTERM/SIGINT with a 10s shutdown deadline). It starts the sampler
loop, binds the HTTP listener, and performs graceful shutdown on signal receipt.

## CLI and configuration

The daemon CLI lives in `crates/greggd/src/cli.rs` and uses `clap` derive macros
for structured argument parsing. Subcommands include `run`, `stop`, `croncheck` (a bounded /v2/healthz watchdog that spawns `run` only on refusal),
`configprint`, `status`, `host`, `port`, `version`, `update` (daemon lifecycle
coordination over `gregg-update`), `uninstall [--dry-run] [--purge]`,
`startup install`/`instructions`, and
`restart` (manager-aware, factored for `update` reuse). Global `--config/-c`
selects the config file. Windows also exposes
`start` and the internal SCM `service` entry through native SCM. Unix config mutations only persist atomically; Unix service
lifecycle is owned by `src/startup/` (systemd/launchd/cron) with legacy
packaging helpers under `packaging/`.

Configuration lives in `crates/greggd/src/config.rs`. The `Config` struct is
serialized/deserialized via `serde` and `toml` with `deny_unknown_fields` to
prevent silent typo acceptance. Validation produces structured `ConfigViolation`
values rather than failing through serde. Atomic writes follow the
write-flush-rename-verify pattern.

## Client CLI and configuration

The client CLI lives in `crates/gregg/src/cli.rs` and uses `clap` derive macros.
Subcommands include `add`, `list`, `remove`, `refresh`, `edit`, `version`,
`update` (thin adapter over `gregg-update`), `uninstall [--dry-run] [--purge]`,
and `eggpool add/list/remove`. Running
`gregg` without a subcommand starts the TUI entry point (`main.rs`).

Client configuration lives in `crates/gregg/src/config/` (`model`, `store`,
`validation`, `lock`, behind the `src/config.rs` façade). It stores monitored
endpoints as `[[systems]]` entries with stable UUID v4 IDs, host, port, and
optional display name. The `ConfigStore` provides `load_or_default`,
`load_existing`, `write`, `mutate`, and `mutate_with_result` operations with
a `Mutex`-based concurrency guard plus an OS-backed cross-process file lock.
Atomic writes follow the write-flush-rename-verify pattern.

The client also supports one optional `Config::eggpool` entry through nested
`eggpool add`, `eggpool list`, and `eggpool remove` commands. Its dedicated
parser defaults to HTTP port `11300`, supports only `http` and `https`, and
stores an optional API-key environment-variable name rather than the resolved
secret. These commands perform no network or environment lookup.

Platform-specific config paths:
- Linux: `$XDG_CONFIG_HOME/gregg/gregg.toml` or `~/.config/gregg/gregg.toml`
- macOS: `~/Library/Application Support/gregg/gregg.toml`
- Windows: `%APPDATA%\gregg\gregg.toml`

Cross-process locking:
- Unix: `flock(2)` advisory lock on `<config>.lock`
- Windows: `LockFileEx` exclusive lock on `<config>.lock`
- Other targets fail the build via `compile_error!` rather than silently
  degrading to in-process-only locking (`crates/gregg/src/config/lock.rs`).

The endpoint parser lives in `crates/gregg/src/endpoint.rs`. Canonical parsing
supports IPv4, IPv6 (bracketed and bare), and DNS/mDNS hostnames with optional
ports, while rejecting URL schemes, paths, credentials, and malformed input.
`gregg add` has a separate HTTP URL convenience adapter that persists only the
normalized host and explicit port. The retained `default_port` configuration
field is not used by `gregg add`; host-only removal semantics are supported
for the `remove` command.

## Client polling and state engine

The polling engine lives in `crates/gregg/src/` and is composed of five core modules
plus normalization (`normalized.rs` for the v1/v2 UI type; `event.rs` maps keys):

- `clock.rs` — `Clock` trait for time abstraction (enables deterministic testing
  with `FakeClock`).
- `poller.rs` — `HttpClient` wrapping a long-lived `eggfetch_core::Client` with
  explicit whole-request deadline, 256 KiB decoded-body cap (must clear the
  maximum valid v2 payload), redirect
  rejection, and bounded connection pool. `PollOutcome` classifies every
  failure mode (timeout, connection refused, DNS failure, HTTP status,
  body too large, decode error, unsupported schema, invalid snapshot,
  cancelled). `PollBatch` carries a generation counter and completed
  results.
- `scheduler.rs` — `PollScheduler` produces `PollBatch`es on a configurable
  interval. Concurrency is bounded by a semaphore. Generation numbers increase
  monotonically; the state reducer rejects stale batches.
- `state.rs` — two types with two owners. `FleetState` lives in the client
  daemon and is the only reducer that consumes a network result; `AppState`
  lives in a TUI window and is the frontend render model, whose only fleet
  writer is `adopt_snapshot`. `AppState` owns the system list, selection (by
  stable `SystemId`), viewport position, independent top-level pane and Systems
  view mode, independent `d`/`n`/`c` expansion state, transient highlight, and
  generation tracking.
  Display order is online-first/offline-last while preserving configured
  relative order. Viewport helpers compute visible ranges for normal
  five-row-base entries and condensed one-row entries, with bounded selected
  drive detail rows in either view. Header rows are included in view-aware
  geometry; all paging, viewport, and layout calculations use the same
  state-aware height function. The viewport anchor and the logical selection
  both name a host, so the one fleet writer re-anchors them when that host
  fails: the dead host moves to the bottom of the list without dragging the
  window down and hiding the live hosts above it — in a pane too small to
  hold the fleet as well as in one that can.
- `action.rs` — `Action` enum for typed state transitions (selection navigation,
  page scrolling, transient view/drive expansion, resize, quit).

The `run_tui` async function in `main.rs` ensures the per-config client daemon
is running, then wires the terminal lifecycle, crossterm event stream, daemon
frame reader, state reducer, and Ratatui rendering. The TUI reads `AppState`
projections and renders without performing network or filesystem I/O; all
remote polling and the EggPool worker belong to the client daemon.

### EggPool summary client

The optional EggPool path lives in `crates/gregg/src/eggpool.rs` and is
deliberately separate from greggd polling. `EggpoolClient` owns a separate
long-lived `eggfetch_core::Client`, disables redirects, sends only
`/api/stats/summary?period=...`, and caps response bodies at 16 KiB. It accepts
only the four fixed periods (`1h`, `24h`, `7d`, `30d`) and normalizes the
required fields into `EggpoolSummary`, treating a null cache ratio and zero
streamed requests as unavailable values.

Authentication is request-local: a configured environment-variable name is
resolved immediately before constructing a sensitive Bearer header and is never
stored in an outcome, result, or debug value. Stable outcomes classify missing
credentials, HTTP status, bounded-body, decoding, semantic, timeout, and
network failures without retaining response bodies or error strings.

`spawn_worker` is the only EggPool scheduler, and the per-config client daemon
owns it (`clientd/daemon.rs`). It is created only for a configured entry, owns
at most one in-flight request, fetches on activation or period/manual refresh,
suppresses work while inactive, and ticks no faster than once per 60 seconds
while active. Generation numbers and cancellation make superseded results safe
for the reducer. Focused paused-time worker tests cover generation retention,
request-relative cadence, bounded command delivery, inactive gating, and prompt
cancellation. The frontend publishes its whole `(active, period)` intent over
the local IPC channel; the daemon reduces frontend intents order-independently
(any-active, shortest period), activates the worker when the EggPool pane is
visible, routes period/manual-refresh requests to it, applies optional results
to the fleet document without affecting greggd polling, and converges the
worker inactive when the last pane leaves. The Systems-pane `Ctrl-R` boundary
is performed by the daemon, which reloads the already-resolved client config,
reconciles stable system IDs, publishes the replacement, and polls immediately.
A full channel backpressures the explicit reload; a closed scheduler receiver
returns through the daemon/TUI error boundary. Failed reloads retain the
last-known-good state. There is no filesystem watcher or continuous hot-reload
task; CLI configuration commands use the normal read-edit-write path.

## Client TUI

The TUI lives in `crates/gregg/src/` and is composed of these modules:

- `event.rs` — key-to-action mapping consumed by `main.rs`
- `terminal.rs` — Terminal lifecycle (raw mode, alternate screen, cursor hiding)
  with panic-hook restoration on all exit paths.
- `input.rs` — Crossterm event stream adapter reading events on a dedicated
  thread and forwarding typed `Event`s through a bounded channel.
- `ui/mod.rs` — Top-level `render()` function dispatching directly on the
  active pane and delegating Systems or EggPool to small sub-modules.
- `ui/layout.rs` — Viewport computation: which systems are visible and their
  rect positions.
- `ui/system_block.rs` — five-row-base online system rendering (header +
  CPU/MEM/SWP-or-COMMIT/DISK bars), selected-system drive details, and 1-row
  offline rendering.
- `ui/condensed.rs` — fixed-tier one-row fleet rendering, condensed header and
  separator, offline/pending rows, and selected-system drive details.
- `ui/bar.rs` — Reusable ASCII usage bar renderer with width-safe arithmetic.
- `ui/text.rs` — Text formatting helpers (byte sizes, percentages, load
  averages, priority-aware header composition).
- `ui/diagnostics.rs` — Empty-config and terminal-too-small messages.
- `ui/eggpool.rs` — Pure compact pending/success/stale/error rendering for the
  optional four-value EggPool summary pane.

Rendering reads `AppState` exclusively; it performs no network or filesystem I/O.
`Pane` is independent from `SystemViewMode`; top-level cycling and
context-sensitive vertical movement are reducer actions, not a generic focus
or keymap framework. EggPool state retains only the selected period and the
latest same-period summary.
Width degradation drops lower-priority identity segments before truncating
higher-priority values. The terminal is restored on normal quit, error, signal,
and panic paths.

## Service management

Windows SCM integration lives in `crates/greggd/src/service/` (Windows-only).
Unix startup installation and manager-aware restart live in
`crates/greggd/src/startup/` (`method`, `process`, `systemd`, `launchd`,
`cron`, `state`, `install`, behind the `src/startup.rs` façade); the
bootstrap installer delegates to `greggd startup install` after placing the
binary. Legacy local-build packaging helpers remain under `packaging/` for
operator-managed installs.

- `service/windows.rs` — wraps the Windows SCM through the `windows-service`
  crate with `start_service`, `stop_service`, `delete_service`, plus a
  nonblocking one-shot Stop/Shutdown control handler.

## MSRV

The workspace declares `rust-version = "1.89"` in `[workspace.package]` and
inherits it in every member manifest. Nightly-only language or Cargo features
must not be used. The Rust toolchain pinned in `rust-toolchain.toml` is the
current stable release; CI installs the same channel so formatting and lint
behaviour stay aligned with local development.
The local release preflight and the small MSRV CI job provide the
compatibility checks.

### MSRV decision (Plan 117, September 2026): raise to 1.89

Plan 117 supersedes only Plan 105's active decision to retain Rust 1.75.
Plan 105 remains the historical record of the evidence and decision that
were correct at that time; its compatibility-pin table below is historical
policy, not an active constraint.

Raising the floor to Rust 1.89 removes the compatibility-only resolver
policy that existed solely to keep fresh resolution on Rust 1.75.
Prebuilt binaries still cover the five primary targets and need no
compiler. Source-only/fallback hosts (Linux ARMv7, Windows ARM64),
direct `cargo install` users, and downstream crates.io consumers now
require Rust/Cargo 1.89 or newer. Evidence: `cargo check --workspace
--all-targets --all-features` and the full workspace test suite pass
under Rust 1.89 on the cleaned tree, plus a disposable no-lock fresh
resolution check proving crates.io consumers are not protected only by
repository lock state.

### Dependency dispositions (Plan 117, under the 1.89 floor)

Source imports/usages are authoritative for direct dependency ownership;
`cargo tree` alone never justifies retaining a direct entry. Per-entry
outcome (`gregg` manifest unless noted):

| Entry | Source use | Disposition |
| --- | --- | --- |
| `indexmap` (+ `greggd`) | none (transitive via `toml_edit`) | REMOVE |
| `instability` | none (transitive via `ratatui`) | REMOVE |
| `unicode-segmentation` | none (transitive via `ratatui`) | REMOVE |
| `uuid` | yes (`Uuid::new_v4`) | KEEP, normalized to ordinary `version = "1"` + `v4` |
| `reqwest` | yes (Systems poller, EggPool, endpoint URL adapter) | KEEP, normalized to ordinary `version = "0.12"` (Plan 118 owns transport replacement) |
| `url` | yes (`eggpool.rs` `Url`) | KEEP, normalized to ordinary `version = "2"` |
| `idna` | none (transitive via `url`) | REMOVE |
| `idna_adapter` | none (transitive via `url`) | REMOVE |
| `hyper-rustls` | none (transitive via `reqwest`) | REMOVE |
| `quinn-proto` | none (transitive via `reqwest` HTTP/3) | REMOVE |
| `rustc-hash` | none (transitive) | REMOVE |
| `zeroize` | none (transitive) | REMOVE |
| `thiserror-compat` | none (transitive `thiserror` 2.x guard) | REMOVE |

No direct dependency is retained merely because it appears in
`Cargo.lock`. Unrelated deliberate API bounds (Clap, Windows
service-management) are untouched. `Cargo.lock` is intentionally
re-resolved under the new floor and all `--locked` repository/install
paths remain valid.

### EggFetch 0.5 registry adoption

The root and independent GUI lockfiles resolve published
`eggfetch-core 0.5.0`. The declared feature-minimal client profile remains
`standard-http1` + `tls-rustls` + `advanced-routing`, defaults disabled.
This is a registry-version update, not activation of 0.5's default hybrid
PQC provider, native roots, HTTP/3, retry, redirect or proxy features.
The ring/WebPKI trust path, pinned resolved addresses, independent
monitoring clients and existing HTTP/1 behavior remain the intended
contract. The separate SNI host does not depend on EggFetch.

### Dependency dispositions (Plan 190, eggfetch `advanced-routing`)

Plan 190 enables `eggfetch-core 0.2`'s `advanced-routing` feature in
`crates/gregg/Cargo.toml` alongside the existing `standard-http1` +
`tls-rustls`. It is an empty feature flag in eggfetch-core 0.2 whose enabled
client surface lets a request carry pinned `resolved_addresses`; Gregg uses it
solely to poll an IPv6 link-local endpoint with a zone identifier as a
zone-free HTTP URL plus an interface-scoped socket address. No new dependency
is added, and redirect/retry/Basic/proxy/json/tracing features stay off. Plans
147, 125, and 119 remain historical adoption records.

### Dependency dispositions (Plan 147, eggfetch 0.2 patch refresh)

At Plan 147 closure, `Cargo.lock` resolved published `eggfetch-core 0.2.2` while
`crates/gregg/Cargo.toml` kept the lean `version = "0.2"`,
`default-features = false`, `standard-http1` + `tls-rustls` contract. The
lockfile diff is one package version; three shared `windows-sys` requirement
edges re-resolved between already-present versions and no package was added
or removed. The 0.2.2 Rust surface Gregg uses is unchanged, so no application
source change was needed: 3xx passthrough, the absolute `Timeout.total`
body-stage mapping, the 16 KiB summary and 1 MiB EggPool status body ceilings,
Bearer redaction, and typed DNS/refused/timeout/body-limit outcomes all
regressed green, and the resolved feature graph still owns only
`standard-http1` (→ `transport-http1`, `standard-route`, `high-level-url`)
plus `tls-rustls`. The stripped fat-LTO release `gregg` remeasured at
3,806,128 bytes on the current toolchain, byte-identical before and after the
refresh (delta 0). Plans 119 and 125 remain the historical 0.1.7 and 0.2.0
adoption records. `gregg-update` remains on external `curl`; Plan 126 is not
reopened.

### Dependency dispositions (Plan 125, eggfetch 0.2 adoption)

Plan 125 moves the Plan 119 lean transport to published `eggfetch-core 0.2.0`
with the exact same feature selection (`standard-http1` + `tls-rustls`,
defaults off) in the `gregg` client only. No application source change was
needed: the 0.2.0 Rust surface used by Gregg is unchanged, 3xx responses
still pass through with no second hop, the absolute `Timeout.total`
body-stage mapping is unchanged, and the resolved feature graph still owns
only `standard-http1` (→ `transport-http1`, `standard-route`,
`high-level-url`) plus `tls-rustls`. The stripped fat-LTO release `gregg`
binary remeasured at 3,740,592 bytes, identical to the Plan 119/124 baseline
(delta 0). Plan 119 remains the historical 0.1.7 adoption record.
`gregg-update` still uses external `curl`; Plan 126 measured the eggfetch
in-process candidate and closed RETAIN CURL (+105% stripped `greggd`).

### Dependency dispositions (Plan 119, eggfetch lean profile)

Plan 119 tightens the Plan 118 `eggfetch-core 0.1.5` transport to the
published `eggfetch-core 0.1.7` lean profile (`standard-http1` +
`tls-rustls`, defaults off) in the `gregg` client only. `greggd` and
`gregg-update` gain no `eggfetch-core` dependency.

| Entry | Source use | Disposition |
| --- | --- | --- |
| `eggfetch-core` | yes (Systems poller, EggPool) | KEEP, `version = "0.1.7"` with only `standard-http1` + `tls-rustls` |
| `dashmap` | none (removed from eggfetch pool/cache ownership) | GONE from Gregg's graph |
| `eggfetch-http-connect` | none (proxy-owned, Gregg enables no proxy) | ABSENT from Gregg's non-proxy profile |
| `url` | yes (`endpoint.rs` URL adapter, `eggpool.rs` `Url`) | KEEP, ordinary `version = "2"` |

The lean profile compiles only the standard DNS → TCP/TLS → Hyper HTTP/1
route plus the high-level URL client. It intentionally does not compile
`advanced-routing`, `logical-retry`, `redirects`, `basic-auth`, `proxy`,
`http2`/`http3`, cookies, JSON, compression, multipart, or tracing, so
`ClientBuilder::follow_redirects()` no longer exists: 3xx responses pass
through directly and Gregg never issues a second-hop request. The
absolute `Timeout.total` deadline runs from logical request start through
response-body EOF, so body-stage typed timeouts map to Gregg's existing
`Timeout` outcomes. Gregg's stripped fat-LTO release `gregg` binary
remeasured at 3,740,592 bytes versus the 4,264,912-byte Plan-118 0.1.5
record (-524,320 / -12.3%; +131,120 / +3.6% above the 3,609,472-byte
pre-eggfetch reqwest record).

No direct Hyper/Rustls/transitive pins are added around eggfetch.
`serde_json` stays owned by Gregg; eggfetch's optional `json` feature is
not enabled.

### Dependency dispositions (Plan 118, eggfetch consolidation)

Plan 118 replaces the Plan 117 `reqwest` transport with feature-minimal
`eggfetch-core 0.1.5` (`http1` + `tls-rustls`, defaults off) in the
`gregg` client only. `greggd` and `gregg-update` gain no `eggfetch-core`
dependency.

| Entry | Source use | Disposition |
| --- | --- | --- |
| `eggfetch-core` | yes (Systems poller, EggPool) | KEEP, `version = "0.1.5"` with only `http1` + `tls-rustls` |
| `reqwest` | none (removed) | REMOVE, including lockfile entry |
| `url` | yes (`endpoint.rs` URL adapter, `eggpool.rs` `Url`) | KEEP, ordinary `version = "2"` |
| `futures-util` | yes (`input.rs` event stream, `main.rs` pending) | KEEP |
| `tokio-util` | yes (scheduler, EggPool worker, `CancellationToken`) | KEEP |
| `libc` | yes (`cli.rs` probe, config lock/store) | KEEP |

`hyper`/`hyper-rustls`/`rustls` remain transitive via `eggfetch-core`
(HTTP/1 + packaged WebPKI roots); no direct Hyper/Rustls/transitive pins
are added around eggfetch. `serde_json` stays owned by Gregg for
protocol decoding; eggfetch's optional `json` feature is not enabled.

### Compatibility-pin audit (Plan 105, historical)

Plan 105 audited the Rust-1.75 compatibility surface and intentionally
retained 13 direct bounds/guards; that decision was correct under the
earlier compatibility goals and is preserved here unchanged:

Relaxing all upper bounds and re-resolving pulls requirements of Rust
1.77–1.88 (measured September 2026), so the pins are load-bearing, not
cosmetic. Per-pin outcome (`gregg` manifest unless noted):

| Pin | Fresh version (rust-version) | Decision |
| --- | --- | --- |
| `indexmap <2.12` (+ `greggd`) | 2.14.2 (1.85) | KEEP, load-bearing |
| `instability <0.3.11` | 0.3.13 (1.88) | KEEP, load-bearing |
| `unicode-segmentation <1.13` | 1.13.3 (1.85) | KEEP, load-bearing |
| `uuid <1.21` | 1.26.0 (1.85) | KEEP, load-bearing |
| `reqwest <0.12.29` | 0.12.28 (unchanged) | KEEP as upper-bound guard for the HTTP/TLS stack |
| `url <2.5.5` | 2.5.8 requires `idna ^1.1.0` (unresolvable with the idna pin) | KEEP, load-bearing |
| `idna <1.1` | 1.1.0 pulls `idna_adapter` 1.2.2 (1.86) | KEEP, load-bearing |
| `idna_adapter <1.2` | 1.2.2 (1.86) | KEEP, load-bearing |
| `hyper-rustls <0.27.8` | 0.27.9 (1.85) | KEEP, load-bearing |
| `quinn-proto <0.11.15` | 0.11.17 (1.85) | KEEP, load-bearing |
| `rustc-hash <2.1` | 2.1.3 (1.77) | KEEP, load-bearing |
| `zeroize <1.9` | 1.9.0 (1.85) | KEEP, load-bearing |
| `thiserror-compat <2.0.13` | 2.0.20 (1.71, compatible) | KEEP as guard: the only bound on the transitive `thiserror` 2.x line required by `quinn` |

`Cargo.lock` protects CI, but fresh source builds resolve bounds anew, so
guard pins stayed even when they were no-ops at the time. That paragraph
states Plan 105's active policy under Rust 1.75 and is superseded by the
Plan 117 decision above; it is preserved here as history. Under the
current 1.89 floor, never lower the floor incidentally via a dependency
update — raise it only through an explicit plan.

## Lints

The workspace enables `clippy::pedantic` as a warning (not an error) so that
contributors see style suggestions without breaking the build on unrelated
changes. All members deny `unsafe_code` through the workspace lint table.
Narrowly scoped `#[allow(unsafe_code)]` sites with documented safety
invariants are the only exceptions: the native collectors
(`gregg-host/src/linux/source.rs` for `statvfs`,
`gregg-host/src/macos/ffi.rs` for Mach, `gregg-host/src/windows/source.rs`,
`gregg-host/src/freebsd/source.rs`), the
`greggd` startup privilege probe (`startup/install.rs` for `geteuid`) and the
daemon CLI Unix config-lock guard (`greggd/src/cli.rs` for `flock`), and
the client config lock (`gregg/src/config/lock.rs`, `config/store.rs`,
`bin/lock_helper.rs` for `flock`/`LockFileEx`) plus the client executable
probe (`gregg/src/cli.rs` for `access`). No unsafe pointers or borrowed
foreign buffers cross those boundaries.

## Release profiles

The workspace defines a release profile in `Cargo.toml`:

```toml
[profile.release]
lto = "fat"
codegen-units = 1
strip = "symbols"
```

This optimises release binaries for size and runtime performance. Full LTO
enables cross-crate optimisation; `codegen-units = 1` improves the optimizer's
view of the whole program; and symbol stripping reduces binary size. The
profile is intentionally shared by both binaries and has no alternate size
profile.

Panic **unwinding is deliberately retained**. `panic = "abort"` was evaluated
in Plan 071 and retained on the recorded finding that "no unwind-dependent
production behavior was found". That finding did not survive contact with
later work: the gregg-host drive refresh worker now recovers a panicking
collector with `catch_unwind` and backs off, `greggd`'s `run_with_shutdown`
supervises a dead task through its `JoinError`, and `gregg`'s scheduler turns a
panicked poll task into a synthetic `Cancelled` result. All three are
production resilience, `panic = "abort"` silently made all three unreachable in
the shipped binaries, and no test can observe it because Cargo forces
`panic = "unwind"` for the test and bench profiles.

## Supply-chain policy

`deny.toml` configures `cargo-deny` for advisory checking, licence auditing,
and dependency bans:

- **Advisories:** unmaintained crates are a workspace-level concern; yanked
  crates produce warnings.
- **Licences:** only MIT, Apache-2.0, Unicode-3.0, BSD-2-Clause, BSD-3-Clause,
  ISC, Zlib, and CDLA-Permissive-2.0 are allowed.
- **Bans:** multiple versions of the same crate produce warnings
  (`wildcards = "allow"`).
- **Sources:** only crates.io is permitted; unknown registries and git sources
  are denied (`RUSTSEC-2026-0185` ignored as a disabled
  optional HTTP/3 dependency with the feature off).

## Testing strategy

The short local loop enforces these checks (`check-local.sh` uses
`--all-targets --all-features`):

```text
cargo fmt --all -- --check
cargo test --workspace --all-targets --all-features
```

The manual `check-local.sh --release` preflight adds full Clippy,
documentation, package/version checks, installation smoke, and the protocol
publish dry-run. Ordinary CI runs Linux fmt/Clippy/tests, native macOS
(arm64 + Intel matrix) and Windows checks (release builds of both binaries +
SCM smoke), FreeBSD VM `gregg-host` native qualification, and one Rust 1.89
job running the full workspace tests; it does not build docs,
publish, or upload evidence.

Platform-specific collector tests use deterministic fixtures and mock
seams (`FileSource` on Linux, `MacNativeQueries`/`MockNativeQueries` on macOS,
`WindowsSource`/`MockWindowsSource` on Windows) so they run on any platform. Native FFI
tests run only on macOS runners. TUI buffer tests cover narrow, medium, wide,
mixed online/offline, and resize cases without sleeping for production refresh
intervals.

The sustained workload driver (`crates/gregg/src/sustained_workload.rs`) is a
`#[cfg(test)]` ignored test that exercises the production `PollScheduler`,
`HttpClient`, and `AppState` reducer against deterministic fixture servers for a
configured duration. It validates generation invariants, online/offline
transitions, and bounded concurrency, then writes a machine-readable summary.
The external runner (`scripts/run-mixed-fleet-sustained.py`) is a diagnostic
for short mixed-fleet investigations; the blocking CI `pytest` scripts job
smoke-exercises it through `scripts/tests/test_sustained_runner.py`, but it is
not a release-closure evidence system.
