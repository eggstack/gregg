# Plan 207: cycle 15 repository bug audit corrective pass

Status: in progress.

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
