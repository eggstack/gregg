# Plan 188: cycle 2 repository bug audit corrective pass

Status: in progress. See the closure record at the end.

Depends on: baseline `78dfe41`; independent of Plan 091 and the completed
155-187 line. This is the second cycle of the operator-requested repeated
"interrogate the repo for bugs, write findings, plan, implement, verify, commit"
loop.

## Objective

Fix every confirmed behavioral or contract defect recorded in the cycle-2
audit (`bugs.md`, deleted after this plan was written). All five findings are
in the `gregg` client-daemon lifecycle, CLI status contract, uninstall
preflight, and frontend cron-intent forwarding. Preserve the existing
architecture, local IPC schema and version, bounded-channel discipline, and
platform ownership contracts; do not widen scope into unrelated refactors.

## Scope decisions

1. Owned protocol-mismatch daemon identity, stop, status, rotation, and lifecycle (findings 1 and 3):
   - Make `AttachError::is_absent` match only
     `Transport(TransportError::Io(io))` with `NotFound` or
     `ConnectionRefused`. Share that predicate with
     `launch::classify` so absence classification cannot diverge between
     probes.
   - Verify identity on both terminal handshake outcomes in `daemon::attach`:
     a `Hello` whose `daemon_id` differs from the expected config identity is
     `AttachError::Refused`; a `VersionMismatch` payload whose `daemon_id`
     differs is `AttachError::Refused` (a foreign config's mismatched daemon
     must never be rotated or stopped). A `Hello` with the expected
     `daemon_id` but an unexpected `protocol_version` is reported as
     `AttachError::VersionMismatch`.
   - Retain the candidate endpoint that actually answered so status and
     cross-protocol stop reconnect to the same endpoint rather than the
     primary.
   - Add `FrontendLink::handshake_with_protocol` so a frontend can present
     the protocol version named by the daemon's `VersionMismatch` frame.
   - `daemon::stop` stops a positively identified owned daemon even when the
     first handshake returns `VersionMismatch`: reconnect to the endpoint that
     answered with the daemon's protocol version, require a matching
     `Hello.daemon_id`, send `Shutdown { generation: 1 }`, accept the
     acknowledgement or clean disconnect with the existing bounded skip loop,
     then wait for the endpoint to go away. Reconnection/identity failures
     return an error and never fall through to forcing a foreign peer.
   - `daemon::status` reports a compatible daemon as running with its
     version/protocol, an owned protocol-mismatched daemon as running with
     `version: None`, `protocol_version: Some(daemon)`, the answering
     endpoint, and a mismatch detail, and definite absence as
     `Ok(running: false)` with the absence detail. Every uncertain attach
     outcome (foreign peer, handshake timeout, disconnect, permission-denied
     connect, malformed frame) returns `Err` instead of being flattened to
     "not running". `DaemonStatus::render` includes the detail for a running
     daemon when present.
   - `launch::classify`, `rotate`, `restart_with_executable`,
     `gregg update`, and `gregg uninstall` consume that corrected status:
     a mismatched owned daemon counts as running, so rotation stops it,
     update relaunches it, and uninstall quiesces it; a foreign/unreadable
     endpoint fails uninstall planning rather than being assumed empty.
   - Regression tests drive real IPC mocks: an owned older-protocol daemon is
     reported running by `status` and actually stopped by `stop`/rotation;
     a mismatched daemon reporting a different `daemon_id` is refused and not
     stopped; `launch::classify` treats foreign identity mismatches as
     `Foreign`; absence versus permission-denied classification is tested;
     `status` returns `Err` for a live foreign peer.

2. `gregg daemon status` exit contract and installer detection (finding 2):
   - `DaemonCommand::Status` keeps printing the rendered status line and
     returns success only when `status.running` is true. A not-running result
     returns an operational error with a bounded `gregg daemon status:` line
     (following `greggd status`), so exit code is nonzero.
     An uncertain status propagates the attach error. A running owned
     protocol-mismatched daemon still exits 0 so installers proceed to stop and
     restart it.
   - Update `scripts/tests/test-install-rerun.sh` fake executables so
     `gregg daemon status` succeeds only when the fake client daemon marker is
     set, and cover both a stopped same-scope `gregg` replacement (no
     `daemon stop`/`daemon restart` transition) and a running replacement
     (one transition). Keep the existing staged-Cargo client transition
     assertion with the marker set.
   - Document the exit contract in `docs/client.md`, the client skill, and
     the architecture notes where `daemon status` is named.

3. Uninstall preflight completeness (finding 4):
   - Add a shared directory writability probe in `gregg-update` (refactor
     `stage::check_write_permission_for` around it) and re-export it.
   - In `gregg::uninstall::execute_plan` (via a preflight helper) probe,
     before Cargo handoff? after the handoff decision and before any teardown
     mutation:
     - the executable location (existing behavior);
     - the config parent directory when `plan.purge && plan.config_exists`
       (skipping an empty parent);
     - the owned startup artifact's parent directory when
       `clientd_startup.action == UninstallAction::RemoveOwned` and the
       artifact is a real file path (skip the `(user crontab)` placeholder and
       other non-file placeholders).
     Probe failures map through the existing `UpdateError` conversion so
     permission failures carry the exact elevated rerun hint. Ordering keeps
     preflight ahead of daemon quiescence and startup removal.
   - Add focused tests: a read-only config parent with `--purge` blocks before
     deleting the executable (Unix), an unwritable owned-artifact parent is
     preflighted, non-purge does not require config-parent writability, and the
     shared probe unit test covers the permission failure shape.

4. First-document cron intent (finding 5):
   - Add `CronIntentRequest::closed()` and initialize `last_cron_intent` in
     `run_event_loop` to `Some(CronIntentRequest::closed())` because the
     daemon handshake already initializes every subscriber closed. Use the
     constructor for the closed branches in `forward_cron_intent`.
   - Add regression tests proving a closed pane sends no `SetCronIntent` on
     the first document when initialized closed, opening a real job sends
     exactly one, and a refused send remains unsent for retry.

5. Documentation and change record:
   - Update user-visible behavior documentation in the same pass:
     `docs/client.md`, `architecture/gregg-client.md`,
     `architecture/scripts-and-packaging.md` (installer transition depends on
     status exit code), `.opencode/skills/gregg-client/SKILL.md`, and
     `CHANGELOG.md`. Update `crates/gregg/README.md` if its daemon summary
     names status/stop behavior.
   - Record local verification evidence and the implementation SHA in this
     plan's closure record; update `plans/README.md`.

## Acceptance criteria

- Every one of the 5 findings has a code fix and a focused regression test where
  the path is host-testable; Windows/macOS-only code is source-verified for
  compilation on its native CI target and recorded as unverified locally where
  applicable.
- Cross-protocol stop/rotation and foreign-mismatch ownership are exercised
  end-to-end against real local IPC mocks, not only pure helpers.
- `gregg daemon status` exits nonzero when no client daemon is running and
  zero for an identified owned daemon; the packaging script test proves both
  stopped and running same-scope client replacement paths.
- `gregg uninstall` preflight fails before any mutation on unwritable purge
  config or owned startup-artifact directories.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets
  --all-features -- -D warnings`, `cargo test --workspace --all-targets
  --all-features`, `cargo doc -p greggd --no-deps --all-features`, and
  `./scripts/check-local.sh` pass locally.
- `bugs.md` is deleted after this plan is registered, per the operator's
  workflow.
- User-visible behavior changes are reflected in the affected docs and
  `CHANGELOG.md` in the same pass.
- A truthful closure record with implementation SHA and verification evidence
  is appended; commit and push the cycle.

## Preserved exclusions

- No local IPC schema or `PROTOCOL_VERSION` bump.
- No new dependencies, workflows, jobs, matrices, or release machinery.
- No direct-polling fallback, no idle client-daemon shutdown, no daemon
  registry/PID files.
- No replacement of bounded channels or scheduler architecture.
- No unrelated refactors or comment/doc cleanup beyond behavior-affected
  documentation.

## Closure record

Implementation: pending.
