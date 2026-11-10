#!/usr/bin/env bash
# Mobile bindings for crates/mmux-client (docs/mobile.md): Swift package (xcframework) + Kotlin.
#
#   scripts/build-mobile.sh [--debug] [--targets "<triples>"] [--no-kotlin] [--android] [--verify] [--sim] [--check-only]
#
#   default        iOS device + iOS Simulator + macOS staticlibs → crates/mmux-client-ffi/swift/MmuxClientFFI.xcframework,
#                  Swift bindings → crates/mmux-client-ffi/swift/Sources/MmuxClient/Generated/,
#                  Kotlin bindings → $OUT/kotlin (OUT default: <target dir>/mobile)
#   --debug        dev profile (fast; CI)            --targets  Apple triples for the xcframework
#   --android      .so per ABI (arm64-v8a, x86_64) into $OUT/android/jniLibs via cargo-ndk; without the NDK:
#                  `cargo check` for both Android triples (ring's C built by zig as a stand-in compiler)
#   --verify       swift build + swift test on macOS, with a live daemon (`mmux daemon serve --quic`) and a paired identity
#   --sim          xcodebuild test on an iOS Simulator against the same live daemon
#   --check-only   CI: build the requested targets + generate bindings, no xcframework/swift
#
# Never writes under the real $HOME: the live daemon gets a temp HOME/XDG dirs.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

PROFILE=release KOTLIN=1 ANDROID=0 VERIFY=0 SIM=0 CHECK_ONLY=0
TARGETS="aarch64-apple-ios aarch64-apple-ios-sim aarch64-apple-darwin"
while [ $# -gt 0 ]; do
  case "$1" in
    --debug) PROFILE=dev; shift ;;
    --targets) TARGETS="$2"; shift 2 ;;
    --no-kotlin) KOTLIN=0; shift ;;
    --android) ANDROID=1; shift ;;
    --verify) VERIFY=1; shift ;;
    --sim) SIM=1; shift ;;
    --check-only) CHECK_ONLY=1; shift ;;
    -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
    *) echo "build-mobile: unknown argument $1" >&2; exit 2 ;;
  esac
done
[ "$PROFILE" = dev ] && PDIR=debug || PDIR=release

TDIR=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
OUT=${OUT:-$TDIR/mobile}
PKG=crates/mmux-client-ffi/swift
# match Package.swift `platforms` (C objects from ring default to the SDK's version)
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-12.0} IPHONEOS_DEPLOYMENT_TARGET=${IPHONEOS_DEPLOYMENT_TARGET:-15.0}
LIB=libmmux_client_ffi
mkdir -p "$OUT"
step() { printf '\n== %s\n' "$*" >&2; }

# 1. host cdylib → bindings (UniFFI library mode reads the metadata from the compiled library)
step "host cdylib + bindgen"
cargo rustc -p mmux-client-ffi --lib --profile "$PROFILE" --crate-type cdylib >&2
HOSTLIB="$TDIR/$PDIR/$LIB.dylib"; [ -f "$HOSTLIB" ] || HOSTLIB="$TDIR/$PDIR/$LIB.so"
bindgen() { cargo run -q -p mmux-client-ffi --features cli --bin uniffi-bindgen -- generate --library "$HOSTLIB" --no-format "$@"; }
rm -rf "$OUT/swift-gen" && bindgen --language swift --out-dir "$OUT/swift-gen" >&2
for f in MmuxClient.swift MmuxClientFFI.h MmuxClientFFI.modulemap; do
  [ -s "$OUT/swift-gen/$f" ] || { echo "build-mobile: bindgen produced no $f" >&2; exit 1; }
done
if [ "$KOTLIN" = 1 ]; then
  rm -rf "$OUT/kotlin" && bindgen --language kotlin --out-dir "$OUT/kotlin" >&2
  [ -s "$OUT/kotlin/dev/mmux/client/mmux_client_ffi.kt" ] || { echo "build-mobile: no Kotlin bindings" >&2; exit 1; }
fi

# 2. Apple staticlibs
for t in $TARGETS; do
  step "staticlib $t"
  rustup target list --installed | grep -qx "$t" || rustup target add "$t" >&2
  cargo rustc -p mmux-client-ffi --lib --profile "$PROFILE" --target "$t" --crate-type staticlib >&2
  ls -l "$TDIR/$t/$PDIR/$LIB.a" >&2
done

# 3. Android
if [ "$ANDROID" = 1 ]; then
  NDK=${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-${ANDROID_NDK_LATEST_HOME:-}}}
  if [ -n "$NDK" ] && [ -d "$NDK" ] && command -v cargo-ndk >/dev/null; then
    step "Android .so (cargo-ndk, NDK $NDK)"
    for t in aarch64-linux-android x86_64-linux-android; do rustup target list --installed | grep -qx "$t" || rustup target add "$t" >&2; done
    ANDROID_NDK_HOME=$NDK cargo ndk -t arm64-v8a -t x86_64 -o "$OUT/android/jniLibs" rustc -p mmux-client-ffi --lib --profile "$PROFILE" --crate-type cdylib >&2
    find "$OUT/android/jniLibs" -name '*.so' -exec ls -l {} + >&2
  else
    step "Android check only (no NDK/cargo-ndk: install the NDK + \`cargo install cargo-ndk\` for .so files)"
    # ring compiles C even for `cargo check`; without the NDK's clang, zig's (musl headers) stands in.
    # The objects are only type-checked against, never linked into an Android binary.
    ZIG=${ZIG:-"mise exec zig@0.16.0 -- zig"}
    for t in aarch64-linux-android x86_64-linux-android; do
      rustup target list --installed | grep -qx "$t" || rustup target add "$t" >&2
      arch=${t%%-*}; v=$(echo "$t" | tr '-' '_')
      shim="$OUT/cc-$arch.sh"; # cc-rs adds --target=<android>; drop it so zig keeps its own (musl) target
      printf '#!/bin/sh\nfor a; do shift; case "$a" in --target=*) ;; *) set -- "$@" "$a" ;; esac; done\nexec %s cc -target %s-linux-musl "$@"\n' "$ZIG" "$arch" > "$shim"; chmod +x "$shim"
      env "CC_$v=$shim" "AR_$v=$(command -v ar)" cargo check -p mmux-client-ffi --target "$t" >&2
    done
  fi
fi

[ "$CHECK_ONLY" = 1 ] && { step "check-only: done"; exit 0; }

# 4. xcframework + Swift sources into the package
step "xcframework"
HDR="$OUT/headers"; rm -rf "$HDR"; mkdir -p "$HDR"
cp "$OUT/swift-gen/MmuxClientFFI.h" "$HDR/"
cp "$OUT/swift-gen/MmuxClientFFI.modulemap" "$HDR/module.modulemap"
args=()
for t in $TARGETS; do args+=(-library "$TDIR/$t/$PDIR/$LIB.a" -headers "$HDR"); done
rm -rf "$PKG/MmuxClientFFI.xcframework"
xcodebuild -create-xcframework "${args[@]}" -output "$PKG/MmuxClientFFI.xcframework" >&2
mkdir -p "$PKG/Sources/MmuxClient/Generated"
cp "$OUT/swift-gen/MmuxClient.swift" "$PKG/Sources/MmuxClient/Generated/MmuxClient.swift"
echo "Swift package: $PKG (product MmuxClient)" >&2
[ "$KOTLIN" = 1 ] && echo "Kotlin: $OUT/kotlin/dev/mmux/client/mmux_client_ffi.kt (needs JNA; .so: --android)" >&2

[ "$VERIFY" = 1 ] || [ "$SIM" = 1 ] || exit 0

# 5. live daemon for the Swift tests: temp HOME, QUIC on 127.0.0.1, a paired test identity
step "live daemon"
cargo build -q -p mmux-cli --bin mmux >&2
MMUX="$TDIR/debug/mmux"
LIVE=$(mktemp -d /tmp/mmxm.XXXXXX)
PORT=$(python3 -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
export_live() { env HOME="$LIVE" XDG_CONFIG_HOME="$LIVE/cfg" XDG_STATE_HOME="$LIVE/state" XDG_DATA_HOME="$LIVE/data" MMUX_CONFIG="$LIVE/config.toml" SHELL=/bin/sh "$@"; }
export_live "$MMUX" daemon serve --socket "$LIVE/run/mmuxd.sock" --quic "127.0.0.1:$PORT" > "$LIVE/daemon.log" 2>&1 &
DPID=$!
cleanup() {
  kill "$DPID" 2>/dev/null || true
  pkill -f "$LIVE/run/mmuxd.sock" 2>/dev/null || true
  wait "$DPID" 2>/dev/null || true
  rm -rf "$LIVE"
}
trap cleanup EXIT
for _ in $(seq 100); do [ -S "$LIVE/run/mmuxd.sock" ] && break; sleep 0.1; done
# a phone identity already authorized on the daemon (the "paired" state)
DAEMON_FP=$(export_live "$MMUX" daemon quic-pair | grep -oE 'sha256:[0-9a-f]{64}' | head -1)
PHONE_FP=$(export_live "$MMUX" daemon quic-pair --client --dir "$LIVE/phone")
export_live "$MMUX" daemon quic-pair --authorize "$PHONE_FP" --label swift-test >&2
MMUX_TEST_HOST=$(printf '{"name":"live","addrs":["127.0.0.1:%s"],"fingerprints":["%s"]}' "$PORT" "$DAEMON_FP"); export MMUX_TEST_HOST
MMUX_TEST_CERT_B64=$(base64 < "$LIVE/phone/client.cert.der" | tr -d '\n'); export MMUX_TEST_CERT_B64
MMUX_TEST_KEY_B64=$(base64 < "$LIVE/phone/client.key.der" | tr -d '\n'); export MMUX_TEST_KEY_B64
# scan-and-done pairing: a fresh one-time QR (mmux pair --qr) for the claim test
if PAIRING=$(export_live "$MMUX" pair --qr --json --label swift-claim --addr "127.0.0.1:$PORT" 2>/dev/null); then
  export MMUX_TEST_PAIRING="$PAIRING"
else
  echo "build-mobile: daemon issues no pairing tokens yet: the Swift claim test is skipped" >&2
fi

if [ "$VERIFY" = 1 ]; then
  step "swift test (macOS)"
  (cd "$PKG" && swift build >&2 && swift test 2>&1 | grep -vE "^\[[0-9]+/[0-9]+\]|ld: warning" >&2)
fi
if [ "$SIM" = 1 ]; then
  step "xcodebuild test (iOS Simulator)"
  DEST=${SIM_DEST:-$(xcrun simctl list devices available -j | python3 -c '
import json,sys
d=json.load(sys.stdin)["devices"]
ios=[(k,x) for k,v in d.items() if "iOS" in k for x in v if x["name"].startswith("iPhone")]
print("id="+ios[-1][1]["udid"] if ios else "")')}
  [ -n "$DEST" ] || { echo "build-mobile: no iPhone simulator available" >&2; exit 1; }
  # TEST_RUNNER_* variables reach the test process on the simulator
  (cd "$PKG" && TEST_RUNNER_MMUX_TEST_HOST="$MMUX_TEST_HOST" TEST_RUNNER_MMUX_TEST_PAIRING="${MMUX_TEST_PAIRING:-}" TEST_RUNNER_MMUX_TEST_CERT_B64="$MMUX_TEST_CERT_B64" \
    TEST_RUNNER_MMUX_TEST_KEY_B64="$MMUX_TEST_KEY_B64" \
    xcodebuild test -scheme MmuxClient -destination "platform=iOS Simulator,$DEST" -derivedDataPath "$OUT/sim-dd" 2>&1 \
    | grep -E "Test (Case|Suite)|passed|failed|skipped|error:|\*\* TEST" | tail -30 >&2)
fi
