# Plan 195 — Dedicated GUI bridge runtime

Status: in progress

Baseline: `ff06231b20936b4cf9bcb5a6bdcb35df980a37a5`.

## Scope

The optional GUI already owns a dedicated OS thread for the serial client-daemon bridge. Replace that thread's default multi-thread Tokio runtime with the current-thread scheduler, keeping drivers enabled. Do not change the public IPC protocol, polling ownership, controls, reconnect/terminal classification, resource policy, visual layout, dependencies, or the core Rust floor. Existing launcher lock and Windows pipe blocking tasks must remain available through the blocking pool.

## Acceptance

- Assert the runtime flavor and that a spawned async task executes on the owner thread, while a blocking task executes off that thread.
- Pass the existing native checks including GUI daemon recovery, Windows named-pipe behavior and Linux tray host cycles.
- Compare thread count, startup and tray response, CPU-time deltas and physical footprint/RSS on the same native desktop and controlled local fleet before claiming a performance improvement. No increase in remote polls.
- No release or publication.

The implementation is in progress; native qualification is pending. Historical macOS GUI footprint measurements do not qualify the merged baseline or this candidate.
