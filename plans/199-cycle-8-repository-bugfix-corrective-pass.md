# Plan 199: cycle 8 repository bug audit corrective pass

Status: in progress (see closure record at the end).

Depends on: baseline `de3a28c` (main, after merging remote Plans 194/195/197).
This is the eighth cycle of the operator-requested repeated "interrogate the
repo for bugs, write findings, plan, implement, verify, commit" loop.

## Objective

Fix all 14 confirmed cycle-8 audit findings recorded in the deleted `bugs.md`.
The findings cover the optional Slint GUI's selected-id commit, cron display
intent release, AddHost form copy, focus ownership for form buttons and hidden
links; the `gregg` client-daemon startup validation ordering, outbound frame
ordering, and status exit-code/installer fail-closed contract; `greggd`
relative `--config` resolution; the release preflight/asset scripts; and stale
EggServe, CI, development, and macOS fixture documentation. Preserve the
workspace/MSRV separation (root MSRV 1.89, GUI workspace Rust >= 1.92),
protocol wire schema, bounded-channel discipline, and nonblocking shutdown.

## Corrective tasks

### GUI (B1-B5)

1. **B1 selected-id commit:** in `apps/gregg-gui/src/main.rs` `render_panel`,
   after projecting the snapshot, commit `model.selected_id` into
   `state.selection.selected_id` only when the state's id is `None`; keep an
   existing stale `Some(id)` so a temporarily absent host regains selection
   when it returns. Add a helper or direct test proving `None` adopts the first
   host and `Some(stale)` is preserved, plus extend the rendered-panel test to
   start unselected and observe the committed id.

2. **B2 cron intent release:** add a centralized
   `release_cron_intent(state, bridge)` helper in `apps/gregg-gui/src/main.rs`
   (`state.selection.cron_job = None; bridge.set_cron_intent(None)`) and use it
   from `on_host_selected`, `on_view_toggled` Fleet, `on_add_host_requested`,
   successful `on_edit_host_requested`, `on_form_cancelled`, and successful
   `apply_mutation` (cover direct Remove). Keep `dismiss_state`/
   `release_panel_intents` behavior. Add tests for the helper and for a
   successful mutation clearing both the selection job and desired cron intent.

3. **B3 AddHost note spacing:** fix the literal run of spaces in
   `form_view`'s AddHost note to a single space; add a `form_view` test that
   asserts the note contains `"validated before it is written"` and no run of
   multiple spaces.

4. **B4 form button focus:** name the EditHost Cancel/Apply buttons
   (`edit-cancel-button`, `edit-apply-button`) beside the existing AddHost
   button names, include all four `has-focus` terms in `holds-focus`, update
   the Slint comment and `apps/gregg-gui/README.md` focus section, and extend
   source assertions in `the_pulldown_is_dismissed_when_it_loses_the_keyboard_focus`.
   In the software-renderer test, first enter AddHost mode with an enabled Apply
   button and tab through fields/Cancel/Apply while asserting `holds_focus`
   stays true and `on_focus_left` gains no losses.

5. **B5 hidden Link stale focus:** change `Link`'s `link-focus` in
   `apps/gregg-gui/src/ui/main.slint` to stay `enabled: true` so Slint always
   delivers `FocusOut`, while binding `focus-on-tab-navigation: root.enabled &&
   root.visible`, `focus-on-click: root.enabled && root.visible`, and gating
   `key-pressed` activation on `root.enabled`. Remove all temporary debug
   properties/prints. In the software-renderer test, focus the `Add host` link
   by keyboard, switch the mode so it hides, take focus back on the key handler,
   and dispatch `WindowEvent::WindowActiveChanged(false)`; assert
   `holds-focus` becomes false (and `on_focus_left` fires). This discriminates
   the stuck `has-focus` regression. Update GUI README focus explanation.

### Client daemon and startup (B6-B7, B9)

6. **B6 startup validation:** add an upfront target-path validation helper and
   `StartupError` variant in `crates/gregg/src/clientd/startup.rs`. Reject
   non-UTF-8 executable/config paths for every method, and XML-1.0-invalid
   characters (tab/LF/CR, U+0020-U+D7FF, U+E000-U+FFFD, U+10000-U+10FFFF) in
   both paths for launchd. Call it at the top of `install_with` and
   `install_cron_with` before any artifact read/write. Add tests with a
   non-UTF-8 path (Unix) and an XML-invalid control path asserting an error
   naming the reason and zero writes/artifact absence.

7. **B7 ordered pending outbound queue:** replace `Connection.queued:
   Option<Vec<u8>>` in `crates/gregg/src/clientd/ipc.rs` with an ordered
   pending frame queue carrying a state/control distinction:
   - `write_frame` appends a control frame (preserves acks, Hello, errors);
   - `write_encoded` coalesces/replaces the newest queued state frame (at the
     back, preserving preceding control order) or appends a state frame;
   - `queue_shutdown` removes all queued state frames, preserves queued control
     frames in order, then appends the passed acks and `ShuttingDown` as
     control frames;
   - `flush_outbound` pops one pending frame at a time when `inflight` is
     empty; `outbound_clear` requires both empty.
   Update struct/method docs and `architecture/gregg-client.md` wording if
   needed. Keep existing backpressure coalescing and shutdown tests; add
   regression tests proving a queued ack survives a subsequent snapshot write
   and survives `queue_shutdown` ahead of later acks and `ShuttingDown`.

8. **B9 status exit codes and fail-closed installers:**
   - In `crates/gregg/src/cli.rs`, add an explicit typed absence error (mapped
     by `main.rs` to `ExitCode::NotFound = 4`) and an explicit typed uncertain
     error (new `ExitCode::DaemonStatusUncertain = 6`), and make
     `DaemonCommand::Status` map `running: false` to absence, `daemon::status`
     errors (and a status-runtime build failure) to uncertainty, and running to
     success. Update `ExitCode` docs.
   - In `packaging/install.sh`, make `capture_user_local_clientd` capture the
     status exit code: 0 = running, 4 or legacy 3 = definite absence, any other
     nonzero = fail closed with a clear message before any binary mutation
     (propagate failure through `install_program`).
   - In `packaging/install.ps1`, apply the same classification in the pre-copy
     status probe (throw before Copy-Item on uncertainty) and in
     `Transition-UserLocalClientd` (0 running, 4/legacy 3 absent, other nonzero
     throws after copy with retry guidance).
   - Update `scripts/tests/test-install-rerun.sh`: fake `gregg daemon status`
     exits 4 when absent; add an uncertain-status case (exit 6) that aborts
     without replacing the binary, and keep the running/stopped transition
     assertions.
   - Update `docs/client.md`, `crates/gregg/README.md`, `README.md`,
     `architecture/gregg-client.md`, `architecture/scripts-and-packaging.md`,
     and `.opencode/skills/gregg-client/SKILL.md` with the exit-code contract
     and fail-closed installer behavior.

### greggd relative config (B8)

9. **B8 absolute resolved config path:** in `crates/greggd/src/cli.rs`
   `resolve_config_path`, absolutize a relative resolved path with
   `std::path::absolute(&path).unwrap_or(path)` (mirroring the client), keeping
   the default path behavior; add tests that an explicit relative path becomes
   absolute and ends with that relative suffix, while absolute paths and the
   default are unchanged. Confirm startup artifacts inherit the resolved path.

### Scripts, CI, and documentation (B10-B14)

10. **B10 EggServe versions:** update `architecture/workspace.md`,
    `architecture/greggd-daemon.md`, and
    `.opencode/skills/greggd-daemon/SKILL.md` to EggServe 0.5 /
    `eggserve-server 0.5.4` / `eggserve-primitives 0.2.6`, matching
    `crates/greggd/Cargo.toml`; leave historical plans/changelog untouched.

11. **B11 preflight no-match pipeline:** add `|| true` (or equivalent
    guarded capture) to both dependency-version pipelines in
    `scripts/release-preflight.sh`, preserving the existing missing-line
    diagnostic. Verify the missing-dependency branch with a temporary manifest
    or shell check without mutating the repository.

12. **B12 checksum filename validation:** update
    `scripts/release-check-assets.sh` to validate the full single
    `<64 lowercase hex>  <asset>` line against the expected asset name
    (escaping regex metacharacters, rejecting wrong names/multiple lines/extra
    content). Verify manually with a temporary dist directory covering valid,
    wrong-name, and malformed checksum files.

13. **B13 accurate CI/development docs:** update
    `architecture/scripts-and-packaging.md` CI section and
    `docs/development.md` shellcheck command to include
    `apps/gregg-gui/native/*.sh`, the GUI matrix job
    (`scripts/check-gui.sh` + native Linux/Windows tray exercises), and full
    workspace Clippy on Linux/Windows while accurately leaving docs to
    preflight. Do not change workflow files.

14. **B14 macOS swap fixture docs:** correct the
    `MacosSnapshotV2Builder` doc comment in
    `crates/gregg-protocol/src/test_support.rs` and the
    `.opencode/skills/protocol-wire/SKILL.md` row to describe the builder as a
    test-only swap-absent edge while native macOS and `macos-v2.json` report
    `swap: true` from `vm.swapusage`.

## Documentation and release-note pass

Update in the same pass: `CHANGELOG.md` (cycle-8 entry under Unreleased),
affected READMEs (`apps/gregg-gui/README.md`, `crates/gregg/README.md`,
`README.md`), architecture deep dives (`architecture/gregg-client.md`,
`architecture/scripts-and-packaging.md`, `architecture/workspace.md`,
`architecture/greggd-daemon.md`), skills (`.opencode/skills/gregg-client/SKILL.md`,
`.opencode/skills/greggd-daemon/SKILL.md`,
`.opencode/skills/protocol-wire/SKILL.md`), and `plans/README.md` registration.
Add the Plan 199 closure addendum with implementation SHA and verification
evidence (append, never rewrite history).

## Verification

Run every repository gate on the final tree:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-targets --all-features`
- `cargo doc -p greggd --no-deps --all-features`
- `./scripts/check-local.sh`
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh packaging/install-linux.sh packaging/install-macos.sh scripts/check-gui.sh apps/gregg-gui/native/linux-tray.sh`
- `bash scripts/tests/test-install-rerun.sh`
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py scripts/tests/test_sustained_runner.py`
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'`
- `cargo fmt --manifest-path apps/gregg-gui/Cargo.toml -- --check`
- `cargo fmt --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml -- --check`
- `cargo clippy --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml --all-targets -- -D warnings`
- `cargo test --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml`
- `PATH="/tmp/gregg-pkgshim/bin:$PATH" ./scripts/check-gui.sh` (local pkg-config shim documented in prior closure)
- manual temp-directory checks for `scripts/release-check-assets.sh` valid/wrong-name/malformed cases and `scripts/release-preflight.sh` missing-dependency diagnostic.

`bugs.md` is deleted before commit. Commit and push after all gates pass;
record native CI/Windows/macOS limits truthfully in the closure.
