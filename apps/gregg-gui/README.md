# gregg-gui — the optional Slint desktop frontend

> Historical source and evidence from draft #4 (70223e3, CI 40215718703). The forward-port uses current Gregg main; prior measurements and desktop acceptance do not qualify this candidate. Native packaging and interactive acceptance remain outstanding.

Current lifecycle: the tray click, Esc and explicit close use the same dismissal state. Hidden panels release detailed display intents; an unavailable tray opens a fallback window that never closes just because focus moves. On Linux, watcher ownership alone does not prove a registered tray host. A bounded dedicated Linux probe worker checks the host initially and every five seconds using a reusable session connection, recreates the tray on return, and restores the fallback if the host disappears. A failed or timed-out probe discards the connection before its next check. Native acceptance is pending.

On macOS, a tray click samples the cursor at callback time, selects its actual screen, and uses the screen's visible frame in logical points. This is a click-relative approximation, not the native icon rectangle. The notch follows the sampled click, clamped within the panel. Display/work-area changes discard the saved click and fall back to the current monitor. A deliberate drag saves a relative offset; the conditional Reset control clears it and returns to the default anchor. Windows and Linux retain the documented approximate monitor-corner fallback (Wayland may leave placement to the compositor). Native click, mixed-DPI desktop and full-screen menu-bar acceptance remain pending.


The compact pulldown groups view and host actions from utilities in two short rows. Its header identifies the current daemon state: Live means an attached daemon has supplied a current snapshot, not that every host is healthy. Offline snapshots are labelled Last known fleet; a new attachment waiting for data never shows the previous attachment’s host cards. Tab navigates the action links, Enter or Space activates the focused action, F5 reloads configuration and Esc dismisses the pulldown.

A desktop GUI for Gregg, built on [Slint](https://slint.dev), that attaches to
the same per-config client daemon the TUI attaches to. It is a **second way to
look at the fleet**, not a second poller: both frontends share one poll
budget, one set of reducers and one local protocol.

This crate is **experimental and optional**. Nothing in the root workspace
depends on it, and the terminal client is unaffected by its existence.

## Status

Plans 188, 189, 191 and 192 are implemented. What exists:

- an independent Cargo workspace with its own lockfile;
- a Slint UI definition (`src/ui/main.slint`) with a `Pulldown` and a
  `SystemTrayIcon` as separate top-level components;
- a bridge (`src/bridge.rs`) that owns the client-daemon attachment, reads the
  real local protocol, and publishes the real reducer's output;
- a **pure projection** (`src/model.rs`) from a daemon document to a typed view
  model, with the truthfulness rules (absent is absent, unpolled is not
  offline, selection is keyed by stable id) testable without a desktop session;
- a **native system-tray entry** whose **click opens the pulldown**. The
  native menu is the *context* menu — a right-click reaches it — and it
  carries `Quit Gregg` and nothing else. On macOS it is **detached entirely**,
  because AppKit pops an attached menu on the very click that is supposed to
  open the pulldown;
- **one tray pulldown** (`Pulldown`): a borderless, always-on-top, rounded
  card with a soft shadow and a pointer toward the tray item. It has **two
  views**: the **fleet**, which gives every host a **block of its own** — a
  header line that names the host and carries the readings that are not used
  shares, and under it a bar for each of the five used shares — and the
  **detail**, which is the selected host's metrics, drives and interfaces, its
  scheduler jobs and records. The `EggPool` plane is a plane of its own and is
  **pinned below the scrolling box**, so it is shown in **both** views and
  never scrolls out of reach. The pulldown's own footer moves between the two
  views, and it also
  carries the fleet summary, the host add/remove/edit forms, and the
  application's own `Reload`, `About` and `Quit`. There is **no separate
  monitor window**. The list that grows with the fleet is **scrollable with a
  bounded height**, so a large fleet cannot push the pulldown off the
  desktop;
- a pulldown that is **sized to its content** and **placed by the platform's
  convention**: it opens in the trailing corner of the work area, and the
  operator's own placement is **remembered across restarts** in a small state
  file beside the configuration — **relative to the display's own corner**, so
  it still means the same thing on a display of another size;
- a pulldown that **does not waste a line of vertical space**: the title says
  `7 online` and nothing else unless a host is not answering, and there is no
  band of dead space between the title and the first host (see [The panel had a
  band of dead space above the
  fleet](#the-panel-had-a-band-of-dead-space-above-the-fleet));
- a pulldown that **reaches another application's full screen** on macOS: the
  GUI is a **menu-bar-only** application, and its window is told to join every
  space and to sit at the level a native status item's own menu is drawn at,
  so the tray's click opens the pulldown *over* the application the operator
  is looking at, with that application still in full screen behind it (see
  [Another application's full screen](#another-applications-full-screen));
- **host management** in the pulldown: add, remove, rename and re-point a
  host. The pulldown writes the configuration through the **CLI's own library
  code** against the same `ConfigStore`, so the endpoint grammar, the config
  lock, the whole-config validation and the atomic write are the CLI's,
  unchanged;
- a **placement module** (`src/placement.rs`) that keeps the pulldown on the
  display it opens on, remembers where the operator put it, and owns the
  pulldown's measurements;
- a **no-tray fallback**: the GUI asks the desktop whether it has a tray,
  reports the answer in one machine-readable line, and never hides its only
  control surface when the answer is no (see [A desktop with no system
  tray](#a-desktop-with-no-system-tray));
- an entry point (`src/main.rs`) that wires the two together and runs the
  Slint event loop.

Plan 190 owns native cross-platform qualification, the footprint measurement
and the packaging decision. A corrective pass on 2026-10-21 fixed the
Windows build of the `gregg` crate this frontend depends on, implemented the
no-tray fallback the native matrix required, made the lists scroll, and gave
this workspace **its own CI** — see [CI](#ci).

Plan 190's status is **implemented, pending release qualification**: its
native-platform acceptance gate is still unchecked, because the **interactive**
Windows and Linux runs were never performed and the macOS matrix is partial
(Apple Silicon only). The GUI is therefore **not shippable for Windows or
Linux**, and it is **not shipped for any target** — it stays a source build.
The plan's *Release qualification* section lists what is outstanding.

**Plan 191 is implemented.** The product direction is a **single tray
pulldown**: one borderless, always-on-top panel carrying all the metrics,
cron and `EggPool` surfaces the compact monitor window carried, with the
separate monitor window dropped. The same plan adds host **add / remove /
edit** to that panel, which the GUI could not do before: it writes the config
through the **CLI's own library code** against the same `ConfigStore`, so no
protocol change and no second poller is involved. Plan 191 also **retains
Slint 1.18.1** after reviewing the alternatives — it is the latest published
release and the only Rust option with a first-class native tray, and the
measured footprint is the software renderer's rather than the window's. See
`plans/191-tray-pulldown-gui-and-host-management.md`.

**Plan 192 is implemented.** It **reverses the interaction model** Plan 191
built. The tray's native menu was a *launcher*: it offered a summary, a flat
list of host jump entries and `Open Gregg`, and `Open Gregg` opened a
**separate** window that carried the content — so the content was not in the
dropdown, and the window that held it read as a small application rather
than a popover.

A native menu cannot host arbitrary Slint content — that part is true — but
the content does not have to live in a *separately opened* window. Slint's
`SystemTrayIcon` also has a **`clicked`** callback, and a native menu with no
entries **detaches itself**, so the platform routes the tray's click to that
callback instead of popping the menu: on macOS
(`i-slint-core-1.18.1/items/system_tray/appkit.rs:248`), on Windows
(`windows.rs:290-298`, where a right-click still opens the native menu), and on
Linux (`ksni.rs:284`, where the desktop decides the gesture).

So the direction is now: **the tray's click opens the pulldown, and the
pulldown carries the content**. The `Open Gregg` launcher entry and the host
jump entries are gone; on macOS there is no native menu at all, and the
pulldown carries `Reload`, `About` and `Quit`. The pulldown is still a Slint
window, because a native menu cannot host Slint widgets, and it is still
anchored to the platform's trailing corner, because Slint 1.18 does not expose
the tray item's position.

Plan 192 also closed two defects that reproducing the complaint exposed:

- **the panel was never positioned on the startup path.** Slint's
  `with_winit_window` "will only succeed when the event loop is active", and
  the startup path called it before the event loop ran, so `work_area()`
  returned `None`: the panel was not positioned, not clamped to the work area,
  and its size was not clamped either. It landed wherever the window manager
  put it. The first open is now deferred into the event loop, and the
  placement is retried for a bounded number of ticks until the native window
  exists.
- **the position and size were not kept across a restart.** They lived in
  `UiState`, in memory, and the GUI wrote no state file — so the claim that
  the panel "remembers where the operator put it" was true for one session and
  false across a restart. The geometry now lives in `<config>.gui-state`
  beside the configuration, and the read is bounded and validated. The
  placement it holds is an **offset against the display's corner**, so it
  survives a change of display as well as a restart. (The *size* is not in the
  file: the pulldown's size follows its content, and the corner grip that
  could change it is gone — see [The panel had a band of dead space above the
  fleet](#the-panel-had-a-band-of-dead-space-above-the-fleet).)

See `plans/192-tray-pulldown-carries-the-panel.md`.

Plan 191's own acceptance gate is **not** fully closed: the **interactive**
native-platform runs are still outstanding, exactly as they were for Plan 190.
The pulldown has been built and its logic is covered by tests on all three
targets, but nobody has yet clicked a real macOS menu bar icon, a real
Windows notification-area icon or a real GNOME session's tray icon.

## Running it

```bash
cargo build --manifest-path apps/gregg-gui/Cargo.toml --release

# the GUI attaches to the client daemon for a config
apps/gregg-gui/target/release/gregg-gui --config ~/.config/gregg/gregg.toml

# ...and names the `gregg` client executable it should launch
apps/gregg-gui/target/release/gregg-gui --config ./gregg.toml --gregg ./target/release/gregg
```

| Option | Meaning |
| ------ | ------- |
| `--config <path>` | The configuration file to read. Defaults to the same path the TUI uses (`gregg::config::Config::default_path`). |
| `--gregg <path>` | The `gregg` client executable to launch as the client daemon. See "Finding the client daemon" below. |
| `--panel` | Open the panel at startup instead of waiting for the tray. The tray still works either way. |
| `--help` | Print the usage text. |

### Finding the client daemon

The GUI is not a Gregg client, so it cannot launch the client daemon by using
its own image. `gregg-gui daemon run` exits immediately, and the readiness
wait would then time out and blame the daemon — a misleading diagnostic for a
simple packaging mistake. The GUI therefore resolves the client in this order:

1. **An explicit `--gregg <path>`.** The path must be an existing executable
   file, and it must *identify itself*: the GUI runs `<path> version` with a
   ten-second deadline and requires the answer to be `gregg <version>`. A
   binary that is not a Gregg client is refused **with the reason**, and the
   refusal happens before anything is stopped.
2. **An installer-owned client beside the GUI.** A `gregg` executable sitting
   next to `gregg-gui` is accepted without a probe, because the installer put
   it there.
3. **Nothing else.** If neither applies, the GUI exits with an actionable
   diagnostic naming `--gregg`. It never falls back to launching itself, and
   it never starts polling the fleet directly.

A daemon that is **already serving** is attached to as-is. The client
executable is only needed where a spawn is actually authorized, so a missing
helper can neither stop nor refuse a working daemon.

### Error states

The GUI reports what happened rather than looking healthy:

| State | What the operator sees |
| ----- | ---------------------- |
| Connecting | `connecting to the client daemon…` |
| Attached | **Nothing.** A healthy attachment has nothing to report, and a line that reports nothing is chrome. The daemon's identity is not reported either: it is a hash that means nothing to an operator looking at a pulldown. |
| The daemon could not be reached | The disconnect reason, verbatim, in the pulldown's status line. |
| The daemon speaks another local protocol version | An explicit *incompatible* state — **not** "disconnected", because a version mismatch is not a network problem. |
| The daemon is shutting down | The shutdown reason, and the connection state is not stale-green. |
| A host has never been polled | `pending` — **never** `offline`, and never `0.00`. |
| A host's last poll failed | `offline` plus the reason when the daemon knows it. |
| A metric family the host does not report | The row is absent, or the value is `—`. Never a fabricated zero. |

## The tray

The tray is the always-visible entry. On macOS it is an `NSStatusItem`; on
Windows the Shell notification area; on Linux a `StatusNotifierItem` /
AppIndicator.

- The icon is a **health-coloured dot**: light green when every host answered,
  light amber when a host has not been polled yet, light red when a host's last
  poll failed. The colours are deliberately *light*, because a menu bar is
  dark on macOS and on most Linux desktops, and a dark icon on a dark bar is
  invisible.
- The icon is drawn procedurally. No binary asset is committed, so it cannot
  go stale.
- **The click opens the pulldown.** The pulldown is the surface: it carries
  the fleet, the metrics, the cron, the `EggPool` plane, the forms and the
  application's own actions.
- The **hover text** carries the fleet's **counts and nothing else**: `7 online`
  for a healthy fleet, and `7 online, 1 offline` when a host is not answering. A
  pending or offline host is named **only when there is one**, because that is
  the fact the operator has to see. The counts used to be followed by a list of
  host names, which was elided away on a fleet of any size — a line that is
  mostly noise. The tray alone still tells the operator what the fleet is
  doing.
- The **native menu** is the *context* menu: a right-click reaches it, and it
  carries `Quit Gregg` and nothing else. On **macOS** it is **detached
  altogether** — AppKit attaches a menu to the status item and pops it on the
  click, which would swallow the click that is supposed to open the
  pulldown — so on macOS the pulldown's own `Quit` is the only way out.
- On a desktop with **no tray service**, the pulldown is still shown on launch,
  so the GUI is never an invisible background process with no way to quit.
  See [A desktop with no system
  tray](#a-desktop-with-no-system-tray) below: the GUI asks the desktop
  whether it has a tray, and it does not hide its only surface when it has not.

### A desktop with no system tray

On Linux the tray is a `StatusNotifierItem`, and the desktop has to run a
**host** for it — the panel, the GNOME Shell extension, and so on. A desktop
without one has no tray at all, and Slint fails to register **silently**: the
icon simply never appears. That is a trap, because the pulldown's close
control *dismisses* the pulldown, so on such a desktop closing it would leave
an invisible, unquittable GUI with the daemon still polling.

So the GUI asks the desktop, and answers in one machine-readable line:

```text
gregg-gui: tray=available
gregg-gui: tray=unavailable reason="no StatusNotifierItem host on this desktop"
```

And when the pulldown has been placed, a source line names how it was placed
and a position line says where it went and where it was allowed to go. Both
placement sources emit both lines whenever a resolved work area exists, so an
activation-anchored placement reports the same evidence as the fallback:

```text
gregg-gui: placement-source=macos-cursor-visible-frame
gregg-gui: placement-source=monitor-corner-approximation
gregg-gui: pulldown=placed x=3420 y=36 width=412 height=446 area=8,36,3824x1036
```

That is what the native tray exercises assert on: they check the **position**,
not only that a window appeared.

- **macOS and Windows** always have a tray: their native APIs always work.
- **Linux** asks the session bus whether the
  `org.kde.StatusNotifierWatcher` name has an owner — exactly what Slint's
  own `ksni` backend requires. The probe is **bounded** (one second), and "the
  bus did not answer" counts as "there is no tray", because that is the safe
  answer: the operator keeps a window that quits instead of a window that
  vanishes.

With no tray, the pulldown says so in a line of its own, and **closing the
pulldown ends the GUI** instead of hiding it. With a tray, closing hides the
pulldown and the tray's click brings it back, exactly as before.

The decision is taken when the pulldown is closed, not at startup: a tray host
can start after the desktop session is up, and Slint retries the registration
whenever the icon is set again. The pulldown's warning line is refreshed when
the pulldown comes back, so it cannot keep claiming there is no tray after one
appears.

The classification, the close decision and the status line are **pure
functions** in `src/platform.rs`, so both branches are unit-tested without a
desktop session — 9 tests cover the three probe outcomes, the two close
outcomes, and the exact shape of the line a CI job asserts on.

### Actions

| Where | Action | Effect |
| ----- | ------ | ------ |
| Tray | **Click the icon** | Opens the pulldown, or dismisses it if it is already open. |
| Tray | Right-click → `Quit Gregg` | Ends the GUI. The client daemon keeps running. |
| Pulldown | Click a host row | Selects that host. The selection is keyed by the stable system id, so a host that reorders does not move the selection. |
| Pulldown | Click a scheduler job | Opens that job's retained records. Selection and history use the exact remote job name; the bounded row label is display-only. Only an open job asks the daemon for history; closing the view releases the intent. |
| Pulldown | `Detail` (or `Fleet`, in the detail) | Moves between the two views: the fleet's blocks, one per host, and the selected host's own numbers. |
| Pulldown | `Reload` | The `Ctrl-R` boundary: the daemon re-reads its configuration and polls immediately. |
| Pulldown | `Add host` | Opens the form that adds a host. |
| Pulldown | `EggPool` | Opens and closes the `EggPool` plane. The plane is **shown by default** and pinned below the scrolling box, so it is on screen in every view; the link is the operator's way to put it away. The intent is sent only while it is open. |
| Pulldown | `About` | Shows the licence attribution in the pulldown. |
| Pulldown | `Quit` | Ends the GUI. The client daemon keeps running. |
| Pulldown | The selected host's `Edit` | Opens the form that renames the host, or that re-points it at another endpoint. |
| Pulldown | The selected host's `Remove` | Removes the host from the configuration. |
| Pulldown | **Esc** | **Hides** the pulldown, and the tray brings it back. On a desktop with **no tray** it **ends the GUI** instead — a hidden pulldown with no tray is an application you can no longer reach. |
| Pulldown | **A click away** | The same as Esc. On **macOS** the pulldown watches the **mouse**, so a click that lands anywhere else closes it; on **Windows and Linux** it watches the **keyboard focus**. |
| Pulldown | The header strip | **Drags** the pulldown. It has no window frame, so it has no title bar to drag. There is **no `×`**: Esc, the tray's click and a click away already dismiss the pulldown. |

The host's own actions are **the pulldown's affordances**, aimed at the
*selected* host. They are not on every row: a button on every row crowds the
row and blurs into the selection tint.

Every action is reachable by pointer, and the pulldown never becomes the only
way to quit.

### The pulldown's shape and size

A dropdown has a shape, and this one draws its own.

- It is a **rounded card** with a **one-pixel outline** and a **soft shadow**
  behind it. Slint's software renderer does not implement drop shadows — its
  `draw_box_shadow` is an empty stub — so the shadow is drawn: **fourteen
  one-pixel rings** around the card, each a little larger and fainter than the
  last, with a **Gaussian alpha profile** (`exp(-x²/50)`) rather than a few
  hard steps. The peak is about 17 % black at the card's edge, fading to
  nothing 14 px out, with no visible banding.
- The card's **outline is a macOS hairline**, not Slint's palette border:
  `rgba(255, 255, 255, 0.098)` in the dark scheme and
  `rgba(0, 0, 0, 0.098)` in the light one — the measured value of
  `NSColor.separatorColor`. Slint's own `Palette.border` is 45 % black in a
  single pixel in the light scheme, which is a hard dark line, not a
  separator. The same hairline is used for the card's edge and the section
  separators.
- The card's **fill is a translucent material**: `Palette.background` at 94 %
  opacity, so a little of the desktop shows through, the way a macOS popover's
  vibrant material does. Slint cannot blur what is behind the window, so this
  is the closest approximation available in the software renderer.
- A **pointer** points at the tray item: a small triangle on the card's
  **trailing edge** — the edge the tray is on — drawn twice, once in the
  card's outline colour and a little larger and once in the card's own colour
  on top. It points **up** where the tray is at the top of the screen
  (macOS, Linux) and **down** where the tray is at the bottom (Windows).
- On **macOS** the window is transparent, so the rounded corners and the
  shadow are the desktop's own colours showing through. **Windows and Linux**
  have no transparent window, so the background is the card's own colour and
  the shadow reads as a soft edge instead. That is a platform limit, not a
  choice.
- The **size follows the fleet**: a fleet of one host is a short pulldown
  and a fleet of twenty is a taller one, up to the bounds the panes have. The
  height is *computed* rather than measured, because Slint 1.18 cannot report
  a layout's preferred size back to a `.slint` file. The **width** is the
  card's own chrome plus the width a fleet row needs — 412 px — because a
  bar takes the whole row and a pulldown narrower than the row would clip the
  bar rather than lay it out. There is **no grip in the corner**: the size is
  the content's size, and a size the operator could set but not change again
  would go stale the moment the fleet changed. See [The panel had a band of
  dead space above the fleet](#the-panel-had-a-band-of-dead-space-above-the-fleet).
- The pulldown is **narrow on purpose**. It is a dropdown, and most of what
  it carries is vertical: a host's block is a header line and five rows, and
  the detail's groups are a heading and a column of facts. At 606 px wide the
  bar was two thirds of an empty row; at 412 px the panel is 194 points
  narrower and the rows still fit without eliding.
- The **height does not change when the view changes.** The fleet view and
  the detail view scroll in **one** box, so opening the detail does not
  resize the panel and the control that brings the fleet back does not move
  under the operator's pointer. A control that moves is a control that cannot
  be used to come back. See [The scroll box stopped short of the
  bottom](#the-scroll-box-stopped-short-of-the-bottom).
- The **height also follows the `EggPool` plane**, because the plane is
  **pinned below the scrolling box** and is shown in every view. The panel is
  exactly as tall as the plane it shows, and a plane with nothing to say takes
  no room at all — a configuration with no `EggPool` entry carries none. See
  [The `EggPool` plane was behind the detail view, and the `×` did
  nothing](#the-eggpool-plane-was-behind-the-detail-view-and-the-x-did-nothing).
- The header strip carries the **fleet summary** and the **drag area**, and
  **no `×`**: the tray's click, `Esc` and a click away already dismiss the
  pulldown, and a fourth control that does the same thing is a target the
  operator can miss.
- The pulldown opens in the **trailing corner of the work area** — the
  platform's convention — and the operator's own placement is **remembered
  across restarts** in `<config>.gui-state` beside the configuration. The read
  is bounded and validated: a file that is missing, too large or malformed
  means the operator has not left a placement yet, and the pulldown opens
  where the convention says.
- **What is remembered is an offset, not a position.** The file holds the gap
  between the pulldown's **trailing edge** and the work area's trailing edge,
  and the gap between the pulldown's **anchor-side edge** and the work area's
  anchor-side edge — `offset=12.5,0.0` means twelve and a half points in from
  the trailing edge, flush with the top. A *position* would name a place on
  one display, and a pulldown that remembered one and opened it on another
  display would open in the wrong place: on screen, the right size, and
  nowhere near the tray whose click opened it. That is not hypothetical — it
  is what this GUI did, and it is what [The pulldown opened in the middle of
  the desk](#the-pulldown-opened-in-the-middle-of-the-desk) is about. An
  **older file's `position=` key is not read**: a place on the display it was
  measured on cannot be carried to a display it was never measured against.
- The offset is measured to the panel's **edges**, so the pulldown grows
  *away* from the corner it hangs from: a taller fleet does not walk it down
  the screen, and a wider panel does not push it off the trailing edge.
- On **macOS** the default placement opens a little clear of the menu bar
  rather than flush under it: AppKit places a window whose content is
  requested flush with the work area's top edge **26 px lower**. A placement
  the operator chose is honoured **exactly**, so this affects the first open
  only. The remembered offset is measured against the position the GUI
  **asked for**, never against the position the window reports back, so the
  space's own shift cannot walk into the memory.

### The fleet's blocks

The pulldown's **fleet view** is the TUI's condensed fleet row **turned on its
side**: every host is a block of its own, so the fleet is a table of blocks
rather than a table of rows.

```
Deadpool  IO 40.7%  9.87/11.42/12.26  16C  912.96MHz
CPU   [████████████████████░░░░░░░░░░░░░░]   7%
MEM   [██████████████████████████░░░░░░░░░░]  91%
SWP   [███████░░░░░░░░░░░░░░░░░░░░░░░░░░░░]  24%
DISK  [███████████████████████████████░░░░░░]  93%
NET   [░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░]   0%
```

- **The header line names the host and carries what is not a used share**: the
  I/O wait, the load, the core count and the frequency, in the TUI's own words
  and the TUI's own order — `Deadpool  IO 40.7%  9.87/11.42/12.26  16C
  912.96MHz`. A reading that is not a used share has no bar, so it can never be
  drawn as one: I/O wait in particular is a fraction of *time*, and a bar that
  meant something else would misread.
- **The five rows under it are the TUI's five used shares** — `CPU`, `MEM`,
  `SWP` (or `COMMIT`), `DISK` and `NET` — and each row carries **only its
  share**: the bar takes the full width of the panel less the percentage, and
  the percentage is the last thing in the row. The bar carries the precision
  and the number carries the glance.
- The **shares are compact** — `7%`, not `6.8%` — the way the TUI's condensed
  table writes them.
- A row with **no reading** draws an **empty bar** and an em dash: the share
  is negative, so an empty bar says *not measured* and never *measured as
  zero*.
- The block **names the host and not where it is**: the endpoint is not in the
  fleet view, the way the TUI's condensed row does not carry it either. The
  detail view names the host's endpoint.
- A host that is **not online** has no rows at all: its header says why it is
  offline and nothing else. That is the TUI's own rule — an offline condensed
  row is the name and the status, and five rows of dashes would only say it a
  second way.
- The **selected host** is marked by a quiet tint and by its name in the
  accent colour. It is deliberately *not* the platform's selection colour:
  that colour is a saturated accent, and the palette's own foreground for it
  is black on macOS, which turns a bar into what reads as a hole.
- The list is **bounded**: a fleet can be large, and the pulldown is a
  popover. The host list scrolls when the fleet is larger than the bound.
- The list's **scroll box reaches the bottom of the panel**, down to the
  footer's strip, with no band of dead space under the last host. The box is
  the panel's body, and the panel's height is the body plus the chrome, so
  the two agree by construction. See [The scroll box stopped short of the
  bottom](#the-scroll-box-stopped-short-of-the-bottom).

### The detail pane

The **detail view** is behind the pulldown's own footer control, and it is the
pane an operator actually reads. It is **the fleet view's own block, opened
up** — the selected host's block, drawn by the very same component the fleet
view draws every host with — and then the extra facts underneath it in one
condensed list.

```
Deadpool  IO 0.1%  1.73/2.22/4.72  16C  3.05GHz
CPU   [████████░░░░░░░░░░░░░░░░░░░░]  11%
MEM   [██████████████░░░░░░░░░░░░░░]  39%
SWP   [███░░░░░░░░░░░░░░░░░░░░░░░░░░]   9%
DISK  [█████████████████████████░░░░░]  86%
NET   [░░░░░░░░░░░░░░░░░░░░░░░░░░░░░]   0%

RESOURCES
  MEM         6.0 / 15.5 GiB
  SWP         7.3 / 84.0 GiB

DRIVES
  /              791.2 GiB / 914.8 GiB · 86.5% · 77.1 GiB free
  /boot/efi        6.1 MiB / 1.0 GiB · 0.6% · 1.0 GiB free
  /snap/core22     74.0 MiB / 74.0 MiB · 100% · 0 B free
```

- **There is no second set of progress bars.** The detail view has exactly the
  one block the fleet view draws, drawn by the one `HostBlock` component, so
  the two views cannot drift apart and a host is never shown twice with two
  different bar styles. The bars are the fleet's bars, in the fleet's columns,
  at the fleet's widths.
- The groups underneath are **one condensed list**: a quiet heading and a
  two-column row under it — the name on the left, the value on the right, in
  the quiet colour, because the name is what the row is about.
- **`RESOURCES` carries the numbers behind the shares** the block already
  shows: the block says `MEM 39%`, and this says how much memory that is. The
  row's name is the block's own label, so the two are obviously the same
  measure.
- **`DRIVES` carries each mount's own facts**, in the TUI's own words: the
  used and the total, the drive's own share, what is left of it, and — when
  the platform reported it — the read and write rates. The free space falls
  back to what is left of the total when the platform reported none, which is
  the TUI's own rule.
- **`NETWORK` carries the aggregate first and then each interface**, because
  the block's network share is the aggregate's share of its link. A link
  capacity that was not measured is **not stated**: the row says `RX` and
  `TX` and no `LINK`.
- The detail is **one scroll container**, so it scrolls as a whole and there
  is one scroll model.
- The detail scrolls in **the fleet view's own box**, and so it is the same
  height: opening the detail does not resize the panel, and the footer's
  control that brings the fleet back is exactly where it was. The detail
  carries the drives, the interfaces, the scheduler and the records, and it
  is very often taller than the fleet's list — so it scrolls, and the
  pulldown's size is the fleet's business and not the detail's.

### How the pulldown is dismissed

**`Esc`, the tray's click, and a click away.**

A pulldown that stays up when the operator clicks the desktop behind it is not
a pulldown — it is a second window that will not go away. Every one of the
three goes through the **same** path, so every one of them leaves the same
thing behind: the fleet view, and no half-typed form.

There is **no `×`**. A fourth control that dismisses the pulldown the way
three others already do is a target the operator can miss, and it says nothing
the footer does not already say.

`Esc` reaches the pulldown because its own focus scope handles the key, and the
key reaches it even when a text field has the focus.

The click away is **two signals on two platforms**, because another
application's mouse is not watchable everywhere.

**On macOS the pulldown watches the mouse.** The click belongs to the
application that was clicked, so it cannot be seen from inside the pulldown's
own window — and AppKit's global event monitor reports exactly those clicks:

```rust
NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
    NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown,
    &handler,
)
```

That is the **safe** AppKit API — no event tap, no accessibility permission,
and the GUI crate still contains no `unsafe` at all. The handler reads the
pointer's position with `NSEvent::mouseLocation()`, another safe call, and
asks a **pure** function where the click landed:

- a click **inside** the pulldown is the operator using it, not a click away;
- a click in the **menu bar** is the tray's own click, which **toggles** the
  pulldown, so it is not a click away either — if it were, the tray's click
  would hide the pulldown and open it again;
- a click anywhere else is a click away.

The whole geometry is one pure function, so it is unit-tested on **every**
platform, including the ones that do not use the mouse watch.

**On Windows and Linux the pulldown watches the keyboard focus.** Slint 1.18
**does** expose that signal: `FocusScope` has a `focus-lost` callback, and its
argument is a `FocusReason` — `programmatic`, `tab-navigation`, `pointer-click`,
`popup-activation` and **`window-activation`**. The last one is the desktop
saying *this window is no longer the active one*, which is what a click away
does. There is no portable way to watch another application's mouse on those
desktops, so the focus is the signal there.

The focus can be in any focusable control, and the pulldown watches all of
them:

- the **scope that handles the keys** — the one `Esc` reaches — which holds the
  focus whenever the operator has not clicked into a field;
- a **field or button of the form** (including Cancel and Apply), which takes
  the focus for itself when it is clicked or reached by Tab;
- an **action link**, which takes focus by click or keyboard navigation.

The form's fields and buttons are named for this, which is why the form's pane
is always in the tree and only its visibility changes: a control inside a
conditional block cannot be named from the top of the component. A link's own
focus scope stays enabled even while the link is hidden or disabled so Slint
still delivers `FocusOut` and `has-focus` cannot stick; tab navigation, click
focusing, and Space/Return activation are gated by the link's enabled/visible
state instead. When the view changes, the pulldown **takes the focus back**,
because a section that goes away takes the focus with it, and the pulldown must
not mistake that for a click away.

### Why macOS does not use the focus

The focus was tried first, on every platform, and it is **not** a reliable
click-away signal on macOS. An application that takes the foreground for its
own reasons — a mouse-automation tool, a screen recorder, a launcher — takes
the focus away from the pulldown too, and the pulldown closes itself while the
operator is reading it.

**Measured on this machine**, with a mouse-automation app installed and running:
the pulldown **self-dismissed in four opens out of five**, every time because
something else had taken the foreground. The mouse watch has no such failure —
it closed only when a click actually landed elsewhere.

The limits that are left are worth stating plainly:

- on **Windows and Linux** the signal is *the focus was lost*, not *a click
  landed elsewhere*. A desktop that takes the focus away for some other reason
  — another application activating on its own, a full-screen space being left —
  dismisses the pulldown too. It is a close cousin of the native behaviour
  rather than a different thing: a native status-item menu is **modal**, so it
  grabs the mouse and the keyboard and nothing else can take the focus while it
  is open; a Slint window cannot be modal, so those desktops watch the focus
  instead of the mouse.
- on **macOS** the watch sees the clicks that are dispatched to *other*
  applications, so a click that another application swallows before dispatch is
  not seen; and the pointer's position is read when the click is **delivered**,
  not out of the click itself, which is why the menu bar's exclusion is a
  **band** and not a line.

On a desktop with **no tray**, every dismissal — `Esc`, the tray's click, and
the click away — ends the GUI instead, because a hidden pulldown with no tray
is an application the operator can no longer reach.

### Host management

The pulldown can **add**, **remove**, **rename** and **re-point** the hosts in
the configuration file.

It writes that file through the **CLI's own library code** — the narrow
`gregg::cli::add_host`, `gregg::cli::remove_host` and `gregg::cli::replace_host`
helpers, against the same `ConfigStore` the daemon reads — so the pulldown
inherits the CLI's exact behaviour rather than a second copy of its rules:

| Rule | Where it comes from |
| ---- | ------------------- |
| An explicit port is required; a portless host is refused | `gregg add`'s endpoint grammar |
| HTTPS is never accepted or downgraded | the same grammar |
| A nickname may not be combined with an explicit name | the same grammar |
| The configuration is validated as a whole before it is written | `ConfigStore::mutate_with_result` |
| The write is atomic — temp file, flush, rename | the same |
| Two writers cannot interleave | the store's lock, the same one the CLI takes |

A **refused** mutation leaves the configuration **byte-identical** and says why
in the pulldown. A successful one asks the daemon to re-read its configuration
at its own reload boundary, and the daemon republishes.

**Changing a host's endpoint is a replacement, not an edit.** The endpoint is
part of a host's identity, so the host gets a new stable id and its selection
and history do not follow it. The pulldown says so before it applies one, and
the confirming button is labelled **Replace endpoint** rather than Save, so the
replacement is the operator's explicit choice. It is **one transaction**:
`replace_host` parses both endpoints, adds the new one and removes the old one
inside a single `ConfigStore::mutate_with_result` call, and verifies the result
before the store writes. A refusal — a malformed endpoint, or one that is
already configured — or a failed validation or write leaves the configuration
**byte-identical**, with no intermediate state that has both endpoints
configured.

**Renaming is in place.** The same endpoint with a different name keeps the
host's identity, because the endpoint — the thing the identity is made of —
did not move. An empty name field clears the configured name.

The pulldown is a **second writer of the configuration file**, never a second
writer of fleet state. The client daemon remains the only poller and the only
owner of the fleet's state.

### Application activation

On macOS the application **activates itself** before it raises the pulldown.
This is not decoration: a tray application is a *background*
application, macOS does not activate the app that owns an `NSStatusItem` menu,
and a background app cannot bring its own window to the front. Without the
activation, the tray's click does nothing at all when the GUI was launched the
way a real one is launched — a login item, a launcher, an agent.

Slint 1.18 exposes no activation API, so `src/platform.rs` calls
`NSApplication activateIgnoringOtherApps:` through the `objc2`/`objc2-app-kit`
bindings. Those crates are **macOS-only** and never enter the Linux or Windows
builds, and only the `NSApplication` and `NSWindow` features are enabled, so
the whole of AppKit is not linked. On Windows and Linux the function is a
no-op: there, showing a window the process owns is enough to bring it up.

### Another application's full screen

A full-screen application owns a **space** of its own, and that space is what
the operator is looking at. A window that is not in that space is not on the
screen at all: the click reaches the tray, the pulldown is built and placed,
and the operator sees **nothing happen** — and the full-screen application is
dropped out of its space on the way, which is worse than nothing.

macOS keeps a **Dock** application's windows out of another application's
space. Not at any window level, and not with any collection behaviour: the
right to reach another application's space is fixed when the window is
created, and a Dock application does not have it. A **menu-bar-only**
application does. The GUI is one now: it installs the `Accessory` activation
policy before any window exists, through winit's event-loop builder, which is
where the desktop makes that decision itself.

The native window is then told how to behave, through AppKit:

| | |
| --- | --- |
| `collectionBehavior` | `CanJoinAllSpaces`, `FullScreenAuxiliary`, `Stationary`, `IgnoresCycle` |
| `level` | `NSPopUpMenuWindowLevel` (101) — the level a native status item's own menu is drawn at |
| `hidesOnDeactivate` | `false` — the pulldown stays up when the operator clicks away |

`always-on-top` alone is not enough: winit maps it to the *floating* level
(3), and the floating level is below full-screen content.

The native window is found by its **title**, and that title is **owned by the
`.slint` file** — bound to a property the Rust side reads — so the two cannot
drift apart. The pulldown is the only window this application owns that
carries a title at all; the status item's own windows are AppKit's, and they
carry AppKit's titles.

**Every** window carrying that title is prepared, not only the first one
found. While a stranded window is being replaced, both the window that is
being replaced and the one that replaces it carry the title — the old one is
still on the desktop's books until it is destroyed — and preparing only the
first would leave the **new** window at the level Slint gave it, which is the
floating level, which is below full-screen content. A rebuilt panel would then
be the very thing it was rebuilt to avoid.

Two consequences worth stating:

- **There is no Dock icon.** An accessory application has none, and a
  tray-only GUI has no business having one: the pulldown carries `Reload`,
  `About` and `Quit` itself, and the tray carries the rest.
- **The menu bar stays the other application's.** Activating a menu-bar-only
  application does not take the menu bar away from the application the
  operator is using, so the full-screen application keeps its menus — which
  is what a native menu-bar extra does.

The menu bar itself is macOS's own business: in full screen it is hidden, and
the operator brings it back by moving the pointer to the top of the screen
(unless "Automatically hide and show the menu bar in full screen" is set to
Never). That is true of every menu-bar extra, and nothing in this GUI can
change it.

### The pulldown's window was stranded in a space that no longer exists

A window that is not on the space the operator is looking at is **not on the
screen at all**. The click reaches the tray, the panel is built and placed at
the right coordinates, and the operator sees nothing — and nothing appears
anywhere else either, because the space the window lives in is not the one
being displayed.

That is what a window whose **display was removed** looks like. The display
is gone, the space it owned went with it, and the window is left in a space
that no longer exists: it is placed correctly and it is never seen. The
operator's only way back to the panel is a **new** window, and a native
window cannot be moved between spaces — so the panel is rebuilt.

What the GUI does, in order:

1. the pulldown is opened, and the native window is asked whether it is on the
   active space (`NSWindow.isOnActiveSpace`);
2. if it is not, the panel's component is **dropped** — hidden first, because
   a visible window keeps its own component alive, and the component is what
   owns the native window;
3. a new component is built, and it brings a native window of its own, created
   in the space the operator is looking at.

The rebuild's own open does **not** rebuild again: a window that is stranded
twice is a window the desktop cannot show, and a rebuild that repeats is a
loop.

The check is deliberately conservative. A window that **cannot be found** is
reported as *on* the active space: the native window does not exist yet on
the first open, and "cannot tell" must not be read as "stranded", or every
first open would rebuild a panel that is perfectly fine. And **any** of the
windows carrying the title being on the active space is enough — while a
window is being replaced, both the old one and the new one carry it, and the
answer must not depend on which of them the desktop happens to list first.

The other two desktops need none of this: their window managers put a window
where it is asked to be, so it is always on the space the operator is looking
at.

### The pulldown opened in the middle of the desk

The tray's click opened the pulldown, and it opened **in the wrong place** —
far to the left of the tray, in the middle of the desk, on a display where the
tray was at the far right.

The cause was the **remembered placement**. The pulldown's position was
remembered as an **absolute position in logical pixels**, and a remembered
position was allowed to win over the anchor:

```text
position=844,65
```

That `844` was measured on a **1512-point** laptop display, where the pulldown's
trailing corner is at `906`. The operator then moved to a **3840×1080**
display, whose trailing corner is at `3226` — and the pulldown opened at
`844`, which is 2382 points from the tray: on screen, the right size, and
nowhere near the icon whose click opened it. The error was not obvious as an
error, which is exactly what made it worth fixing.

The anchor itself was never wrong: it is computed from the work area of the
display the window is on, and it accounts for the display's size and its scale
factor. What was wrong was that a **position** was allowed to override it.

The fix makes the remembered placement an **offset** — the gap at the trailing
edge and the gap at the edge the pulldown hangs from — measured against the
display the pulldown was actually placed on:

```text
offset=12.5,0.0
```

An offset means the same thing on every display, at every scale, on either side
of a resolution change. The old `position=` key is **not read**: a place on the
display it was measured on cannot be carried to a display it was never
measured against, and reading it would reproduce the very defect this fixes. A
file that says only `position=` is read as no placement at all, and the
pulldown opens against the corner — so the one-time cost of the fix is that an
operator who had dragged the pulldown on another display finds it back at the
corner.

The offset is measured against the position the GUI **asked for**, never
against the position the window reports back. In another application's
full-screen space macOS draws the window 26 points lower than it was asked to
be, and a placement measured from the window's own report would carry that
shift into the memory: the pulldown would open a little lower every time, and
never come back. The drag's base is the requested position, so the shift
stays where macOS put it.

### The panel had a band of dead space above the fleet

The pulldown's **title line** — the fleet's counts — sat above the first host's
block with **forty-five points of nothing** between them, and that nothing was
**not** margin. It was three empty rows and the layout's own spacing.

A Slint layout adds its spacing between **every** cell, and a cell that is
empty still takes part in the layout. The body's first three cells were the
attachment's state, the last action's message and the tray's warning — all of
them empty on a healthy fleet — and each of them still took a six-point gap.
Eighteen points of dead space, on every panel, all the time.

The fix is structural rather than cosmetic:

- The three notices are **one cell**, and it takes **no room at all** when it
  is empty. It carries its own gaps, so two notices are six points apart and
  the gap that follows them is there only when there is something to separate.
- The body's own layout spacing is **zero**, and every group carries the gap
  that follows it. A gap that follows nothing is a gap in the way of nothing.
- The title strip is **28 points** high rather than 36, and the body's top
  padding is **six** rather than twelve: the space between the title and the
  first host is a *gap*, not a margin, and a margin the size of the side
  padding reads as an empty band.

Measured on the same fleet, before and after: the gap between the title's ink
and the first host's name went from **45 points to 19**, and the panel went
from **478 points tall to 446** — thirty-two points of panel that carry
nothing.

Two more things went with it:

- **The title says only what matters.** It read `7 online, 0 pending, 0
  offline — Deadpool, MacbookPro, Raspi 10, Plex, Le Potato20 (+2 mo…)` and it
  is elided away on any fleet of any size. It now reads **`7 online`**, and
  names the hosts that are not answering **only when there are any**:
  `7 online, 1 offline`. A pending host is still a pending host; it is named
  when there is one.
- **The corner square is gone.** There was a hairline square in the bottom-right
  corner: the grip that resized the panel. It looked like a button and did
  nothing anybody could see, and the size it controlled was a size the operator
  could set once and never change again — so the pulldown's size is now its
  content's size, always, and the remembered size is gone with the grip. The
  file beside the configuration now holds a placement and nothing else.

And one thing that was right and stayed right: the footer's links are **six
points off the card's bottom edge** now, because a row of links flush against
the edge reads as cropped. The visible gap below them went from six points to
twelve.

### The scroll box stopped short of the bottom

The fleet's **scroll box** was a third of the height it should have been, and
**147 points of dead space** sat under the last host — between the list and
the footer's strip, doing nothing. The detail view was worse: its box was
**50 points** tall, so the pane the operator opens to read a host's drives and
its scheduler showed a host's name and three rows and nothing else.

The cause was not the layout's arithmetic. It was **two invisible panes**.

The two forms — *Add a host* and *Edit a host* — are always in the tree, and
they have to be: their fields have to be nameable, or the pulldown cannot
tell that one of them holds the keyboard focus. They were also **220 points
tall each**, whether they were showing or not.

A Slint layout lays out the invisible items **as if they were visible**. They
are not painted, but they still claim their height, and the layout squeezes
the items around them to make room. The body's cells were the notices, the
fleet, the two forms and the attribution — and the two forms claimed **440
points** of a body that had **348**. The deficit was shared out evenly, so
the fleet's box was left with 348 − 147 = **201** points, and the detail's
with what was left over its own floor: **51**.

Two things went with the diagnosis:

- **A hidden pane takes no room at all.** Each form's height is now `0` while
  its mode is not showing — its preferred height, its maximum height *and*
  its minimum height, because the fluent scroll container has a fifty-point
  floor of its own and a floor is a floor whether the pane is visible or not.
- **The fleet and the detail share one box, and so one height.** The
  pulldown's height is the fleet's business: the detail scrolls in the
  fleet's box, so opening the detail does not resize the panel, and the
  footer's control that brings the fleet back does not move under the
  pointer. That is what "the detail button does not do its job" and "there
  is no way back" turned out to be: the detail pane was too short to read,
  and the way back was a link that had moved twenty-two points up.

Measured on the same fleet, before and after: the fleet's box went from **201
points to 348** — the full body, down to the footer — and the detail's from
**51 to 348**. The panel is **194 points narrower** as well, at 412 px.

The lesson is worth writing down, because it is not a Slint quirk so much as
a habit: **an invisible pane is still a pane to a layout.** `visible: false`
hides it; it does not unmake it. Anything that is in the tree only so that
its fields can be named has to say so in its **size** as well.

### The `EggPool` plane was behind the detail view, and the `×` did nothing

Two things were in the way of the panel being what it says it is.

**The `×` in the upper right served no function.** The tray's click, `Esc` and
a click away all dismiss the pulldown, and the `×` did the same thing a third
time, in a corner, as a target the operator can miss. It is gone. The header
strip now carries the fleet summary and the drag area, and nothing else.

**The `EggPool` plane was behind the detail view.** The footer's link was
shown only in the detail, and the plane's numbers were one of the selected
host's groups — so a fleet that was not opened in the detail carried no
`EggPool` at all, and the operator had to know that the plane lived in the
detail to find it.

The plane is a plane of its own: it describes the service, and not a host.
So it is now **pinned below the scrolling box**, shown in **every** view, and
never scrolled out of reach. The link that opens and closes it is in the
footer in every view too. The plane is **open by default**: the panel publishes
the `EggPool` intent when it opens and releases it when the panel is dismissed,
so hidden panels ask the daemon for nothing and the plane's data appears once
the daemon publishes it. The intent governs transmission, never fetching.

Two things came with it:

- **The panel is exactly as tall as the plane it shows.** The plane's height
  is Rust's, and the Rust side owns the height of the whole panel — a Slint
  layout cannot report its preferred size to a `.slint` file.
- **A plane with nothing to say takes no room at all.** A configuration with
  no `EggPool` entry has no plane, and the panel must not carry a gap where
  one would have been. That is the same rule the forms follow, and for the
  same reason: an invisible pane is still a pane to a layout.

Measured on macOS 15 (arm64) against a seven-host fleet and a live `EggPool`:
the pulldown is **412×536** with the plane and **412×446** without it, and it
is **412×446** in both views — so opening the detail still does not move
anything under the pointer. With a configuration that has no `EggPool` entry,
the panel is **412×446** and the plane is not there at all.

### Redraws

There is **no polling timer**. The bridge wakes the UI only when it actually
published something, and the update is scheduled on the UI thread with
`slint::invoke_from_event_loop`. An idle GUI redraws for no reason at all, and
a redraw only ever happens because something changed.

### What a background GUI costs

The GUI is meant to **run constantly in the background**, so the numbers that
matter are the ones it costs while nobody is looking at it.

**The pulldown is built when the operator first opens it.** A window costs
about thirty megabytes of resident set before it draws anything — the software
renderer's buffer, its scene and its first frame — and **twelve megabytes of
physical footprint**, which is what the machine really pays. A background GUI
that nobody has opened yet should not be paying for it. So the panel's component is created on
the first tray click, not at start-up, and it lives for as long as the process
does once it exists. `--panel` (and a desktop with no tray at all) still opens
it at start-up, because that is what those two paths are for.

**A hidden panel does not rebuild the view.** The daemon publishes a document
every few seconds, and the whole model is a few thousand formatted strings —
every host's every measurement, formatted. Building that for a panel nobody is
looking at is work nobody can see, and it churned the heap for nothing. So a
hidden panel is **not** re-rendered: the tray keeps its two facts — the
fleet's counts and the summary line — straight from the document, and the
pulldown is rebuilt **the moment it is opened**, so what it shows is the
newest document and not the last one it happened to be open for.

The measured cost, on this machine (macOS 15, arm64), with the real daemon and
a seven-host fleet:

| | resident set | CPU |
| --- | --- | --- |
| **idle, the pulldown never opened** | **45.5 MB** (35.8 min, 45.5 max over 60 s) | **about 1.6 %** of one core |
| the pulldown open | 107 MB | about 8 % of one core |

**What it costs against the terminal client.** The same fleet, the same
**final** release build (11,979,536 bytes), sampled every two seconds for
twenty-four seconds on this machine (macOS 15, arm64), with `footprint`'s
physical footprint beside the resident set:

| | resident set (min / median / max) | physical footprint |
| --- | --- | --- |
| **the TUI** (`gregg`) | 3,168 / **3,168** / 3,168 KB | 2,352 KB (2.3 MB) |
| **the client daemon** — the poller, shared by both frontends | 5,184 / **5,184** / 5,232 KB | 4,128 KB (4.0 MB) |
| **the GUI**, the pulldown never opened | 46,912 / **46,928** / 47,056 KB | 14 MB |
| **the GUI**, the pulldown built and hidden | 24,464 / **24,464** / 24,496 KB | 22 MB |
| **the GUI**, the pulldown open | 38,512 / **41,856** / 41,936 KB | 26 MB |

The **physical footprint** is the honest number on macOS, and it is
monotonic: **14 MB** before the pulldown has ever been opened, **22 MB** once
the window exists but is hidden, **26 MB** with it on screen — against **2.3 MB**
for the TUI and **4.0 MB** for the daemon that does the polling. So the GUI
costs about **six times** the TUI before it is opened and about **eleven
times** with its window on screen.

The deferred window is worth about **12 MB** of footprint — the gap between the
first GUI row and the last. The earlier measurement put it at **37 MB**, and
that was `ps` RSS, which is the inflation this section is about: the same
window costs a twelfth of its resident-set difference once the shared pages are
counted once.

The **resident set** is the number `ps` reports, and it is not monotonic
because on macOS it counts shared, clean, reclaimable pages — the dyld shared
cache, the system font collections — which the system hands back at its own
pace. A *fresh* process reports its high-water mark: that is why the
never-opened GUI, which had just started, reads higher than the one that had
been open and dismissed. The resident set says the GUI is roughly **fifteen
times** the TUI's before it is opened and **thirteen times** with its window
open; the footprint says what the machine actually pays.

What the difference is made of is Slint's software renderer and the window
server, not the model: the TUI is a terminal renderer with no window, and the
table above says where the difference comes from.

**The fleet costs the same either way, and the GUI polls nothing.** The client
daemon is the poller for both frontends, and the GUI reaches it over the same
local protocol the TUI uses. Measured on the live processes, with the GUI
attached to a seven-host fleet:

| | remote sockets | local sockets |
| --- | --- | --- |
| the client daemon (the poller) | **14 established TCP connections** to the fleet's hosts | the endpoint the frontends attach to |
| the TUI | **none** | 7 Unix sockets (the daemon's endpoint) |
| the GUI | **none** | 4 Unix sockets (the daemon's endpoint) |

`lsof -nP -a -p <pid> -i` on the GUI's process lists **no network socket at
all** — it opens no TCP connection, never opens an HTTP client, and never polls
a host. The GUI is a frontend and the daemon is the poller, and the two
measurements above are the evidence for it.

**Before the pulldown was built on demand** the same idle binary measured
**82 MB** (82.0 MB median over a minute) — so the deferred window is worth
**about 37 MB**, and the idle footprint is now close to what a Slint app costs
with **no window at all** on this desktop.

**The floor is Slint's, not ours.** The same measurements on a *trivial* Slint
app — the same features, the same software renderer — give:

| | resident set |
| --- | --- |
| an event loop with no component at all | 27–35 MB |
| a tray icon and no window | 44 MB |
| a window component, never shown | 62–74 MB |

So a Slint app on this desktop costs about 65 MB before it draws anything, and
a window is about 30 MB of that. There is **no leak**: `leaks` reports 287
leaks for 14 KB, all of them in Apple's own XPC and Objective-C machinery.

Two honest consequences:

- **A background GUI on this desktop still costs tens of megabytes, and that is
  Slint's software renderer and the window server, not the model.** The
  cheapest way to make it smaller would be a different renderer, and Plan 192
  pins the software renderer.
- **The model is not the cost.** The same binary measured before and after the
  hidden-panel rule differs by **0.6 MB** of resident set and **0.06 s** of
  CPU over a minute — noise. The cost is the daemon's document arriving and
  being decoded, which the TUI pays too.
- **Destroying the window does not give the memory back.** Dropping the panel's
  component and watching for ninety-six seconds left the resident set exactly
  where it was (75,168 KB, flat), so the deferred window is a **one-off**
  saving: it is worth about thirty megabytes of resident set — **twelve** of
  physical footprint — to a GUI that has never been opened, and nothing to one
  that has.
- **macOS reclaims most of it over hours.** A five-hour-old instance of the
  same binary measured **14–30 MB** — the dirty pages the allocator was
  holding are purged under the system's memory pressure. The number `ps`
  reports for a *fresh* process is the high-water mark, not the steady state.

## Build

```bash
# from the repository root
cargo build --manifest-path apps/gregg-gui/Cargo.toml
cargo build --manifest-path apps/gregg-gui/Cargo.toml --release
cargo test  --manifest-path apps/gregg-gui/Cargo.toml

# or from this directory
cd apps/gregg-gui
cargo build --release
```

### Toolchain

**Rust >= 1.92** is required, because Slint 1.18.1 declares
`rust-version = "1.92"`. This is higher than the root workspace's MSRV of
1.89, which is exactly why this crate is its own workspace (see below).

`rust-toolchain.toml` in this directory pins the `stable` channel, which is
1.99.1 today. `rustup` resolves a toolchain file from the *current working
directory*, so building from inside `apps/gregg-gui/` uses this file and
building from the repository root uses the root's `rust-toolchain.toml` —
both pin `stable`, so both resolve to the same toolchain.

The Slint compiler ships inside the `slint-build` crate, so **no extra
system tooling is needed**: no cmake, no clang, no C++ toolchain, no
headless display. The software renderer is pure Rust.

### Independent workspace

This crate is its own workspace root:

```toml
[workspace]
resolver = "2"
```

The root `Cargo.toml` lists `apps/gregg-gui` under `exclude`, so the root's
`cargo test --workspace` and its MSRV CI job never see Slint's toolchain
floor. This directory has **its own `Cargo.lock`** (`apps/gregg-gui/Cargo.lock`),
which is not the root workspace's lockfile and is not affected by it.

## CI

Because this workspace is separate, **no root job builds or tests it** — so it
has a job of its own. The `gui` job in `.github/workflows/ci.yml` runs on
**macOS, Windows and Linux**, natively, and:

- checks the format, the lints (`-D warnings`), the tests and a release build
  of this workspace, plus on **Linux** the separate `sni-host` helper crate's
  format, lints and tests;
- on **Linux**, runs a native tray exercise against a **real
  `StatusNotifierItem` host**: `apps/gregg-gui/native/linux-tray.sh` runs
  `sni-host` in three passes, each under its own `dbus-run-session`:
  `--mode with-host`, where `sni-host` owns `org.kde.StatusNotifierWatcher`,
  starts the GUI, and asserts that the GUI registered an item whose
  **counts-only tooltip** carries the live fleet status (and must **not** name
  a host), whose native context menu carries exactly `Quit Gregg` and nothing
  else (the exercise compares the whole label list, not a substring), and that
  the GUI's `pulldown=placed` line puts the pulldown **inside** the work area it
  reported; `--mode no-host`, on a bus with **no** host, where it
  asserts that the GUI reports `tray=unavailable` and keeps running; and
  `--mode watcher-lifecycle`, which owns the watcher name without a registered
  host, runs two host registration/disappearance cycles, requires a **new live
  D-Bus tray item** on each reappearance, and checks that the fallback opens
  without the explicit panel flag;
- on **Windows**, proves the **core** client-daemon launch path first, with
  the CLI and no GUI involved: `gregg daemon restart` takes the launch lock and
  spawns a daemon, `gregg daemon status` identifies it through the daemon's own
  handshake, and `gregg daemon stop` releases it. That is the path the terminal
  client takes, and it is checked on its own so the GUI is not what proves it.
  Then the exercise starts the GUI and proves it created a **native top-level
  window** for its process, and that the client daemon it launched is running
  and really polling the remote.

Both exercises **wait** for the GUI's `pulldown=placed` line, within their own
timeouts, rather than reading the output once: the line is printed when the
pulldown's native window exists, and the native window is created on the event
loop's own terms — so the line comes when it comes.

`scripts/check-gui.sh` runs the same format, lint, test and build checks on a
developer machine (including the Linux-only `sni-host` checks), and prints the
release binary's size.

The Windows exercise does **not** claim that the notification-area icon was
*rendered*: the CI runner is session 0 with no `explorer.exe`, so there is no
notification area to observe. What it proves is that the native window and the
native tray path start without error on a native Windows host. The
**interactive** desktop runs — a visible icon in a real notification area, a
real GNOME session — are still outstanding, and are still not claimed.

## Dependencies

### Direct dependencies

```
gregg-gui v0.1.0 (/Users/davidbowman/projects/gregg/apps/gregg-gui)
├── gregg v1.0.15 (/Users/davidbowman/projects/gregg/crates/gregg)
├── slint v1.18.1
└── tokio v1.54.0
[build-dependencies]
└── slint-build v1.18.1
```

- **`gregg`** — the existing core library, by path. The GUI renders the same
  reducer output the TUI renders. Pulling it in drags Ratatui and Crossterm
  in transitively; that is expected and accepted for this plan (the point of
  Part B is to *measure* that cost, not to speculate about it). See
  "Measured cost" below.
- **`slint`** — the UI toolkit.
- **`tokio`** — the client-daemon attachment is asynchronous
  (`ensure_running` and `FrameStream::next` are `async`), and it runs on a
  background thread beside Slint's main-thread event loop.
- **`slint-build`** — compiles `src/ui/main.slint` at build time.
- **`objc2` + `objc2-app-kit`** — **macOS only**, and only for the `NSApplication`
  and `NSWindow` features. They exist so the GUI can activate itself when it
  raises the pulldown panel, and so the pulldown's **native window** can be
  told to float over another application's full-screen space; see
  "Application activation" and "Another application's full screen" above.
  They never enter the Linux or Windows builds.

### Locked Slint versions

From `apps/gregg-gui/Cargo.lock`:

| Crate         | Version |
| ------------- | ------- |
| `slint`       | 1.18.1  |
| `slint-build` | 1.18.1  |
| `i-slint-compiler` | 1.18.1 |

Both are pinned with `=1.18.1` in `Cargo.toml`. Slint's minor releases carry
language and feature changes, and this workspace's lockfile is maintained
separately from the root workspace's, so an exact pin is what keeps the
lockfile the thing that decides.

### Slint feature list

```toml
slint = { version = "=1.18.1", default-features = false, features = [
    "std",
    "backend-winit",
    "renderer-software",
    "software-renderer-systemfonts",
    "system-tray",
    "compat-1-18",
    "unstable-winit-030",
] }
```

`default-features = false` is load-bearing: Slint's defaults pull in the
femtovg (OpenGL) renderer and its GPU stack.

| Feature | Why it is needed |
| ------- | ---------------- |
| `std` | The standard-library backend. Slint's `no_std` mode is not usable with the `winit` backend or the system tray. |
| `backend-winit` | The windowing backend that draws the panel on Linux, macOS and Windows. |
| `renderer-software` | The CPU renderer. It needs no GPU, no OpenGL/Metal shader toolchain and no GPU driver, which keeps the build free of graphics system dependencies and the binary portable. |
| `software-renderer-systemfonts` | System font discovery for the software renderer. Without it the software renderer has no font to draw text with, and every label renders blank. |
| `system-tray` | The native tray entry (`NSStatusItem` on macOS, the notification area on Windows, `StatusNotifierItem` on Linux). Required by the `SystemTrayIcon` component. |
| `compat-1-18` | Enables the Slint 1.18 language and version features, so the `.slint` file compiles with 1.18 semantics. The older `compat-1-0`/`compat-1-2` features are not what is wanted: they chain to 1.18 but also imply the software renderer as the default. |
| `unstable-winit-030` | The `slint::winit_030` module, which is the **only** way to ask the display for its own bounds. The panel has to know where the screen ends so it can never open off it, and Slint's stable API exposes no screen information at all. The winit backend is already in this build through `backend-winit`, so the feature adds **no new crate and no new code to the binary** — it only exposes the module that re-exports what is already there. "Unstable" means Slint may move the module in a future minor release; this crate pins Slint **exactly** (`=1.18.1`), so that cannot happen underneath us: a move would be a deliberate version bump and a compile error, not a silent change. |

Deliberately **not** enabled: `renderer-femtovg`, `renderer-skia`,
`renderer-wgpu`, `backend-qt`, `accessibility`.

### Resolved dependency tree

The full tree is in [`dependency-tree.txt`](dependency-tree.txt), generated
with:

```bash
cargo tree --manifest-path apps/gregg-gui/Cargo.toml --prefix none
```

| Measure | Count |
| ------- | ----- |
| Packages in `Cargo.lock` | 604 |
| Distinct package versions in the tree | 352 |
| Unique package names in the tree | 326 |

### Vendored patch: `annotate-snippets` 0.12.9

This workspace carries a vendored crate, `vendor/annotate-snippets`, because
the graph cannot otherwise be resolved: `ratatui` 0.29 (pulled in by the
`gregg` core library) pins `unicode-width =0.2.0` exactly, while Slint's
build-time compiler reaches `annotate-snippets` 0.12.9, which requires
`unicode-width ^0.2.2`. Cargo keeps at most one version of a crate per
semver-compatibility range, so the two requirements cannot be unified.

The vendored copy relaxes that one bound to `unicode-width = "0.2"`. The only
`unicode-width` API the crate uses is
`UnicodeWidthChar::width(ch) -> Option<usize>`, which exists unchanged in
0.2.0, and no source file is modified. It is a build-time-only workaround and
adds no code to the shipped binary. `annotate-snippets` is MIT OR Apache-2.0,
both of which the root workspace's `deny.toml` already allows.

### Vendored patch: `softbuffer` 0.4.8

This workspace also carries `vendor/softbuffer`. `softbuffer` is **not** a new
dependency: Slint's winit backend already uses it to present the software
renderer's frames, and it was already in this graph. The vendored copy changes
**one word** in the macOS backend.

`softbuffer`'s macOS backend hands CoreGraphics a `CGImage` whose pixel format
is declared as `CGImageAlphaInfo::NoneSkipFirst` — *no alpha channel at all*,
the first byte of each pixel is an unused filler. The software renderer writes
a correct premultiplied alpha into that byte, and CoreGraphics throws it away,
so every transparent pixel of a window is presented **opaque**.

For the pulldown that meant the 14 px margin around the card — transparent by
design, so the shadow could show the desktop through it — was presented as a
**thick black frame**, and the card's rounded corners were black squares. The
vendored copy declares `CGImageAlphaInfo::PremultipliedFirst` instead: the same
32-bit layout, with the alpha the buffer already carries. The change is inside
Apple's platform only; every other backend is byte-identical to upstream.

Without this copy the pulldown cannot have a soft shadow or rounded corners
at all on macOS, because the alternative is an opaque window with square
corners and no shadow.

Full rationale, the measurements that established the defect, and the
alternatives that were rejected:
[`vendor/VENDORED-PATCH.md`](vendor/VENDORED-PATCH.md).

## Packaging and install policy

**Decision (Plan 190): the GUI is source-build-only in this phase. No installer,
no bundle, no release asset.**

That is a decision, not an omission. Shipping an installer or a `.app` bundle
would put an unsigned, un-notarized binary in front of operators, and macOS
Gatekeeper would quarantine it — so the first thing a user would meet would be
a warning dialog, which is a worse first impression than a build command. The
cross-platform evidence a shipping decision needs (a native Windows run, a
Linux desktop session with a `StatusNotifierItem` host) does not exist yet
either. The GUI therefore stays a source build until that evidence does.

### The one operator path

**The GUI requires an existing Gregg installation.** It is not a standalone
product and does not bundle a second `gregg`.

The GUI resolves the client daemon in exactly one order, and the order is the
same on every platform:

1. `--gregg <path>` — an explicit absolute path, which must prove it is a
   Gregg client by answering `gregg <version>` to a bounded `version` probe.
2. An **installer-owned `gregg` beside the GUI**. A `gregg` executable in the
   same directory as `gregg-gui` is accepted without a probe, because whoever
   put it there put it there on purpose.
3. Otherwise the GUI exits with an actionable diagnostic naming `--gregg`.

There is no fourth case. It never launches itself, never does a `PATH`
lookup, and never polls the fleet directly.

### Why there is no second daemon

Packaging may include the existing `gregg` binary — it is the *same* binary,
not a second daemon implementation — but the GUI does not need to: the client
daemon is a **per-config, per-user** process with a `0600` socket beside the
config, and the TUI already starts it on demand. The GUI attaches to that
same daemon, so a user who already uses Gregg gets the GUI for free, with no
second daemon and no second configuration.

### When `gregg` is upgraded separately

The GUI and the daemon negotiate the local protocol version at attach time. An
**incompatible or newer** daemon is reported as *incompatible*, with
guidance, and is **never** downgraded or silently replaced. The direction
rules live in the core launcher and are unchanged by the GUI.

### Release assets

There is no GUI release asset, so there is no asset-naming collision with
`gregg` or `greggd` — the assets that exist are untouched by this line. The
binary name `gregg-gui` is deliberately distinct from both, so a GUI build can
never overwrite a `gregg` or `greggd` installation.

### Licensing

The Slint licence path is `LicenseRef-Slint-Royalty-free-2.0`, **not** the GPL
path, and no GPL dependency is added. The royalty-free licence requires
attribution, and the attribution is **in the application**: the pulldown's
`About` button shows the Slint name, the licence identifier and the download
page; the native tray context menu carries `Quit Gregg` and nothing else. It
is verified present in the shipped release binary, not only in the source.

## Measured cost


Release builds, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"` —
the same profile the root workspace uses, so the numbers are comparable with
the TUI's.

The baseline is a **separate throwaway crate** with the same Slint features,
the **same `main.slint` file**, and the same macOS activation code, but with
no dependency on the `gregg` library at all. Building it the same way is what
makes the difference attributable.

| Binary | Size |
| ------ | ---- |
| The GUI before Plan 191 (the separate monitor window) | 10,803,360 bytes (10.3 MiB) |
| The GUI after Plan 191 (the tray pulldown, with host management) | 11,896,608 bytes (11.3 MiB) |
| The GUI with the fleet view as a table of blocks (the previous build) | 12,012,560 bytes (11.5 MiB) |
| The GUI with the compact fleet view and the detail view as the fleet's own block | 11,962,992 bytes (11.4 MiB) |
| The GUI with the pulldown closing when the operator clicks away | 11,979,536 bytes (11.4 MiB) |
| **The GUI now** (the same, and the scroll box reaches the bottom) | **11,979,552 bytes** (11.4 MiB) |
| **Difference** (before Plan 191 → now) | **+1,176,192 bytes (+10.9%)** |
| The same GUI calling `gregg::cli::dispatch` (the rejected alternative) | 14,761,600 bytes |

So the pulldown and the host-management forms cost about **1.02 MiB** more
than the monitor window they replaced. The revised chrome and the metric bars
cost **+66,224 bytes (+0.6%)** on top of Plan 191, the fleet view as a table of
blocks costs **−49,568 bytes (−0.4%)** on top of the two-view fleet table it
replaced — the block's rows are five `Text`s and one bar each instead of five
bar columns and their headings — and the vendored `softbuffer` patch costs
**nothing measurable**: it changes one word in a pixel-format declaration that
was already in the binary.

The **click-away dismissal costs +16,544 bytes (+0.1%)**: it is a focus
callback, an aggregate over five elements, one function, and the macOS mouse
watch. It adds **no new crate** to the build: `block2` — the crate that carries
an Objective-C block, which the monitor's handler is — was **already in this
workspace's graph** through `objc2`, so naming it directly compiles nothing
new (the lockfile still holds the same 604 packages). The watch itself is safe
AppKit API: no event tap and no accessibility permission.

The **layout fix costs +16 bytes**: the hidden panes declare a zero height,
the two views share one box, and the pulldown is narrower. A narrower panel is
not smaller code — it is the same code drawing fewer pixels.

The detail view's rewrite cost **−16,496 bytes (−0.1%)**: the host's block is
drawn by the *one* `HostBlock` component now, so the detail view's own metric
table — a second set of bar columns, a second set of headings and a second
set of column widths — is gone, and the condensed list of groups is a heading
and two `Text`s per row.

**Where that megabyte goes**, from `cargo bloat --release --crates`, which
attributes the linked binary per crate:

| Crate | Before | Now | Change |
| ----- | ------ | --- | ------ |
| `gregg_gui` (the generated Slint code and the GUI's own Rust) | 285.1 KiB | 703.6 KiB | **+418.5 KiB** |
| `std` | 759.8 KiB | 870.7 KiB | +110.9 KiB |
| `toml_edit` | — | 114.7 KiB | +114.7 KiB |
| `i_slint_core` | 452.4 KiB | 527.2 KiB | +74.8 KiB |
| `gregg` | 100.2 KiB | 148.9 KiB | +48.7 KiB |
| `serde_core` | 163.7 KiB | 188.4 KiB | +24.7 KiB |
| the font stack (`harfrust`, `skrifa`, `zeno`, `parley`, `read_fonts`, `fontique`) | 1,356.9 KiB | 1,358.0 KiB | **+1.1 KiB** |
| the SVG stack (`usvg`, `resvg`, `tiny_skia`, `svgtypes`, `roxmltree`, `simplecss`) | 949.4 KiB | 947.3 KiB | **−2.1 KiB** |
| the HTTP and TLS stack (`rustls`, `ring`, `hyper`, `http`, `webpki`, `eggfetch_core`) | — | — | **absent** |

Three things follow, and they are the measurement Plan 191's gate asked for.

1. **The style's own assets did not grow.** The font stack and the SVG stack —
   the bulk of what the `std-widgets` import brings — are unchanged to within
   a kilobyte, because the scroll container had already paid for them. What
   the `Button` and the `LineEdit` add is **418.5 KiB of generated widget
   code**.
2. **Removing `std-widgets` would not be worth it.** The `Button` would have
   to be hand-rolled again, and the `LineEdit` would have to be a text field
   with a caret, a selection and keyboard editing written from scratch. That
   is not a saving of 418 KiB; it is a worse text field for a slightly
   smaller binary. The import is **kept**, with this measurement recorded.
3. **The rejected alternative is measured, not speculated.** Calling
   `gregg::cli::dispatch` from the GUI cost **2,864,992 bytes more**, because
   the dispatcher also reaches the daemon commands, and the daemon reaches
   the HTTP client and its TLS stack. The GUI calls
   `gregg::cli::add_host`, `gregg::cli::remove_host` and
   `gregg::cli::replace_host` instead — the same grammar and store helpers
   `gregg add` and `gregg remove` use — and those crates are absent from the
   binary it builds.

**The earlier baseline, for the record.** Before Plan 191 the comparison was
against a throwaway crate with the same Slint features, the same `main.slint`
and the same activation code but no `gregg` dependency: 9,956,032 bytes
against the GUI's 10,803,360, a difference of 847,328 bytes. That baseline
was itself rebuilt for the 2026-10-21 corrective pass, because the pass gave
the window's lists a scroll container and a scroll container comes from
`std-widgets`: *both* binaries grew by about a megabyte — 1,026,800 and
1,026,816 bytes — and the **difference** stayed where it was, 16 bytes apart
on a ten-megabyte binary. That is what a matched baseline is for: a baseline
that was not rebuilt would have reported the whole growth as the GUI's cost.

(For comparison, Plan 188 measured the same drag against the *scaffold* UI,
before the monitor window existed: 747,936 bytes over an 8,813,296-byte
baseline. The GUI grew on both sides, because the window grew.)

(The `libgregg-*.rlib` in `target/release/deps/` is 18.2 MiB, but that is an
unlinked archive with debug-free but unoptimised object code and heavy
generics; it is not a proxy for what the linker keeps.)

## Measured runtime cost

Plan 190 measured the **monitor window** on macOS (Apple M4 Pro) against a
25-host synthetic fleet, with the measurement window aligned to the daemon's own
start so every configuration is sampled over the same phase of the poll
cadence. CPU is `getrusage`, and "wakeups" is the count of voluntary context
switches — the observable proxy for a sleep/wake cycle.

Those figures are the **monitor window's**. Plan 191 changed the shape, so they
are kept here as the record of that shape and are **not** a claim about the
pulldown.

The pulldown was measured separately, on the same host, against a **one-host**
configuration — the 25-host harness is not in the repository, so it was not
repeated — with the GUI launched against a real client daemon:

| configuration | observed resident memory |
| ------------- | ----------------------- |
| The panel open | **69,792 – 106,496 KB** (68–104 MB) |
| The panel hidden | **66,672 – 78,304 KB** (65–76 MB) |

The spread is wide and the two ranges **overlap**, so the honest reading is
that the pulldown's residency is around **67–104 MB** on this host and that
this measurement cannot cleanly separate the panel from the renderer: the
software renderer and the system-font machinery dominate, and they dominated
Plan 190's 72–83 MB too.

What the samples do say is that the pulldown is **not** lighter in memory
than the monitor window was: the first open-panel run was 106/94/100 MB
against a hidden 78 MB in the same session. One surface instead of two is not
a memory saving. The **request-budget** claim is unaffected — the GUI still
attaches to the same daemon and still adds no request of its own (see
`EVIDENCE.md`) — but the CPU and request figures above are the old shape's
and were not re-measured.

**Corrected on 2026-10-22: the table above is `ps` RSS, and RSS is the wrong
instrument on macOS.** It counts shared, clean, reclaimable pages — the dyld
shared cache, `icudt78l.dat`, the system font collections, the macOS
appearance resources — which every app on the machine maps. The **physical
footprint**, which is what the machine actually pays and what Activity Monitor
shows, was measured on the same build with `footprint`:

| configuration | `ps` RSS | **physical footprint** | dirty | Rust heap (`MALLOC_SMALL`) |
| ------------- | -------- | ---------------------- | ----- | ------------------------- |
| The panel open | 71–92 MB | **18 MB** | ~20 MB | 9 MB |
| The panel hidden | 67–76 MB | **11 MB** | — | 7 MB |

So the per-process cost is roughly a **quarter** of the RSS figure, and the
"72–83 MB resident" is better read as *the size of the shared system frameworks
this process touches*. Three further measured facts, all new:

- **The cost does not scale with the fleet.** 1 host on a 5 s poll: 18 MB
  footprint, 9 MB heap. 25 hosts on a 3 s poll: 19 MB footprint, 9 MB heap.
- **There is no leak.** 150 s of continuous polling left the footprint flat at
  22–24 MB, with RSS fluctuating and no trend.
- **One real lever, and it is not reachable from inside the process.** With
  `MallocSpaceEfficient=1` set **before** the process starts, the heap drops
  from 14 MB to 8 MB and the footprint from 26–28 MB to **14–15 MB**, with the
  CPU unchanged. macOS's malloc reads that variable in `malloc_init()`, before
  `main()` runs — setting it from inside the process was measured and does
  **not** work — so it would have to come from a launcher's environment, an
  `LSEnvironment` plist entry, or a re-exec. `mimalloc` as a global allocator
  was measured and gives **no** gain (13–16 MB heap); a smaller panel is
  worth about 1 MB; and a GPU renderer is not worth its dependency.

Two things worth reading carefully about the old shape's figures:

- **The daemon's wakeup delta is the documented one.** 8,279 alone → ~11,400
  with a frontend attached is about 44 extra wakeups per second, which is the
  "one timer wake per attached frontend every 20 ms" that `clientd/daemon.rs`
  documents. The GUI adds one more frontend to a cost the architecture
  already accepted; it does not add a new kind of cost.
- **The memory is Slint's, not the protocol's.** The rest is the software
  renderer and the system-font machinery.

The measurements are noisy — RSS at the moment of sampling varied by tens of
megabytes for the same configuration — so the numbers above are ranges, not
constants. See `EVIDENCE.md` for the deterministic request-count proof.

## Licence

Gregg is MIT. This crate is MIT, and it adds:

- **Slint** (`slint`, `slint-build`, `i-slint-*`) — licensed
  `GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0`.
  **The path chosen here is the royalty-free
  `LicenseRef-Slint-Royalty-free-2.0`**, not the GPL path. Slint's
  royalty-free desktop licence requires attribution: an "About Slint" entry in
  the application, or a badge linking to the Slint download page.

  **That attribution surface exists.** The text lives in the application, not
  in a README nobody reads: `SLINT_ATTRIBUTION` in `src/main.rs` names Slint,
  the licence identifier and the download page, and the pulldown's **About**
  button shows it; the native tray context menu carries `Quit Gregg` and
  nothing else. The GUI must not ship without it.
- **`annotate-snippets`** (vendored, build-time only) — MIT OR Apache-2.0.

No GPL dependency is added.

## Layout

```
apps/gregg-gui/
├── Cargo.toml            # its own workspace root + [patch.crates-io]
├── Cargo.lock            # its own lockfile
├── rust-toolchain.toml   # pins `stable` (>= 1.92) for this workspace only
├── build.rs              # slint_build::compile("src/ui/main.slint")
├── dependency-tree.txt   # the full resolved tree
├── src/
│   ├── main.rs           # entry point: the pulldown, the tray, wiring, the render push
│   ├── bridge.rs         # the client-daemon attachment, the intents, the frame pump
│   ├── model.rs          # the pure FrontendSnapshot -> GuiViewModel projection
│   ├── hosts.rs          # the configuration mutations, behind an injectable seam
│   ├── placement.rs      # where the pulldown opens, how big it is, how far it may be moved
│   ├── platform.rs       # the per-desktop bits: macOS application activation, the tray's menu
│   ├── state.rs          # where the operator left the pulldown, between runs
│   └── ui/
│       └── main.slint    # the Pulldown and the SystemTrayIcon
└── vendor/
    ├── VENDORED-PATCH.md # why each vendored crate exists
    ├── annotate-snippets/
    └── softbuffer/
```

### The layers

- **`model.rs` is pure.** One daemon document in, one view model out. No
  threads, no channels, no Slint. Every rule the GUI keeps — absent is absent,
  unpolled is not offline, the selection is keyed by stable id, a missing
  value is `—` and never `0` — lives there, where it can be tested without a
  desktop session.
- **`bridge.rs` owns the protocol.** It attaches to the client daemon, reads
  the frame stream, and publishes plain data. It never touches a Slint
  component, owns no HTTP client, no poll scheduler and no history store. The
  `EggPool` and cron intents are *desired state* carried on a `watch` channel:
  the newest value wins, each channel carries a monotonic revision, the worker
  tracks the last delivered revision, a rejected write stays undelivered and is
  retried, a reconnect publishes the **new full** EggPool/cron desired state
  rather than a stale delta, and a delivered reload is not replayed across a
  reconnect.
- **`main.rs` owns the Slint components.** It maps bridge messages onto the
  connection state, projects the document into the view model, and pushes the
  result into the components — on the UI thread, and only when something
  changed.
- **`hosts.rs` owns the configuration mutations.** It describes what the
  operator asked for and performs it through the CLI's own library code,
  behind a seam a test can replace. It never writes a file by itself.
- **`placement.rs` owns where the pulldown opens and how big it is.** The work
  area, the anchor and the clamping are pure functions, so they are tested
  without a desktop session. Slint 1.18 cannot report a layout's preferred
  size to a `.slint` file, so the pulldown's height is *computed* from the
  rows the model has; the numbers the computation uses are written down in
  `placement::metrics`, and a test checks them against the `.slint` file so
  the two cannot drift apart.
- **`state.rs` owns where the operator left the pulldown.** The geometry is
  written to `<config>.gui-state` beside the configuration, and the read is
  bounded and validated: a file that is missing, too large or malformed means
  the operator has not left a placement yet. What it writes is an **offset**
  against the display's anchor corner — not an absolute position — so a
  placement survives a change of display (see [The pulldown opened in the
  middle of the desk](#the-pulldown-opened-in-the-middle-of-the-desk)). The
  file holds **a placement and nothing else**: the pulldown's size follows its
  content, and a remembered size is one the operator cannot change again (see
  [The panel had a band of dead space above the
  fleet](#the-panel-had-a-band-of-dead-space-above-the-fleet)).

## Slint 1.18 notes worth knowing

- `SystemTrayIcon` is a **top-level** component: it is derived with
  `inherits SystemTrayIcon`, never placed inside a `Window`. A tray-rooted
  component does not share `Globals` with a window-rooted one — each instance
  gets its own copy of every global, so shared state has to be pushed into
  each of them explicitly.
- A `SystemTrayIcon` must contain **exactly one `Menu` child**, and no other
  child element types are allowed in it. The menu **may** be inside an `if`:
  Slint 1.18 lowers a conditional menu to a shadow tree that is switched on
  and off with the condition (`i-slint-compiler-1.18.1/passes/lower_menus.rs`),
  and a menu with **no entries** makes the platform detach it — which is how
  the macOS status item is left with no menu, and so with a click that reaches
  the tray's `clicked` callback.
- The tray's `clicked` callback belongs to the `SystemTrayIcon` **item**, and a
  derived component does not re-export an inherited item's callback to the
  language binding: there is no `on_clicked` in Rust. Declare a callback of
  your own and forward the inherited one to it (`TrayIcon.tray-clicked`).
- A tray-rooted component has **no `run()`** and no window accessor; it is
  shown with `show()`/`hide()` (which set its `visible` property), and it
  keeps the event loop alive on its own.
- A property that is **bound** in the `.slint` file is compiled as a
  constant and gets **no Rust setter**. To set the inherited `icon` or
  `tooltip` from Rust, declare a property of your own and bind the inherited
  one to it (see `TrayIcon.tray-icon` and `TrayIcon.status-text`).
- A `Window` may not set both `width` and `min-width` (or `height` and
  `min-height`): the compiler rejects it.
- There **is** a built-in `Button`, in `std-widgets.slint`, and Plan 191 uses
  it: a popover is operated with the pointer already over it, so a button with
  no hover state and no pressed state is a button the operator cannot feel.
  The hand-rolled `ActionButton` this file used before is gone.
- `LineEdit` comes from `std-widgets.slint` too, and it is what makes the
  host-management forms possible: a single-line text field with a placeholder,
  a caret and keyboard editing is not something to re-implement, and a
  half-working one would be worse than none.
- `std-widgets.slint` **is** the style: importing `Button` from it brings the
  style's own assets with it. That cost is measured below.
- The `Palette` global has to be **imported** from `std-widgets.slint`; it is
  not available unqualified.
- `Image::from_rgba8` takes a `SharedPixelBuffer<Rgba8Pixel>` (not a size and
  a byte vector), and `Timer` is created with `Timer::default()` and started
  with `timer.start(mode, interval, callback)`.
