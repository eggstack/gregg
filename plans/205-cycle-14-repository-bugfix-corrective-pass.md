# Plan 205: cycle 14 repository bug audit corrective pass

Status: in progress.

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
