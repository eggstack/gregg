# Plan 190: cycle 4 repository bug audit corrective pass

Status: complete at implementation `fc8d59f`; see the closure record at the end.

Depends on: baseline `05740a6`; independent of Plan 091 and the completed
155-189 line. This is the fourth cycle of the operator-requested repeated
"interrogate the repo for bugs, write findings, plan, implement, verify, commit"
loop.

## Objective

Fix every confirmed behavioral or contract defect recorded in the cycle-4 audit
(`bugs.md`, deleted after this plan was written). The 29 findings cover the
scheduler's cron semantics, publication truthfulness, schedule bounds, and
history revision; protocol validation and drive association; IPv6 zone-ID HTTP
polling and `gregg add` URL parsing; client-daemon reload hot-apply for polling
settings and cron history depth, pane repair, and multi-method startup
inspection; systemd/launchd/cron startup artifact round-trips; and installer,
sustained-runner, and documentation drift. Preserve the existing architecture,
wire schema, bounded-channel discipline, and platform ownership contracts; do
not widen scope into unrelated refactors.

## Scope decisions

### Scheduler and protocol wire contract (`greggd`, `gregg-protocol`)

1. S1 stepped wildcard DOM/DOW (`schedule.rs::date_matches`): implement Vixie
day semantics — when either day field is a wildcard field (including `*/n`),
require both the month-day and week-day masks; otherwise OR them. Keep
`month_day_wildcard`/`week_day_wildcard` from `parse_field` as the wildcard
predicate. Add tests for `0 0 */2 * *`, `0 0 */2 * 1`, `0 0 * * 1`, and
`0 0 1 * 1`; keep the existing `*/1` and unsatisfiable `31 2 */1` tests green.

2. S2 schedule escaped length (`crates/greggd/src/config.rs
ScheduledJobConfig::validate`): in addition to raw `MAX_SCHEDULE_BYTES`, reject
a schedule whose `gregg_protocol::json_escaped_len` sum exceeds the protocol
schedule bound, so a valid daemon summary body is closed below
`MAX_SCHEDULER_SUMMARY_BODY_BYTES`. Add a config-validation test using a
whitespace/VT-padded valid expression and a qualification/daemon test that
serializes 64 maximum-shaped valid jobs with escaped-maximum names/schedules and
asserts the body fits the client cap. Update the schedule-bound docs.

3. S3 load-gate refresh and publication (`scheduler.rs`, `observation.rs`):
   - Replace `defer_blocked_before` with a refresh pass over every pending
     occurrence on every `tick`, after due/expiry handling and before the
     `!slot_available` early return. For each load-gated pending, evaluate the
     current `load_gate`, always store the latest `last_gate` reading, and,
     only when the current gate blocks and `retry_at <= now`, log once
     (`waiting_logged`) and set `retry_at = now + retry_interval` and
     `retry_at_unix_ms = unix_now + retry_interval`. A future retry deadline is
     left untouched; an allowing gate does not clear it but the job is no
     longer load-delayed.
   - Select a winner only among pending occurrences with `retry_at <= now` and
     an allowing/absent gate. No ordering-based skip: every remaining pending
     already carries its refreshed gate and deadline.
   - Publish `load` context from `last_gate`, and derive load-delayed/state from
     the actual gate relation (`observed` missing, non-finite, or `> threshold`).
     `job_state` must map an allowing observed gate to `WaitingForSlot`, a
     missing observation to `LoadUnavailable`, and a strictly high observation to
     `LoadHigh`; `Running`/`Idle` retain context without becoming deferred.
     Emit `next_retry_unix_ms` only while load-delayed and ensure it is a real
     future countdown when published (refresh before every publish, including
     the child-completion path).
   - Update the pinned younger-candidate test to the corrected contract (B is
     refreshed and either waiting-for-slot with no retry after recovery or
     load-delayed with its future retry while still blocked), and add tests for
     slot-busy gate refresh, fresh blocked pending with no slot, gate recovery
     with a winning older job, and no past `next_retry` on child completion.
   - Update `architecture/greggd-daemon.md` load/publication wording.

4. S4 cron renderer relation (`crates/gregg/src/ui/cron.rs::load_gate_label`):
compute `>` vs `<=` from `observed` versus `threshold` for every state with an
observation (`LoadHigh`, `Running`, `Idle`, `WaitingForSlot`); keep unavailable
wording with no comparison for missing readings and the existing retry suffix.
Add an expired-idle rejecting-gate test and keep existing truthful cases
passing. Update architecture/UI wording where it claims a fixed relation.

5. S5 disabled history revision (`observation.rs::record_terminal`): when
`limit == 0`, assign the sequence but do not increment `history_revision`; no
record is retained. Rename/update the disabled-history test to assert revision
stays zero across runs; keep enabled-history revision behavior.

6. P5 scheduler validation (`gregg-protocol/src/validate_scheduler.rs`):
   - `LoadHigh` requires a present gate and a present finite `observed`
     strictly greater than `threshold`; report `InconsistentLoadDecision` on
     `.load.observed` otherwise. Keep retained context valid on
     `Idle`/`Running`/`WaitingForSlot`.
   - Add `ViolationKindScheduler::ConflictingChildStatus` when both `exit_code`
     and `signal` are present on a summary or record; update Display and docs.
   - Add `ViolationKindScheduler::RunningTimestampMismatch` unless
     `running_since_unix_ms` is present exactly when state is `Running`; update
     Display and docs.
   - Adjust fixtures/tests and add violation tests for each contradiction; keep
     `LoadUnavailable` requiring no observed reading.

7. P4 exact drive association (`gregg-protocol/src/validate_v2.rs` and
`crates/gregg/src/normalized.rs`): remove `trim()` from drive-name duplicate
keys and device-to-drive association in both the validator and client
normalization, matching the renderer's exact matching. Add protocol and client
tests for `"/"` vs `" /"` distinct drives and for an exact association that
previously missed.

8. P6 architecture doc (`architecture/protocol.md`): describe that
`aggregate_drives` skips invalid/overflowing individual drives and aggregates
the remaining valid drives, matching the pinned implementation/tests.

### Client polling and endpoint input (`gregg`)

9. P1 IPv6 zone-ID HTTP polling (`poller.rs`, `clientd/cron.rs`,
`crates/gregg/Cargo.toml`):
   - Add `advanced-routing` to the `eggfetch-core` features (an empty feature
     flag; no new dependency).
   - Add a shared request-target helper that normalizes the host, decodes the
     persisted `%25` separator to the actual zone (one strip of the URL-safe
     prefix), resolves `("addr%zone", port)` with `ToSocketAddrs`, and returns
     a zone-free logical URL (`http://[addr]:port/path`) plus resolved socket
     addresses. Apply `RequestBuilder::resolved_addresses` for zone targets in
     both metrics polling paths (`poll`/`poll_prepared` owned and borrowed) and
     cron client `get_json`. Map zone resolution failure to `PollOutcome::DnsFailure`
     for metrics and a transport failure for cron; keep non-zone paths
     unchanged and public URL helpers (`status_url`/`v2_status_url`/
     `scheduler_url`) emitting `%25`.
   - Tests: unit decode cases (`%25eth0`, `%2525thfloor`, bare zone), a
     Linux-gated live request to a `::1` listener using endpoint host `::1%1`
     (skip only if the host cannot bind IPv6 loopback), and a resolution-failure
     classification test. Update workspace/client docs, skill, `AGENTS.md`, and
     `CHANGELOG.md`; keep EggPool's documented zone limitation separate.

10. P2 zoned IPv6 `gregg add` URL (`endpoint.rs::parse_add_input`): when
`Url::parse` fails for an HTTP(S) URL whose authority contains a bracketed IPv6
host with `%`, parse a probe URL with the zone stripped from that bracket host
(preserving scheme, userinfo, port, path/query/fragment) and then reuse the
raw-authority host/canonicalization path. Scheme validation must report
`UnsupportedScheme` for zoned `https://` input. Add tests for `%25` and bare
zone HTTP URLs, explicit and default ports, and unsupported HTTPS zoned URL.

11. P3 portless bracketed IPv6 URL (`endpoint.rs::parse_add_input`): when the
parsed URL has no explicit port and the canonical authority host is bracketed
IPv6, construct the default-port non-explicit spec (via `parse_host_only` or
equivalent) so `cmd_add` reports `ExplicitPortRequired` rather than
`MalformedBrackets`. Keep `EndpointSpec::parse("[::1]")`'s pinned error
unchanged. Add URL cases with/without explicit ports and a `cmd_add` test.

### Client daemon reload, cache, pane, and startup (`gregg`)

12. T1 hot-apply polling settings (`scheduler.rs`, `clientd/daemon.rs`,
`poller.rs`, `eggpool.rs`, `clientd/cron.rs`):
   - Add a `PollSettings` value carrying `refresh_interval`, `request_timeout`,
     and `max_concurrent`; replace `SchedulerCommand::ReplaceEndpoints` with a
     reload command carrying endpoints plus settings (update all callers/tests).
   - `HttpClient` records its timeout and exposes `timeout()`/`with_timeout()`
     (preserving the test observer). On accepted reload, rebuild the metrics
     client if the timeout changed, replace the semaphore if concurrency
     changed, and recreate/reset the interval only when the interval changed
     (manual `Refresh` keeps the existing cadence; an immediate reload poll
     resets the new interval afterward). An empty endpoint list still applies
     settings.
   - `EggpoolClient` records its timeout; `EggpoolWorkerHandle` records the
     timeout it was spawned with; `sync_eggpool_worker` respawns when either the
     endpoint or the client timeout changed (and still returns early when both
     worker and wanted entry are absent). Replace the engine client on a reload
     timeout change.
   - `CronWorker` owns a shared `Arc<AtomicU64>` timeout handle (defaulting to
     its constructor timeout for test compatibility, with a way to share the
     daemon's handle) and rebuilds its `CronClient` when the handle changed at
     the top of `run` and before `observe`; the Hub holds the handle and
     `reload_config` stores the new timeout before notifying the cron worker.
   - Tests: scheduler reload applies endpoint/settings changes (observable
     cadence/timeout/concurrency or explicit settings assertions), EggPool
     worker respawns on timeout change but not on an unchanged reload, cron
     worker syncs its client timeout, and daemon reload delivers the new
     settings and updates the cron handle.

13. T2 cron reload depths (`cron.rs`, `state.rs`, `clientd/daemon.rs`): add
`CronCache::set_per_job` clamping to `1..=MAX_CACHE_HISTORY`, draining oldest
records from every job and recounting when shrinking, returning whether it
changed; in `FleetState::reconcile_systems` update `cron_display_history` from
`config.cron.display_history()` and call `cron.set_per_job(config.cron.cache_history())`.
Add cache truncation tests and a daemon reload test proving the published
display depth updates and retained records shrink.

14. T3 pane repair (`state.rs` adoption and `cycle_pane`): after updating
systems/eggpool, repair `active_pane` whenever the current pane has no content
(`Eggpool` with no eggpool → Systems; `Systems` with empty systems and an
eggpool → Eggpool; otherwise retain), preserving the first-document
EggPool-only placement and visible-change reporting. Simplify `cycle_pane` so
Systems→Eggpool works whenever EggPool exists (including empty systems) and
Eggpool→Systems requires nonempty systems; keep selection-highlight clearing.
Add state and UI render tests for removing `[eggpool]` while on the pane and
for reaching EggPool with an empty fleet.

15. T4 multi-method startup inspection (`clientd/startup.rs`, `cli.rs`,
`uninstall.rs`): add an OS-appropriate candidate method list and an
all-candidates inspection result; `inspect_all`/`uninstall_all` attempt every
candidate (systemd-user and cron on Linux/BSD, launchd on macOS, Startup folder
on Windows, cron fallback elsewhere), continuing across failures and returning
the first error after processing all. `gregg daemon startup status` reports each
relevant method/artifact/action; `remove` attempts all and prints per-method
outcomes, mutating only owned entries. Change `UninstallPlan.clientd_startup` to
a collection of inspections: render each non-absent entry, keep the existing
`client-daemon startup: not registered` wording when all are absent, preflight
all owned artifact parents, remove all planned owned artifacts with ownership
rechecked, and preserve foreign/unknown entries with truthful actions and
errors naming the artifact. Update docs and add drift tests where an owned cron
artifact is found from a systemd-available session and vice versa.

### Startup artifact round-trip and daemon uninstall (`greggd`)

16. O1 systemd quoting/tokenizing (`crates/greggd/src/startup/systemd.rs`):
implement reversible quoting: escape `%`→`%%`, `$`→`$$`, backslash, double
quote, and control characters via systemd C escapes, quote when whitespace or
shell-quote-sensitive characters require it, and keep the default config path
byte-identical to the packaged template. Implement a strict ExecStart tokenizer
supporting double/single quotes, C escapes from `systemd.syntax` (including
`\xNN`, octal, and unicode forms), rejecting unterminated quotes, unknown
escapes, and trailing garbage; preserve leading `-` stripping, empty value,
and `=`-containing token rejection. Parse structured `systemctl show` output
(`{ path=... ; argv[]=... ; }`) from `path=` and `argv[]=` fields, honoring
quoted/escaped values and spaces, without applying unit-file specifier decoding
to already-expanded show output. Use `paths_equivalent` for manager config
matching where applicable. Add round-trip tests for spaces, quotes, `\`, `%`,
`$`, `;`, control characters, quoted structured argv, unquoted show paths, and
malformed/unterminated inputs.

17. O2 launchd XML unescape (`crates/greggd/src/startup/launchd.rs`): decode
the five XML predefined entities plus decimal/hex numeric character references
while preserving unknown entities in `parse_program_arguments`; verify the
client launchagent parser's unescape behavior (it already decodes the five
named entities; extend numeric handling if needed for consistency). Add a
render→parse→ownership round-trip test covering `& < > " '` and numeric
entities.

18. O3 strict cron command grammar (`crates/greggd/src/startup/cron.rs`):
parse the schedule prefix (`@reboot` or exactly five whitespace-separated
fields with a required separator), decode the quoted executable word, require
whitespace, then either exact `croncheck` or exact `--config` + whitespace +
single-quoted config word + whitespace + exact `croncheck`, allowing only
trailing whitespace. Remove the blanket metacharacter substring rejection so
quoted `; | & $ \`` characters decode correctly; reject concatenated tokens,
extra args, unquoted metacharacters, and malformed words. Keep
`decode_shell_quoted_word` handling embedded `'\''`. Add round-trip tests for
all special characters in executable and config paths.

19. O4 config-aware multi-block cron ownership (`cron.rs`,
`crates/greggd/src/uninstall.rs`): introduce a shared managed-block scanner
(marker plus immediately following croncheck lines) and block-shape predicate:
exactly two parseable command lines with equivalent executable paths and
equivalent configs (via `paths_equivalent`). `cron_block_ownership_for_config`
classifies over all blocks: any owned block → Owned, else any malformed →
Unknown, else any fully parsed foreign → Foreign, no marker → Absent; merge and
`remove_managed_cron_block_for_config`/`block_is_owned_by` use the same shape
predicate and config equivalence. Preserve malformed marker+1 Unknown behavior
and existing single-block tests; add multi-block owned/foreign/unknown and
equivalent-config-spelling tests, and verify `cron_uninstall_changed_for_config`
works when another config's block is present.

20. O5 update doc (`architecture/gregg-update.md`): describe the actual
`update.rs` thin-adapter flow (`resolve_plan`, `preflight_exe_writable`,
`prepare_candidate`, `replace_current_exe`; no `run_simple_update`).

### Scripts, packaging, and documentation

21. X1 Linux installer arch check (`packaging/install-linux.sh`): detect GNU
`file` spellings (`x86-64`, `aarch64`, `ARM`, `80386`) without a nonzero
assignment under `set -e`; map host and file architectures consistently
(`x86_64`↔`x86-64`/`x86_64`, armv7l↔`ARM`, etc.), keep the fallback, and add or
extend a deterministic shell test for emitted ELF arch shapes. Run `bash -n`
and the installer/tests suites.

22. X2 daemon doc (`docs/daemon.md`): remove/correct the non-existent `greggd
startup status` command (and ensure nearby text distinguishes `gregg daemon
startup status`).

23. X3 PowerShell Cargo fallback quoting (`packaging/install.ps1`): quote the
`--root` value for `Start-Process -ArgumentList` so a temp path with spaces
stays one argument, matching the repo's quoting convention; static-check and
record that `pwsh` is unavailable locally.

24. X4 scheduled-job name docs (`docs/daemon.md`, `crates/greggd/README.md`):
state the actual 96-character and 128-UTF-8-byte limits (leaving the daemon
display-name wording in `architecture/greggd-daemon.md` accurate).

25. X5 sustained-runner sample minimum (`scripts/run-mixed-fleet-sustained.py`):
replace the impossible fixed minimum with one derived from the achievable
sampling schedule (or validate incompatible duration/interval arguments before
running), preserving the intent to catch a missing sampler; add tests for
10s/10s and other boundary combinations.

26. X6 sustained-runner tests (`scripts/tests/test_sustained_runner.py`): drive
`SummaryFieldValidationTests` through the production summary validator (the
file already imports the runner module), use the current required field names
(`configured_max_concurrent_polls`, `observed_max_concurrent_polls`,
`panic_or_join_failure`), and exercise concurrency/panic violations.

27. X7 collector docs (`architecture/collectors.md`): update the stale
`gregg-host` Linux test count to the actual 16.

28. X8 platform-collectors skill (`.opencode/skills/platform-collectors/SKILL.md`):
replace the `gethostname()` claim with the actual `/proc/sys/kernel/hostname`
read (fails closed when empty) and keep osrelease/os-release facts.

29. X9 installer headers (`packaging/install-linux.sh`, `packaging/install-macos.sh`):
state that the scripts install and print service-start instructions rather
than automatically enabling/bootstrapping the service.

### Documentation, change record, and closure

30. Update behavior-affected documentation in the same pass:
`architecture/greggd-daemon.md` (load/publication and scheduler bounds),
`architecture/protocol.md` (aggregate drives, validation kinds/semantics),
`architecture/gregg-client.md` (zone polling, reload hot-apply, cron/pane,
startup inspection), `architecture/gregg-update.md` (update adapter),
`architecture/workspace.md` and `AGENTS.md` (eggfetch feature/`advanced-routing`),
`architecture/collectors.md`, `docs/client.md`, `docs/daemon.md`, crate
READMEs, `.opencode/skills/gregg-client/SKILL.md`,
`.opencode/skills/platform-collectors/SKILL.md`, and `CHANGELOG.md`. Record
local verification evidence, native-platform limits, and the implementation SHA
in the closure record; update `plans/README.md`.

## Acceptance criteria

- Every one of the 29 findings has a code/doc fix and a focused regression test
  where host-testable; Windows/macOS/FreeBSD-only code paths and unavailable
  `shellcheck`/`pytest`/`pwsh` tooling are source-verified and recorded as local
  verification limits.
- Stepped wildcard schedules select the correct dates/satisfiability, and a
  maximum valid scheduler summary body fits `MAX_SCHEDULER_SUMMARY_BODY_BYTES`.
- Load-gate state, `load` context, `next_retry_unix_ms`, and history revision
  match the current gate/slot truthfulness rules in every state and wake path.
- Zone-ID endpoints can complete real HTTP polling and cron reads on Linux,
  `gregg add` accepts valid zoned IPv6 URLs and reports explicit-port/unsupported
  scheme errors correctly, and drive association is exact.
- `gregg refresh`/`Ctrl-R` hot-applies polling timeout/interval/concurrency,
  EggPool/client cron timeouts, and cron depth settings; pane repair and cycling
  never strand the operator; startup status/remove/uninstall inspect all
  OS-appropriate methods without touching foreign/unknown artifacts.
- systemd, launchd, and cron artifacts round-trip paths with spaces, quotes,
  XML entities, percent/dollar, and shell metacharacters; config-aware cron
  ownership finds an owned block among multiple blocks and uses path equivalence.
- Installer architecture checks, sustained-runner sample validation/tests, and
  all documented limits/commands match executable code.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets
  --all-features -- -D warnings`, `cargo test --workspace --all-targets
  --all-features`, `cargo doc -p greggd --no-deps --all-features`, and
  `./scripts/check-local.sh` pass locally; `bash -n` on touched shell scripts and
  `bash scripts/tests/test-install-rerun.sh` pass; `python3 -m py_compile` on
  touched scripts/tests passes.
- `bugs.md` is deleted after this plan is registered, per the operator's
  workflow.
- A truthful closure record with implementation SHA and verification evidence
  is appended; commit and push the cycle.

## Preserved exclusions

- No local IPC schema, `PROTOCOL_VERSION`, or protocol removal/breaking change
  (only additive validation violation kinds and stricter truthfulness checks).
- No new dependencies, workflows, jobs, matrices, or release machinery.
- No direct-polling fallback, no idle client-daemon shutdown, no daemon
  registry/PID files; no unbounded channels or lossy EggPool control.
- No EggPool zone-ID support change beyond the existing documented limitation;
  no systemd/launchd unit template redesign beyond reversible quoting.
- No unrelated refactors or cleanup beyond behavior-affected documentation.

## Closure record

Implemented in `fc8d59fea775c5ce80972d6beda72deb2ddc1db2`; the cycle-4
`bugs.md` was reviewed into this plan and deleted before implementation.

- Scheduler/protocol (`greggd`, `gregg-protocol`): S1 Vixie day matching
  (explicit non-wildcard DOM/DOW OR; a wildcard day field including `*/n`
  intersects) with schedule tests; S2 raw 128-byte `MAX_SCHEDULE_BYTES` plus
  128 JSON-escaped `MAX_SCHEDULER_SCHEDULE_BYTES` config bounds and a
  maximum-summary-body qualification test; S3 every pending gate refreshed each
  tick before slot selection and for the winner, selection requiring unexpired
  retry and non-delaying gate, truthful publication deriving state, load, and
  next retry without stale elapsed retries or slot-waiting mislabels, and no
  post-child-completion publish; S4 renderer computes `>`/`<=` from the actual
  observed reading and threshold in every gated state; S5 retention `0`
  advances sequence without bumping `history_revision`; P4 exact drive names
  through host dedup, validator duplicate/association keys, normalization, and
  renderer association; P5 `ConflictingChildStatus`,
  `RunningTimestampMismatch`, and stricter `InconsistentLoadDecision`/`LoadHigh`
  (finite observed strictly above threshold) with validation tests; P6 protocol
  drive documentation.
- Client polling/daemon (`gregg`): P1 zoned IPv6 polling through
  `RequestTarget`, `decode_zone_host`, `advanced-routing` pinned
  `resolved_addresses`, and live zoned IPv6 metrics/cron tests; P2/P3 zoned
  IPv6 HTTP URL parsing for `gregg add`, portless bracketed IPv6 reported as
  `ExplicitPortRequired`, and HTTPS/credential errors preserved; T1
  `SchedulerReload`/`PollSettings` hot-applies timeout, semaphore concurrency,
  and cadence (the immediate poll resets the new cadence), updates EggPool
  client timeout with worker respawn only on endpoint/timeout change, and
  stores the shared cron timeout handle before waking the worker; T2
  `CronCache::set_per_job` truncates oldest records, recounts, reports change,
  and reload reconciles cache/display depths; T3 `adopt_snapshot` pane repair
  and `cycle_pane` reachability for EggPool-only/empty-fleet cases; T4
  `candidate_methods`, `inspect_all`, `uninstall_all`, and multi-entry
  `UninstallPlan` so `daemon startup status`/`remove` and uninstall inspect
  every OS-appropriate method, continue past individual failures, and return
  the first error.
- Startup artifacts, scripts, and docs: O1 systemd path quoting/C
  escapes/control bytes/`%%`/`$$` and strict structured `systemctl show`
  parsing with round-trip tests; O2 launchd single-pass XML predefined/numeric
  entity decoding with a classification helper; O3/O4 strict managed cron
  grammar, multi-block scanning, config-aware path-equivalent ownership, and
  exe-scoped removal; O5 update adapter architecture wording; X1/X9 installer
  architecture preflight and header wording plus installer-rerun coverage;
  X2/X4 daemon job-name bytes and startup-status docs; X3 PowerShell
  `--root` self-quoting; X5 sustained-runner startup-settle-derived sample
  minimums and upfront schedule feasibility validation; X6 production summary
  validator coverage and schedule tests; X7/X8 collector test-count and Linux
  identity docs.
- Behavior-affected documentation updated in the same pass:
  `architecture/{overview,scripts-and-packaging,workspace,collectors,protocol,greggd-daemon,gregg-client,gregg-update}.md`,
  `AGENTS.md`, `docs/{client,daemon,display}.md`,
  `crates/{gregg,greggd}/README.md`,
  `.opencode/skills/{gregg-client,greggd-daemon,eggpool,protocol-wire,platform-collectors}/SKILL.md`,
  and `CHANGELOG.md`. Clippy line-count refactors extracted
  `check_job_state`, `poll_and_deliver`, and `validate_schedule` without
  changing behavior.

Verification recorded on `fc8d59f`:

- `cargo fmt --all -- --check` — passed.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` —
  passed.
- `cargo test --workspace --all-targets --all-features` — passed (gregg lib
  1040 passed / 2 ignored, gregg main 7, gregg-host 56, gregg-protocol 126 +
  62 integration, gregg-update 54, greggd lib 552, greggd main 3, installer
  rerun / linux collector / schedule validation 1 each; 0 failed).
- `cargo doc -p greggd --no-deps --all-features` — passed.
- `./scripts/check-local.sh` — `=== all checks passed (mode: default) ===`.
- `bash -n scripts/tests/test-install-rerun.sh packaging/install.sh
  packaging/install-linux.sh packaging/install-macos.sh` — passed.
- `bash scripts/tests/test-install-rerun.sh` — `pass=121 fail=0`.
- `python3 -m py_compile scripts/run-mixed-fleet-sustained.py
  scripts/tests/test_sustained_runner.py` — passed.
- `python3 -m unittest discover -s scripts/tests -p 'test_*.py'` — 68 tests
  passed.

Local verification limits, recorded truthfully: this host is Linux
`aarch64-unknown-linux-gnu`. The Windows, macOS, and FreeBSD cfg-gated paths
(including the PowerShell installer fix) were source-verified but not compiled
or run natively here; native CI remains authority. The host lacks `shellcheck`,
`pytest`, and `pwsh`, and there is no systemd bus, so the shellcheck job, the
pytest invocation, PowerShell installer smoke, and a live systemd round-trip
were not run locally; the shell tests ran through `bash` and the Python tests
through `python3 -m unittest`.
