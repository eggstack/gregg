# Plan 196 — Bound no-progress frontend frame retries

Status: in progress

Baseline: `ff06231b20936b4cf9bcb5a6bdcb35df980a37a5`.

## Evidence

The frozen source's frontend frame loop sleeps when fewer than four prefix bytes are buffered, but yields immediately if a valid prefix has arrived and the body is still unavailable. The isolated actual local Unix connection with a withheld Hello body and paused Tokio time recorded **65 read attempts across 64 explicit scheduler yields**. Rust 1.89 rehearsal `52871794989`, job `163678805544`, exact test-only checkout `92004f5f4e9d0723dbc4830f74020a914417be31`, passed and decoded the complete Hello after the body arrived. This is a scheduler-controlled read count, not a wall-time CPU or idle wakeup benchmark.

## Scope

Apply the existing bounded ten-millisecond idle wait on a WouldBlock/no-progress read even when the frame prefix is buffered. Keep positive-read progress yielding, frame bounds, partial buffer ownership, outbound ordered backpressure, cancellation, disconnect/error behavior and the Windows named-pipe API unchanged. No new dependency, transport backend, public network use, daemon polling, UI change or release.

## Acceptance

- Repeat the partial-prefix fixture on the corrected code: two reads (prefix and WouldBlock) while paused and 64 yields, then decode the exact Hello after the body arrives.
- Preserve existing ordered/backpressured request and frontend lifecycle tests. Full native CI includes Linux, Windows and macOS workspace checks, GUI native tests and Rust 1.89 floor.
- Do not claim a specific CPU or battery improvement without native A/B measurement.

Native corrected-source qualification remains pending.
