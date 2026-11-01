#!/usr/bin/env bash
# QA journey runner (VM only). Usage: scripts/vm-run.sh 'docs/ux/qa/run-journey.sh j-palette [j-prefix …]'
# Each docs/ux/qa/<name>.steps file: one line per step, same grammar as scripts/ui-test.sh plus:
#   SH <bash> (runs in the VM; $CFGFILE = live config.toml) | SLEEP s | FAST <line> (0.1s gap) | SHOT <name> | STATE [path] | TREE | CFG <toml line> (before launch) | SIZE WxH
#   any other line is passed to --drive verbatim (JSON ctl request, @intent, @vm, or a mmux-ctl command line).
# Output: docs/img/qa/<journey>/<shot>.png, docs/img/qa/<journey>.log (stdout+stderr of the app, i.e. every ctl reply).
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: run via scripts/vm-run.sh" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
APPBIN="${APPBIN:-$ROOT/app/build/mmux.app/Contents/MacOS/mmux}"
FIX="${MMUX_FIXTURE:-$ROOT/crates/mmux-ffi/fixtures/three-hosts.json}"
QA="$ROOT/docs/ux/qa"; OUTROOT="$ROOT/docs/img/qa"; mkdir -p "$OUTROOT"
for name in "$@"; do
  name="${name%.steps}"; steps="$QA/$name.steps"; out="$OUTROOT/$name"; rm -rf "$out"; mkdir -p "$out"
  work="$(mktemp -d)"; cfg="$work/cfg"; mkdir -p "$cfg"; : > "$cfg/config.toml"
  size="1480x860"
  grep '^CFG ' "$steps" | sed 's/^CFG //' >> "$cfg/config.toml"
  s="$(grep '^SIZE ' "$steps" | head -1 | sed 's/^SIZE //')"; [[ -n "$s" ]] && size="$s"
  log="$OUTROOT/$name.log"
  {
    sleep 1.5
    grep -v '^CFG \|^SIZE ' "$steps" | while IFS= read -r l; do
      [[ -z "$l" || "$l" == \#* ]] && continue
      case "$l" in
        SLEEP*) sleep "${l#SLEEP }" ;;
        FAST\ *) echo "${l#FAST }"; sleep 0.1 ;;
        SHOT\ *) printf '{"cmd":"shot","args":{"out":"%s/%s.png","scale":1}}\n' "$out" "${l#SHOT }"; sleep 0.6 ;;
        STATE) echo '{"cmd":"state","args":{}}'; sleep 0.3 ;;
        STATE\ *) printf '{"cmd":"state","args":{"path":"%s"}}\n' "${l#STATE }"; sleep 0.3 ;;
        SH\ *) CFGFILE="$cfg/config.toml" bash -c "${l#SH }" >&2; sleep 0.5 ;;
        TREE) echo '{"cmd":"tree","args":{"visible":true}}'; sleep 0.3 ;;
        *) echo "$l"; sleep 0.4 ;;
      esac
    done
    sleep 1; echo quit
  } | MMUX_CONFIG="$cfg/config.toml" "$APPBIN" --offscreen --fixture "$FIX" --drive --config "$cfg" --data "$work/data" --size "$size" > "$log" 2>&1
  rc=$?
  cp "$work/data/ctl.log" "$OUTROOT/$name.ctl.log" 2>/dev/null; cp "$work/data/journal/app.log" "$OUTROOT/$name.app.log" 2>/dev/null
  echo "== $name rc=$rc shots=$(ls "$out" | wc -l | tr -d ' ') fails=$(grep -c '"ok":false' "$log")"
  rm -rf "$work"
done
