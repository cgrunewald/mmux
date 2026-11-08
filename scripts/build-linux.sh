#!/usr/bin/env bash
# Build the workspace's Linux binaries as static musl (default aarch64, for the e2e containers).
#   scripts/build-linux.sh [--target <triple>]... [-p <pkg>]... [--debug | --profile <name>]
# Default packages: mmuxd if it exists, else every workspace package with a binary target.
# Missing crates are skipped, not errors. Output: <target dir>/<triple>/<profile>/<bin>, where the target
# dir is cargo's (honours CARGO_TARGET_DIR / build.target-dir; default ./target). Prints each binary's
# size and path on stdout; exits 0 when the build succeeded.
# Needs: cargo-zigbuild + a zig it can drive (auto-picked; see zigbuild() below).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
targets=() pkgs=() profile=--release pdir=release
while [ $# -gt 0 ]; do
  case "$1" in
    --target) targets+=("$2"); shift 2 ;;
    -p|--package) pkgs+=("$2"); shift 2 ;;
    --debug) profile=; pdir=debug; shift ;;
    --profile) profile="--profile=$2"; pdir=$2; shift 2 ;;
    -h|--help) sed -n '2,6p' "$0"; exit 0 ;;
    *) echo "unknown arg $1" >&2; exit 2 ;;
  esac
done
[ ${#targets[@]} -gt 0 ] || targets=(aarch64-unknown-linux-musl)

# Workspace packages that have at least one bin target (empty when crates/ is empty).
bin_pkgs=$(cargo metadata --no-deps --format-version 1 2>/dev/null | python3 -c '
import json,sys
try: m=json.load(sys.stdin)
except Exception: sys.exit(0)
for p in m["packages"]:
    if any("bin" in t["kind"] for t in p["targets"]): print(p["name"])') || true

if [ ${#pkgs[@]} -eq 0 ]; then
  if grep -qx mmuxd <<<"$bin_pkgs"; then pkgs=(mmuxd); else while read -r p; do [ -n "$p" ] && pkgs+=("$p"); done <<<"$bin_pkgs"; fi
else
  keep=(); for p in "${pkgs[@]}"; do
    if grep -qx "$p" <<<"$bin_pkgs"; then keep+=("$p"); else echo "build-linux: skip $p (no such binary package in workspace yet)" >&2; fi
  done; pkgs=(${keep[@]+"${keep[@]}"})
fi
if [ ${#pkgs[@]} -eq 0 ]; then
  echo "build-linux: nothing to build (no binary crates in the workspace yet; mmuxd not created)" >&2; exit 0
fi

command -v cargo-zigbuild >/dev/null || { echo "build-linux: cargo-zigbuild not installed (cargo install cargo-zigbuild)" >&2; exit 1; }
# cargo-zigbuild 0.23 can't read zig 0.16's version ("Failed to find zig"). Try zigs in
# order: $MMUX_ZIG (mise spec), mise zig@0.16.0, zig on PATH, zig@0.15.2; move on only on
# that specific error.
zig_cands=(); [ -n "${MMUX_ZIG:-}" ] && zig_cands+=("$MMUX_ZIG"); zig_cands+=(zig@0.16.0 path zig@0.15.2)
zigbuild() {  # zigbuild <cargo zigbuild args...>; sets ZIG to the working runner
  local c err rc
  for c in "${zig_cands[@]}"; do
    if [ "$c" = path ]; then command -v zig >/dev/null || continue; ZIG=()
    else command -v mise >/dev/null || continue; ZIG=(mise exec "$c" --); fi  # CI: no mise, zig on PATH
    err=$(mktemp)
    rc=0; ${ZIG[@]+"${ZIG[@]}"} cargo zigbuild "$@" 2>"$err" || rc=$?
    if [ $rc -ne 0 ] && grep -q 'Failed to find zig' "$err"; then
      echo "build-linux: zig via ${c} not usable by $(cargo install --list | grep -o 'cargo-zigbuild v[0-9.]*'), trying next" >&2
      rm -f "$err"; continue
    fi
    cat "$err" >&2; rm -f "$err"; zig_cands=("$c"); [ $rc = 0 ] && echo "build-linux: built with zig $(${ZIG[@]+"${ZIG[@]}"} zig version) ($c)" >&2; return $rc
  done
  echo "build-linux: no usable zig (cargo install --force cargo-zigbuild, or set MMUX_ZIG=zig@<ver>)" >&2; return 1
}
installed=$(rustup target list --installed)
for t in "${targets[@]}"; do grep -qx "$t" <<<"$installed" || rustup target add "$t"; done

# cargo's target dir (CARGO_TARGET_DIR, .cargo/config build.target-dir, else ./target)
tdir=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
pflags=(); for p in "${pkgs[@]}"; do pflags+=(-p "$p"); done
for t in "${targets[@]}"; do
  echo "build-linux: ${pkgs[*]} -> $t" >&2
  zigbuild ${profile:+"$profile"} --target "$t" "${pflags[@]}"
  dir="$tdir/$t/$pdir"
  for p in "${pkgs[@]}"; do
    for b in $(cargo metadata --no-deps --format-version 1 | python3 -c '
import json,sys
for p in json.load(sys.stdin)["packages"]:
    if p["name"]==sys.argv[1]:
        print(" ".join(t["name"] for t in p["targets"] if "bin" in t["kind"]))' "$p"); do
      if [ -f "$dir/$b" ]; then printf '%s  %s\n' "$(du -h "$dir/$b" | cut -f1)" "$dir/$b"; fi
    done
  done
done
