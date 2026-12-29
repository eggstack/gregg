# Plan 189: cycle 3 repository bug audit corrective pass

Status: complete. See the closure record at the end.

Depends on: baseline `84e5f9f`; independent of Plan 091 and the completed
155-188 line. This is the third cycle of the operator-requested repeated
"interrogate the repo for bugs, write findings, plan, implement, verify, commit"
loop.

## Objective

Fix every confirmed behavioral or contract defect recorded in the cycle-3 audit
(`bugs.md`, deleted after this plan was written). The 19 findings cover the
`gregg` client-daemon startup/instructions/cron/launch/update path, TUI
one-row diagnostics, `gregg-host` collector correctness, and `greggd` Windows
uninstall/ownership classification plus config name validation. Preserve the
existing architecture, local IPC schema and protocol version, bounded-channel
discipline, and platform ownership contracts; do not widen scope into unrelated
refactors.

## Scope decisions

### Client daemon startup and launch (`gregg`)

1. systemd user unit path (finding 1):
   - `systemd_user_unit_path` appends `systemd/user` (not
     `.config/systemd/user`) to `user_config_home()`, yielding
     `$XDG_CONFIG_HOME/systemd/user/<unit>.service` or
     `~/.config/systemd/user/<unit>.service`.
   - Add a deterministic helper taking the config home (or an env-injected
     test path) and test both unset `XDG_CONFIG_HOME` and an explicit one;
     keep the existing home-escape property test and update its expectation.

2. `gregg daemon startup install` failure exit code (finding 2):
   - The `Err(error)` arm in `dispatch_daemon_startup` returns an
     operational error (exit 3) whose message includes the registration failure
     and `render_instructions(method, &target)`; it no longer prints a
     warning and returns `Ok(())`.
   - Extract a small formatting helper so the message is testable, and add a
     focused test. Confirm `packaging/install.sh` and `packaging/install.ps1`
     fallback blocks now trigger; update their comments/output only if needed.

3. systemd user `daemon-reload` status (finding 3):
   - Check `succeeded()` on the `systemctl --user daemon-reload` output and
     return `manager_failure("systemctl --user daemon-reload", Some(output))`
     on failure, matching the `enable` path.

4. `startup instructions` artifact bodies (finding 4):
   - Embed `render_systemd_user_unit(target)` in the SystemdUser arm and
     `render_launchagent(target)` in the LaunchdUser arm where the text says
     "save the unit/plist below as"; keep the printed commands actionable.
   - Extend `instructions_are_never_privileged_and_always_name_the_config` to
     assert `[Unit]`/`ExecStart=` and `<plist`/`ProgramArguments` body
     markers for the respective methods.

5. Second-config cron registration (finding 5):
   - In `install_cron`, treat `ArtifactOwnership::Foreign` from
     `cron_block_ownership` as a known Gregg-managed other-config block and
     proceed through identity-scoped `merge_cron_block`; keep `Unknown`
     (unmanaged/non-Gregg crontab) refused with the manual instructions error.
   - Add a regression test with a crontab containing the first config's block
     and an unrelated user job: installing the second config preserves both,
     and `cron_block_ownership` still classifies each exact command as owned.

6. Windows `.cmd` percent escaping (finding 6):
   - Render exe/config paths in `render_windows_startup_entry` with literal
     `%` doubled (`%%`) for `cmd.exe` batch expansion; use the same
     escaped/command helper in the Windows instructions snippet.
   - Decode `%%` back to `%` for the parsed executable and config tokens in
     `parse_windows_startup_entry` so ownership and inspect round-trip.
   - Add a render -> parse -> ownership round-trip test using paths containing
     `%` (host-testable on Linux).

7. Launch lock fallback (finding 7):
   - Keep the primary lock path derived from the primary endpoint; add a
     fallback lock path derived from the unix fallback endpoint
     (`identity.fallback()?.with_extension("launch.lock")`).
   - In `acquire_launch_lock`, retry at the fallback path only when the
     primary acquire fails with a non-`LockTimeout` `ConfigError::Io`
     (e.g. unwritable/non-directory config parent). A `LockTimeout` must
     remain a contention failure on the primary path and never split the lock.
     Windows keeps its existing temp-directory primary path and needs no
     fallback.
   - Add a test whose primary lock parent is a regular file, proving the
     fallback lock is acquired and released; remove the fallback test file.

8. One-row reload diagnostic newline (finding 8):
   - Apply `sanitize_single_line` to the hint text in
     `ui::diagnostics::render_key_hint` before creating the `Span`, so an
     embedded newline from a rejected config validation/parse error renders as
     `^J` instead of being dropped by ratatui's control-grapheme filter.
   - Add a render test with a multi-line `config_reload_error` asserting the
     `^J` marker and the following violation text appear.

9. `gregg update` prepare-then-quiesce ordering (finding 9):
   - Replace the `run_update()` / `run_simple_update` call in
     `run_update_lifecycle` with an explicit prepare phase using the shared
     public `gregg_update` APIs: `resolve_plan`, writability preflight
     (`preflight_exe_writable`), and `prepare_candidate`.
   - Add a launch-lock transaction in `clientd::launch` (e.g.
     `quiesce_for_update` returning a guard plus a `relaunch` method) that
     holds the lock across: stop the identified running daemon (and wait for
     exit), run the replacement under the same lock, and spawn + confirm
     readiness. Refactor `restart_with_executable` through the same
     transaction to avoid duplicated stop/relaunch code.
   - In `run_update_lifecycle`: if no daemon was running, replace directly and
     report `NoneWasRunning`; if one was running, take the transaction, run
     `stage::replace_current_exe` under the lock, print the outcome line, then
     relaunch; map a pre-replacement stop/lock failure to a regular
     `UpdateError` (nothing replaced), replacement failure to `UpdateError`,
     and post-replacement relaunch failure to the existing
     `DaemonLifecycle::RelaunchFailed` partial success. Keep
     `AlreadyCurrent` behavior unchanged.
   - Update the source-order guard test in `uninstall.rs` to assert
     identify daemon < prepare candidate < quiesce/stop < replace < relaunch,
     that stop lives inside the launch transaction, and that `update.rs` no
     longer calls `run_simple_update`.

### Host telemetry (`gregg-host`)

10. Linux zero memory total (finding 10): reject `total_bytes == 0` in
    `linux::memory::compute_memory` with `CollectErrorKind::Parse`; add a
    memory unit test.

11. FreeBSD malformed mount record (finding 11): make
    `freebsd/source.rs::mounted_filesystems` skip per-record conversion
    failures with `continue` (both non-UTF-8 names and negative block counts),
    never abort the whole list; keep the source-unavailable error for the
    `getmntinfo` failure itself.

12. Windows malformed logical-drive record (finding 12): skip a record whose
    UTF-16 conversion fails in `windows/source.rs` instead of `?`-aborting
    the enumeration.

13. Linux `parse_proc_stat` missing aggregate (finding 13): return
    `CollectErrorKind::Parse` when no aggregate `cpu ` row is found, matching
    the doc comment; add a parse regression test.

14. CPU per-field counter resets (finding 14): check every stored raw counter
    for a decrease before aggregate deltas on Linux (`user,nice,system,idle,
    iowait,irq,softirq,steal`), macOS (`user,system,idle,nice`), and Windows
    (`idle,kernel,user`). Add a masked-decrease test per backend (Linux runs
    locally; macOS/Windows tests are source-only on this host and run in
    native CI).

15. `CounterBaselines::retain_ids` duplicate ids (finding 15): deduplicate ids
    before the fast path (or drop the fast path) so `["a","a"]` still removes
    `b`; add the regression test.

16. FreeBSD devstat generation (finding 16): preserve the leading 8-byte
    generation from `read_devstat_payload` and carry it through the
    `FreeBsdSource` disk result (snapshot type or record field); track the last
    generation in `FreeBsdCollector` and clear `disk_baselines` whenever it
    changes (and on source failure). Update FreeBSD test fakes/literals and add
    a fake-source generation-change re-baseline test.

### Daemon uninstall and validation (`greggd`)

17. Windows SCM `NotInstalled` classification (finding 17): map a
    `NotInstalled` registration (which has `executable_path: None`) to
    `ScmDiscovery::NotInstalled` + `ArtifactOwnership::Absent` +
    `scm_target: None`, not `Unknown`; keep query failures and unexpected
    missing image paths `Unknown`. Factor a platform-neutral pure
    classification helper from `discover_for` and add unit tests covering
    not-installed, owned, foreign, and unknown/error cases; verify the dry-run
    and execution gates no longer block a not-installed host.

18. Manager config match for a no-`--config` manager (finding 18): in
    `manager_config_matches`, resolve `None` to `Config::default_path()`
    and compare with `paths_equivalent` instead of matching every selected
    config. Keep `Unknown` ownership non-matching. Add tests for a no-config
    active manager with a custom selected config (direct stop still planned)
    and with the default config (manager explains endpoint).

19. Config name 128-byte bound (finding 19): enforce `trimmed.len() <= 128`
    in `greggd::config::Config::validate_for` with a distinct
    `ConfigViolation` variant/display message (analogous to scheduled job
    names) and add multibyte tests over and under the byte bound.

### Documentation, change record, and closure

20. Update behavior-affected documentation in the same pass:
    `architecture/gregg-client.md` (startup path/instructions, launch-lock
    fallback, update transaction), `docs/client.md`,
    `.opencode/skills/gregg-client/SKILL.md`, `crates/gregg/README.md` or
    `README.md` where CLI behavior is summarized; `architecture/collectors.md`
    or `architecture/greggd-daemon.md` only if wording needs alignment (the
    host/SCM/name contracts already state the corrected behavior); and
    `CHANGELOG.md`. Record local verification evidence, native-CI limits, and
    the implementation SHA in this plan's closure record; update
    `plans/README.md`.

## Acceptance criteria

- Every one of the 19 findings has a code fix and a focused regression test
  where host-testable; Windows/macOS/FreeBSD-only code paths are
  source-verified on this Linux host and recorded as unverified locally.
- `systemd_user_unit_path` resolves `~/.config/systemd/user/<unit>.service`
  and `$XDG_CONFIG_HOME/systemd/user/<unit>.service`.
- `gregg daemon startup install` exits nonzero on registration failure and
  includes actionable instructions; failed `daemon-reload` is an error.
- Multi-config cron installation merges without losing either config or
  unrelated crontab jobs; unmanaged crontabs remain refused.
- The Windows startup entry round-trips a `%` path through render, parse, and
  ownership.
- A read-only/non-directory config parent falls back to the temp launch lock
  without falling back on contention.
- The update transaction stops the daemon before replacing the executable and
  relaunches under the same lock; the source-order guard test proves the new
  order.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets
  --all-features -- -D warnings`, `cargo test --workspace --all-targets
  --all-features`, `cargo doc -p greggd --no-deps --all-features`, and
  `./scripts/check-local.sh` pass locally; `bash scripts/tests/test-install-rerun.sh`
  and `bash -n` pass.
- `bugs.md` is deleted after this plan is registered, per the operator's
  workflow.
- User-visible behavior changes are reflected in the affected docs and
  `CHANGELOG.md` in the same pass.
- A truthful closure record with implementation SHA and verification evidence
  is appended; commit and push the cycle.

## Preserved exclusions

- No local IPC schema or `PROTOCOL_VERSION` bump; no protocol/wire changes.
- No new dependencies, workflows, jobs, matrices, or release machinery.
- No direct-polling fallback, no idle client-daemon shutdown, no daemon
  registry/PID files.
- No replacement of bounded channels or scheduler architecture.
- No unrelated refactors or comment/doc cleanup beyond behavior-affected
  documentation.

## Closure record

Implementation: `e36a1ba1fb49cc71b809123fd13524bcaf88967f`.

All 19 cycle-3 findings were fixed and covered by focused regressions where
host-testable:

- Findings 1–9 (`gregg` startup, launch, update, diagnostics):
  - Finding 1: `systemd_user_unit_path_in` joins `systemd/user` to the config
    home, yielding `~/.config/systemd/user/<unit>.service` or
    `$XDG_CONFIG_HOME/systemd/user/<unit>.service` without doubling `.config`;
    test `systemd_unit_path_is_directly_under_the_xdg_config_home`.
  - Finding 2: `DaemonStartupCommand::Install` returns an operational error
    whose message embeds `install_failure_message` (registration failure plus
    rendered instructions); test
    `startup_install_failure_returns_instructions_in_the_error`.
  - Finding 3: `install_systemd_user` checks `succeeded()` on
    `systemctl --user daemon-reload` and returns `manager_failure` on failure.
  - Finding 4: `render_instructions` embeds the rendered systemd unit/plist
    body; `instructions_are_never_privileged_and_always_name_the_config`
    asserts `[Unit]`/`ExecStart=` and `<plist`/`ProgramArguments`.
  - Finding 5: `install_cron` accepts `Foreign` (another config's known Gregg
    block) through identity-scoped `merge_cron_block`, still refusing
    `Unknown`; test
    `a_second_config_merges_over_a_foreign_block_and_keeps_jobs`.
  - Finding 6: Windows Startup `.cmd` rendering doubles `%` and parsing and
    ownership decode `%%`; test
    `a_rendered_startup_entry_round_trips_percent_paths`.
  - Finding 7: `acquire_launch_lock` retries the temp-dir fallback lock only on
    a non-`LockTimeout` `ConfigError::Io`; test
    `an_unwritable_config_directory_falls_back_to_the_temp_launch_lock`.
  - Finding 8: `render_key_hint` applies `sanitize_single_line` before the
    span; test `config_reload_error_is_sanitized_to_the_single_hint_row`.
  - Finding 9: `run_update_lifecycle` resolves/preflights/prepares through the
    public `gregg_update` APIs, quiesces through
    `launch::quiesce_for_update` (holding the launch lock across stop ->
    replace -> relaunch), installs under that lock, and relaunches through the
    same transaction; `restart_with_executable` shares it. Guard test
    `the_update_order_is_prepare_before_quiesce` proves identify < prepare <
    quiesce < replace < relaunch and that the stop lives in the launch
    transaction.
- Findings 10–16 (`gregg-host`):
  - Finding 10: Linux zero memory total is `CollectErrorKind::Parse`; test
    `memory_zero_total_is_parse_error`.
  - Finding 11: FreeBSD `mounted_filesystems` skips malformed records per
    record instead of aborting the list.
  - Finding 12: Windows `logical_drives` skips invalid UTF-16 records.
  - Finding 13: Linux `parse_proc_stat` returns `Parse` when the aggregate
    `cpu ` row is missing; test `missing_aggregate_cpu_row_is_parse_error`.
  - Finding 14: every stored CPU counter is checked for a decrease before
    aggregate deltas on Linux
    (`masked_raw_field_decrease_returns_counter_reset`), macOS
    (`masked_idle_decrease_returns_counter_reset`, cfg-gated), and Windows
    (`masked_idle_decrease_returns_counter_reset`, cfg-gated).
  - Finding 15: `CounterBaselines::retain_ids` deduplicates ids before the
    fast path; test `duplicate_ids_do_not_mask_a_removed_identity`.
  - Finding 16: FreeBSD `RawDiskIoSnapshot` carries the devstat generation,
    and a generation change or source error clears `disk_baselines`; test
    `disk_generation_change_rebaselines_counters`.
- Findings 17–19 (`greggd`):
  - Finding 17: `classify_scm_registration` maps `NotInstalled` to `Absent`
    with `scm_target: None`, keeping a missing image path on an existing
    registration and query errors `Unknown`; tests
    `scm_not_installed_is_absent_not_unknown`,
    `scm_registration_without_image_is_unknown`,
    `scm_registration_image_classifies_owned_or_foreign`, and
    `not_installed_scm_does_not_block_the_plan`.
  - Finding 18: `manager_config_matches` resolves `None` to
    `Config::default_path()` and compares with `paths_equivalent`; tests
    `active_manager_without_config_does_not_hide_direct_stop_for_custom_config`
    and `active_manager_without_config_explains_default_config_endpoint`.
  - Finding 19: config validation enforces the 128 UTF-8 byte `name` bound with
    `ConfigViolation::NameTooLongBytes`; tests
    `name_over_128_utf8_bytes_fails_validation` and
    `multibyte_name_within_both_bounds_is_valid`.
- Documentation updated in the same pass: `architecture/gregg-client.md`,
  `architecture/collectors.md`, `architecture/greggd-daemon.md`,
  `docs/client.md`, `.opencode/skills/gregg-client/SKILL.md`, `README.md`,
  `crates/gregg/README.md`, and `CHANGELOG.md`.

Verification recorded on `e36a1ba`:

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (exit 0;
  gregg lib 1010 passed / 2 ignored, greggd lib 535 passed, gregg-host 56
  passed, and every other target green).
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.
- `bash scripts/tests/test-install-rerun.sh` — `pass=114 fail=0`.
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh` — passed.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`. The FreeBSD, macOS, and Windows code paths touched
by findings 6, 11, 12, 14 (macOS/Windows), and 16 were source-verified but not
compiled or run natively here; native CI remains authority. The host lacks
`shellcheck`, `pytest`, and `pwsh`, so the shellcheck job, Python script tests,
and PowerShell installer smoke were not run locally; the installer re-run
suite was run through `bash`.
