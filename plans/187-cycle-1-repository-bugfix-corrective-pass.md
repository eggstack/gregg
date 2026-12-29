# Plan 187: cycle 1 repository bug audit corrective pass

Status: complete. See the closure record at the end.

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

Implementation: `dc6c0b4256c247af9069adbdc1b66dd59e6bbf10`.

All 33 cycle-1 findings were fixed and covered by focused regressions where
host-testable:

- Findings 1-4 (`gregg-host`, `greggd`): Linux stacked-mount topmost selection
  and shared trimmed-name dedup; rate/capacity wire bounds with zero capacity
  as `None` on Linux/macOS/Windows/FreeBSD; Linux/macOS empty-identity
  fallbacks; 128 UTF-8 byte job-name validation alongside the character bound.
  Regression tests: `stacked_mounts_emit_only_the_topmost_mount_point`,
  `normalization_keeps_unique_trimmed_names`,
  `bounded_capacity_drops_zero_and_clamps_high_values`,
  `empty_kernel_identity_files_use_non_empty_fallbacks`,
  `empty_native_fields_use_non_empty_fallbacks`,
  `multibyte_job_name_within_char_bound_must_fit_byte_bound`.
- Findings 5-12 (`greggd`): POSIX single-quoted cron decoder and round-trip;
  quoted systemd/launchd uninstall hints and platform-aware quoted update
  rerun command; launchd bootstrap failure not swallowed; exact-executable
  Windows start/restart/host/port SCM ownership (`start_daemon`); uninstall
  endpoint re-probe after any direct stop including `NotRunning`; real
  stopped-lifecycle restart and off-async-thread sampler assertions.
  Regression tests: `quoted_paths_with_embedded_single_quotes_round_trip_through_ownership`,
  `permission_hint_quotes_the_executable`, `uninstall_hint_quotes_the_executable`,
  `rerun_hint_quotes_executable_and_explicit_config`,
  `stopped_lifecycles_do_not_restart_or_mutate_the_host`,
  `sample_cycle_runs_off_the_async_thread`.
- Findings 13-26 (`gregg` client core/daemon/CLI): exact captured executable
  update relaunch under the launch lock; uninstall writability preflight before
  quiescence; bracketed IPv6 host-only remove; `eggpool list` not a mutation;
  event stream before raw mode; bounded 250 ms manager pipe settle; ignored
  crossterm Release; Windows launch lock filesystem path; Windows `LockFileEx`
  `GetLastError` classification; refused cron intent retried on document
  arrival; `FrameStream` request serialization and flush; Unix connect primary
  non-absence error preference; rotation spawns and confirms readiness under the
  lock; durable scheduler endpoint replacement under a full channel.
  Regression tests: `resolve_config_path_absolutizes_relative_explicit_paths`,
  `eggpool_list_is_not_treated_as_a_config_mutation`,
  `key_release_events_are_ignored`,
  `settle_is_bounded_when_a_writer_holds_the_pipe_open`,
  `a_refused_cron_intent_is_re_offered_on_document_arrival`,
  `launch_lock_path_is_a_filesystem_path_not_a_named_pipe` (Windows),
  `backpressured_requests_are_written_in_order_without_overwrite`,
  `only_missing_or_unlistening_sockets_are_absence`,
  `a_primary_connect_failure_is_not_masked_by_a_later_absent_candidate`,
  `a_full_scheduler_channel_does_not_stop_the_reload_path`, and the updated
  update-order test.
- Findings 27-33 (`gregg` startup artifacts/UI):
  `systemd_quoting_escapes_specifiers_and_variables` and the
  `a_rendered_unit_round_trips_back_to_its_owner` section assertion; client
  cron exact marker/managed-command tests
  (`cron_ownership_requires_an_exact_command_not_a_substring`,
  `a_prefix_identity_does_not_own_a_longer_identity_block`,
  `a_job_after_an_orphaned_marker_survives_merge_and_removal`);
  `format_pct_renders_unavailable_marker_for_non_finite_values`;
  `schedule_label` weekday tests; and
  `an_offline_reason_suffix_is_truncated_rather_than_overflowing_the_row`.

Verification run on `dc6c0b4`:

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (527 greggd
  lib tests plus all other targets; full workspace exit 0).
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`. Windows-only fixes (findings 8, 21, 22) and
macOS/FreeBSD collector changes were source-verified but not compiled or run
natively here; native CI remains authority. `shellcheck`, `pytest`, and `pwsh`
are not installed on this host, so the script-check and Windows smoke jobs were
not run locally. Finding 25's post-rotation spawn/readiness path is
source-verified and leans on the existing readiness regression; a full
end-to-end older-protocol rotation test is still absent because `daemon::stop`
reaches `attach`, which returns `VersionMismatch` for a genuine older daemon —
recorded as a cycle-2 audit candidate rather than expanded in this pass.
