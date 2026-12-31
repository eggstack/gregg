# gregg-update deep dive

The updater crate is the single authoritative implementation of binary-first
self-update mechanics shared by `gregg update` and `greggd update`
(Plan 104). It is workspace-internal infrastructure, not a user-facing
product.

**Source:** `crates/gregg-update/`

## Purpose

- Own cross-program update mechanics once: stable-version parsing/comparison,
  supported-target mapping, asset naming/URL construction, `curl`/Cargo
  discovery and bounded execution, SHA-256 verification, staged candidate
  validation, staging lifetime, executable replacement, shared error/outcome
  primitives.
- Stay caller-parameterized: each program passes
  `UpdateSpec { crate_name, program_name, current_version }`; the mechanism
  never learns which program it serves beyond names and versions.

Non-goals (stay in the callers): service-manager activation/restart policy
(`greggd`), CLI outcome presentation (each app crate), TUI/EggPool state, and
the wire protocol (`gregg-protocol` is deliberately not involved).

## Module map

| Module | File | Purpose |
|--------|------|---------|
| `lib` | `src/lib.rs` | `UpdateSpec` identity, `UpdatePlan`, `resolve_plan`, `prepare_candidate`, `cargo_fallback`, `run_simple_update`, `preflight_exe_writable`, shared `UpdateOutcome` |
| `error` | `src/error.rs` | Shared `UpdateError` taxonomy (`RestartFailed` is constructed only by `greggd` coordination) |
| `version` | `src/version.rs` | Stable `MAJOR.MINOR.PATCH` parsing/comparison (`parse_stable_version`, `compare_versions`, `is_update_available`) |
| `target` | `src/target.rs` | `SUPPORTED_TARGETS`, host mapping, asset naming, GitHub URLs; drift test against `scripts/release-targets.txt` |
| `exec` | `src/exec.rs` | `curl`/Cargo discovery, bounded child execution with kill/reap, crates.io `max_stable_version` lookup, downloads (404-only fallback signal) |
| `verify` | `src/verify.rs` | SHA-256 checksum + staged candidate `version` identity verification (`"<program> X.Y.Z"`) |
| `stage` | `src/stage.rs` | Owner-private `TempDir` staging, current-exe resolution, permission probe (`check_write_permission_for` names the caller operation), shared `elevated_rerun_command` hint helpers using `windows_powershell_command`/`windows_powershell_quote` on Windows (PowerShell `& 'exe' [--config 'cfg']` with single-quoted literals; quote exe and selected `--config`, preserve operation flags such as `--purge`), and `windows_shell_quote` for `CommandLineToArgvW` command-line/Cargo-root/Startup/schtasks contexts, `self-replace` replacement |
| `uninstall` | `src/uninstall.rs` | Generic executable-uninstall primitives: exact current-exe resolution, shared path equivalence, writable-parent preflight with config-aware `uninstall` elevation hints, `self-replace` self-deletion, Cargo-ownership detection via `cargo install --list` confirmation (never pathname guessing; the executable filename and `bin` parent compare case-sensitively on Unix and case-insensitively only on Windows), Cargo handoff/delegation with platform-quoted roots (`windows_shell_quote` on Windows) |

## Contract

Both binaries share the same binary-first policy (see also
[scripts-and-packaging.md](scripts-and-packaging.md)):

1. Local version is `env!("CARGO_PKG_VERSION")`; crates.io
   `max_stable_version` (bounded `curl -fsSL --max-time`) is the authority.
   GitHub `latest` is never authoritative. Equal or newer local versions
   (`current >= latest`) exit `0` as `AlreadyCurrent` without mutating files.
2. Host mapping resolves to one of five prebuilt targets
   (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
   `x86_64-apple-darwin`, `aarch64-apple-darwin`,
   `x86_64-pc-windows-msvc`); source-only hosts (Linux ARMv7, Windows ARM64)
   and unknown hosts go straight to Cargo fallback.
3. Exact URLs `.../releases/download/vX.Y.Z/<program>-<target>[.exe]` +
   `.sha256`; only an exact asset-URL HTTP 404 falls back to
   `cargo install --locked --version "=X.Y.Z"` staged under a private root.
   Checksum-URL 404, transport/5xx, and checksum/`version` mismatches are hard errors.
4. Download to an exclusive owner-private temp dir, verify SHA-256 (via the
   `sha2` crate) before any `chmod +x` or execution, then require the staged
   candidate's `version` output to equal `"<program> X.Y.Z"` with only one
   trailing LF or CRLF accepted (a bare trailing CR is rejected).
5. Stage fully before touching the current exe (preflight resolves via
   `current_exe_path()`; replacement is `self_replace(candidate)` against the
   implicit current exe — Unix same-filesystem atomic rename where practical,
   Windows running-image semantics — preserving symlink targets, never
  overwriting the symlink file itself). Unix uses same-filesystem atomic rename via `self-replace`; Windows uses
  the same helper for running-image semantics. Never elevate internally;
  permission failures return `PermissionDenied` with a platform-correct
  `elevated_rerun_command` hint that quotes the executable and any selected
  `--config` and preserves operation flags such as `--purge`: Unix emits
  `sudo ... <operation>`, Windows emits an Administrator terminal/PowerShell
  `& 'exe' [--config 'cfg']` invocation (never `sudo`). `greggd` maps it to
  exit `4`; `gregg` surfaces it as operation failure exit `3` with the hint in
  the message — exit mapping is caller-owned. The Unix hint quotes
  POSIX-style (single quotes, embedded `'` as `'\''`); Windows copy-paste
  rerun hints use `windows_powershell_command`/`windows_powershell_quote`
  (single-quoted literals with embedded `'` doubled and the `&` call
  operator) so they parse in PowerShell, while `windows_shell_quote` keeps
  `CommandLineToArgvW` quoting (including `2n+1` backslashes before an embedded
  quote and doubled trailing backslashes) for
  command-line/Cargo-root/Startup/schtasks contexts.

  Paths reach external commands as `OsStr`/`Path` arguments and are **never**
  lossily converted. `TempDir` is built from `env::temp_dir()`, so a `TMPDIR`
  with non-UTF-8 bytes would otherwise become a U+FFFD-substituted path naming a
  different — normally nonexistent — file, turning a path error into a download
  error, and for `cargo uninstall --root` potentially targeting a different
  installation than the ownership check proved. Display strings are the only
  place a path may be rendered lossy.

## Caller split

- `crates/gregg/src/update.rs` — thin CLI adapter and client-daemon lifecycle
  coordinator: binds the client identity, resolves the plan with
  `resolve_plan`, preflights the executable with `preflight_exe_writable`,
  stages and verifies the candidate with `prepare_candidate`, then under the
  launch lock probes the identified config's client daemon (status errors
  propagate; a daemon stopped during preparation stays stopped), replaces the
  executable through `replace_current_exe`, and relaunches only a daemon that
  was running. It
  preserves variant structure with program-prefixed `Display`
  (`AlreadyCurrent` / `UpdatedBinary` / `UpdatedFromCargo`; the shared crate
  has no `UpdatedButRestartFailed` — `greggd` adds it) and does not call
  `run_simple_update`, because executable replacement must happen inside the
  stop-replace-relaunch transaction.
- `crates/greggd/src/update.rs` — lifecycle coordinator: binds the daemon
  identity, permission-probes before download, prepares via
  `prepare_candidate`, observes exact-executable `UpdateLifecycle` only after
  full preparation (Unix manager ownership + selected health; Windows SCM
  `query_registration()` revalidated immediately before quiescence and
  re-queried after any stop, owned running/start-pending only may stop, owned
  stop-pending waits stopped without restart, an owned service that stopped
  during preparation is not resurrected, owned-to-foreign/unknown fails before
  replacement, foreign/unknown/not-installed do zero SCM mutation),
  replaces, then restarts only `ManagedRunning`/`DirectRunning` through
  exact-executable-aware `restart_daemon()`. Stopped/foreign stay
  stopped/preserved without fabricated restart claims. Successful replacement with
  failed restart is `UpdatedButRestartFailed` with the exact restart command
  and nonzero exit.

## Target table

`scripts/release-targets.txt` is the single machine-readable target source.
`target.rs::SUPPORTED_TARGETS` is checked against it by unit test, and
`scripts/release-check-assets.sh`, `packaging/install.sh|ps1`, and
`.github/workflows/release-binaries.yml` derive from the same table. Add a
target in all consumers at once, never in one place alone.

## Key constraints

- No dependency on app crates, service managers, TUI, EggPool, or protocol.
- External `curl` remains the update transport (Plan 126 experiment closed
  RETAIN CURL: the parity-complete eggfetch 0.2 candidate required the broad
  `http1` alias plus a first TLS stack in the daemon and grew stripped
  `greggd` 2,432,408 → 4,989,488 bytes, ~20× the adoption gate, so it was
  reverted; `exec::tests::curl_baseline` now locks the curl
  redirect/404/hard-failure/capture contract against local fixtures).
- Uninstall stays in the same boundary: the shared crate owns only generic
  executable operations (resolution, path-equivalence, preflight, self-delete,
  bin-layout candidate + `cargo install --list` Cargo confirmation — pathnames
  only select the candidate root, never ownership alone). Startup teardown
  (systemd `ExecStart`, launchd `ProgramArguments`, cron, SCM image-path
  parsing) and config/data removal live beside their existing owners in each
  application crate. No install receipt is kept.
- Bounded execution everywhere: crates.io 15s / 256 KiB, download 90s
  (100s wall) / 64 MiB, capture/probe/candidate 20s/20s/5s, Cargo 600s,
  `cargo --list` 30s (`LIST_TIMEOUT` in `uninstall.rs::cargo_lists_package`,
  byte cap in `exec.rs::MAX_CARGO_LIST_BYTES`), `curl`/`cargo` discovery probes 5s (run through the
  same bounded child runner, so an earlier-`PATH` shim that never exits is
  killed and reaped instead of blocking `resolve_plan`), owner-private
  `TempDir 0700`, partial-file removal, kill/reap (no orphaned compilers; a
  `try_wait()` error during timeout cleanup still kills, waits, and settles
  pipe readers before returning the original error), no predictable shared-temp
  pathnames.
- **The child's *lifetime* bound does not bound its pipe drains.** A descendant
  that inherited a write end keeps the pipe open after the direct child exits,
  so `JoinHandle::join()` on the reader thread — on the success path *and* on the
  timeout path — is an unbounded wait on a process this crate neither owns nor
  kills. `PipeReader` therefore hands its bytes over a channel instead of a
  `JoinHandle` (a join cannot be given a deadline), and every drain goes through
  `settle_pipe`, which allows one fixed `POST_EXIT_DRAIN_SETTLE` of 250 ms per
  stream. An expired budget is reported as a `TimedOut` error rather than as
  short output: an incomplete capture that looks complete would let a caller act
  on a version line or a status code it never received. The same discipline
  `greggd`'s scheduler post-exit settle already applies.
- A 2xx download is rejected unless the staged file is within
  `MAX_DOWNLOAD_BYTES` (`metadata().len()` re-check after the HTTP status, the
  metadata-path equivalent of the `take(MAX+1)` capture guard), so a curl that
  ignores `--max-filesize` can never feed an oversized asset to the checksum,
  `chmod`, or exec steps.
  The download child's *pipes* are capped too, like every other child: the asset
  body goes to a file via `-o`, so stdout carries only the `-w %{http_code}`
  line (`MAX_DOWNLOAD_STATUS_BYTES`, 1 KiB) and stderr is bounded by
  `MAX_STDERR_BYTES`. A mirror answering on the wrong channel fails the download
  instead of growing this process's heap.
  `exit 4` mapping is caller-owned; the shared crate returns
  `PermissionDenied` with a platform-correct hint.
- A test that asserts an HTTP *classification* must first prove its child ran.
  `download_file` cannot tell "the server refused" from "the child never
  started": both are `DownloadOutcome::Failed(_)`, so a bare
  `matches!(outcome, Failed(_))` is satisfied by a runner that could not
  `fork` at all (Plan 172). Proof comes from the child's own side effect, never
  from parsing a production error string: the stub `curl` scripts append to a
  `calls` log as their first act and `download_file_with_started_stub` requires
  that log to exist, retrying a bounded number of times and then failing as a
  *named spawn* assertion. The real-`curl` baselines use the same idea with
  `spawn_recording_response`, which records that a client reached the fixture.
- Publish order: `gregg-protocol` → `gregg-update` → `gregg-host` → `greggd` → `gregg`.
