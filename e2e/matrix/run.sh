#!/usr/bin/env bash
# Wave 6 docker e2e matrix (crates/mmux-cli/tests/matrix.rs + e2e.rs), proof in
# docs/proof/E2E-matrix.txt.
#   e2e/matrix/run.sh [case...] [--no-dist] [--no-proof]
# Cases: a b c d e f g h i j k (default: all). h needs the systemd machine (scripts/e2e-systemd.sh, started here). Each case is also its own script
# (e2e/matrix/<case>-*.sh). Docker runs hold /tmp/mmux-e2e.lock (shared with the
# daemon agent's e2e runs).
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd); cd "$ROOT"
LOG=e2e/.state/matrix; mkdir -p "$LOG"
cases=() dist=1 proof=1
for a in "$@"; do case "$a" in --no-dist) dist=0 ;; --no-proof) proof=0 ;; *) cases+=("$a") ;; esac; done
[ ${#cases[@]} -gt 0 ] || cases=(a b c d e f g h i j k)

# case → test filters (exact names); perf runs in release
tests_for() {
  case "$1" in
    a) echo "m_a_multihost_interleaving_and_input_routing" ;;
    b) echo "m_b_corp_connector_otp_reauth_ttl e2e:e2e_3_prod_box_script_connector_otp e2e:e2e_4_command_connector_token_expired_reauth" ;;
    c) echo "m_c1_netcut_5s_resume m_c2_netcut_60s_resync" ;;
    d) echo "m_d1_restore_after_kill9 m_d2_restore_after_container_restart" ;;
    e) echo "m_e1_nested_tmux_zellij_ctrl_s_passthrough m_e2_nested_herdr_tmux_over_ssh_fidelity m_e3_pane_program_detection" ;;
    f) echo "m_f_bootstrap_fresh_and_upgrade e2e:e2e_1_bootstrap_atlas_forge_from_scratch e2e:e2e_6_upgrade_restarts_running_daemon" ;;
    g) echo "release:m_g_perf_throughput_and_echo_latency" ;;
    h) echo "service:sysd_systemd_user_registration_handoff_and_restart" ;;
    i) echo "autoconnect:ac_a_sshd_down_at_launch_connects_when_back_without_a_click autoconnect:ac_b_auth_failure_then_restored_reconnects_on_wake" ;;
    j) echo "sshpass:fish_login_shell_bootstrap_connect_open_worktree_diff" ;;
    k) echo "sshpass:pw_askpass_one_prompt_remember_wrong_stored_and_cancel" ;;
    *) echo "unknown case $1" >&2; return 1 ;;
  esac
}

# reinstall mmuxd on the test hosts whenever the staged binary's hash differs (same version, new code)
export MMUX_BOOTSTRAP=${MMUX_BOOTSTRAP:-hash}
exec 9>/tmp/mmux-e2e.lock
echo "matrix: waiting for /tmp/mmux-e2e.lock" >&2
flock 9
scripts/e2e-up.sh --no-build >/dev/null 9>&- || { echo "matrix: harness not up" >&2; exit 1; }
arch=$(docker exec mmux-e2e-atlas uname -m)
case "$arch" in aarch64|arm64) triple=aarch64-unknown-linux-musl ;; *) triple=x86_64-unknown-linux-musl ;; esac
[ $dist = 1 ] && { scripts/dist.sh --target "$triple" >"$LOG/dist.log" 2>&1 9>&- || { cat "$LOG/dist.log" >&2; exit 1; }; }
cargo build -q -p mmuxd 9>&- || exit 1            # macOS mmuxd for the local daemon (cases a, e)
case " ${cases[*]} " in *" h "*) scripts/e2e-systemd.sh up 9>&- >&2 || exit 1 ;; esac
cleanup() { e2e/bin/corp-vpn down >/dev/null 2>&1; rm -f e2e/.state/token-expired; scripts/e2e-netcut.sh atlas up >/dev/null 2>&1; true; }
trap cleanup EXIT

declare -A result
for c in "${cases[@]}"; do
  out="$LOG/$c.log"; : > "$out"; ok=PASS
  for t in $(tests_for "$c"); do
    file=matrix prof=()
    case "$t" in e2e:*) file=e2e; t=${t#e2e:} ;; autoconnect:*) file=autoconnect; t=${t#autoconnect:} ;; sshpass:*) file=sshpass; t=${t#sshpass:} ;; service:*) file=service; t=${t#service:} ;; release:*) prof=(--release); t=${t#release:} ;; esac
    echo "== $c: $t ($(TZ=America/Phoenix date '+%-I:%M:%S %p MST'))" | tee -a "$out" >&2
    t0=$(date +%s)
    # case f exercises version-based upgrade decisions: default (auto) policy there
    bp=$MMUX_BOOTSTRAP; [ "$c" = f ] && bp=auto
    if MMUX_BOOTSTRAP=$bp cargo test -q "${prof[@]}" -p mmux-cli --test "$file" -- --ignored --exact "$t" --nocapture --test-threads=1 >>"$out" 2>&1 9>&-; then
      echo "   ok ($(( $(date +%s)-t0 ))s)" | tee -a "$out" >&2
    else
      ok=FAIL; echo "   FAILED ($(( $(date +%s)-t0 ))s), see $out" | tee -a "$out" >&2
    fi
    cleanup
  done
  result[$c]=$ok
done

summary() {
  echo "E2E matrix (wave 6) — run $(TZ=America/Phoenix date '+%Y-%m-%d %-I:%M %p MST')"
  echo "Harness: docker (scripts/e2e-up.sh), Docker $(docker version -f '{{.Server.Version}}' 2>/dev/null), atlas/forge/bastion/prod-box $(docker exec mmux-e2e-atlas uname -sm)"
  echo "mmuxd dist: $(cat target/dist/SHA256SUMS 2>/dev/null | tr '\n' ' ')"
  echo "Runner: e2e/matrix/run.sh (flock /tmp/mmux-e2e.lock); tests: crates/mmux-cli/tests/matrix.rs (+ e2e.rs)"
  echo
  for c in "${cases[@]}"; do
    echo "[$c] ${result[$c]}   (log: e2e/.state/matrix/$c.log)"
    grep -E '^(== |   ok|   FAILED|CHECK |METRIC )' "$LOG/$c.log" | sed 's/^/  /'
    echo
  done
}
fails=0; for c in "${cases[@]}"; do [ "${result[$c]}" = PASS ] || fails=1; done
if [ $proof = 1 ]; then summary > "$LOG/summary.txt"; cat "$LOG/summary.txt"; fi
exit $fails
