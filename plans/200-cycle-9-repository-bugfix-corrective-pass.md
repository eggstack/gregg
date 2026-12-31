# Plan 200: cycle 9 repository bug audit corrective pass

Status: in progress.

Depends on: baseline `8e21f03` (main, Plan 199 closure).
This is the ninth cycle of the repeated "interrogate the repo for bugs, write
findings, plan, implement, verify, commit" loop.

## Objective

Fix all 17 confirmed cycle-9 audit findings recorded in the deleted `bugs.md`.
The findings cover EggPool activation intent after document adoption; CI and
local gate coverage for the shell regression suites and `sni-host`; GUI
placement evidence and the tray-menu assertion; PowerShell installer error
diagnostics and checksum guards; Linux/macOS installer group and architecture
preflight defects; a shell test counting helper; `greggd` crontab UTF-8
lossiness; the macOS IOKit iterator leak; health-response wire validity;
Windows elevated rerun quoting; scheduler `pending_since` validation; child
timeout cleanup; and candidate-version CRLF handling. Preserve the root MSRV
1.89, the separate GUI workspace, protocol wire schema, bounded-channel
discipline, and fail-closed update behavior.

## Corrective tasks

### Client EggPool intent (1)

1. **EggPool activation intent:** in `crates/gregg/src/main.rs`, derive the
   current `(active, period)` intent from `AppState` and publish it whenever
   it differs from what the daemon was last told (or on an explicit refresh),
   from both `dispatch_action` and `apply_document`. Remember an intent only
   after a successful send. Keep the daemon's handshake baseline
   `(inactive, Hour)` from minting a redundant first-document request while
   still sending deactivation when a previously active intent must be cleared
   (including when a reload removes EggPool and auto-closes the pane). Add
   tests for initial EggPool-only auto-open, reload auto-switch to EggPool, and
   reload auto-close/deactivation; retain the pending-period retry and refused
   intent tests.

### Gate coverage and test tooling (2, 7, 10)

2. **Shell regression suites in gates:** add
   `bash scripts/tests/test-install-rerun.sh` and
   `bash scripts/test-verify-installed-daemon.sh` to the CI `scripts` job
   and the `scripts/check-local.sh` default tier so neither suite is orphaned.
   Update the CI/development documentation in
   `architecture/scripts-and-packaging.md` and `docs/development.md`.

3. **`sni-host` checks and tests:** add Linux-guarded `cargo fmt --check`,
   `cargo clippy --all-targets -- -D warnings`, and `cargo test` for
   `apps/gregg-gui/native/sni-host/Cargo.toml` to `scripts/check-gui.sh`
   (and keep the existing CI build/exercise path). Add unit tests for the new
   pure menu-label helper in `sni-host/src/main.rs`, and update
   `apps/gregg-gui/native/README.md` and `apps/gregg-gui/README.md` to
   describe the exact-menu assertion and checks.

4. **Shell zero-match counter:** change `count_occurrences` in
   `scripts/tests/test-install-rerun.sh` to return `0` safely under
   `set -o pipefail` when the needle is absent, and add a direct check
   exercising zero and nonzero counts.

### GUI evidence and tray assertion (3, 4)

5. **macOS placement line:** in `apps/gregg-gui/src/main.rs`, format the
   placement source and `pulldown=placed …` lines independently through a
   pure helper so an activation-anchored placement emits both lines (with the
   resolved work area) like the fallback branch. Add a unit test covering
   anchor, fallback, and no-area behavior, and keep the README claim truthful.

6. **Exact `Quit Gregg` menu:** in
   `apps/gregg-gui/native/sni-host/src/main.rs`, replace the
   `label.contains(QUIT_ENTRY)` probe with a pure helper requiring the menu
   labels to be exactly `[QUIT_ENTRY]` (one entry and nothing else). Update
   the wait/failure/pass diagnostics to say the menu must carry `Quit Gregg`
   and nothing else, and unit-test the helper for exact, extra-entry, and
   empty menus.

### Installers (5, 6, 8, 9)

7. **PowerShell download diagnostic:** in `packaging/install.ps1`, capture
   the outer download exception (`$downloadError = $_`) before the nested
   HEAD probe and use it in the final `throw` so the original download
   failure is reported rather than the probe's error.

8. **PowerShell checksum guard:** guard against null/empty/whitespace checksum
   content before indexing `.Split()[0]`, throwing the existing
   `checksum file is empty or malformed` diagnostic.

9. **Linux group creation:** in `packaging/install-linux.sh`, ensure the
   `greggd` group exists (`getent group greggd || groupadd --system greggd`)
   and create the user with `--gid greggd` when absent, so `chown -R
   greggd:greggd` cannot fail on hosts without user-private groups. Add a
   test seam/fixture if practical (mirroring the existing arch test seam) and
   update packaging docs.

10. **macOS architecture preflight:** in `packaging/install-macos.sh`,
    extract the architecture check into an `arch_preflight` function that
    tolerates `grep` producing no match under `set -euo pipefail` (so the
    `could not determine binary architecture; continuing` warning is
    reachable), add `GREGG_INSTALL_MACOS_TEST_ARCH=1` /
    `GREGG_TEST_HOST_ARCH` test mode mirroring Linux, and change the
    `launchctl list | grep -q` service probe to avoid pipefail SIGPIPE false
    negatives. Add shell regression coverage for unknown/mismatch/match cases.

### Daemon, host, protocol, update (11-17)

11. **Crontab UTF-8 fail-closed:** in `crates/greggd/src/startup/cron.rs`,
    decode `crontab -l` stdout with `String::from_utf8` and return an
    `InvalidData` error on non-UTF-8 output instead of rewriting unrelated
    entries through `from_utf8_lossy`, matching the client's lossless
    crontab contract. Keep uninstall/no-marker paths from failing needlessly
    where applicable, add pure tests for valid and invalid UTF-8 tables, and
    document the fail-closed behavior.

12. **macOS IOKit iterator cleanup:** in
    `crates/gregg-host/src/macos/ffi.rs`, release the `IOServiceGetMatchingServices`
    iterator on every early return after it is obtained (CFString allocation
    failures for the statistics/read/write keys and later error returns), with
    a comment and source-only verification on Linux.

13. **Health wire validity:** make `HealthResponse::failed` (v1) and
    `HealthResponseV2::failed` always emit a wire-valid pair when called with
    `HealthCategory::Warming` instead of emitting `failed`+`warming` that
    their own deserializer rejects. Normalize the category to a terminal one
    (and document it) or provide an infallible mapping consistent with
    `try_failed`; update the v1/v2 tests and docs to assert round-trip
    deserialization for both versions.

14. **Windows PowerShell rerun hints:** in `crates/gregg-update/src/stage.rs`,
    add a PowerShell-safe quoting helper for elevated rerun hints
    (`& '…' …` with doubled embedded single quotes) and use it for
    `elevated_rerun_command` and `greggd`'s `rerun_restart_command`,
    leaving `windows_shell_quote` unchanged for command-line/Startup/schtasks
    contexts. Update affected tests and the Windows wording in
    `architecture/gregg-update.md`, `architecture/scripts-and-packaging.md`,
    `architecture/greggd-daemon.md`, `.opencode/skills/release-process/SKILL.md`,
    and `AGENTS.md`.

15. **Scheduler pending timestamp relation:** in
    `crates/gregg-protocol/src/validate_scheduler.rs`, add a
    `PendingTimestampMismatch` violation kind and enforce `Idle` →
    `pending_since_unix_ms == None`, `WaitingForSlot`/`LoadHigh`/`LoadUnavailable`
    → `Some`; do not constrain `Running` (both values are valid daemon
    output depending on whether another occurrence is pending). Add tests and
    update any scheduler documentation.

16. **Child timeout error cleanup:** in `crates/gregg-update/src/exec.rs`,
    handle `child.try_wait()` errors in both `run_child_with_timeout` and
    `run_child_with_timeout_capped_both` by killing, waiting, and settling the
    pipe readers before returning the original error. Add a focused test if a
    deterministic seam exists.

17. **Candidate version CRLF:** in `crates/gregg-update/src/verify.rs`,
    strip only a single `\r\n` or `\n` suffix in `candidate_output_matches`
    so a bare trailing `\r` is rejected; add tests for LF, CRLF, and bare CR.

## Documentation and release-note pass

Update in the same pass: `CHANGELOG.md` (cycle-9 entry under Unreleased),
affected READMEs (`apps/gregg-gui/README.md, apps/gregg-gui/native/README.md,
crates/gregg/README.md, crates/greggd/README.md, README.md`), architecture
deep dives (`architecture/gregg-client.md,
architecture/scripts-and-packaging.md, architecture/gregg-update.md,
architecture/greggd-daemon.md`), skills
(`.opencode/skills/release-process/SKILL.md`,
`.opencode/skills/eggpool/SKILL.md` if applicable), `docs/development.md`,
and `plans/README.md`. Add the Plan 200 closure record with implementation SHA
and verification evidence (append, never rewrite history).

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
- `PATH="/tmp/gregg-pkgshim/bin:$PATH" ./scripts/check-gui.sh` (local pkg-config shim as recorded in Plan 199)
- direct shell checks for `install-macos.sh` arch test mode and
  `count_occurrences` zero-match behavior.

`bugs.md` is deleted before commit. Commit and push after all gates pass;
record native CI/Windows/macOS limits truthfully in the closure.

## Closure record

(append after implementation and verification)
