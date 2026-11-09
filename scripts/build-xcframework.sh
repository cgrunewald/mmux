#!/usr/bin/env bash
# Build MmuxCore.xcframework (aarch64-apple-darwin static lib of crates/mmux-ffi + C header +
# modulemap, module `MmuxCoreFFI`) and the Swift wrapper package into app/Frameworks.
#
#   scripts/build-xcframework.sh            # release build
#   PROFILE=debug scripts/build-xcframework.sh
#   VERIFY=1 scripts/build-xcframework.sh   # also `swift build` + `swift test` the package
#
# Output (app/Frameworks is a SwiftPM package; add it to the app by local path):
#   app/Frameworks/Package.swift
#   app/Frameworks/MmuxCore.xcframework/macos-arm64/{libmmux_ffi.a,Headers/{mmux_core.h,module.modulemap}}
#   app/Frameworks/Sources/MmuxCore/*.swift        (typed wrapper: import MmuxCore)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET=aarch64-apple-darwin
PROFILE="${PROFILE:-release}"
OUT="$ROOT/app/Frameworks"
CRATE="$ROOT/crates/mmux-ffi"

cd "$ROOT"
if [[ "$PROFILE" == release ]]; then
  cargo build -p mmux-ffi --lib --release --target "$TARGET"
else
  cargo build -p mmux-ffi --lib --target "$TARGET"
fi
LIB="${CARGO_TARGET_DIR:-$ROOT/target}/$TARGET/$PROFILE/libmmux_ffi.a"
[[ -f "$LIB" ]] || { echo "missing $LIB" >&2; exit 1; }

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/Headers"
cp "$CRATE/include/mmux_core.h" "$STAGE/Headers/"
cat > "$STAGE/Headers/module.modulemap" <<'MAP'
module MmuxCoreFFI {
    header "mmux_core.h"
    export *
}
MAP
cp "$LIB" "$STAGE/libmmux_ffi.a"
strip -S -x "$STAGE/libmmux_ffi.a" 2>/dev/null || true

mkdir -p "$OUT"
rm -rf "$OUT/MmuxCore.xcframework" "$OUT/Sources" "$OUT/Tests"
xcodebuild -create-xcframework -library "$STAGE/libmmux_ffi.a" -headers "$STAGE/Headers" \
  -output "$OUT/MmuxCore.xcframework" >/dev/null
cp "$CRATE/swift/Package.swift" "$OUT/Package.swift"
cp -R "$CRATE/swift/Sources" "$OUT/Sources"
cp -R "$CRATE/swift/Tests" "$OUT/Tests"
echo "built $OUT/MmuxCore.xcframework ($(du -sh "$OUT/MmuxCore.xcframework" | cut -f1))"

if [[ "${VERIFY:-0}" == 1 ]]; then
  (cd "$OUT" && swift build && swift test)
fi
