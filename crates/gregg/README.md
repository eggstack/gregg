# gregg

[![Crates.io](https://img.shields.io/crates/v/gregg.svg)](https://crates.io/crates/gregg)
[![Docs.rs](https://docs.rs/gregg/badge.svg)](https://docs.rs/gregg)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A keyboard-driven terminal monitor for system metrics across multiple hosts.
Each monitored host needs a reachable `greggd` daemon. The `gregg` client polls
through a per-user client daemon, so multiple TUI windows share one polling
cycle.

## Install

Prebuilt releases are recommended and do not require Rust. Linux or macOS:

```sh
curl -fsSL https://github.com/eggstack/gregg/releases/latest/download/install.sh \
  | bash -s -- gregg
```

For a source install, use Rust 1.89 or newer:

```sh
cargo install gregg --locked
```

See the [installation guide](https://github.com/eggstack/gregg/blob/main/docs/installation.md)
for Windows, other platforms, updates, and uninstall instructions.

## Start monitoring

```sh
gregg add 192.168.1.10:11310
gregg add deadpool@server.local:11310
gregg
```

`gregg add` requires an explicit port. It accepts `host:port`, `[ipv6]:port`,
`nickname@host:port`, and `http://host:port/`, including zoned IPv6 HTTP URLs
(a portless bracketed IPv6 URL reports the missing explicit port). HTTPS is not
supported. `gregg remove` accepts a host without a port, including bracketed
IPv6.

## Navigation

| Key | Action |
| --- | --- |
| `j` / Down, `k` / Up | Select a host |
| `h` / Left, `l` / Right | Switch panes |
| `v` | Toggle normal and condensed layouts |
| `d` | Expand drive details |
| `n` | Expand network details |
| `c` | Expand scheduled-job details when supported |
| `Ctrl-R` | Reload the Systems config or refresh the active pane |

The client daemon starts on demand and continues polling after the last TUI
window closes. On Unix, when the configuration directory cannot hold the primary
socket or the primary path is too long, the endpoint and launch lock fall back to
fixed `/tmp` rather than `TMPDIR`. `gregg daemon status` exits zero only when this config's daemon
is identified as running, `4` for definite absence, and `6` when the probe is
uncertain (a foreign peer, timeout, disconnect, malformed frame, or
permission-denied connect); the bootstrap installers fail closed on an
uncertain probe rather than replacing a binary behind a possibly running
daemon. `gregg daemon stop` handles an owned older-protocol daemon across the
mismatch while refusing another config's daemon, and waits only on the endpoint
that actually answered so a stale socket at an unused fallback cannot make a
successful stop or restart report failure. It does not
fall back to polling directly if it cannot connect. `gregg daemon startup
install` registers the per-user startup entry and exits nonzero with manual
instructions if registration fails; `gregg daemon startup instructions` prints
the complete unit or plist body, and `gregg daemon startup status`/`remove`
inspect every startup method available on the host. The installer verifies the
artifact it wrote before reporting success, and removal attempts every
remaining step before returning the first failure. Condensed offline rows keep
distinct names and failure categories at narrow widths, and the EggPool footer
age advances with the success event instant. Opening the EggPool pane (including
an EggPool-only configuration's first document or a reload that switches into
the pane) activates the shared polling worker, and closing the pane or removing
the EggPool entry deactivates it. In the Systems pane, `Ctrl-R`
hot-applies changed polling, timeout, concurrency, and cron cache depth
settings.
See the [client guide](https://github.com/eggstack/gregg/blob/main/docs/client.md)
for configuration, EggPool, and daemon management.

## Security

The `greggd` HTTP listener has no TLS or authentication and is intended for
trusted private networks. See the project's [security guidance](https://github.com/eggstack/gregg/blob/main/SECURITY.md).

## License

MIT

The optional [Gregg tray frontend](../../apps/gregg-gui/README.md) uses this client executable for its shared local daemon. It does not poll monitored systems independently.
