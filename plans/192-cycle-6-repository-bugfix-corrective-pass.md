# Plan 192: cycle 6 repository bug audit corrective pass

Status: complete at implementation `f6e96a7`; see the closure record at the end.

Depends on: baseline `0f5f015`; independent of Plan 091 and the completed
155-191 line. This is the sixth cycle of the operator-requested repeated
"interrogate the repo for bugs, write findings, plan, implement, verify, commit"
loop.

## Objective

Fix every confirmed behavioral or contract defect recorded in the cycle-6 audit
(`bugs.md`, deleted after this plan was written). The 42 findings cover
scheduler gate publication truthfulness, protocol scheduler escaped-size
bounds, greggd relative config writes and Windows SCM access-denied
classification/test timing; gregg client EggPool age conversion, zoned IPv6
resolution latching and cron job ceiling; greggd startup/update/uninstall cron
scanner bounds, direct-restart validation ordering, systemd custom-config
hardening, cron config preservation, elevated restart hints, permission repair
bit preservation, update lifecycle downgrade, Windows/case-sensitive Cargo
ownership, launchd label matching and XML control escaping, manager-argument
config parsing, Windows quoting and non-UTF-8 path rendering; client-daemon
startup removal result propagation, crontab stdout separation, newline-path
cron writes, post-write self-check, strict ownership shapes, Windows pipe
identity/busy/disconnect handling and Unix socket cleanup, frontend shutdown
frame and busy-spin, TUI drive-detail headers and condensed identity budget;
plus FreeBSD test compilation, macOS page-size FFI width, Windows installer
replacement ordering, Linux iowait monotonicity, `CollectionLimits` name/id
bounds, and blank host identity fallback. Preserve the existing architecture,
wire schema, bounded-channel discipline, and platform ownership contracts; do
not widen scope into unrelated refactors.

## Scope decisions

### greggd scheduler, protocol, config, and service

1. F1 running admission gate: keep the running job's admission gate separate
   from the pending occurrence's gate (clear it with the running handle), and
   publish the admission gate for `Running` rows while
   `refresh_pending_gates` maintains the pending gate. Add a regression where
   a second occurrence appears with a blocking reading and the running row
   keeps the admission reading.

2. F2 expired gate refresh: retain the current `load_gate` result in
   `take_expired` and update `state.last_gate` before taking the pending
   occurrence so an idle `load_expired` row publishes the reading that
   decided expiry. Add a two-tick regression.

3. F3 protocol escaped summary bound: bound scheduler name/schedule text by
   JSON-escaped bytes (or otherwise guarantee max serialized summary fit under
   `MAX_SCHEDULER_SUMMARY_BODY_BYTES`) in protocol validation, update
   greggd/client validation and qualification coverage, and add a protocol test
   asserting a maximal document serializes within the body cap.

4. F4 relative config write: normalize an empty parent to `".`` in
   `write_atomic`/directory validation/stale cleanup/temp creation/parent sync
   so a bare relative filename works. Add a temp-cwd test writing
   `relative.toml`.

5. F5 Windows SCM access-denied: classify access-denied errors in all SCM
   open/start/stop/query paths through `is_access_denied_error` and preserve
   useful OS detail; route manager/install handling through the typed
   classification so non-elevated stop/start/restart exits 4 with elevation
   guidance. Native Windows CI authority.

6. F6 Windows SCM test timing: make timeout/poll interval injectable
   (`wait_for_state_with`) with production defaults unchanged and tests using
   millisecond bounds.

### gregg client core and TUI

7. F7 EggPool timestamp sign and repaint: subtract elapsed (saturating) in
   `elapsed_to_unix_ms`; update `eggpool_visibly_differ` so a later document
   with the same success instant still repaints when the rendered age would
   advance. Add tests for past-timestamp publication, adoption age, round-trip
   identity, and same-success/different-time repaint.

8. F8 zoned IPv6 resolution retry: keep host/zone and retry resolution for
   cached `ResolutionFailed` targets on later generations (cache static
   invalid-target errors), preferably off the async executor. Add fail-then-
   succeed two-generation regression.

9. F9 unconditional cron ceiling: run the per-system job clamp before the
   summary-absent early return, keeping only the liveness retain guarded. Add a
   history-only 65-job regression expecting 64 retained.

10. F35 drive-detail header: render `render_drive_detail_header` by the
    selected `DriveTableLayout` mode and widths matching
    `render_drive_detail_row`; add width-driven tests for
    Throughput/Compact/Minimal.

11. F36 condensed identity budget: reserve a bounded minimum identity budget
    before truncating the offline/status suffix so narrow lines keep distinct
    system names; add a narrow two-system regression.

### greggd startup, update, uninstall, and gregg-update

12. F10 cron scanner bounds: bound scanning to the strict two-line writer
    grammar (stop at a non-matching line) and make legacy removal use the same
    bounded scanner so unrelated trailing `croncheck` lines are preserved and
    merge stays idempotent. Add crontab fixtures.

13. F11 direct-restart validation ordering: load and validate the config and
    compute the croncheck target before `control::send_stop` in
    `restart_cron_direct`; add a test proving config validation precedes stop.

14. F12 systemd custom-config hardening: derive sandbox hardening and
    `ReadWritePaths` from the selected config path (preserve the default unit
    byte-for-byte; expose/read-write the custom config and control-socket
    directory, and avoid `ProtectHome=true` hiding for home paths), or refuse
    unsupported custom configs with an actionable diagnostic. Add unit render
    tests.

15. F13 cron config preservation: call `ensure_config_preserved` (mapping
    errors) in `install_cron` before writing the crontab; add fake-crontab
    test asserting the config exists after install.

16. F14 elevated restart hints: build the quoted config-aware rerun command
    once with `gregg_update::elevated_rerun_command` and include it in both
    direct-restart permission branches; test an explicit config path with
    spaces.

17. F15 permission repair bits: read the full mode without masking and add
    only `0o005` for directories / `0o004` for files missing those bits,
    preserving setuid/setgid/sticky and all other bits. Test `02750`,
    `04600`, and `0701`.

18. F16 update managed restart: for `ManagedRunning`, re-observe manager
    ownership/active state and restart the owned unit rather than applying the
    selected-config health-endpoint downgrade; reserve that downgrade for
    `DirectRunning`. Add a pure decision/restart regression.

19. F17 Cargo ownership case: compare executable filename and `bin` parent
    exactly on non-Windows and case-insensitively only on Windows; add Unix
    case-mismatch tests while keeping Windows behavior.

20. F18 launchd label matching: match the exact label column/token in
    `launchctl list` output rather than a substring; add a pure helper test
    with prefix/suffix and exact labels.

21. F19 dangling manager `--config`: distinguish absent `--config` from a
    trailing/empty `--config` value in systemd and launchd parsers and return
    `None` (Unknown) for malformed values instead of default config. Add
    parser tests for all three forms.

22. F20 launchd XML escaping: reject XML-1.0-invalid control characters
    (other than tab/LF/CR) in the config path with an actionable install error
    (or encode validly), and test rejection/valid output.

23. F21 Windows Cargo hint quoting: use `crate::windows_shell_quote(&self.root)`
    in the Windows branch of `uninstall_command`; test quote and
    trailing-backslash roots.

24. F22 non-UTF-8 path rendering: reject non-UTF8 config paths in the cron,
    systemd, and launchd renderers with an actionable error (rather than
    `to_string_lossy` replacement), and test explicit failure.

### gregg client daemon and IPC

25. F23 startup removal results: capture `systemctl --user disable --now`,
    `daemon-reload`, `launchctl bootout`, and `launchctl unload -w` results
    in `remove_owned_step`; still attempt remaining removal steps and return
    the first error. Add fake-runner tests.

26. F24 crontab stdout separation: retain stdout (content) separately from
    stderr diagnostics in `ManagerOutput`/runner and make `run_crontab`
    return stdout only; update all callers/tests and add a warning-on-stderr
    regression.

27. F25 newline path cron install: keep rendered block and target parser in
    agreement for newline paths (safe encoding) or fail loudly when a rendered
    block cannot be parsed; never return `Installed` when nothing was
    merged/written. Add a newline-path regression.

28. F26 cron post-write self-check: after writing, re-run `run_crontab()` and
    verify the managed block is present/owned; return a self-check error
    otherwise. Update fake-manager tests.

29. F27 strict ownership shapes: require the rendered argument shape
    (`daemon run` positions and no unexpected trailing args) in systemd,
    launchd, and Windows parsers; add `daemon stop`/extra-arg fixtures while
    keeping rendered forms owned.

30. F28 Windows pipe first-instance: set `FILE_FLAG_FIRST_PIPE_INSTANCE` on
    the listener's first `CreateNamedPipeW` instance, map errors to
    `AddrInUse`/`AlreadyExists`, and test a second bind fails while the first
    remains live. Native Windows CI authority.

31. F29 Windows abortive disconnect: map `ERROR_NO_DATA`/`ERROR_PIPE_NOT_CONNECTED`
    from `ConnectNamedPipe` to `TransportError::Disconnected`/transient so
    aborting clients do not stop the accept loop; add a Windows test.

32. F30 Windows busy-pipe rotation: add a bounded `WaitNamedPipeW`+`CreateFileW`
    retry on `ERROR_PIPE_BUSY`, classifying exhaustion as transport failure
    (not foreign); add helper/concurrent-client regression.

33. F31 Unix stale socket: delete only on `NotFound`/`ConnectionRefused`;
    treat other connect errors as occupied/live; add tests.

34. F32 Unix socket chmod: propagate `set_permissions(path, 0o600)` failure and
    remove the bound socket on error; add a test if host-permitting.

35. F33 frontend shutdown frame: select on hub shutdown cancellation/fatal
    teardown and write `FrontendFrame::ShuttingDown` before closing; add an
    attached-frontend daemon shutdown test.

36. F34 frame stream busy-spin: sleep when no new bytes arrived and the payload
    is incomplete rather than yielding; still loop immediately after progress.
    Add a partial-frame test.

### gregg-host, packaging, and documentation

37. F37 FreeBSD test compilation: access `.records` (or appropriate methods)
    in `freebsd/tests.rs` while keeping monotonic/write-advance assertions.
    Native FreeBSD CI authority.

38. F38 macOS page-size FFI width: declare `host_page_size` as `*mut usize`
    (or `vm_size_t` alias), read `usize` with bounds conversion, update
    comments/`architecture/collectors.md`, and add an ABI-size assertion test.
    Native macOS CI authority.

39. F39 Windows installer ordering: stop the owned user-local client daemon
    before overwriting `gregg.exe` (with safe restore/relaunch on copy
    failure) or replace via safe rename; extend Windows smoke/verification.
    Native Windows CI authority.

40. F40 Linux iowait monotonicity: exclude `iowait` from the strict monotonic
    loop, use a saturating delta for it while keeping other fields strict and
    total/busy delta math correct; add decreasing-iowait and genuine-idle-
    decrease tests.

41. F41 `CollectionLimits` enforcement: enforce the four disk/network id/name
    byte bounds at a shared emit/normalize point with UTF-8-boundary
    truncation or skip for all four backends; add over-limit mock-name tests.

42. F42 host identity fallback: trim first, clip on a UTF-8 boundary, and fall
    back to hostname when empty in Linux/Windows collectors; add whitespace-only
    and long-whitespace-prefix tests.

## Acceptance criteria

- Every one of the 42 findings has a code/doc fix and a focused regression test
  where host-testable; Windows/macOS/FreeBSD-only paths and unavailable
  `shellcheck`/`pytest`/`pwsh`/systemd bus are source-verified and recorded
  as local verification limits.
- Running rows always publish their admission gate; expired rows publish the
  reading that decided expiry; protocol-valid scheduler summaries serialize
  within 64 KiB; relative config writes work from any cwd.
- EggPool success ages decrease truthfully from the event instant and same-
  success documents still repaint when the rendered age advances; zoned IPv6
  endpoints re-resolve after a link failure; the cron job ceiling is
  unconditional.
- Startup writers and parsers agree on artifact shapes, paths, quoting, and
  ownership; manager failures are surfaced; non-UTF-8/newline paths either
  round-trip or fail loudly; Windows named-pipe identity/liveness/reset paths
  are robust (native CI authority).
- Client-daemon frontend shutdown is explicit; no busy-spin on partial frames;
  TUI headers match rows and narrow condensed lines retain identities.
- Host collectors enforce limits and identity fallback; Linux CPU sampling
  survives non-monotonic iowait; macOS FFI width and FreeBSD test compilation
  are corrected.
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
  validation bound and scheduler publication fixes.
- No new dependencies, workflows, jobs, matrices, or release machinery.
- No direct-polling fallback, no idle client-daemon shutdown, no daemon
  registry/PID files; no unbounded channels or lossy EggPool control.
- No unrelated refactors or cleanup beyond behavior-affected documentation.

## Closure record

Implemented in `f6e96a7bf709b871b22759410af799856ee2ef71`; the cycle-6
`bugs.md` was reviewed into this plan and deleted before implementation. All 42
findings were fixed with focused host-testable regressions where the platform
permits, and the behavior-affected documentation was updated in the same pass.

- greggd scheduler, protocol, config, and service (`greggd`, `gregg-protocol`,
  `gregg`): F1 running rows publish their separate admission gate while other
  rows publish `last gate`; F2 `take_expired` stores the blocking reading that
  decided expiry and publishes it; F3 protocol validation measures job-name and
  schedule bounds in JSON-escaped bytes (config checks both raw and escaped),
  with a maximal-summary serialization test under the 64 KiB body cap; F4
  `write_atomic` normalizes an empty parent to `.` so a bare relative filename
  writes; F5 Windows SCM open/query/start/stop/delete failures decode through
  native error helpers and classify access-denied as
  `ServiceError::AccessDenied` (exit 4); F6 `wait_for_state_with` keeps
  timeout/poll injectable with production defaults unchanged.
- gregg client core and TUI (`gregg`): F7 `elapsed_to_unix_ms` subtracts elapsed
  (saturating), EggPool publishes the event instant and adoption reconstructs
  it, and repaint compares rendered age labels; F8 cached `ResolutionFailed`
  targets retry from retained host/zone inside `spawn_blocking` while static
  `InvalidHost` stays cached; F9 the per-system cron job ceiling runs before the
  summary-absent early return; F35 `render_drive_detail_header` follows the
  active Throughput/Compact/Minimal mode and row widths; F36 status rows reserve
  `MIN_STATUS_NAME_CELLS` before truncating the offline suffix.
- greggd startup, update, uninstall, and gregg-update (`greggd`,
  `gregg-update`): F10 managed cron scanning stops at the first line outside
  the strict writer grammar and legacy removal shares that scanner; F11 direct
  restart validates the config and resolves the croncheck target before STOP;
  F12 custom systemd config paths render writable config parent and `/tmp`
  paths with `PrivateTmp`/`ProtectHome` adjustments while the default unit
  stays byte-identical; F13 cron install preserves/creates the config before
  writing; F14 elevated restart hints use the shared quoted command in both
  permission branches; F15 permission repair ORs only missing `0o005`/`0o004`
  bits and preserves setuid/setgid/sticky; F16 `ManagedRunning` re-observes
  systemd/launchd ownership and activity instead of using the endpoint
  downgrade, which is reserved for `DirectRunning`; F17 Cargo ownership matching
  is case-sensitive on Unix and case-insensitive only on Windows; F18 launchctl
  label matching is exact-token; F19 dangling/empty/repeated manager `--config`
  values classify Unknown; F20 launchd rejects XML-1.0-invalid controls; F21
  Windows Cargo hint roots are quoted with `windows_shell_quote`; F22
  non-UTF-8 config paths are rejected by cron/systemd/launchd renderers before
  mutation.
- gregg client daemon and IPC (`gregg`): F23 startup removal captures
  `disable --now`/`daemon-reload`/`bootout`/`unload -w` results, attempts the
  remaining steps, and returns the first error; F24 `ManagerOutput` separates
  stdout content from stderr diagnostics across runner/crontab callers; F25
  cron install parses its rendered block back and fails loudly for newline
  paths before writing; F26 it re-reads the written table and verifies the owned
  managed block; F27 systemd/launchd/Windows ownership requires the exact
  rendered `daemon run` argument shape; F28 Windows first pipe instance uses
  `FILE_FLAG_FIRST_PIPE_INSTANCE` and maps occupied names to
  `AddrInUse`/`AlreadyExists`; F29 `ERROR_OPERATION_ABORTED`/`ERROR_NO_DATA`/
  `ERROR_PIPE_NOT_CONNECTED` map to transient `Disconnected`; F30 busy-pipe
  connects retry `WaitNamedPipeW`/`CreateFileW` under a bounded 5 s timeout
  whose exhaustion is a `TimedOut` transport error classified as `Transport`
  (never absence/foreign); F31 Unix stale cleanup unlinks only on
  `NotFound`/`ConnectionRefused`; F32 chmod `0600` failure refuses the candidate
  and removes the socket; F33 hub shutdown sends queued control acks then
  `FrontendFrame::ShuttingDown` to handshaken frontends; F34 partial frames
  sleep `FRAME_IDLE_WAIT` instead of busy-spinning on `yield_now`.
- gregg-host, packaging, and documentation: F37 FreeBSD tests access `.records`
  and keep monotonic/write-advance assertions; F38 macOS `host_page_size` uses
  a `usize` out-parameter with an ABI-size test; F39 `install.ps1` stops an
  owned user-local client daemon before replacing `gregg.exe`, restores it on
  copy failure, and passes the stopped state to the post-copy transition; F40
  Linux `iowait` uses a saturating delta while other CPU fields stay strict;
  F41 all four collectors clamp drive/interface names and display names on a
  UTF-8 boundary to `CollectionLimits`; F42 host identity trims before clipping
  and falls back to hostname when blank. Behavior-affected documentation and
  skills were updated in the same pass: `AGENTS.md`, `README.md`, crate
  READMEs (`gregg`, `greggd`, `gregg-host`, `gregg-protocol`, `gregg-update`),
  `docs/{client,daemon,display,installation}.md`,
  `architecture/{collectors,gregg-client,gregg-update,greggd-daemon,protocol,scripts-and-packaging}.md`,
  `.opencode/skills/{eggpool,gregg-client,greggd-daemon,platform-collectors,protocol-wire,release-process}/SKILL.md`,
  and `CHANGELOG.md`. `bugs.md` was deleted after this plan was registered.

Verification recorded on `f6e96a7`:

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (gregg lib
  1083 passed / 2 ignored, gregg main 8, gregg lock_helper 0, gregg-host 62,
  gregg-protocol 131 + 62 integration, gregg-update 58, greggd lib 605, greggd
  main 3, installer rerun / linux collector / schedule validation 1 each,
  windows_smoke 0; 0 failed).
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
`aarch64-unknown-linux-gnu`; the Windows, macOS, and FreeBSD cfg-gated paths
(including Windows named pipes/SCM and Startup ownership, macOS page-size FFI,
and FreeBSD test compilation) were source-verified but not compiled or run
natively here — native CI remains authority. The host lacks `shellcheck`,
`pytest`, and `pwsh`, and there is no systemd bus, so shellcheck, pytest,
PowerShell checks (including the new static `install.ps1`/`smoke-windows.ps1`
assertion), and a live systemd round-trip were not run locally; the shell tests
ran through `bash` and the Python tests through `python3 -m unittest`.

## Merged verification addendum

After the cycle-6 implementation and closure were committed locally, pushing
was rejected because `origin/main` had advanced to `ff06231` with the separate
tray/GUI forward-port (Plan 193, `apps/gregg-gui`, eggserve 0.5.4 /
eggserve-primitives 0.2.6). `origin/main` was merged into the cycle-6 history
at merge commit `1fec3c1da8141f4fabcd23af006b1bdfb1dcd225` (parents
`0cff276` and `ff06231`), preserving the 42 cycle-6 fixes on the new baseline.

Merge conflicts and their resolutions:

- `crates/gregg-host/src/freebsd/tests.rs`: kept the remote generation
  assertion together with the F37 `.records`/monotonic/write-advance test
  updates.
- `crates/gregg/src/clientd/daemon.rs`: combined the remote
  `finish_frontend_shutdown` helper with F33 — the Unix path drains queued
  control acks, writes `FrontendFrame::ShuttingDown`, and flushes for
  handshaken frontends; the non-Unix path keeps the remote no-write behavior.
  All four call sites pass `&mut ack_rx`.

Verification re-run on the merged tree `1fec3c1`:

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (gregg lib
  1084 passed / 2 ignored, gregg main 8, gregg lock_helper 0, gregg-host 62,
  gregg-protocol 131 + 62 integration, gregg-update 58, greggd lib 607, greggd
  main 3, installer rerun / linux collector / schedule validation 1 each,
  windows_smoke 0; 0 failed).
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh
  packaging/install-linux.sh packaging/install-macos.sh` — passed.
- `bash scripts/tests/test-install-rerun.sh` — `pass=121 fail=0`.
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py
  scripts/tests/test_sustained_runner.py` — passed.
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'` — 50 tests
  passed.

The same local verification limits apply (Linux `aarch64` host; Windows/macOS/
FreeBSD cfg-gated code source-verified only; no `shellcheck`, `pytest`,
`pwsh`, or systemd bus locally). Plan 193 remains a separate in-progress plan
and is not folded into Plan 192's scope.

