#!/usr/bin/env bash
# Host side of the remote-view VM proof (no GUI here): bring the docker harness up, reset atlas to "no mmux
# installed", stage e2e/remote-view (report.html, dev server on 127.0.0.1:5173), stage the remote payloads in
# the app bundle (Contents/Resources/dist, as scripts/package-dmg.sh does), then run scripts/vm-remote-proof.sh
# in the VM with atlas forwarded. Holds /tmp/mmux-e2e.lock for the docker part.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
APP=app/build/mmux.app
[ -x "$APP/Contents/MacOS/mmux" ] || { echo "build the app first: REBUILD_CORE=1 scripts/build-app.sh" >&2; exit 1; }
mkdir -p "$APP/Contents/Resources/dist"
( cd target/dist && for f in */mmux SHA256SUMS; do [ "${f%%/*}" = host ] && continue; mkdir -p "$ROOT/$APP/Contents/Resources/dist/$(dirname "$f")"; cp "$f" "$ROOT/$APP/Contents/Resources/dist/$f"; done )
exec 9>/tmp/mmux-e2e.lock; flock 9
scripts/e2e-up.sh --no-build >/dev/null 9>&-
d() { docker exec -u dev mmux-e2e-atlas sh -c "$1"; }
d "pkill -x mmuxd; pkill -f '[m]mux daemon'; pkill -f '[d]ev.py'; rm -rf ~/.local/bin/mmux* ~/.local/bin/.mmuxd.link ~/.local/state/mmux ~/rv; mkdir -p ~/rv/site; true"
docker cp e2e/remote-view/report.html mmux-e2e-atlas:/home/dev/rv/report.html
docker cp e2e/remote-view/site/index.html mmux-e2e-atlas:/home/dev/rv/site/index.html
docker cp e2e/remote-view/dev.py mmux-e2e-atlas:/home/dev/rv/dev.py
docker exec mmux-e2e-atlas chown -R dev:dev /home/dev/rv
docker exec -d -u dev mmux-e2e-atlas python3 /home/dev/rv/dev.py /home/dev/rv/site
MMUX_VM_E2E=atlas scripts/vm-run.sh 'scripts/vm-remote-proof.sh' 9>&-
