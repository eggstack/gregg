# Plan 201: cycle 10 repository bug audit corrective pass

Status: in progress.

Depends on: baseline `add7fd6` (main, Plan 200 closure).
This is the tenth cycle of the repeated "interrogate the repo for bugs, write
findings, plan, implement, verify, commit" loop.

## Objective

Fix all 10 confirmed cycle-10 audit findings recorded in the deleted `bugs.md`. The findings cover Windows release checksum newlines,
PowerShell 5.1 compatibility in the Windows bootstrap installer, GUI bridge
desired-state revision tracking, Administrator-scope client-daemon transition,
Linux tunnel/virtual aggregate exclusion, the unapplied macOS IOKit iterator
release fix, Linux non-UTF-8 interface record handling, Windows
`CommandLineToArgvW` backslash-before-quote escaping, systemd symlinked-default
config hardening, and scheduler output-tail exact-capacity truncation. Preserve
the root MSRV 1.89, the separate GUI workspace, protocol wire schema, bounded
channel discipline, and fail-closed update behavior.

## Corrective tasks

### Release workflow and Windows installer (1, 2, 4)

1. **Windows release checksum single LF:** in
   `.github/workflows/release-binaries.yml`, replace the Windows
   `Set-Content` checksum writes with `[System.IO.File]::WriteAllText` using
   explicit ASCII and a trailing LF (`\n`), matching
   `scripts/release-check-assets.sh` and `shasum -a 256` output. Document the
   single-LF requirement in the release-process skill and packaging docs.

2. **PowerShell 5.1-compatible installer labels and parse gate:** in
   `packaging/install.ps1`, replace all PowerShell 7 ternaries
   (`$($Target ? $Target : 'unknown')`, `$($Tag ? $Tag : 'latest')`) with
   precomputed labels using PS5-compatible `if`/`else`, and interpolate those
   labels in every message. Add a `shell: powershell` parse step for
   `packaging/install.ps1` to the existing Windows job in
   `.github/workflows/ci.yml` (Windows PowerShell 5.1 is the documented
   user shell; the existing `pwsh` parse gate cannot catch PS7-only syntax).

3. **Administrator-scope client-daemon transition:** in
   `packaging/install.ps1`, stop the positively identified daemon from the
   destination image before copying for an Administrator `gregg` replacement
   too (remove the per-scope `-not $IsAdmin` copy guard), and restart it after
   replacement in `Transition-UserLocalClientd` (remove the early
   `if ($IsAdmin) { return }`); keep the Administrator startup-registration
   skip in `Register-UserLocalClientdStartup`. Update
   `architecture/scripts-and-packaging.md`, `docs/installation.md`,
   `docs/client.md`, `packaging/README.md`, the release-process skill, and
   the structural assertions in `scripts/smoke-windows.ps1` so they require
   the transition for every gregg replacement and still require no
   Administrator startup entry.

### GUI bridge preferred-state tracking (3)

4. **Bridge revision tracking:** in `apps/gregg-gui/src/bridge.rs`, replace
   the shared boolean `reload` and crate-private `eggpool_dirty`/`cron_dirty`
   fields in `DesiredState` with monotonic revision fields (`reload_revision`,
   `eggpool_revision`, `cron_revision`) incremented inside `send_modify`
   alongside the desired value. Track delivered revisions in the bridge worker:
   EggPool and cron revisions reset on every new attachment so the new daemon
   receives the full desired state; the reload revision persists across
   attachments so a delivered reload is not replayed on reconnect. A rejected
   write leaves its delivered revision unchanged and retries on the next frame
   or desired-state change. Update bridge and `main.rs` tests to assert
   revisions and no duplicate sends, including reconnect republish vs reload
   not replayed.

### Linux host collector (5, 7)

5. **Linux tunnel/virtual exclusion:** in
   `crates/gregg-host/src/linux/source.rs`, read
   `/sys/class/net/<if>/type` and add a closed-set
   `is_aggregate_member_type(u32)` exclusion for known tunnel/pseudo ARPHRD
   types (`PPP` 512, `TUNNEL` 768, `TUNNEL6` 769, `LOOPBACK` 772,
   `SIT` 776, `IPGRE` 778, `IP6GRE` 823, `VOID` 0xFFFF, `NONE`
   0xFFFE). Missing/unrecognised types stay aggregate members; combine with
   the existing flags/loopback/master conditions. Add fixtures for each
   excluded type plus an unrecognised type and update
   `architecture/collectors.md` to describe Linux type-based exclusion.

6. **Per-record non-UTF-8 network parsing:** in
   `crates/gregg-host/src/linux/source.rs`, read `/proc/net/dev` through
   `read_bytes`, split raw lines, skip header lines, and decode each record
   individually so one invalid-UTF-8 record is skipped while valid interfaces
   survive. Add a raw-byte fixture test with one invalid and two valid records;
   keep the collector's per-record behavior in `linux/mod.rs`.

### macOS host and Windows update quoting (6, 8)

7. **macOS IOKit iterator release:** in
   `crates/gregg-host/src/macos/ffi.rs`, release the
   `IOServiceGetMatchingServices` iterator on every early return after it is
   obtained (statistics/read/write `cf_string` failures), alongside the
   existing CFString releases; verify source-only on Linux and rely on macOS CI
   for native compilation. Append a factual post-closure correction to
   `plans/200-cycle-9-repository-bugfix-corrective-pass.md` (never rewriting
   its original closure text) stating item 12 was not in `65f5973` and is
   applied by Plan 201.

8. **Windows command-line quoting:** in `crates/gregg-update/src/stage.rs`,
   change the embedded-quote arm of `windows_shell_quote` to emit
   `2 * backslashes + 1` (saturating) backslashes, matching
   `CommandLineToArgvW`, and add a regression test for a path with a
   backslash immediately before an embedded quote.

### Systemd and scheduler (9, 10)

9. **Systemd symlinked config hardening:** in
   `crates/greggd/src/startup/systemd.rs`, remove the config-path string gate
   and always resolve the write directory; compare the resolved directory to
   `standard_systemd_config_dir()` so a symlinked default config gets custom
   `ReadWritePaths`/`PrivateTmp`/`ProtectHome` hardening while a normal
   non-symlink default stays byte-identical to
   `packaging/systemd/greggd.service`. Extend `systemd_config_write_dir` to
   canonicalize an existing parent directory when the config file does not yet
   exist. Add a `#[cfg(unix)]` temp-directory symlink test using a helper that
   accepts the standard directory; update `architecture/greggd-daemon.md`,
   `docs/daemon.md`, and the gregg-client/greggd-daemon skills.

10. **Scheduler exact-capacity truncation:** in
    `crates/greggd/src/scheduler/observation.rs`, change the fast-path
    comparison in `OutputTail::push` from `>=` to `>` so a fresh buffer
    receiving exactly `MAX_SCHEDULER_OUTPUT_BYTES` is not marked truncated
    while overflow/eviction still marks it. Add a direct module test covering
    an exact-capacity one-shot push, an exact-capacity two-half push, and one
    additional byte marking truncation. Update any architecture/skill wording
    that describes scheduler output truncation if needed.

## Documentation and release-note pass

Update in the same pass: `CHANGELOG.md` (cycle-10 entry under Unreleased),
affected READMEs (`README.md`, `packaging/README.md`,
`apps/gregg-gui/README.md` if applicable), guides (`docs/installation.md`,
`docs/client.md`, `docs/daemon.md`), architecture deep dives
(`architecture/collectors.md`, `architecture/gregg-client.md`,
`architecture/gregg-update.md`, `architecture/greggd-daemon.md`,
`architecture/scripts-and-packaging.md`), skills
(`.opencode/skills/release-process/SKILL.md`,
`.opencode/skills/platform-collectors/SKILL.md`,
`.opencode/skills/gregg-client/SKILL.md`,
`.opencode/skills/greggd-daemon/SKILL.md`, and any other skill whose
contract changed), and `plans/README.md` (Plan 201 in progress during the
implementation commit). Do not rewrite prior plan history except the appended
Plan 200 correction.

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

Also run focused checks for the fixes: the `gregg-host` Linux network source
tests, `gregg-update` stage tests, `greggd` scheduler observation and systemd
tests, GUI bridge/main tests, and a local LF/CRLF checksum validation check.
`bugs.md` is deleted before commit. Commit and push after all gates pass;
record native CI/Windows/macOS limits truthfully in the closure. Increase the
gate count from cycle 9 as appropriate: `cargo test` should include the new
tests and `sni-host` still has its one test.
