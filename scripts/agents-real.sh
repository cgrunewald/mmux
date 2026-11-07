#!/usr/bin/env bash
# agents-real.sh: the REAL Claude Code, Codex and Gemini CLI in real mmuxd panes, with no
# credentials: a mock model API (scripts/agents-real/mockapi.py) answers on 127.0.0.1 inside a
# throwaway Linux container with no route out (an `--internal` docker network shared only with a
# BusyBox sshd container; npm and apt packages are baked into the images at build time, the only
# time they have network).
#
#   1 image    mmux-agents-real (node:22 + the three CLIs + ssh, tmux, screen;
#              scripts/agents-real/Dockerfile) and mmux-agents-alpine (sshd; Dockerfile.alpine)
#   2 build    mmux for Linux (scripts/build-linux.sh, static musl for the docker arch)
#   3 drive    scripts/agents-real/drive.sh in the container: every CLI through
#              idle → working → blocked → approve → working → done → idle → exit → gone,
#              with hooks and without, Esc at a prompt, resize while idle, Codex's stale
#              app-server environment, two Codex panes, over plain ssh with no hooks, tmux
#              in front of ssh, screen -r, --tty hooks on BusyBox (see drive.sh)
#   3b rates   scripts/agents-real/rates.py: each CLI's output rate (1 s windows) while idle,
#              working and at a permission prompt, against the 160 B/s trickle threshold
#   4 alerts   the recorded agent.state stream through the app's AgentsModel
#              (cargo test -p mmux-model --test agents_real): one needs-you per prompt, one
#              finished per turn that reported done
#
# No docker (or no daemon) → `agents-real: SKIP: <reason>` and exit 0. Never uses real API
# keys, never logs in, never touches ~/.claude, ~/.codex, ~/.config/mmux (everything is in the
# container). The container is removed on exit.
#
# Env: AGENTS_REAL_REBUILD=1 rebuilds the images (needs network for npm / apt); KEEP=1 keeps the
# containers and $OUT; OUT (default a temp dir) gets watch.jsonl, mock.log, mmuxd.log, rates.txt.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT" || exit 1
# shellcheck source=harness/env.sh
source harness/env.sh
IMAGE=mmux-agents-real:latest
ALPINE_IMAGE=mmux-agents-alpine:latest
OUT=${OUT:-$(mktemp -d /tmp/mmux-agents-real.XXXXXX)}
mkdir -p "$OUT"
CTR=
ALP=
NET=
say() { printf '%s\n' "$*"; }
skip() { say "agents-real: SKIP: $*"; exit 0; }
fail() { say "agents-real: FAIL step $1 ($2) (logs: $OUT)"; exit 1; }
cleanup() {
  if [ "${KEEP:-0}" != 1 ]; then
    [ -n "$CTR" ] && docker rm -f "$CTR" >/dev/null 2>&1
    [ -n "$ALP" ] && docker rm -f "$ALP" >/dev/null 2>&1
    [ -n "$NET" ] && docker network rm "$NET" >/dev/null 2>&1
  fi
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
# the ssh / tmux / screen layer (an image from before it has no sshd)
if ! docker run --rm --network none --entrypoint sh "$IMAGE" -c 'command -v sshd && command -v tmux && command -v screen' >/dev/null 2>&1; then
  docker build -t "$IMAGE" scripts/agents-real >>"$OUT/image.log" 2>&1 || skip "could not add ssh/tmux/screen to $IMAGE (apt needs network once)"
fi
if [ "${AGENTS_REAL_REBUILD:-0}" = 1 ] || ! docker image inspect "$ALPINE_IMAGE" >/dev/null 2>&1; then
  docker build -t "$ALPINE_IMAGE" -f scripts/agents-real/Dockerfile.alpine scripts/agents-real >>"$OUT/image.log" 2>&1 || skip "could not build $ALPINE_IMAGE (apk needs network once)"
fi
say "  $(docker run --rm --network none "$IMAGE" sh -c 'echo claude $(claude --version | head -n 1) · $(codex --version) · gemini $(gemini --version)' 2>/dev/null)"

say "== step 2: mmux for $TARGET"
scripts/build-linux.sh -p mmux-cli --target "$TARGET" >"$OUT/linux-build.log" 2>&1 || {
  tail -n 15 "$OUT/linux-build.log"
  fail 2 "scripts/build-linux.sh -p mmux-cli --target $TARGET"
}
BIN=target/$TARGET/release/mmux
[ -x "$BIN" ] || fail 2 "no $BIN"

say "== step 3: drive the real CLIs (container, internal network: no route out)"
CTR=mmux-agents-real-$$
ALP=mmux-agents-alpine-$$
NET=mmux-agents-real-$$
# internal: the two containers reach each other, nothing else (no gateway, no outside DNS)
docker network create --internal "$NET" >/dev/null || fail 3 "docker network create --internal"
docker run -d --name "$ALP" --network "$NET" "$ALPINE_IMAGE" >/dev/null || fail 3 "docker run alpine"
docker run -d --name "$CTR" --network "$NET" --entrypoint sleep "$IMAGE" 7200 >/dev/null || fail 3 "docker run"
docker cp "$BIN" "$CTR:/tmp/mmux" >/dev/null && docker exec -u root "$CTR" sh -c 'mv /tmp/mmux /usr/local/bin/mmux && chmod 755 /usr/local/bin/mmux' || fail 3 "copy mmux in"
docker exec "$CTR" mkdir -p /tmp/agents-real
for f in drive.sh mockapi.py resize.py rates.py; do
  docker cp "scripts/agents-real/$f" "$CTR:/tmp/agents-real/$f" >/dev/null || fail 3 "copy $f in"
done
# the container really has no route out: a vendor API name doesn't even resolve
docker exec "$CTR" node -e 'require("https").get("https://api.anthropic.com",()=>process.exit(1)).on("error",()=>process.exit(0))' || fail 3 "the container reached api.anthropic.com"
docker exec "$CTR" node -e 'require("https").get("https://1.1.1.1",()=>process.exit(1)).on("error",()=>process.exit(0))' || fail 3 "the container reached 1.1.1.1"
# the BusyBox remote accepts the agents-real container's key (drive.sh makes it)
docker exec "$CTR" sh -c 'mkdir -p ~/.ssh && chmod 700 ~/.ssh && { [ -f ~/.ssh/id_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -f ~/.ssh/id_ed25519; }' || fail 3 "ssh key"
docker exec "$CTR" cat /home/dev/.ssh/id_ed25519.pub >"$OUT/id.pub" && docker exec -i -u root "$ALP" sh -c 'mkdir -p /home/dev/.ssh && cat >/home/dev/.ssh/authorized_keys && chown -R dev:dev /home/dev/.ssh && chmod 700 /home/dev/.ssh && chmod 600 /home/dev/.ssh/authorized_keys' <"$OUT/id.pub" || fail 3 "alpine authorized_keys"
docker exec -e ALPINE="$ALP" "$CTR" timeout 1800 bash /tmp/agents-real/drive.sh 2>&1 | tee "$OUT/drive.log"
for f in watch.jsonl mock.log mmuxd.log; do docker cp "$CTR:/tmp/real/$f" "$OUT/$f" >/dev/null 2>&1; done
grep -q '^drive: PASS' "$OUT/drive.log" || fail 3 "$(grep '^drive: FAIL' "$OUT/drive.log" | tail -n 1)"

say "== step 3b: output rates of the real CLIs (1 s windows; the trickle threshold is 160 B/s)"
KEY=sk-ant-mock-0000000000000000000000
CL="env CLAUDE_CONFIG_DIR=/home/dev/.claude-screen ANTHROPIC_BASE_URL=http://127.0.0.1:8765 ANTHROPIC_API_KEY=$KEY DISABLE_AUTOUPDATER=1 DISABLE_TELEMETRY=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 claude --permission-mode default"
: >"$OUT/rates.txt"
for spec in "claude|shortcuts|proceed|\\r|created|$CL" \
  "codex|Codex|proceed|y|created|env CODEX_HOME=/home/dev/.codex-plain MOCK_API_KEY=mock codex" \
  "gemini|message|Allow|\\r|created|env GEMINI_API_KEY=mock GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:8765 gemini"; do
  IFS='|' read -r name ready blocked k done cmd <<<"$spec"
  # shellcheck disable=SC2086
  r=$(docker exec -w /home/dev/work "$CTR" timeout 300 python3 /tmp/agents-real/rates.py "$ready" "$blocked" "$k" "$done" -- $cmd 2>&1)
  printf '%s\n%s\n' "-- $name" "$r" >>"$OUT/rates.txt"
  say "  $name: $(grep -E '^(phase|threshold)' <<<"$r" | tr '\n' ';' | tr -s ' ')"
  grep -q '^prompts answered: 2' <<<"$r" || fail 3b "$name: the run did not reach both prompts ($(head -n 1 <<<"$r"))"
  grep -Eq 'blocked windows above it: 0 of [1-9]' <<<"$r" || fail 3b "$name: a prompt's output is not a trickle"
  grep -Eq 'working windows below it: 0 of [1-9]' <<<"$r" || fail 3b "$name: work reads as a trickle"
done

say "== step 4: alerts (the recorded stream through AgentsModel)"
MMUX_AGENTS_REAL="$OUT/watch.jsonl" cargo test -q -p mmux-model --test agents_real -- --nocapture >"$OUT/alerts.log" 2>&1 || {
  tail -n 25 "$OUT/alerts.log"
  fail 4 "alert replay"
}
grep '^  alerts' "$OUT/alerts.log"

say ""
say "agents-real: PASS (4 steps; logs: $OUT)"
