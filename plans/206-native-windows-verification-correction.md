# Plan 206 — Native Windows verification correction

Status: in progress. Initial baseline `94ebd78d75b384cfd87898607311db5f0e6599d7`.
Reconciled onto owner main `1b7630178fd6e56ac5119ce9c65aee08c8adea7c`;
owner Plan 203 is preserved, and the original test-only scope is unchanged.
Reconciled again onto `bd2dffdd763cf70d2297c8365be72c34ca07137e`, preserving
owner Plan 204; the separate baseline full matrix 53134205081 passed all ten
jobs before integration.
Reconciled onto owner main `30501b029b0733b02c9c95ec7a848ee05d60f14e`,
preserving owner Plan 205. Both previously qualified corrective source files and
the registry-only dependency blobs are unchanged. Fresh integrated native
qualification is required after this reconciliation.

The ordinary main run 53079191401 failed native Windows Clippy
(job 164364627284) and GUI Windows tests (job 164364627703). The
independent dependency-adoption PR #16 reproduced both on run 53097159396.
These failures predate that dependency change.

Scope:
- Remove unnecessary raw-string hash delimiters in the five Windows-only
  updater assertions, without changing their literal bytes.
- Normalize CRLF in the GUI's source-only no-document branch guard.
  Bound the guard to the actual branch closing delimiter and require its
  early return before checking the existing thirteen fleet properties.
  The same guard must pass LF and CRLF, fail removal of each property
  even if it appears after the closing delimiter, and fail missing return.
- No product/UI behavior, dependencies, CI workflow or lint changes.

Acceptance: reproduce the old line-ending guard failure and show equal
literal bytes; the existing native suite remains authoritative. Require
the ordinary full native matrix, especially Windows workspace Clippy/tests,
SCM smoke and GUI Windows source guard. Record actual CI before closure.
No release or publication work.

Follow-up: run 53109988599 confirmed the GUI Windows regression passes and
Windows Clippy proceeds to tests. It exposed a stale restart-hint assertion:
the shared PowerShell helper places the quoted global `--config` before
`restart`, while the old assertion expected the equivalent opposite order.
The actual CLI declares the option global and resolves it before dispatch.
Preserve the helper and check both argument orders through the real Clap
parser with the spaced path, without executing a restart. The Windows hint
assertion now expects the canonical rendered form. The native Linux rustfmt
hunk is applied and the exact corrected updater file passes stable rustfmt
locally; fresh native full matrix remains required.
