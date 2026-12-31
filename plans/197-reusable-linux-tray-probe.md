# 197: Reusable Linux tray probe worker

Status: in progress; follow-up to integrated tray qualification #13.

The previous five-second probe created an OS thread, current-thread Tokio runtime, and D-Bus connection per tick. Keep the initial synchronous decision and one-second deadline, but reuse one bounded dedicated local probe worker and session connection. Query a fresh uncached host property each time; discard the connection on any error or timeout. Dropping the sender ends the worker after outstanding bounded work. The GUI bridge, fallback window, tray generation and five-second cadence are unchanged.

- [ ] Actual worker ID reused across bounded requests; sender drop stops the worker.
- [ ] Isolated native SNI host observes one actual D-Bus sender across initial query, two host appearance/disappearance cycles, then a different sender after targeted watcher property failure and successful registration.
- [ ] Native CI and no new dependency or protocol behavior change.
- [ ] Measure net idle RSS/wakeups on a real desktop if evaluating resource footprint. Reduced creation frequency does not itself establish a lower memory footprint.

No publication or deployment.
