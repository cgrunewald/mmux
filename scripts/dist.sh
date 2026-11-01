#!/usr/bin/env bash
# Build mmuxd for every bootstrap target and stage it where mmux-core's bootstrap looks:
#   target/dist/<triple>/mmuxd      (override the dir with MMUX_DIST)
#   scripts/dist.sh [--target <triple>]... [--debug] [--max-mb N]
# Default targets: aarch64-unknown-linux-musl x86_64-unknown-linux-musl aarch64-apple-darwin
#                  x86_64-apple-darwin, plus universal-apple-darwin (lipo) when both darwin builds exist.
# Release builds use the `dist` cargo profile (S4): release + opt-level z, fat LTO, 1 codegen unit, stripped
# (aarch64-darwin: 12.3 MB at opt-level 3 → 7.3 MB; the vendored libghostty-vt stays ReleaseFast);
# defined as [profile.dist] in the workspace Cargo.toml (other release builds are untouched).
# Linux targets are static musl via scripts/build-linux.sh (cargo-zigbuild). Every staged binary must be
# < 15 MB (--max-mb) and a Linux one statically linked, else the target fails. A failed target is
# reported and skipped; the script exits non-zero if any requested target failed.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
DIST=${MMUX_DIST:-$ROOT/target/dist}
targets=() profile=dist max_mb=15
while [ $# -gt 0 ]; do
  case "$1" in
    --target) targets+=("$2"); shift 2 ;;
    --debug) profile=debug; shift ;;
    --max-mb) max_mb=$2; shift 2 ;;
    -h|--help) sed -n '2,11p' "$0"; exit 0 ;;
    *) echo "dist: unknown arg $1" >&2; exit 2 ;;
  esac
done
[ ${#targets[@]} -gt 0 ] || targets=(aarch64-unknown-linux-musl x86_64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin)
cargo metadata --no-deps --format-version 1 | grep -q '"name":"mmuxd"' || { echo "dist: no mmuxd crate in the workspace yet" >&2; exit 1; }

# [profile.dist] lives in the workspace Cargo.toml; MMUX_DIST_OPT overrides its opt-level for experiments.
[ -n "${MMUX_DIST_OPT:-}" ] && export CARGO_PROFILE_DIST_OPT_LEVEL=$MMUX_DIST_OPT
max_bytes=$((max_mb * 1000 * 1000))
failed=() built=()
check() {  # check <triple> <binary>: size budget + static linking
  local sz; sz=$(stat -f %z "$2" 2>/dev/null || stat -c %s "$2")
  if [ "$profile" = dist ] && [ "$sz" -ge "$max_bytes" ]; then
    echo "dist: $1 mmuxd is $sz bytes (budget < ${max_mb} MB)" >&2; return 1
  fi
  case "$1" in *-linux-musl)
    if file "$2" | grep -q 'dynamically linked'; then echo "dist: $1 mmuxd is not static: $(file -b "$2")" >&2; return 1; fi ;;
  esac
  printf 'dist: %-28s %9d bytes  %s\n' "$1" "$sz" "$(file -b "$2" | cut -d, -f1-2)" >&2
}
stage() {  # stage <triple> <binary>
  check "$1" "$2" || return 1
  mkdir -p "$DIST/$1" && cp -f "$2" "$DIST/$1/mmuxd.tmp" && mv -f "$DIST/$1/mmuxd.tmp" "$DIST/$1/mmuxd" && built+=("$1")
}
for t in "${targets[@]}"; do
  echo "dist: mmuxd -> $t ($profile)" >&2
  case "$t" in
    *-linux-musl)
      pf=(--profile "$profile"); [ "$profile" = debug ] && pf=(--debug)
      if scripts/build-linux.sh --target "$t" -p mmuxd "${pf[@]}" >&2; then
        stage "$t" "target/$t/$profile/mmuxd" || failed+=("$t")
      else failed+=("$t"); fi ;;
    *-apple-darwin)
      rustup target list --installed | grep -qx "$t" || rustup target add "$t" >&2 || true
      pf=(--profile "$profile"); [ "$profile" = debug ] && pf=()
      if cargo build "${pf[@]}" -p mmuxd --target "$t" >&2; then
        stage "$t" "target/$t/$profile/mmuxd" || failed+=("$t")
      else failed+=("$t"); fi ;;
    *) echo "dist: unsupported target $t" >&2; failed+=("$t") ;;
  esac
done
if [ -f "$DIST/aarch64-apple-darwin/mmuxd" ] && [ -f "$DIST/x86_64-apple-darwin/mmuxd" ] && command -v lipo >/dev/null; then
  mkdir -p "$DIST/universal-apple-darwin"
  # the universal binary carries both slices: the size budget applies per slice
  lipo -create -output "$DIST/universal-apple-darwin/mmuxd" "$DIST/aarch64-apple-darwin/mmuxd" "$DIST/x86_64-apple-darwin/mmuxd" \
    && built+=(universal-apple-darwin) \
    && echo "dist: universal-apple-darwin $(stat -f %z "$DIST/universal-apple-darwin/mmuxd") bytes ($(lipo -archs "$DIST/universal-apple-darwin/mmuxd"))" >&2
fi
# Release builds: sign the darwin daemons (Developer ID, hardened runtime) BEFORE hashing, so the hashes
# compiled into the app match the signed bytes shipped in the bundle.
if [ -n "${MMUX_SIGN_ID:-}" ]; then
  for f in "$DIST"/*-apple-darwin/mmuxd; do
    codesign --force --options runtime --timestamp --sign "$MMUX_SIGN_ID" "$f" && echo "dist: signed $f" >&2
  done
fi
( cd "$DIST" && for f in */mmuxd; do shasum -a 256 "$f"; done > SHA256SUMS ) 2>/dev/null
echo "dist: staged in $DIST: ${built[*]:-nothing}" >&2
[ -f "$DIST/SHA256SUMS" ] && cat "$DIST/SHA256SUMS" >&2
if [ ${#failed[@]} -gt 0 ]; then echo "dist: FAILED: ${failed[*]}" >&2; exit 1; fi
