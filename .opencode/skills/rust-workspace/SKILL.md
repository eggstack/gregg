---
name: rust-workspace
description: Build, test, and verify the gregg Rust workspace
---

## What I do

Guide agents through building, testing, and verifying changes to the gregg workspace.

## When to use me

Use this when making code changes, adding features, or fixing bugs in any of the five workspace crates (`gregg-protocol`, `gregg-update`, `gregg-host`, `greggd`, `gregg`).

## Build and verify

**Routine local check (fast developer loop):**

```bash
./scripts/check-local.sh          # Linux/macOS
.\scripts\check-local.ps1         # Windows PowerShell
```

Runs `cargo fmt --all -- --check` followed by `cargo test --workspace --all-targets --all-features`. Does not build docs or run release checks.

**Release preflight (non-publishing, manual only):**

```bash
./scripts/check-local.sh --release
```

Adds: Clippy, documentation, clean-tree check, version consistency, per-crate `cargo package --list` (all five members: `gregg-protocol`, `gregg-update`, `gregg-host`, `greggd`, `gregg`), installed-binary v2 loopback smoke, and protocol dry-run.

**Platform-native collector tests (run separately when focused coverage is needed):**

```bash
cargo test -p gregg-host --all-features -- linux     # Linux native
cargo test -p greggd --all-features -- collector::linux     # Linux adapter
cargo test -p gregg-host --all-features -- macos     # macOS native
cargo test -p greggd --all-features -- collector::macos     # macOS adapter
cargo test -p greggd --all-targets --all-features -- collector::windows    # Windows
cargo test -p gregg-host --all-features              # FreeBSD native (runs on FreeBSD CI)
```

**Running a single test:**

```bash
cargo test -p gregg-protocol --all-targets --all-features -- <test_name>
cargo test -p gregg-host --all-targets --all-features -- <test_name>
cargo test -p greggd --all-targets --all-features -- <test_name>
cargo test -p gregg --all-targets --all-features -- <test_name>
```

For Systems endpoint-reload changes, include the production-path bounded
replacement tests in `cargo test -p gregg --all-targets --all-features --lib`
(`replacement_command_polls_only_the_replacement_endpoint` and
`replace_rebuilds_exactly_replacement_targets` live in
`crates/gregg/src/scheduler.rs`; the offline-retry scheduler invariants live
there too).
A successful reload must await the existing bounded scheduler
sender; do not make the channel unbounded or discard replacement-send errors.

**CI note:** GitHub Actions sets `RUSTFLAGS: -D warnings`, making all warnings errors. Local clippy pedantic is a warning only.

For workspace structure, key constraints, and what not to do, see `AGENTS.md`. For deep architecture details, see `architecture/overview.md`.
