#!/usr/bin/env bash
# Build the single `mmux` binary (R-SINGLE: CLI + daemon + ctl + open, package mmux-cli) for every
# bootstrap target and stage it where mmux-core's bootstrap looks:
#   target/dist/<triple>/mmux       remote payloads (override the dir with MMUX_DIST)
#   target/dist/host/mmux           this Mac's own copy for scripts/install.sh / the app bundle
#   scripts/dist.sh [--target <triple>]... [--debug] [--max-mb N] [--no-host]
# Remote payloads are built with an EMPTY embedded hash table (MMUX_DIST_MANIFEST → empty file): a binary
# can't contain its own sha256, and a stale table would change every rebuild. So a remote `mmux` doesn't
# bootstrap third hosts. The host copy is built afterwards and embeds SHA256SUMS (it bootstraps remotes).
# Default targets: aarch64-unknown-linux-musl x86_64-unknown-linux-musl aarch64-apple-darwin
#                  x86_64-apple-darwin, plus universal-apple-darwin (lipo) when both darwin builds exist.
# Release builds use the `dist` cargo profile (S4): release + opt-level z, fat LTO, 1 codegen unit, stripped
# (aarch64-darwin: 12.3 MB at opt-level 3 → 7.3 MB; the vendored libghostty-vt stays ReleaseFast);
# defined as [profile.ship] in the workspace Cargo.toml (other release builds are untouched).
# Linux targets are static musl via scripts/build-linux.sh (cargo-zigbuild). Every staged binary must be
# < 15 MB (--max-mb) and a Linux one statically linked, else the target fails. A failed target is
# reported and skipped; the script exits non-zero if any requested target failed.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
DIST=${MMUX_DIST:-$ROOT/target/dist}
targets=() profile=ship max_mb=15 host=1
while [ $# -gt 0 ]; do
  case "$1" in
    --target) targets+=("$2"); shift 2 ;;
    --debug) profile=debug; shift ;;
    --max-mb) max_mb=$2; shift 2 ;;
    --no-host) host=0; shift ;;
    -h|--help) sed -n '2,16p' "$0"; exit 0 ;;
    *) echo "dist: unknown arg $1" >&2; exit 2 ;;
  esac
done
[ ${#targets[@]} -gt 0 ] || targets=(aarch64-unknown-linux-musl x86_64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin)
cargo metadata --no-deps --format-version 1 | grep -q '"name":"mmux-cli"' || { echo "dist: no mmux-cli crate in the workspace" >&2; exit 1; }
PKG=mmux-cli BIN=mmux
mkdir -p "$DIST"; EMPTY="$DIST/.empty-manifest"; : > "$EMPTY"

# [profile.ship] lives in the workspace Cargo.toml; MMUX_DIST_OPT overrides its opt-level for experiments.
[ -n "${MMUX_DIST_OPT:-}" ] && export CARGO_PROFILE_DIST_OPT_LEVEL=$MMUX_DIST_OPT
max_bytes=$((max_mb * 1000 * 1000))
failed=() built=()
check() {  # check <triple> <binary>: size budget + static linking
  local sz; sz=$(stat -f %z "$2" 2>/dev/null || stat -c %s "$2")
  if [ "$profile" = dist ] && [ "$sz" -ge "$max_bytes" ]; then
    echo "dist: $1 $BIN is $sz bytes (budget < ${max_mb} MB)" >&2; return 1
  fi
  case "$1" in *-linux-musl)
    if file "$2" | grep -q 'dynamically linked'; then echo "dist: $1 $BIN is not static: $(file -b "$2")" >&2; return 1; fi ;;
  esac
  printf 'dist: %-28s %9d bytes  %s\n' "$1" "$sz" "$(file -b "$2" | cut -d, -f1-2)" >&2
}
stage() {  # stage <triple> <binary>
  check "$1" "$2" || return 1
  mkdir -p "$DIST/$1" && cp -f "$2" "$DIST/$1/$BIN.tmp" && mv -f "$DIST/$1/$BIN.tmp" "$DIST/$1/$BIN" && built+=("$1")
  rm -f "$DIST/$1/mmuxd"   # pre-R-SINGLE layout
}
export MMUX_DIST_MANIFEST="$EMPTY"   # remote payloads: empty hash table (see header)
for t in "${targets[@]}"; do
  echo "dist: $BIN -> $t ($profile)" >&2
  case "$t" in
    *-linux-musl)
      pf=(--profile "$profile"); [ "$profile" = debug ] && pf=(--debug)
      if scripts/build-linux.sh --target "$t" -p "$PKG" "${pf[@]}" >&2; then
        stage "$t" "target/$t/$profile/$BIN" || failed+=("$t")
      else failed+=("$t"); fi ;;
    *-apple-darwin)
      rustup target list --installed | grep -qx "$t" || rustup target add "$t" >&2 || true
      pf=(--profile "$profile"); [ "$profile" = debug ] && pf=()
      if cargo build "${pf[@]}" -p "$PKG" --bin "$BIN" --target "$t" >&2; then
        stage "$t" "target/$t/$profile/$BIN" || failed+=("$t")
      else failed+=("$t"); fi ;;
    *) echo "dist: unsupported target $t" >&2; failed+=("$t") ;;
  esac
done
if [ -f "$DIST/aarch64-apple-darwin/$BIN" ] && [ -f "$DIST/x86_64-apple-darwin/$BIN" ] && command -v lipo >/dev/null; then
  mkdir -p "$DIST/universal-apple-darwin"; rm -f "$DIST/universal-apple-darwin/mmuxd"
  # the universal binary carries both slices: the size budget applies per slice
  lipo -create -output "$DIST/universal-apple-darwin/$BIN" "$DIST/aarch64-apple-darwin/$BIN" "$DIST/x86_64-apple-darwin/$BIN" \
    && built+=(universal-apple-darwin) \
    && echo "dist: universal-apple-darwin $(stat -f %z "$DIST/universal-apple-darwin/$BIN") bytes ($(lipo -archs "$DIST/universal-apple-darwin/$BIN"))" >&2
fi
# Release builds: sign the darwin daemons (Developer ID, hardened runtime) BEFORE hashing, so the hashes
# compiled into the app match the signed bytes shipped in the bundle.
if [ -n "${MMUX_SIGN_ID:-}" ]; then
  for f in "$DIST"/*-apple-darwin/$BIN; do
    codesign --force --options runtime --timestamp --sign "$MMUX_SIGN_ID" "$f" && echo "dist: signed $f" >&2
  done
fi
( cd "$DIST" && for f in */$BIN; do [ "${f%%/*}" = host ] || shasum -a 256 "$f"; done > SHA256SUMS ) 2>/dev/null
unset MMUX_DIST_MANIFEST
# This Mac's own copy: same code, embeds the SHA256SUMS just written (so it can bootstrap remotes).
if [ $host = 1 ] && [ ${#failed[@]} -eq 0 ]; then
  ht=$(rustc -vV | sed -n 's/^host: //p')
  pf=(--profile "$profile"); [ "$profile" = debug ] && pf=()
  echo "dist: $BIN -> host ($ht, embeds $DIST/SHA256SUMS)" >&2
  if MMUX_DIST="$DIST" cargo build "${pf[@]}" -p "$PKG" --bin "$BIN" --target "$ht" >&2; then
    mkdir -p "$DIST/host" && cp -f "target/$ht/$profile/$BIN" "$DIST/host/$BIN" && check host "$DIST/host/$BIN" || failed+=(host)
    [ -n "${MMUX_SIGN_ID:-}" ] && codesign --force --options runtime --timestamp --sign "$MMUX_SIGN_ID" "$DIST/host/$BIN" >&2
  else failed+=(host); fi
fi
echo "dist: staged in $DIST: ${built[*]:-nothing}" >&2
[ -f "$DIST/SHA256SUMS" ] && cat "$DIST/SHA256SUMS" >&2
if [ ${#failed[@]} -gt 0 ]; then echo "dist: FAILED: ${failed[*]}" >&2; exit 1; fi
