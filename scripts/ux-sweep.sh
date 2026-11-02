#!/usr/bin/env bash
# Click every clickable element the app exposes, each on a fresh offscreen fixture instance, and
# report the ones whose click changes nothing (dead affordances: drawn, clickable, no effect).
#
#   scripts/ux-sweep.sh [app-bundle]          # default app/build/mmux.app
#   ONLY='insp.close sidebar.ws:1' scripts/ux-sweep.sh   # ids (pane ids by prefix: `pane:atlas`)
#   STATE=palette scripts/ux-sweep.sh         # open the palette first (sweeps its rows)
#   KEYS=1 scripts/ux-sweep.sh                # press every default key binding instead
#
# A click "works" when the app state (focus, mode, palette, workspace, tabs, inspector, sessions,
# toasts…) or the element tree differs afterwards. Exit 1 when any element is dead.
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="${1:-$ROOT/app/build/mmux.app}"
BIN="$APP/Contents/MacOS/mmux"; CTL="$APP/Contents/MacOS/mmux-ctl"
FIX="${MMUX_FIXTURE:-$ROOT/crates/mmux-ffi/fixtures/three-hosts.json}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/mmux-sweep.XXXX")"
SOCK="$WORK/ctl.sock"
# roles that are only containers or text; everything else is something a person can click
SKIP_ROLES='^(window|sidebar|panes|inspector|content|tabbar|status|text|group|line|hunk-line)$'

start() {
  rm -f "$SOCK"
  "$BIN" --offscreen --fixture "$FIX" --config "$WORK/cfg" --data "$WORK/data-$1" --ctl-socket "$SOCK" \
    > "$WORK/app-$1.log" 2>&1 &
  PID=$!
  for _ in $(seq 1 100); do [[ -S "$SOCK" ]] && break; sleep 0.05; done
  sleep 0.8
  # the fixture opens prod-box's connect sheet; close it the way Cancel does
  c keys "<Esc>" >/dev/null 2>&1 || true
  case "${STATE:-}" in
    palette) c run palette >/dev/null ;;
    picker) c run "inspector picker" >/dev/null ;;
  esac
  sleep 0.3
}
stop() { kill "$PID" 2>/dev/null; wait "$PID" 2>/dev/null; }
c() { "$CTL" --socket "$SOCK" "$@"; }
snap() {
  # state minus volatile fields, plus the element ids
  c state | python3 -c 'import json,sys
d=json.load(sys.stdin)
for k in ("say","config_generation"): d.pop(k,None)
v=d.get("view",{}); [v.pop(k,None) for k in ("status",)]
print(json.dumps(d,sort_keys=True))'
  c tree | python3 -c 'import json,sys
def ids(e, out):
    out.append(e["id"])
    for k in e.get("children", []): ids(k, out)
    return out
t=json.load(sys.stdin); t=t.get("tree",t)
print(" ".join(sorted(ids(t, []))))'
}

# clickable ids in tree order, one per line (pane ids are new ULIDs each launch, so each run
# picks its element by position, not by id)
clickables() {
  c tree | python3 -c "import json,sys,re
def walk(e):
    if e.get('rect') and not re.match(r'$SKIP_ROLES', e.get('role','')): print(e['id'])
    for k in e.get('children',[]): walk(k)
t=json.load(sys.stdin); walk(t.get('tree',t))"
}

mkdir -p "$WORK/cfg"
start probe
COUNT=$(clickables | wc -l | tr -d ' ')
stop

# KEYS=1: press every default binding instead (one notation per action, config.rs DEFAULT_CONFIG)
if [[ "${KEYS:-0}" == 1 ]]; then
  dead=0; n=0
  # name  keys  [setup keys, pressed before the "before" snapshot]
  while read -r name keys setup; do
    [[ -z "$name" || "$name" == \#* ]] && continue
    n=$((n+1)); start "$n"
    [[ -n "${setup:-}" ]] && { c keys "$setup" >/dev/null; sleep 0.3; }
    before="$(snap)"; out="$(c keys "$keys" 2>&1)"; sleep 0.5; after="$(snap)"; stop
    if [[ "$out" == *'"ok":false'* ]]; then echo "ERR  $name ($keys): $out"; dead=$((dead+1))
    elif [[ "$before" == "$after" ]]; then echo "DEAD $name ($keys)"; dead=$((dead+1))
    else echo "ok   $name ($keys)"; fi
  done <<'KEYS'
focus_pane_left  <C-s>h    <C-s>l
focus_pane_right <C-A-l>
focus_pane_down  <D-A-j>   <C-s>l
focus_pane_up    <C-s>k    <C-s>l<C-s>j
focus_last_pane  <C-s>;
switch_workspace <C-A-2>
switch_workspace_cmd <D-3>
previous_workspace <C-A-2><C-s><Tab>
new_tab          <C-s>c
new_tab_cmd      <D-t>
next_tab         <C-s>n
previous_tab     <C-s>p
close_tab        <C-s>X
rename_tab       <C-s>,
split_right      <C-s>\
split_right_cmd  <D-d>
split_down       <C-s>-
zoom_pane        <C-s>z
close_pane       <C-s>x
close_pane_cmd   <D-w>
palette          <D-k>
palette_prefix   <C-s><Space>
open_resource    <C-s>o
toggle_inspector <C-s>i
prev_insp_tab    <C-s>[
next_insp_tab    <C-s>]
toggle_sidebar   <C-s>b
talk             <C-s>a
new_worktree     <C-s>wn
detach_pane      <C-s>d
resize_mode      <C-s>r
resize_in_mode   <C-s>rl
balance          <C-s>=
service_mode     <A-:>
KEYS
  echo "ux-sweep keys: $((n-dead))/$n bindings did something (work dir $WORK)"
  exit $(( dead > 0 ))
fi

dead=0; n=0
for k in $(seq 1 "$COUNT"); do
  start "$k"
  el="$(clickables | sed -n "${k}p")"
  if [[ -n "${ONLY:-}" && " $ONLY " != *" ${el%%/*} "* && " $ONLY " != *" $el "* ]]; then stop; continue; fi
  n=$((n+1))
  before="$(snap)"
  out="$(c click --el "$el" 2>&1)"
  sleep 0.4
  after="$(snap)"
  stop
  if [[ "$out" == *'"ok":false'* ]]; then echo "ERR  $el: $out"; dead=$((dead+1))
  elif [[ "$before" == "$after" ]]; then echo "DEAD $el"; dead=$((dead+1))
  else echo "ok   $el"; fi
done
echo "ux-sweep: $((n-dead))/$n clickable elements did something (work dir $WORK)"
exit $(( dead > 0 ))
