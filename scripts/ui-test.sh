#!/usr/bin/env bash
# Z7 UI tests: ctl-driven golden images of mmux.app (no XCUITest).
# For each mock state (docs/mocks.html #state=…) and each theme: launch the real app offscreen against
# crates/mmux-ffi/fixtures/three-hosts.json, drive it over ctl (--drive, JSON lines), `shot` to
# docs/img/app/<name>.png, and compare with app/Tests/approved/<name>.png.
#   scripts/ui-test.sh            # run + compare (missing approvals are reported, not created)
#   APPROVE=1 scripts/ui-test.sh  # copy the new shots into app/Tests/approved (after looking at them!)
#   ONLY="palette agent" scripts/ui-test.sh
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: GUI tests run only in the macOS VM: scripts/vm-run.sh --gui '$0'" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APPBIN="${APPBIN:-$ROOT/app/build/mmux.app/Contents/MacOS/mmux}"
FIX="${MMUX_FIXTURE:-$ROOT/crates/mmux-ffi/fixtures/three-hosts.json}"
OUT="${MMUX_SHOT_DIR:-$ROOT/docs/img/app}"
APPROVED="$ROOT/app/Tests/approved"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT" "$APPROVED"
[[ -x "$APPBIN" ]] || "$ROOT/scripts/build-app.sh"

j() { printf '{"cmd":"%s","args":%s}\n' "$1" "$2"; }
# The fixture starts with prod-box's connect sheet open; close it with the intent the Cancel button sends.
CANCEL_SHEET='@intent {"intent":"connect_cancel"}'
RELAY_OPEN='@intent {"intent":"command","text":"relay open"}'
AGENTS_OPEN='@intent {"intent":"command","text":"agents open"}'
APPS_OPEN='@intent {"intent":"command","text":"apps open"}'
# f52: the fixture's human-mode agent session (fixtures/agents-sessions.json) and a consent plan with every agents grant + declared tools
AS_HUMAN="as-01JFXA0000000000000000HMN1"   # f52
# f43: as consent::plan sends it for an update: worker had agents.read; 2.0.0 adds spawn/control/approve/tag/tools and two tools
AGENTS_PLAN='{"app":"beads-fleet","version":"2.0.0","machines":{"forge":{"roles":["worker"],"grants":["agents.read","agents.spawn","agents.control","agents.approve","agents.tag","agents.tools"],"tools":[{"name":"bead_done","description":"Report the bead done with a one-line summary (ends the job)"},{"name":"bead_note","description":"Add a progress note to the bead (shown on the board)"}],"talk":["worker -> server topic:beads.*"]},"atlas":{"roles":["server"],"grants":[],"talk":["worker -> server topic:beads.*"]}},"added":["forge: agents.spawn","forge: agents.control","forge: agents.approve","forge: agents.tag","forge: agents.tools","forge: tool bead_done","forge: tool bead_note"],"removed":[],"needs_prompt":true}'   # f52; f43: a real update (added listed)
# f43: gh-prs first install: ui.commands:open-url asked on the Mac (powerful), its palette command, gh on omarchy
CMDS_PLAN='{"app":"gh-prs","version":"0.1.0","machines":{"omarchy":{"roles":["prs"],"grants":[],"talk":["mac -> prs topic:prs.list, topic:prs.summary, topic:prs.refresh"]},"mbp":{"roles":[],"grants":["ui.commands:open-url"],"talk":["mac -> prs topic:prs.list, topic:prs.summary, topic:prs.refresh"]}},"commands":["gh-prs.refresh — Refresh pull requests"],"added":["mbp: ui.commands:open-url","talk mac -> prs topic:prs.list, topic:prs.summary, topic:prs.refresh"],"removed":[],"needs_prompt":true}'   # f43
# scheduled jobs: a first install whose job role runs nightly on the devboxes (consent::schedule_words)
SCHED_PLAN='{"app":"backup","version":"0.1.0","machines":{"devbox-1":{"roles":["nightly"],"grants":[]},"devbox-2":{"roles":["nightly"],"grants":[]},"devbox-3":{"roles":["nightly"],"grants":[]}},"schedules":[{"role":"nightly","text":"every day at 03:00 local on machines labelled devbox (3 now)","detail":"runs ./backup.sh · up to 5m late per machine · stopped after 30m · missed while off: run once · still running: skip","nodes":["devbox-1","devbox-2","devbox-3"]}],"added":[],"removed":[],"needs_prompt":true}'
# f43 (f64 gap): a JS binding's mmux.prompt (palette input) and a long-running snippet cancelled with Esc
JS_PROMPT="@intent {\"intent\":\"command\",\"text\":\"js 'const b = await mmux.prompt(\\\"Branch to check out?\\\"); mmux.notify(\\\"checking out \\\" + b)'\"}"   # f43
JS_SPIN="@intent {\"intent\":\"command\",\"text\":\"js 'while (true) {}'\"}"   # fu-ui
JS_LONG="@intent {\"intent\":\"command\",\"text\":\"js 'await mmux.sleep(30000)'\"}"   # f43
# agents-alert (a12): pane ids are random per run, so steps are built from the drive log's last `ctl agents` reply.
#   click-done:    the notification click (agent_alert_clicked) on the first unseen done row
#   block-focused: that row (now seen + focused, app active) flips to blocked: core must not alert (§7 rule 2)
agents_step() {
  perl -MJSON::PP -e '
    my ($mode, $log) = @ARGV; my $last; my $J = JSON::PP->new->canonical;
    if ($mode eq "click-blocked") {
      # a17 agents-focus: ctl click on the first blocked row (from the last find reply) that is not the focused pane
      my ($fl, $pl); open my $g, "<", $log or exit 1;
      while (<$g>) { $fl = $_ if /^\{.*"result":\[.*insp\.agents\.row:/; $pl = $_ if /^\{.*"result":\[\{.*"focused":/ }
      exit 1 unless $fl && $pl;
      my ($foc) = map { $_->{id} } grep { $_->{focused} } @{ decode_json($pl)->{result} };
      my ($r) = grep { $_ ne "insp.agents.row:" . ($foc // "") } map { $_->{id} } @{ decode_json($fl)->{result} } or exit 1;
      print $J->encode({cmd => "click", args => {el => $r}}), "\n";
      exit 0;
    }
    open my $f, "<", $log or exit 1;
    while (<$f>) { $last = $_ if /^\{.*"result":\{"agents":/ }
    exit 1 unless $last;
    my @rows = @{ decode_json($last)->{result}{agents} };
    if ($mode eq "click-done") {
      my ($r) = grep { $_->{state} eq "done" && !$_->{seen} } @rows or exit 1;
      print "\@intent ", $J->encode({intent => "agent_alert_clicked", key => $r->{key}}), "\n";
    } else {
      my ($r) = grep { $_->{state} eq "done" && $_->{seen} } @rows or exit 1;
      print "\@intent ", $J->encode({intent => "agent_event", host_id => $r->{host_id}, ev => {prev => "done",
        agent => {pane => $r->{pane}{pane_id}, app => $r->{app}, label => $r->{label}, state => "blocked", source => "osc", age_ms => 60000, detail => "focused: no alert"}}}), "\n";
    }' "$1" "$WORK/$name.log"
}
# paste states (CONTRACTS §9, §11): a committed PNG > 512 KiB (so the progress toast shows), pasted with ctl
PASTE_IMG="${PASTE_IMG:-$ROOT/app/Resources/brand/icon-1024.png}"
# pair-phone: fixtures/pair-tokens.json's tokens expire at 1800000600000; 18 s into their 10 min
PAIR_CLOCK=1800000018000
# fixture fake daemon knobs (mmux-core conn/fake.rs, p04): per-chunk delay; MMUX_FAKE_FILES=0 drops the `files` cap
paste_env() {
  case "$1" in
    *paste-progress) echo "MMUX_FAKE_PUT_DELAY_MS=1500" ;;
    *paste-old-daemon) echo "MMUX_FAKE_FILES=0" ;;
    hook-*) echo "MMUX_HOOK_SHELL=/bin/sh" ;;   # hooks: the fake key flow runs in /bin/sh, never the VM user's login shell
    # docs/mobile.md: fixed fake tokens (one QR every run) and a pinned clock (the countdown reads 9:42)
    pair-*) echo "MMUX_PAIR_TOKEN_FIXTURE=$ROOT/crates/mmux-ffi/fixtures/pair-tokens.json MMUX_PAIR_CLOCK_MS=$PAIR_CLOCK" ;;
  esac
}
# Relay states run on the fixture with a scripted relay; everything else on three-hosts (relay-free on purpose).
fix_for() {
  case "$1" in
    # harness/apps/CONTRACTS.md §12.4: apps states on fixtures/apps.json (base three-hosts + two apps)
    *apps-settings*) echo "$ROOT/crates/mmux-ffi/fixtures/apps-settings.json" ;;   # live app settings (docs/apps.md §5)
    apps-real|apps-confirm|*apps-undo|*apps-board|*apps-health|*apps-web-pane*|*apps-projects*) echo "$ROOT/crates/mmux-ffi/fixtures/apps-real.json" ;;   # f43: the real beads-fleet / fleet-health bundles (fixtures/apps-real.mjs)
    *apps*) echo "${MMUX_APPS_FIXTURE:-$ROOT/crates/mmux-ffi/fixtures/apps.json}" ;;
    *relay-empty) echo "$FIX" ;;
    # f52: agent sessions (controller badges, tags, a human-mode session) on top of fixtures/agents.json
    *agents-sessions|agents-takeover) echo "${MMUX_AGENTS_SESSIONS_FIXTURE:-$ROOT/crates/mmux-ffi/fixtures/agents-sessions.json}" ;;   # f52
    # harness/agents/CONTRACTS.md §9: agents states on fixtures/agents.json (base three-hosts + agents + script)
    *agents*) echo "${MMUX_AGENTS_FIXTURE:-$ROOT/crates/mmux-ffi/fixtures/agents.json}" ;;
    *relay*) echo "${MMUX_RELAY_FIXTURE:-$ROOT/crates/mmux-ffi/fixtures/relay-hosts.json}" ;;
    *) echo "$FIX" ;;
  esac
}
# Behaviour checks on the drive log (ctl replies, one JSON line each), beyond the golden image.
check_for() {
  case "$1" in
    relay-kill)
      # 1st find: the × is there; the click succeeds; 2nd find: gone (bridge down); the row is no longer "running"
      local finds; finds="$(grep -o '"result":\[[^]]*\]' "$2" || true)"
      local before after row; before="$(sed -n 1p <<<"$finds")"; after="$(sed -n 2p <<<"$finds")"; row="$(sed -n 3p <<<"$finds")"
      [[ "$before" == *'insp.relay.kill:pg'* ]] || { echo "kill button not in the tree before the click: $before"; return 1; }
      [[ "$after" != *'insp.relay.kill:pg'* ]] || { echo "bridge pg still has a kill button after ctl click --el: $after"; return 1; }
      [[ "$row" == *'insp.relay.bridge:pg'* && "$row" != *running* ]] || { echo "bridge pg row still running: $row"; return 1; } ;;
    apps-view-failed)
      # f35: the ctl click on worker@forge's Restart ran core's AppAction{beads-fleet, restart} (the fixture's toast)
      grep -q '"ok":false.*insp.apps.action:restart\|no element `insp.apps.action:restart\|has no frame yet' "$2" && { echo "ctl click on insp.apps.action:restart:beads-fleet/worker@forge failed: $(grep '"ok":false' "$2" | head -2)"; return 1; }   # f35
      grep -q 'beads-fleet restart (fixture)' "$2" || { echo "no AppAction effect (toast 'beads-fleet restart (fixture)') after ctl click --el insp.apps.action:restart:beads-fleet/worker@forge"; return 1; } ;;   # f35
    apps-consent)   # f37: every grant of the plan is drawn; the answers: approve without forge pane.spawn (f43: + the new secret, unticked from the start), then Esc = cancel
      perl -MJSON::PP -e '
        my ($log) = @ARGV; my ($find, @ans); open my $f, "<", $log or die "no log\n";
        while (<$f>) { $find //= $_ if /^\{.*"result":\[.*sheet\.consent\.grant:/; push @ans, decode_json($1) if /apps consent answer \(fixture\) (\{.*\})/ }
        $find or die "no ctl find reply with sheet.consent.grant ids\n";
        my %r = map { ($_->{id} => $_->{rect}) } @{ decode_json($find)->{result} };
        for my $g (qw(atlas:agents.read atlas:secrets:PROBE_TOKEN forge:agents.read forge:pane.spawn mbp:agents.read)) { $r{"sheet.consent.grant:$g"} or die "grant $g not drawn (no frame)\n" }
        $r{"sheet.consent.$_"} or die "no $_ button frame\n" for qw(approve cancel);
        $r{"sheet.consent"} && $r{"sheet.consent"}{h} <= 640 or die "sheet taller than 640 pt\n";
        @ans == 2 or die "want 2 consent answers (approve, then Esc), got " . scalar(@ans) . ": " . join(" ", map { encode_json($_) } @ans) . "\n";
        my $d = encode_json($ans[0]{deselected});
        ($ans[0]{approved} && $d eq q([["atlas","secrets:PROBE_TOKEN"],["forge","pane.spawn"]])) or die "approve answer: want deselected [[atlas,secrets:PROBE_TOKEN],[forge,pane.spawn]] (f43: the new powerful secret starts unticked), got " . encode_json($ans[0]) . "\n";
        # answer 2: everything unticked, then Esc: it must be the Esc cancel (f43: Approve with nothing ticked is allowed)
        !$ans[1]{approved} or die "Esc approved (Esc must cancel): " . encode_json($ans[1]) . "\n";
        print "apps-consent: approve deselected $d; Esc cancelled\n";
      ' "$2" 2>&1 >/dev/null || return 1
      # f43: an added grant's row is highlighted (warn fill), a granted-before row is not: same spot in each row
      local pts; pts="$(perl -MJSON::PP -ne '$last = $_ if /^\{.*"result":\[.*sheet\.consent\.grant:/; END { my %r = map { ($_->{id} => $_->{rect}) } @{ decode_json($last)->{result} };
        my @p = map { my $r = $r{"sheet.consent.grant:$_"} or die "no frame $_\n"; sprintf("%.1f,%.1f", $r->{x} + $r->{w} * 0.6, $r->{y} + 3) } qw(atlas:secrets:PROBE_TOKEN atlas:agents.read); print "@p" }' "$2")"
      local px; px="$(/usr/bin/python3 "$ROOT/scripts/png-probe.py" "$OUT/$1.png" 1480 $pts 2>&1)" || { echo "pixel probe failed (points: $pts): $px"; return 1; }
      perl -e 'my @v = map { [split] } split /\n/, $ARGV[0]; my $d = 0; $d += abs($v[0][$_] - $v[1][$_]) for 0..2;
        $d >= 12 or die "the added grant (atlas secrets:PROBE_TOKEN) is not highlighted: rgb @{$v[0]} vs granted-before row @{$v[1]} (diff $d < 12)\n"' "$px" 2>&1 || return 1 ;;   # f37; f43: highlight probe
    apps-status-item)   # f37: item frames, the badge chip, one notification line, the click opened beads-fleet's board panel
      grep -q '"id":"status.app:beads-fleet","label":"[^"]*","rect":{' "$2" || { echo "status.app:beads-fleet not drawn: $(grep -o '"id":"status.app:[^}]*' "$2" | head -2)"; return 1; }
      grep -q '"id":"status.app:fleet-health","label":"[^"]*","rect":{' "$2" || { echo "status.app:fleet-health not drawn"; return 1; }
      grep -q '"id":"pane.appbadge:beads-fleet/atlas/[^"]*","label":"mr-4kq","rect":{' "$2" || { echo "no drawn pane.appbadge for atlas: $(grep -o 'pane.appbadge[^}]*' "$2" | head -2)"; return 1; }
      # the click asks for the app's first panel (`app:beads-fleet/board`), not the Apps tab: a board tab, or (until the
      # app-panel resource kind lands) core's toast naming that panel
      { grep '"id":"insp.tab:' "$2" | grep -qi '"label":"[^"]*board'; } || grep -q '"id":"toast:[^"]*","label":"[^"]*app:beads-fleet/board' "$2" \
        || { echo "click on status.app:beads-fleet did not ask for its board panel: $(grep -o '"id":"\(insp.tab\|toast\):[^}]*' "$2" | head -6 | tr '\n' ' ')"; return 1; }
      local n; n="$(grep -c '"app":"beads-fleet"' "$WORK/$1.alerts" 2>/dev/null || true)"
      [[ "$n" == 1 ]] || { echo "want 1 beads-fleet notification line (MMUX_ALERTS=log), got ${n:-0}: $(cat "$WORK/$1.alerts" 2>/dev/null)"; return 1; } ;;   # f37
    apps-panel-close)   # f36: the panel was open, `inspector close` closed its tab, and ctl still answers after it
      grep -q '"id":"apppanel:beads-fleet/board"' "$2" || { echo "the board panel never opened"; return 1; }   # f36
      grep -A3 '"text":"inspector close"' "$2" | grep -q '"result":\[.*"id":"insp.tab:' || { echo "no ctl reply after inspector close (app hung?)"; return 1; }   # f36
      ! grep -A3 '"text":"inspector close"' "$2" | grep -q '"label":"board"' || { echo "board tab still open after inspector close"; return 1; } ;;   # f36
    *agents-sessions)   # f52: the controller badge is drawn (a frame); ctl click on Release ended the human mode (fixture daemon line, indicator gone)
      grep -q '"id":"insp.agents.controller:as-01JFXA0000000000000000AB01","label":"beads-fleet","rect":{' "$2" || { echo "controller badge insp.agents.controller:…AB01 not drawn: $(grep -o '"id":"insp.agents.controller:[^}]*' "$2" | head -2)"; return 1; }   # f52
      grep -q "\"id\":\"insp.agents.release:$AS_HUMAN\",\"label\":\"Release\",\"rect\":{" "$2" || { echo "no drawn Release button for $AS_HUMAN before the click"; return 1; }   # f52
      grep -q "agents agents.release (fixture) {\"mode\":\"auto\",\"session\":\"$AS_HUMAN\"" "$2" || { echo "ctl click on insp.agents.release:$AS_HUMAN did not release it (no agents.release call)"; return 1; }   # f52
      [[ "$(grep -c "\"id\":\"insp.agents.human:$AS_HUMAN\"" "$2")" == 1 ]] || { echo "want the human-mode indicator in the find before Release and not in the one after: seen $(grep -c "\"id\":\"insp.agents.human:$AS_HUMAN\"" "$2")x"; return 1; } ;;   # f52
    agents-takeover)   # f52: "you have control" + Release on the row and on the pane header, all drawn
      for id in "insp.agents.human:$AS_HUMAN" "insp.agents.release:$AS_HUMAN" "pane.agenthuman:$AS_HUMAN" "pane.agentrelease:$AS_HUMAN"; do   # f52
        grep -q "\"id\":\"$id\",\"label\":\"[^\"]*\",\"rect\":{" "$2" || { echo "$id not drawn (no frame)"; return 1; }   # f52
      done ;;   # f52
    apps-consent-agents)   # f52: every agents grant row is drawn; Approve answers with nothing withheld
      for g in agents.read agents.spawn agents.control agents.approve agents.tag agents.tools; do   # f52
        grep -q "\"id\":\"sheet.consent.grant:forge:$g\",\"label\":\"[^\"]*\",\"rect\":{" "$2" || { echo "grant forge:$g not drawn"; return 1; }   # f52
      done ;;   # f52
    apps-consent-commands)   # f43: the Mac's ui.commands allowlist grant is drawn (a row you can untick)
      grep -q '"id":"sheet.consent.grant:mbp:ui.commands:open-url","label":"[^"]*","rect":{' "$2" || { echo "grant mbp:ui.commands:open-url not drawn"; return 1; } ;;   # f43
    apps-consent-schedule)   # scheduled jobs: the job's plain-words row is drawn
      grep -q '"id":"sheet.consent.schedule:nightly","label":"[^"]*","rect":{' "$2" || { echo "schedule row nightly not drawn"; return 1; } ;;
    *apps-web-pane|*apps-web-pane-keys)   # web panes (docs/apps.md §8): the board is a pane next to the terminal, focused
      grep -q '"id":"webpane:beads-fleet/board"' "$2" || { echo "no web pane: $(grep -o '"id":"\(webpane\|pane\):[^}]*' "$2" | head -4 | tr '\n' ' ')"; return 1; }
      local fps; fps="$(grep -o '"result":"[a-z0-9-]*/[0-9A-Z]\{26\}"' "$2" | cut -d'"' -f4 | tr '\n' ' ')"
      [[ "$(echo $fps | awk '{print $NF}')" == web/* ]] || { echo "the web pane is not focused at the end (focused: $fps)"; return 1; }
      [[ "$1" != *keys || "$(echo $fps | awk '{print $1}')" != web/* ]] || { echo "⌃S k with the page focused did not leave the web pane (focused: $fps)"; return 1; } ;;
    *apps-settings)   # the Settings form from [config], scope All machines
      grep -q '"id":"insp.apps.settings:agent-farm"' "$2" || { echo "no settings form: $(grep -o '"id":"insp.apps[^}]*' "$2" | head -4 | tr '\n' ' ')"; return 1; } ;;
    apps-settings-forge)   # …scoped to forge: its own value is shown
      grep -q '"id":"insp.apps.settings.scope:agent-farm"' "$2" || { echo "no scope popup"; return 1; } ;;
    *apps-projects)   # apps/projects: the overview panel opened (its tab) and drew from the bridge
      grep -q '"id":"apppanel:projects/overview"' "$2" || { echo "the projects overview never opened: $(grep -o '"id":"\(apppanel\|insp.tab\):[^}]*' "$2" | head -4 | tr '\n' ' ')"; return 1; } ;;
    *apps-projects-page)   # apps/projects: a workspace's project page as a web pane next to the terminal
      grep -q '"id":"webpane:projects/project"' "$2" || { echo "no project page pane: $(grep -o '"id":"\(webpane\|pane\):[^}]*' "$2" | head -4 | tr '\n' ' ')"; return 1; } ;;
    *apps-board|*apps-health)   # f43: the real app's web panel opened (its tab) and drew from the bridge
      grep -q '"id":"apppanel:[a-z-]*/board"' "$2" || { echo "the panel never opened: $(grep -o '"id":"\(apppanel\|insp.tab\):[^}]*' "$2" | head -4 | tr '\n' ' ')"; return 1; } ;;   # f43
    js-prompt)   # f43: mmux.prompt opened the palette as a prompt with its title
      grep -q 'Branch to check out' "$2" || { echo "no prompt titled 'Branch to check out?' in the view"; return 1; } ;;   # f43
    apps-undo|paper-apps-undo)   # fu-ui: Remove confirmed -> an undo toast with a drawn Undo button; nothing removed yet
      grep -q '"id":"toast.undo:apps.rm:fleet-health","label":"Undo","rect":{' "$2" || { echo "no drawn Undo button (toast.undo:apps.rm:fleet-health): $(grep -o '"id":"toast[^}]*' "$2" | head -3)"; return 1; }   # fu-ui
      ! grep -q 'fleet-health rm (fixture)' "$2" || { echo "removed inside the undo window"; return 1; } ;;   # fu-ui
    js-error)   # fu-ui: a runaway snippet's toast is plain words (no engine names)
      grep -q '"label":"Script stopped: [a-z0-9 ]*"' "$2" || { echo "no plain-words 'Script stopped' toast: $(grep -o '"id":"toast:[^}]*' "$2" | head -3)"; return 1; }   # fu-ui
      ! grep -o '"id":"toast:[^}]*' "$2" | grep -q 'Error' || { echo "engine jargon in a toast"; return 1; } ;;   # fu-ui
    hook-running)   # hooks (docs/hooks.md): the sheet with live output and a drawn Cancel
      grep -q '"id":"sheet.hook.button:cancel","label":"Cancel","rect":{' "$2" || { echo "no drawn Cancel (sheet.hook.button:cancel): $(grep -o '"id":"sheet.hook[^}]*' "$2" | head -4)"; return 1; } ;;
    pair-phone)   # docs/mobile.md: the QR, every fixture machine's row and both buttons are drawn; the countdown is pinned
      for id in sheet.pair.qr sheet.pair.host:mbp sheet.pair.host:atlas sheet.pair.host:forge sheet.pair.label sheet.pair.regenerate sheet.pair.close sheet.pair.expiry; do
        grep -q "\"id\":\"$id\"[^}]*\"rect\":{" "$2" || { echo "no drawn $id: $(grep -o '"id":"sheet.pair[^}]*' "$2" | head -4)"; return 1; }
      done
      grep -q '"id":"sheet.pair.qr"[^}]*"label":"mmux://pair?p=' "$2" || { echo "the QR carries no mmux://pair URI: $(grep -o '"id":"sheet.pair.qr[^}]*' "$2" | head -1)"; return 1; } ;;
    hook-failed)   # hooks: a failed run keeps the sheet with Skip and Retry
      for b in retry skip; do grep -q "\"id\":\"sheet.hook.button:$b\",\"label\":\"[^\"]*\",\"rect\":{" "$2" || { echo "no drawn sheet.hook.button:$b: $(grep -o '"id":"sheet.hook[^}]*' "$2" | head -4)"; return 1; }; done ;;
    js-cancel)   # f43: Esc while a snippet runs cancels it (toast)
      grep -q '"label":"JS snippet cancelled"' "$2" || { echo "no 'JS snippet cancelled' toast: $(grep -o '"id":"toast:[^}]*' "$2" | head -3)"; return 1; } ;;   # f43
    paste-old-daemon)
      # the paste is refused (no `files` cap): the ctl reply is an error that names the fix
      grep -q 'mmux host test' "$2" || { echo "no 'mmux host test' error for an old daemon"; return 1; } ;;
    *agents-badges)
      # a10: every sidebar agents badge reports its frame (ctl find returns it with a rect), at least 3 sessions
      local n; n="$(grep 'sidebar\.agents:' "$2" | perl -ne '$n++ while /"id":"sidebar\.agents:[^"]*"[^{}]*"rect":\{/g; END { print $n+0 }')"
      [[ "$n" -ge 3 ]] || { echo "want >= 3 sidebar.agents ids with frames, got $n"; return 1; } ;;
    agents-foot|paper-agents-foot)
      # GH #28: both tabs and every fixture agent (6) drawn with frames; the 2nd row selected (`j` with the list focused)
      perl -MJSON::PP -e '
        my ($log) = @ARGV; my $els; open my $f, "<", $log or die "no log\n";
        while (<$f>) { next unless /^\{.*"sidebar\.foot\./; my $o = eval { decode_json($_) } or next; $els = $o->{result} if ref $o->{result} eq "ARRAY" }
        $els or die "no ctl find reply with sidebar.foot ids\n";
        my %r = map { ($_->{id} // "") => $_ } grep { $_->{rect} } @$els;
        $r{"sidebar.foot.tab:$_"} or die "tab $_ not drawn\n" for qw(agents hosts);
        my @rows = grep { /^sidebar\.foot\.agent:/ } sort { $r{$a}{rect}{y} <=> $r{$b}{rect}{y} } keys %r;
        @rows >= 6 or die "want 6 drawn agent rows, got " . scalar(@rows) . "\n";
        grep({ $_ eq "selected" } @{ $r{$rows[1]}{state} // [] }) or die "row 2 ($rows[1]) not selected\n";
        print "agents-foot: " . scalar(@rows) . " rows\n";' "$2" >/dev/null || return 1 ;;
    agents-foot-hosts)
      # GH #28: the Hosts tab draws the hosts (frames) and no agent rows
      local n; n="$(grep -o '"id":"sidebar\.host:[^"]*","label":"[^"]*","rect":{' "$2" | wc -l | tr -d ' ')"
      [[ "$n" -ge 3 ]] || { echo "want >= 3 drawn sidebar.host rows on the Hosts tab, got $n"; return 1; }
      ! grep -q '"id":"sidebar\.foot\.agent:[^"]*","label":"[^"]*","rect":{' "$2" || { echo "agent rows drawn on the Hosts tab"; return 1; } ;;
    agents-narrow)
      # the blocked pane (atlas, `claude · needs you · 1m`) keeps a drawn chip (a frame) in a narrow header
      local n; n="$(grep -o '"id":"pane\.agent:[^"]*","label":"[^"]*needs you[^"]*","rect":{' "$2" | wc -l | tr -d ' ')"
      [[ "$n" -ge 1 ]] || { echo "no needs-you pane chip in a 960 pt window: $(grep -o '"id":"pane\.agent:[^"]*","label":"[^"]*"' "$2" | head -3)"; return 1; } ;;
    agents-narrow-tab)
      # 960 pt with the Agents tab open: its tab keeps the whole title ("Ag…" before): a frame >= its natural width
      perl -MJSON::PP -e '
        my ($log) = @ARGV; my $tabs; open my $f, "<", $log or die "no log\n";
        while (<$f>) { next unless /^\{.*"insp\.tab:/; my $o = eval { decode_json($_) } or next; $tabs = $o->{result} if ref $o->{result} eq "ARRAY" }
        $tabs or die "no ctl find reply with insp.tab ids\n";
        my ($a) = grep { ($_->{id} // "") eq "insp.tab:agents" } @$tabs or die "no Agents tab in " . join(" ", map { $_->{id} } @$tabs) . "\n";
        $a->{rect} && $a->{rect}{w} >= 80 or die "Agents tab is " . ($a->{rect} ? $a->{rect}{w} : "not drawn") . " pt wide (< 80: title cut)\n";
        print "agents-narrow-tab: Agents tab $a->{rect}{w} pt\n";
      ' "$2" 2>&1 >/dev/null || return 1 ;;
    agents-focus)
      # a17: the clicked blocked row (not focused before) is the focused pane after, in ctl panes and the tree
      perl -MJSON::PP -e '
        my ($log) = @ARGV; my (@panes, $row, $tree);
        open my $f, "<", $log or die "no log\n";
        while (<$f>) {
          next unless /^\{/; my $o = eval { decode_json($_) } or next; my $r = $o->{result};
          next unless ref $r eq "ARRAY";
          if (@$r && exists $r->[0]{focused}) { push @panes, $r }
          elsif (grep { ($_->{id} // "") =~ /^insp\.agents\.row:/ } @$r) { $row //= $r }
          elsif (grep { ($_->{id} // "") =~ /^pane:/ } @$r) { $tree = $r }
        }
        @panes == 2 or die "want 2 ctl panes replies, got " . scalar(@panes) . "\n";
        $row or die "no blocked insp.agents.row in ctl find\n";
        my ($before) = map { $_->{id} } grep { $_->{focused} } @{ $panes[0] };
        my ($want) = grep { $_ ne ($before // "") } map { $_->{id} =~ s/^insp\.agents\.row://r } @$row or die "every blocked row is focused already\n";
        my ($after) = map { $_->{id} } grep { $_->{focused} } @{ $panes[1] };
        ($after // "") eq $want or die "ctl click --el insp.agents.row:$want focused " . ($after // "none") . " (before: " . ($before // "none") . ")\n";
        my ($pid) = $want =~ m{/([^/]+)$};
        ($tree && grep { ($_->{id} // "") =~ /\Q$pid\E/ } @$tree) or die "tree: pane $pid is not state:focused\n";
        print "agents-focus: $before -> $want\n";
      ' "$2" 2>&1 >/dev/null || return 1 ;;
    agents-alert)
      # a12 (CONTRACTS §7): the fixture script flips ledger to blocked -> exactly one alert line (MMUX_ALERTS=log), for
      # that pane; the notification click on an unseen done row focuses it and the dock badge (needs+done) drops;
      # that focused row going blocked while mmux is active -> no line. Three `agents` replies: before/after click/after flip.
      grep -q 'insp.agents.row:' "$2" || { echo "no blocked agents row in the tree"; return 1; }
      perl -MJSON::PP -e '
        my ($log, $alog) = @ARGV; my (@ag, $panes, $clicked);
        open my $f, "<", $log or die "no log\n";
        while (<$f>) {
          next unless /^\{/; my $o = eval { decode_json($_) } or next; my $r = $o->{result};
          if (ref $r eq "HASH" && $r->{agents}) { push @ag, $r }
          elsif (ref $r eq "ARRAY" && @$r && exists $r->[0]{focused}) { $panes //= $r }
          elsif (ref $r eq "HASH" && ref $r->{intent} eq "HASH" && ($r->{intent}{intent} // "") eq "agent_alert_clicked") { $clicked = $r->{intent}{key} }
        }
        @ag == 3 or die "want 3 ctl agents replies, got " . scalar(@ag) . "\n";
        defined $clicked or die "no agent_alert_clicked step (no unseen done row?)\n";
        my ($want) = map { $_->{key} } grep { ($_->{detail} // "") eq "approval: apply patch" && $_->{state} eq "blocked" } @{ $ag[0]{agents} };
        defined $want or die "the scripted pane is not blocked in ctl agents\n";
        my @lines = do { open my $af, "<", $alog or die "no alert log $alog\n"; grep { /\S/ } <$af> };
        my @keys = map { (eval { decode_json($_) } // {})->{key} // "?" } @lines;
        my ($flip) = grep { $_->{key} eq $clicked } @{ $ag[2]{agents} };
        ($flip && $flip->{state} eq "blocked") or die "focused flip of $clicked did not reach the model\n";
        !grep { $_ eq $clicked } @keys or die "focused -> no line: alert posted for the focused pane $clicked while mmux is active\n";
        (@keys == 1 && $keys[0] eq $want) or die "want 1 agent alert for $want, got " . scalar(@keys) . ": @keys\n";
        my ($fp) = map { $_->{id} } grep { $_->{focused} } @{ $panes // [] };
        ($fp // "") eq $clicked or die "the notification click did not focus $clicked (focused: " . ($fp // "none") . ")\n";
        my ($b1, $b2) = map { $_->{badge} // 0 } @ag[0, 1];
        $b2 < $b1 or die "dock badge did not drop after the click: $b1 -> $b2\n";
        print "agents-alert: 1 alert for $want, click focused $clicked, badge $b1 -> $b2, focused flip silent\n";
      ' "$2" "$WORK/$1.alerts" 2>&1 >/dev/null || return 1 ;;
  esac
}
# h14 herdr states: the app's herdr home is a fresh copy of the Pixel HQ fixture home, the engine clock is fixed.
HERDR_HOME_FIX="${HERDR_HOME_FIX:-$ROOT/crates/mmux-herdr/tests/fixtures/px-home}"
HERDR_CLOCK=1767225600000
# herdr-ex-<layout>: the herdr-layout-examples gallery (+ Pixel HQ). Home = px-home + each committed example's
# layouts/ and mods/ (what `mmux herdr add <ex> --all` writes there; no network, nothing gitignored). Override with
# HERDR_EX_HOME (e.g. a live home filled by `mmux herdr add herdrdev/herdr-layout-examples --all`).
EXREF="$ROOT/crates/mmux-herdr/tests/fixtures/ref/ex"
ex_home() {
  local d="$WORK/ex-home"
  if [[ ! -d "$d" ]]; then
    cp -R "$ROOT/crates/mmux-herdr/tests/fixtures/px-home" "$d"
    for x in "$EXREF"/*/; do
      [[ -d "$x/layouts" ]] && cp -R "$x/layouts/." "$d/layouts/"
      [[ -d "$x/mods" ]] && cp -R "$x/mods/." "$d/mods/"
    done
  fi
  echo "$d"
}
# Their fixture: three-hosts with the active space (atlas "pty fan-out") in a committed demo folder, so Code's
# explorer and CSS view (public/css/site.css, read locally) have something to show.
ex_fixture() {
  local f="$WORK/ex-fixture.json"
  [[ -f "$f" ]] || SITE="$ROOT/crates/mmux-herdr/tests/fixtures/ex-site" perl -0pe \
    's/("name": "pty fan-out",\n(\s*)"branch": "feat\/fanout",)/$1\n$2"cwd": "$ENV{SITE}",/' "$FIX" > "$f"
  echo "$f"
}
# apps-consent: the `consent` plan of the fixture's first app that has one, as one JSON line
apps_consent_plan() {
  perl -MJSON::PP -e 'local $/; my $f = decode_json(<STDIN>); my ($a) = grep { $_->{consent} } @{ $f->{apps} || [] } or die "no consent plan\n";
    print JSON::PP->new->canonical->encode($a->{consent})' < "${MMUX_APPS_FIXTURE:-$ROOT/crates/mmux-ffi/fixtures/apps.json}"
}
# f37 apps-consent: the fixture plan as an update (1.1.0 from a pinned git source): forge newly asks pane.spawn and a link
# driver, atlas a secret and exposes a port; `added` marks them (highlighted on the sheet)
apps_consent_update() {   # f37
  apps_consent_plan | perl -MJSON::PP -e 'my $p = decode_json(<STDIN>); my $m = $p->{machines}; my $sha = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    $p->{version} = "1.1.0"; $p->{source} = "git+https://github.com/mmux-dev/fleet-health#a81d07c4e2b95f1d3c6a7b8e9f0a1b2c3d4e5f60";
    push @{ $m->{forge}{grants} }, "pane.spawn"; $m->{forge}{drivers} = { "corp-proxy" => $sha };
    push @{ $m->{atlas}{grants} }, "secrets:PROBE_TOKEN"; $m->{atlas}{secrets} = ["PROBE_TOKEN"]; $m->{atlas}{exposes} = ["probe metrics :9100"];
    $p->{added} = ["forge: pane.spawn", "atlas: secrets:PROBE_TOKEN", "driver corp-proxy sha256:$sha"]; $p->{removed} = []; $p->{needs_prompt} = JSON::PP::true;
    print JSON::PP->new->canonical->encode($p)'   # f37
}   # f37
# f37 apps-status-item: a [ui] badges signal for atlas's `cargo test` pane (pane ids are random: from the last `ctl panes` reply)
apps_badge_step() {   # f37
  perl -MJSON::PP -e 'my $last; open my $f, "<", $ARGV[0] or exit 1; while (<$f>) { $last = $_ if /^\{.*"result":\[\{.*"ref":/ }
    exit 1 unless $last; my ($p) = grep { $_->{host} eq "atlas" && ($_->{title} // "") eq "cargo test" } @{ decode_json($last)->{result} } or exit 1;
    print "\@intent ", JSON::PP->new->canonical->encode({intent => "app_signal", node => "atlas", app => "beads-fleet", topic => "beads.badge",
      data => {pane => $p->{ref}, text => "mr-4kq", tone => "info"}}), "\n"' "$WORK/$name.log"   # f37
}   # f37
herdr_layout() { echo "@intent {\"intent\":\"command\",\"text\":\"herdr layout $1\"}"; echo "SLEEP 2.5"; }

steps_for() {
  case "$1" in
    default|theme-*) echo "$CANCEL_SHEET" ;;
    palette) echo "$CANCEL_SHEET"; j keys '{"keys":"<D-k>"}'; j type '{"text":"spl"}' ;;
    picker)  echo "$CANCEL_SHEET"; j keys '{"keys":"<C-s>o"}'; j type '{"text":"design"}' ;;
    resize)  echo "$CANCEL_SHEET"; j keys '{"keys":"<C-s>r"}' ;;
    # mock state=prefix is the instant after ⌃S (status bar pill + hints); which-key pops at 400 ms (§13)
    prefix)  echo "$CANCEL_SHEET"; echo "FAST $(j keys '{"keys":"<C-s>"}')" ;;
    whichkey) echo "$CANCEL_SHEET"; j keys '{"keys":"<C-s>"}'; echo "SLEEP 0.9" ;;
    focus)   echo "$CANCEL_SHEET"; j keys '{"keys":"<C-s>i"}' ;;
    connect) j type '{"text":"482"}' ;;   # mock: 3 of 6 OTP digits typed
    # mock: the pointer hovers the design.html tab (Changes diff still showing), it has not clicked yet
    agent)   echo "$CANCEL_SHEET"; j move '{"el":"insp.tab:doc"}' ;;
    # wave 7 (G8/N3/Y3/Z8/I4): `@vm` overlays (core-shaped JSON, see app Driver) where core has no source yet;
    # X4 plugin tabs and A6 pane states come from fixture switches (ctl `fixture`, fixtures/three-hosts.json).
    diff-split)   echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"inspector layout split"}'; echo '@intent {"intent":"command","text":"inspector select next"}' ;;
    diff-cursor)  echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"inspector select next"}'; echo '@intent {"intent":"command","text":"inspector select next"}' ;;
    plugin-tree)  echo "$CANCEL_SHEET"; j fixture '{"switch":"plugin-tree"}' ;;
    plugin-table) echo "$CANCEL_SHEET"; j fixture '{"switch":"plugin-table"}' ;;
    plugin-form)  echo "$CANCEL_SHEET"; j fixture '{"switch":"plugin-form"}'; echo "SLEEP 0.6"; j click '{"el":"plugin.field:title"}'; j keys '{"keys":"Buy oat milk"}'; echo '@intent {"intent":"user_input"}' ;;
    plugin-md)    echo "$CANCEL_SHEET"; j fixture '{"switch":"plugin-md"}' ;;
    plugin-invalid) echo "$CANCEL_SHEET"; j fixture '{"switch":"plugin-invalid"}' ;;
    # human-input paths (user_input = the person took over) so the golden shows the state, not the agent overlay
    page)         echo "$CANCEL_SHEET"; j click '{"el":"insp.tab:doc"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 2" ;;
    # Y3 via core (ffi-api §7.1 #8): Ghostty config text → term_rect padding, font, cursor, opacity. The config is
    # global; the shot shows only the focused atlas shell (zoomed), which re-wraps — V-r3 N9: the nvim fixture
    # screen can't redraw at a new width, so it must not be in this golden
    terminal)     echo "$CANCEL_SHEET"; echo '@intent {"intent":"ghostty_config","path":"g","text":"font-family = Menlo\nfont-size = 13.5\ncursor-style = bar\nwindow-padding-x = 20\nwindow-padding-y = 10\nbackground-opacity = 0.92\nfont-thicken = true\nadjust-cell-height = 5%\n"}'; j keys '{"keys":"<C-s>z"}'; echo "SLEEP 0.6" ;;
    selection)    echo "$CANCEL_SHEET"; j drag '{"x":262,"y":188,"to_x":520,"to_y":206}'; echo '@intent {"intent":"user_input"}' ;;
    # A6 (§7 reconnect): pane liveness overlays computed by core from host + pane state
    pane-stale)   echo "$CANCEL_SHEET"; j fixture '{"switch":"pane-stale"}' ;;
    pane-dead)    echo "$CANCEL_SHEET"; j fixture '{"switch":"pane-dead"}' ;;
    pane-exited)  echo "$CANCEL_SHEET"; j fixture '{"switch":"pane-exited"}' ;;
    reconnecting) echo "$CANCEL_SHEET"; j fixture '{"switch":"reconnecting"}' ;;
    # bead 16 (docs/relay.html): the Relay tab over fixtures/relay-hosts.json (relay-empty: three-hosts, no relay)
    relay|relay-empty) echo "$CANCEL_SHEET"; echo "$RELAY_OPEN"; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    # a relay.toml that fails to parse: the banner on top (the previous rules stay active)
    relay-error)  echo "$CANCEL_SHEET"; echo "$RELAY_OPEN"; echo '@intent {"intent":"relay_event","event":{"type":"config_error","message":"line 4: expected `<src> -> <dst> <cap>`, got `forge => atlas topic:deploy.**`"}}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    # the bridge ×: `ctl click --el` must hit the drawn button and kill the bridge (checked in check_for)
    relay-kill)   echo "$CANCEL_SHEET"; echo "$RELAY_OPEN"; echo "SLEEP 0.6"; j find '{"query":"id:insp.relay.kill:pg"}'
                  j click '{"el":"insp.relay.kill:pg"}'; echo "SLEEP 0.6"; j find '{"query":"id:insp.relay.kill:pg"}'
                  j find '{"query":"id:insp.relay.bridge:pg"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 1.4" ;;
    # harness/agents/CONTRACTS.md §9 (a10–a12): badges, the Agents tab, a filter, an alert, a legacy daemon
    agents-badges) echo "$CANCEL_SHEET"; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6"; j find '{"query":"id:sidebar.agents:*"}' ;;
    agents-view|agents-legacy) echo "$CANCEL_SHEET"; echo "$AGENTS_OPEN"; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    # GH #28: the sidebar footer: the Agents tab (default) with the list focused and the 2nd row selected (j), then
    # the Hosts tab (a click on its tab: the drawn id runs `sidebar footer hosts`)
    agents-foot|paper-agents-foot) echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"focus panel agents"}'; echo "SLEEP 0.4"
                  j keys '{"keys":"j"}'; echo "SLEEP 0.6"; j find '{"query":"id:sidebar.foot.*"}' ;;
    agents-foot-hosts) echo "$CANCEL_SHEET"; echo "SLEEP 0.6"; j click '{"el":"sidebar.foot.tab:hosts"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6"
                  j find '{"query":"id:sidebar.host:*"}'; j find '{"query":"id:sidebar.foot.*"}' ;;
    # a 960×634 window (size_for): three narrow panes; the needs-you chip shortens instead of vanishing
    agents-narrow) echo "$CANCEL_SHEET"; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6"; j find '{"query":"id:pane.agent:*"}' ;;
    # 960 pt, Agents tab open next to Changes / design.html / PR: the active tab's title is whole (was "Ag…")
    agents-narrow-tab) echo "$CANCEL_SHEET"; echo "$AGENTS_OPEN"; echo "SLEEP 1.2"; j find '{"query":"id:insp.tab:*"}' ;;
    agents-view-needs) echo "$CANCEL_SHEET"; echo "$AGENTS_OPEN"; echo "SLEEP 0.4"; j click '{"el":"insp.agents.filter:needs"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    # a17: ctl click --el insp.agents.row:<blocked, unfocused> focuses that pane (a11's focus check)
    agents-focus) echo "$CANCEL_SHEET"; echo "$AGENTS_OPEN"; echo "SLEEP 1.2"
                  j find '{"query":"id:insp.agents.row:* state:blocked"}'; j panes '{}'; echo "SLEEP 0.3"
                  echo "EVAL agents_step click-blocked"; echo "SLEEP 0.8"; j panes '{}'; j find '{"query":"id:pane:* state:focused"}'
                  echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    agents-alert) echo "$CANCEL_SHEET"; echo "$AGENTS_OPEN"; echo "SLEEP 1.2"
                  j find '{"query":"id:insp.agents.row:* state:blocked"}'; j agents '{}'; echo "SLEEP 0.3"
                  echo "EVAL agents_step click-done"; echo "SLEEP 0.6"; j panes '{}'; j agents '{}'; echo "SLEEP 0.3"
                  echo '@intent {"intent":"app_active","active":true}'; echo "EVAL agents_step block-focused"; echo "SLEEP 0.6"
                  j agents '{}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    # f52: agent sessions: controller badges + tag chips; ctl click on the human session's Release (find before/after, checked)
    agents-sessions) echo "$CANCEL_SHEET"; echo "$AGENTS_OPEN"; echo "SLEEP 1.2"; j find '{"query":"id:insp.agents.controller:*"}'; j find '{"query":"id:insp.agents.release:*"}'; j find '{"query":"id:insp.agents.human:*"}'   # f52
                     j click "{\"el\":\"insp.agents.release:$AS_HUMAN\"}"; echo "SLEEP 0.8"; j find '{"query":"id:insp.agents.human:*"}'   # f52
                     echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;   # f52
    # f52: a human typed into the claude pane: the row and the pane header say so, with Release
    agents-takeover) echo "$CANCEL_SHEET"; echo "$AGENTS_OPEN"; echo "SLEEP 1.2"; j find '{"query":"id:insp.agents.*"}'; j find '{"query":"id:pane.agent*"}'   # f52
                     echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;   # f52
    # f52: the consent sheet for an app asking every agents grant, with its declared tools
    apps-consent-agents) echo "$CANCEL_SHEET"; echo "@intent {\"intent\":\"app_consent\",\"plan\":$AGENTS_PLAN}"; echo "SLEEP 0.8"; j find '{"query":"id:sheet.consent*"}'   # f52
                     echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;   # f52
    # f43: a fresh install asking ui.commands (allowlisted) on the Mac, with the command it registers
    apps-consent-commands) echo "$CANCEL_SHEET"; echo "@intent {\"intent\":\"app_consent\",\"plan\":$CMDS_PLAN}"; echo "SLEEP 0.8"; j find '{"query":"id:sheet.consent*"}'   # f43
                     echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;   # f43
    # scheduled jobs: a backup app's nightly job, in plain words
    apps-consent-schedule) echo "$CANCEL_SHEET"; echo "@intent {\"intent\":\"app_consent\",\"plan\":$SCHED_PLAN}"; echo "SLEEP 0.8"; j find '{"query":"id:sheet.consent*"}'
                     echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    # f43: the real apps (fixtures/apps-real.json): the Apps tab, the beads board and the fleet-health panel (+ themes)
    apps-real)        echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.8" ;;   # f43
    apps-board)       echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j click '{"el":"insp.apps.action:panel:beads-fleet"}'; echo "SLEEP 2.5"; j find '{"query":"id:apppanel:*"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;   # f43
    apps-health)      echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j click '{"el":"insp.apps.action:panel:fleet-health"}'; echo "SLEEP 2.5"; j find '{"query":"id:apppanel:*"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;   # f43
    # live app settings: the Apps tab's Settings form (fixtures/apps-settings.json), then scoped to the next machine
    apps-settings)    echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j click '{"el":"insp.apps.action:settings:agent-farm"}'; echo "SLEEP 0.8"; j find '{"query":"id:insp.apps.setting*"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    apps-settings-forge) echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j click '{"el":"insp.apps.action:settings:agent-farm"}'; echo "SLEEP 0.6"; echo '@intent {"intent":"command","text":"apps scope agent-farm forge"}'; echo "SLEEP 0.8"; j find '{"query":"id:insp.apps.setting*"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    # apps/projects: the overview (Apps tab → its panel) and a workspace's project page as a pane
    apps-projects)    echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j click '{"el":"insp.apps.action:panel:projects"}'; echo "SLEEP 2.5"; j find '{"query":"id:apppanel:*"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    apps-projects-page) echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"open app:projects/project --split right"}'; echo "SLEEP 2.5"; j find '{"query":"id:webpane:*"}'; j state '{"path":"focused_pane"}'; echo "SLEEP 0.4" ;;
    # web panes (docs/apps.md §8): beads-fleet's board as a pane right of the terminal (focused, bridge answered)
    apps-web-pane)    echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"open app:beads-fleet/board --split right"}'; echo "SLEEP 2.5"; j find '{"query":"id:webpane:*"}'; j state '{"path":"focused_pane"}'; echo "SLEEP 0.4" ;;
    # …and ⌃S h / ⌃S l (ctl keys) with the page focused: out to the terminal and back into the web pane
    apps-web-pane-keys) echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"open app:beads-fleet/board --split down"}'; echo "SLEEP 2.5"
                      j keys '{"keys":"<C-s>k"}'; echo "SLEEP 0.4"; j state '{"path":"focused_pane"}'; j keys '{"keys":"<C-s>j"}'; echo "SLEEP 0.6"; j find '{"query":"id:webpane:*"}'; j state '{"path":"focused_pane"}'; echo "SLEEP 0.4" ;;
    # f43: the Apps tab with Remove armed (core's inline confirm, `ctl click` on the drawn button)
    apps-confirm)     echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.8"; j click '{"el":"insp.apps.action:rm:fleet-health"}'; echo "SLEEP 0.5"; j find '{"query":"id:insp.apps.confirm:*"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;   # f43
    # f43 (f64 gap): JS bindings: a prompt in the palette, and Esc cancelling a running snippet
    js-prompt) echo "$CANCEL_SHEET"; echo "$JS_PROMPT"; echo "SLEEP 1"; j find '{"query":"id:palette*"}' ;;   # f43
    # hooks (docs/hooks.md): a security-key hook waiting for the touch (live output), and one that failed (Retry / Skip)
    hook-running) echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"hooks run security-key"}'; echo "SLEEP 1.2"; j find '{"query":"id:sheet.hook*"}' ;;
    hook-failed)  echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"hooks run security-key-fail"}'; echo "SLEEP 1.2"; j find '{"query":"id:sheet.hook*"}' ;;
    pair-phone)   echo "$CANCEL_SHEET"; echo '@intent {"intent":"command","text":"pair-phone"}'; echo "SLEEP 1.2"; j find '{"query":"id:sheet.pair*"}' ;;
    # fu-ui: Remove confirmed: the 6 s undo toast (shot inside the window)
    apps-undo)        echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.8"; j click '{"el":"insp.apps.action:rm:fleet-health"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.8"; j find '{"query":"id:insp.apps.confirm:*"}'; j click '{"el":"insp.apps.confirm:rm:fleet-health"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.8"; j find '{"query":"id:toast*"}' ;;   # fu-ui
    # fu-ui: a spinning snippet stopped by the 2 s budget: the toast in plain words
    js-error) echo "$CANCEL_SHEET"; echo "$JS_SPIN"; echo "SLEEP 3"; j find '{"query":"id:toast:*"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.4" ;;   # fu-ui
    js-cancel) echo "$CANCEL_SHEET"; echo "$JS_LONG"; echo "SLEEP 0.8"; j keys '{"keys":"<esc>"}'; echo "SLEEP 0.4"; j find '{"query":"id:toast:*"}' ;;   # f43
    # harness/agents/CONTRACTS.md §9 (p04/p08): upload progress toast mid-upload (wait:false), and an old daemon
    # without the `files` cap (error toast naming `mmux host test`)
    paste-progress)   echo "$CANCEL_SHEET"; j paste-image "{\"file\":\"$PASTE_IMG\",\"wait\":false}"; echo "SLEEP 1.2" ;;
    paste-old-daemon) echo "$CANCEL_SHEET"; j paste-image "{\"file\":\"$PASTE_IMG\"}"; echo "SLEEP 0.6" ;;
    # harness/apps/CONTRACTS.md §12.4 (f35–f37 own the PNGs): the Apps tab, an instance's logs, the failed
    # fleet-health row, the beads-fleet board panel over the bridge, the consent sheet, the status item, an old daemon
    apps-view|apps-old-daemon) echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    apps-view-logs)   echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j click '{"el":"insp.apps.action:logs:beads-fleet/server@atlas"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    apps-view-failed) echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j find '{"query":"id:insp.apps.instance:fleet-health/probe@forge state:failed"}'
                      # f35: ctl click on an instance's drawn Restart -> core's AppAction (fixture toast, checked in check_for; gone before the shot)
                      j click '{"el":"insp.apps.action:restart:beads-fleet/worker@forge"}'; echo "SLEEP 0.5"; j find '{"query":"id:toast:*"}'; echo "SLEEP 4.2"   # f35
                      echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;
    apps-panel)       echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j click '{"el":"insp.apps.action:panel:beads-fleet"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 2" ;;
    # f36: the board panel open (its bridge answered), then `inspector close` on its tab: the app keeps answering ctl
    apps-panel-close) echo "$CANCEL_SHEET"; echo "$APPS_OPEN"; echo "SLEEP 0.6"; j click '{"el":"insp.apps.action:panel:beads-fleet"}'; echo "SLEEP 3"   # f36
                      j find '{"query":"id:apppanel:*"}'; echo '@intent {"intent":"command","text":"inspector close"}'; echo "SLEEP 0.8"   # f36
                      j find '{"query":"id:insp.tab:*"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6" ;;   # f36
    # the fixture's fleet-health ConsentPlan (fixtures/apps.json `consent`), as the control plane sends it
    # f37: untick forge's new pane.spawn + Approve -> the answer withholds it; untick everything -> Approve is disabled
    # (its click does nothing); Esc -> cancel; then the sheet again (pane.spawn unticked) for the shot. Checked in check_for.
    apps-consent)     echo "$CANCEL_SHEET"; U="$(apps_consent_update)"; echo "@intent {\"intent\":\"app_consent\",\"plan\":$U}"; echo "SLEEP 0.6"; j find '{"query":"id:sheet.consent*"}'   # f37
                      j click '{"el":"sheet.consent.grant:forge:pane.spawn"}'; j click '{"el":"sheet.consent.approve"}'; echo "SLEEP 0.8"   # f37
                      echo "@intent {\"intent\":\"app_consent\",\"plan\":$U}"; echo "SLEEP 0.6"   # f37
                      for g in atlas:agents.read forge:agents.read forge:pane.spawn mbp:agents.read; do j click "{\"el\":\"sheet.consent.grant:$g\"}"; done   # f37; f43: secrets:PROBE_TOKEN starts unticked
                      echo "SLEEP 1.0"; j keys '{"keys":"<esc>"}'; echo "SLEEP 4.6"   # f37: the answer's toast expires before the shot; f43: keys count 1 s after the sheet appears
                      echo "@intent {\"intent\":\"app_consent\",\"plan\":$U}"; echo "SLEEP 0.6"; j click '{"el":"sheet.consent.grant:forge:pane.spawn"}'; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6"; j find '{"query":"id:sheet.consent.grant*"}' ;;   # f37; f43: frames as shot (highlight probe)
    # f37: both app status items, a [ui] badges chip on atlas's pane, a [ui] notifications signal (one MMUX_ALERTS=log line);
    # a click on beads-fleet's item opens its first panel (closed again before the shot)
    apps-status-item) echo "$CANCEL_SHEET"; echo '@intent {"intent":"user_input"}'; echo "SLEEP 0.6"; j find '{"query":"id:status.app:*"}'
                      j panes '{}'; echo "SLEEP 0.3"; echo "EVAL apps_badge_step"; echo "SLEEP 0.4"; j find '{"query":"id:pane.appbadge:*"}'   # f37
                      echo '@intent {"intent":"app_signal","node":"atlas","app":"beads-fleet","topic":"beads.done","data":{"title":"mr-4kq done","body":"Fix flaky relay test · worker@forge"}}'; echo "SLEEP 0.6"   # f37
                      j click '{"el":"status.app:beads-fleet"}'; echo "SLEEP 1"; j find '{"query":"id:insp.tab:*"}'; j find '{"query":"id:toast:*"}'   # f37
                      echo '@intent {"intent":"user_input"}'; echo "SLEEP 2" ;;   # f37: the shot shows the board panel the click opened
    # theme coverage (§12 all four themes): <theme>-<state> = that state under paper / dracula
    paper-*|dracula-*|nightfall-*) steps_for "${1#*-}" ;;
    # h14 herdr layouts (HerdrCanvasView): Pixel HQ, and mmux's own panels as native blocks (layouts/mmux.json)
    herdr-pixel-hq) echo "$CANCEL_SHEET"; herdr_layout pixel-hq ;;
    # mod-audit: first start of a home from before mod review: Pixel HQ grandfathered, one info toast
    herdr-review-notice) echo "$CANCEL_SHEET"; herdr_layout pixel-hq ;;
    herdr-main)     echo "$CANCEL_SHEET"; herdr_layout mmux ;;
    # click the second space row in company-spaces → mmux focuses that session (ctl state before/after in the log)
    herdr-click-space)
      echo "$CANCEL_SHEET"; herdr_layout pixel-hq
      echo "panes"
      j click "{\"x\":${HERDR_SPACE2_X:-135},\"y\":${HERDR_SPACE2_Y:-200}}"; echo "SLEEP 1.5"
      echo "panes" ;;
    # keys typed with no herdr input focused reach the focused terminal pane (fake shell echoes them)
    herdr-type)
      echo "$CANCEL_SHEET"; herdr_layout pixel-hq
      j keys '{"keys":"echo herdr-typed-ok<CR>"}'; echo "SLEEP 1"
      echo "read-pane focused" ;;
    # a focused herdr input (company-agents "Find staff") takes the keys; the terminal does not see them
    herdr-type-input)
      echo "$CANCEL_SHEET"; herdr_layout pixel-hq
      j click '{"x":80,"y":497}'; echo "SLEEP 1"
      j keys '{"keys":"zq-herdr-input"}'; echo "SLEEP 1"
      echo "read-pane focused" ;;
    # h16: Pixel HQ with two agents at work (fixtures/herdr-office.json: OSC 7501 reports + hc labels on two panes)
    herdr-office) echo "$CANCEL_SHEET"; herdr_layout pixel-hq ;;
    # ctl find/click on panes in a herdr layout: the frames are the slots herdr drew (not mmux's hidden layout)
    herdr-pane-frames) echo "$CANCEL_SHEET"; herdr_layout pixel-hq; j find '{"query":"id:pane:*"}' ;;
    # skins: Pixel HQ showing, turned off from the palette → mmux's own UI; the palette then offers
    # `herdr enable pixel-hq` (no `herdr layout pixel-hq` row) next to the mmux skin's rows
    herdr-skins)
      echo "$CANCEL_SHEET"; herdr_layout pixel-hq
      echo '@intent {"intent":"command","text":"herdr disable pixel-hq"}'; echo "SLEEP 2"
      j keys '{"keys":"<D-k>"}'; j type '{"text":"herdr "}' ;;
    # gallery layouts (ex_home / HERDR_EX_HOME): herdr-ex-<layout>
    herdr-ex-*) echo "$CANCEL_SHEET"; herdr_layout "${1#herdr-ex-}"; echo "SLEEP 2" ;;
    # h16: a terminal has the keyboard; ctrl-shift-m (keys.json, written by the MusicBox mod) opens the MusicBox,
    # plain keys still reach the terminal
    herdr-keys)
      echo "$CANCEL_SHEET"; herdr_layout pixel-hq
      j keys '{"keys":"echo keys-ok<CR>"}'; echo "SLEEP 1"
      j keys '{"keys":"<C-S-m>"}'; echo "SLEEP 1.5"
      echo "read-pane focused" ;;
    # h16: a mouse drag over a herdr pane selects text in that terminal (core selection, drawn by the pane)
    herdr-select)
      echo "$CANCEL_SHEET"; herdr_layout pixel-hq
      j drag '{"x":330,"y":225,"to_x":600,"to_y":290}'; echo "SLEEP 0.8" ;;
    # h16: ctl scroll in herdr mode reaches herdr (the spaces list scrolls), not mmux's hidden sidebar
    herdr-scroll)
      echo "$CANCEL_SHEET"; herdr_layout pixel-hq
      j scroll '{"x":135,"y":230,"dx":0,"dy":-160}'; echo "SLEEP 1" ;;
  esac
}

# Extra assertions for herdr states (on top of the golden image). $1 = name, $2 = log.
herdr_assert() {
  case "$1" in
    herdr-*)
      if grep -q 'herdr:.*error' "$2"; then echo "    herdr diagnostics (errors):"; grep 'herdr:.*error' "$2" | head -5 | sed 's/^/      /'; fi ;;
  esac
  case "$1" in
    herdr-click-space)
      # the focused pane's session from the two `panes` replies (before / after the click)
      local ss; ss="$(perl -ne 'next unless /^\[\{"attached"/; for (split /\},\{/) { print "$1\n" if /"focused":true/ && /"session":"([^"]*)"/ }' "$2" | tr ' ' '_' | tr '\n' ' ')"
      set -- "$1" "$2" $ss
      [[ $# -ge 4 && "$3" != "$4" ]] || { echo "FAIL $1: focused session did not change (sessions: ${ss:-none})"; return 1; }
      echo "    herdr-click-space: focused session $3 -> $4" ;;
    herdr-type)
      # the prompt line and the shell's echo: twice in the focused pane's text
      local n; n="$(grep 'read-pane\|"cursor"' "$2" | grep -o 'herdr-typed-ok' | wc -l | tr -d ' ')"
      [[ "$n" -ge 2 ]] || { echo "FAIL $1: typed text not echoed by the focused pane (seen $n×)"; return 1; } ;;
    herdr-keys)
      local n; n="$(grep 'read-pane\|"cursor"' "$2" | grep -o 'keys-ok' | wc -l | tr -d ' ')"
      [[ "$n" -ge 2 ]] || { echo "FAIL $1: plain keys did not reach the terminal (seen $n×)"; return 1; }
      grep 'herdr-dbg: input {"t":"key"' "$2" | grep '"key":"m"' | grep -q '"ctrl":true' \
        || { echo "FAIL $1: ctrl-shift-m was not sent to herdr"; grep 'herdr-dbg: input' "$2" | head -5; return 1; }
      ! grep 'herdr-dbg: input {"t":"key"' "$2" | grep -q '"key":"e"' || { echo "FAIL $1: a plain key went to herdr"; return 1; } ;;
    herdr-scroll)
      grep -q 'herdr-dbg: input {"t":"scroll"' "$2" || { echo "FAIL $1: the scroll did not reach herdr"; return 1; } ;;
    herdr-select)
      grep -q 'herdr-dbg: hosted' "$2" || { echo "FAIL $1: no hosted panes reported to core"; return 1; } ;;
    herdr-pane-frames)
      # every hosted terminal area (herdr-dbg: hosted [<host>/<pane>@(x, y, w, h)]) lies inside the frame ctl find
      # reports for that pane; panes the layout doesn't show have no area
      perl -MJSON::PP -e '
        my ($log) = @ARGV; my ($hosted, $find);
        open my $f, "<", $log or die "no log\n";
        while (<$f>) { $hosted = $_ if /herdr-dbg: hosted \[/; $find = $_ if /^\{.*"result":\[\{"id":"pane:/ }
        $hosted && $find or die "no hosted line or no find reply\n";
        my %fr = map { (($_->{id} =~ m{/([^/]+)$})[0] => $_->{rect}) } @{ decode_json($find)->{result} };
        my $n = 0;
        while ($hosted =~ m{[^"\[ ,]+/([0-9A-Z]+)@\(([-0-9.]+), ([-0-9.]+), ([-0-9.]+), ([-0-9.]+)\)}g) {
          my ($p, $x, $y, $w, $h) = ($1, $2, $3, $4, $5); $n++;
          my $r = $fr{$p} or die "pane $p: no frame in ctl find\n";
          ($r->{x} <= $x + 0.5 && $r->{y} <= $y + 0.5 && $r->{x} + $r->{w} >= $x + $w - 0.5 && $r->{y} + $r->{h} >= $y + $h - 0.5)
            or die "pane $p: ctl find frame ($r->{x},$r->{y} $r->{w}x$r->{h}) is not where herdr drew it ($x,$y ${w}x$h)\n";
        }
        $n >= 2 or die "want >= 2 hosted panes, got $n\n";
      ' "$2" || { echo "FAIL $1"; return 1; } ;;
    herdr-skins)
      # the palette's disable wrote the store the CLI reads, and the pick fell back to mmux's own UI
      grep -q '"pixel-hq"' "$hh/.state/skins.json" 2>/dev/null || { echo "FAIL $1: pixel-hq is not off in .state/skins.json"; return 1; }
      grep -q '"layout": "off"' "$hh/picks.json" 2>/dev/null || { echo "FAIL $1: picks.json layout is not off"; return 1; } ;;
    herdr-type-input)
      grep -q '"cursor"' "$2" || { echo "FAIL $1: no read-pane reply"; return 1; }
      ! grep '"cursor"' "$2" | grep -q 'zq-herdr-input' || { echo "FAIL $1: keys for the herdr input reached the terminal"; grep 'herdr' "$2" | grep -v '^{' | head -30; return 1; } ;;
  esac
  return 0
}

run_one() {
  local name="$1" cfg="$WORK/cfg-$1"; mkdir -p "$cfg"
  case "$name" in
    theme-*) printf '[theme]\nname = "%s"\n' "${name#theme-}" > "$cfg/config.toml" ;;
    paper-*|dracula-*|nightfall-*) printf '[theme]\nname = "%s"\n' "${name%%-*}" > "$cfg/config.toml" ;;
    agents-alert) printf '[agents.alerts]\ndock_badge = "needs+done"\n' > "$cfg/config.toml" ;;   # a done row's click drops it
    hook-*) cat > "$cfg/config.toml" <<'TOML'
[[hook]]
name = "security-key"
on = "resume"
title = "Touch your security key"
message = "Tap the key when it blinks"
run = "printf 'Confirm user presence for key ED25519-SK SHA256:Qm3x0VrB4bzBw0kq\\n'; sleep 30"
timeout = "90s"

[[hook]]
name = "security-key-fail"
on = "resume"
title = "Touch your security key"
message = "Tap the key when it blinks"
run = "exec 2>&1; printf 'Confirm user presence for key ED25519-SK SHA256:Qm3x0VrB4bzBw0kq\\n'; echo 'sign_and_send_pubkey: signing failed for ED25519-SK: device not found' >&2; exit 1"
TOML
      ;;   # hooks: fake commands only (no real key, agent or ~/.ssh)
  esac
  local png="$OUT/$name.png"; rm -f "$png" "$WORK/$name.alerts"   # fresh MMUX_ALERT_LOG per run
  local hh="$cfg/herdr" hclock="" fix="$(fix_for "$name")" hdbg="${MMUX_DEBUG_HERDR:-}"
  if [[ "$name" == herdr-ex-* ]]; then hh="$WORK/herdr-$name"; cp -R "${HERDR_EX_HOME:-$(ex_home)}" "$hh"; hclock="$HERDR_CLOCK"; fix="$(ex_fixture)"
  elif [[ "$name" == herdr-* ]]; then hh="$WORK/herdr-$name"; cp -R "$HERDR_HOME_FIX" "$hh"; hclock="$HERDR_CLOCK"; fi
  # mod-audit: the fixture homes stand for setups that already went through mod review's one-time grandfathering
  # (quiet: grandfathered at start, no notice); herdr-review-notice starts from a home that never did
  if [[ "$name" == herdr-* && "$name" != herdr-review-notice && ! -f "$hh/.state/approvals.json" ]]; then
    mkdir -p "$hh/.state" && echo '{"version": 1, "quiet": true}' > "$hh/.state/approvals.json"
  fi
  [[ "$name" == herdr-office ]] && fix="$ROOT/crates/mmux-ffi/fixtures/herdr-office.json"
  [[ "$name" == herdr-keys || "$name" == herdr-scroll || "$name" == herdr-select || "$name" == herdr-pane-frames ]] && hdbg=1
  local size=(); [[ "$name" == agents-narrow* ]] && size=(--size 960x634)
  {
    sleep 1.5
    steps_for "$name" | while IFS= read -r l; do
      if [[ "$l" == SLEEP* ]]; then sleep "${l#SLEEP }"
      elif [[ "$l" == EVAL\ * ]]; then eval "${l#EVAL }"; sleep 0.4   # a step built from the replies so far
      elif [[ "$l" == @vm\ * ]]; then echo "$l"; sleep 0.3
      elif [[ "$l" == FAST\ * ]]; then echo "${l#FAST }"; sleep 0.1
      else echo "$l"; sleep 0.4; fi
    done
    j shot "{\"out\":\"$png\",\"scale\":2}"
    sleep 1.5
    echo quit
  } | env $(paste_env "$name") MMUX_HERDR_OFFLINE=1 MMUX_ALERTS=log MMUX_ALERT_LOG="$WORK/$name.alerts" MMUX_DEBUG_HERDR="$hdbg" MMUX_HERDR_HOME="$hh" MMUX_HERDR_CLOCK_MS="$hclock" MMUX_CONFIG="$cfg/config.toml" "$APPBIN" --offscreen ${size[@]+"${size[@]}"} --fixture "$fix" --drive --config "$cfg" --data "$WORK/data-$name" \
      > "$WORK/$name.log" 2>&1
  [[ -n "${UI_LOG_DIR:-}" ]] && cp "$WORK/$name.log" "$UI_LOG_DIR/$name.log"   # fu-ui: keep the drive log to debug a state
  if [[ ! -f "$png" ]]; then echo "FAIL $name: no shot"; sed 's/^/    /' "$WORK/$name.log" | tail -5; return 1; fi
  herdr_assert "$name" "$WORK/$name.log" || { sed 's/^/    /' "$WORK/$name.log" | tail -8; return 1; }
  if grep -q '"ok":false' "$WORK/$name.log"; then echo "WARN $name: a ctl step failed:"; grep '"ok":false' "$WORK/$name.log" | sed 's/^/    /'; fi
  local why; if ! why="$(check_for "$name" "$WORK/$name.log")"; then echo "FAIL $name: $why"; return 1; fi
  if [[ "${APPROVE:-0}" == 1 ]]; then cp "$png" "$APPROVED/$name.png"; echo "APPROVED $name"; return 0; fi
  if [[ ! -f "$APPROVED/$name.png" ]]; then echo "NEW  $name (no approved image; review $png, then APPROVE=1)"; return 1; fi
  local r; r="$("$APPBIN" --compare "$png" "$APPROVED/$name.png")"; local rc=$?
  echo "$([[ $rc == 0 ]] && echo PASS || echo FAIL) $name: $r"
  return $rc
}

ALL="default palette picker resize prefix whichkey focus connect agent theme-graphite theme-dracula theme-nightfall theme-paper"
WAVE7="diff-split diff-cursor plugin-tree plugin-table plugin-form plugin-md plugin-invalid page terminal selection"
A6="pane-stale pane-dead pane-exited reconnecting"
HERDR="herdr-pixel-hq herdr-review-notice herdr-main herdr-click-space herdr-type herdr-type-input herdr-office herdr-keys herdr-select herdr-scroll herdr-pane-frames herdr-skins"
HERDR_EX="herdr-ex-board herdr-ex-call herdr-ex-chat herdr-ex-code herdr-ex-mission herdr-ex-pasture herdr-ex-threads herdr-ex-pixel-hq"
THEMED="paper-palette paper-picker paper-whichkey paper-connect paper-diff-cursor paper-diff-split paper-plugin-form paper-plugin-invalid paper-pane-dead paper-reconnecting paper-page dracula-palette dracula-diff-split dracula-plugin-form dracula-pane-dead nightfall-whichkey nightfall-diff-split"
RELAY="relay paper-relay dracula-relay nightfall-relay relay-empty relay-error paper-relay-error relay-kill"
# harness/agents/CONTRACTS.md §9: fail until a09–a12 land (fixtures/agents.json, badges, tab, alerts)
AGENTS="agents-badges agents-narrow agents-narrow-tab agents-view agents-view-needs agents-alert agents-focus agents-legacy paper-agents-view dracula-agents-badges agents-sessions paper-agents-sessions agents-takeover"   # f52: + sessions, takeover
AGENTS="$AGENTS agents-foot paper-agents-foot agents-foot-hosts"   # GH #28: the sidebar footer (Agents, Hosts)
# harness/apps/CONTRACTS.md §12.4: fail until f35–f37 land (Apps tab, web panel, consent, contributions)
APPS="apps-view apps-view-logs apps-view-failed apps-panel apps-panel-close apps-consent apps-status-item apps-old-daemon paper-apps-view dracula-apps-panel apps-consent-agents"   # f52: + apps-consent-agents
APPS="$APPS apps-consent-commands apps-real apps-confirm apps-board paper-apps-board dracula-apps-board nightfall-apps-board apps-health paper-apps-health dracula-apps-health nightfall-apps-health js-prompt js-cancel"   # f43: apps-real* = fixtures/apps-real.json
APPS="$APPS apps-undo paper-apps-undo js-error"   # fu-ui
APPS="$APPS apps-consent-schedule"   # scheduled jobs
APPS="$APPS apps-web-pane apps-web-pane-keys paper-apps-web-pane"   # web panes (docs/apps.md §8)
APPS="$APPS apps-projects dracula-apps-projects apps-projects-page paper-apps-projects-page"   # apps/projects
APPS="$APPS apps-settings paper-apps-settings apps-settings-forge"   # live app settings
# harness/agents/CONTRACTS.md §9: fail until p04 (fake daemon file.put + knobs) and p08 (approved PNGs) land
PASTE="paste-progress paste-old-daemon"
# hooks (docs/hooks.md): the hook sheet running and failed
HOOKS="hook-running hook-failed"
# docs/mobile.md: the "Pair a phone…" sheet
PAIR="pair-phone"
[[ -n "${WAVE7_ONLY:-}" ]] && ALL="$WAVE7" || ALL="$ALL $WAVE7 $A6 $THEMED $RELAY $AGENTS $PASTE $APPS $HERDR $HERDR_EX $HOOKS $PAIR"
fail=0; n=0
for s in ${ONLY:-$ALL}; do n=$((n+1)); run_one "$s" || fail=$((fail+1)); done
echo "ui-test: $((n-fail))/$n passed"
exit $(( fail > 0 ))
