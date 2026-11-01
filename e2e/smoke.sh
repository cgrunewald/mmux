#!/usr/bin/env bash
# Smoke test for the e2e harness itself (not mmux). Needs scripts/e2e-up.sh first.
# Leaves corp/netcut state as it found it (VPN down, token valid, network up).
set -uo pipefail
source "$(dirname "$0")/../scripts/e2e-lib.sh"
BIN="$E2E/bin"; OTP=$(cat "$STATE/otp")
pass=0 fail=0
ok()   { pass=$((pass+1)); printf '  PASS  %s\n' "$1"; }
bad()  { fail=$((fail+1)); printf '  FAIL  %s\n        %s\n' "$1" "${2:-}"; }
# expect <desc> <want-rc> <stderr-regex|-> -- cmd...
expect() {
  local desc=$1 want=$2 re=$3; shift 4
  local err rc; err=$("$@" 2>&1 >/dev/null </dev/null); rc=$?
  if [ "$rc" = "$want" ] && { [ "$re" = - ] || grep -Eq "$re" <<<"$err"; }; then ok "$desc (rc=$rc${err:+, \"$(tail -1 <<<"$err")\"})"
  else bad "$desc" "want rc=$want ~/$re/, got rc=$rc: $(tail -1 <<<"$err")"; fi
}
cleanup() { "$BIN/corp-vpn" down 2>/dev/null; rm -f "$STATE/token-expired"
            for h in "${HOSTS[@]}"; do "$ROOT/scripts/e2e-netcut.sh" "$h" up >/dev/null 2>&1; done; }
trap cleanup EXIT
cleanup

echo "## 1. plain ssh (atlas, forge)"
for h in atlas forge; do
  out=$(e2e_ssh "$h" 'echo "$(hostname) $(basename $SHELL) $(id -un)"' 2>&1) && ok "ssh $h -> $out" || bad "ssh $h" "$out"
done
out=$(e2e_ssh atlas 'for t in bash zsh fish git nvim tmux python3 ps; do command -v $t >/dev/null || echo missing:$t; done; echo tools-ok') 
[ "$(tail -1 <<<"$out")" = tools-ok ] && ! grep -q missing <<<"$out" && ok "tools present: bash zsh fish git nvim tmux python3 ps" || bad tools "$out"
out=$(e2e_ssh forge 'cd ~/src/mmux-fixture && git worktree list && git log --oneline | wc -l && git status --porcelain' 2>&1)
grep -q 'mmux-fixture-feature' <<<"$out" && grep -q '?? untracked.txt' <<<"$out" && ok "fixture repo: $(grep -c '/home/dev/src/' <<<"$out") worktrees, $(sed -n 3p <<<"$out" | tr -d ' ') commits, dirty+untracked" || bad fixture "$out"
out=$(printf 'payload-%s' $$ | e2e_ssh atlas 'mkdir -p ~/.local/bin && cat > ~/.local/bin/upload.test && sha256sum ~/.local/bin/upload.test' | cut -d' ' -f1)
[ "$out" = "$(printf 'payload-%s' $$ | shasum -a 256 | cut -d' ' -f1)" ] && ok "upload via 'cat > file' + sha256 matches" || bad upload "$out"

echo "## 2. prod-box is only reachable through the corp path"
expect "direct ssh prod-box without jump fails" 255 'resolve|Could not' -- e2e_ssh -o ProxyJump=none prod-box true
out=$(e2e_ssh atlas 'nc -w 2 prod-box 22 </dev/null; echo rc=$?' 2>&1); grep -q 'rc=1' <<<"$out" && ok "atlas cannot reach prod-box ($(tail -1 <<<"$out"))" || bad "atlas->prod-box isolation" "$out"
expect "corp-ssh without VPN"            255 'VPN is not connected' -- "$BIN/corp-ssh" -- true
"$BIN/corp-vpn" up 2>/dev/null
expect "corp-vpn status after up"        0   - -- "$BIN/corp-vpn" status
expect "corp-ssh VPN up, no OTP, no tty" 255 'OTP required'    -- env -u CORP_OTP "$BIN/corp-ssh" -- true
expect "corp-ssh VPN up, wrong OTP"      255 'invalid OTP'     -- env CORP_OTP=000000 "$BIN/corp-ssh" -- true
out=$(CORP_OTP=$OTP "$BIN/corp-ssh" -- 'echo "$(hostname) $(id -un)"' 2>&1) && [ "$out" = "prod-box dev" ] && ok "corp-ssh VPN up + right OTP -> $out" || bad "corp-ssh success" "$out"
out=$(CORP_OTP=$OTP "$BIN/corp-ssh" --bastion bastion.corp prod-box-17.internal -- hostname 2>&1) && [ "$out" = prod-box ] && ok "design §7 form: corp-ssh --bastion bastion.corp prod-box-17.internal -- hostname -> $out" || bad "design form" "$out"
out=$(printf 'abc' | CORP_OTP=$OTP "$BIN/corp-ssh" -- 'cat > /tmp/stdin.test && wc -c < /tmp/stdin.test' 2>&1 | tr -d ' ') && [ "$out" = 3 ] && ok "corp-ssh stdin stream (3 bytes round-trip)" || bad "corp-ssh stdin" "$out"
out=$( (sleep 0.5; echo "$OTP"; sleep 2) | script -q /dev/null env -u CORP_OTP "$BIN/corp-ssh" -- hostname 2>&1 | tr -d '\r')
grep -q 'Okta verification code' <<<"$out" && grep -q "prod-box$" <<<"$out" && ok "OTP prompted on /dev/tty (script pty) -> $(tail -1 <<<"$out")" || bad "tty OTP prompt" "$out"
f=$(mktemp); echo scp-payload > "$f"
out=$(CORP_OTP=$OTP "$BIN/corp-scp" "$f" prod-box:/tmp/scp.test 2>&1 && CORP_OTP=$OTP "$BIN/corp-ssh" -- cat /tmp/scp.test 2>&1); rm -f "$f"
[ "$out" = scp-payload ] && ok "corp-scp upload to prod-box" || bad corp-scp "$out"

echo "## 3. reauth: token expired"
touch "$STATE/token-expired"
expect "corp-ssh with token-expired"     255 'token expired'   -- env CORP_OTP=$OTP "$BIN/corp-ssh" -- true
expect "corp-scp with token-expired"     255 'token expired'   -- env CORP_OTP=$OTP "$BIN/corp-scp" /etc/hosts prod-box:/tmp/x
rm -f "$STATE/token-expired"
expect "corp-ssh after re-auth"          0   - -- env CORP_OTP=$OTP "$BIN/corp-ssh" -- true

echo "## 4. netcut (default mode: drop)"
# a live session with keepalives, as mmux will run it; it must die when the net is cut
( e2e_ssh -o ServerAliveInterval=1 -o ServerAliveCountMax=2 atlas 'echo started; sleep 60' >"$STATE/live.out" 2>&1; echo "rc=$?" >>"$STATE/live.out" ) &
live=$!; for _ in $(seq 40); do grep -q started "$STATE/live.out" 2>/dev/null && break; sleep 0.1; done
"$ROOT/scripts/e2e-netcut.sh" atlas down >/dev/null
expect "ssh atlas while cut"             255 'timed out|Timeout' -- e2e_ssh -o ConnectTimeout=2 atlas true
t=$(ms_now); wait $live
grep -q 'rc=255' "$STATE/live.out" && ok "live session dropped by keepalive (rc=255, +$(( $(ms_now)-t ))ms after probe)" || bad "live session" "$(cat "$STATE/live.out")"
expect "forge unaffected while atlas cut" 0  - -- e2e_ssh forge true
"$ROOT/scripts/e2e-netcut.sh" atlas up >/dev/null
expect "ssh atlas after up"              0   - -- e2e_ssh atlas true
"$ROOT/scripts/e2e-netcut.sh" prod-box down --mode disconnect >/dev/null
expect "corp-ssh prod-box while disconnected" 255 - -- env CORP_OTP=$OTP "$BIN/corp-ssh" -o ConnectTimeout=3 -- true
"$ROOT/scripts/e2e-netcut.sh" prod-box up >/dev/null
expect "corp-ssh prod-box after reconnect" 0 - -- env CORP_OTP=$OTP "$BIN/corp-ssh" -- true
"$ROOT/scripts/e2e-netcut.sh" forge down --mode pause >/dev/null
expect "ssh forge while paused"          255 'timed out|Timeout' -- e2e_ssh -o ConnectTimeout=2 forge true
"$ROOT/scripts/e2e-netcut.sh" forge up >/dev/null
expect "ssh forge after unpause"         0   - -- e2e_ssh forge true

echo
echo "smoke: $pass passed, $fail failed"
[ $fail = 0 ]
