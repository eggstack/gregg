# Plan 204: cycle 13 repository bug audit corrective pass

Status: complete.

Depends on: baseline `1b76301` (main, Plan 203 closure).
This is the thirteenth cycle of the repeated "interrogate the repo for bugs, write
findings, plan, implement, verify, commit" loop.

## Objective

Fix all three confirmed cycle-13 audit findings recorded in the deleted
`bugs.md`: the FreeBSD collector's blank display-name fallback mismatch, the
`greggd` control-socket fallback depending on `TMPDIR`, and the client
crontab merge/removal normalizing unrelated CRLF lines to LF. Preserve the root
MSRV 1.89, the separate GUI workspace, protocol wire schema, bounded-channel
and process discipline, fail-closed update/startup behavior, and byte-for-byte
preservation of operator crontab content.

## Corrective tasks

### Host identity fallback (1)

1. **Match FreeBSD blank display-name fallback to the other backends:** in
   `crates/gregg-host/src/freebsd/mod.rs`, trim and strip NUL from the supplied
   display name, fall back to the clipped native hostname when it is empty, and
   keep the existing 128-byte UTF-8-boundary clipping and `"unknown"` fallback
   for empty native identity fields. Add FreeBSD backend tests
   (`crates/gregg-host/src/freebsd/tests.rs`) proving a trimmed override wins
   and a whitespace-only override yields the hostname, and update
   `architecture/collectors.md` so the display-name fallback/trim-before-clip
   statement covers all four backends. FreeBSD tests are cfg-gated and not
   compiled on the Linux host; record that as a local verification limit.

### Daemon control socket determinism (2)

2. **Make the fallback control socket independent of `TMPDIR`:** in
   `crates/greggd/src/control.rs`, resolve `ControlIdentity::fallback` under
   the fixed standard temp directory `/tmp` instead of
   `std::env::temp_dir()` so a daemon started by a service manager and an
   operator's `greggd stop` always agree. Update the fallback/error diagnostics
   and `architecture/greggd-daemon.md` wording, and change the fallback test to
   require the `/tmp` parent explicitly. Verify with the control tests and an
   end-to-end run/stop reproduction using a long config path (forcing the
   fallback) and a different `TMPDIR` for `stop`.

### Client crontab line-ending preservation (3)

3. **Preserve CRLF terminators in client cron merge/removal:** in
   `crates/gregg/src/clientd/startup.rs`, split existing crontab content with
   `split_inclusive('\n')`, strip only the line terminator for marker/command
   matching (so CRLF unmarked owned lines are recognized), and join retained
   lines with `""` in both merge and removal instead of `.lines()`/`"\n"`;
   stop trimming trailing newlines/blank lines so unrelated content survives
   byte-for-byte. Add tests covering CRLF unrelated lines through merge,
   re-merge idempotence, removal, and CRLF-terminated unmarked owned command
   replacement. Update `architecture/gregg-client.md`, the `gregg-client`
   skill, and `docs/client.md` to state that unrelated crontab lines keep
   their original LF/CRLF terminators.

## Documentation and release-note pass

Update in the same pass: `CHANGELOG.md` (cycle-13 entry under Unreleased),
`plans/README.md` (Plan 204 in progress during the implementation commit),
`architecture/collectors.md`, `architecture/greggd-daemon.md`,
`architecture/gregg-client.md`, `docs/client.md`, and the `gregg-client`
skill. Do not rewrite prior plan history.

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

Also run focused checks for the fixes: FreeBSD `gregg-host` backend tests
(note cfg gating on Linux), `greggd` control socket tests plus the long-config
`TMPDIR` run/stop reproduction, `gregg` clientd startup CRLF merge/removal
tests, and existing host normalization tests. `bugs.md` is deleted before
commit. Commit and push after all gates pass; record native CI/Windows/macOS/
FreeBSD limits truthfully in the closure and close this plan in the follow-up
closure commit.

## Closure record

Implementation commit: `ab5ea7abcb085112023f229603a2e879944772c6` (`ab5ea7a`,
`fix: close cycle-13 repository audit findings`).

All 3 confirmed cycle-13 findings from the deleted `bugs.md` are fixed:

- `crates/gregg-host/src/freebsd/mod.rs` + `crates/gregg-host/src/freebsd/tests.rs`:
  the FreeBSD collector trims and NUL-strips the configured display name (NUL
  removal happens before trimming so an exposed edge cannot survive as blank
  whitespace), falls back to the clipped native hostname when the result is
  empty, and adds `display_name_is_trimmed_and_blank_falls_back_to_hostname`.
  FreeBSD tests are `#[cfg(target_os = "freebsd")]` and were not compiled on
  this Linux host.
- `crates/greggd/src/control.rs`: `ControlIdentity::fallback` now resolves the
  fallback control socket under the fixed `/tmp` directory instead of
  `std::env::temp_dir()`, so a service-managed daemon and an operator's
  `greggd stop` agree regardless of `TMPDIR`; the `NoSecureControl` diagnostic
  and docs name `/tmp`, and `fallback_path_is_deterministic_and_uses_standard_tmp`
  asserts the `/tmp` parent explicitly. End-to-end reproduction used a long
  config path whose primary socket path is 122 bytes (forcing the fallback):
  the daemon started with `env -u TMPDIR`, then `TMPDIR=/var/tmp greggd ...
  stop` printed `greggd stopped` and the daemon exited; the reverse check with
  the old `temp_dir()` derivation printed `greggd not running` while the
  daemon stayed alive.
- `crates/gregg/src/clientd/startup.rs`: cron merge/removal now split with
  `split_inclusive('\n')`, match marker and command lines through
  `cron_line_text` (stripping only the terminator, so a CRLF-terminated
  unmarked owned command is recognized), and rejoin retained raw slices with
  `""`, preserving each line's original LF/CRLF terminator and trailing blank
  lines byte-for-byte. New regression test
  `crlf_crontab_lines_keep_their_terminators_through_merge_and_removal` covers
  CRLF preservation through merge, byte-idempotent re-merge, exact removal,
  and CRLF unmarked command replacement; reverting `startup.rs` to the old
  `.lines()`/`"\n"` join made that test fail, and the fixed tree passes it.

Documentation and skills updated: `CHANGELOG.md`, `plans/README.md`,
`architecture/collectors.md`, `architecture/greggd-daemon.md`,
`architecture/gregg-client.md`, `docs/client.md`, and the
`greggd-daemon`/`gregg-client` skills.

### Verification (closure tree)

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (gregg lib
  1098 passed / 2 ignored, gregg main 11, gregg lock_helper 0, gregg-host 65,
  gregg-protocol 132 + 62 integration, gregg-update 60, greggd lib 613, greggd
  main 3, installer rerun / linux collector / schedule validation 1 each,
  windows_smoke 0; 2,047 passed, 0 failed, 2 ignored). Focused control suite:
  29 passed; focused gregg clientd startup suite: 54 passed.
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh
  packaging/install-linux.sh packaging/install-macos.sh scripts/check-gui.sh
  apps/gregg-gui/native/linux-tray.sh scripts/release-check-assets.sh
  scripts/release-preflight.sh` — passed.
- `bash scripts/tests/test-install-rerun.sh` — `pass=134 fail=0`.
- `bash scripts/test-verify-installed-daemon.sh` — passed (fake-daemon path;
  real-daemon path skipped without `GREGGD_BINARY`).
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py
  scripts/tests/test_sustained_runner.py` — passed.
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'` — 52 tests
  passed.
- `cargo fmt --manifest-path apps/gregg-gui/Cargo.toml -- --check` and
  `cargo fmt --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml --
  --check` — passed.
- `cargo clippy --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml
  --all-targets -- -D warnings` — passed; `cargo test --manifest-path
  apps/gregg-gui/native/sni-host/Cargo.toml` — 1 test passed.
- `PATH="/tmp/gregg-pkgshim/bin:$PATH" ./scripts/check-gui.sh` — passed
  (sni-host checks with 1 test, release binary 17,309,840 bytes,
  `=== gui checks passed ===`), using the recorded temporary local
  `pkg-config` shim; CI installs `pkg-config` and `libfontconfig1-dev`.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`; FreeBSD backend code and tests (including the new
FreeBSD display-name test), Windows, and macOS cfg-gated paths were
source-verified only — native CI remains authority. The host lacks
`shellcheck`, `pytest`, `pwsh`, and a systemd bus, so shellcheck, pytest,
PowerShell execution, live systemd checks, and Windows `smoke-windows.ps1`
structural assertions were not run locally (the Python tests ran through
`unittest`). `bugs.md` remains deleted.

