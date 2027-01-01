# greggd

[![Crates.io](https://img.shields.io/crates/v/greggd.svg)](https://crates.io/crates/greggd)
[![Docs.rs](https://docs.rs/greggd/badge.svg)](https://docs.rs/greggd)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A lightweight metrics daemon for Linux, macOS, and Windows. `greggd` collects
host telemetry and serves a read-only JSON API on port `11310` by default.

## Install

Prebuilt release binaries are recommended. Linux or macOS:

```sh
curl -fsSL https://github.com/eggstack/gregg/releases/latest/download/install.sh \
  | sudo bash -s -- greggd
```

For a source install, use Rust 1.89 or newer:

```sh
cargo install greggd --locked
```

See the [installation guide](https://github.com/eggstack/gregg/blob/main/docs/installation.md)
for Windows, platform options, updates, and uninstall instructions.

## Run

```sh
greggd run
greggd status
greggd configprint
```

`greggd run` stays in the foreground. Use `greggd run --config PATH` to select
a configuration file. The default config paths and service setup are described
in the [daemon guide](https://github.com/eggstack/gregg/blob/main/docs/daemon.md).

For automatic startup on Unix, use `greggd startup install`; cron startup preserves unrelated entries byte-for-byte (including LF/CRLF line terminators and trailing blank lines) and reports a non-UTF-8 crontab instead of rewriting it. On Windows, the
PowerShell installer registers the service when run as Administrator. The
Windows `greggd startup install` command reports service state but does not
create the registration.

## Scheduled jobs

Optional `[[jobs]]` entries run local commands on five-field cron schedules.
Commands are argv arrays and run without an implicit shell. Job names are
limited to 96 characters, 128 UTF-8 bytes, and 128 JSON-escaped bytes; schedules
to 128 bytes (raw and JSON-escaped). When both day fields are explicit, either may match; a
wildcard day field restricts by intersection, and calendar-impossible
schedules are rejected before startup. Jobs run as the daemon's OS user, one at
a time. Load gates are supported on Unix; Windows supports time-based jobs
only, and a pending load gate is refreshed every tick so deferred state and
retry countdowns reflect the current reading. A running row keeps the admission
gate that launched it, and an expired occurrence publishes the reading that
decided expiry. On systemd, a config whose resolved directory differs from the standard
config directory (including a symlinked default config) renders a unit with
writable resolved config and `/tmp` paths; a normal default config stays the
packaged unit byte-for-byte.

Scheduler history is kept in memory and may include bounded command output. The
HTTP listener is unauthenticated, so any host that can reach it can read that
output. Keep the listener on a trusted network and do not include credentials
in command arguments or output. See the
[daemon guide](https://github.com/eggstack/gregg/blob/main/docs/daemon.md#scheduled-maintenance)
for configuration and limits.

## API and security

The API is read-only. See the
[HTTP API guide](https://github.com/eggstack/gregg/blob/main/docs/api.md) for
routes and optional telemetry. The daemon has no TLS or authentication and is
not intended for public Internet exposure. See the project's
[security guidance](https://github.com/eggstack/gregg/blob/main/SECURITY.md).

## License

MIT
