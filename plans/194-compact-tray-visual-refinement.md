# 194: Compact tray visual refinement

Status: in progress; optional source-build preview, not release-qualified.

Base: ff06231b20936b4cf9bcb5a6bdcb35df980a37a5, integrated tray P0–P2 tree, whose prior exact CI 52860146554 passed all ten jobs.

- [x] Group compact view/host and utility actions; retain stable-ID mutation callbacks, the existing tray icon and dismissal model.
- [x] Improve contrast and hierarchy in the existing light/dark palette; keep 412px default width and 348px fleet scroll cap.
- [x] Distinguish live, waiting for a fresh snapshot, disconnected and incompatible attachments, retaining internal selection but clearing previous-attachment display content.
- [x] Use the actual Slint software renderer with synthetic normalized fixture data; verify both palettes, stale/empty states and keyboard traversal without dismissal.
- [ ] Native three-platform CI and interactive acceptance; isolated Xvfb failed to establish permitted local/UNIX display listeners, so software rendering is not native click/placement proof.
- [ ] Independent footprint and idle/update efficiency measurements.

No publication or package release is authorized.
