# Plan 203: cycle 12 repository bug audit corrective pass

Status: in progress.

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