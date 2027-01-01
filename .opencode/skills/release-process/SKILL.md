---
name: release-process
description: Manual release procedure for gregg crates to crates.io
---

## What I do

Guide maintainers through the manual release process for publishing gregg crates.

## When to use me

Use this when preparing a new release of gregg to crates.io and GitHub.

## Prerequisites

- Authenticated crates.io access (`cargo login`)
- Permission to push tags to `eggstack/gregg`
- Permission to create a GitHub Release
- Clean local checkout of the intended release commit
- All workspace crate versions updated consistently

## Release steps

### 1. Sync and verify clean tree

```bash
git fetch origin
git switch main
git pull --ff-only origin main
git status --short
```

### 2. Verify version consistency

The root workspace version is authoritative. All member manifests must contain `version.workspace = true`. Inter-crate dependency versions must match workspace version exactly.

### 3. Run local release preflight

```bash
./scripts/check-local.sh --release
```

### 4. Dry-run and publish gregg-protocol

```bash
cargo publish -p gregg-protocol --dry-run --locked
cargo publish -p gregg-protocol --locked
```

Wait for crates.io availability before continuing.

### 4b. Dry-run and publish gregg-update

The shared updater is a publishable member so the path + version
dependencies from `greggd`/`gregg` keep working on crates.io:

```bash
cargo publish -p gregg-update --dry-run --locked
cargo publish -p gregg-update --locked
```

Wait for crates.io availability before continuing.

### 4c. Dry-run and publish gregg-host

Native telemetry is a versioned dependency of `greggd`, so it must be on
crates.io before the daemon dry-run resolves:

```bash
cargo publish -p gregg-host --dry-run --locked
cargo publish -p gregg-host --locked
```

Wait for crates.io availability before continuing.

### 5. Dry-run dependent crates

```bash
cargo publish -p greggd --dry-run --locked
cargo publish -p gregg --dry-run --locked
```

Publication order is mandatory: `gregg-protocol` → `gregg-update` →
`gregg-host` → `greggd` → `gregg`.

### 6. Publish daemon and client

```bash
cargo publish -p greggd --locked
cargo publish -p gregg --locked
```

### 7. Install and smoke-test

```bash
cargo install greggd --version "=$VERSION" --locked
cargo install gregg --version "=$VERSION" --locked
```

### 8. Create and push annotated tag

```bash
git tag -a "$TAG" -m "gregg $VERSION"
git push origin "$TAG"
```

The tag triggers `.github/workflows/release-binaries.yml` which verifies
workspace/tag version equality and crates.io visibility, builds the five
required targets (Linux x86_64/aarch64 with glibc 2.17 via cargo-zigbuild,
macOS Intel/ARM64, Windows x86_64), runs `version`/`--help` and a loopback
`greggd` smoke before hashing, and assembles a **draft** GitHub Release with
`<program>-<target>[.exe]` assets plus `<asset>.sha256`, `install.sh`, and
`install.ps1`. The workflow creates a draft or `--clobber`-updates an existing
draft and hard-fails if the release is already published; it never calls
`cargo publish`, `git tag`, or pushes commits, and never auto-publishes.
`scripts/release-check-assets.sh` validates that the staged directory contains
exactly the expected executables and `.sha256` files and rejects any
unexpected entry, because the workflow uploads `dist/*` wholesale.
Each `.sha256` asset is exactly one ASCII LF-terminated `<hash>  <asset>`
line (the workflow uses `[System.IO.File]::WriteAllText`, never
`Set-Content`, whose CRLF fails `scripts/release-check-assets.sh`), and the
Windows CI job also parses `packaging/install.ps1` in Windows PowerShell 5.1
because the `pwsh` parse gate cannot catch PS7-only syntax such as the ternary
operator.

### 9. Publish the GitHub Release (manual)

The draft contains the prebuilt binaries. Review it, then publish:

```bash
gh release edit "$TAG" --draft=false
# or: GitHub UI → Releases → draft → Publish
```

Via GitHub CLI initial creation (if not using the workflow):

```bash
gh release create "$TAG" \
  --title "Gregg $VERSION" \
  --notes-file /path/to/release-notes.md \
  --verify-tag
```

Binary installation (binary-bearing releases, starting with `v1.0.12`):

```bash
curl -fsSL https://github.com/eggstack/gregg/releases/latest/download/install.sh \
  | bash -s -- gregg \
  && export PATH="$HOME/.local/bin:$PATH"
curl -fsSL https://github.com/eggstack/gregg/releases/latest/download/install.sh | sudo bash -s -- greggd
```

Pipe to `bash`, never `sh` (`install.sh` needs bash; `sh` is dash on
Debian/Ubuntu). The trailing parent-shell `export` makes the rootless client
immediately resolvable (a piped child installer cannot change its parent's
environment); the profile edit persists only for future shells. Do not present
a source-only release tag as an available installer asset. Cargo remains the
fallback for source-only hosts (Linux ARMv7, Windows ARM64) and whenever a
prebuilt asset is absent with HTTP 404; checksum/version mismatches never fall
back.

Rerunning an installer at the same scope replaces that scope's component
in place (install vs update is reported; foreign destinations are never
overwritten). `gregg update` / `greggd update` upgrade the exact invoked
binary; `gregg uninstall` / `greggd uninstall` (`--dry-run`, `--purge`)
remove only the exact invoked binary plus owned startup integration,
preserving config by default.

`install.sh`/`install.ps1` are binary-first: they map `uname -s`/`uname -m`
(or Windows arch) to the contract target, download
`https://github.com/eggstack/gregg/releases/latest/download/<asset>` (or
`.../download/vX.Y.Z/<asset>` for pinned), verify SHA-256 and candidate
`version`, trap cleanup, install to `/usr/local/bin` (root) or
`$HOME/.local/bin` (`%ProgramFiles%\Gregg` vs `%LOCALAPPDATA%\Gregg`), and
only fall back to `cargo install --locked` (with `="X.Y.Z"` when pinned) for
source-only hosts (Linux ARMv7, Windows ARM64) or an HTTP-404 missing release
asset. A checksum/version mismatch is a hard error with no
Cargo fallback; staged `greggd` acquisition converges with the prebuilt
replacement and startup/config finalization path, including SCM-safe
stop/replace/register/restart on Windows (the PowerShell installer stops an
owned client daemon before replacing `gregg.exe` and restores it if the copy
fails, for both Administrator and user-local same-scope replacements while an
Administrator install still registers no per-user startup entry); installers
never silently invoke `sudo`. On Unix, a non-root install whose `$HOME/.local/bin` is absent from
`PATH` persists it to the user profile for future shells (idempotent,
`--no-shell-profile` opts out, system installs never touch profiles);
uninstall never removes that generic PATH entry.

On Unix, a non-root same-scope `greggd` bootstrap replacement captures valid
default-config health before overwriting the destination. A previously running
user-local daemon is reactivated through the new binary's config-specific
`stop` + `croncheck`; first installs and stopped daemons remain stopped. The
prebuilt and staged-Cargo paths share this finalization, and activation failure
after replacement is reported nonzero with an exact retry command. Update and
uninstall permission diagnostics use shared platform-aware guidance: Unix keeps
`sudo`, while Windows names an Administrator terminal/PowerShell and never
prints `sudo`; Windows copy-paste hints are PowerShell `& 'exe' [--config 'cfg']`
invocations with single-quoted literals. Shared hints quote the executable and
any selected `--config` and preserve `--purge`; `greggd update` revalidates
Windows SCM ownership before mutation and after any stop, leaving a stopped
service stopped.

## Publication order

**Mandatory:** `gregg-protocol` → `gregg-update` → `gregg-host` → `greggd` → `gregg`

## Policy

- A published crates.io version is immutable
- No automation publishes crates, bumps versions, or creates tags
- The release workflow may create/update **only** a draft GitHub Release from
  prebuilt binaries; final publication remains manual
- Ordinary CI (`ci.yml`) never publishes or builds release binaries
- See `RELEASING.md` for the full operator runbook
