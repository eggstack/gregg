# gregg client deep dive

The client crate is the user-facing TUI application that monitors one or more
`greggd` instances. It manages endpoints via CLI, polls them over HTTP, and
renders a Ratatui-based terminal UI.

**Source:** `crates/gregg/`

## Purpose

- Manage monitored endpoints (add, remove, list, edit)
- Poll multiple greggd instances concurrently
- Reduce poll results into application state
- Render a terminal UI with normal and condensed fleet views
- Support an optional EggPool summary pane

## Module map

### Core

| Module | File | Purpose |
|--------|------|---------|
| `main` | `src/main.rs` | Entry point and the TUI event loop (4 `select!` biased arms in source order: shutdown, input events, daemon frames, highlight-deadline timer — input before frames so a flood of state documents cannot starve `Quit`). Reads no config file and opens no network connection; `update` is synchronous, before Tokio |
| `clientd/identity` | `src/clientd/identity.rs` | Per-config FNV-1a identity of the normalized config path; endpoint candidate paths (config-adjacent primary, fixed `/tmp` fallback on Unix) |
| `clientd/protocol` | `src/clientd/protocol.rs` | Local IPC wire contract: `PROTOCOL_VERSION`, 8-hex length prefix, `FrontendFrame` / `DaemonRequest`, encode/decode caps. Deliberately **not** in `gregg-protocol` — same binary, same host, version handshake instead of forward compatibility |
| `clientd/ipc` | `src/clientd/ipc.rs` | Endpoint transport. Unix: `0600` socket (a failed chmod refuses the candidate and removes the file), non-blocking discipline, stale reclamation only when a socket's probe is plain absence (`NotFound`/`ConnectionRefused`; any other error preserves it). Windows: named pipe `\\.\pipe\gregg-client-<id>` with an owner-only SDDL, `PIPE_REJECT_REMOTE_CLIENTS`, and `FILE_FLAG_FIRST_PIPE_INSTANCE` on the listener's first instance; busy connects wait under a bounded `WaitNamedPipeW` retry; abortive clients (`ERROR_OPERATION_ABORTED`/`ERROR_NO_DATA`/`ERROR_PIPE_NOT_CONNECTED`) are transient disconnects; liveness is a `WaitNamedPipeW` probe, never a file check |
| `clientd/snapshot` | `src/clientd/snapshot.rs` | `FrontendSnapshot` and per-system / EggPool DTOs. Timestamps cross as Unix ms because `Instant` cannot be transported |
| `clientd/daemon` | `src/clientd/daemon.rs` | The client daemon: owns `FleetState`, the poll scheduler, the EggPool worker, and the `Ctrl-R` reload boundary; `watch`-channel fan-out; `attach` / `status` / `stop` |
| `clientd/frontend` | `src/clientd/frontend.rs` | The TUI's side: dial, handshake, request sender (`ControlSink`), and the single socket-owning frame reader |
| `clientd/launch` | `src/clientd/launch.rs` | Lazy activation, the config-specific launch lock, endpoint classification, version rotation, `restart` |
| `clientd/startup` | `src/clientd/startup.rs` | User-scoped startup render/parse/ownership (strict rendered `daemon run` argument shape), candidate-method inspection/removal across every OS-appropriate method (every step's result captured, the rest still attempted, first error returned), cron post-write self-check and newline-path rejection, plus the thin install/uninstall execution |
| `startup_support` | `src/startup_support.rs` | The only place a startup manager is executed: a fixed allowlist, no shell, bounded wait and bounded post-exit pipe settle (a writer left open by a descendant cannot hang the caller); stdout (content) and stderr (diagnostics) stay separate so a crontab warning can never enter the table |
| `cli` | `src/cli.rs` | Clap CLI: `add`, `list`, `remove`, `refresh`, `edit`, `version`, `update` (thin adapter over `gregg-update`), `uninstall` (exact-exe removal, dry-run/purge), `eggpool` |
| `update` | `src/update.rs` | Client adapter over `gregg-update`: prepares the candidate, quiesces the identified daemon under the launch lock, replaces the executable, and relaunches it |
| `uninstall` | `src/uninstall.rs` | Exact-exe client removal plan/execution (`purge_empty_dir_for` only the standard parent) |
| `config` | `src/config.rs` | Façade re-exporting `config/{model,store,validation,lock}` |
| `config/model` | `src/config/model.rs` | Config model: entries, limits, defaults, load/validate/write primitives |
| `config/store` | `src/config/store.rs` | `ConfigStore` coordination, atomic persistence, staging I/O, `ConfigError`, `AtomicWriteError` |
| `config/validation` | `src/config/validation.rs` | `ConfigViolation` kinds and field checks |
| `config/lock` | `src/config/lock.rs` | Cross-process advisory file locking (`FileLockGuard`) |
| `state` | `src/state.rs` | AppState reducer, viewport logic; per-system `offline_reason` provenance set from accepted failures, cleared by accepted successes |
| `action` | `src/action.rs` | Action enum (18 variants including `Resize`, Plan 087's `ClearSelectionHighlight`, and the cron-view actions `ToggleCron`/`CronJobNext`/`CronJobPrevious`) |
| `sanitize` | `src/sanitize.rs` | Pure terminal-control sanitizer; remote text is inert before it reaches a cell |
| `cron` | `src/cron.rs` | Local cron retention: `(epoch, sequence)` dedup, per-job depth, global record ceiling, unconditional per-system job ceiling (`MAX_CRON_JOBS_PER_SYSTEM`), union intent reduction |
| `qualification` | `src/qualification.rs` | Derives the Plan-161/167 memory and payload bounds from the real constants and asserts them |

### Polling

| Module | File | Purpose |
|--------|------|---------|
| `poller` | `src/poller.rs` | HTTP client, v2-first/v1-fallback, PollOutcome classification; `OfflineKind`/`OfflineReason` stable failure provenance (`PollOutcome::offline_reason`) |
| `scheduler` | `src/scheduler.rs` | Periodic poll scheduler, generation-based concurrency |
| `endpoint` | `src/endpoint.rs` | Canonical IPv4/IPv6/DNS endpoint parsing (`parse_add_input`); HTTP-URL/nickname adaptation lives in `cli.rs::parse_add_target` |
| `clock` | `src/clock.rs` | Clock trait for deterministic testing |
| `normalized` | `src/normalized.rs` | Normalized v1/v2 snapshot for UI consumption |
| `clientd/cron` | `src/clientd/cron.rs` | Daemon-owned `/v2/scheduler` client: 30s summary cadence with one startup round, target-keyed revision/epoch-gated history fetch, coherent pair check, four-reads-in-flight round, `CronWorker` task |

### Input

| Module | File | Purpose |
|--------|------|---------|
| `event` | `src/event.rs` | Key-to-action translation (Vim-style) |
| `input` | `src/input.rs` | Crossterm event stream adapter |
| `terminal` | `src/terminal.rs` | Terminal lifecycle (raw mode, alt screen, panic hook) |

### UI

| Module | File | Purpose |
|--------|------|---------|
| `ui/mod` | `src/ui/mod.rs` | Render dispatcher |
| `ui/layout` | `src/ui/layout.rs` | Viewport computation |
| `ui/system_block` | `src/ui/system_block.rs` | Normal-view system rendering |
| `ui/condensed` | `src/ui/condensed.rs` | Condensed one-row fleet view |
| `ui/bar` | `src/ui/bar.rs` | Reusable usage bar widget |
| `ui/text` | `src/ui/text.rs` | Text formatting (bytes, percentages) |
| `ui/diagnostics` | `src/ui/diagnostics.rs` | Empty-config, too-small messages |
| `ui/eggpool` | `src/ui/eggpool.rs` | EggPool summary pane rendering |
| `ui/cron` | `src/ui/cron.rs` | Cron detail block: job rows, selected-job history, staleness labelling, local escaping and a viewport row bound |

### EggPool

| Module | File | Purpose |
|--------|------|---------|
| `eggpool` | `src/eggpool.rs` | EggPool summary client and background worker |
| `eggpool_endpoint` | `src/eggpool_endpoint.rs` | EggPool-specific endpoint parsing |

### Test modules

| Module | File | Purpose |
|--------|------|---------|
| `mixed_fleet_evidence` | `src/mixed_fleet_evidence.rs` | Integration test with Python fixtures |
| `sustained_workload` | `src/sustained_workload.rs` | Long-running regression test |

## Architecture

### Event loop

The main event loop in `main.rs` uses `tokio::select!` biased in this source
order:

1. Shutdown (`CancellationToken`)
2. **User input events** from crossterm → translate to actions → apply to presentation state, and forward anything that crosses the process boundary to the daemon (input before frames so a flood of state documents cannot starve `Quit`). Crossterm `Release` key events are ignored so platforms that report release do not fire every action twice. The event stream is created before raw-terminal initialization, so an input-init failure cannot leave the terminal raw without its restore path.
3. **Daemon frames** → `FrontendFrame::Snapshot` is adopted into the render model; `Hello` and `ControlAck` are not render-visible; `ShuttingDown`, `VersionMismatch`, and `ProtocolError` exit with the daemon's own reason
4. **Highlight deadline** (`tokio::time::Sleep` arm, parked far-future while dormant) — when armed, the loop dispatches `Action::ClearSelectionHighlight` and re-renders so the reverse-video styling disappears even when no other event fires

The loop keeps a local dirty flag. It draws the initial frame immediately,
then redraws only when a document is adopted with a render-visible change, or
after a mapped render-visible action, terminal resize, or highlight expiry.
`AppState::adopt_snapshot` is the sole decider: it compares what a renderer can
actually see (endpoint, configured name, reachability, normalized snapshot,
offline reason, EggPool window/worker/data planes) and explicitly ignores
timestamps and latency, so an age that advanced does not force a frame.

The one exception is the EggPool footer's `Updated for Nm`. That age *is*
rendered, and the footer's entire purpose is to say that a summary which last
succeeded hours ago is stale, so an advanced last-success instant is a visible
change and forces a repaint. Published success timestamps are the event's own
Unix instant (`now_unix_ms` minus the time elapsed since the event), adoption
reconstructs that past `Instant`, and the repaint check compares the rendered
age label so a later document carrying the *same* success instant still
repaints exactly when the footer's displayed age advances. Attempt ages stay
excluded — no renderer reads them. A
document that is not newer than the last applied one is skipped, not rendered —
that is the point of a latest-state channel. Unmapped keys and channel wakeups
that do not change visible state do not rebuild a frame. Gregg still submits
complete frames to Ratatui; Ratatui remains responsible for cell diffing and
there is no partial-render architecture.

### Client daemon (Plan 164)

Ownership of everything derived from the network lives in `gregg daemon run`,
a foreground process per configuration file. A TUI that owned its own poller
would multiply the fleet's request budget by the number of open windows, and
closing one window would silently stop a fraction of what the operator is
watching. Here, a second window costs a socket and closing the last window
changes nothing about polling.

```
Config → PollScheduler + EggPool worker → FleetState → encode once
                                                     → watch::channel<Document>
Frontend A ─┐                                        ├─ write same bytes
Frontend B ─┴────────────────────────────────────────┘
```

- **Identity.** One daemon per config, keyed by an FNV-1a digest of the
  normalized config path, on a `0600` socket beside that config. Two configs
  never share a daemon; one daemon never serves another config's fleet.

- **Handshake.** Carries the protocol version *and* the expected config
  identity. A TUI is refused rather than fed another config's systems, and
  `gregg daemon status`/`stop` identify their target through the handshake
  rather than a process name or PID file. A version disagreement is answered
  with `FrontendFrame::VersionMismatch`, never a generic protocol error: the
  frontend's rotation depends on the difference between an *older* owned
  daemon (replaceable) and a *newer* one (reported with upgrade guidance, and
  left running), and a generic error loses that distinction — the frontend
  then treats the peer as foreign and refuses to rotate a daemon it could
  have replaced. Both terminal frames carry identity and are checked before
  ownership is attributed: a `Hello` or `VersionMismatch` payload naming a
  different `daemon_id` is `Refused` (foreign, never rotated or stopped),
  while a `Hello` naming this config with an unexpected protocol reports
  `VersionMismatch`. The answering candidate endpoint is retained so status
  and cross-protocol stop reconnect to the peer that actually answered.
  `daemon::stop` stops a positively identified owned daemon even when the
  first handshake disagrees on protocol: it reconnects to that endpoint at the
  daemon's protocol version, re-verifies `Hello.daemon_id`, sends
  `Shutdown`, and requires the endpoint to release. That wait observes only
  the answered candidate endpoint, never every candidate path: a stale socket
  file at an unused alternate location must not make a successful stop report
  still listening or make launch/update quiesce wait out the rotation timeout.
- **Fan-out.** `watch`, not a queue: a frontend that cannot keep up observes a
  newer generation and skips the ones it missed, which is safe because every
  document is complete. Each document is serialized **once** and every frontend
  is handed the same bytes, so publication cost does not scale with open
  windows — the same discipline `greggd` uses for its scheduler cell. Control
  acknowledgements are the one non-latest-state message and ride a small
  per-connection channel, so one frontend's request cannot displace another's
  state. A frontend serializes its own requests against the connection's single
  queued slot: `FrameStream` flushes queued outbound bytes on every iteration,
  pulls a request only when the outbound buffer is clear, and writes it before
  pulling the next, so a backpressured request cannot be overwritten. Documents
  on the daemon side still coalesce to the newest state. `FrameStream::next`
  sleeps for `FRAME_IDLE_WAIT` (10 ms) when a read yields no new bytes and the
  buffered frame is still incomplete, instead of yielding in a full-speed spin
  on a length prefix whose body has not arrived; once bytes are read it loops
  immediately after a cooperative yield.
- **`Hello` is always the first frame.** A frontend identifies its daemon by the
  first frame it receives, so a document may never be written before the
  handshake is answered — doing so makes a healthy daemon indistinguishable
  from a refusing one, and the connection is dropped. The handshake reply
  already carries the current state, so withholding the premature write costs
  the frontend nothing.
- **Shutdown is explicit where the transport can bound the write.** When the
  hub's shutdown token fires (a stop request, the outer cancellation, or a fatal
  task failure ending the engine), an attached handshaken Unix frontend
  receives any queued control acknowledgements first and then
  `FrontendFrame::ShuttingDown` before the connection closes, so a deliberate
  stop is distinguishable from a transport failure. The connection keeps an
  ordered pending queue behind any in-flight frame tail: control frames
  (handshake and control acknowledgements) are appended and preserved in order,
  a newer state snapshot replaces only the newest queued state frame at the
  back, and shutdown drops queued state frames, preserves queued control
  frames, then appends the passed acknowledgements and `ShuttingDown`. The
  queue is flushed one frame at a time through a bounded non-blocking retry
  loop, so a stalled peer cannot hold up a stopped daemon and a queued
  acknowledgement is never superseded by a later snapshot. **Windows closes a verified
  session cleanly without writing a shutdown frame:** a synchronous byte-mode
  pipe write cannot be bounded, and a stalled frontend must not hang the daemon
  while it is stopping; the frontend observes a clean disconnect instead. A
  connection that has not completed its handshake gets a clean close on both
  platforms rather than a shutdown frame it could mistake for its "Hello".
- **Ownership boundary in code.** `FleetState` holds the reducer that consumes
  poll batches, EggPool results, and reloads. `AppState` in a frontend has no
  such entry point; its only fleet writer is `adopt_snapshot`. The
  `#[cfg(test)] test_fleet` shadow on `AppState` lets renderer tests drive the
  *real* publish/adopt path, and does not exist in a production build.
- **First-document vs first-reachability.** The daemon publishes once at bind,
  before any poll has completed, with every system `pending`. A frontend
  places its selection on the first document that carries *polled*
  reachability (`FrontendSnapshot::poll_initialized`), not on the first
  document it hears. The daemon therefore publishes the initialization
  transition once even when it changed nothing visible — otherwise the
  placement would be deferred onto some unrelated later change and undo
  whatever the operator had selected in between.
- **EggPool convergence.** The worker is daemon-owned. Each frontend publishes
  its whole `(active, period)` intent, and the daemon reduces the set:
  `active` is true if any frontend has the pane open, `period` is the shortest
  window any of them asked for. Both are order-independent, so two windows
  cannot race the worker into two activations, and the last pane leaving always
  converges the worker to inactive and mints a fresh worker generation (just
  like a window change), so an in-flight result from the previous generation is
  rejected as stale. Intents are keyed by the accept loop's
  stable subscriber id, so a frontend that refreshes often cannot leave a stale
  active entry behind. The frontend derives its whole `(active, period)` intent
  from the adopted state after every action and incoming document — an
  EggPool-only config opens the pane on the first document and a reload can
  switch into or out of it — publishes it when it differs from the last
  successfully sent intent (or on a manual refresh), sends deactivation when a
  reload removes the EggPool entry, remembers an intent only after a successful
  send, and skips the daemon's `(inactive, Hour)` handshake baseline on the
  first document.
- **No fallback.** A frontend that cannot reach a compatible daemon reports the
  reason and exits. A silent direct-polling fallback would double the request
  budget exactly when the daemon is unhealthy and would make the failure
  invisible. Plan 165 turns an *absent* endpoint into a bounded lazy launch; it
  does not relax this.

### The Windows transport is not the Unix transport

`clientd/ipc` presents one `bind`/`connect`/`accept`/`cleanup` surface so neither
the daemon nor the frontend carries a `#[cfg]`. That uniformity is worth less
than the two facts below, which are Windows-only and load-bearing.

**The endpoint name is a pipe name, not a path.** `CreateNamedPipeW` requires the
`\\.\pipe\` prefix and rejects anything else, and the `\\.\pipe\` namespace is
flat. So Windows has one endpoint per config, `\\.\pipe\gregg-client-<id>`,
derived from the identity digest alone: no config-adjacent location to prefer
and no unwritable-directory fallback to reach for. The `sun_path` length
limit is a Unix constraint and must not suppress a Windows endpoint. Because a
pipe is not a filesystem entry, "is a daemon still holding this?" is
`WaitNamedPipeW(name, 0)`, not `path.exists()` — the latter answers "no" for a
daemon that is running, which would make the `stop` confirmation and every
startup readiness wait return immediately.

**Nothing may block the runtime.** `gregg daemon run` uses a *current-thread*
runtime, so a single blocking call freezes polling, cron, and every attached
window at once. A synchronous named pipe has no non-blocking read, so the two
places that would block are handled differently:

- *Accept.* `ConnectNamedPipe` is parked on the blocking pool with the pipe
  instance moved into the closure, so the handle keeps one owner for the whole
  wait. The accept loop therefore never busy-polls on Windows, where a Unix
  accept returns `WouldBlock` every 10 ms.
- *Read.* `PeekNamedPipe` reports the queued byte count without blocking, and
  `ReadFile` then asks for at most that many bytes and at most what the caller's
  buffer holds, so it has nothing to wait for. Asking for less than the queued
  count is deliberate: it keeps `ERROR_MORE_DATA` out of the picture, and the
  remainder is read on the next poll.
- *Write.* A full peer buffer is backpressure, never a disconnect. The unsent
  tail of the frame in flight stays in the connection's outbound buffer and is
  pushed on the next tick, because a length-prefixed frame with a hole in it
  desynchronises the peer's parser permanently. Only the newest queued state
  document is coalesced behind it (control frames keep their order), since the
  publication cell is a watch slot and a slow frontend skips to the newest
  state.

  This is the one place the "nothing may block the runtime" rule is **not** yet
  upheld on Windows, and the claim must not be restated as if it were. A
  byte-mode pipe created without `FILE_FLAG_OVERLAPPED` has no non-blocking
  write: `WriteFile` blocks until the peer has consumed every byte, and Win32
  exposes no way to ask a synchronous pipe how much write space it has —
  `PeekNamedPipe` reports only bytes *readable*, which is precisely why the
  read arm above can be bounded and this one cannot. A frontend that stops
  draining its pipe while a larger-than-buffer document is in flight therefore
  stalls the whole current-thread daemon, every other frontend, and
  `gregg daemon stop` with it. Bounding it requires overlapped I/O, which
  changes how the instance is created, accepted, and read as well as written.
  Only a native Windows run can establish that this is correct; treat it as a
  known platform limitation, not a design choice.

Each instance is created with the owner-only DACL `D:P(A;;GA;;;OW)`,
`PIPE_REJECT_REMOTE_CLIENTS` in the **pipe-mode** argument (folding it into
open-mode would OR incompatible access rights and leave the pipe reachable
off-box), and no `FILE_FLAG_OVERLAPPED`. The descriptor the SDDL conversion
allocates is self-relative and is released with `LocalFree` in the same block
that created the pipe.

**The parked accept is cancellable (Plan 171).** Parking the wait on the
blocking pool is what keeps the runtime free, but it made the wait immune to
`accept_task.abort()`: aborting a task cannot cancel a `spawn_blocking` job that
is already running, and the closure owns the pipe handle, so the thread stayed in
`ConnectNamedPipe` until a client arrived. `dispatch_daemon` drops the `Runtime`
at the end of the function and Tokio's shutdown waits for outstanding blocking
jobs without a timeout, so `gregg daemon run` acknowledged a stop request,
unwound, unlinked the endpoint — and then hung instead of exiting.

The wait is now stopped rather than abandoned. The closure duplicates a real
`THREAD_TERMINATE` handle to itself and publishes it to an `AcceptGate`;
`AcceptStop::request` cancels the pending `ConnectNamedPipe` with
`CancelSynchronousIo`, the documented mechanism for interrupting synchronous I/O
from another thread, and is *not* one of the four functions Win32 lists as
non-cancellable. `run_daemon` requests the stop, waits for the accept loop to
unwind, and only then releases the endpoint. `AcceptStop` is a no-op on Unix and
is exported from both transports, so this shutdown sequence carries no `#[cfg]`.

Three things keep it race-free rather than usually-right, and all three matter if
the code is ever edited:

- The stop is **recorded before** the parked record is inspected, and `begin`
  re-checks it under the same lock. A wait that starts after a stop declines to
  park rather than parking uncancellably.
- The lock is **held across** `CancelSynchronousIo` and released between
  attempts. Holding it is what proves the recorded thread is still the parked one
  and not some other blocking-pool job; releasing it is what lets the parked
  thread reach the `end` that clears the record.
- A cancel issued **before** the thread enters the kernel finds nothing pending
  and is not remembered, so it is re-issued while the record is up (bounded at
  `ACCEPT_CANCEL_ATTEMPTS`).

`ERROR_OPERATION_ABORTED` is reported as a disconnect, not a connection: no
client attached, and the accept loop's existing `Disconnected` arm already
tolerates that without giving up. `ERROR_NO_DATA` and `ERROR_PIPE_NOT_CONNECTED`
map to the same transient disconnect when a client aborts between opening the
instance and `ConnectNamedPipe`, so an abortive client never ends the accept
loop. The listener's first instance carries `FILE_FLAG_FIRST_PIPE_INSTANCE` so
a second daemon's bind fails as a live-endpoint error (`AddrInUse`/
`AlreadyExists`) instead of silently sharing the name; rotation creates the
additional pending instance without that flag. A client that arrives during
the rotation window sees `ERROR_PIPE_BUSY` and retries `CreateFileW` after
`WaitNamedPipeW` under the bounded `PIPE_CONNECT_TIMEOUT` (5 s); exhaustion is
a `TimedOut` transport error — never `NotFound` or `ConnectionRefused` — so the
launcher reports a transport failure and never spawns a competing daemon over a
live one (`launch::classify` has a distinct `Transport` classification).

The handle must be a real handle, not a thread **id**: ids are recycled when a
thread exits, so cancelling by id could interrupt an unrelated thread. That is
also why `ipc.rs` carries the workspace's only `unsafe impl Send` — a `HANDLE` is
a process-wide kernel object identifier, and every access to it is serialized by
the gate's lock.

The signal path in `cli.rs` needed the same treatment and had the same defect:
returning from `select!` dropped `run_daemon`'s future, skipping the whole
teardown. It now awaits the daemon after cancelling it, so a supervisor stop and
Ctrl-C take exactly the path a stop request takes.

Unix has no equivalent problem: `tokio::net::UnixListener::accept` is a
cancellable async operation, and the loop reaches its own cancellation check in
milliseconds.

### Lifecycle (Plan 165)

`gregg` ensures its own daemon, so the client is usable by default without
anyone having to start a background process first.

```
gregg
  ├─ bounded, side-effect-free handshake probe
  │    ├─ attached            → run the TUI
  │    ├─ absent              → launch (below)
  │    ├─ ours but replaceable → launch (below, to rotate under the lock)
  │    └─ refused/foreign/newer → report, start nothing
  └─ launch
       ├─ acquire the config-specific launch lock   (spawn_blocking)
       ├─ re-probe *and re-classify* under the lock
       ├─ rotate an older owned daemon (stop + wait gone), then spawn
       └─ bounded readiness wait under the lock, then attach
```

- **The lock is an advisory OS lock**, held only across
  probe/rotate/spawn/readiness and never for the daemon's lifetime. Its file is
  never unlinked and is never read as a signal, so a crashed launcher cannot
  leave behind something that makes the next launch believe a daemon is
  starting. There is no PID file and no registry. On Unix the lock sits beside
  the primary endpoint and falls back to a lock beside the fixed `/tmp` endpoint
  when the config directory cannot hold it or the primary path is too long
  (only a non-timeout I/O failure falls back; contention on one path is never
  split across two). The fallback endpoint and lock use fixed `/tmp`, never
  `TMPDIR`, so a service-managed daemon and an operator CLI agree; on Windows
  the endpoint is a `\\.\pipe\` name rather than a filesystem path, so the lock
  is a per-user temporary file carrying the config identity.
- **The lock wait runs on `spawn_blocking`.** It is a blocking sleep loop, and
  the TUI runs on a current-thread runtime, so waiting inline would starve the
  tasks that make the winner's daemon reach readiness.
- **The probe is side-effect-free.** It returns a classification and stops
  nothing. Only *plain absence* authorizes a spawn, and the classification is
  redone under the lock: someone else can bind a foreign service while this
  process waits, and re-probing alone would have spawned over it. The same
  discipline covers the **destructive** step, which is at least as damaging as
  the spawn — rotating on a classification taken *before* waiting on the lock let
  a second launcher tear down the current daemon the winner had just installed,
  because it was still acting on a stale `Replaceable`. So `probe` never stops a
  daemon; `rotate` runs only after the lock is held and the classification has
  been redone. Only `NotFound` and `ConnectionRefused` are plain absence on
  Unix; a non-absence failure on an earlier candidate (for example
  `PermissionDenied` or an over-long path) is reported ahead of a later
  candidate's absence, so a blocked primary socket is never misread as an absent
  daemon that authorizes a competing spawn. A Windows busy-pipe connect that
  exhausts its bounded wait is classified `Transport` — neither absence (no
  spawn is authorized) nor a foreign peer (nothing answered).
- **Status is honest about uncertainty, and the CLI exit reflects it.**
  `daemon::status` reports compatible and owned protocol-mismatched daemons as
  running (the latter with `version: None`, the daemon's protocol, and a
  mismatch detail), definite absence as `running: false`, and every uncertain
  outcome — foreign peer, handshake timeout, disconnect, permission-denied
  connect, malformed frame — as `Err`. Only `NotFound` and
  `ConnectionRefused` count as absence; `AttachError::is_absent` is the single
  predicate shared with launch classification. `gregg daemon status` exits 0
  for a running identified daemon, 4 (`ExitCode::NotFound`) for definite
  `running: false` absence, and 6 (`ExitCode::DaemonStatusUncertain`) when the
  probe returns `Err` or the status runtime cannot be built. The typed
  `DaemonAbsent` and `DaemonStatusUncertain` errors go through one shared
  `cli::exit_code_for_error` mapping used by the binary boundary, so installers
  can distinguish definite absence from an ambiguous probe; both bootstrap
  installers treat any other nonzero exit as uncertain and fail closed before
  replacing a user-local `gregg` binary. Rotation and lifecycle callers consume
  that same fallible status, so a foreign endpoint fails uninstall planning
  instead of being mistaken for empty.
- **Rotation is directional.** A daemon *older* than this frontend is stopped and
  relaunched on the current binary. A daemon *newer* than this frontend is
  reported with upgrade guidance and left running — it may be serving a newer
  window elsewhere, and downgrading that session because one window is old would
  be a worse failure than an error message. Waiting for the old daemon to release
  the endpoint asks the transport, never the filesystem: a Windows named pipe is
  never a path that exists, so a path-existence check reports the endpoint as
  already free and the replacement races a daemon that is still unwinding. It
  waits only on the endpoint that answered the stop — not every candidate,
  which would let a stale alternate socket file consume the full rotation
  timeout.
  After a successful rotation the launcher spawns a fresh daemon and confirms
  readiness **under the same lock**; attaching to the endpoint it just stopped
  would fail, and releasing the lock before the spawn would let a second launcher
  race the replacement.
- **User-scoped startup only.** A `systemctl --user` unit, a
  `~/Library/LaunchAgents` agent, a current-user Startup-folder entry, or a
  managed user crontab watchdog. Never a system unit, never `LocalService` SCM,
  never `sudo`; all manager execution goes through one allowlist with no shell
  and a bounded wait. A root install registers nothing, because there is no
  honest way to choose which human a shared binary should watch for. The
  generated systemd user unit places `Restart=always`/`RestartSec=5` inside
  `[Service]` (never `[Unit]`) and quotes `%`/`$` as `%%`/`$$` in `ExecStart`
  so systemd does not expand them; the `ExecStart` ownership parser decodes
  both. The unit lives at `$XDG_CONFIG_HOME/systemd/user/<unit>.service`
  (default `~/.config/systemd/user/`), with no doubled `.config` segment.
  `gregg daemon startup install` exits nonzero on registration failure and
  includes the manual instructions; `gregg daemon startup instructions` prints
  the full rendered unit/plist body, not just its path. Installing a second
  config's managed cron block merges beside another config's known Gregg block
  through the identity-scoped merge (an `Unknown`/unmanaged crontab is still
  refused), and the Windows Startup `.cmd` entry doubles `%` for `cmd.exe`
  expansion, with the parser and ownership check decoding it back. Systemd
  `ExecStart` quoting escapes `%`/`$` and C/control bytes and the parser
  decodes them; launchd parsing decodes single-pass XML predefined and numeric
  character references; managed cron ownership uses the strict two-line
  grammar and scans every managed block for the target's executable/config by
  path equivalence. `gregg daemon startup status` and `remove` inspect every
  OS-appropriate candidate method (Windows Startup folder; macOS LaunchAgent;
  Linux/BSD systemd user plus managed cron) instead of one guessed method.
  Removal captures every manager step's result (including `disable --now`,
  `daemon-reload`, `bootout`, and `unload -w`), continues past an individual
  failure, reports each outcome, and returns the first error after attempting
  the rest. `UninstallPlan` carries a `MethodInspection` per candidate,
  preflights every owned artifact parent, lists and removes every present owned
  entry, and keeps the all-absent wording when nothing is registered. Ownership
  requires the exact rendered argument shape (`daemon run` positions and no
  trailing arguments) on systemd, launchd, and Windows Startup entries; a
  different verb or an extra argument is `Foreign`, never `Owned`.
- **Ownership is proven by parsing what would be written**, then re-read after
  writing as a self-check. `Unknown` (unreadable) is treated exactly like
  `Foreign`: "I could not read it" is not a licence to delete it. Ownership is
  also *bounded*: a marker owns only the one command line it announced, and only
  when that line still has the managed `@reboot … daemon run` shape; an edited
  or orphaned marker does not swallow the operator's next job. Marker identity
  is matched exactly, so a different config whose identity is a prefix of ours
  is not mistaken for this block. An unmarked line is owned only when it is
  exactly one of the command forms this target renders, and uninstall removes
  that exact unmarked line too. Scanning forward to a blank line instead would
  eat whatever the operator appended after it with `crontab -e` — silent,
  unrecoverable loss of a job Gregg never owned. Unrelated lines keep their
  original LF or CRLF terminators and trailing blank lines byte-for-byte
  through merge and removal, while a CRLF-terminated unmarked owned command is
  still recognized and replaced rather than duplicated.
  A crontab is also **never rewritten from an unverified read**: `crontab -`
  replaces the whole table, so a manager failure must not be mistaken for "you
  have no jobs". A timeout, a spawn failure, or output that is not valid UTF-8
  is an error with the exact manual instruction, never an empty table. This is
  why the shared bounded runner drains the child's pipes *while it runs* — a
  pipe holds about 64 KiB, so a table larger than that would otherwise block the
  child in `write(2)` and be killed at the timeout, which is precisely the
  "failure reads as absence" case. The table is written through the same
  bounded runner's stdin variant, on its own thread, and a body that did not
  land in full is an error rather than a silent success: a manager that exits
  successfully without reading its input has installed nothing. `crontab -l`
  stdout is the table and stderr is diagnostics only, so a manager warning can
  never be written back as a job line. A rendered block that cannot parse back
  (for example a newline in either path) fails loudly before writing rather
  than reporting `Installed`, and after a write the table is re-read to verify
  the exact owned managed block is present.
- **Update is prepare-then-quiesce.** The candidate is fully prepared and
  verified first, then, under the launch lock, the daemon's status is probed: a
  probe error is reported (never read as "not running"), a daemon started
  during preparation is stopped and relaunched, and a daemon stopped during
  preparation stays stopped. The invoked executable path is captured before
  replacement; the executable is replaced and the daemon relaunched *by that
  exact new path* while the lock is still held across the stop -> replace ->
  relaunch window, so no concurrent launcher can start the old image in
  between. A failed replacement releases the lock with the daemon stopped. A
  failed relaunch is reported as partial success with the retry command —
  including a relaunch that started but never became ready, because readiness is
  the result of a restart.
- **Uninstall is ownership-first.** `--dry-run` names the startup entry and the
  running daemon; execution checks write permissions before stopping the daemon
  or removing any startup entry, stops only an identified owned daemon, removes
  only a provably owned entry, and blocks the executable deletion when it cannot
  confidently stop a running daemon. There is still no idle shutdown: losing the
  last TUI is not a reason to stop.

The highlight deadline is the only transient timer the loop owns.
Selection-changing Systems actions (`j`/`k`, page movement, `g`/`G`)
arm or reset the deadline to ten seconds from now via
`SELECTION_HIGHLIGHT_DURATION`. Non-selection events (poll batches,
EggPool results, `Resize`, `RefreshNow`, `ToggleSystemView`,
`ToggleDrives`, `ToggleNetwork`) do not extend the deadline. The
`ClearSelectionHighlight`
arm is parked at a far-future sleep while no highlight is active so the
select branch never fires spuriously.

### Action/Reducer pattern

All state changes go through the `Action` enum:

```rust
pub enum Action {
    MoveDown, MoveUp, PageDown, PageUp,
    SelectFirst, SelectLast,
    PreviousPane, NextPane,
    ToggleSystemView, ToggleDrives, ToggleNetwork,
    RefreshNow,
    ClearSelectionHighlight,   // Plan 087: dispatched by the highlight timer
    Resize { width: u16, height: u16 }, Quit,
}
```

`AppState::apply_action()` and `apply_batch()` are pure, deterministic
functions. The renderer reads `AppState` projections without performing I/O.

### Polling pipeline

```
Config → Endpoint list → PollScheduler → PollBatch channel → FleetState reducer
                                                                    │ JSON
                                                                    ▼
                                                        AppState::adopt_snapshot
```

`FleetState` lives in the client daemon and is the only reducer that consumes a
network result. `AppState` lives in a TUI window and is the frontend render
model; its only fleet writer is `adopt_snapshot`. `CronWorker` runs a second,
slower plane over the Plan-162 scheduler routes and feeds `FleetState.cron`.

**Scheduler** (`scheduler.rs`):
- Produces `PollBatch`es on a configurable interval
- Accepts bounded `Refresh` and `Reload(SchedulerReload { endpoints, settings })`
  commands; `PollSettings` carries refresh interval, request timeout, and max
  concurrency. A reload replaces endpoints atomically, hot-applies timeout,
  semaphore concurrency, and cadence, and polls immediately (the immediate poll
  resets the new cadence once it completes)
- Spawns one isolated poll task per endpoint; a semaphore bounds active polls
- A task panic is converted into that endpoint's `Cancelled` result
- Generation numbers increase monotonically; stale batches rejected
- Fixed-cadence ticks skip missed deadlines, and manual refresh does not reset
  the periodic cadence
- Offline endpoints are kept in the endpoint list and retried on every
  generation; reachability state does not prune or suppress them. The
  regression tests `offline_endpoint_is_retried_and_recovers_on_next_generation`
  and `offline_endpoint_remains_in_scheduler_across_generations` lock in
  that one ordered result per endpoint per generation.
- **A dead poll, `EggPool`, cron, or accept task stops the daemon.**
  Per-endpoint panics are already converted to `Cancelled`, so a closed
  channel means the task itself ended: the scheduler deliberately stays alive
  with zero endpoints so `Ctrl-R` can add systems, the `EggPool` receiver is
  only replaced when the worker is rewired, and the cron worker holds its
  sender for its whole life. Under shutdown that is orderly; at any other time
  the daemon exits with `SchedulerStopped` / `EggpoolWorkerStopped` /
  `CronWorkerStopped` / `AcceptStopped` rather than retiring the receiver,
  because continuing would serve documents whose numbers can never change
  again — indistinguishable, to an operator, from a healthy quiet fleet. The
  cron arm reads the channel as an `Option` for exactly this reason: a
  `Some(observation) = cron_rx.recv()` pattern never matches a closed
  channel, so the branch would be disabled and the cron plane would freeze
  with nothing in the document saying so.
- **A transient accept failure is retried; a permanent one ends the daemon.**
  Descriptor exhaustion (`EMFILE`/`ENFILE`) clears as soon as another
  connection closes, so the accept loop retries with a bounded, cancellable
  delay instead of retiring: a daemon that stopped accepting would keep
  polling for a frontend that can never reach it, and the frontend would
  report an endpoint that is present but unreachable.

The Systems-pane `Ctrl-R` is the **client daemon's** reload boundary: the
daemon re-reads its own resolved `ConfigStore`, reconciles the fleet, and asks
its poll task to reload through the bounded scheduler command channel with
`SchedulerCommand::Reload(SchedulerReload { endpoints, settings })`. That ask is
a `try_send` and never a blocking send. The engine is the single task that owns
the fleet, applies cron and EggPool results, and writes every frontend's
document, so parking it would freeze every attached TUI for the rest of the
generation and leave a `Shutdown` request unread. A refused `Reload` is durable
state: it is retained as one latest pending reload (newest supersedes older) and
retried on every engine turn until the bounded channel accepts it or the
scheduler task ends. On acceptance the scheduler atomically replaces endpoints,
hot-applies request timeout, concurrency semaphore, and refresh interval (the
immediate poll resets the new cadence), and the daemon updates the EggPool
client timeout (respawn the worker only when its endpoint or timeout changed),
stores the shared cron timeout handle before waking the cron worker, and
reconciles cron cache/display depths (`CronCache::set_per_job` truncates oldest
records and reports whether anything changed). Failed config loads retain the
last-known-good fleet, publish a reload diagnostic, and still ask for a poll.

A reload may also add, remove, or repoint the `[eggpool]` entry, so the worker
is wired from the *current* config rather than from the startup config. Removing
it already worked by accident; *adding* it used to publish a pane that no
worker could answer, which left the pane in `Refreshing` forever instead of
reporting `WorkerUnavailable`.

Plan 070 evaluated replacing the per-endpoint tasks and semaphore with a
buffered future stream. That candidate was rejected because it would remove
task isolation and the panic-to-`Cancelled` guarantee while still needing
explicit endpoint ordering and cancellation handling. The current bounded
design is retained intentionally.

**Poller** (`poller.rs`):
- v2-first, endpoint-bound schema parsing, v1 fallback only on 404
- Accepts only the schema matching the requested endpoint; malformed, invalid, and wrong-version responses never trigger fallback
- Dedicated `eggfetch_core::Client` (lean `standard-http1` + Rustls profile:
  standard DNS/TCP/TLS route only, redirect following not compiled so 3xx
  passes through with no second hop, four idle per host, explicit
  five-field whole-request deadline with absolute `total` through
  response-body EOF, 256 KiB decoded-body cap — a hostile-input ceiling that
  clears the 111,465-byte maximum valid v2 payload, not a wire-format limit —
  no automatic retry); `advanced-routing` is enabled as an empty feature flag
  only so a zoned IPv6 target can be sent as a zone-free URL with pinned
  `resolved_addresses`. `poller::request_target` decodes a zoned host and
  resolves it on the named interface; resolution failure maps to
  `PollOutcome::DnsFailure` for metrics and to a cron transport error. EggPool
  has no zone-ID support;
  typed `NetworkFailureKind` drives DNS/refused/connect mapping, never
  `Display` heuristics; body-stage typed timeouts map to `Timeout`
  while ordinary post-header body failures stay `NetworkError`
- `PollOutcome` classifies 12 outcome variants (2 success: `Online`/`OnlineV2`, 10 failure/cancellation)

**Normalization** (`normalized.rs`):
- v1 and v2 wire formats → `NormalizedSnapshot` with capability flags
- Eliminates version-branching in the UI
- `aggregate_drives()` with checked arithmetic
- Optional CPU frequency, normalized disk-I/O devices/aggregate, and
  normalized network interfaces/aggregate are copied from v2; v1 and
  pre-feature v2 payloads leave them absent
- `network_utilization_pct()` and
  `bytes_per_second_to_bits_per_second()` are pure helpers. Utilization uses
  the maximum valid directional percentage, never `rx + tx`, and returns
  `None` when capacities are unavailable

Compatibility is proven at the normalization boundary and does not require
wire-version branches in renderers: v1 fallback and legacy-v2 payloads retain
their historical core metrics, while current-v2 optional families appear or
degrade independently. CPU frequency is current OS-reported frequency, not a
base/max claim. Disk capacity is separate from disk I/O; `R/s`, `W/s`, `Rx/s`,
and `Tx/s` are byte-throughput labels. Loopback remains available to `n`
detail without contributing to aggregate network capacity, and daemon-version
transport is intentionally deferred.

### State model

```rust
struct AppState {
    systems: Vec<SystemState>,           // per-system state
    selected_id: Option<SystemId>,       // current selection
    viewport_top_id: Option<SystemId>,   // scroll position (first visible)
    last_applied_generation: u64,        // stale batch rejection
    refresh_status: RefreshStatus,       // currently always `Idle`; generations tracked via `last_applied_generation`
    config_reload_error: Option<String>, // last rejected `Ctrl-R` diagnostic, sanitized at adoption
    terminal_size: Option<(u16, u16)>,   // terminal dimensions
    active_pane: Pane,                   // Systems or Eggpool
    system_view_mode: SystemViewMode,    // Normal or Condensed
    drives_expanded: bool,               // selected-system drive detail
    network_expanded: bool,              // selected-system network detail
    selection_highlight_active: bool,    // transient reverse-video highlight
    eggpool: Option<EggpoolState>,       // EggPool pane state (None if unconfigured)
}
```

**Display order:** Online systems first (stable order), then offline/pending.
**Viewport:** Computes visible range for mixed-height entries (legacy normal =
5 rows, network-capable normal = 6 rows, condensed = 1 row). Selected-system
drive and network detail lines are added centrally, so resize and scrolling do
not rely on renderer-only offsets. Both view modes share
`valid_drive_detail_count`, so a legal v2 payload with `drives: None` and
`disk_io: Some(..)` reserves the same table-heading and `I/O TOTAL` rows in
normal and condensed. Selected system is always visible. **Too-small threshold:**
the minimum height is computed from the viewport's actual top entry (resolved
from `viewport_top_id` the same way `layout::compute_viewport` derives it), not
`display_order()[0]`, so a shorter top entry that fits does not raise a false
too-small diagnostic.

**First-batch snap:** `AppState::apply_batch` snaps `selected_id` and
`viewport_top_id` to `display_order()[0]` only when `last_applied_generation
== 0` before the batch is applied (the first accepted poll batch).
Subsequent batches preserve the existing selection/viewport semantics.
`Ctrl-R` does not re-snap.

**Re-anchoring on a live→dead transition:** `viewport_top_id` and
`selected_id` both name a *host*, but the display order is reachability-sorted,
so a host that fails is pushed to the bottom of the list. An identity anchor
therefore follows the host it names down, and takes the whole window with it:
when the anchored host is the one that fails, every live host above it leaves
the screen. `AppState::repair_viewport_anchor` re-anchors the window to the
host that now occupies the anchor's previous display position (preferring a
live one), so the dead host moves to the bottom of the list and the window
stays where it was.

The selection needs the same repair, because the window is kept on the
selected system: `AppState::repair_selection` moves the selection to the live
host that took the failed host's place. Without it, a selection left on a
failed host drags the window down to the bottom of the list and undoes the
anchor repair — which is what let the defect survive in a pane too small to
hold the fleet, the case a fleet that fits on one screen cannot show. The
anchor and the selection are repaired independently (they name different hosts
in general) but by one rule, `AppState::live_replacement`, so when they name
the same host — the usual case, since the top of the list is both — they
agree.

Both repairs fire only when the host **failed**: it was `Online` and is now
`Offline`. `Pending` means "no poll result received yet", so a host that was
reset to pending has not failed — a reload repointed it on purpose, and a
client daemon that restarts rebuilds the fleet as pending. They also fire
only when the host's **target is unchanged**, so a host a reload repointed is
not treated as a failed host. An anchor that merely shifted *up*, because
hosts above it went offline, still names the same top row and is left alone.
The window must not slide when unrelated hosts change state. Both repairs are
part of the single fleet writer (`AppState::adopt_snapshot`), so there is
still exactly one scroll model. The selection repair runs before
`repair_cron_selection`, because the retained cron job is derived from the
selected system.

**Pane repair and cycling:** a reload can remove the active pane's content, so
`adopt_snapshot` repairs it inside the same fleet write: EggPool falls back to
Systems when the entry is gone, and Systems falls back to EggPool when the
fleet is empty and EggPool exists. An EggPool-only config starts on EggPool on
the first document. `h`/`l` cycling reaches EggPool whenever it exists — even
with an empty fleet — and returns to Systems when systems exist, so no pane is
stranded or unreachable; leaving Systems clears the transient selection
highlight.

**Visual vs. logical selection (Plan 087):** `selected_id` is the
persistent logical selection that drives `d` (drive expansion), `n` (network
expansion), and
viewport behavior. `selection_highlight_active` is the transient
visual-highlight flag that drives the reverse-video styling. Startup
sets both: the logical selection is deterministic but the highlight
is `false`, so the renderer never opens with a reversed row.
Selection-changing Systems actions (`j`/`k`, page movement, `g`/`G`)
set the highlight to `true`; the event loop arms a one-shot ten-second
deadline. When the deadline fires, the loop dispatches
`Action::ClearSelectionHighlight`, which flips the flag back to
`false` without touching `selected_id`. Pane changes away from Systems
also clear the flag immediately so a stale reverse-video row cannot
reappear when the operator comes back.

### Terminal lifecycle

- `terminal.rs` — raw mode, alternate screen, cursor hiding, panic hook
- `input.rs` — dedicated thread reading crossterm events, bounded channel; only Press/Repeat actuations become actions
- The event stream is initialized before raw mode is entered
- Restore on normal quit, error, signal, and panic paths
- On Unix the TUI shutdown selects both Ctrl-C and SIGTERM (falling back to
  Ctrl-C alone if signal registration fails), so a supervisor stop restores the
  terminal through the same path; Windows keeps Ctrl-C only

### Key bindings (Vim-style)

| Key | Action |
|-----|--------|
| `j`/`k` (or `Up`/`Down`) | Move down/up |
| `h`/`l` (or `Left`/`Right`) | Previous/next pane |
| `v` | Toggle normal/condensed view |
| `d` | Toggle drive expansion |
| `n` | Toggle network detail expansion (legacy systems are a no-op) |
| `g`/`G` | First/last system |
| `f`/`b` (or `PageDown`/`PageUp`) | Page forward/back |
| `Ctrl-D`/`Ctrl-U` | Page forward/back (aliases of `PageDown`/`PageUp`) |
| `Ctrl-R` | Reload Systems config, hot-apply polling settings, and poll immediately, or refresh EggPool |
| `q`/`Esc`/`Ctrl-C` | Quit |

### Width degradation

The header line drops lower-priority segments as width decreases:
- < 32 cols: no load/cores
- < 50 cols: no OS
- < 80 cols: no kernel/arch

Plan 087 adds a strict integer-safe compact-mode policy for the normal
metric rows: when the longest *natural* suffix across the entire
online fleet satisfies `longest * 4 > terminal_width`, every metric
row in the current render drops the entire suffix region (percentage,
core counts, byte counts). The `[` and `]` columns still align, the
bar gains the cells that would otherwise be the `]` separator, and
resizing wider dynamically restores the suffix without touching
application state. The decision is made per render from
`should_suppress_suffix(width, longest_natural_suffix)` and lives on
the fleet-wide `MetricFleetLayout { label_width, bar_width, show_suffix }`.

Plan 087 also changes the header line: the `IO` token is omitted
entirely (no placeholder, no doubled separator) when the snapshot is
unsupported (`cpu_iowait_supported == false`) or when the
capability is supported but the current `iowait_pct` value is missing.
The UI never infers a zero from a missing measurement.

### UI views

**Normal view** (`ui/system_block.rs`): each online block has five rows when
its current snapshot lacks network telemetry and six rows when its snapshot
exposes it. Mixed fleets may therefore have different vertical block heights:
1. Header (name, IO if available, load, cores, OS, kernel, arch)
2. CPU bar
3. MEM bar
4. SWP or COMMIT bar (platform-dependent)
5. DISK aggregate bar + optional drive detail rows
6. NET aggregate bar, only for systems with network telemetry

The mixed-fleet policy is deterministic: each system omits NET when its own
snapshot lacks network telemetry, while zero-throughput and unknown-capacity
snapshots retain a valid NET row. CPU frequency is per-system
optional and is formatted by the client after the core count.

The active metric rows share one fleet-wide label width and one
fleet-wide `bar_width`; their opening `[` and closing `]` always occupy
the same terminal column across every online system. Geometry is
computed once per render via `build_metric_rows`,
`compute_fleet_metric_layout`, and the private `resolve_system_suffixes` helper; the
layout population includes every online system with a current
normalized snapshot, not only the entries returned by `compute_viewport`,
so scrolling does not cause horizontal reflow. Metric rows are indented
by exactly four spaces. The disk aggregate suffix is rendered as
`<used bytes> / <total bytes>` so the slash denominator matches the
percentage calculation; explicit caller-available capacity remains
preserved by the normalized model and is surfaced only through the
expanded drive detail rows. Unavailable metrics render `—` rather than
fabricating a `0.0%`, and any non-finite percentage input (`NaN` or infinity)
renders the same unavailable marker. Plan 086 threads the fleet `MetricFleetLayout`
through `resolve_system_suffixes` (via the shared `metric_prefix_width`
helper) so mixed `SWP`/`COMMIT` fleets budget and render suffixes
against the same structural prefix width.

Normal metric rows are cached cross-render in a renderer-local map keyed by
stable system ID and a compact render key containing only values that affect
row text and NET presence. Cached rows retain natural and percentage-only
suffix forms. Each render builds an index-aligned optional row table so
visible entries do not search the fleet repeatedly. Condensed values are
cached cross-render in `HashMap<stable ID, {CondensedRenderKey,
Rc<PreformattedValues>}>` (the key includes label and port, so a port-only
edit invalidates the memo), not reformatted every render; condensed
measurement borrows configured names/hosts.

Production polling consumes owned `PollBatch` payloads through an internal
reducer path, moving normalized identity/detail strings and collections. The
borrowed `apply_batch(&PollBatch)` and normalization constructors remain the
compatibility/reference paths. Ordered scheduler results use positional
stable-ID matching with a safe fallback for reordered or synthetic batches.

**Offline rendering (normal view, `ui/system_block.rs::render_offline`):** When the
configured client name is set the row reads `name@host:port offline`;
otherwise it reads `host:port offline` and never duplicates the host.
The configured client name persists on `SystemEntry.name`; the daemon's
`system.name` is not used for client-side display. When the accepted poll
failure carries provenance, the stable category is appended inside the
existing width budget (`offline (refused)`,
`offline (http) HTTP 503`); pending rows never carry a reason. Provenance
is stored in `AppState` (`SystemState::offline_reason`, set from
`PollOutcome::offline_reason()` on accepted failures and cleared by
accepted successes in the same generation), never recomputed by the
renderer and never sourced from transport error types.

**Expanded drive rows** (`d` in normal or condensed view, shared between
`ui/system_block.rs` and `ui/condensed.rs`): one table layout per
selected system, computed from every eligible drive before the visible
subset is rendered. The full shape is
`<name>  <used> / <total>  (<remaining>) <percent>`. Remaining uses
explicit `available_bytes` when present, otherwise the compatibility
fallback `total_bytes - used_bytes`. Percent always uses
`used / total`. Narrow terminals degrade through Compact
(`name  (remaining) percent`) and Minimal (`name  percent`) without
overflow. The header is rendered per selected `DriveDetailMode` with the same
column widths and alignment as the rows (`DRIVE/MOUNT`, `USED`/`TOTAL`,
`REMAIN`, `PERCENT`, and `R/s`/`W/s` only in modes that show them), so a
table heading never names dropped columns or shifts the rows beneath it. Plan 086 centralizes the indent/gap/separator cells as named
constants (`DRIVE_INDENT_CELLS`, `DRIVE_GAP_CELLS`, `DRIVE_SLASH_CELLS`)
shared between the fit calculation and the renderer, and rewrites the
Compact fallback so Compact considers a truncated name before falling to
Minimal.

When v2 disk-I/O telemetry is present, `d` adds a table heading, optional
`R/s`/`W/s` columns (including the `Throughput` fallback tier: name + rates),
and an `I/O TOTAL` line. A drive receives a rate only
when exactly one daemon device record names that mount; ambiguous or missing
associations render `—`. The aggregate line is always taken from the daemon's
aggregate and is never recomputed from visible drive rows.

**Network detail** (`n`): the independent expansion adds one aggregate summary
followed by the normalized interface order, including loopback when supplied.
Each row includes Rx/s and Tx/s and shows link capacity where available.
Aggregate utilization uses the maximum valid directional percentage; an
unknown capacity leaves the percentage as `—` while preserving raw rates.

**Condensed view** (`ui/condensed.rs`): One row per system with tier-appropriate
columns based on terminal width (Wide ≥ 64, Medium 48-63, Narrow 30-47,
Minimal < 30). Header and online rows use one shared
`CondensedTableLayout` (`compute_condensed_table_layout` +
`render_header_line` + `render_online_row`) so headings and values
always occupy the same terminal cell. HOST is the flexible/truncatable
column; numeric columns remain intact whenever the natural fleet widths
fit, and the layout falls back to the next narrower tier before any
numeric column is clipped. Plan 086 widens the HOST budget to include
every visible system name (online/offline/pending) so offline/pending
rows never collapse to anonymous status text, and decouples status-row
width budgeting from the online numeric table so the status never
erases the device identity.

Plan 087 keeps the condensed `IOWAIT` column unchanged: an unsupported
or missing value still renders the unavailable em-dash inside its own
column, distinct from the normal-header `IO` token which is now
omitted entirely.

Online rows (normal header and condensed HOST) render the configured name, or
the bare host when no name is configured, **without** the port: the online row
is a one-line identity/metric summary and the condensed HOST column is the
most width-constrained. Normal-view offline/pending rows keep the full
`name@host:port` form because there is no metric row to disambiguate them.
Condensed status rows (`ui/condensed.rs::status_line`) render truncated
`name|host + status` only (no `@host:port` in text); identity is preserved via
the fleet-wide HOST budget. `CondensedRenderKey` still carries the label
*and* the port separately, so a port-only config edit still invalidates a
memoized row. The stable failure category is **not** condensed away: an offline
status row appends the same ` (refused)` / ` (http) HTTP 503` suffix the normal
view renders, inside the same width budget, because the compact view is the
same operator surface and must not drop the only statement of *why* a system is
offline. A pending row has no poll result and so never carries a reason. Before
truncating the suffix, `status_line` reserves up to `MIN_STATUS_NAME_CELLS`
(8 cells) for the identity, bounded by the room left after the essential
status/category text, so a long offline reason cannot consume the whole row and
collapse distinct systems to identical status text while the failure category
stays visible; the name and suffix then share the remaining width.

Condensed tiers add `NET` between `DISK` and `LOAD` where the tier fits:
Wide includes `NET` and `IOWAIT`, Medium includes `NET` and `LOAD`, Narrow
includes `NET`, and Minimal retains only HOST/CPU/MEM. Natural-width fallback
may choose a narrower tier or truncate HOST, but never clips a numeric cell.

## Configuration

Endpoint parsing accepts IPv6 link-local zone identifiers in either bare
`fe80::1%eth0` or URL-escaped `%25eth0` spelling. Persisted endpoint hosts use
the URL-safe `%25` separator so the poller can construct valid HTTP URLs.
Bracketed endpoint syntax is reserved for IPv6 literals; URL construction
returns normalization errors instead of falling back to raw host text. An
encoded `%25` separator without a zone name is rejected rather than persisted
as a malformed host. A zoned endpoint is polled with a zone-free HTTP URL plus
an interface-scoped address pinned through eggfetch's `resolved_addresses`
(`poller::request_target`); a cached `ResolutionFailed` is retried at the start
of each later generation from the retained host and zone (the blocking lookup
runs off the async executor), so an interface that becomes available recovers,
while static `InvalidHost` errors stay cached; failure still maps to
`DnsFailure` for metrics and to a cron transport error. `gregg add` accepts a
zoned IPv6 HTTP URL
(including path/query), treats a portless bracketed IPv6 URL as the default
port so `cmd_add` reports `ExplicitPortRequired`, rejects HTTPS zoned input as
`UnsupportedScheme`, and rejects credentials as `HasCredentials`. EggPool has
no zone-ID support.

```toml
config_version = 1
refresh_seconds = 5
request_timeout_ms = 1500
max_concurrent_requests = 16
# Retained for configuration compatibility; `gregg add` requires an explicit port.
default_port = 11310

[[systems]]
id = "550e8400-e29b-41d4-a716-446655440000"
host = "web-01.example.com"
port = 11310
name = "Web Server 01"

[eggpool]
scheme = "http"
host = "localhost"
port = 11300
api_key_env = "EGGPOOL_API_KEY"
```

Platform defaults:
- Linux: `$XDG_CONFIG_HOME/gregg/gregg.toml`
- macOS: `~/Library/Application Support/gregg/gregg.toml`
- Windows: `%APPDATA%\gregg\gregg.toml`

A relative explicit `--config` path is absolutized before the config store,
client-daemon identity, and startup target are constructed, so changing the
process working directory cannot select a different daemon or artifact.

### Cross-process locking

- Unix: `flock(2)` advisory lock on `<config>.lock`
- Windows: `LockFileEx` exclusive lock on `<config>.lock`
- Timeout: 5 seconds

Only contention is retried. The Unix path inspects `errno` and accepts
`EWOULDBLOCK`/`EAGAIN` as "someone else holds the lock"; anything else
(`EBADF`, `EINVAL`, `ENOLCK`, `ENOTSUP`) is surfaced immediately as
`ConfigError::Io` instead of being misreported as a 5-second
`LockTimeout`. The Windows branch reads `GetLastError` and retries only
`ERROR_LOCK_VIOLATION` (`0x21`) and `ERROR_IO_INCOMPLETE` (`0x3E4`), surfacing
every other failure as `ConfigError::Io` with the raw OS error.

Every persistence path — `mutate`, `mutate_with_result`, `edit_transaction`,
and the public `ConfigStore::write` — takes the same in-process mutex and
cross-process file lock, so no API can bypass the documented protocol and
lose a concurrent update. Stale temp cleanup skips `.gregg-edit-*` transaction
temp files unconditionally, so a slow active `gregg edit` cannot have its temp
deleted underneath it (a crashed edit may leave its temp behind).

Config mutations are synchronous because they use bounded OS-lock polling and
filesystem I/O. The CLI performs them before creating its Tokio runtime;
library callers from async tasks must move the mutation to a blocking thread.

### Stored endpoint validation parity

`Config::validate` enforces the same host and name rules that `gregg add`
enforces through the CLI parsers, so a hand-edited config fails validation
instead of surfacing later as a `NetworkError` or an unrenderable
`nickname@host:port` string:

- `host` rejects a scheme, path, query, fragment (`host#frag`), credentials
  (`user@host`), IPv6 brackets, whitespace, and control bytes.
- a host containing `:` is rejected unless it is a valid IPv6 literal after
  zone handling (`web:01` cannot produce an invalid bracketed URL); the same
  normalization guards stored config validation and `gregg eggpool add`.
- `name` rejects surrounding whitespace, control bytes, and `@ : /`, matching
  `endpoint::validate_name` (reported as `ConfigViolation::InvalidName`).
- `gregg eggpool add` accepts IPv6 zone IDs (`fe80::1%eth0`,
  `[fe80::1%25eth0]:11300`) and stores the URL-safe `%25` form, exactly like
  `gregg add`.

### CLI subcommands

| Command | Purpose |
|---------|---------|
| `add <host:port or http://host:port/> or nickname@host:port>` | Add endpoint with required explicit port (a zoned IPv6 HTTP URL is accepted; a portless bracketed IPv6 URL reports `ExplicitPortRequired`); `--name` and an inline `nickname@` are mutually exclusive; persisted fields are normalized `host`/`port` and optional `name` |
| `list` | List configured endpoints |
| `remove <host\|host:port>` | Host-only removes all endpoints on that host; `host:port` removes one exact endpoint |
| `refresh` | Set the global polling interval (seconds) |
| `edit` | Open config in editor |
| `version` | Print client version |
| `update` | Thin CLI adapter over the shared `gregg-update` mechanism (binds program identity, preserves variant structure with program-prefixed `Display`); candidate preparation lives in `gregg-update`, while the client adapter owns launch-locked quiesce, replace, and relaunch |
| `uninstall [--dry-run] [--purge]` | Remove only the exact invoked client executable (sibling `greggd` survives; no directory recursion); config preserved by default, `--purge` removes only the resolved config file after successful Unix Cargo package removal, `--dry-run` shows Cargo plus config intent without mutation; preflights the executable directory, the configuration directory when `--purge` removes it, and the owned startup artifact's directory before stopping the daemon or removing startup entries; Windows Cargo-owned installs print the zero-mutation handoff; never inits the TUI runtime |
| `eggpool add/list/remove` | Manage the single EggPool endpoint; adding another requires `--replace` and reports a configuration conflict otherwise. `list` is read-only and is not classified as a config mutation, so it does not trigger a daemon reload |

## EggPool

Optional summary pane for EggPool API metrics. Separated from greggd polling.

**Client** (`eggpool.rs`):
- Dedicated `eggfetch_core::Client` (lean `standard-http1` + Rustls
  profile: redirect following not compiled, two idle per host, explicit
  five-field whole-request deadline with absolute `total` through
  response-body EOF, 16 KiB client-wide decoded-body cap, no automatic
  retry), isolated from Systems polling
- Summary plane: `/api/stats/summary?period=...` with a per-request 16 KiB cap
- Health plane (Plan 152): `/api/status` with a per-request 1 MiB cap aligned
  with EggPool's own bounded status client. The client-wide default stays at
  the summary bound, so raising this one route never widens the summary route.
- Request-local `AuthScheme::bearer`. A key that is *present* but cannot be
  encoded into a valid `Authorization` header is `InvalidApiKey` on **both**
  planes: the summary plane used to report it as `InvalidSummary`, which
  claimed a malformed response body for what is a local credential fault, and
  disagreed with the health plane about the same key. Secrets never enter
  outcomes, logs, or URLs
- Bearer token from environment variable (never stored in outcomes)
- An absent or empty key stops the summary request as `MissingApiKeyEnv` but
  still sends the health request unauthenticated, because EggPool keeps
  `/api/status` authenticated even when the dashboard is public; the server's
  own 401/403 answer is authoritative

**Health plane** (`/api/status`, Plan 152):
- `EggpoolProxyHealth` (`Ready`/`Degraded`/`Unready`),
  `EggpoolProviderHealth` (`Ready`/`Degraded`/`Unavailable`/`Disabled`/`Unknown`),
  and `EggpoolProviderObservation` (`Verified`/`Failed`/`Stale`/`Never`) are
  `EggPool`-reported facts, never inferred from a transport failure
- `schema_version` must be `1`; a future version is `UnsupportedSchema`, and an
  unrecognized proxy status or an out-of-contract payload is `InvalidStatus` —
  both explicit, nonfatal, and never invalidating the summary plane
- Bounded before rendering: provider rows ≤ 256, provider IDs ≤ 96 bytes,
  reason codes ≤ 64 bytes, finite non-negative uptime. These are the exact
  producer-owned bounds (`MAX_STATUS_PROVIDERS`, `MAX_PROVIDER_ID_CHARS`,
  `MAX_REASON_CODE_CHARS`), not conservative substitutes
- The decoder mirrors EggPool's serialized `ProxyStatusSnapshot` (Plan 153):
  account counts are read from `proxy.routable_accounts` /
  `proxy.enabled_accounts`, and provider identity/observation come from
  `providers[].provider_id` / `providers[].last_observation`. The fixture that
  qualifies the contract records its upstream repo/commit/type provenance, and
  no serde alias preserves any non-upstream field name
- `EggpoolHealthFetchOutcome` keeps 401 (`AuthenticationRequired`), 403
  (`Forbidden`), and 404 (`Unsupported`, not a statistics failure) distinct
- Status reads never trigger an outbound provider probe, quota use, or
  mutation
- `AppState` owns health separately (`health`, `last_health_success_at`,
  `last_health_attempt_at`, `last_health_error`). A failed health refresh keeps
  the previous snapshot visible but marks it stale; summary success/failure
  updates only summary state and vice versa. A period applies to the summary
  payload only.
- The worker reads both planes concurrently inside its single request task, so a
  slow or unavailable status route never delays a valid summary, and one result
  carries both outcomes rather than a collapsed success/failure.
- TUI: a compact header `Health: <ready|degraded|unready|unknown>` token
  (dropped before the identity/window tokens at narrow widths) plus an optional
  bounded footer count such as `Providers: 2 ready · 1 degraded · 1
  unavailable`. Footer priority: worker diagnostics, summary failure, provider
  counts. The four metric rows never change.
- Host normalization errors, including URL forms unsupported by the pinned URL
  parser, are reported as `InvalidEndpoint` rather than transport failures.
  Body-stage typed timeouts map to `Timeout`; ordinary post-header body
  failures stay `NetworkError`.

**Worker** (`spawn_worker`):
- Background task holding one `EggpoolDesiredState` watch receiver and a
  bounded result channel
- 60-second passive refresh when active
- Generation-based staleness like greggd polling
- Plan 151: desired state (`active`/`period`/`generation`) is published
  synchronously and capacity-free, so the input path never waits on the
  worker and no activation, period change, manual refresh, or deactivation
  can be discarded under pressure
- The worker converges on the newest desired state, coalescing states it did
  not observe individually, aborting obsolete in-flight work, and arming a
  fresh request-relative deadline only after a request completes
- Convergence is live **while a completed result is backpressured**, not just
  while an HTTP request is in flight. The bounded four-slot result channel is
  the one place the worker can park after a fetch has already finished, and
  Plan 176 had made only shutdown observable there. `deliver_result_or_interrupt`
  therefore selects cancellation, then `control_rx.changed()`, then the result
  reservation, and inspects the newest retained state with `borrow_and_update()`.
  A state that is inactive, or active with a different period or generation,
  abandons the completed result and is handed straight back to the worker to
  converge on — so leaving the pane, or switching window, is never delayed
  behind a result slot nobody is draining
- An *equivalent* publication is consumed and the wait continues: the completed
  result is still the answer for that state, and discarding it would turn a
  redundant repaint into a silently lost result
- Ordering is `biased`: shutdown first, then the superseding state, then the
  send. The newest intent is authoritative, so an obsolete completed result
  need not be delivered ahead of intent already known to be newer
- The slot is taken with `reserve()` rather than by sending directly, so a lost
  race returns the value instead of consuming it
- Passive refresh is armed **only** after a delivered current result; an
  abandoned one arms nothing, because a deadline for superseded intent would
  schedule a fetch nobody asked for
- This is not license to make delivery lossy: with no shutdown and no
  superseding state the four-slot channel applies ordinary bounded backpressure
  and results are never dropped
- Deactivation aborts in-flight work, clears the passive deadline, and emits
  no synthetic result; passive refresh reuses the reducer generation
- Cancellation aborts in-flight work and terminates the worker without a
  queued shutdown command; a closed control channel surfaces
  `EggpoolWorkerState::WorkerUnavailable`

**Local worker state** (`EggpoolWorkerState`):
- `Idle`, `Refreshing` (Gregg published a current **active** desired request and
  awaits its result), `WorkerUnavailable` (Gregg's local worker/control path is
  gone)
- `Refreshing` is only ever published for a converged-*active* intent. An
  inactive desired state aborts in-flight work and emits no synthetic result,
  so a deactivation must return the field to `Idle` rather than await an answer
  that cannot arrive — the reducer's only escape for "a request that will never
  arrive" is `EggPoolFetchOutcome::Cancelled`, which is never constructed. Both
  ordinary deactivations reach this path: a fresh client whose pane is closed
  (its first intent is `{active: false}`) and the pane closing on the last
  attached frontend. Deactivation still supersedes, so the generation moves and
  a result the worker already fetched is rejected as stale.
- These describe Gregg machinery only. EggPool's own proxy and provider
  service health is a separate fact (Plan 152) and is never inferred here.
- The former `Busy` variant existed only because a full bounded command queue
  dropped the requested transition; it was removed with the queue.

The CLI permits one configured EggPool endpoint. A second `eggpool add`
without `--replace` returns the dedicated `EggpoolAlreadyConfigured`
configuration violation; `--replace` updates the existing entry.

Plan 070 evaluated replacing the command channel with a latest-state `watch`
channel and rejected it as an unreduced state machine; commit `d31d72f` then
adopted nonblocking `try_send` plus `Busy` so the input path could never wait
on a slow worker. The 2026-10-02 review found that drop-on-full can leave
reducer intent and worker intent divergent, including a dropped `Deactivate`
that leaves passive polling armed after returning to Systems. Plan 151
supersedes both designs: `watch` publication is synchronous and capacity-free,
so it cannot block the input path and cannot discard a state-changing
transition. Commit `d31d72f` remains a truthful historical record.

**Periods:** `Hour`, `Day`, `Week`, `Month` — cycled with `longer()`/`shorter()`

**The advertised window is the converged one.** With more than one frontend
attached, the worker is driven with the shortest *active* window across all of
them, and that same value is what fleet state carries. Fleet state must never
hold one frontend's requested period: the reducer accepts a result only when the
period matches, so writing a per-frontend value would reject every result the
worker actually fetched and leave both panes on `Refreshing` with no error. A
frontend that asked for a longer window than the convergence sees its request
recorded and the converged window displayed — the pane only ever shows a period
the daemon actually fetched.

Convergence has to reach the fleet on **every** path that changes the window or
active state, not only on the request path. A disconnect removes an intent and
has no request of its own, so if the fleet learned about a departing window or
active state from requests alone it would keep the old period while the worker
switched: every later result is rejected, the surviving panes freeze on their
pre-disconnect summary, and the worker burns a request per interval with all of
them discarded — or, with the period unchanged, the pane stays `Refreshing`
with nothing able to resolve it while an obsolete result is still accepted. A
converged window or active-state change also mints a fresh worker generation,
or the worker returns the previous generation's result and the reducer rejects
that as stale too.

**Summary fields:** accounted tokens, cache read ratio, output tok/s, avg TTFT

## Tests

### Unit tests

Every module has inline `#[cfg(test)]` tests:

| Module | ~Lines | Coverage |
|--------|--------|----------|
| `cli.rs` | 30+ tests | CLI parsing, add/remove/replace, port resolution |
| `config/` | 60+ tests | Validation, atomic writes, cross-process locking (`model`/`store`/`validation`/`lock` behind the `src/config.rs` façade) |
| `state.rs` | 35+ tests | Batch application, selection, viewport, config rebuild |
| `event.rs` | ~21 tests | All key mappings, modifier handling |
| `poller.rs` | 30+ tests | Mock servers for all failure modes |
| `scheduler.rs` | 20+ tests | Generation monotonicity, concurrency bounds |
| `ui/mod.rs` | 40+ tests | Buffer tests for all view modes and widths |

### Integration tests

- `mixed_fleet_evidence.rs` — spawns 9 fixture modes + refused endpoint,
  verifies first-batch outcomes, state transitions, recovery
- `sustained_workload.rs` — `#[ignore]`, runs for configurable duration,
  exercises full polling loop, validates generation invariants

### Test helpers

- `FakeClock` — manually advancing clock for deterministic testing
- cross-process lock contention is covered by the test-only `lock_helper` target, gated behind the private `test-helper` feature

## Cron observability (Plan 166)

A third plane, owned by the client daemon like the other two and for the same
reason: a per-TUI poller would multiply the fleet's request budget by the number
of open windows, and closing one window would silently stop a fraction of what
the operator is watching.

### Two unequal fetch planes

`/v2/scheduler` is read on a 30-second cadence for every configured system. It
carries only scalar per-job state and no command output, so it is cheap.
`/v2/scheduler/history` is the largest document in the system and is fetched only
on first support discovery and when the summary's `history_revision` changes. A
cadence slower than the metrics interval is deliberate: a load-delayed transition
is visible on the order of a minute, which is fast enough for an operator
watching Gregg and slow enough that scheduler observability does not double a
five-second fleet's request count.

A fresh daemon runs **exactly one** round at startup and then one per period.
`tokio::time::interval`'s first tick is already due, so awaiting it straight
after a startup round fired a second back-to-back round and asked every endpoint
twice before the daemon had learned anything; `interval_at` puts the first
deadline one interval out instead. `MissedTickBehavior::Delay` stays, so a slow
round is never followed by a burst of catch-up rounds.

Each round observes endpoints with a **fixed bound of four reads in flight**,
never a sequential walk. Sequential order meant one endpoint's request deadline
delayed every system behind it, so the effective fleet cadence became a multiple
of the nominal 30 seconds for reasons that had nothing to do with the remote.
Four removes that head-of-line wait and still caps concurrent scheduler requests
far below the metrics scheduler's own in-flight bound, so the two planes cannot
add up to a burst. The bound is a constant, not configuration. Nothing is
spawned: a round is one bounded set of futures on the worker's own task, so a
reload or shutdown drops at most those few reads and none outlives the worker.

### A reload preempts the round it lands in

Reload and cancellation are selected **inside** an active round, not only between
rounds. Waiting until the round finished made reaction time proportional to the
superseded fleet: with a window of four and a request deadline that can reach a
minute, an accepted reload sat behind a stored permit while the worker burned
through `ceil(fleet / 4)` timeout waves — so "reload wakes the worker
immediately" was materially false, and a newly added or repointed system could go
unobserved for minutes.

When reload wins, the round stops enqueueing work, drops its in-flight requests
(the futures are the requests, so dropping them cancels them), and returns a typed
outcome. The worker then re-reads the endpoint list, prunes history-gate keys
absent from the new normalized target set, and starts a fresh round at once —
without waiting out the cadence. Cancellation ends the worker the same way, so
shutdown does not wait on a remote request deadline either. The concurrency bound
is unchanged and rounds never overlap: a tick that comes due during a long round
is handled by `MissedTickBehavior::Delay`.

"Preemptible inside the round" covers **both** places a round can wait, not just
the HTTP reads. A fetch that has already finished still has to reach the bounded
64-slot worker-to-engine channel, and that send is the one await that can park
for an unbounded time — the engine is the only receiver, so a full channel means
"not draining". `deliver_observation` therefore selects cancellation, then
reload, then the send, rather than awaiting `send` bare. Without it a reload
could sit behind receiver capacity for work the operator had already superseded,
which made the claim above false under exactly the pressure it exists for.
Reload and cancellation are ordered *ahead* of the send so a slot freeing at the
same instant as a stored signal cannot let the obsolete observation win, and its
pending history-gate commit with it.

This is bounded loss of superseded work, not lossy steady-state delivery: with
no reload and no cancellation the send still applies ordinary backpressure and
the round waits for a slot rather than dropping an observation. The channel stays
bounded at 64 and the in-flight window at four.

### One publication per real change

A frontend document is republished when the **operator-visible** scheduler state
changes — capability, the summary's job rows, the `(epoch, revision)` the
retained records are keyed by, or the stale marker — compared around the write
rather than guessed from a revision counter. `history_revision` is a *history*
revision: it does not move for an ordinary live transition (idle → waiting, a job
starting, a load gate appearing, a next-due advancing), and judging "changed"
from it alone let a valid newer summary sit in the cache unpublished until some
unrelated metrics event forced a document. The same blindness hid error recovery,
because a successful read clears the error while epoch and revision can both be
unchanged. `generated_at_unix_ms` and the local attempt/success timestamps are
excluded from that comparison, so an unchanged successful poll publishes nothing;
a successful read is still recorded as the latest *attempt*, which is bookkeeping
rather than something a row draws.

### A summary and its history are one pair

Summary and history are two independent requests, so a `greggd` restart or a
history change between them yields summary A with history B. That pair is not
history: it is never merged, never advances the history gate (which would tell
the next summary *for B* that its history was already downloaded), and is
reported as a scheduler-scoped `Incoherent` diagnostic while the valid summary is
kept. `generated_at_unix_ms` equality is deliberately not required — a
live-state-only publication can legitimately rebuild the pair without changing
retained history. The next cadence retries.

### Scheduler state is target-bound

A cron observation carries the endpoint it actually polled, exactly like a
metrics result. `Ctrl-R` can repoint a stable id while the old target's scheduler
request is still in flight, and that late answer belongs to a target the
configuration no longer contains, so the engine drops it at the boundary that
knows the current config. Repointing also clears that id's capability, summary,
error, and retained history: all of it described a machine that is no longer
configured here. The history gate is keyed by `(system id, normalized host,
port)` for the same reason — a gate keyed by id alone let a new target inherit
the previous target's "already fetched" answer whenever the two reported the
same epoch and revision. An equivalent spelling of the same normalized endpoint
changes neither, so rewriting a config by hand does not silently discard history.

A coherent pair advances the gate **only after its observation has been handed to
the engine**. Settling a fetch and delivering what it produced are two steps, and
settling used to advance the gate itself: a document that was then dropped — by a
reload preempting the round, by cancellation, by a blocked hand-off abandoned to a
signal, or by the engine channel closing — still told the
next round "already fetched", so an equivalent or unchanged target could suppress
its history fetch indefinitely while no cache ever received a byte. `settle` now
returns the observation plus a *pending* gate commit, and the round applies that
commit only after the bounded worker-to-engine channel accepts the observation.
Every non-delivery path — superseded, cancelled, or undeliverable — returns before
that line, so no abandoned observation can ever reach it. The invariant is
simply: **"the gate says fetched" implies the coherent document reached the
engine.** The gate stays worker-private; "delivered" means accepted by that one
bounded channel, and no acknowledgement traffic was added.

### Epoch is part of every identity

The gate compares `(epoch, revision)`, not revision alone, and records are
deduplicated by `(epoch, sequence)`. A restarted `greggd` resets
`history_revision` and can reset it to the same small value it used before, so a
revision-only gate concludes "nothing changed" and never fetches the new epoch.
A remote also legitimately reissues sequences from zero, so a sequence-only
identity would drop the new epoch's records as duplicates. **Never key scheduler
state on `sequence` alone.**

A new epoch does not rewrite the previous one: previously observed records are
retained, tagged with the epoch they were observed under, and a job's *state*
comes only from the current epoch's summary. Claiming an old pending job is
still pending across a daemon restart is fabrication.

### Bounded, memory-only, and reproducible

Three bounds, because per-job depth alone does not survive
`endpoints × jobs × depth`:

1. per-job depth (`[cron] cache_history`, max 50),
2. a global record ceiling across every system, job, and epoch, and
3. the remote contract's per-stream output cap, which bounds a record's size and
   so makes a record *count* a real memory bound.

A fourth bound sits beside them: **a per-system ceiling on retained job
histories** (`MAX_CRON_JOBS_PER_SYSTEM`, 64). A remote configured with more jobs
than that is a supported configuration, not a misconfiguration, so the client
must bound it rather than grow per remote configuration. It is enforced
unconditionally on every history merge — including a history-only system with
no summary yet — separately from the stale-job sweep, which answers a different
question (has this job gone away) and is a no-op when every cached job is
still live.

The global ceiling is a **constant, not a setting**: a user who raises the
per-job depth must not be able to turn a bounded cache into an unbounded one.
Eviction is oldest-first fleet-wide, tie-broken by `(system, job)`, so identical
inputs evict the same record. Nothing is written to disk; a client-daemon restart
reseeds from the remote. `display_history` is a *viewport* and is clamped by the
daemon when it publishes, so a frontend cannot make the document larger than the
local bound. A reload that lowers `[cron] cache_history` takes effect on records
already held: `FleetState::reconcile_systems` calls `CronCache::set_per_job`,
which truncates oldest records first, recounts the global total, and reports
whether the depth changed; `display_history` is reconciled in the same pass.
`CronCacheShallowerThanDisplay` is reported only when both values are
individually within range, so `cache_history = 0` reports only its range
violation.

### Two-tier local publication

There is no second socket. The summary always rides along in the existing
document; history records are included only for systems a frontend has open. The
reduction is a union with a per-pair maximum depth, which is order-independent
and retires on disconnect.

**The intent governs transmission and never fetching.** This is the load-bearing
distinction: the daemon polls with no TUI attached, so opening the pane in ten
windows costs the fleet exactly what zero windows cost. A cron intent the
control channel refused is re-offered when a document arrives — both EggPool
and cron intents are derived from the adopted state on every document — so a
transient refusal cannot strand the pane.

### Capability is not reachability

`Unknown` / `Unsupported` / `Supported` / per-route `CronFetchError`, published in
a vector parallel to `systems` so the scheduler plane stays visibly separate from
the normalized metrics payload. The two are fetched on different cadences, sized
differently, and fail independently, and folding them together would make
"metrics are fine but the cron route failed" hard to express. **Nothing in the
cron plane may reach `Reachability`.** A pre-scheduler `greggd` is a healthy
daemon; marking it errored would badge every old system in a mixed fleet.

### Rendering is bounded and inert

`ui/cron.rs` takes whatever vertical budget `d` and `n` did not claim, and
truncates rows from the end in display *cells* — not bytes and not `char` counts,
which a CJK or emoji job name silently overflows. Every string that becomes a
cell is escaped immediately before construction (`sanitize_single_line` for
one-row fields such as job rows, selected-job headers, schedules, and notices;
multi-line `sanitize` for record bodies), so the guarantee is local to the
renderer rather than dependent on a distant chokepoint staying correct. **Cron
job names stay exact in `AppState` as the selection, intent, and history
identity** — sanitizing them at adoption rewrote the key the daemon's raw-keyed
cache and the published history use — and are escaped only when rendered. That
includes the diagnostics pane, which renders a config reload error verbatim: it
is the daemon's config-parser output quoted from a local file, so it is
remote-shaped text and is escaped when the document is adopted, not only where a
metrics string is built.

**A newline means two different things, and the sanitizer has two modes for
them.** `sanitize` treats `\n` as a *separator*, because job stdout and stderr
are multi-line bodies. `sanitize_single_line` treats it as an *anomaly* and
renders it `^J`, because a drive name, job name, interface name, or hostname
occupies exactly one row. That distinction is load-bearing rather than stylistic:
the cell builder drops a control grapheme instead of breaking the row, so an
unescaped newline in a one-row field is *deleted* and the text on either side
fuses into an identifier the remote never reported — `/dev/sda1\nroot` renders as
`/dev/sda1root`, a device that does not exist, with no marker that anything was
lost. `truncate_width` is the chokepoint that applies the one-row mode, because
every caller builds a single terminal line and that is the last point where the
field is known to be one row. The cron renderer also applies it at cell
construction (`inert`) for job rows, the selected-job header, schedules, and
notices; cron job names themselves remain exact in stored state as the selection
and history identity and are escaped only here.

The budget is measured, not estimated. `block_rows` builds the block once, as
ordered groups, and *both* the requested height (`desired_rows`) and the emitted
height (`render`) read that same list — so the two cannot drift, and an estimate
that no longer matches the renderer cannot silently drop the newest record. The
groups are spent in a deliberate order:

1. the `CRON` header and, when the last read failed, the stale-scheduler notice —
   which is therefore *counted*, not bolted on at render time;
2. the selected job's header and its **newest** record. This section is
   *reserved*, not merely ordered first: it is what the operator opened the pane
   for, so a sixty-job table must never be the part that gets cut;
3. the bounded window of job rows;
4. the older records.

When the rows do not fit, one row is reserved for `… more cron rows not shown`,
so the block always states what it left out, and the job window shrinks *around
the selection* rather than being cut at a fixed boundary.

The job table is a **window, not a prefix**. `job_window` follows the selected
job and clamps at both ends, so `Shift-J` past the old 24-row slice cannot make
the highlighted row disappear, and the hidden jobs are counted
(`… N more jobs above` / `below`). There is still exactly one scroll model: the
window is derived from the selection the operator already has, so no second
persistent scroll state, mouse handling, or inner scrollbar was introduced.

The renderer enforces truthfulness rules that are easy to get wrong:

- **a load row states the relation it actually means.** `greggd` deliberately
  retains the gate decision that admitted a job, so a running or idle row can
  legitimately carry a reading *below* the threshold; rendering every gate as
  `observed > threshold` printed lines like `1.20 > 8.00`, which are not merely
  ugly but false. The relation (`>` or `<=`) is computed from the actual
  observed reading and threshold in every gated state, so a `load_high` row
  compares above (`load15m 9.24 > 8.00`) and an admitting gate compares at or
  below (`<=`) even when the threshold changed after the gate was recorded. A
  running row names the gate it started under (`start load15m 1.20 <= 8.00`)
  and an idle or slot-waiting row names the previous one (`last gate load15m
  1.20 <= 8.00`) so an old reading is not presented as current load. A job with
  no load gate at all renders no load token.
- a missing load observation is `unavailable`, never `0.00`, and never a
  comparison at all — `load15m unavailable (max 8.00)` is the whole claim. A gate
  that fired because telemetry was missing must not read as a gate that saw a
  low load, and there is no number to compare in that state;
- **elapsed states use elapsed grammar.** `for 3m`, `pending 17m`, `queued 2m`,
  and countdowns `next 11h`, `retry 20s`. The old shared `age()` helper produced
  `running for 3m ago`, which reads as a contradiction. An *elapsed* age that
  lands in the future (clock skew, a transition captured before its own start)
  degrades to a saturated `0ms` rather than underflowing a `u64`, because there
  it means "just began". A *countdown* whose instant has already passed is a
  different relation, not skew, and reads `due` / `retry due`: `next 0ms` is a
  confident duration for a schedule that has not run yet, and on a pane whose
  purpose is to say when a job runs it is the fabricated-value class;
- **record clocks are labelled `Z`.** Those fields are UTC instants while the
  schedule column beside them is the remote's *local* civil cron, so an
  unlabelled `07:00` next to a `03:00` schedule read as a contradiction across a
  timezone, with nothing to explain it. The protocol carries no remote timezone
  history, so the honest fix is to label the clock; reconstructing
  scheduler-local civil time is a separate protocol change, not a renderer one.
- a non-child outcome is a real terminal record, named, with `ran —` rather than a
  fabricated `0ms`;
- **the schedule column is compacted only when it fits.** `schedule_label` renders
  `03:00` for `0 3 * * *` and `weekly Wed 02:30` for `30 2 * * 3`, and keeps the
  operator's own text verbatim everywhere else. Weekday `0` and `7` both map to
  `Sun`, `1..=6` map to `Mon..=Sat`, and any other single digit stays verbatim
  rather than being silently folded to a weekday. "Compacted in shape" is not
  permission to rewrite: an all-digit field can still overflow `u32`, and
  defaulting it to `0` rendered `99999999999999999999` as a confident `00:00` —
  a fabricated midnight on a pane whose whole purpose is to say when a job runs. A
  field that does not parse as a time keeps the verbatim string. A current
  `greggd` rejects such a schedule at config validation, so this needs an older,
  faulted, or hostile remote, and remote scheduler data is untrusted input;
- remote tail truncation (`stdout+`), the pane's own record-depth drop
  (`more lines not shown`), and the pane's viewport truncation
  (`… more cron rows not shown`) are three different facts with three different
  markers. The middle one deliberately carries **no** stream name or `+`: it
  reports a local budget, not a cut the remote made, and reusing `stdout+` for it
  would collapse two facts into one label;
- a failed scheduler read is labelled stale and never rendered as a system
  failure;
- a pane with a zero row budget draws nothing rather than indexing outside the
  buffer. When the card is *exactly* full there is no row to say "needs more
  room" in, and the first cron row would land on the next system or the footer,
  so the layout allocates zero and `cron::render` clips to the rect it was handed
  rather than trading a missing pane for a corrupted neighbour.

`c` / `Shift-J` / `Shift-K` are the whole key surface. Unshifted `j`/`k` stay
bound to the system list, so a cron-expanded system does not change what the
ordinary keys mean. Cron sub-selection is repaired by the exact remote job name (kept
unsanitized as the selection/history identity and escaped only at render)
whenever the selection, the fleet, or the remote's job list changes.

## Optional tray frontend

The independent desktop workspace attaches over the existing per-config local protocol. The existing launcher remains the authority for ownership, lock acquisition, rotation and update quiescence. The GUI provides a selected helper path rather than spawning itself; both frontends use the same host mutation and display vocabulary. A tray snapshot is authoritative only while attached; a new attachment resets its publication generation. Desired-state channels (reload, EggPool, cron) are revisioned rather than dirty-flagged: a new attachment republishes the full EggPool and cron desired state, a delivered reload is not replayed on reconnect, and a rejected write keeps its revision undelivered so the next frame or desired-state change retries it. The GUI coalesces pending snapshot notifications and backs off local attachment attempts up to 15 seconds. Scheduler job rows keep the exact remote job name as the selection and history identity while bounding only the display label, so long same-prefix jobs cannot share selection or records.

The compact pulldown identifies attachment status separately from fleet health. A disconnected snapshot is labelled last known; after a new attachment resets the snapshot, the renderer clears old cards, detail and displayed selection while preserving the reducer’s stable selection key. Chrome and row heights mirror the Slint layout, keeping the same 412-pixel default width and 348-pixel fleet scroll cap. Footer actions share keyboard focus ownership with the panel so traversal does not dismiss it. No extra polling, animation, dependency or transport path is introduced.

Linux tray host observation reuses one dedicated bounded local worker and D-Bus connection. Each probe uses an uncached host property with the original one-second total deadline; any failure drops the connection. This cannot add remote polling or change the client-daemon bridge.
