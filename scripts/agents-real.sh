#!/usr/bin/env bash
# agents-real.sh: the REAL Claude Code, Codex and Gemini CLI in real mmuxd panes, with no
# credentials: a mock model API (scripts/agents-real/mockapi.py) answers on 127.0.0.1 inside a
# throwaway Linux container that has no network (`--network none`; npm packages are baked into
# the image at build time, the only time it has network).
#
#   1 image    mmux-agents-real (node:22 + the three CLIs; scripts/agents-real/Dockerfile)
#   2 build    mmux for Linux (scripts/build-linux.sh, static musl for the docker arch)
#   3 drive    scripts/agents-real/drive.sh in the container: every CLI through
#              idle → working → blocked → approve → working → done → idle → exit → gone,
#              with hooks and without, Esc at a prompt, resize while idle, Codex's stale
#              app-server environment (see drive.sh)
#   4 alerts   the recorded agent.state stream through the app's AgentsModel
#              (cargo test -p mmux-model --test agents_real): one needs-you per prompt, one
#              finished per turn that reported done
#
# No docker (or no daemon) → `agents-real: SKIP: <reason>` and exit 0. Never uses real API
# keys, never logs in, never touches ~/.claude, ~/.codex, ~/.config/mmux (everything is in the
# container). The container is removed on exit.
#
# Env: AGENTS_REAL_REBUILD=1 rebuilds the image (needs network for npm); KEEP=1 keeps the
# container and $OUT; OUT (default a temp dir) gets watch.jsonl, mock.log, mmuxd.log.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT" || exit 1
# shellcheck source=harness/env.sh
source harness/env.sh
IMAGE=mmux-agents-real:latest
OUT=${OUT:-$(mktemp -d /tmp/mmux-agents-real.XXXXXX)}
CTR=
say() { printf '%s\n' "$*"; }
skip() { say "agents-real: SKIP: $*"; exit 0; }
fail() { say "agents-real: FAIL step $1 ($2) (logs: $OUT)"; exit 1; }
cleanup() {
  [ -n "$CTR" ] && [ "${KEEP:-0}" != 1 ] && docker rm -f "$CTR" >/dev/null 2>&1
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT TERM

command -v docker >/dev/null 2>&1 || skip "docker is not installed"
docker info >/dev/null 2>&1 || skip "the docker daemon is not running"
case "$(docker info --format '{{.Architecture}}' 2>/dev/null)" in
aarch64 | arm64) TARGET=aarch64-unknown-linux-musl ;;
x86_64 | amd64) TARGET=x86_64-unknown-linux-musl ;;
*) skip "docker architecture $(docker info --format '{{.Architecture}}') is not aarch64 or x86_64" ;;
esac

say "== step 1: image $IMAGE"
if [ "${AGENTS_REAL_REBUILD:-0}" = 1 ] || ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  docker build -t "$IMAGE" scripts/agents-real >"$OUT/image.log" 2>&1 || skip "could not build $IMAGE (npm needs network once): $(tail -n 3 "$OUT/image.log" | tr '\n' ' ')"
fi
say "  $(docker run --rm --network none "$IMAGE" sh -c 'echo claude $(claude --version | head -n 1) · $(codex --version) · gemini $(gemini --version)' 2>/dev/null)"

say "== step 2: mmux for $TARGET"
scripts/build-linux.sh -p mmux-cli --target "$TARGET" >"$OUT/linux-build.log" 2>&1 || {
  tail -n 15 "$OUT/linux-build.log"
  fail 2 "scripts/build-linux.sh -p mmux-cli --target $TARGET"
}
BIN=target/$TARGET/release/mmux
[ -x "$BIN" ] || fail 2 "no $BIN"

say "== step 3: drive the real CLIs (container, --network none)"
CTR=mmux-agents-real-$$
docker run -d --name "$CTR" --network none --entrypoint sleep "$IMAGE" 7200 >/dev/null || fail 3 "docker run"
docker cp "$BIN" "$CTR:/tmp/mmux" >/dev/null && docker exec -u root "$CTR" sh -c 'mv /tmp/mmux /usr/local/bin/mmux && chmod 755 /usr/local/bin/mmux' || fail 3 "copy mmux in"
docker exec "$CTR" mkdir -p /tmp/agents-real
for f in drive.sh mockapi.py resize.py; do
  docker cp "scripts/agents-real/$f" "$CTR:/tmp/agents-real/$f" >/dev/null || fail 3 "copy $f in"
done
# the container really has no route out: a vendor API name doesn't even resolve
docker exec "$CTR" node -e 'require("https").get("https://api.anthropic.com",()=>process.exit(1)).on("error",()=>process.exit(0))' || fail 3 "the container reached api.anthropic.com"
docker exec "$CTR" timeout 1200 bash /tmp/agents-real/drive.sh 2>&1 | tee "$OUT/drive.log"
for f in watch.jsonl mock.log mmuxd.log; do docker cp "$CTR:/tmp/real/$f" "$OUT/$f" >/dev/null 2>&1; done
grep -q '^drive: PASS' "$OUT/drive.log" || fail 3 "$(grep '^drive: FAIL' "$OUT/drive.log" | tail -n 1)"

say "== step 4: alerts (the recorded stream through AgentsModel)"
MMUX_AGENTS_REAL="$OUT/watch.jsonl" cargo test -q -p mmux-model --test agents_real -- --nocapture >"$OUT/alerts.log" 2>&1 || {
  tail -n 25 "$OUT/alerts.log"
  fail 4 "alert replay"
}
grep '^  alerts' "$OUT/alerts.log"

say ""
say "agents-real: PASS (4 steps; logs: $OUT)"
