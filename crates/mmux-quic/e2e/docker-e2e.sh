#!/usr/bin/env bash
# H2 docker e2e: mmuxd on atlas serving QUIC, mmux-core's HostConn (quic connector) in its own client
# container on the same docker network. Needs the harness up (scripts/e2e-up.sh) and:
#   mise exec zig@0.16.0 -- cargo zigbuild --release --target aarch64-unknown-linux-musl -p mmuxd
#   mise exec zig@0.16.0 -- cargo zigbuild --release --target aarch64-unknown-linux-musl -p mmux-quic --example quic_e2e_client
# Isolated from other e2e users of atlas: own binary/HOME/socket under /tmp/mmux-quic-e2e, UDP port 47787.
# Scenarios:
#   sec   unpaired client cert refused; wrong server fingerprint refused; plaintext UDP/TCP gets nothing
#   A     client container changes its IP mid-stream            -> same connection (QUIC migration), no resync
#   B     UDP to/from the daemon dropped 8 s (< idle timeout)    -> same connection, stream continues, no resync
#   C     UDP dropped 30 s (> 20 s idle timeout)                 -> reconnect + pane.attach{resume_seq}: resumed
# (scripts/e2e-netcut.sh only cuts tcp/22, so B/C use the same iptables method on the QUIC UDP port.)
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TRIPLE=aarch64-unknown-linux-musl
MMUXD=$ROOT/target/$TRIPLE/release/mmuxd
QC=$ROOT/target/$TRIPLE/release/examples/quic_e2e_client
A=mmux-e2e-atlas C=mmux-e2e-quicclient NET=mmux-e2e_public PORT=47787 W=/tmp/mmux-quic-e2e
OUT=${OUT:-$(mktemp -d)}
ENV="HOME=$W/home XDG_CONFIG_HOME=$W/cfg XDG_STATE_HOME=$W/state XDG_DATA_HOME=$W/data XDG_RUNTIME_DIR=$W/run MMUX_LOG=info"
pass=0 fail=0
ok()  { echo "  PASS  $*"; pass=$((pass+1)); }
bad() { echo "  FAIL  $*"; fail=$((fail+1)); }
check() { if eval "$2"; then ok "$1"; else bad "$1"; fi; }
ax() { docker exec -u dev "$A" sh -c "$*"; }
uncut() { docker exec "$A" sh -c "while iptables -D INPUT -p udp --dport $PORT -j DROP 2>/dev/null; do :; done; while iptables -D OUTPUT -p udp --sport $PORT -j DROP 2>/dev/null; do :; done"; }
cut()   { docker exec "$A" sh -c "iptables -I INPUT -p udp --dport $PORT -j DROP && iptables -I OUTPUT -p udp --sport $PORT -j DROP"; }
cleanup() {
  uncut 2>/dev/null
  ax "[ -f $W/pid ] && kill \$(cat $W/pid) 2>/dev/null; sleep 0.5; rm -rf $W" 2>/dev/null
  docker rm -f "$C" >/dev/null 2>&1
}
trap cleanup EXIT
[ -x "$MMUXD" ] && [ -x "$QC" ] || { echo "build the linux binaries first (see header)"; exit 2; }
docker inspect "$A" >/dev/null 2>&1 || { echo "harness not up: scripts/e2e-up.sh"; exit 2; }
cleanup

echo "== setup  (output dir $OUT)"
ax "mkdir -p $W/home $W/run && chmod 700 $W/run"
docker cp -q "$MMUXD" "$A:$W/mmuxd" && docker exec "$A" chown dev "$W/mmuxd"
BLOB=$(ax "env $ENV $W/mmuxd quic-pair 2>/dev/null")
echo "  daemon pairing blob: $BLOB"
ax "env $ENV nohup $W/mmuxd serve --socket $W/run/mmuxd.sock --quic 0.0.0.0:$PORT >$W/log 2>&1 & echo \$! >$W/pid"
for _ in $(seq 50); do ax "grep -q 'QUIC listening' $W/log" && break; sleep 0.1; done
ax "grep 'QUIC listening' $W/log | tail -1 | sed 's/\x1b\[[0-9;]*m//g'"
docker run -d --name "$C" --network "$NET" --cap-add NET_ADMIN --sysctl net.ipv4.conf.all.promote_secondaries=1 \
  --entrypoint sleep mmux-e2e-machine:latest infinity >/dev/null
docker cp -q "$QC" "$C:/usr/local/bin/qc"
CFP=$(docker exec "$C" qc id --dir /tmp/qc)
echo "  client fingerprint: $CFP"
ip_of() { docker exec "$C" sh -c "ip -4 -o addr show eth0 | awk '{print \$4}' | head -1"; }
echo "  client container $(ip_of) -> atlas $(docker exec "$C" getent hosts atlas | awk '{print $1}'):$PORT/udp"

echo "== sec: authentication"
docker exec "$C" qc run --dir /tmp/qc --addr atlas:$PORT --fingerprint "$BLOB" --lines 5 >"$OUT/unpaired.txt" 2>&1; rc=$?
sed 's/^/    /' "$OUT/unpaired.txt"
check "unpaired client cert refused (exit 3, authentication failure)" '[ $rc = 3 ] && grep -qiE "authentication|handshake failed|certificate" "$OUT/unpaired.txt"'
check "daemon logged the unpaired fingerprint" 'ax "grep -q \"unpaired client certificate rejected\" $W/log"'
echo "    $(ax "env $ENV $W/mmuxd quic-pair --authorize $CFP --label quic-e2e-client 2>&1")"
WRONG=$(docker exec "$C" qc id --dir /tmp/other)
docker exec "$C" qc run --dir /tmp/qc --addr atlas:$PORT --fingerprint "$WRONG" --lines 5 >"$OUT/wrongpin.txt" 2>&1; rc=$?
sed 's/^/    /' "$OUT/wrongpin.txt"
check "wrong server fingerprint refused (exit 3, mismatch)" '[ $rc = 3 ] && grep -q "fingerprint mismatch" "$OUT/wrongpin.txt"'
docker exec "$C" sh -c "printf '\x00\x00\x00\x10hello plaintext!' | nc -u -w 2 atlas $PORT" >"$OUT/plain-udp.txt" 2>&1
check "plaintext UDP datagram: no reply" '[ ! -s "$OUT/plain-udp.txt" ]'
check "plaintext TCP to the QUIC port: refused" '! docker exec "$C" nc -z -w 2 atlas $PORT'

# run_bg <name> <lines>: client run in the background (pid in $!)
run_bg() { docker exec "$C" qc run --dir /tmp/qc --addr atlas:$PORT --fingerprint "$BLOB" --lines "$2" >"$OUT/$1.txt" 2>&1 & }
wait_for() { for _ in $(seq 600); do grep -q "$2" "$OUT/$1.txt" && return 0; sleep 0.1; done; return 1; }
result() { grep '^RESULT' "$OUT/$1.txt" | sed 's/^RESULT //'; }
jq_() { python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(eval(sys.argv[2],{},{"d":d}))' "$1" "$2"; }

echo "== A: client IP change mid-stream (QUIC connection migration)"
run_bg A 900; pid=$!
wait_for A "progress line-100" || bad "A: stream did not start"
OLD=$(ip_of); NEW=$(python3 -c 'import sys,ipaddress; i=ipaddress.ip_interface(sys.argv[1]); print(f"{i.ip+100}/{i.network.prefixlen}")' "$OLD")
docker exec "$C" sh -c "ip addr add $NEW dev eth0 && ip addr del $OLD dev eth0"
echo "  $(date -u +%T) client eth0 $OLD -> $(ip_of)"
wait $pid; R=$(result A); sed 's/^/    /' "$OUT/A.txt" | grep -v progress
check "A: client address changed" '[ "$(ip_of)" = "$NEW" ]'
check "A: all lines exactly once, in order" '[ "$(jq_ "$R" "d[\"exactly_once_in_order\"]")" = True ]'
check "A: one connection, no reconnect, no resync" '[ "$(jq_ "$R" "(d[\"connects\"], d[\"events\"], d[\"seq_gaps\"])")" = "(1, [], 0)" ]'
check "A: daemon followed the same connection to the new address" 'ax "grep \"migrated\" $W/log | grep -q \"${NEW%/*}\""'
ax "grep migrated $W/log | sed 's/\x1b\[[0-9;]*m//g' | tail -2" | sed 's/^/    daemon: /'

echo "== B: 8 s UDP partition (< 20 s idle timeout)"
run_bg B 900; pid=$!
wait_for B "progress line-100" || bad "B: stream did not start"
cut; echo "  $(date -u +%T) UDP $PORT DROP on atlas"; sleep 8; uncut; echo "  $(date -u +%T) restored"
wait $pid; R=$(result B); sed 's/^/    /' "$OUT/B.txt" | grep -v progress
check "B: all lines exactly once, in order" '[ "$(jq_ "$R" "d[\"exactly_once_in_order\"]")" = True ]'
check "B: same connection survived the partition (no reconnect, no resync)" '[ "$(jq_ "$R" "(d[\"connects\"], d[\"events\"], d[\"seq_gaps\"])")" = "(1, [], 0)" ]'

echo "== C: 30 s UDP partition (> idle timeout) -> reconnect + resume_seq"
run_bg C 2000; pid=$!
wait_for C "progress line-100" || bad "C: stream did not start"
cut; echo "  $(date -u +%T) UDP $PORT DROP on atlas"; sleep 30; uncut; echo "  $(date -u +%T) restored"
wait $pid; R=$(result C); sed 's/^/    /' "$OUT/C.txt" | grep -v progress
check "C: all lines exactly once, in order" '[ "$(jq_ "$R" "d[\"exactly_once_in_order\"]")" = True ]'
check "C: reconnected and resumed by seq (no Reset)" '[ "$(jq_ "$R" "(d[\"connects\"], any(e.startswith(\"Reconnecting\") for e in d[\"events\"]), \"Reconnected { resumed: true }\" in d[\"events\"], any(e.startswith(\"Reset\") for e in d[\"events\"]), d[\"seq_gaps\"])")" = "(2, True, True, False, 0)" ]'

echo "== daemon log (QUIC lines)"
ax "grep -E 'QUIC' $W/log | sed 's/\x1b\[[0-9;]*m//g' | tail -8" | sed 's/^/    /'
echo "== $pass passed, $fail failed"
[ $fail = 0 ]
