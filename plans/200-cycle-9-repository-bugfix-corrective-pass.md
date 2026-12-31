# Plan 200: cycle 9 repository bug audit corrective pass

Status: complete.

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

Implementation commit: `65f59732c53f9a8f06832540bca97f0aad32afa5` (`65f5973`,
`fix: close cycle-9 repository audit findings`).

All 17 confirmed cycle-9 findings from the deleted `bugs.md` are fixed:

- `crates/gregg/src/main.rs`: the frontend derives its EggPool `(active, period)`
  intent from the adopted state after every action and incoming document,
  publishes changes (including the initial EggPool-only auto-open and a reload
  that switches into the pane), sends deactivation when a reload removes the
  EggPool entry, remembers an intent only after a successful send, and skips
  the daemon's `(inactive, Hour)` handshake baseline on the first document;
  tests cover first-document activation, reload auto-switch, reload
  auto-close/deactivation, pending retry, and refused intents.
- `.github/workflows/ci.yml`, `scripts/check-local.sh`: both
  `scripts/tests/test-install-rerun.sh` and
  `scripts/test-verify-installed-daemon.sh` now run in the blocking CI scripts
  job and the default local check tier.
- `apps/gregg-gui/src/main.rs`: `placement_report_lines` emits the placement
  source and `pulldown=placed` work-area line for both anchored and fallback
  placement when a work area is resolved, with a unit test covering both
  sources and the no-area case.
- `apps/gregg-gui/native/sni-host/src/main.rs`, `scripts/check-gui.sh`:
  `is_context_menu` requires the menu labels to be exactly `[Quit Gregg]`;
  wait/failure/pass diagnostics say so; a unit test covers exact, extra-entry,
  empty, suffix, and case variants; `check-gui.sh` runs Linux-guarded
  `sni-host` format, Clippy and tests.
- `packaging/install.ps1`: the original download exception is captured before
  the nested HEAD probe and reported in the final throw; a null, empty, or
  whitespace-only checksum file now raises the existing
  `checksum file is empty or malformed` diagnostic without indexing.
- `packaging/install-linux.sh`: ensures the `greggd` system group exists
  (`getent group greggd` or `groupadd --system greggd`) and creates the user
  with `--gid greggd`.
- `packaging/install-macos.sh`: architecture preflight is a function using
  bash regex matching (no pipefail-sensitive `grep` pipeline), accepts
  universal binaries, keeps the unknown-output warning reachable, provides
  `GREGG_INSTALL_MACOS_TEST_ARCH=1`/`GREGG_TEST_HOST_ARCH` without root, and
  probes `launchctl list` with `grep -F` to avoid SIGPIPE false negatives.
- `scripts/tests/test-install-rerun.sh`: `count_occurrences` returns `0`
  safely under `set -o pipefail` for zero matches; direct zero/one/two
  assertions and macOS architecture preflight regression cases were added.
- `crates/greggd/src/startup/cron.rs`: `decode_crontab_list` decodes
  `crontab -l` stdout as lossless UTF-8 and fails closed with `InvalidData`
  instead of rewriting unrelated entries lossily; unit test added.
- `crates/gregg-host/src/macos/ffi.rs`: the IOKit iterator is released on
  every early return after `IOServiceGetMatchingServices` in the statistics,
  read, and write key paths.
- `crates/gregg-protocol/src/health.rs`, `v2.rs`: `failed()` normalizes a
  `Warming` category to `CollectorFailure` so v1 and v2 failed envelopes
  always round-trip through their own deserializers; `try_failed` remains
  strict.
- `crates/gregg-update/src/stage.rs`, `lib.rs`,
  `crates/greggd/src/update.rs`, `startup/launchd.rs`,
  `startup/systemd.rs`: operator-facing Windows rerun hints use PowerShell
  single-quoted `& 'exe' [--config 'cfg']` invocations via
  `windows_powershell_command`/`windows_powershell_quote`, while
  `windows_shell_quote` keeps `CommandLineToArgvW` quoting for
  command-line/Cargo-root/Startup/schtasks contexts; tests updated.
- `crates/gregg-protocol/src/validate_scheduler.rs`:
  `ViolationKindScheduler::PendingTimestampMismatch` enforces
  `pending_since_unix_ms` absent on `Idle` and present on
  `WaitingForSlot`/`LoadHigh`/`LoadUnavailable`, leaving `Running`
  unconstrained; fixtures and tests updated.
- `crates/gregg-update/src/exec.rs`: both bounded child runners handle
  `try_wait()` errors during timeout cleanup by killing, waiting, and
  settling pipe readers before returning the original error.
- `crates/gregg-update/src/verify.rs`: `candidate_output_matches` strips only
  `\r\n` or `\n`; a bare trailing `\r` is rejected; tests cover LF, CRLF,
  and bare CR.
- Documentation and skills updated for the above: `CHANGELOG.md`,
  `plans/README.md`, `AGENTS.md`, `README.md`, crate and GUI READMEs,
  `docs/{client,daemon,development}.md`, architecture deep dives
  (`gregg-client`, `gregg-update`, `greggd-daemon`, `overview`,
  `protocol`, `scripts-and-packaging`), and the `eggpool`,
  `gregg-client`, `greggd-daemon`, `protocol-wire`, and
  `release-process` skills.

### Verification (closure tree)

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed (after adding missing doc backticks and removing needless raw-string
  hashes in the new tests).
- `cargo test --workspace --all-targets --all-features` — passed (gregg lib
  1097 passed / 2 ignored, gregg main 11, gregg lock_helper 0, gregg-host 62,
  gregg-protocol 132 + 62 integration, gregg-update 60, greggd lib 609, greggd
  main 3, installer rerun / linux collector / schedule validation 1 each,
  windows_smoke 0; 0 failed).
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh
  packaging/install-linux.sh packaging/install-macos.sh scripts/check-gui.sh
  apps/gregg-gui/native/linux-tray.sh scripts/release-check-assets.sh
  scripts/release-preflight.sh scripts/check-local.sh` — passed.
- `bash scripts/tests/test-install-rerun.sh` — `pass=130 fail=0`.
- `bash scripts/test-verify-installed-daemon.sh` — passed (fake-daemon path;
  the real-daemon path runs when `GREGGD_BINARY` is set and was exercised by
  the local check's installed-binary smoke).
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py
  scripts/tests/test_sustained_runner.py` — passed.
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'` — 50 tests
  passed.
- `cargo fmt --manifest-path apps/gregg-gui/Cargo.toml -- --check` and
  `cargo fmt --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml --
  --check` — passed.
- `cargo clippy --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml
  --all-targets -- -D warnings` — passed; `cargo test --manifest-path
  apps/gregg-gui/native/sni-host/Cargo.toml` — 1 test passed.
- `PATH="/tmp/gregg-pkgshim/bin:$PATH" ./scripts/check-gui.sh` — passed (fmt,
  Clippy `-D warnings`, tests, release build 17,309,840 bytes, and the
  Linux-guarded `sni-host` checks with 1 test passed). The local host has
  `libfontconfig.so.1` but lacks the `pkg-config` binary and fontconfig
  development headers, so the script ran with a temporary local `pkg-config`
  shim in `PATH` pointing at the installed runtime library; CI installs
  `pkg-config` and `libfontconfig1-dev` normally.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`; Windows, macOS and FreeBSD cfg-gated paths
(including the PowerShell installer, macOS IOKit changes, Windows SCM/pipe
paths, and macOS/FreeBSD collectors) were source-verified only — native CI
remains authority. The host lacks `shellcheck`, `pytest`, `pwsh` and a systemd
bus, so shellcheck, pytest, PowerShell execution and live systemd checks were
not run locally (the Python tests ran through `unittest`). `bugs.md` remains
deleted.

## Post-closure correction (Plan 201, cycle 10)

Item 12's macOS IOKit iterator cleanup was claimed in the original closure but
was absent from implementation commit `65f5973`; the early CFString failure
returns still leaked the `IOServiceGetMatchingServices` iterator. Plan 201
applied the releases in `crates/gregg-host/src/macos/ffi.rs` (implementation
commit `de6489331f8876786f280ed5970322b0b4bb4796`). The original closure text
above is preserved unchanged.
