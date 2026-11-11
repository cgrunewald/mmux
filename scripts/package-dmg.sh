#!/usr/bin/env bash
# Release package: signed daemons → core (embeds their hashes) → signed mmux.app (+ bundled dist) → styled DMG.
#   scripts/package-dmg.sh                      # → dist/mmux-<version>.dmg
#   MMUX_SIGN_ID=<sha1|name>                    # default: first Developer ID Application identity (by SHA-1)
#   MMUX_SIGN_ID=-                              # ad-hoc: unsigned daemons, ad-hoc app + no DMG signature (CI without certs)
#   NOTARY_PROFILE=<name>                       # notarize + staple (xcrun notarytool store-credentials <name>)
#   NOTARY_KEYCHAIN=<path>                      # keychain holding that profile (default: the default keychain)
#   MMUX_VERBOSE_BUILD=1                        # full build output (default on CI): no grep filters
#   MMUX_SKIP_ICON=1                            # use the committed icns/background (CI: no rsvg-convert/magick)
#   DMGBUILD=<path>                             # default: dmgbuild on PATH, else .venv-dmg/bin/dmgbuild
# Builds only; never launches the app (GUI checks run in the VM: scripts/vm-run.sh).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"; cd "$ROOT"
# dmgbuild: $DMGBUILD, else on PATH, else the repo's .venv-dmg (docs/RELEASING.md)
dmgbuild_path() {
  local d=${DMGBUILD:-}
  [[ -n "$d" ]] || d=$(command -v dmgbuild || true)
  [[ -n "$d" || ! -x "$ROOT/.venv-dmg/bin/dmgbuild" ]] || d="$ROOT/.venv-dmg/bin/dmgbuild"
  [[ -n "$d" ]] || return 1
  echo "$d"
}
#   scripts/package-dmg.sh --which-dmgbuild     # print the dmgbuild this would use (exit 1: none)
if [[ "${1:-}" == --which-dmgbuild ]]; then dmgbuild_path; exit; fi
DMGPY=$(dmgbuild_path) || { echo "dmgbuild missing: python3 -m venv .venv-dmg && .venv-dmg/bin/pip install dmgbuild (found there automatically; or set DMGBUILD)" >&2; exit 1; }
# by SHA-1: the same identity often sits in both the login and System keychains, and a name is then ambiguous
ID="${MMUX_SIGN_ID:-$(security find-identity -v -p codesigning | awk '/"Developer ID Application:/{print $2; exit}')}"
[[ -n "$ID" ]] || { echo "no Developer ID Application identity; set MMUX_SIGN_ID" >&2; exit 1; }
VER="$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' app/Resources/Info.plist)"

# sign <path>: Developer ID + hardened runtime + timestamp, or ad-hoc when ID is "-"
sign() { if [[ "$ID" == - ]]; then codesign --force --sign - "$1"; else codesign --force --options runtime --timestamp --sign "$ID" "$1"; fi; }
# filt <grep args>: the quiet local view; CI keeps the full log so a failed build shows its cause
VERBOSE="${MMUX_VERBOSE_BUILD:-${CI:-}}"; TAILN=3; [[ -n "$VERBOSE" ]] && TAILN=+1
filt() { if [[ -n "$VERBOSE" ]]; then cat; else grep "$@"; fi; }
if [[ "$ID" == - ]]; then echo "note: ad-hoc build (MMUX_SIGN_ID=-): unsigned daemons, ad-hoc app, unsigned DMG"; fi

if [[ "${MMUX_SKIP_ICON:-0}" == 1 ]]; then echo "== 1/6 icon + background: committed (MMUX_SKIP_ICON=1)"
else echo "== 1/6 icon + background"; scripts/make-icon.sh; fi
DIST_SIGN="$ID"; [[ "$ID" == - ]] && DIST_SIGN=""   # ad-hoc: the linker's own signature; nothing to re-sign before hashing
echo "== 2/6 daemons (signed before hashing)"; MMUX_SIGN_ID="$DIST_SIGN" scripts/dist.sh 2>&1 | filt -E '^dist: (signed|universal|staged)|ambiguous|error'
echo "== 3/6 core + app"; cargo build -q --release -p mmux-ffi --bin mmux-ctl; REBUILD_CORE=1 scripts/build-app.sh 2>&1 | filt -vE 'libmmux_ffi.a\[|was built for newer|^ld: warning' | tail -n "$TAILN"
APP="$ROOT/app/build/mmux.app"
echo "== 4/6 bundle daemons"
mkdir -p "$APP/Contents/Resources/dist"
# R-SINGLE: remote payloads (<triple>/mmux, empty hash table) + this Mac's own mmux (Resources/bin, built by
# build-app.sh from target/dist/host/mmux; embeds SHA256SUMS; the CLI tool + local daemon)
( cd target/dist && for f in */mmux SHA256SUMS; do [ "${f%%/*}" = host ] && continue; mkdir -p "$APP/Contents/Resources/dist/$(dirname "$f")"; cp "$f" "$APP/Contents/Resources/dist/$f"; done )
[ -x "$APP/Contents/Resources/bin/mmux" ] || { echo "no Resources/bin/mmux (dist.sh host build failed?)" >&2; exit 1; }
echo "== 5/6 sign app"
sign "$APP/Contents/MacOS/mmux-ctl"
sign "$APP/Contents/Resources/bin/mmux"
sign "$APP"
codesign --verify --deep --strict "$APP"
# the bundled darwin daemons must still match the hashes compiled into the core
( cd "$APP/Contents/Resources/dist" && shasum -a 256 -c SHA256SUMS >/dev/null ) || { echo "bundled daemons != embedded hashes" >&2; exit 1; }
echo "== 6/6 dmg"
mkdir -p dist; DMG="$ROOT/dist/mmux-$VER.dmg"; rm -f "$DMG"
"$DMGPY" -s scripts/dmg-settings.py -D app="$APP" -D bg="$ROOT/app/Resources/brand/dmg-background.tiff" \
  -D icon="$ROOT/app/Resources/mmux.icns" "mmux $VER" "$DMG" >/dev/null
[[ "$ID" == - ]] || codesign --force --timestamp --sign "$ID" "$DMG"
if [[ -n "${NOTARY_PROFILE:-}" && "$ID" != - ]]; then
  xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" ${NOTARY_KEYCHAIN:+--keychain "$NOTARY_KEYCHAIN"} --wait
  xcrun stapler staple "$DMG"
else
  echo "note: not notarized (set NOTARY_PROFILE); Gatekeeper will warn on other Macs"
fi
echo "dmg: $DMG ($(du -h "$DMG" | cut -f1))"
