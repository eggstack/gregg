# gregg

[![Crates.io](https://img.shields.io/crates/v/gregg.svg)](https://crates.io/crates/gregg)
[![Docs.rs](https://docs.rs/gregg/badge.svg)](https://docs.rs/gregg)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Downloads](https://img.shields.io/crates/d/gregg.svg)](https://crates.io/crates/gregg)

Gregg is a keyboard-driven terminal monitor for CPU, memory, swap, load, disks,
and optional live I/O across multiple machines.

Each monitored machine runs `greggd`, which serves a read-only JSON API. Your
workstation runs `gregg`, the terminal interface, and a per-user client daemon
that polls your configured machines. Multiple TUI windows share that polling.

An optional [desktop tray frontend](apps/gregg-gui/README.md) opens a compact
status panel with grouped keyboard-accessible actions and explicit live/stale
connection status. It uses the same local client daemon. It is a source-build
preview, not part of the packaged release.

## Quickstart

### 1. Install `greggd` on each machine to monitor

Linux or macOS, for a system install with automatic startup:

```bash
curl -fsSL https://github.com/eggstack/gregg/releases/latest/download/install.sh \
  | sudo bash -s -- greggd
```

Windows PowerShell, run as Administrator to register the Windows service:

```powershell
$installer = Join-Path $env:TEMP 'gregg-install.ps1'
Invoke-WebRequest 'https://github.com/eggstack/gregg/releases/latest/download/install.ps1' -OutFile $installer
& $installer -Component Greggd
```

A non-Administrator Windows install is user-local and does not register a
system service. Rerunning the installer at the same scope (Administrator or
user-local) replaces that component in place; a `gregg` replacement stops and
restarts an owned client daemon around the copy. Check the daemon from its host:

```bash
curl -fsS http://127.0.0.1:11310/v2/healthz
```

In Windows PowerShell, run:

```powershell
Invoke-RestMethod http://127.0.0.1:11310/v2/healthz
```

### 2. Install `gregg` on your workstation

Linux or macOS:

```bash
curl -fsSL https://github.com/eggstack/gregg/releases/latest/download/install.sh \
  | bash -s -- gregg
```

If the installer says `~/.local/bin` is not on your current `PATH`, run the
printed `export` command in that shell. The installer can also add the path to
supported shell profiles for future shells.

Windows PowerShell:

```powershell
$installer = Join-Path $env:TEMP 'gregg-install.ps1'
Invoke-WebRequest 'https://github.com/eggstack/gregg/releases/latest/download/install.ps1' -OutFile $installer
& $installer -Component Gregg
```

Prebuilt installs need no compiler. Source installs require Rust 1.89 or newer:

```bash
cargo install gregg --locked
cargo install greggd --locked
```

See [Installation](docs/installation.md) for platform details, version pinning,
direct downloads, and uninstall instructions.

### 3. Add monitored machines and open the TUI

```bash
gregg add 192.168.1.10:11310
gregg add deadpool@192.168.1.11:11310
gregg
```

`gregg add` requires an explicit port and accepts `host:port`, `[ipv6]:port`,
`nickname@host:port`, or `http://host:port/`. HTTPS is not supported.
`gregg remove` accepts a host without a port, including bracketed IPv6.

## Navigation

- `j` / `k` or arrow keys: select a machine
- `h` / `l`: switch panes
- `v`: toggle normal and condensed layouts
- `d`: expand drive details
- `n`: expand network details
- `c`: expand scheduled-job details when the daemon supports them
- `Shift-J` / `Shift-K`: select a scheduled job
- `PageDown` / `PageUp`, `f` / `b`, or `Ctrl-D` / `Ctrl-U`: page through the machine list
- `Ctrl-R`: reload the Systems config, or refresh the active pane

See [Display](docs/display.md) for metric rows, compact layout, offline status,
and scheduled-job rendering.

## Useful commands

```text
gregg list                         List configured machines
gregg remove 192.168.1.10          Remove a machine by host
gregg refresh 30                   Set the polling interval in seconds
gregg edit                         Edit the client configuration
gregg update                       Update this client
gregg uninstall --dry-run          Preview removal

greggd status                      Check local daemon health and startup state
greggd startup install             Register Unix startup, report Windows service state
greggd restart                     Restart the daemon
greggd update                      Update the daemon
greggd uninstall --dry-run         Preview removal
```

`gregg update` and `greggd update` replace the exact executable that was invoked
after preparing and verifying the replacement; `gregg update` then probes the
client daemon under the launch lock, stops it if running, replaces the binary,
and relaunches that exact path only if the daemon was running. `uninstall --dry-run` previews the executable, daemon, and startup entry that
would be removed, and preflights the executable, `--purge` configuration, and
owned startup-entry directories before stopping anything. `gregg daemon status`
exits zero only when this config's client daemon is running, `4` for definite
absence, and `6` when a foreign or unreadable endpoint makes the state
uncertain; the installers fail closed on an uncertain probe instead of
treating it as stopped.

The client daemon starts automatically when you run `gregg`. To keep it running
when no TUI is open, use `gregg daemon startup install` (a failed registration
exits nonzero and prints the manual steps). Client startup is
always per-user. The monitored `greggd` daemon can be installed as a system
service; on systemd hosts, `greggd startup install` renders a hardened unit for
the selected `--config` path, including configurations outside `/etc/gregg`.
See [Client](docs/client.md) and [Daemon](docs/daemon.md).

## Optional features

The TUI can show best-effort CPU frequency, disk throughput, and network
throughput when the host and daemon provide them. Missing telemetry is left
unavailable rather than shown as zero. Older daemons remain usable.

Optional `greggd` scheduled jobs run local maintenance commands from cron
schedules. The client can display their state and recent output, including the
actual load reading that admitted a running job or decided an expiry and
load-delayed retry countdowns that advance on time even while another job holds
the slot. Scheduler
output is available to any client that can reach the unauthenticated daemon
listener, so keep that listener on a trusted network. See [Daemon](docs/daemon.md).

The optional EggPool pane displays periodized usage metrics and separate
service-health information; opening the pane activates its shared polling
worker and closing it deactivates the worker. See [Client](docs/client.md#eggpool).

## Supported release targets

| Platform | Architecture | Release asset target |
| --- | --- | --- |
| Linux | x86-64 | `x86_64-unknown-linux-gnu` |
| Linux | ARM64 | `aarch64-unknown-linux-gnu` |
| macOS | Intel | `x86_64-apple-darwin` |
| macOS | Apple Silicon | `aarch64-apple-darwin` |
| Windows | x86-64 | `x86_64-pc-windows-msvc.exe` |

Linux release binaries target glibc 2.17. macOS binaries are unsigned and may
need Gatekeeper approval. Linux ARMv7 and Windows ARM64 use the Cargo fallback
when Rust is available.

## Documentation

- [Installation](docs/installation.md): install, update, and uninstall
- [Client](docs/client.md): endpoints, client daemon, EggPool, and scheduler views
- [Daemon](docs/daemon.md): configuration, startup, scheduled jobs, and security
- [Display](docs/display.md): TUI behavior and layout
- [HTTP API](docs/api.md): daemon endpoints and telemetry
- [Development](docs/development.md): local builds and packaging helpers

## Security

The daemon is intended for private networks. It has no TLS or authentication and
is not hardened for public Internet exposure. See [Security](SECURITY.md).

## Contributing and license

See [CONTRIBUTING.md](CONTRIBUTING.md). Gregg is licensed under the [MIT
License](LICENSE).
