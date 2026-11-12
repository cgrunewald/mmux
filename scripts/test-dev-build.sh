#!/usr/bin/env bash
# Exercise the real packaging scripts with disposable inputs and no toolchain builds.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp"/{scripts,bin,app/Resources,app/Frameworks}
cp "$(dirname "$0")"/{build-app,dist}.sh "$tmp/scripts/"
cd "$tmp"
export PATH="$tmp/bin:/usr/bin:/bin" MMUX_DIST="$tmp/dist"
unset REBUILD_CORE
touch app/Frameworks/Package.swift app/Resources/{Info.plist,mmux-app-bridge.js} app/mmux
printf '#!/bin/bash\nmkdir app/Frameworks/MmuxCore.xcframework\n' > scripts/build-xcframework.sh
printf '#!/bin/bash\npwd\n' > bin/swift
printf '#!/bin/bash\necho "$*" >> cargo.calls\n' > bin/cargo
for tool in codesign xcrun; do printf '#!/bin/bash\nexit 1\n' > "bin/$tool"; done
chmod +x bin/* scripts/*
scripts/build-app.sh
test -d app/Frameworks/MmuxCore.xcframework
mkdir -p dist/{aarch64-unknown-linux-musl,host}
touch dist/{aarch64-unknown-linux-musl,host}/mmux dist/SHA256SUMS
chmod +x dist/*/mmux
scripts/build-app.sh
res=app/build/mmux.app/Contents/Resources
test -x "$res/dist/aarch64-unknown-linux-musl/mmux"
test -f "$res/dist/SHA256SUMS"
test -x "$res/bin/mmux"
test ! -e "$res/dist/host"
rm cargo.calls
if scripts/dist.sh 2>error; then exit 1; fi
grep -q cargo-zigbuild error
test ! -f cargo.calls
# Native-only builds reach cargo metadata without Linux tooling.
touch bin/rustup bin/zig
chmod +x bin/{rustup,zig}
scripts/dist.sh --target aarch64-apple-darwin 2>error || grep -q metadata cargo.calls
