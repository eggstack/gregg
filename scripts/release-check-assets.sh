#!/usr/bin/env bash
# Validate staged release assets against scripts/release-targets.txt.
#
#   bash scripts/release-check-assets.sh <dist-dir>
#
# The expected asset set is derived from the single target table, so a
# target added to the table but missing from the staged directory (or vice
# versa) fails loudly here instead of shipping a partial draft release.
# Unexpected entries in the staged directory are rejected because the release
# workflow uploads dist/* wholesale, which would publish a stray file.
# Checksum files must contain a lowercase hex digest and the asset name.
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "usage: $0 <dist-dir>" >&2
  exit 1
fi
DIST="$1"
if [[ ! -d "$DIST" ]]; then
  echo "error: staged directory $DIST not found" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGETS_FILE="$SCRIPT_DIR/release-targets.txt"
if [[ ! -f "$TARGETS_FILE" ]]; then
  echo "error: target table $TARGETS_FILE not found" >&2
  exit 1
fi

missing=0
unexpected=0
checked=0
expected_files=""

# Validate one checksum file: exactly one line of the form
# `<64 lowercase hex>  <expected asset>` (a single trailing newline is
# allowed, as sha256sum emits). Comparing the name as a literal string keeps
# regex metacharacters in asset names from weakening the check.
validate_checksum_file() {
  local file="$1"
  local expected="$2"
  local content

  content="$(cat "$file" && printf x)" || return 1
  content="${content%x}"
  if [[ "$content" == *$'\n' ]]; then
    content="${content%$'\n'}"
  fi
  if [[ "$content" == *$'\n'* ]]; then
    return 1
  fi
  if [[ ${#content} -ne $((66 + ${#expected})) ]]; then
    return 1
  fi

  local digest="${content:0:64}"
  local separator="${content:64:2}"
  local name="${content:66}"
  if [[ "$separator" != "  " || "$name" != "$expected" ]]; then
    return 1
  fi
  case "$digest" in
    *[!0123456789abcdef]*) return 1 ;;
  esac
  return 0
}
while IFS= read -r line || [[ -n "$line" ]]; do
  # Strip comments and blank lines.
  row="${line%%#*}"
  row="$(echo "$row" | tr -s '[:space:]' ' ' | sed 's/^ //;s/ $//')"
  [[ -z "$row" ]] && continue
  target="$(echo "$row" | cut -d' ' -f1)"
  suffix="$(echo "$row" | cut -d' ' -sf2)"
  for program in gregg greggd; do
    asset="${program}-${target}${suffix}"
    for f in "$asset" "$asset.sha256"; do
      checked=$((checked + 1))
      expected_files+="$f"$'\n'
      if [[ ! -f "$DIST/$f" ]]; then
        echo "MISSING: $f" >&2
        missing=1
      else
        echo "OK: $f"
        if [[ "$f" == *.sha256 ]]; then
          if ! validate_checksum_file "$DIST/$f" "$asset"; then
            echo "  bad checksum format: $f (expected '<64 lowercase hex>  $asset')" >&2
            missing=1
          fi
        fi
      fi
    done
  done
done < "$TARGETS_FILE"

# Every top-level entry in the staged directory must be one of the expected
# assets or checksum files; the release workflow uploads dist/* wholesale.
entries="$(find "$DIST" -mindepth 1 -maxdepth 1 -print | LC_ALL=C sort)"
while IFS= read -r entry; do
  [[ -z "$entry" ]] && continue
  name="${entry##*/}"
  if ! grep -Fxq -- "$name" <<< "$expected_files"; then
    echo "UNEXPECTED: $name" >&2
    unexpected=1
  fi
done <<< "$entries"

if [[ "$checked" -eq 0 ]]; then
  echo "error: target table produced no expected assets" >&2
  exit 1
fi
if [[ "$missing" -ne 0 ]]; then
  echo "error: one or more expected assets missing or malformed" >&2
  exit 1
fi
if [[ "$unexpected" -ne 0 ]]; then
  echo "error: unexpected entries in $DIST" >&2
  exit 1
fi
echo "All expected assets present ($checked files)"
