# Client (`gregg`)

`gregg` is the terminal interface. A per-user client daemon owns remote polling
for each configuration, so multiple TUI windows share one polling cycle. The
client daemon starts automatically when you run `gregg` and keeps polling after
the last window closes.

Install the client on your workstation. See [Installation](installation.md).
Each monitored host must run a reachable `greggd` instance.

## Add monitored hosts

```bash
gregg add 192.168.1.10:11310
gregg add deadpool@server.local:11310
gregg add server.local:11310 --name deadpool
gregg list
gregg refresh 30
gregg
```

`gregg add` requires an explicit port. It accepts `host:port`, `[ipv6]:port`,
`nickname@host:port`, or `http://host:port/`, including zoned IPv6 HTTP URLs
(for example `http://[fe80::1%25eth0]:11310/`). A portless bracketed IPv6 URL
reports the missing explicit port. HTTPS, host-only input, and a nickname
supplied both inline and with `--name` are rejected. The optional `default_port`
configuration setting is retained for compatibility but is not used by
`gregg add`.

Bracketed endpoint syntax is reserved for IPv6 literals. A host containing `:`
that is not a valid IPv6 literal is rejected (`web:01`) by `gregg add`,
`gregg eggpool add`, and configuration validation. IPv6 link-local zone
identifiers are supported. `gregg remove` accepts a host without a port,
including bare or bracketed IPv6 literals, and removes the matching configured
host.

Other useful commands:

```text
gregg remove HOST       Remove a configured host
gregg edit              Open the client configuration
gregg version           Print the client version
gregg update            Update this executable
gregg uninstall --dry-run  Preview removal
```

Offline hosts are polled at the configured interval and recover automatically.
A transient name-resolution failure is retried on later polls, while an invalid
static host stays a configuration error. The offline row may include the
failure category, such as `refused` or an HTTP status. A failed scheduler or
EggPool request does not change system reachability.

## Configuration

The client configuration is stored at:

- Linux: `~/.config/gregg/gregg.toml`, honoring `XDG_CONFIG_HOME`
- macOS: `~/Library/Application Support/gregg/gregg.toml`
- Windows: `%APPDATA%\gregg\gregg.toml`

`request_timeout_ms` must be between 100 and 60,000. Use `--config PATH` to
select another file where supported by the command. A relative `--config` path
is resolved against the current directory before the daemon identity and
startup paths are computed.

In the Systems pane, `Ctrl-R` is the config reload boundary. The client daemon
re-reads the file and polls immediately, and on success hot-applies changed
`refresh_seconds`, `request_timeout_ms`, `max_concurrent_requests`, EggPool and
cron timeouts, and cron cache/display depths. If the file is missing or
invalid, it keeps the last valid configuration and displays a diagnostic. In
the EggPool pane, `Ctrl-R` refreshes that pane. Commands that change the host
list or polling interval notify a running client daemon best-effort.

## Client daemon

The TUI connects to a local client daemon. One daemon serves one configuration;
different configuration paths have separate daemons. If a compatible daemon
is not running, `gregg` starts one automatically when it can confirm the local
endpoint is unused. If another or unrecognized process occupies that endpoint,
`gregg` reports the problem instead of starting a second poller. The TUI does
not poll remote hosts directly as a fallback. On Unix, when the config directory
cannot hold the primary socket or the primary path is too long, the client
daemon's endpoint and launch lock fall back to fixed `/tmp` rather than
`TMPDIR`, so a service-managed daemon and an operator CLI agree.

Manage the daemon directly when needed:

```text
gregg daemon run       Run in the foreground
gregg daemon status    Check the daemon for this config
gregg daemon stop      Stop it
gregg daemon restart   Restart it and check readiness
```

`gregg daemon status` exits zero only when an identified daemon for this
config is running, including an owned daemon that speaks an older local
protocol. It exits `4` when no daemon is running (definite absence) and `6`
when the probe cannot determine the state (a foreign peer, handshake timeout,
disconnect, malformed frame, or permission-denied connect). `gregg daemon stop`
also stops an owned daemon across a local-protocol mismatch, but refuses a
daemon that belongs to another config. It waits for shutdown only on the
endpoint that actually answered, so a stale socket file left at an unused
fallback location cannot make a successful stop or restart report failure. The
bootstrap installers treat an
uncertain status probe as fail-closed: they abort without replacing the binary
and print the status exit and retry command.

To keep the client daemon running when no TUI is open, register a user startup
entry:

```text
gregg daemon startup install
gregg daemon startup status
gregg daemon startup instructions
gregg daemon startup remove
```

The entry is per-user. Linux uses user systemd when available and otherwise a
managed user crontab; macOS uses a LaunchAgent; Windows uses the current user's
Startup folder. A root or Administrator install does not register startup for
another user; on Windows an Administrator same-scope `gregg` replacement still
stops and restarts a running client daemon around the binary replacement. Startup registration is optional because running `gregg` starts
the daemon on demand. `gregg daemon startup install` exits nonzero and prints
the manual instructions when registration fails, and `gregg daemon startup
instructions` prints the complete unit or plist body to save with executable,
config, and artifact paths quoted in its manual commands. `gregg daemon
startup status` and `remove` inspect every startup method available on this OS
(including both user systemd and managed cron on Linux), report each entry, and
continue removing the rest if one method fails. Installing an owned artifact
requires the exact rendered `daemon run` argument shape; a different command
with the same executable is not treated as owned, and removal still attempts
the remaining steps and reports the first error. A cron install verifies the
written table before reporting success, and a config path containing a newline
fails loudly rather than writing a block that cannot be parsed back. On Linux
the systemd user unit
lives under `$XDG_CONFIG_HOME/systemd/user/` (default
`~/.config/systemd/user/`). Installing a second config merges its managed cron
block beside the first config's known Gregg block and any unrelated jobs.
Managed blocks use strict two-line parsing matched by executable/config path
equivalence; a marker owns only its announced managed command, an orphaned or
edited marker never removes or suppresses an unrelated job, and installing
over an existing exact owned command does not duplicate it. Unrelated crontab
lines keep their original LF/CRLF line endings and trailing blank lines
byte-for-byte when Gregg merges or removes its block.

`gregg update` updates the exact executable you invoked. It prepares and
verifies the replacement before stopping a running client daemon, then stops
the identified daemon, replaces the binary, and relaunches that exact new
executable while holding the launch lock across the whole stop-replace-relaunch
window. Once the candidate is ready it re-checks the config's daemon under the
lock: a status-probe failure is reported rather than treated as "not running",
a daemon started during preparation is stopped and relaunched, and a daemon
stopped during preparation is left stopped. If relaunch fails, it reports that
the binary was updated and gives a retry command.

`gregg uninstall --dry-run` previews the executable, daemon, and every startup
entry that would be removed. Uninstall preserves configuration by default. Add
`--purge` to remove the client configuration as well. It removes only the
invoked client executable and does not remove a sibling `greggd` binary.
Before stopping the daemon or removing startup entries it probes the
executable directory, the configuration directory when `--purge` would remove
the config, and each owned startup entry's directory; a permission failure
leaves the running installation untouched.

## EggPool

The optional EggPool pane uses one configured endpoint:

```text
gregg eggpool add pool.local:11300
gregg eggpool add pool.local:11300 --api-key-env EGGPOOL_API_KEY
```

Use `--https` for TLS and `--replace` to change an existing endpoint. The
configuration stores the environment variable name, not the API key. Omit the
`[eggpool]` configuration to disable the pane and its network activity.
`gregg eggpool list` is read-only; only `add` and `remove` are treated as
configuration mutations that notify a running client daemon.

The pane reads periodized metrics from `/api/stats/summary` and service health
separately from EggPool's schema-version-1 `/api/status`. Statistics include
accounted tokens, provider cache-read share, output tokens per second, and
average TTFT for `1h`, `24h`, `7d`, or `30d`. They require EggPool's dashboard
routes. The health route remains authenticated even when the dashboard is
public, so health may report authentication required while metrics remain
available. Older EggPool versions without the health route still provide
metrics when supported. Opening the EggPool pane (including the first
document of an EggPool-only configuration or a reload that switches into it)
activates the shared polling worker; closing the pane or removing the
EggPool entry deactivates it. `Ctrl-R` refreshes the active pane. The footer's
`Updated for ...` age is computed from the success result's event instant and
refreshes when the displayed age advances, even if no new result arrives.

## Scheduled-job view

Press `c` to open scheduled-job details for the selected host. Use
`Shift-J` and `Shift-K` to select a job. The summary updates every 30 seconds;
run history is fetched when it changes. The client daemon keeps a bounded,
memory-only history cache, which is lost when that daemon restarts. In both the TUI and the optional desktop
GUI, scheduler jobs are selected by the exact remote job name while the
displayed label may be truncated or escaped, so long, same-prefix, or
control-bearing names keep distinct selection and records. Only the displayed
text is sanitized, never the stored selection identity.

A daemon that does not support the scheduler routes is shown as unsupported,
not offline. Scheduler read failures keep the last data and mark it stale.
Load-gate rows state the actual comparison (`>` or `<=`) between the observed
load and the threshold, and a missing reading is shown as unavailable.
Schedules use the remote host's local time. Run timestamps are UTC because the
remote timezone is not reported. Remote command output and displayed job labels are escaped before they are
displayed. Anyone who can reach a daemon listener can read its scheduler
history, so keep the listener on a trusted network. See [Daemon](daemon.md#scheduled-maintenance)
and [Display](display.md) for details.

## Optional live telemetry

The client displays CPU frequency, disk throughput, and network throughput when
the daemon and host provide them. These are best-effort measurements. CPU
frequency is the current OS-reported value, not the base or maximum frequency.
Disk and network rates are byte rates. Missing values remain unavailable
instead of being presented as zero. See [Display](display.md).
