# Shared gate for corp-ssh / corp-scp (sourced). Mimics a corporate access wrapper:
#   1. VPN must be up            (e2e/.state/vpn-up)       else exit 255 "VPN is not connected"
#   2. session token not expired (e2e/.state/token-expired) else exit 255 "token expired"
#   3. OTP from $CORP_OTP or /dev/tty must match e2e/.state/otp, else exit 255 "invalid OTP"
# shellcheck shell=bash
CORP_E2E="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
STATE="${MMUX_E2E_STATE:-$CORP_E2E/.state}"
SSH_CFG="$STATE/ssh_config"
me=$(basename "$0")

corp_die() { echo "$me: $1" >&2; exit 255; }

corp_gate() {
  [ -f "$SSH_CFG" ] || { echo "$me: no $SSH_CFG (run scripts/e2e-up.sh)" >&2; exit 1; }
  [ -f "$STATE/vpn-up" ] || corp_die "connect to bastion: Network is unreachable (VPN is not connected; run corp-vpn up)"
  [ -f "$STATE/token-expired" ] && corp_die "token expired; re-authenticate (run corp-vpn up and enter a new OTP)"
  local want otp
  want=$(tr -d ' \n' < "$STATE/otp" 2>/dev/null) || corp_die "no OTP configured ($STATE/otp)"
  otp="${CORP_OTP:-}"
  if [ -z "$otp" ]; then
    if { : </dev/tty; } 2>/dev/null; then
      printf 'Okta verification code: ' >/dev/tty
      IFS= read -r otp </dev/tty || otp=
    else
      corp_die "OTP required: set CORP_OTP or run on a terminal"
    fi
  fi
  [ "$otp" = "$want" ] || corp_die "invalid OTP"
}
