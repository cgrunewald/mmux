#!/usr/bin/env bash
# Build the plugin binary into ./bin (what plugin.toml's exec points at).
#   ./build.sh                      # host build
#   ./build.sh --target aarch64-unknown-linux-musl   (via cargo zigbuild)
set -euo pipefail
cd "$(dirname "$0")"
if [ "${1:-}" = "--target" ]; then
  mise exec zig@0.16.0 -- cargo zigbuild --release --target "$2"
  src="target/$2/release/hello-world"
else
  cargo build --release
  src="target/release/hello-world"
fi
mkdir -p bin && cp "$src" bin/hello-world
echo "built bin/hello-world"
