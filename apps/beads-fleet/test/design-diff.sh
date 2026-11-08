#!/usr/bin/env bash
# The worker's main loop must be the one the docs show.
# Extracts the ```js block that starts with `// apps/beads-fleet/worker.mjs` from docs/apps.md
# (§1, "The worker is the same code on a devbox and at home") and the same span of
# apps/beads-fleet/worker.mjs (from `const server` to the end of `app.loop(...)`), then diffs
# them whitespace-insensitively. Also checks that worker.mjs has `const app = new App();` and
# that the loop still starts an agent session with the bead's tools (f53: the design's
# `panes.spawn(["claude", …])` became `app.agents.start`; the docs snippet is the reference now,
# harness/apps/design.html keeps the original).
#   usage: design-diff.sh [apps.md] [worker.mjs]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
doc="${1:-$repo/docs/apps.md}"
worker="${2:-$here/../worker.mjs}"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/bfdiff.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

# the fenced block whose first line names worker.mjs
awk 'prev ~ /^```js/ && /^\/\/ apps\/beads-fleet\/worker\.mjs/ {grab=1; prev=$0; next} grab && /^```/ {exit} grab {print} {prev=$0}' "$doc" >"$tmp/doc.full"
[ -s "$tmp/doc.full" ] || { echo "design-diff: no worker.mjs snippet found in $doc" >&2; exit 1; }

# from `const server` to the first line that is exactly `});` after app.loop(
span() { awk '/^const server = / {on=1} on {print} on && /^app\.loop\(/ {loop=1} loop && /^\}\);[[:space:]]*$/ {exit}' "$1"; }
span "$tmp/doc.full" >"$tmp/doc.loop"
span "$worker" >"$tmp/worker.loop"
[ -s "$tmp/doc.loop" ] || { echo "design-diff: no loop in the docs snippet" >&2; exit 1; }
[ -s "$tmp/worker.loop" ] || { echo "design-diff: no loop in $worker" >&2; exit 1; }

norm() { tr -d ' \t\r' <"$1" | grep -v '^$' || true; }
if ! diff <(norm "$tmp/doc.loop") <(norm "$tmp/worker.loop") >"$tmp/out"; then
  echo "design-diff: worker.mjs's loop differs from the docs snippet (whitespace ignored):" >&2
  cat "$tmp/out" >&2
  exit 1
fi
grep -q '^const app = new App();' "$worker" || { echo "design-diff: worker.mjs lacks 'const app = new App();'" >&2; exit 1; }
for want in 'app.agents.start(' 'tags: { bead: bead.id }' 'tools: job.tools' 'yield: "pause"' '"beads.claim"' '"beads.renew"'; do
  grep -qF "$want" "$tmp/worker.loop" || { echo "design-diff: the loop lost $want" >&2; exit 1; }
done
echo "design-diff: worker.mjs loop == docs/apps.md snippet ($(wc -l <"$tmp/doc.loop" | tr -d ' ') lines, whitespace-insensitive)"
