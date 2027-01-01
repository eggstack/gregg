# Plan 203: cycle 12 repository bug audit corrective pass

Status: complete.

Depends on: baseline `94ebd78` (main, Plan 202 closure).
This is the twelfth cycle of the repeated "interrogate the repo for bugs, write
findings, plan, implement, verify, commit" loop.

## Objective

Fix all nine confirmed cycle-12 audit findings recorded in the deleted
`bugs.md`: the GUI's stale Slint `PanelMode` after dismissal, the right-button
header-drag press-origin bug, the stale `placement.rs` module documentation,
legacy installer architecture matching against the `file` pathname, release
asset validation accepting unexpected staged files, non-finite sustained-runner
sampling arguments, `try_wait()` error-path child/pipe leaks in `greggd`
startup, the configured display-name validation documentation divergence, and
CRLF crontab line-ending normalization. Preserve the root MSRV 1.89, the
separate GUI workspace, the protocol wire schema, bounded-channel/process
discipline, and fail-closed update behavior.

## Corrective tasks

### GUI panel state and header drag (1, 2, 3)

1. **Sync the Slint view on render/reopen:** in
   `apps/gregg-gui/src/main.rs`, ensure `render_panel` (or `show_pulldown`
   through a shared sync helper used by both) synchronizes the Rust
   `view_mode`/`form` into the Slint `mode` and form properties so a
   dismissed Add/Edit form or Detail view cannot reopen stale. Extend the
   software-panel test to dismiss from an AddHost form and assert the reopened
   panel is `PanelMode::Fleet` with cleared form fields and no stale Apply
   state.
2. **Ignore non-left header drags:** in
   `apps/gregg-gui/src/ui/main.slint`, gate the header `moved` handler on
   `self.pressed` (or an equivalent left-button check) so right-button drags
   cannot subtract a stale/zero `pressed_x`/`pressed_y`. Add a regression
   assertion over the Slint source (or a software pointer-event test) proving
   `moved` only emits `dragged` with a left press.
3. **Correct placement module documentation:** update
   `apps/gregg-gui/src/placement.rs` module comments to describe the movable
   header, content-derived size with no resize grip, and offset-only state
   persistence, matching `state.rs` and the tests.

### Installers and release validation (4, 5, 6)

4. **Parse only the `file` description:** in `packaging/install-linux.sh` and
   `packaging/install-macos.sh`, use `file -b "$binary"` (or strip the
   leading pathname prefix) before architecture family matching, and include
   the binary path only in diagnostics. Update the fake `file` command in
   `scripts/tests/test-install-rerun.sh` to mimic real output with a pathname
   unless `-b` is passed; add pathname-token regression cases for Linux
   (ARM64 description under an `x86_64` path must pass on aarch64) and macOS
   (arm64 description under an `x86_64` path must fail on x86_64).
5. **Reject unexpected release assets:** in `scripts/release-check-assets.sh`,
   enumerate `dist/` entries and fail when any entry is not in the expected
   asset/checksum set (while retaining the existing missing/malformed checks).
   Add a shell regression case in `scripts/tests/test-install-rerun.sh` (valid
   staged set passes; an extra file fails with an `UNEXPECTED:` diagnostic).
6. **Reject non-finite sustained-runner arguments:** in
   `scripts/run-mixed-fleet-sustained.py`, require
   `math.isfinite(requested_secs)` and
   `math.isfinite(sample_interval_secs)` in
   `validate_sampling_schedule`, raising `SustainedEvidenceError` so the CLI
   prints its normal `FATAL:` diagnostic. Add Python tests for `nan` and
   `inf` on both arguments, and verify the CLI path.

### Daemon startup, config docs, and cron preservation (7, 8, 9)

7. **Clean up children on `try_wait` errors:** in
   `crates/greggd/src/startup/process.rs`, replace the early `?` with an
   explicit `Err` arm that kills and waits the manager child, settles the
   stdout/stderr pipe readers, and returns the original error. Do the same
   child cleanup for the restarted-daemon poll in
   `crates/greggd/src/startup/install.rs` before returning the mapped
   `InstallError::Io`.
8. **Align display-name validation documentation:** update
   `architecture/greggd-daemon.md` (and any supporting config comment) to state
   that the trimmed configured `name` must be non-empty, at most 128
   characters and 128 UTF-8 bytes, and control-free, with host collectors
   trimming/clipping the published override; remove the unsupported 128
   JSON-escaped-byte claim. No runtime validation change is required.
9. **Preserve CRLF crontab lines:** in `crates/greggd/src/startup/cron.rs`,
   remove/merge lines preserving their original `\n`/`\r\n` terminators
   (for example `split_inclusive('\n')` or equivalent) while keeping
   ownership/parser matching trim-tolerant. Add a unit test proving unrelated
   CRLF lines survive removal and merge byte-for-byte with idempotent merge.

## Documentation and release-note pass

Update in the same pass: `CHANGELOG.md` (cycle-12 entry under Unreleased),
`plans/README.md` (Plan 203 in progress during the implementation commit),
`architecture/greggd-daemon.md` (display-name contract and cron preservation
wording as needed), `architecture/scripts-and-packaging.md` and
`.opencode/skills/release-process/SKILL.md` (unexpected staged assets fail
validation), `AGENTS.md` if a stated invariant changes, and any GUI/config
docs affected. Do not rewrite prior plan history.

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

Also run focused checks for the fixes: GUI software-panel dismissal/reopen and
drag-source regression, installer architecture pathname cases, release-check
extra-file case, sustained-runner non-finite cases, `greggd` cron CRLF and
scheduler/startup tests, and the existing host normalization test. `bugs.md`
is deleted before commit. Commit and push after all gates pass; record native
CI/Windows/macOS limits truthfully in the closure and close this plan in the
follow-up closure commit.

## Closure record

Implementation commit: `05792614667859907cebf6cc624d8f94894185fd` (`0579261`,
`fix: close cycle-12 repository audit findings`).

All 9 confirmed cycle-12 findings from the deleted `bugs.md` are fixed:

- `apps/gregg-gui/src/main.rs`: extracted `sync_panel_view` and call it from
  `render_panel` as well as `push_view`, so dismissing the panel from an
  Add/Edit form resets the Slint `PanelMode` and form fields on the next
  render; the software-panel test covers the dismissed AddHost form.
- `apps/gregg-gui/src/ui/main.slint` + `main.rs`: the header `moved` handler
  is gated on `if (self.pressed)` so right-button drags cannot subtract a
  stale/zero press origin; a source regression test asserts the guard.
- `apps/gregg-gui/src/placement.rs`: module documentation now describes the
  movable header, content-derived size with no resize grip, and offset-only
  persistence.
- `packaging/install-linux.sh`, `packaging/install-macos.sh`: architecture
  preflight reads `file -b` descriptions only (pathname appears in diagnostics
  only), so path components cannot be mistaken for architecture tokens.
- `scripts/release-check-assets.sh`: enumerates staged entries and fails with
  `UNEXPECTED:` for any entry outside the expected asset/checksum set.
- `scripts/run-mixed-fleet-sustained.py`: `validate_sampling_schedule` rejects
  non-finite duration/interval values with `SustainedEvidenceError`, so the CLI
  reports `FATAL:` without a traceback.
- `crates/greggd/src/startup/process.rs`, `startup/install.rs`: explicit
  `try_wait()` error arms kill and reap the child (and settle captured pipe
  readers in the bounded helper) before returning the original error.
- `crates/greggd/src/startup/cron.rs`: cron block removal and merge split on
  `split_inclusive('\n')` and rejoin with `""`, preserving every retained
  line's LF/CRLF terminator byte-for-byte; new CRLF removal/merge/idempotence
  test.
- `architecture/greggd-daemon.md`: display-name contract states the trimmed
  non-empty <=128 characters / <=128 UTF-8 bytes / control-free rule and that
  host collectors trim and clip the published override to 128 raw UTF-8 bytes
  (removing the unsupported 128 JSON-escaped-byte claim).

Documentation and skills updated: `CHANGELOG.md`, `plans/README.md`,
`architecture/greggd-daemon.md`, `architecture/scripts-and-packaging.md`,
`crates/greggd/README.md`, and the `greggd-daemon`/`release-process` skills.
Regression coverage added in the existing suites: GUI software-panel
dismissal/reopen and header-drag source test; installer pathname-token cases
for Linux and macOS; release asset valid-set and stray-entry cases; sustained
runner non-finite validation and CLI tests; greggd CRLF cron test.

### Verification (closure tree)

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (gregg lib
  1097 passed / 2 ignored, gregg main 11, gregg lock_helper 0, gregg-host 65,
  gregg-protocol 132 + 62 integration, gregg-update 60, greggd lib 613, greggd
  main 3, installer rerun / linux collector / schedule validation 1 each,
  windows_smoke 0; 2,046 passed, 0 failed, 2 ignored). Focused cron suite: 31
  passed.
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
- `PATH="/tmp/gregg-pkgshim/bin:$PATH" ./scripts/check-gui.sh` — passed (fmt,
  Clippy `-D warnings`, 220 GUI tests, release build 17,309,840 bytes, and the
  Linux-guarded `sni-host` checks with 1 test passed). The local host has
  `libfontconfig.so.1` but lacks the `pkg-config` binary and fontconfig
  development headers, so the script ran with the recorded temporary local
  `pkg-config` shim in `PATH`; CI installs `pkg-config` and
  `libfontconfig1-dev` normally.

Reverse-check performed on temporary copies outside the repository: the
previous installer scripts misclassified an ARM aarch64 description under an
`x86_64` path and accepted an arm64 description under an `x86_64` path; the
previous `scripts/release-check-assets.sh` accepted a stray staged file; the
previous sustained-runner validator raised `ValueError` for a NaN duration and
silently accepted an infinite sample interval. The current tree passes the
corresponding regression tests.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`; Windows, macOS, and FreeBSD cfg-gated paths were
source-verified only — native CI remains authority. The host lacks `shellcheck`,
`pytest`, `pwsh`, and a systemd bus, so shellcheck, pytest, PowerShell
execution, live systemd checks, and Windows `smoke-windows.ps1` structural
assertions were not run locally (the Python tests ran through `unittest`).
`bugs.md` remains deleted.