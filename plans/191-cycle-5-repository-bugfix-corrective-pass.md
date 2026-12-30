# Plan 191: cycle 5 repository bug audit corrective pass

Status: complete at implementation `c5284ac`; see the closure record at the end.

Depends on: baseline `399f1ac`; independent of Plan 091 and the completed
155-190 line. This is the fifth cycle of the operator-requested repeated
"interrogate the repo for bugs, write findings, plan, implement, verify, commit"
loop.

## Objective

Fix every confirmed behavioral or contract defect recorded in the cycle-5 audit
(`bugs.md`, deleted after this plan was written). The 39 findings cover
scheduler DST and output/retry/coalescing truthfulness; greggd uninstall,
Windows update ownership, cron path equivalence, permission hints, socket
length, systemd group, and startup instructions; client permission hints,
config temp cleanup, update lifecycle ordering, colon-host validation, startup
instructions quoting, duplicate diagnostics; client-daemon strict cron
ownership/merge and systemd escaping, EggPool deactivation generation; TUI
SIGTERM restoration and too-small layout; Windows disk IOCTL, Linux mountinfo
UTF-8 resilience, and FreeBSD devstat ABI assumptions; plus scripts, runner,
installer, and documentation/skill drift. Preserve the existing architecture,
wire schema, bounded-channel discipline, and platform ownership contracts; do
not widen scope into unrelated refactors.

## Scope decisions

### Scheduler and protocol (`greggd`, `gregg-protocol`)

1. F1 DST fall-back (`schedule.rs::next_after`): scan every matching civil
   time on the date and return the minimum instant strictly after `after`
   instead of returning an earlier civil minute's fall-back `second` instance
   before trying later minutes. Keep `LocalResult::None` skipped and
   ambiguous first/second ordering. Add tests exercising a fall-back transition
   (both `*` and multiple-minute hour schedules) using a controllable time
   zone if available without new dependencies (`chrono`'s local TZ tests must
   be deterministic; use `TZ` only if the existing suite does, otherwise add a
   pure helper/test over civil-time candidates). Update `docs/daemon.md` only
   if wording needs clarification.

2. F2 scheduler output tails (`gregg-protocol/src/scheduler.rs`,
   `observation.rs`): add a suffix/tail budget truncation used by
   `output_text_from_bytes` so published stdout/stderr keep the newest bytes
   (bounded in JSON-escaped bytes, never splitting UTF-8) while
   `truncate_to_escaped_budget` remains the prefix API for callers/tests that
   need it. Fix the truncation flag for both raw-tail-truncated and
   escaped-budget cases. Add tests proving the tail marker survives, escaped
   cost stays within budget, and prefix API behavior is unchanged.

3. F3 coalesced forward-jump flag (`scheduler.rs`): when one tick folds
   multiple missed occurrences of a schedule into a single pending, publish
   `coalesced: true`. Detect the fold explicitly rather than relying only on a
   pre-existing pending; extend the existing forward-jump test to assert the
   flag.

4. F4 retry civil projection (`scheduler.rs`): while a pending retry is
   blocked (`retry_at > now`), recompute `retry_at_unix_ms` from
   `unix_now + remaining monotonic milliseconds` on every tick so wall-clock
   jumps cannot freeze the published countdown; keep elapsed-retry handling
   unchanged. Add a test that a wall jump updates the projection.

### greggd daemon, startup, uninstall, update

5. F5 uninstall final deletion gate (`uninstall.rs`, `cli.rs`): permit
   executable deletion only when the health endpoint is provably absent
   (connection refused), not on timeout/read/protocol failure; map uncertainty
   to the existing uncertain-stop block. Reuse or extract a pure probe
   classification predicate so the gate is unit-testable; add tests for
   refused vs failed/ambiguous.

6. F6 Windows update quiesce transition (`update.rs`): re-query SCM
   registration after stopping and make the transition explicit: owned to
   foreign/unknown fails before replacement; owned running to stopped
   downgrades to `ManagedStopped` (no restart); stopped to running stops and
   returns `ManagedRunning`; stop-pending waits and returns `ManagedStopped`;
   not-installed proceeds stopped; foreign stays zero-mutation. Return the
   updated lifecycle to `run_update` so restart decisions use it. Extract a
   pure transition helper with tests (cfg windows/test); update permission
   hints through the shared config-aware helper (F8/F14).

7. F7 cron ownership path equivalence (`startup/cron.rs`, `uninstall.rs`):
   resolve `None` config to `Config::default_path()` and compare through
   `paths_equivalent` everywhere cron block ownership/removal/uninstall
   discovery is decided; keep strict two-line block grammar. Add tests for
   implicit default block vs explicit default path and the reverse.

8. F8/F14 config-aware permission rerun hints (`gregg-update::stage`,
   `greggd/src/{update,uninstall,startup/{install,systemd,launchd}}.rs`,
   `gregg/src/{update,uninstall}.rs`): add a shared hint helper that quotes
   executable and config through the same quoting helper as
   `elevated_command`, preserves operation flags such as `--purge`, includes
   `--config` when the selected config is explicit or differs from the default
   path by `paths_equivalent`, and emits platform-correct guidance (Unix
   `sudo`; Windows Administrator terminal/PowerShell, never `sudo`). Thread
   config/operation context through the preflight/replace/uninstall APIs and
   all manager error hints; keep existing source-text invariants/tests updated
   intentionally. Add tests for custom config and purge on Unix/Windows
   formatting.

9. F9 macOS purge preflight (`uninstall.rs`): when `--purge` is planned and
   the macOS daemon log exists, check its parent directory writability during
   preflight before any mutation so a log permission error cannot leave a
   partial purge; preserve error semantics.

10. F10 systemd group (`startup/systemd.rs`): ensure the `greggd` group
    exists (`getent group` or `/etc/group` fallback; `groupadd --system`)
    before creating/validating the user and create the user with that group;
    use the bounded manager runner for every command. Update tests/docs.

11. F11 permission wording (`startup/install.rs`): recognize
    `operation not permitted` in `manager_error_is_permission`; add a test.

12. F12 Unix socket path limit (`control.rs`, `run.rs`): reject paths whose
    encoded length is `>=` `UNIX_PATH_MAX` (NUL terminator included) in both
    primary and fallback validation; add a test for the exact boundary.

13. F13 startup instructions paths (`startup/install.rs`): display the
    selected config path (custom when explicit) and print copy-paste install/
    manager commands quoting executable and `--config` when needed, matching
    the selected method; preserve default output where unchanged. Update tests.

### gregg client config / CLI

14. F15 client permission hints: use the shared config-aware helper in
    `gregg uninstall`/`gregg update` (and shared `gregg-update` preflight
    errors) so `--config` and `--purge` survive into copy-paste hints.

15. F16 active edit temp cleanup (`config/store.rs`): stale cleanup must not
    delete active `gregg edit` temp files (distinguish active edit naming or
    skip that prefix; decide and implement cleanup of crashed edit temps
    separately if still desired via a guarded approach). Add a test that an old
    edit temp survives read/cleanup while an old atomic-write temp is removed.

16. F17 client update prepare-then-quiesce (`update.rs`,
    `clientd/launch.rs`): do not reduce daemon status errors to "not running"
    before download. Identify/accept the daemon status after the candidate is
    prepared and verified, under the launch lock; quiesce reports whether the
    daemon was actually running and stopped (or an error), so start-after-
    prepare is stopped/relaunched, stop-during-prepare is not resurrected, and
    status errors are surfaced/fail-closed. Update package source-text/ordering
    tests and add lifecycle regression tests.

17. F18 colon-host validation (`endpoint.rs`, `eggpool_endpoint.rs`,
    `config/{model,validation}.rs`): reject hosts containing `:` unless they
    are valid IPv6/zoned IPv6 (after existing zone handling and `IpAddr`
    parsing) in both endpoint normalizers and eggpool config validation; add
    tests for `web:01` rejection, valid IPv6/zoned IPv6 acceptance, and no
    regressions in `gregg add`/eggpool parsing.

18. F19 client startup instructions quoting (`clientd/startup.rs`): shell-
    quote executable, config, and artifact paths in printed "runs exactly" and
    manual commands where they are command words; keep unit/plist bodies
    intact; add a path-with-spaces/quotes test.

19. F20 cron cache shallower diagnostic (`config/model.rs`): only emit
    `CronCacheShallowerThanDisplay` when both values are individually within
    `1..=MAX`; add a test for `cache_history=0`.

### gregg client daemon / cron / systemd

20. F21 client cron strict grammar and marker ownership
    (`clientd/startup.rs`): replace loose substring matching with strict
    shell-word parsing of the managed marker and its single following command
    line. A marker owns only the one line it announced and only when that line
    still has the managed `@reboot <exe> --config <cfg> daemon run ...` shape
    and matches the marker target; an orphaned/edited marker must not swallow
    the operator's next job. Merge/remove preserve unrelated lines byte-for-
    byte. Add tests modeled on the orphaned-marker reproduction.

21. F22 cron ownership path equivalence (`clientd/startup.rs`): scan every
    managed block with strict grammar, decode shell-quoted executable/config
    words, and compare with `gregg_update::uninstall::paths_equivalent`;
    preserve the unmarked exact-rendered-form ownership rule and uninstall
    removal. Add symlink/real-path and foreign-config tests.

22. F23 EggPool deactivation generation (`clientd/daemon.rs`): detect
    converged-active transitions (not only period changes) in
    `reduce_intents`, call `begin_eggpool_request(desired.active)` once,
    bump generation, publish, and reject stale in-flight results after
    deactivation; keep existing window-change and dead-worker publication
    tests green. Add a last-frontend-disconnect test.

23. F24 client systemd escaping/parsing (`clientd/startup.rs`): mirror
    greggd's systemd value escaping and strict tokenizer/decoder (C escapes,
    control bytes, hex/octal/unicode, `%%`/`$$`, unknown escapes and
    unterminated quotes rejected, full ExecStart line parsed) so newline/tab/
    control characters in paths round-trip in one unit line and malformed
    artifacts are not owned. Add round-trip and malformed-input tests.

24. F25 client cron duplicate unmarked owned line (`clientd/startup.rs`):
    merge/install must remove an existing exact unmarked owned command line for
    the target before appending, making install idempotent. Add a test with a
    pre-existing exact unmarked line.

### TUI

25. F26 SIGTERM restoration (`main.rs`, `input.rs`, `event.rs`): register
    Unix SIGTERM alongside `ctrl_c` (mirroring the daemon helper; Windows
    keeps `ctrl_c` only) so cancellation exits the loop and restores the
    terminal. Source-verify Windows/Unix cfg branches; add a Unix signal test
    where practical.

26. F27 too-small computation (`ui/mod.rs`, `state.rs`, `ui/layout.rs`):
    compute the minimum height from the actual top/viewport entry rather than
    the first display entry (matching `compute_viewport` top derivation and
    normal/condensed base heights), and render the too-small diagnostic when
    the top entry cannot fit. Add a regression test with unequal entries and a
    selected taller top entry at height 5.

### gregg-host collectors

27. F28 Windows disk IOCTL (`windows/source.rs`,
    `architecture/collectors.md`): use `IOCTL_DISK_PERFORMANCE =
    CTL_CODE(FILE_DEVICE_DISK, 0x08, METHOD_BUFFERED, FILE_ANY_ACCESS) =
    0x0007_0020`, define `FILE_ANY_ACCESS`, set the disk handle access
    appropriately (any-access), correct `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` to
    `0x0007_00A0`, and update comments/tests/architecture accordingly.
    Native Windows CI remains authority.

28. F29 Linux mountinfo UTF-8 resilience (`linux/source.rs`,
    `linux/drives.rs`, `linux/mod.rs`): read `/proc/self/mountinfo` as bytes
    and decode per line, skipping invalid records instead of failing the whole
    collection, preserving all valid drives. Add a fixture/test for mixed
    valid/invalid byte lines if the source abstraction permits without a
    broad refactor; update architecture wording if needed.

29. F30 FreeBSD devstat ABI (`freebsd/source.rs`): derive the generation
    header width from `size_of::<libc::c_long>()` and align the 64-bit byte
    counter after the name+unit fields instead of hard-coding 8/20 bytes,
    with bounds checks; if the layout cannot be safely generalized without
    native verification, explicitly document the 64-bit-only qualification.
    Record no local FreeBSD verification (native CI authority).

### Scripts, packaging, docs, and skills

30. F31–F33, F36–F39 documentation/skill corrections: fix the release-profile
    unwinding wording (`architecture/scripts-and-packaging.md`), sustained
    runner CI wording (`scripts-and-packaging.md`, `workspace.md`),
    rust-workspace skill test names, installer Cargo fallback scope
    (`release-process` skill, `overview.md`), workspace architecture
    ownership/endpoint count, gregg-client action/select-arm counts, and the
    gregg-client 256 KiB decoded-body cap in the skill.

31. F34 sustained runner zombie sampling
    (`scripts/run-mixed-fleet-sustained.py`): treat `State: Z` / missing
    memory fields as not alive and discard the sample (and/or re-check
    `proc.poll()` after sampling), so unreaped zombies cannot produce zero
    RSS/virtual samples that fail validation. Add a unit test for zombie
    parsing.

32. F35 sustained-runner tests: replace local Python predicate
    reimplementations with calls into the runner's production validation
    helpers/functions (`validate_sustained_summary`,
    `validate_resource_samples`, `minimum_resource_samples`,
    `validate_sampling_schedule`, `_test_binary_from_cargo_output`,
    `sample_proc_status`, CLI/arg validation), preserving coverage and test
    intent; run `python3 -m unittest discover`.

## Acceptance criteria

- Every one of the 39 findings has a code/doc fix and a focused regression test
  where host-testable; Windows/macOS/FreeBSD-only paths and unavailable
  `shellcheck`/`pytest`/`pwsh`/systemd bus are source-verified and recorded
  as local verification limits.
- Scheduler DST fall-back runs both repeated instances in order without
  skipping later minutes; published output tails keep the newest bytes within
  the escaped budget; coalesced and retry projections stay truthful across
  wall-clock jumps.
- Uninstall deletion blocks on any non-refused probe uncertainty; Windows
  update never resurrects a stopped service and refuses ownership changes
  before replacement; all permission rerun hints quote executable/config and
  preserve operation flags/platform wording; cron ownership uses path
  equivalence and strict marker ownership; client updates prepare before
  quiescing under the launch lock with accurate running-state handling.
- Client cron never deletes unrelated jobs after orphaned markers, never
  duplicates exact unmarked owned lines, and round-trips systemd ExecStart
  control characters; EggPool deactivation bumps generation and rejects stale
  results.
- TUI restores the terminal on SIGTERM and shows the too-small diagnostic
  based on the actual top entry.
- Windows disk I/O uses the documented IOCTL; Linux drive collection survives
  non-UTF-8 mountinfo lines; FreeBSD devstat layout is ABI-derived or explicitly
  qualified.
- All documentation, skills, `README.md`/crate READMEs, and `CHANGELOG.md`
  entries match the corrected code.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets
  --all-features -- -D warnings`, `cargo test --workspace --all-targets
  --all-features`, `cargo doc -p greggd --no-deps --all-features`, and
  `./scripts/check-local.sh` pass locally; touched shell scripts pass
  `bash -n` and `bash scripts/tests/test-install-rerun.sh`; touched Python
  passes `py_compile` and `python3 -m unittest discover -s scripts/tests -p
  'test_*.py'`.
- `bugs.md` is deleted after this plan is registered, per the operator's
  workflow.
- A truthful closure record with implementation SHA and verification evidence
  is appended; commit and push the cycle.

## Preserved exclusions

- No protocol wire-format/version-breaking change; only the documented
  scheduler output/coalesced/retry truthfulness fixes.
- No new dependencies, workflows, jobs, matrices, or release machinery.
- No direct-polling fallback, no idle client-daemon shutdown, no daemon
  registry/PID files; no unbounded channels or lossy EggPool control.
- No unrelated refactors or cleanup beyond behavior-affected documentation.

## Closure record

Implemented in `c5284ac9f446d3bcd413c106777a336666651e22`; the cycle-5
`bugs.md` was reviewed into this plan and deleted before implementation.

- Scheduler and protocol (`greggd`, `gregg-protocol`): F1 `next_after` scans
  every matching civil time on a date and returns the earliest instant strictly
  after `after`, so DST fall-back repeated instances run in order for both
  wildcard and multiple-minute hour schedules; F2 `truncate_tail_to_escaped_budget`
  keeps the newest suffix within the JSON-escaped byte budget without splitting
  UTF-8 (including budget `0`) while `truncate_to_escaped_budget` remains the
  prefix API; F3 the tick publishes `coalesced: true` only when one tick folds
  multiple missed occurrences; F4 pending retry `retry_at_unix_ms` is
  reprojected from the unchanged monotonic remaining time on every tick.
- greggd lifecycle and startup (`greggd`, `gregg-update`): F5 endpoint-absence
  classification treats only connection refusal as proven absence and the
  uninstall deletion gate blocks on occupied, unproven, or unreadable-config
  endpoint state; F6 pure Windows ownership/quiesce helpers re-query SCM after
  stopping, keep stopped-owned services stopped, wait out stop-pending, fail
  owned-to-foreign/unknown before replacement, and return the effective
  lifecycle for restart decisions; F7 cron ownership compares implicit and
  explicit default config paths through `paths_equivalent`; F8/F14 the shared
  `elevated_rerun_command`/`windows_shell_quote` helpers quote executable and
  selected config, preserve operation flags such as `--purge`, and emit
  platform-correct guidance; F9 macOS `--purge` preflights the daemon log
  parent before mutation; F10 systemd ensures the `greggd` group via bounded
  `getent`/ `/etc/group` fallback and `groupadd --system`; F11 permission
  wording recognizes `operation not permitted`; F12 control sockets reject
  encoded paths `>=` `UNIX_PATH_MAX` including the trailing NUL in both
  primary and fallback validation; F13 startup instructions display the
  selected config and quote executable/config in copy-paste commands.
- Client config, CLI, and update (`gregg`, `gregg-update`): F15 client
  uninstall/update permission hints use the shared config-aware helper; F16
  stale temp cleanup preserves active `.gregg-edit-*` transaction files; F17
  client update prepares and verifies the candidate before quiescing under the
  launch lock, propagates status errors, and relaunches only a daemon that was
  actually running; F18 both endpoint normalizers and eggpool validation reject
  colon-containing non-IPv6 hosts while accepting IPv6/zoned IPv6; F19 startup
  instructions shell-quote command words while keeping unit/plist bodies
  intact; F20 `CronCacheShallowerThanDisplay` is emitted only when both depths
  are within `1..=MAX`.
- Client daemon and TUI (`gregg`): F21/F22 client cron uses strict shell-word
  parsing, claims only the managed line a marker announces, preserves
  orphaned-marker operator jobs, matches targets through `paths_equivalent`,
  and removes an exact unmarked owned line before appending; F23 EggPool
  `reduce_intents` detects converged-active transitions, bumps generation,
  publishes, and rejects stale results after last-frontend disconnect; F25/F24
  client systemd values round-trip C/control escapes with strict decoding and
  malformed artifacts are not owned; F26 Unix SIGTERM joins Ctrl-C in the
  terminal-restoring shutdown path; F27 the too-small layout derives its
  threshold from the actual viewport top entry.
- Host collectors (`gregg-host`): F28 Windows disk I/O uses
  `IOCTL_DISK_PERFORMANCE` = `CTL_CODE(FILE_DEVICE_DISK, 0x08,
  METHOD_BUFFERED, FILE_ANY_ACCESS)` (`0x0007_0020`), any-access handle, and
  geometry EX `0x0007_00A0`; F29 Linux `/proc/self/mountinfo` is read as
  bytes and decoded per line, skipping invalid records without dropping valid
  drives; F30 FreeBSD devstat derives the generation header width from native
  `c_long` and aligns 64-bit counters after name/unit with bounds checks
  (64-bit qualified).
- Scripts and documentation: F34 the sustained runner treats zombies and
  unreadable `VmRSS`/`VmSize` as not alive and discards such samples; F35 the
  sustained-runner tests drive production validation and parsing helpers;
  F31–F33/F36–F39 behavior-affected documentation updated in the same pass:
  `architecture/{overview,scripts-and-packaging,workspace,collectors,greggd-daemon,gregg-client,gregg-update}.md`,
  `AGENTS.md`, `README.md`, `docs/{client,daemon}.md`,
  `.opencode/skills/{gregg-client,greggd-daemon,platform-collectors,release-process,rust-workspace}/SKILL.md`,
  and `CHANGELOG.md`.

Verification recorded on `c5284ac`:

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (gregg lib
  1059 passed / 2 ignored, gregg main 8, gregg-host 57, gregg-protocol 129 +
  62 integration, gregg-update 56, greggd lib 583, greggd main 3, installer
  rerun / linux collector / schedule validation 1 each; 0 failed).
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh
  packaging/install-linux.sh packaging/install-macos.sh` — passed.
- `bash scripts/tests/test-install-rerun.sh` — `pass=121 fail=0`.
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py
  scripts/tests/test_sustained_runner.py` — passed.
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'` — 50 tests
  passed.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`. The Windows, macOS, and FreeBSD cfg-gated paths
(including the Windows disk IOCTL, macOS purge/log paths, FreeBSD devstat
layout, and platform startup/permission branches) were source-verified but not
compiled or run natively here; native CI remains authority. The host lacks
`shellcheck`, `pytest`, and `pwsh`, and there is no systemd bus, so the
shellcheck job, the pytest invocation, PowerShell checks, and a live systemd
round-trip were not run locally; the shell tests ran through `bash` and the
Python tests through `python3 -m unittest`.
