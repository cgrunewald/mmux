#!/usr/bin/env bash
# The worker's main loop must be the design's worker code as written.
# Extracts the snippet under "The worker's code is the same in both" from
# harness/apps/design.html (tags stripped, entities decoded) and the same span
# of apps/beads-fleet/worker.mjs (from `const server` to the end of
# `app.loop(...)`), then diffs them whitespace-insensitively. Also checks that
# worker.mjs has the snippet's `const app = new App();`.
#   usage: design-diff.sh [design.html] [worker.mjs]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
design="${1:-$repo/harness/apps/design.html}"
worker="${2:-$here/../worker.mjs}"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/bfdiff.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

# the <pre> right after the heading, tags out, entities decoded
awk '/The worker.s code is the same in both/ {on=1; next} on && /<pre>/ {grab=1} grab {print} grab && /<\/pre>/ {exit}' "$design" |
  sed -e 's/<[^>]*>//g' -e 's/&gt;/>/g' -e 's/&lt;/</g' -e 's/&quot;/"/g' -e "s/&#39;/'/g" -e 's/&amp;/\&/g' >"$tmp/design.full"
[ -s "$tmp/design.full" ] || { echo "design-diff: no snippet found in $design" >&2; exit 1; }

# from `const server` to the first line that is exactly `});` after app.loop(
span() { awk '/^const server = / {on=1} on {print} on && /^app\.loop\(/ {loop=1} loop && /^\}\);[[:space:]]*$/ {exit}' "$1"; }
span "$tmp/design.full" >"$tmp/design.loop"
span "$worker" >"$tmp/worker.loop"
[ -s "$tmp/design.loop" ] || { echo "design-diff: no loop in the design snippet" >&2; exit 1; }
[ -s "$tmp/worker.loop" ] || { echo "design-diff: no loop in $worker" >&2; exit 1; }

norm() { tr -d ' \t\r' <"$1" | grep -v '^$' || true; }
if ! diff <(norm "$tmp/design.loop") <(norm "$tmp/worker.loop") >"$tmp/out"; then
  echo "design-diff: worker.mjs's loop differs from the design (whitespace ignored):" >&2
  cat "$tmp/out" >&2
  exit 1
fi
grep -q '^const app = new App();' "$worker" || { echo "design-diff: worker.mjs lacks 'const app = new App();'" >&2; exit 1; }
echo "design-diff: worker.mjs loop == design snippet ($(wc -l <"$tmp/design.loop" | tr -d ' ') lines, whitespace-insensitive)"
