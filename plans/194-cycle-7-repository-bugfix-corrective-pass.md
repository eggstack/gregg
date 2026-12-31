# Plan 194: cycle 7 repository bug audit corrective pass

Status: in progress; see the closure record at the end.

Depends on: baseline `903b1cb` (merged cycle-6 tree including the Plan 193
tray/GUI forward-port from `ff06231`); independent of Plan 091 and of Plan
193's open native-acceptance line. This is the seventh cycle of the
operator-requested repeated "interrogate the repo for bugs, write findings,
plan, implement, verify, commit" loop.

## Objective

Fix all 16 confirmed cycle-7 audit findings recorded in the deleted
`bugs.md`. The findings cover the optional Slint GUI's cron-record layout and
duration projection, host replacement transactionality, no-snapshot sizing and
stale rendering, local selection/EggPool/About redraws, and documentation
claims; the `gregg` client-daemon executable-probe drain deadline, Windows
shutdown-frame contract, and Unix backpressured shutdown-frame ordering; the
GUI native exercise's Windows argument quoting, `sni-host` Tokio blocking and
child cleanup, and stale native documentation; the GUI check-script/CI
parity and shellcheck coverage; and the Windows bootstrap installer's
`greggd` service restart on replacement failure. Preserve the existing
workspace/MSRV separation (root MSRV 1.89, GUI workspace Rust >= 1.92),
protocol wire schema, bounded-channel discipline, and nonblocking daemon
shutdown behavior. Do not widen scope into unrelated refactors.

## Scope decisions

### GUI rendering, projection, state, and docs

1. F1 zero-height cron records: replace the unconditional
   `min-height: 0px; max-height: 0px` records `Rectangle` in
   `apps/gregg-gui/src/ui/main.slint` with an in-layout, content-sized
   conditional container (a `HorizontalLayout` with horizontal padding and a
   wrapping `Text`) so the retained records contribute to the detail
   `ScrollView` extent and can be scrolled into view; hide it when empty.
   Add a source assertion in the GUI tests that the records block is no longer
   height-clamped and uses the layout container.

2. F2 fabricated duration: in `apps/gregg-gui/src/model.rs`,
   `record_lines` maps `run.duration_ms` through `MISSING` (`—`) when
   `None` instead of `unwrap_or(0)`, matching the TUI. Add a test with a
   non-child outcome and `duration_ms: None` asserting the `—` marker.

3. F3 host replace transaction: refactor the add/remove validation and
   mutation logic in `crates/gregg/src/cli.rs` into reusable helpers and add a
   `pub fn replace_host(store, from, to, name)` that performs the add and the
   remove inside one `ConfigStore::mutate_with_result` transaction. Update
   `apps/gregg-gui/src/hosts.rs` `HostMutation::Replace` to call it so a
   duplicate/invalid target or any write failure leaves the configuration
   unchanged and the daemon reload is only skipped on a true refusal. Keep
   existing add/remove CLI behavior/semantics and tests; add focused
   replace-success and refusal/byte-identity coverage.

4. F4 no-snapshot sizing and stale rendering: change
   `apps/gregg-gui/src/main.rs` `content_from_state`/`content_for` to
   compute `placement::Content` from UI state (view mode/form, status,
   message, warning, about, zero host/eggpool rows when there is no snapshot)
   rather than returning `Content::default()`. When `render_panel` has no
   snapshot, clear/push empty hosts/detail/jobs/records/eggpool/selected
   properties, set the connection status text, update `pane-box-height`, and
   resize the panel so a reattach cannot leave the previous daemon's fleet on
   screen. Add host-testable coverage of the no-snapshot content calculation
   and clearing behavior where the GUI test harness permits.

5. F7 local redraws: give the host-selection, job-selection, EggPool-toggle,
   and About callbacks a panel weak reference and immediately re-render/resize
   after their local `UiState` changes (including the About attribution
   height), rather than waiting for a daemon round-trip. Ensure `push_view`
   plus `render_panel` keep view-mode and data properties coherent when the
   daemon is disconnected. Add/adjust source-level or pure-helper tests.

6. F5/F6 GUI documentation: correct `apps/gregg-gui/README.md` to state that
   the EggPool intent is published when the panel opens (not when the bridge
   attaches), that the plane appears once the daemon publishes EggPool data,
   and that hidden panels release display intents; change the host-management
   section to name `gregg::cli::add_host`/`remove_host` (or the new replace
   helper) instead of `gregg::cli::dispatch`. Clarify
   `apps/gregg-gui/EVIDENCE.md` that the evidence harness set the bridge's
   EggPool window to week while production defaults to hour, preserving the
   recorded measurements without claiming current production requests week.
   Keep the code comments consistent with the documented timing.

### gregg client-daemon probe and shutdown

7. F8 bounded executable probe: in `crates/gregg/src/clientd/launch.rs`,
   collect stdout from the drain thread through a channel and wait only until
   the probe's shared deadline; return `EnsureError::Executable` when the
   answer does not arrive within the deadline instead of joining
   unboundedly. On the `try_wait` error path kill and reap the child. Add a
   Unix regression with a wrapper that backgrounds a descendant holding
   stdout and prove the call returns within the timeout instead of waiting for
   the descendant.

8. F9 shutdown-frame contract: retain the non-hanging Windows clean close in
   `crates/gregg/src/clientd/daemon.rs`, but make the architecture contract
   (`architecture/gregg-client.md`), helper doc comment, and tests truthful:
   Unix delivers ordered queued acknowledgements then `ShuttingDown`; Windows
   synchronous byte-mode pipe writes cannot be bounded, so the session is
   closed cleanly rather than risking a stopped-daemon hang. Update the
   cross-platform test/comment expectations so Unix asserts the typed frame
   and Windows documents/asserts the clean-close behavior. Record the
   platform limitation in the affected docs/CHANGELOG if behavior-facing.

9. F10 ordered Unix shutdown under backpressure: extend
   `crates/gregg/src/clientd/ipc.rs` with a shutdown queue method that
   appends all queued acknowledgement frames followed by
   `FrontendFrame::ShuttingDown` as one ordered byte buffer behind the
   in-flight frame tail (replacing any unsent snapshot, never overwriting one
   ordered frame with another), then make `finish_frontend_shutdown` drain it
   through a bounded nonblocking flush loop before returning on Unix. Keep
   Windows's no-write close from F9. Add a Unix-focused test proving ordered
   acknowledgement(s)+shutdown delivery behind an in-flight frame/backpressure
   and bounded completion.

### GUI native helpers, CI, and installer

10. F11 Windows tray quoting: add one PowerShell quoting helper in
    `apps/gregg-gui/native/windows-tray.ps1` and use it for every
    `Start-Process -ArgumentList` launch site so paths with spaces are passed
    as single arguments. Make the exercise's temp work directory include a
    space so the Windows CI run exercises the quoting, and add a static
    assertion/parse check where repository tests permit (without requiring
    `pwsh` locally).

11. F12 nonblocking sni-host waits: add the Tokio `sync` feature to
    `apps/gregg-gui/native/sni-host/Cargo.toml`, convert its output channel
    to `tokio::sync::mpsc`, and turn `wait_for_tray_line`/
    `wait_for_placement` into async functions using bounded async
    receive/timeout so a Tokio worker is never blocked while zbus must answer
    the GUI's tray probe. Keep the helper's timeouts/messages/exit semantics
    intact; run `cargo check` on the helper if its workspace is available.

12. F13 sni-host child cleanup: make `run_with_host` and `run_no_host` run
    their post-spawn bodies under a cleanup block (matching
    `run_watcher_lifecycle`) so every error/timeout/assertion path kills and
    waits the spawned GUI before returning.

13. F14 native/tray docs: update `apps/gregg-gui/native/README.md` and
    `apps/gregg-gui/README.md` to describe the three Linux passes
    (`with-host`, `no-host`, `watcher-lifecycle`), the counts-only tooltip
    that must not name a host, the `Quit Gregg`-only native context menu, and
    the pulldown `About` button (removing the nonexistent tray `About Gregg`
    item). Correct `apps/gregg-gui/EVIDENCE.md` to state that the exercise
    asserts the menu label rather than merely recording labels.

14. F15 GUI check/CI parity and shellcheck: make the `.github/workflows/ci.yml`
    `gui` job invoke `scripts/check-gui.sh` for its Rust checks (with
    `shell: bash`) before the platform-native tray exercises, make
    `scripts/check-gui.sh` apply the same `-D warnings` `RUSTFLAGS` default
    as CI, and add `apps/gregg-gui/native/*.sh` to the blocking
    `shellcheck` command. Update the script header to describe the actual CI
    relationship.

15. F16 installer service rollback: in `packaging/install.ps1`
    `Install-VerifiedCandidate`, track the running service state and, on any
    failure after stopping `greggd` (copy, version check, `sc.exe`
    registration, start/wait), attempt to restart `greggd` with a bounded
    wait and a warning/retry command if that fails, while preserving the
    client-daemon restore behavior. Extend the Windows static smoke checks in
    `scripts/smoke-windows.ps1` (or an existing script test) to assert the
    service rollback branch is present.

## Verification plan

Run the full repository gates on the finished tree:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-targets --all-features`
- `cargo doc -p greggd --no-deps --all-features`
- `./scripts/check-local.sh`
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh packaging/install-linux.sh packaging/install-macos.sh`
- `bash scripts/tests/test-install-rerun.sh`
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py scripts/tests/test_sustained_runner.py`
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'`

Also attempt the GUI workspace checks (`./scripts/check-gui.sh`) and the
`sni-host` workspace check if their toolchain/dependencies are available
locally; record truthfully if network/cached dependencies prevent them.
Verify the shell tests still pass and note the standard local limits (Linux
`aarch64` host; Windows/macOS/FreeBSD cfg-gated code and PowerShell/GUI
builds are source-verified where unavailable; no `shellcheck`, `pytest`,
`pwsh`, or systemd bus locally). Update affected READMEs, docs, skills,
`AGENTS.md` if contract text changes, and `CHANGELOG.md` in the same pass;
then remove `bugs.md` (already removed after this plan was registered),
commit the implementation, verify the committed tree if needed, append the
closure record with implementation SHA and gate evidence, and update this
plan and `plans/README.md` status/row/paragraph.

## Acceptance criteria

- All 16 findings are fixed with focused regressions where host-testable and
  clear source/contract corrections where native-only.
- No new warnings under the workspace Clippy gate; no workspace MSRV change;
  GUI workspace remains excluded with its own Rust >=1.92 floor/lockfile.
- The merged Plan 192 invariants and Plan 193 tray behavior remain intact.
- Closure evidence is recorded truthfully, including any local verification
  limits and unrun native paths.
