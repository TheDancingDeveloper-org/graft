#!/bin/sh
# Fail when public release text names graft-internal identifiers.
# Usage: check-public-notes.sh <file>...
#
# Public notes (changes/*.md fragments, CHANGELOG.md sections, GitHub release
# notes) must read from a user's point of view. Rejected, case-sensitively:
#   - 64-hex changeset or object ids
#   - work-item ids (WI-1234)
#   - session ids (ses_...)
#   - graft line names (backlog-N) and batch branches/numbers
#     (graft/batch-N, "batch #N", "batch N")
set -eu

[ "$#" -gt 0 ] || { echo "usage: check-public-notes.sh <file>..." >&2; exit 2; }

hex64='(^|[^0-9a-fA-F])[0-9a-f]{64}([^0-9a-fA-F]|$)'
bad=0
for f in "$@"; do
  [ -f "$f" ] || { printf 'missing %s\n' "$f" >&2; bad=1; continue; }
  hits=$(grep -n -E -e "$hex64" \
        -e '\bWI-[0-9]+' \
        -e '\bses_[0-9A-Za-z]+' \
        -e '\bbacklog-[0-9]+' \
        -e 'graft/batch-[0-9]+' \
        -e '\b[Bb]atch #?[0-9]+\b' "$f" || true)
  if [ -n "$hits" ]; then
    printf '%s\n' "$hits" | sed "s|^|$f:|" >&2
    bad=1
  fi
done
if [ "$bad" -ne 0 ]; then
  echo "internal identifiers found in public release text (see above)" >&2
  exit 1
fi
