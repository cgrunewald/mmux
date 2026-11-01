#!/usr/bin/env bash
# Release package: signed daemons → core (embeds their hashes) → signed mmux.app (+ bundled dist) → styled DMG.
#   scripts/package-dmg.sh                      # → dist/mmux-<version>.dmg
#   MMUX_SIGN_ID=<sha1|name>                    # default: first Developer ID Application identity (by SHA-1)
#   NOTARY_PROFILE=<name>                       # notarize + staple (xcrun notarytool store-credentials <name>)
# Builds only; never launches the app (GUI checks run in the VM: scripts/vm-run.sh).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"; cd "$ROOT"
# by SHA-1: the same identity often sits in both the login and System keychains, and a name is then ambiguous
ID="${MMUX_SIGN_ID:-$(security find-identity -v -p codesigning | awk '/"Developer ID Application:/{print $2; exit}')}"
[[ -n "$ID" ]] || { echo "no Developer ID Application identity; set MMUX_SIGN_ID" >&2; exit 1; }
VER="$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' app/Resources/Info.plist)"
DMGPY="${DMGBUILD:-$(command -v dmgbuild || true)}"
[[ -n "$DMGPY" ]] || { echo "dmgbuild missing: python3 -m venv .venv-dmg && .venv-dmg/bin/pip install dmgbuild; DMGBUILD=.venv-dmg/bin/dmgbuild" >&2; exit 1; }

echo "== 1/6 icon + background"; scripts/make-icon.sh
echo "== 2/6 daemons (signed before hashing)"; MMUX_SIGN_ID="$ID" scripts/dist.sh 2>&1 | grep -E '^dist: (signed|universal|staged)|ambiguous|error'
echo "== 3/6 core + app"; cargo build -q --release -p mmux-ffi --bin mmux-ctl; REBUILD_CORE=1 scripts/build-app.sh 2>&1 | grep -vE 'libmmux_ffi.a\[|was built for newer|^ld: warning' | tail -3
APP="$ROOT/app/build/mmux.app"
echo "== 4/6 bundle daemons"
mkdir -p "$APP/Contents/Resources/dist"
# R-SINGLE: remote payloads (<triple>/mmux, empty hash table) + this Mac's own mmux (Resources/bin, built by
# build-app.sh from target/dist/host/mmux; embeds SHA256SUMS; the CLI tool + local daemon)
( cd target/dist && for f in */mmux SHA256SUMS; do [ "${f%%/*}" = host ] && continue; mkdir -p "$APP/Contents/Resources/dist/$(dirname "$f")"; cp "$f" "$APP/Contents/Resources/dist/$f"; done )
[ -x "$APP/Contents/Resources/bin/mmux" ] || { echo "no Resources/bin/mmux (dist.sh host build failed?)" >&2; exit 1; }
echo "== 5/6 sign app"
codesign --force --options runtime --timestamp --sign "$ID" "$APP/Contents/MacOS/mmux-ctl"
codesign --force --options runtime --timestamp --sign "$ID" "$APP/Contents/Resources/bin/mmux"
codesign --force --options runtime --timestamp --sign "$ID" "$APP"
codesign --verify --deep --strict "$APP"
# the bundled darwin daemons must still match the hashes compiled into the core
( cd "$APP/Contents/Resources/dist" && shasum -a 256 -c SHA256SUMS >/dev/null ) || { echo "bundled daemons != embedded hashes" >&2; exit 1; }
echo "== 6/6 dmg"
mkdir -p dist; DMG="$ROOT/dist/mmux-$VER.dmg"; rm -f "$DMG"
"$DMGPY" -s scripts/dmg-settings.py -D app="$APP" -D bg="$ROOT/app/Resources/brand/dmg-background.tiff" \
  -D icon="$ROOT/app/Resources/mmux.icns" "mmux $VER" "$DMG" >/dev/null
codesign --force --timestamp --sign "$ID" "$DMG"
if [[ -n "${NOTARY_PROFILE:-}" ]]; then
  xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$DMG"
else
  echo "note: not notarized (set NOTARY_PROFILE); Gatekeeper will warn on other Macs"
fi
echo "dmg: $DMG ($(du -h "$DMG" | cut -f1))"
