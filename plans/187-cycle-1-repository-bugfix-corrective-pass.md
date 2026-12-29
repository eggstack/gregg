# Plan 187: cycle 1 repository bug audit corrective pass

Status: in progress.

Depends on: baseline `4646528`; independent of Plan 091 and the completed
155-186 line. This is the first cycle of the operator-requested repeated
"interrogate the repo for bugs, write findings, plan, implement, verify, commit"
loop.

## Objective

Fix every confirmed behavioral or contract defect recorded in the cycle-1
audit (`bugs.md`, deleted after this plan was written) across the workspace:
`gregg-host`, `gregg-protocol`, `greggd`, `gregg`, and the client daemon/TUI
surfaces. Preserve the existing architecture, bounded-channel discipline,
protocol schema, and platform ownership contracts; do not widen scope into
unrelated refactors.

## Scope decisions

1. Host collector bounds and identity:
   - Linux drive selection keeps the topmost mount for a shared mount point;
     the shared drive normalizer defensively deduplicates trimmed names.
   - Add a host `MAX_CAPACITY_BITS_PER_SEC` mirror; clamp per-device and
     per-interface rates, per-interface and aggregate capacities (zero capacity
     becomes `None`), on Linux, Windows, macOS, and FreeBSD.
   - Linux kernel identity/architecture treats empty/whitespace source files as
     absent and falls back to documented defaults; macOS identity guarantees a
     non-empty hostname/name fallback.
2. greggd config and lifecycle:
   - Enforce the protocol's 128-byte job-name bound in addition to the existing
     character bound.
   - Rewrite the greggd managed-cron parser as a POSIX single-quoted word
     decoder so paths containing single quotes round-trip through render,
     ownership, and uninstall; add regression tests.
   - Quote the executable in systemd/launchd uninstall permission hints.
   - Treat launchd bootstrap failure as an error even when the service was
     previously loaded.
   - Route Windows `start`/`restart`/`host`/`port` through exact-executable
     SCM ownership checks, adding an ownership-checked `start_daemon` and
     sharing the SCM route/error mapping.
   - Always run the pre-deletion endpoint re-probe after a direct stop,
     including `StopOutcome::NotRunning`.
   - Quote the update restart-failure rerun command and include explicit
     `--config <quoted>` on Unix/Windows through a platform-aware helper.
   - Replace the two vacuous greggd tests (stopped-service restart decision and
     sampler handoff structure) with real assertions.
3. gregg client core:
   - Capture the executable path before replacement and add
     `clientd::launch::restart_with_executable` so `gregg update` relaunches
     the exact new path; update the update-order test to the new boundary.
   - Move the uninstall writability preflight before daemon quiescence and
     startup removal.
   - Accept bracketed host-only IPv6 in `EndpointSpec::parse_host_only`.
   - Classify only `eggpool add`/`remove` as config mutations.
   - Create the TUI event stream before entering raw-terminal initialization.
   - Bound the post-exit manager pipe settle with an injectable timeout while
     preserving lossless fail-closed semantics.
   - Ignore crossterm key Release events.
   - Retry a refused cron intent when a document arrives, and test it.
   - Move the Windows launch lock out of the `\\.\pipe\` namespace onto a
     real per-user filesystem directory.
   - Classify Windows `LockFileEx` errors by `GetLastError`, returning
     `Io` for non-contention failures instead of `LockTimeout`.
   - Make `FrameStream` flush pending outbound bytes on every iteration and
     serialize request writes so a backpressured request cannot be overwritten;
     align the `request_reload` doc with `try_send`.
   - Prefer a primary non-absence connect error over a later fallback absence
     error in Unix `ipc::connect`.
   - After rotating an older owned daemon, spawn and confirm readiness under the
     launch lock instead of attaching to the stopped endpoint.
   - Make scheduler endpoint replacement durable under a full command channel
     with one latest pending replacement retried on engine turns (Refresh stays
     lossy and newest replacement wins), with full/closed-channel tests.
4. gregg startup artifacts and UI:
   - Move systemd `Restart`/`RestartSec` into `[Service]` and assert section
     membership.
   - Absolutize explicit relative `--config` paths in `resolve_config_path`
     before identity and `StartupTarget` construction.
   - Align client cron ownership/removal on exact marker + managed command lines,
     remove exact unmarked owned command lines, preserve edited unrelated lines,
     and map `Unknown` through `action_for` in the Cron inspection arm.
   - Escape `%` as `%%` and `$` as `$$` in `quote_systemd` and decode
     both in `parse_systemd_exec_start`.
   - Render all non-finite `format_pct` inputs as `—`.
   - Map cron DOW `0`/`7` to Sunday, `1..=6` to weekdays, and keep invalid
     single digits verbatim.
   - Truncate the condensed status suffix to the row width before budgeting the
     host name, preserving the offline-kind prefix.

## Acceptance criteria

- Every one of the 33 findings has a code fix and a focused regression test
  where the path is host-testable; Windows/macOS/FreeBSD-only code is
  source-verified for compilation on its native CI target and recorded as
  unverified locally where applicable.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets
  --all-features -- -D warnings`, `cargo test --workspace --all-targets
  --all-features`, `cargo doc -p greggd --no-deps --all-features`, and
  `./scripts/check-local.sh` pass locally.
- `bugs.md` is deleted after this plan is registered, per the operator's
  workflow.
- User-visible behavior changes are reflected in the affected README,
  architecture docs, and CHANGELOG in the same pass where applicable.
- A truthful closure record with implementation SHA and verification evidence
  is appended; commit and push the cycle.

## Preserved exclusions

- No wire schema or protocol version changes.
- No new dependencies, workflows, jobs, matrices, or release machinery.
- No scheduler/daemon architecture rewrite, no unbounded scheduler command
  channel, and no replacement of the bounded channels.
- No unrelated comment/doc cleanup beyond behavior-affected documentation.

## Closure record

Pending implementation and verification.
