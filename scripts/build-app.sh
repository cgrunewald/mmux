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
if [[ "${REBUILD_CORE:-0}" == 1 || ! -d app/Frameworks/MmuxCore.xcframework ]]; then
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
cp app/Resources/mmux-app-bridge.js "$APP/Contents/Resources/mmux-app-bridge.js"   # f36: app web panel bridge (WebPanel.swift)
# Rust ctl client next to the app binary (used by --drive for non-JSON lines), if built.
# f43: build it first (a fresh per-worker CARGO_TARGET_DIR has none, and a stale release copy would win).
cargo build -q -p mmux-ffi --bin mmux-ctl   # f43
for c in "${CARGO_TARGET_DIR:-target}/debug/mmux-ctl" "${CARGO_TARGET_DIR:-target}/release/mmux-ctl"; do   # f43: the fresh debug build first
  if [[ -x "$c" ]]; then cp "$c" "$APP/Contents/MacOS/mmux-ctl"; break; fi
done
# R-SINGLE: the single `mmux` CLI/daemon binary for "Install Command-Line Tool…" (this Mac's copy,
# embeds the remote hashes; scripts/dist.sh stages it at target/dist/host/mmux), if staged.
if [[ -x "${MMUX_DIST:-target/dist}/host/mmux" ]]; then
  mkdir -p "$APP/Contents/Resources/bin" && cp -f "${MMUX_DIST:-target/dist}/host/mmux" "$APP/Contents/Resources/bin/mmux"
fi
# Ship the same remote payloads the core hashes at compile time.
dist=${MMUX_DIST:-target/dist}
resources="$APP/Contents/Resources/dist"
for payload in "$dist"/*/mmux "$dist"/SHA256SUMS; do
  [[ -f "$payload" ]] || continue
  rel=${payload#"$dist"/}
  [[ "$rel" == host/* ]] && continue
  mkdir -p "$resources/$(dirname "$rel")"
  cp "$payload" "$resources/$rel"
done
codesign --force --sign - "$APP" >/dev/null 2>&1 || true
# os-e2e part 6's drag source (another app that drags files onto a pane; the VM has no compiler)
DRAG="$ROOT/app/build/os-e2e-dragsrc.app"
rm -rf "$DRAG"; mkdir -p "$DRAG/Contents/MacOS"
if xcrun swiftc -O app/Tests/os-e2e/dragsrc.swift -o "$DRAG/Contents/MacOS/dragsrc" 2>/dev/null; then
  printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>' \
    '<key>CFBundleIdentifier</key><string>dev.mmux.os-e2e.dragsrc</string><key>CFBundleExecutable</key><string>dragsrc</string>' \
    '<key>CFBundlePackageType</key><string>APPL</string></dict></plist>' > "$DRAG/Contents/Info.plist"
  codesign --force --sign - "$DRAG" >/dev/null 2>&1 || true
else
  rm -rf "$DRAG"
fi
# os-e2e notification parts: reads the banner's / Dock's AX tree (where to click, the Dock badge)
xcrun swiftc -O app/Tests/os-e2e/axprobe.swift -o app/build/os-e2e-axprobe 2>/dev/null || rm -f app/build/os-e2e-axprobe
echo "built $APP"
