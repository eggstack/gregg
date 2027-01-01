# Plan 207: cycle 15 repository bug audit corrective pass

Status: complete.

Depends on: baseline `9aa08e95024106222f3eca901b50f45b10f6bb02` (main, after the independently integrated
Plan 206 native Windows verification correction and EggFetch 0.5 update; the
cycle-15 audit and implementation were rebased onto this baseline).
This is the fifteenth cycle of the repeated "interrogate the repo for bugs, write
findings, plan, implement, verify, commit" loop.

## Objective

Fix the two confirmed cycle-15 findings recorded in the deleted `bugs.md`:
allow the release workflow's explicit empty dispatch input to pass preflight
without weakening missing-option-value detection, and make client-daemon stop
and launch waits observe only the endpoint that actually answered instead of
every candidate path. Preserve the public `clientd::stop` signature, root
MSRV 1.89, the separate GUI workspace, protocol wire schema, bounded waits,
fail-closed ownership checks, and the release workflow layout.

## Corrective tasks

### Release preflight empty dispatch input (1)

1. **Distinguish a missing option argument from an explicit empty value
   (correcting Plan 205's over-strict validation):** in
   `scripts/release-preflight.sh`, make `--tag`, `--github-ref`, and
   `--input-tag` reject only a missing following token (`$# -lt 2`) rather
   than an empty token. Keep `error: <option> requires a value` for a truly
   missing value. Add a short comment documenting why an explicit empty value
   is accepted (the release workflow always passes `--input-tag "${DISPATCH_TAG}"`,
   and `DISPATCH_TAG` is empty on tag-push events).
2. **Lock the workflow invocation shape in tests:** in
   `scripts/tests/test-install-rerun.sh`, keep the missing-value cases and add
   a sandboxed case invoking
   `release-preflight.sh --github-ref refs/tags/v<workspace> --input-tag "" --skip-git-checks`
   (with the sandbox tree's workspace version) and assert success plus the
   derived tag/version output. Also cover an explicit empty
   `--github-ref`/tag-free invocation if useful without weakening the existing
   missing-value tests.

### Client-daemon stop endpoint specificity (2)

3. **Wait only on the answered endpoint in `request_shutdown`:** in
   `crates/gregg/src/clientd/daemon.rs`, stop checking all
   `identity.candidates()` after the stop acknowledgement; check only
   `attachment.endpoint`, which is the endpoint that answered the verified
   handshake (including the mismatch reconnect path). Keep the bounded 2-second
   wait and the "still listening" error when that endpoint remains live.
4. **Carry the answered endpoint to launch's post-stop wait without changing
   the public `stop` signature:** add a crate-private stop helper returning
   the answered endpoint (or equivalent internal result), keep
   `pub async fn stop(...) -> Result<(), AttachError>` delegating to it, and
   update `rotate` and `quiesce_for_update` in
   `crates/gregg/src/clientd/launch.rs` to pass that endpoint to
   `wait_gone`. Update `wait_gone` to probe only that one endpoint, keeping
   the Windows named-pipe `endpoint_is_live` path and the bounded timeout.
5. **Add regressions and reverse checks:** add a Unix client-daemon test that
   starts a real daemon on the primary candidate, creates a stale unconnected
   socket at the alternate candidate, and proves `stop` succeeds promptly and
   removes only the bound endpoint; add a launch test proving
   `quiesce_for_update` succeeds promptly with the same stale-candidate
   condition (failing if the old all-candidate stop wait or 5-second
   `wait_gone` behavior returns). Add an end-to-end CLI smoke if practical.
   Perform reverse checks restoring the old option validation and old
   all-candidate wait behavior and confirm the new tests fail, then confirm the
   fixed tree passes. Update source-assertion tests in `uninstall.rs` if the
   quiesce call spelling changes.

## Documentation and release-note pass

Update in the same pass: `CHANGELOG.md` (cycle-15 entry under Unreleased),
`plans/README.md` (Plan 207 in progress during the implementation commit),
`architecture/gregg-client.md` and/or `docs/client.md` and
`crates/gregg/README.md` where stop endpoint behavior is described,
`architecture/scripts-and-packaging.md` if release-preflight option behavior
is described, and the affected client/skill documentation if necessary. Do not
rewrite prior plan history; Plan 207 may explicitly note it corrects the
Plan 205 empty-value regression.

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

Also run focused checks for the fixes: `gregg` clientd daemon/launch/ipc tests,
the release-preflight sandbox cases, and the workflow-shaped preflight
invocation with an explicit empty `--input-tag`. Perform reverse checks
(temporarily restore old behavior and confirm the new tests/reproductions fail,
then confirm the fixed tree passes). `bugs.md` is deleted before commit. Commit
and push after all gates pass; record native CI/Windows/macOS/FreeBSD limits
truthfully in the closure and close this plan in the follow-up closure commit.

## Closure record

Implementation commit: `437ed66fd2d635c703b99db0cf79adb404c58c3e` (`437ed66`,
`fix: close cycle-15 repository audit findings`).

This cycle is recorded as Plan 207 to avoid colliding with the independently
integrated Plan 206 (native Windows verification correction) on `origin/main`;
the implementation was rebased onto
`9aa08e95024106222f3eca901b50f45b10f6bb02` with the EggFetch 0.5 update, and
the gates below were rerun on that integrated tree.

Both confirmed cycle-15 findings from the deleted `bugs.md` are fixed:

- `.github/workflows/release-binaries.yml` invocation compatibility and
  `scripts/release-preflight.sh`: value-taking options now reject only a
  missing following token, so an explicit empty `--input-tag ""` from a
  tag-push event is treated as absent and tag derivation falls through to
  `--github-ref`; missing-token diagnostics remain. `scripts/tests/test-install-rerun.sh`
  now runs the workflow-shaped
  `--github-ref ... --input-tag "" --skip-git-checks` case (suite grew from
  141 to 142 checks). This corrects Plan 205's empty-value validation
  regression. Reverse check with the pre-Plan-207 `-z` validation produced
  `pass=141 fail=1` with `error: --input-tag requires a value`; the fixed
  tree produces `pass=142 fail=0`.
- `crates/gregg/src/clientd/daemon.rs`, `ipc.rs`, `launch.rs`,
  `uninstall.rs`: `request_shutdown` now waits only for
  `attachment.endpoint` (the candidate that actually answered, including the
  cross-protocol reconnect), and `stop_with_endpoint` supplies that answered
  endpoint to launch's `wait_gone`, which probes only that endpoint;
  `daemon::stop` keeps its public signature. New tests
  `stop_waits_only_for_the_endpoint_that_answered` and
  `quiescing_a_running_daemon_ignores_a_stale_alternate_candidate` create a
  stale unconnected socket at the alternate candidate and assert prompt
  stop/quiesce while leaving the stale socket untouched. Reverse checks
  restoring the old all-candidate wait failed the daemon test after 2.41s
  (`Refused("the client daemon accepted the stop but is still listening")`)
  and failed the launch test after 5.10565495s (`ROTATE_STOP_TIMEOUT`); the
  fixed tree passes both. End-to-end CLI smoke on the integrated tree with a
  stale `/tmp` fallback socket: `daemon stop` exited 0 in 55ms with daemon
  exit 0 and primary removed; `daemon restart` exited 0 in 165ms, status
  reported running, subsequent stop exited 0, and status then exited 4 for
  definite absence.

Documentation and skills updated: `CHANGELOG.md`, `plans/README.md`,
`AGENTS.md`, `architecture/gregg-client.md`,
`architecture/scripts-and-packaging.md`, `docs/client.md`,
`crates/gregg/README.md`, and the `gregg-client` skill. `bugs.md` remains
deleted.

### Verification (closure tree)

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (2,055
  passed, 0 failed, 2 ignored: gregg lib 1103, gregg main 12, lock_helper 0,
  gregg-host 65, gregg-protocol 132 + 62 integration, gregg-update 60, greggd
  lib 615, greggd main 3, installer_rerun / linux_collector /
  schedule_validation 1 each, windows_smoke 0).
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh
  packaging/install-linux.sh packaging/install-macos.sh scripts/check-gui.sh
  apps/gregg-gui/native/linux-tray.sh scripts/release-check-assets.sh
  scripts/release-preflight.sh` — passed.
- `bash scripts/tests/test-install-rerun.sh` — `pass=142 fail=0`.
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
- Focused checks:
  `clientd::daemon::tests::stop_waits_only_for_the_endpoint_that_answered`
  and
  `clientd::launch::tests::quiescing_a_running_daemon_ignores_a_stale_alternate_candidate`
  passed; release-preflight sandbox case passed; end-to-end CLI smoke passed.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`; Windows, macOS, and FreeBSD cfg-gated paths were
source-reviewed only and not executed locally — native CI remains authority.
The host lacks `shellcheck`, `pytest`, `pwsh`, and a systemd bus, so
shellcheck, pytest, PowerShell execution, live systemd checks, and Windows
`smoke-windows.ps1` structural assertions were not run locally (the Python
tests ran through `unittest`). `bugs.md` remains deleted.
