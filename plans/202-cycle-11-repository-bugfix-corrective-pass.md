# Plan 202: cycle 11 repository bug audit corrective pass

Status: in progress.

Depends on: baseline `6fde4a1` (main, Plan 201 closure).
This is the eleventh cycle of the repeated "interrogate the repo for bugs, write
findings, plan, implement, verify, commit" loop.

## Objective

Fix all three confirmed cycle-11 audit findings recorded in the deleted
`bugs.md`: the GUI's 40-character display-truncated cron job name used as the
selection/history identity, the `greggd` scheduler's skipped future load-retry
deadline while another job holds the single child slot, and the stale
`gregg-host` README claim that shared drive normalization trims names before
deduplication. Preserve the root MSRV 1.89, the separate GUI workspace, the
protocol wire schema, bounded-channel discipline, and fail-closed update
behavior.

## Corrective tasks

### GUI scheduler job identity (1)

1. **Exact cron job identity in the GUI:** in
   `apps/gregg-gui/src/model.rs`, add an exact remote job-name identity field
   (for example `id`) to `CronJobRow` alongside the bounded display `name`;
   populate it from the full `job.name` before `truncate(name, MAX_NAME_CHARS)`
   and keep `cron_view`'s retained-record lookup keyed by the exact selected
   name. In `apps/gregg-gui/src/ui/main.slint`, add the identity field to
   `JobRow` and pass it (not the display label) through `job-selected`. In
   `apps/gregg-gui/src/main.rs`, store the exact name in
   `Selection::cron_job`, send it in `CronDesired.job`, and compare the
   selection against `job.id` when computing `JobRow.selected`. Add GUI tests
   proving a job name longer than 40 characters retains its records, the
   display label is bounded while the identity stays exact, and two jobs
   sharing the first 39 characters have distinct identities and selection.

### Scheduler retry wake deadline (2)

2. **Honor future load retries while the child slot is busy:** in
   `crates/greggd/src/scheduler.rs`, remove the `slot_available &&` guard from
   `next_deadline` so a pending load-gated future `retry_at` is always a wake
   deadline, while retaining the `pending.retry_at > now` guard against an
   elapsed-retry spin. Remove the now-unused `slot_available` parameter and
   update every call site and unit test. Add a deterministic test with a busy
   slot asserting: a future retry deadline is returned; ticking at that
   deadline with a still-blocking gate advances the retry; and ticking with a
   recovered gate publishes `waiting_for_slot` with the allowing reading and
   no `next_retry_unix_ms`, without spinning.

### Host drive-name documentation (3)

3. **Exact drive-name deduplication wording:** update
   `crates/gregg-host/README.md` so shared normalization is described as
   deduplicating exact drive names (names are never trimmed), matching
   `crates/gregg-host/src/drives.rs`, the v2 validator, and the renderer's
   exact disk-I/O association. No runtime code change is required; the
   existing `normalization_keeps_exact_distinct_names` test already locks the
   behavior.

## Documentation and release-note pass

Update in the same pass: `CHANGELOG.md` (cycle-11 entry under Unreleased),
`plans/README.md` (Plan 202 in progress during the implementation commit),
`apps/gregg-gui/README.md` and `architecture/gregg-client.md` (cron selection
uses the exact remote job name; truncation is display-only),
`architecture/greggd-daemon.md` and `.opencode/skills/greggd-daemon/SKILL.md`
(future load-retry deadlines remain wake deadlines while the child slot is
busy), `AGENTS.md` for the scheduler wake/no-stale-retry invariant,
`.opencode/skills/gregg-client/SKILL.md` for the GUI exact-name selection, and
`crates/gregg-host/README.md` for exact drive-name deduplication. Do not
rewrite prior plan history.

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

Also run focused checks for the fixes: the GUI model cron tests (long names
and same-prefix collision), `greggd` scheduler deadline/retry tests, and the
existing `gregg-host` drives normalization test. `bugs.md` is deleted before
commit. Commit and push after all gates pass; record native CI/Windows/macOS
limits truthfully in the closure and close this plan in the follow-up closure
commit.