# Native exercises for the GUI

> Historical source and evidence from draft #4 (70223e3, CI 40215718703). The forward-port uses current Gregg main; prior measurements and desktop acceptance do not qualify this candidate. Native packaging and interactive acceptance remain outstanding.

Current stacked native Linux exercise runs three passes under `linux-tray.sh`: `with-host` (a counts-only tooltip that must not name a host, a `Quit Gregg`-only native context menu, and the pulldown's `pulldown=placed` position), `no-host`, and `watcher-lifecycle` (a watcher-owned but host-unregistered session and two host registration/disappearance cycles; it requires a new live D-Bus tray item on each host reappearance and opens the fallback without the explicit panel flag). This remains a headless native exercise, not visible desktop acceptance.


These are the helpers the `gui` CI job runs against the **built** GUI. They
are not part of the GUI's own Cargo workspace: the GUI is a separate workspace
with its own lockfile, and everything here is test scaffolding rather than
product code.

| Path | What it is |
| --- | --- |
| `sni-host/` | A Rust helper crate that acts as a real **StatusNotifierItem host** on a D-Bus session bus, so the GUI's Linux system tray can be exercised for real. It is its own Cargo workspace (`[workspace]` in its `Cargo.toml`), so it never becomes a member of `apps/gregg-gui`; `scripts/check-gui.sh` runs its format, Clippy and tests on Linux. |
| `linux-tray.sh` | The Linux driver: starts the repository's fleet fixture, writes a Gregg configuration that points at it, and runs `sni-host` in three modes — `with-host` (a tray host is present), `no-host` (no host on the bus) and `watcher-lifecycle` (a watcher name with no registered host, then two host registration/disappearance cycles). |
| `windows-tray.ps1` | The Windows driver: proves the **core** client-daemon launch path with the CLI, then starts the GUI, waits for its `tray=` startup line, proves a **native top-level window** was created for that process, and checks that the GUI and its client daemon are still running. |

## Why a real tray host is needed

Slint 1.18 implements the Linux system tray with the `ksni` crate, and `ksni`
is a StatusNotifierItem **client**. A client needs a StatusNotifierItem
**host** — on a real desktop that is the panel. A headless CI runner has none,
so without a host Slint silently has no tray at all, and a green build would
say nothing about the tray.

`apps/gregg-gui/native/sni-host` is that host. It owns
`org.kde.StatusNotifierWatcher` (the GUI's own Linux probe asks the session bus
whether that name has an owner) and serves the
`org.kde.StatusNotifierWatcher` interface at `/StatusNotifierWatcher`.

**The order matters.** `ksni` registers once when the tray is created and
gives up if no watcher answers then, so the host has to exist *before* the GUI
starts. Each of the three passes therefore runs under its own
`dbus-run-session`, so the `no-host` pass is guaranteed to find an unowned
watcher name and the `watcher-lifecycle` pass starts from a clean bus.

## What the Linux exercise asserts

With a tray host present (`--mode with-host`):

- the GUI prints `gregg-gui: tray=available`;
- the GUI registers a StatusNotifierItem, and the watcher's own
  `RegisteredStatusNotifierItems` property lists it;
- the item's `ToolTip` carries the live fleet **counts** (not the placeholder)
  and must **not** name the configured host;
- the native context menu is the context menu and carries exactly `Quit Gregg`
  with no other entry (the exercise compares the whole label list for equality,
  not a substring; the tray's click opens the pulldown, and the menu carries no
  launcher entries);
- the item has an icon and a menu;
- the GUI's `pulldown=placed` line puts the pulldown inside the work area it
  reported;
- the GUI is still running.

With **no** tray host present (`--mode no-host`):

- the GUI prints `gregg-gui: tray=unavailable`;
- the fallback window opens without the explicit panel flag;
- the GUI is still running three seconds later: a desktop with no tray is a
  degraded desktop, not a dead one.

In the watcher-lifecycle pass (`--mode watcher-lifecycle`) the helper owns
`org.kde.StatusNotifierWatcher` with no registered host, then runs two host
registration/disappearance cycles:

- with the watcher name owned but no registered host, the GUI reports
  `tray=unavailable`, opens its fallback without the explicit panel flag and
  registers no item;
- on each host reappearance it reports `tray=available` and registers a
  **new** live D-Bus tray item (the previous item is never reused);
- on each host disappearance it reports `tray=unavailable` again.

## What the Windows exercise asserts

- the **core** client-daemon launch works on Windows: `gregg daemon restart`
  takes the launch lock, spawns a daemon and waits for it to answer;
  `gregg daemon status` identifies that daemon through the daemon's own local
  protocol handshake, never through a process name; and `gregg daemon stop`
  releases it. This is the path the **terminal client** takes, and it is
  checked *before* the GUI starts, so the GUI is not what proves it;
- the GUI starts and prints its `tray=` startup line;
- the GUI created a **native top-level window**, proved by enumerating the
  process's windows with `EnumWindows` and matching the window's process id;
- the GUI process is still alive afterwards;
- the per-config client daemon the GUI launched is running, identified through
  the daemon's own local protocol handshake (`gregg daemon status`), not
  through a process name;
- the fleet fixture served at least one request, so the daemon really polls
  the remote rather than merely being alive.

The core-launch daemon is **stopped again** before the GUI starts, so the GUI
finds a genuinely absent endpoint and has to launch a daemon of its own. That
keeps the "the fixture served a request" check a proof about the GUI's own
daemon rather than about the one the CLI started.

> The core-launch check exists because it is exactly the path the Windows
> launch-lock defect broke: the lock's path was derived from the endpoint, and
> on Windows the endpoint is a named pipe, so the lock lived in the pipe
> *device* namespace, where no file can exist. The launcher therefore failed
> before it ever spawned a daemon — for the GUI *and* for the terminal client.

## What the Windows exercise does NOT assert

It does **not** assert that a notification-area (system tray) icon was
rendered. The GitHub-hosted Windows runner executes the agent as a service in
session 0: there is no interactive desktop and no `explorer.exe` shell, so
there is no notification area to put an icon in, and nothing there can be
observed. The script reports which `tray=` value the GUI printed and asserts
only that the tray start did not take the process down. A green Windows run is
evidence that the tray start path runs and that a native window was really
created — it is **not** evidence that the icon appears in a real desktop's
notification area.

## Running them by hand

```bash
# Build what they exercise.
cargo build --manifest-path apps/gregg-gui/Cargo.toml --release
cargo build --release -p gregg
cargo build --release --manifest-path apps/gregg-gui/native/sni-host/Cargo.toml

# Linux: a display and a session bus are both required.
xvfb-run -a bash apps/gregg-gui/native/linux-tray.sh \
  --gui "$PWD/apps/gregg-gui/target/release/gregg-gui" \
  --gregg "$PWD/target/release/gregg" \
  --helper "$PWD/apps/gregg-gui/native/sni-host/target/release/sni-host"

# Windows:
pwsh -File apps/gregg-gui/native/windows-tray.ps1 \
  -GuiPath "$PWD/apps/gregg-gui/target/release/gregg-gui.exe" \
  -GreggPath "$PWD/target/release/gregg.exe"
```

Both drivers fail loudly rather than skipping: a missing display, a missing
session bus, a missing fixture, or a missing fleet port is an error, not a
quiet pass.
