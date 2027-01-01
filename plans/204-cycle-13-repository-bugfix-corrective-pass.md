# Plan 204: cycle 13 repository bug audit corrective pass

Status: in progress.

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
