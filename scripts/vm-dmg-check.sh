#!/usr/bin/env bash
# VM only: mount the DMG, screenshot its Finder window (light appearance; switching to dark over ssh does not take), install mmux.app, launch it, check that the
# local daemon runs from the bundle, screenshot the Dock.  scripts/vm-run.sh 'scripts/vm-dmg-check.sh dist/mmux-0.1.0.dmg'
set -euo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: run in the macOS VM: scripts/vm-run.sh '$0 $*'" >&2; exit 2; }
# guest-only grants for the ssh session (sshd-keygen-wrapper is the TCC-responsible process): screen capture
# (system db) and Apple Events to Finder (user db). SIP is off in the VM; see scripts/os-e2e.sh.
PW="${VM_PW:-lume}"; R=/usr/libexec/sshd-keygen-wrapper
tcc() { echo "$PW" | sudo -S -p '' sqlite3 "$1" "INSERT OR REPLACE INTO access (service,client,client_type,auth_value,auth_reason,auth_version,indirect_object_identifier,flags,last_modified) VALUES ('$2','$R',1,2,4,1,'$3',0,CAST(strftime('%s','now') AS INTEGER));"; }
tcc "/Library/Application Support/com.apple.TCC/TCC.db" kTCCServiceScreenCapture UNUSED
# macOS 26 also asks for the ssh session by bundle id (the "bypass the private window picker" prompt)
echo "$PW" | sudo -S -p '' sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "INSERT OR REPLACE INTO access (service,client,client_type,auth_value,auth_reason,auth_version,indirect_object_identifier,flags,last_modified) VALUES ('kTCCServiceScreenCapture','com.apple.sshd-session',0,2,4,1,'UNUSED',0,CAST(strftime('%s','now') AS INTEGER));"
tcc "$HOME/Library/Application Support/com.apple.TCC/TCC.db" kTCCServiceAppleEvents com.apple.finder
echo "$PW" | sudo -S -p '' killall tccd 2>/dev/null || true; killall tccd 2>/dev/null || true; sleep 1
DMG="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"; OUT="$HOME/mmux/docs/img/dmg"; mkdir -p "$OUT"
# appearance without System Events automation (no TCC prompt over ssh): global default + relaunch Finder
appearance() { if [[ $1 == true ]]; then defaults write -g AppleInterfaceStyle -string Dark; else defaults delete -g AppleInterfaceStyle 2>/dev/null || true; fi
  killall Finder; sleep 3; osascript -e "tell application \"Finder\" to open POSIX file \"$VOL\"" -e 'tell application "Finder" to activate' >/dev/null; sleep 2; }
win_png() { # <name>: crop the frontmost Finder window
  local b; b=$(osascript -e 'tell application "Finder" to get bounds of front window' | tr -d ' ')
  IFS=, read -r x1 y1 x2 y2 <<<"$b"; screencapture -x -R"$x1,$((y1-28)),$((x2-x1)),$((y2-y1+28))" "$OUT/$1.png" || echo "shot $1: screencapture unavailable (TCC); skipped"
}
hdiutil detach "/Volumes/mmux 0.1.0" -quiet 2>/dev/null || true
hdiutil attach "$DMG" -nobrowse -noautoopen -quiet; VOL="/Volumes/mmux 0.1.0"
osascript -e "tell application \"Finder\" to open POSIX file \"$VOL\"" -e 'tell application "Finder" to activate' >/dev/null; sleep 2
appearance false; sleep 1; win_png window-light
osascript -e 'tell application "Finder" to close every window' >/dev/null
rm -rf /Applications/mmux.app; ditto "$VOL/mmux.app" /Applications/mmux.app; hdiutil detach "$VOL" -quiet
codesign --verify --deep --strict /Applications/mmux.app && echo "codesign ok"
pkill -x mmux 2>/dev/null || true; open /Applications/mmux.app; sleep 6
pgrep -fl 'mmux.app/Contents/Resources/bin/mmux daemon' && echo "daemon from bundle: yes" || { echo "daemon from bundle: NO"; pgrep -fl mmuxd || true; }
screencapture -x "$OUT/desktop.png" || echo "shot desktop: screencapture unavailable (TCC); skipped"
pkill -x mmux || true
echo "shots: $OUT"
