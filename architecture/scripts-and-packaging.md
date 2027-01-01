# Scripts and packaging deep dive

This document covers the build/test scripts, installer scripts, service
definitions, and packaging infrastructure.

## Scripts

**Source:** `scripts/`

### check-local.sh / check-local.ps1

Primary local validation scripts. Two modes:

**Default mode (short routine loop, both scripts default to `--all-targets --all-features`):**
1. `cargo fmt --all -- --check`
2. `cargo test --workspace --all-targets --all-features`
3. `bash scripts/tests/test-install-rerun.sh` and `bash scripts/test-verify-installed-daemon.sh` (the installer/verifier bash regression suites; `check-local.ps1` runs the equivalent Rust checks without the Unix bash suites)

**`--release` mode** (adds):
1. Full workspace Clippy and documentation
2. Clean-tree check (no uncommitted changes)
3. Version consistency (workspace version matches all crates)
4. `cargo package --list` for each crate
5. Installed-binary loopback smoke (installs greggd, runs health/status check)
6. `cargo publish --dry-run` for gregg-protocol

### verify-installed-daemon.sh

Bounded loopback smoke test for greggd:

1. Allocates isolated port (Python `socket.bind`)
2. Writes temp TOML config
3. Starts greggd
4. Polls `/v2/healthz` until `ready` (configurable deadline)
5. Validates `/v2/status` JSON against jq schema
6. Sends SIGTERM and verifies clean shutdown

Handles port collisions with retry logic. Used by `check-local.sh` release
mode; `check-local.ps1` mirrors it with an inline PowerShell smoke
(`Invoke-InstalledDaemonSmoke`).

### test-verify-installed-daemon.sh

Unit tests for the verifier script. Exercises against a fake daemon
(`scripts/tests/fake-greggd.py`) to confirm correct failure on:
- Invalid binary path
- Startup failure
- Health timeout
- Malformed status JSON
- Nonzero shutdown

Run by the default `scripts/check-local.sh` tier and the blocking CI scripts
job.

### test-install-rerun.sh

Bash regression suite for the bootstrap and legacy installers against fake
binaries and `PATH` shims: rerun classification (`absent`/`replace`/`foreign`),
client-daemon and daemon transitions, checksum/version failure handling,
macOS architecture preflight (match, mismatch, universal binary, unknown
output), and the suite's own `count_occurrences` helper under `pipefail`.
Run by the default `scripts/check-local.sh` tier and the blocking CI scripts
job.

### smoke-windows.ps1

Full Windows service lifecycle smoke test, run by the existing Windows CI job
on `windows-2022` with Administrator privileges (invoked as
`smoke-windows.ps1 -ExePath <greggd.exe> [-GreggExePath <gregg.exe>]`;
non-default ports `11399`/`11398`):
- install → native SCM start → health/status → stop → start → restart;
- config mutation and custom config-path persistence;
- bind failure on an occupied ephemeral loopback port and recovery;
- reinstall with `LocalService` and config preservation;
- `install.ps1` destination-classification helpers (`absent`/`replace`/`foreign`) proven without network via AST-loaded function checks, plus structural assertions that a client-daemon stop precedes replacement at both Administrator and user-local scope and that Administrator startup registration is still skipped;
- component-safe uninstall: install both exes, `greggd uninstall` removes the SCM registration and `greggd.exe` while `gregg.exe` stays runnable, then `gregg uninstall` removes the client binary (config preserved throughout);
- configured `system.name` plus nonempty, NUL-free `system.hostname`;
- service, binary, and temporary-config cleanup.

It invokes the installed `greggd.exe` explicitly for lifecycle/configuration
commands, checks every required `sc.exe` result, and fails cleanup assertions
instead of converting them to warnings. Local manual runs require
Administrator privileges.

### run-mixed-fleet-sustained.py

Diagnostic tool for sustained mixed-fleet workloads (`scripts/tests/` holds
`fake-greggd.py`, `fleet-fixture.py`, `test-install-rerun.sh`,
`test_sustained_runner.py`):
- Builds the `gregg` test binary
- Launches as child process, samples `/proc/<pid>/status`
- Validates written summary JSON against strict contract
- Diagnostic tool; the blocking CI `pytest` scripts job smoke-exercises it via `scripts/tests/test_sustained_runner.py`, but it is not a release-closure evidence gate

## Packaging

**Source:** `packaging/`

### Bootstrap installers (binary-first, Plan 099)

The `v1.0.14` release publishes these assets, so the bootstrap installer is
the default installation path and Cargo is the fallback for source-only
hosts. The `latest/download` and pinned-release installer URLs below are the
working contract. `install.sh` requires bash: pipe to `bash -s --`, not
`sh -s --` (on Debian/Ubuntu `sh` is dash, which cannot run it; the script
exits nonzero with a clear error when run under non-bash `sh`).

| Script | Platform | Mode |
|--------|----------|------|
| `install.sh` | Linux, macOS | bootstrap: download prebuilt `gregg-<target>`/`greggd-<target>` + `.sha256`, verify, install to `/usr/local/bin` (root) or `$HOME/.local/bin` (user); Cargo fallback for source-only hosts (Linux ARMv7, Windows ARM64) and HTTP-404 asset absence |
| `install.ps1` | Windows | bootstrap: `Invoke-WebRequest` + `Get-FileHash` + candidate `version` check, `ProgramFiles\Gregg` (admin) vs `LOCALAPPDATA\Gregg` (user), SCM registration preserved, Cargo fallback for source-only hosts (Windows ARM64) and HTTP-404 asset absence |

**`install.sh` contract (Unix):**

- `install.sh gregg` / `install.sh greggd` / `install.sh both` plus optional `--version X.Y.Z` (strict stable SemVer only: a prerelease or build-metadata suffix is rejected at argument parse, matching the shared `validate_candidate` contract, instead of failing late after download and staging);
- no-arg on a TTY shows a tiny selector, piped noninteractive without component prints usage and exits nonzero;
- maps `uname -s`/`uname -m` to `x86_64-unknown-linux-gnu` (Linux x86_64/amd64), `aarch64-unknown-linux-gnu` (Linux aarch64/arm64), `x86_64-apple-darwin` (Darwin x86_64), `aarch64-apple-darwin` (Darwin arm64), `armv7l` → `armv7-unknown-linux-gnueabihf` source-only;
- constructs `https://github.com/eggstack/gregg/releases/latest/download/<asset>` or `.../download/vX.Y.Z/<asset>` for pinned; requires fixed `eggstack/gregg` prefix and `curl -fsSL`;
- downloads into a fresh `mktemp -d` with `trap` cleanup, fetches `<asset>.sha256`, verifies via `sha256sum` (Linux) or `shasum -a 256` (macOS) before any `chmod +x` or execution, runs `<candidate> version` and requires the expected program name and exact version when pinned, never installs a partial download, never falls back to Cargo on checksum/version mismatch;
- destination `/usr/local/bin` when `EUID=0` else `$HOME/.local/bin`; a non-root install whose destination is absent from the current `PATH` persists `$HOME/.local/bin` to the user profile for future shells (zsh `${ZDOTDIR:-$HOME}/.zshrc` honoring a safe absolute `ZDOTDIR`, bash `~/.bashrc` on Linux and login-aware   `~/.bash_profile` / `~/.bash_login` / `~/.profile` on macOS; idempotent append-only with a recognizable marker (only a recognizable active PATH integration or an intact Gregg-managed block suppresses a duplicate; comments, commented-out assignments, and unrelated `.local/bin` mentions do not), never evaluated or sourced, `--no-shell-profile` opts out, `both` integrates once, failures report separately without rolling back the install). System installs never mutate user or global shell startup files and only print bounded advice when `/usr/local/bin` is absent from `PATH`. Never silently invokes `sudo`. Uninstall never removes the generic `$HOME/.local/bin` PATH entry;
- source-only hosts (Linux ARMv7, Windows ARM64), unknown hosts, and a prebuilt asset absent with HTTP 404 go to Cargo fallback: `cargo install --locked` with `--version "=X.Y.Z"` when pinned into a private staging root, verified exactly as a download, then only the executable is copied to the destination (staging removed; no Cargo metadata persists); the staging root is removed by an `EXIT` trap, so a `die` inside candidate verification cannot leak `/tmp/tmp.XXX/cargo-root`; a staged `greggd` candidate follows the same config and startup finalization as a prebuilt candidate, including SCM-safe stop/replace/register/restart on Windows;
- reruns classify the destination first (`absent`/`replace`/`foreign`) via the existing binary's `version` command: first install vs identified replacement is reported with versions, and a foreign executable is never overwritten (hard error, no `--force`); scope never crosses privilege boundaries;
- after a verified `greggd` install, whether prebuilt or staged Cargo, delegates startup to `greggd startup install` (auto) so systemd/launchd/cron logic lives in the binary: privileged runs `daemon-reload`/`enable`/`start`/`restart` or `bootstrap`/`kickstart -k` or idempotent crontab; unprivileged on systemd/launchd prints exact `sudo <exe> startup install --method <...>` without silent cron fallback; on cron hosts installs user-local crontab without elevation.
- **Plan 165: after a verified *user-local* `gregg` install**, delegates the client daemon's startup registration to `gregg daemon startup install` — a `systemctl --user` unit, a `~/Library/LaunchAgents` agent, a current-user Startup-folder entry, or a managed user crontab watchdog. It is deliberately **user-scoped**: the client daemon reads one user's config, so a system service or `LocalService` SCM entry for it would be a privilege inversion, and a root install therefore registers nothing (each user gets lazy activation plus their own `daemon startup install`). A registration failure is a warning plus the exact `daemon startup instructions` command, never a failed install, because bare `gregg` lazily starts the daemon either way.
- **Plan 165: a same-scope user-local `gregg` replacement transitions the client daemon** the way it already transitions `greggd`: `daemon status` establishes identity by local protocol handshake (never process discovery) and exits zero only when an identified daemon is running, including an owned daemon that speaks an older local protocol; exit (4) is definite absence (and exit (3) from legacy binaries is accepted as the same definite absence). A running daemon is then stopped and restarted against the new binary; a definite absence leaves the daemon stopped (no stop/restart transition) while still registering the startup entry, and any other nonzero exit is an uncertain probe that fails closed before the binary is replaced, with the status exit and retry command reported; it is never treated as absent. Acquisition completes before any of this, so a failed download never costs the operator their background polling. `scripts/tests/test-install-rerun.sh` exercises both stopped and running replacement paths with a fake whose `daemon status` exit code follows that contract.
- **Every acquisition path reaches the identical Plan 165 finalization.** Prebuilt asset, the HTTP-404 `cargo install` fallback (a designed, reachable outcome — `only HTTP 404 falls back`), and the source-only-host fallback all end in the same `finalize_gregg_install` / `Transition-UserLocalClientd` call. This is load-bearing rather than tidiness: the client daemon runs *from the installed executable*, so on Unix a path that captures `daemon status` and then skips the transition leaves the daemon executing the replaced-out inode indefinitely, and registers no startup entry either. The `greggd` half of the same branch was already covered; a path that finalizes only the daemon and skips the client is an asymmetry, not a policy.
- for a non-root same-scope `greggd` replacement, captures valid default-config health before overwriting and, only when previously running, performs the new binary's config-specific `stop` + `croncheck` after shared finalization; first installs and stopped daemons remain stopped, and activation failure after replacement is nonzero with an exact retry command.

**`install.ps1` contract (Windows):**

- `-Component Gregg|Greggd|Both` plus optional `-Version X.Y.Z`;
- detects `PROCESSOR_ARCHITECTURE`/`Is64BitOperatingSystem` (`AMD64` → `x86_64-pc-windows-msvc`; `ARM64`/unknown → source-only fallback);
- constructs the same `latest/download` / `download/vX.Y.Z` URLs for `gregg-<target>.exe` / `greggd-<target>.exe` and `.sha256`;
- `Invoke-WebRequest` to a private temp dir, `Get-FileHash -Algorithm SHA256` verification (a null, empty, or whitespace-only checksum file is rejected as malformed; a failed download reports the original download exception, not a nested probe error), candidate `version` check; `-Version` accepts strict `X.Y.Z` only (same early prerelease rejection as `install.sh`); the Cargo staging root is removed in a `finally` block;
- installs `gregg` user-local where appropriate and `greggd` to `%ProgramFiles%\Gregg` when Administrator (preserving `%ProgramData%\gregg\greggd.toml`), with SCM registration (`LocalService`, `auto` start, failure restart) owned by the installer; `startup install` on Windows is state-reporting only (`startup instructions` prints SCM commands) and there is a single canonical SCM implementation;
- **Plan 165: the `LocalService` SCM registration is `greggd`'s alone.** A non-Administrator `gregg` install registers the client daemon's current-user Startup-folder entry via `gregg daemon startup install`; an Administrator install registers nothing, because a client daemon must never run as a service account. A same-scope replacement transitions an identified client daemon before registering — for **both** Administrator and user-local replacements, because a running daemon maps the destination `gregg.exe` and would otherwise keep the old image locked — so a Startup entry never points at a replaced image; `Install-VerifiedCandidate` probes `daemon status` before copying, stops an owned running client daemon before overwriting `gregg.exe` (recording that it stopped it), restores the old daemon if the copy fails, and passes the stopped state to the post-copy transition so it restarts against the new binary without a duplicate stop. The pre-copy probe throws before `Copy-Item` and the post-copy transition throws after replacement with retry guidance on any exit other than 0 (running), 4, or legacy 3 (definite absence), so uncertainty never replaces a binary behind a possibly running daemon;
- same destination classification (`absent`/`replace`/`foreign`) and install-vs-update reporting as Unix, with staging-only Cargo fallback (temp `--root`, verified staged binary, copy-then-cleanup). As on Unix, **the Cargo fallback performs the Plan 165 client-daemon transition, not just the Startup-folder registration** — the two were previously split, so a staged candidate registered an entry for a replacement whose running daemon was left un-transitioned. Both acquisition paths now call one `Transition-UserLocalClientd`.

Raw executables are published, not per-target tarballs/zip files; Windows `.exe` is already directly executable.

### Self-update (`gregg update` / `greggd update`, Plans 101-102, shared mechanism Plan 104)

One shared internal crate owns the mechanism; both binaries are thin adapters:

- `crates/gregg-update` owns version/target/asset/download/checksum/staging/replacement plus the shared `UpdateError` / `UpdateOutcome` / `UpdateSpec` / `UpdatePlan` / `prepare_candidate` / `run_simple_update` surface. It knows nothing about service managers, TUI, EggPool, or the wire protocol.
- `crates/gregg/src/update.rs` binds the client identity, prepares via `prepare_candidate`, then under the launch lock probes the identified config daemon (a status error is reported, never read as not running), stops it only if running, replaces the executable, and relaunches by the captured exact path only for a daemon that was running — a stopped daemon stays stopped — preserving exact outcome strings.
- `crates/greggd/src/update.rs` binds the daemon identity, prepares via `prepare_candidate`, observes exact-executable `UpdateLifecycle` after full preparation and revalidates Windows SCM ownership immediately before quiescence, re-querying the registration both inside the quiesce step and again after any stop so an owned-to-foreign/unknown transition fails before replacement (owned running/start-pending only may stop; owned stop-pending waits stopped without restart; an owned service that stopped during preparation is not resurrected; foreign/unknown/not-installed do zero SCM mutation), replaces, then restarts only `ManagedRunning`/`DirectRunning` through exact-executable-aware `restart_daemon()` with `UpdatedButRestartFailed` partial-success (Plan 102 prepare-before-quiesce rule preserved).

Both binaries share the same binary-first contract:

- `env!("CARGO_PKG_VERSION")` is the local version; crates.io `max_stable_version` (via `curl -fsSL --max-time 15 -H "User-Agent: gregg/<version> ..." https://crates.io/api/v1/crates/<crate>`) is the authority; GitHub `latest` is never authoritative.
- SemVer-safe `MAJOR.MINOR.PATCH` compare; equal version exits 0 without file mutation.
- Host mapping `detect_target()` -> `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-apple-darwin`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc[.exe]` (source-only hosts such as Linux ARMv7/Windows ARM64 and unknown hosts -> Cargo fallback; any exact asset URL returning HTTP 404 also falls back).
- Exact URLs `https://github.com/eggstack/gregg/releases/download/vX.Y.Z/<program>-<target>[.exe]` and `.sha256`; only HTTP 404 permits `cargo install --locked --version "=X.Y.Z" --root <temp>` staged then verified; 5xx/transport/checksum/version mismatch are hard errors.
- Bounded `curl -fsSL --max-time 90` download to an exclusive owner-private `tempfile::TempDir`, SHA-256 via `sha2` crate (not platform tools) before any `chmod +x` or execution, then `candidate version` must equal `"<program> X.Y.Z"` with exit 0.
- Staged before touching current exe; `current_exe()` derived destination (never assumed prefix); symlink policy: if `current_exe()` is a symlink, replace the resolved target and preserve the symlink; Unix same-filesystem atomic rename via `self-replace` 1.5.0 (Rust 1.63, small `tempfile`/`windows-sys` footprint, preserves `0600` -> `0755` etc.), Windows running-image via `self-replace`.
- Cargo fallback owns its child process and kills/reaps it when the bounded build deadline expires. It does not leave a compiler running in the background or copy a verified candidate to a predictable shared-temp pathname.
- Permission probe before any `greggd` shutdown; on `PermissionDenied` prints a shared platform-correct rerun hint from `elevated_rerun_command` (Unix `sudo` with quoted executable and any selected `--config`; on Windows an Administrator terminal/PowerShell `& 'exe' [--config 'cfg']` invocation with single-quoted PowerShell literals) and returns 4 without stopping daemon; no internal elevation; uninstall hints preserve `--purge`.
- `greggd` fully prepares and verifies the candidate before stopping a running Windows SCM service; stop failure is a hard pre-replacement error. It preserves config/registration and restarts only when running/managed, but manager mutation requires the registration's exact executable target; foreign/unknown ownership fails closed and Windows has no direct fallback for missing SCM. Stopped services remain stopped; successful replacement + failed restart is `UpdatedButRestartFailed` with installed version and exact retry command and nonzero exit. Direct/cron restart proves endpoint absence before spawning and waits for valid Gregg health readiness before success.
- Installer and updater share the `eggstack/gregg` prefix, target suffixes, tag `vX.Y.Z`, and `.sha256` contract; `gregg-protocol` remains free of updater concerns; no background checks, TUI notifications, or package-manager integration.

### Legacy local-build helpers (developer path)

| Script | Platform | Requirements |
|--------|----------|-------------|
| `install-linux.sh` | Linux | root, systemd (local `target/release/greggd` path) |
| `install-macos.sh` | macOS | root, launchd |
| `install-windows.ps1` | Windows | Administrator, SCM |

These helpers remain for operator-managed local builds and do not duplicate the bootstrap download/verify logic. The embedded systemd unit (`startup::systemd_unit_content`) and launchd plist (`startup::launchd_plist_content`) are the canonical templates for both helpers and the binary. Both render the resolved `--config` into `ExecStart`/`ProgramArguments`, so a normal default installation still produces the packaged file byte-for-byte while a config whose resolved directory differs from the standard one (including a symlinked default) registers the file the daemon actually reads and hardens its resolved paths; the packaging assets are kept synchronized and are not a second independent copy.

All install scripts (bootstrap and legacy):
- Are idempotent (preserve existing config)
- Create platform-specific default config if absent

**Linux** (`install-linux.sh`):
- Creates the `greggd` system group (ensuring `getent group greggd` or `groupadd --system greggd` before user creation) and `greggd` system user with `--gid greggd`
- Installs binary to `/usr/local/bin`
- Creates `/etc/gregg/greggd.toml` (default if absent)
- Installs systemd unit file, reloads systemd

**macOS** (`install-macos.sh`):
- Preflights binary architecture with `file` (a universal binary naming both architectures passes on either host; unknown output warns and continues) without a pipefail-sensitive `grep` pipeline; `GREGG_INSTALL_MACOS_TEST_ARCH=1` with `GREGG_TEST_HOST_ARCH` runs only that check without root
- Installs binary to `/usr/local/bin`
- Creates `/Library/Application Support/gregg/greggd.toml`
- Installs launchd plist
- Creates log file at `/var/log/greggd.log`
- Does NOT auto-bootstrap (user must run `launchctl bootstrap` manually)

**Windows** (`install-windows.ps1`):
- Copies binary to `%ProgramFiles%\Gregg\greggd.exe`
- Creates `%ProgramData%\gregg\greggd.toml`
- Uses the resolved `-ConfigPath` (explicit or default) in the SCM image path
- Registers service via `sc.exe create`
- `LocalService` account, `auto` start
- Failure recovery: 3 restarts with 60s delays

### Uninstall surface (Plans 112-113)

`gregg uninstall [--dry-run] [--purge]` and `greggd uninstall
[--dry-run] [--purge]` remove only the exact invoked component executable;
daemon uninstall additionally tears down only startup integration whose
parsed executable target matches it (systemd `ExecStart`, launchd
`ProgramArguments`, managed cron command, or SCM image path). Foreign or
ambiguous artifacts are preserved, and unknown SCM state blocks mutation.
Daemon deletion permits removal only when the final endpoint probe is a
connection refusal (timeout/read/protocol failure or a foreign peer blocks),
and macOS `--purge` preflights the daemon log's parent directory.
Configuration is preserved by default; `--purge` is destructive and removes
only resolved component config/data files. `--dry-run` mutates nothing and
shows Cargo plus owned lifecycle intent. There is no `uninstall --all`, no
prompt, no internal `sudo`, and no install receipt; Unix Cargo-owned daemon
and client removal performs Gregg-owned work before Cargo and post-success
purge, while Windows prints the zero-mutation handoff. Neither uninstall
removes the generic `$HOME/.local/bin` shell-profile PATH entry (Plan 130
user-environment integration, not component-owned state).

| Script | Platform |
|--------|----------|
| `uninstall-windows.ps1` (`-RemoveConfig` maps to `--purge`) | Windows |

Thin compatibility wrapper around the installed `greggd.exe uninstall`
(`-RemoveConfig` maps to `--purge`). It owns no independent SCM teardown
and performs no recursive directory deletion, so a sibling `gregg.exe`
survives. Config preserved by default.

### Service definitions

**systemd** (`packaging/systemd/greggd.service`; hardening subset — see the unit file for the full set including `ReadWritePaths`, `RestrictSUIDSGID`/`Realtime`, `LockPersonality`, `IPAddressAllow`, `RuntimeDirectory`):
- Runs as `greggd` user/group, `ExecStart=/usr/local/bin/greggd run --config /etc/gregg/greggd.toml`
- Security hardening: `NoNewPrivileges`, `ProtectSystem=strict`,
  `ProtectHome`, `ReadOnlyPaths=/proc /sys`, `PrivateTmp`,
  `ProtectKernelTunables/Modules/ControlGroups`, `RestrictNamespaces`,
  `MemoryDenyWriteExecute`, `SystemCallFilter=@system-service`,
  `SystemCallArchitectures=native`, empty `CapabilityBoundingSet`
- Restart on failure with 5s delay, burst limit 5 in 60s

**launchd** (`packaging/launchd/com.eggstack.greggd.plist`):
- Label `com.eggstack.greggd`, runs `greggd run --config <path>`
- `RunAtLoad=true`
- `KeepAlive` on crash and non-clean-exit
- `ThrottleInterval=10`
- 1024 file descriptor limit

### Packaging docs

`packaging/README.md` covers:
- Bootstrap install (`install.sh`/`install.ps1`) asset contract, glibc floor, unsigned macOS note, and Cargo fallback
- Native service assets vs legacy local-build helpers
- Install/uninstall for all platforms
- Config file locations
- Service management commands
- Upgrade behavior (idempotent)
- Privilege model and security notes
- Development mode

### Release configuration

- `Cargo.toml` release profile already uses fat LTO, one codegen unit, stripped symbols, and deliberately retained panic unwinding (`panic = "abort"` is not set); no UPX/packer.
- Linux GNU assets keep the ordinary `x86_64-unknown-linux-gnu`/`aarch64-unknown-linux-gnu` suffix without a `.2.17` qualifier; the `.2.17` is the `cargo zigbuild --target <target>.2.17` input qualifier for the glibc floor, not the public name.

## CI

GitHub Actions CI (`.github/workflows/ci.yml`) runs on push to `main` and
pull requests:

- **Linux**: fmt, full-workspace Clippy (`--all-targets --all-features --
  -D warnings`), and full workspace tests
- **Scripts** (`ubuntu-latest`): `shellcheck -x` over `scripts/*.sh`,
  `packaging/*.sh`, `scripts/tests/*.sh`, and `apps/gregg-gui/native/*.sh`,
  `bash scripts/tests/test-install-rerun.sh`, `bash
  scripts/test-verify-installed-daemon.sh`, and `python3 -m pytest
  scripts/tests`. All are **blocking**: the Rust gates cannot see the
  installer, the maintenance scripts, the bash regression suites, or the
  Python harness that drives the TUI test drivers, so this job is the only
  thing standing between a shell/Python regression and a release. It installs
  the Rust toolchain because one pytest case shells out to the sustained
  runner, which builds the gregg test binary first.
- **macOS**: native workspace check + native macOS collector smoke (arm64 + Intel matrix)
- **Windows** (`windows-2022`): Windows PowerShell 5.1 parse gate for
  `packaging/install.ps1` (the `pwsh` gate cannot catch PS7-only syntax such as
  ternaries), full-workspace Clippy (`--all-targets
  --all-features -- -D warnings`), all-target/all-feature workspace tests,
  release `greggd` **and** `gregg` builds (component-safety uninstall proof),
  and the bounded SCM lifecycle smoke
- **GUI** (`ubuntu-latest`, `macos-15`, `windows-2022`): the separate
  `apps/gregg-gui` workspace's `scripts/check-gui.sh` (fmt, Clippy `-D
  warnings`, tests, release build; on Linux also the separate `sni-host`
  workspace's fmt, Clippy, and tests) plus native tray exercises — a Linux
  StatusNotifierItem host under `xvfb-run` and a native Windows window/tray
  start — with Linux build/runtime dependencies (including pkg-config,
  fontconfig, and xkbcommon) installed first
- **FreeBSD**: `gregg-host` native qualification on a 14.2 VM (full `greggd` remains Linux/macOS/Windows)
- **MSRV**: full workspace test run with Rust 1.89

Release-only workflow (`.github/workflows/release-binaries.yml`) runs only on
`v*` tags and manual dispatch:

- mandatory preflight via `scripts/release-preflight.sh`: workspace/member
  version equality (including the `gregg-update`/`gregg-host` internal dependencies),
  tag points at HEAD, clean checkout, crates.io visibility for
  `gregg-protocol`/`gregg-update`/`gregg-host`/`gregg`/`greggd`; value-taking
  options accept an explicit empty argument (the workflow always passes an
  empty `--input-tag` on tag pushes) while still rejecting a missing argument;
- five jobs (Linux x86_64/aarch64 with glibc 2.17 via `cargo-zigbuild` + Zig
  installed by `scripts/release-install-zig.sh`, macOS Intel/ARM64 native,
  Windows x86_64 native) each build both binaries, run `version`/`--help`,
  a foreground `greggd` loopback smoke (`/v2/healthz` + `/v2/status`
  schema 2), hash after verification, and upload artifacts;
- assemble job validates the ten executables + ten `.sha256` stable names
  via `scripts/release-check-assets.sh` (derived from the single
  `scripts/release-targets.txt` table, which the `gregg-update` drift test
  also checks against the Rust updater constants; the staged directory must
  contain exactly that set, with any unexpected entry rejected because the
  workflow uploads `dist/*`), checks `install.sh`
  syntax, and creates/updates a **draft** GitHub Release via `gh`
  (`--clobber` on rerun, hard failure if already published), never calling
  `cargo publish`, `git tag`, or auto-publishing;
- each `.sha256` asset is exactly one ASCII LF-terminated `<hash>  <asset>`
  line; the Windows job writes it with `[System.IO.File]::WriteAllText`
  because `Set-Content` would emit CRLF and fail
  `scripts/release-check-assets.sh`.

Local default verification is the short routine loop. Documentation builds are
release-preflight work, not ordinary CI work; full workspace Clippy `-D
warnings` *is* an ordinary CI gate on both Linux and Windows. The Windows SCM
smoke is the authoritative operational proof for the native dispatcher and
service lifecycle. Ordinary CI remains read-only, nonpublishing, and artifact-free; the
tagged release workflow is the one narrow exception that may create a draft
release from prebuilt binaries.

## Build configuration

**`Cargo.toml`** (workspace root):
- Five members: `gregg-protocol`, `gregg-update`, `gregg-host`, `greggd`, `gregg`
- One shared version from `[workspace.package]` (currently `1.0.15`),
   edition 2021, MSRV 1.89
- Release profile: fat LTO, 1 codegen unit, stripped symbols, deliberately retained panic unwinding (`panic` is not `abort`)

**`deny.toml`** (cargo-deny):
- Advisory checking, license auditing, dependency bans
- Allowed licenses: MIT, Apache-2.0, Unicode-3.0, BSD-2-Clause, BSD-3-Clause, ISC, Zlib, CDLA-Permissive-2.0
- Bans: multiple versions warn (`wildcards = "allow"`)
- Sources: only crates.io (git denied)

**`rust-toolchain.toml`**:
- Pinned to `stable` channel with the `minimal` profile plus `rustfmt` and `clippy` components
