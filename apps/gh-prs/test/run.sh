#!/usr/bin/env bash
# gh-prs proof (bead f61): lib.mjs under `node --test` (a fake gh by absolute path, temp HOME),
# then the app on a 3-machine fake fleet (test/gh_prs.rs, nextest, no retries) with a fake gh
# first on PATH. The real `gh` never runs: it would use the user's GitHub account.
#   usage: apps/gh-prs/test/run.sh
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"

node_bin="${GH_PRS_NODE:-}"
for p in /opt/homebrew/bin/node /usr/local/bin/node /usr/bin/node; do
  if [[ -z "$node_bin" && -x "$p" ]]; then node_bin="$p"; fi
done
[[ -n "$node_bin" ]] || node_bin="$(command -v node)"
export GH_PRS_NODE="$node_bin"

tmp="$(mktemp -d /tmp/ghprXXXXXX)"
trap 'rm -rf "$tmp"' EXIT

# ours: services of a fake fleet (/tmp/mmf…) or the fake gh (/tmp/ghf…) that outlived a run
leftovers() {
  local p cmd
  for p in $(pgrep -f '(prs|probe)\.mjs|/tmp/ghf' || true); do
    cmd="$(ps -o command= -p "$p" 2>/dev/null || true)"
    case "$cmd" in *node*prs.mjs* | *node*probe.mjs*)
      lsof -a -p "$p" -d cwd -Fn 2>/dev/null | grep -q '/apps/gh-prs/bundles/' && echo "$p $cmd" ;;
    *ghf*) echo "$p $cmd" ;;
    esac
  done
  true
}

echo "== node --test (lib.mjs, fake gh)"
(
  export HOME="$tmp/home" XDG_CONFIG_HOME="$tmp/config" XDG_CACHE_HOME="$tmp/cache" XDG_DATA_HOME="$tmp/data"
  mkdir -p "$HOME"
  "$node_bin" --test "$here"/*.test.mjs
)

echo "== fake fleet (nextest, --retries 0)"
cp "$repo/Cargo.lock" "$here/Cargo.lock"
out="$tmp/nextest.out"
status=0
(cd "$repo" && MMUX_AGENTS_TTY=0 CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}" \
  cargo nextest run --manifest-path "$here/Cargo.toml" --retries 0 --no-fail-fast --no-capture 2>&1) | tee "$out" | grep -E '^[0-9]\. |shutdown:|PASS|FAIL|FLAKY|Summary|panicked' || true
grep -qE 'Summary .* [0-9]+ tests? run: [0-9]+ passed' "$out" || status=1
grep -qE 'Summary .*(failed|timed out|flaky|leaky)|FLAKY' "$out" && status=1
[[ "$status" = 0 ]] || tail -40 "$out" >&2

left="$(leftovers)"
if [[ -n "$left" ]]; then
  echo "run.sh: processes left:" >&2
  echo "$left" >&2
  exit 1
fi
echo "no gh-prs service or fake gh left"
exit "$status"
