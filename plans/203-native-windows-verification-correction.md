# Plan 203 — Native Windows verification correction

Status: in progress. Baseline `94ebd78d75b384cfd87898607311db5f0e6599d7`.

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
