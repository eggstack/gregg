# Plan 205: cycle 14 repository bug audit corrective pass

Status: complete.

Depends on: baseline `bd2dffd` (main, Plan 204 closure).
This is the fourteenth cycle of the repeated "interrogate the repo for bugs, write
findings, plan, implement, verify, commit" loop.

## Objective

Fix all six confirmed cycle-14 audit findings recorded in the deleted
`bugs.md`: keep exact remote cron job names as frontend selection/history
identity while sanitizing only display, make the Unix client-daemon fallback
endpoint and launch lock independent of `TMPDIR`, preserve trailing LF blank
lines in `greggd` cron merge, and correct three `scripts/release-preflight.sh`
version/argument checks. Preserve root MSRV 1.89, the separate GUI workspace,
protocol wire schema, bounded-channel/process discipline, fail-closed
update/startup behavior, and byte-for-byte operator crontab preservation.

## Corrective tasks

### Client cron job identity (1)

1. **Keep cron job names exact and escape them only at render:** in
   `crates/gregg/src/state.rs`, stop rewriting `summary.jobs[].name` and
   `history[].job` in `clean_cron` (keep sanitizing display-only schedules and
   record stdout/stderr). In `crates/gregg/src/ui/cron.rs`, switch the local
   `inert` one-row helper to `sanitize_single_line` and use it for job rows,
   schedule, stale reason, and selected-job header so raw names are escaped
   locally without changing stored identity. Verify `forward_cron_intent` sends
   the exact raw name and the renderer/daemon lookup finds retained records. Add
   state/app, main intent, and renderer tests covering a raw job name requiring
   escaping (e.g. U+202E/U+2028), exact records displayed rather than “no
   terminal records yet”, and single-line newline escaping. Update
   `architecture/gregg-client.md`, `AGENTS.md`, `docs/client.md`, and the
   `gregg-client` skill.

### Client-daemon fallback determinism (2)

2. **Resolve the Unix fallback under fixed `/tmp`:** in
   `crates/gregg/src/clientd/identity.rs`, make `ClientDaemonIdentity::fallback`
   use the fixed `/tmp` directory instead of `std::env::temp_dir()` so the
   fallback endpoint and its launch lock are environment-independent. Update
   docs/comments/tests (`the_fallback_lives_under_fixed_tmp`, long-path fallback
   and launch-lock tests; keep Windows named-pipe behavior and its temp-dir lock
   documented). Run focused clientd tests and, where practical, a long-config
   e2e daemon run/status check with different `TMPDIR` values. Update
   `architecture/gregg-client.md`, `.opencode/skills/gregg-client/SKILL.md`,
   and `CHANGELOG.md`.

### Daemon cron trailing blank lines (3)

3. **Preserve trailing LF blank lines in `greggd` cron merge:** in
   `crates/greggd/src/startup/cron.rs`, replace the
   `trim_end_matches('\n')` boundary with the client's byte-preserving logic:
   leave the stripped prefix unchanged, insert a newline only when non-empty and
   not LF-terminated, then append the new block and ensure a trailing newline.
   Add a regression test proving `"FOO=bar\n\n\n"` survives merge byte-for-byte,
   re-merge is idempotent, and removal restores the original bytes; verify empty
   existing input still returns the block alone. Update
   `architecture/greggd-daemon.md`/`crates/greggd/README.md` wording if needed
   and `CHANGELOG.md`.

### Release preflight checks (4-6)

4. **Scan every internal dependency declaration with clear diagnostics:** in
   `scripts/release-preflight.sh`, replace the `head -1`/`sed` extraction with
   a shared shell helper that mirrors `scripts/check-local.sh`: require at
   least one declaration, iterate every declaration line, extract the registry
   version via `BASH_REMATCH`, distinguish “no registry version” from a
   mismatch, and check `gregg-protocol`, `gregg-update` (both `greggd`/`gregg`),
   and `gregg-host` (`greggd`).
5. **Allow trailing comments on `version.workspace = true`:** align the
   manifest regex with `scripts/check-local.sh` so trailing whitespace/comments
   are accepted.
6. **Report missing option values:** validate that `--tag`, `--github-ref`, and
   `--input-tag` have a non-empty following argument before shifting, printing
   `error: <option> requires a value` and exiting nonzero.
   Add sandboxed regression cases to `scripts/tests/test-install-rerun.sh`
   covering all declaration lines (including a wrong second declaration and a
   versionless declaration), trailing-comment manifests, and missing values for
   all three options; keep the script bash-3-compatible/shellcheck-clean.

## Documentation and release-note pass

Update in the same pass: `CHANGELOG.md` (cycle-14 entry under Unreleased),
`plans/README.md` (Plan 205 in progress during the implementation commit),
`AGENTS.md` (remote text/cron identity and client fallback invariants as
needed), `architecture/gregg-client.md`, `architecture/greggd-daemon.md`,
`docs/client.md`, `crates/greggd/README.md` if wording changes, and the
`gregg-client` skill. Do not rewrite prior plan history.

## Verification

Run every repository gate on the final tree:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-targets --all-features`
- `cargo doc -p greggd --no-deps --all-features`
- `./scripts/check-local.sh`
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh packaging/install-linux.sh packaging/install-macos.sh scripts/check-gui.sh apps/gregg-gui/native/linux-tray.sh scripts/release-check-assets.sh scripts/release-preflight.sh`
- `bash scripts/tests/test-install-rerun.sh`
- `bash scripts/test-verify-installed-daemon.sh`
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py scripts/tests/test_sustained_runner.py`
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'`
- `cargo fmt --manifest-path apps/gregg-gui/Cargo.toml -- --check`
- `cargo fmt --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml -- --check`
- `cargo clippy --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml`
- `PATH="/tmp/gregg-pkgshim/bin:$PATH" ./scripts/check-gui.sh` (local pkg-config shim as recorded in Plan 201)

Also run focused checks for the fixes: `gregg` state/main/ui cron identity
tests and clientd identity/launch/ipc fallback tests, `greggd` startup cron
merge tests, and release-preflight sandbox cases. Perform reverse checks
(temporarily restore old behavior and confirm the new tests/reproductions fail,
then confirm the fixed tree passes). `bugs.md` is deleted before commit. Commit
and push after all gates pass; record native CI/Windows/macOS/FreeBSD limits
truthfully in the closure and close this plan in the follow-up closure commit.

## Closure record

Implementation commit: `195edebbe78b70be99c68af231cfd02f8a915fda` (`195edeb`,
`fix: close cycle-14 repository audit findings`).

All 6 confirmed cycle-14 findings from the deleted `bugs.md` are fixed:

- `crates/gregg/src/state.rs`, `crates/gregg/src/ui/cron.rs`,
  `crates/gregg/src/main.rs`: `clean_cron` now keeps `summary.jobs[].name` and
  `history[].job` exact as selection/intent/history identity while continuing
  to sanitize display-only schedules and record output; `ui/cron.rs::inert`
  uses `sanitize_single_line` so job rows, schedule, notice, and selected-job
  header cannot split a row. New tests
  `an_escaped_job_name_still_round_trips_as_the_history_identity`,
  `an_escaped_cron_job_name_is_forwarded_verbatim`,
  `escaped_job_names_keep_their_records_and_render_inert`, and
  `one_row_cron_fields_escape_an_embedded_newline_instead_of_splitting` cover
  the round-trip, intent, display, and newline escaping. Reverse check:
  restoring adoption-time sanitization failed both the state and intent tests;
  the fixed tree passes.
- `crates/gregg/src/clientd/identity.rs`, `crates/gregg/src/clientd/launch.rs`:
  the Unix client-daemon fallback endpoint and launch lock resolve under fixed
  `/tmp` instead of `std::env::temp_dir()`; docs/comments state the Windows
  named-pipe endpoint and per-user launch lock remain unchanged. Tests
  `the_fallback_lives_under_fixed_tmp`,
  `a_very_long_path_reports_no_unix_socket_location`,
  `an_unwritable_config_directory_falls_back_to_the_fixed_tmp_launch_lock`, and
  `a_config_inside_the_temp_directory_yields_one_location` assert the fixed
  location. Reverse check under `TMPDIR=/var/tmp`: the old `temp_dir()`
  derivation failed all four tests; the fixed tree passes. End-to-end smoke with
  a 70-character directory under `/tmp` (primary socket > `UNIX_PATH_MAX`)
  started `gregg daemon run` with `TMPDIR=/var/tmp`; `gregg daemon status`
  and `daemon stop` under `TMPDIR=/tmp` succeeded, reporting
  `/tmp/gregg-client-fc40a25ca7c129ec.sock`, and the daemon exited 0.
- `crates/greggd/src/startup/cron.rs`: `merge_crontab` no longer trims all
  trailing LF blank lines; it preserves the stripped prefix bytes and inserts a
  boundary newline only when non-empty and not LF-terminated. New test
  `trailing_lf_blank_lines_survive_merge_byte_for_byte` covers trailing blank
  lines, blank-only content, idempotence, and exact removal; reverse check with
  the old `trim_end_matches('\n')` failed it.
- `scripts/release-preflight.sh`: dependency checking now iterates every
  declaration line via `check_internal_dependency` with `BASH_REMATCH` and
  distinguishes missing registry versions from mismatches for
  `gregg-protocol`, `gregg-update`, and `gregg-host`; the
  `version.workspace = true` check accepts a trailing comment; `--tag`,
  `--github-ref`, and `--input-tag` validate a non-empty value and print
  `error: <option> requires a value`. New sandbox cases in
  `scripts/tests/test-install-rerun.sh` cover all three areas (suite grew from
  134 to 141 checks). Reverse check with the pre-change script produced
  `pass=135 fail=6`; the fixed tree produces `pass=141 fail=0`.

Documentation and skills updated: `CHANGELOG.md`, `plans/README.md`,
`AGENTS.md`, `architecture/gregg-client.md`, `architecture/greggd-daemon.md`,
`docs/client.md`, `crates/gregg/README.md`, `crates/greggd/README.md`, and the
`gregg-client` skill. `bugs.md` remains deleted.

### Verification (closure tree)

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (2,052
  passed, 0 failed, 2 ignored: gregg lib 1101, gregg main 12, lock_helper 0,
  gregg-host 65, gregg-protocol 132 + 62 integration, gregg-update 60, greggd
  lib 614, greggd main 3, installer_rerun / linux_collector /
  schedule_validation 1 each, windows_smoke 0).
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh
  packaging/install-linux.sh packaging/install-macos.sh scripts/check-gui.sh
  apps/gregg-gui/native/linux-tray.sh scripts/release-check-assets.sh
  scripts/release-preflight.sh` — passed.
- `bash scripts/tests/test-install-rerun.sh` — `pass=141 fail=0`.
- `bash scripts/test-verify-installed-daemon.sh` — passed (fake-daemon path;
  real-daemon path skipped without `GREGGD_BINARY`).
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py
  scripts/tests/test_sustained_runner.py` — passed.
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'` — 52 tests
  passed.
- `cargo fmt --manifest-path apps/gregg-gui/Cargo.toml -- --check` and
  `cargo fmt --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml -- --check`
  — passed.
- `cargo clippy --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml
  --all-targets -- -D warnings` — passed; `cargo test --manifest-path
  apps/gregg-gui/native/sni-host/Cargo.toml` — 1 test passed.
- `PATH="/tmp/gregg-pkgshim/bin:$PATH" ./scripts/check-gui.sh` — passed
  (sni-host checks with 1 test, release binary 17,309,840 bytes,
  `=== gui checks passed ===`), using the recorded temporary local
  `pkg-config` shim; CI installs `pkg-config` and `libfontconfig1-dev`.
- Focused checks: `gregg` cron identity/renderer tests 7 passed plus binary
  intent test 1 passed; `greggd` `startup::cron::tests` 32 passed; alternate
  `TMPDIR=/var/tmp` client fallback tests 4 passed.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`; Windows, macOS, and FreeBSD cfg-gated paths were
source-verified only — native CI remains authority. The host lacks
`shellcheck`, `pytest`, `pwsh`, and a systemd bus, so shellcheck, pytest,
PowerShell execution, live systemd checks, and Windows `smoke-windows.ps1`
structural assertions were not run locally (the Python tests ran through
`unittest`). `bugs.md` remains deleted.
