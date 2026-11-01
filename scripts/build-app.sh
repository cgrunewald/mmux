#!/usr/bin/env bash
# Build mmux.app headlessly: MmuxCore.xcframework (if missing) → swift build → app bundle.
#   scripts/build-app.sh                 # release → app/build/mmux.app
#   CONFIG=debug scripts/build-app.sh
#   REBUILD_CORE=1 scripts/build-app.sh  # also rebuild the Rust core xcframework
# Run:  app/build/mmux.app/Contents/MacOS/mmux [--offscreen] [--fixture <path>] [--drive]
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CONFIG="${CONFIG:-release}"
cd "$ROOT"
if [[ "${REBUILD_CORE:-0}" == 1 || ! -f app/Frameworks/Package.swift ]]; then
  scripts/build-xcframework.sh
fi
(cd app && swift build -c "$CONFIG" --product mmux)
BIN="$(cd app && swift build -c "$CONFIG" --show-bin-path)/mmux"
APP="$ROOT/app/build/mmux.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/mmux"
cp app/Resources/Info.plist "$APP/Contents/Info.plist"
[[ -f app/Resources/mmux.icns ]] && cp app/Resources/mmux.icns "$APP/Contents/Resources/mmux.icns"
# Rust ctl client next to the app binary (used by --drive for non-JSON lines), if built.
for c in target/release/mmux-ctl target/debug/mmux-ctl; do
  if [[ -x "$c" ]]; then cp "$c" "$APP/Contents/MacOS/mmux-ctl"; break; fi
done
# R-SINGLE: the single `mmux` CLI/daemon binary for "Install Command-Line Tool…" (this Mac's copy,
# embeds the remote hashes; scripts/dist.sh stages it at target/dist/host/mmux), if staged.
if [[ -x "${MMUX_DIST:-target/dist}/host/mmux" ]]; then
  mkdir -p "$APP/Contents/Resources/bin" && cp -f "${MMUX_DIST:-target/dist}/host/mmux" "$APP/Contents/Resources/bin/mmux"
fi
codesign --force --sign - "$APP" >/dev/null 2>&1 || true
echo "built $APP"
