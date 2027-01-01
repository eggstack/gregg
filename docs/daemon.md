# Daemon (`greggd`)

Install `greggd` on each machine you want to monitor. It collects local system
metrics and serves a read-only HTTP API on port `11310` by default. See
[Installation](installation.md) for installation options and
[HTTP API](api.md) for routes and telemetry.

## Configuration

Default configuration paths:

| Platform | Path |
| --- | --- |
| Linux | `/etc/gregg/greggd.toml` |
| macOS | `/Library/Application Support/gregg/greggd.toml` |
| Windows | `%ProgramData%\gregg\greggd.toml` |

A minimal configuration is:

```toml
name = "greggd"
host = "0.0.0.0"
port = 11310
sample_interval_ms = 1000
stale_after_ms = 10000
```

Override the file path with `greggd run --config PATH`; a relative path,
including a bare filename, is resolved from the current directory when the
process starts and then made absolute so the daemon, config mutations, and
startup artifacts keep one spelling. The default
bind address accepts connections from reachable network interfaces. Use
`greggd host 127.0.0.1` to restrict the listener to this machine, for example
when access is through an SSH tunnel. Config changes apply after the daemon is
restarted.

## Scheduled maintenance

Scheduled jobs are optional. They use five-field local cron schedules and run
commands as direct argv arrays, without an implicit shell. Job names are limited
to 96 characters, 128 UTF-8 bytes, and 128 JSON-escaped bytes. For example:

```toml
allow_privileged_jobs = false
scheduler_history_limit = 5

[[jobs]]
name = "refresh-index"
schedule = "15 */6 * * *"
command = ["/usr/local/bin/refresh-index"]
working_dir = "/home/user/projects"

[[jobs]]
name = "weekly-cleanup"
schedule = "0 3 * * 0"
command = ["/usr/local/bin/cleanup", "--deep"]
max_load = 8.0
load_window = "15m"
retry_interval_ms = 300000
max_wait_ms = 86400000
```

Schedules accept numeric fields with lists, ranges, wildcards, and steps, and
are limited to 128 UTF-8 bytes (and 128 JSON-escaped bytes). Weekday values are
`0` through `6`, with Sunday as `0`. The aliases `@hourly`, `@daily`, `@weekly`,
and `@monthly` are supported. When both day-of-month and day-of-week are
explicit non-wildcard fields, either may match; a wildcard day field (including
`*/n`) restricts the date by intersection. Impossible calendar schedules are
rejected before the daemon starts.

Schedules use the daemon host's local civil time. A time skipped by a
spring-forward clock change is skipped; both instances of a repeated fall-back
time run in order. Missed jobs are not replayed after a daemon restart. Wall
clock changes are reconciled within about a minute; a forward jump that folds
several missed occurrences into one publishes `coalesced`, and a blocked load
retry reprojects its published countdown from the current wall clock while its
monotonic deadline stays fixed. Load retries and maximum waits use monotonic
time.

Commands are executed directly. To use shell syntax, include a shell explicitly
in the argv, such as `["/bin/sh", "-c", "command"]`. Jobs inherit the daemon's
OS identity. On Unix, a daemon running as root refuses configured jobs unless
`allow_privileged_jobs = true` is set. This option does not change the process
identity or service sandbox. The standard Linux service runs as the `greggd`
user and generally cannot access a developer's home directory. Windows supports
time-based schedules but not load gates.

The scheduler runs at most one command at a time. Load-gated jobs defer when
load is high or unavailable, retry every five minutes by default, and wait up
to 24 hours by default. Retry intervals range from 10 seconds to one hour;
maximum wait is at most seven days, and the retry interval cannot exceed it.
Load thresholds are inclusive. Repeated occurrences coalesce while a job is
pending, and every scheduler tick refreshes each pending gate so a deferred job
reports the actual relation (`>` or `<=`) and a future retry countdown rather
than a stale elapsed retry. A future load-retry deadline remains a wake deadline
even while another job holds the single child slot; only an elapsed retry is
skipped so the loop cannot spin. A running job keeps the admission gate that
launched it (`start load15m ...`) while other rows label a retained gate as
`last gate ...`, an expired occurrence publishes the reading that decided
expiry, and a job waiting only for the child slot is reported as slot-waiting,
not load-delayed. A nonzero command exit
is recorded but not retried until the next scheduled occurrence. Load windows
are `1m`, `5m`, or `15m`, with `15m` as the default. See the configuration
example above for optional load settings.

### Scheduler history and security

Scheduler state is available through two read-only routes:

```text
GET/HEAD /v2/scheduler
GET/HEAD /v2/scheduler/history
```

A daemon with no jobs returns a valid empty document. Older daemons that do not
provide these routes return 404; the Gregg client treats this as unsupported,
not as a host failure.

History is memory-only and is cleared when the daemon restarts. The
`scheduler_history_limit` setting retains up to 10 terminal records per job. It
defaults to `5`; set it to `0` to disable record retention while keeping live
job state. Retained records include bounded stdout and stderr tails, keeping the newest
bytes within the published escaped-byte budget. Output is captured only when
history retention is enabled. With retention set to `0`,
terminal sequence numbers still advance but `history_revision` stays unchanged. The direct command's exit is
the end of a run; output from background descendants may not be captured.

> **Scheduler output is not private.** The daemon listener has no authentication
> or TLS. Anyone who can reach it can read retained command output, though
> command arguments and working directories are not published. Keep the
> listener on a trusted network and do not put credentials in command arguments
> or output.

## Running and managing the daemon

```text
greggd run                 Run in the foreground
greggd status              Show version, bind address, health, and startup state
greggd configprint         Print the configured bind address
greggd croncheck           Start only if the health endpoint refuses connections
greggd stop                Stop the local daemon
greggd restart             Restart the daemon
greggd update              Update the installed executable
greggd uninstall --dry-run Preview removal
```

`greggd run` stays in the foreground. It does not daemonize itself. `status`,
`configprint`, and `croncheck` are bounded diagnostic commands. `croncheck` is
intended for cron or other supervisors without readiness checks: it starts the
daemon only when a connection is refused. A responding but invalid or
unrecognized service is not replaced.

Register automatic startup with:

```text
greggd startup install
greggd startup instructions
```

Use `gregg daemon startup status` to inspect the client daemon's per-user
startup entries.

On Linux, the default is systemd when it is running and cron otherwise. macOS
uses launchd. Systemd and launchd registration require elevated privileges and
the binary at `/usr/local/bin/greggd`; they do not fall back to cron on a
permission error. The selected config path is validated before any unit or
plist is written; systemd rejects a non-UTF-8 path and launchd rejects a path
with XML-invalid control characters. A normal `/etc/gregg/greggd.toml`
renders the packaged hardened unit byte-for-byte; a config whose resolved
directory differs from the standard config directory (including a symlinked
default config) gets writable paths for its resolved config directory and
`/tmp` (with `PrivateTmp=false`, and `ProtectHome=false` for home paths) so the
control socket and config remain usable. A Linux systemd install ensures the
`greggd` system group
exists before creating the `greggd` user or writing the unit. Cron registration can run without root and preserves
unrelated crontab entries (a table that is not valid UTF-8 is reported
instead of being rewritten); managed cron entries are matched across all managed
blocks by exact marker and command with path equivalence, and paths containing
spaces, single quotes, percent signs, dollar signs, or XML metacharacters
round-trip safely through systemd, launchd, and cron ownership parsing; a cron
install verifies the selected configuration exists before rewriting the
crontab. Use
`greggd startup instructions` to see the
commands for your host; they quote the selected executable and explicit
`--config` path. On Windows, the PowerShell installer registers the SCM
service when run as Administrator. `greggd startup install` on Windows reports
service state and does not create the registration. On Windows, an SCM
access-denied failure is reported as a permission failure (exit code `4`).
Gregg does not invoke `sudo` itself.

## Updating and uninstalling

`greggd update` updates the exact executable that was invoked. It verifies the
candidate before replacing the binary and restarts only a daemon that was
running under an owned startup registration or direct run. A stopped daemon
remains stopped. For systemd and launchd, the update re-observes the owned
unit's ownership and activity after preparation instead of inferring state from
the selected endpoint; a unit that stopped during preparation is not restarted.
On Windows the SCM registration is re-queried immediately
before quiescence and replacement: an owned registration that becomes foreign
or unreadable during preparation fails before any mutation, and a service that
stopped during the update is not restarted. If activation fails after
replacement, the command reports that state and prints a retry command that
quotes the executable and any explicit config path (naming an Administrator
terminal on Windows).

Use `greggd uninstall --dry-run` to preview the executable and startup
integration that would be removed. Uninstall preserves configuration by
default. Add `--purge` to remove the resolved daemon configuration and, on
macOS, the daemon log (the log directory is permission-preflighted before
teardown). Only startup entries that target the exact executable
are removed; foreign or ambiguous entries are preserved. Uninstall checks
permissions before teardown and re-probes the endpoint immediately before
deleting the executable, even after a direct stop. Only an explicitly refused
connection proves the endpoint is absent; a timeout, failed probe, or foreign
peer blocks deletion. If a running daemon cannot be confidently stopped,
uninstall refuses to delete its executable. Permission retry hints quote the
executable and any explicit config path and preserve `--purge`.

## Network and telemetry

The daemon's HTTP API is unauthenticated and has no TLS. Do not expose it to the
public Internet. Restrict access with your network firewall or bind to localhost
and use a secure tunnel. No firewall rules are created automatically.

Collectors use native operating-system interfaces. Optional CPU-frequency,
disk-I/O, and network telemetry is best-effort. Missing or unsupported values
are not fabricated, and optional telemetry does not make an otherwise valid
core sample unavailable. See [HTTP API](api.md) for field behavior and
[Security](../SECURITY.md) for the project's security guidance.
