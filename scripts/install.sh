#!/usr/bin/env bash
# Install the single `mmux` binary (R-SINGLE: CLI + daemon + `mmux ctl` + `mmux open`) for this user:
#   ~/.local/bin/mmux            the binary (one file)
#   ~/.local/bin/mmuxd -> mmux   link: service units, `mmuxd bridge`, upgrades run the daemon through it
#   scripts/install.sh [--prefix DIR] [--from FILE]
# Source (first that exists): --from, $MMUX_DIST/host/mmux, target/dist/host/mmux (scripts/dist.sh),
# /Applications/mmux.app/Contents/Resources/bin/mmux, app/build/mmux.app/Contents/Resources/bin/mmux,
# target/release/mmux. No network. Replaces an older stand-alone `mmuxd` file with the link; a daemon
# already running keeps running (run `mmuxd upgrade` to move it onto the new binary).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PREFIX="$HOME/.local/bin" FROM=""
while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) PREFIX=$2; shift 2 ;;
    --from) FROM=$2; shift 2 ;;
    -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
    *) echo "install: unknown arg $1" >&2; exit 2 ;;
  esac
done
if [ -z "$FROM" ]; then
  for c in "${MMUX_DIST:-$ROOT/target/dist}/host/mmux" /Applications/mmux.app/Contents/Resources/bin/mmux \
           "$ROOT/app/build/mmux.app/Contents/Resources/bin/mmux" "$ROOT/target/release/mmux"; do
    [ -x "$c" ] && { FROM=$c; break; }
  done
fi
[ -n "$FROM" ] && [ -x "$FROM" ] || { echo "install: no mmux binary found (run scripts/dist.sh, or pass --from FILE)" >&2; exit 1; }
mkdir -p "$PREFIX"
cp -f "$FROM" "$PREFIX/.mmux.new"
chmod 755 "$PREFIX/.mmux.new"
mv -f "$PREFIX/.mmux.new" "$PREFIX/mmux"
if [ "$(readlink "$PREFIX/mmuxd" 2>/dev/null)" != mmux ]; then
  ln -sfn mmux "$PREFIX/.mmuxd.link" && mv -f "$PREFIX/.mmuxd.link" "$PREFIX/mmuxd"
fi
HC=$(dirname "$FROM")/hc; [ -x "$HC" ] && cp -f "$HC" "$PREFIX/.hc.new" && chmod 755 "$PREFIX/.hc.new" && mv -f "$PREFIX/.hc.new" "$PREFIX/hc" && echo "installed hc → $PREFIX/hc (from $HC)"
echo "installed $("$PREFIX/mmux" --version) → $PREFIX/mmux (from $FROM)"
echo "          $("$PREFIX/mmuxd" --version) → $PREFIX/mmuxd -> mmux"
case ":$PATH:" in *":$PREFIX:"*) ;; *) echo "note: $PREFIX is not on PATH; add it to your shell profile" ;; esac
