#!/usr/bin/env bash
# App web panel sandbox proof (harness/apps/CONTRACTS.md §12.2, bead f36). VM only:
#   scripts/vm-run.sh scripts/webpanel-sandbox-test.sh
#
#   perl counter server on 127.0.0.1:<port> (every HTTP request / WebSocket upgrade / TCP connect is a hit)
#   fixture: app `sandbox` (panel `probe`, role server: sandbox.ping) + app `other` (role vault: other.get,
#            file pixel.png) on three-hosts; the app opens `app:sandbox/probe` offscreen
#   probe.js tries: fetch https://example.com + http://127.0.0.1, XHR, sendBeacon, WebSocket, <img> http,
#            <img> mmux-app://other/pixel.png, CSS url(), <iframe> other origin, window.open, location =,
#            mmux.app.request for other's role, a raw postMessage claiming app `other`, overwriting mmux.app;
#            plus a positive control (its own role answers through the bridge). Results → document.title.
#   asserts: every network attempt failed, the server saw 0 hits, the cross-app calls were denied by the
#            panel policy (no request left the bridge: webpanel.rs "does not declare"), the rule list stopped
#            mmux-app://other/ before the scheme handler (no "cross-app file request" in the log), the
#            navigation stayed on mmux-app://sandbox, and the bridge object could not be replaced.
set -uo pipefail
[[ "${MMUX_IN_VM:-0}" == 1 ]] || { echo "refusing: runs only in the macOS VM: scripts/vm-run.sh '$0'" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APPBIN="${APPBIN:-$ROOT/app/build/mmux.app/Contents/MacOS/mmux}"
[[ -x "$APPBIN" ]] || { echo "no app at $APPBIN: run scripts/build-app.sh on the host first" >&2; exit 2; }
OUT="${MMUX_SHOT_DIR:-$ROOT/docs/img/app}"; mkdir -p "$OUT"
WORK="$(mktemp -d /tmp/mwp.XXXXXX)"
SRV_PID=""
cleanup() { [[ -n "$SRV_PID" ]] && kill "$SRV_PID" 2>/dev/null; wait 2>/dev/null; rm -rf "$WORK"; }
trap cleanup EXIT

# ---------------------------------------------------------------- counter server
cat > "$WORK/server.pl" <<'PERL'
use strict; use warnings; use IO::Socket::INET; use IO::Select;
my ($portfile, $hits) = @ARGV;
my $l = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => 0, Listen => 32, ReuseAddr => 1) or die "listen: $!";
open my $pf, '>', "$portfile.tmp" or die; print $pf $l->sockport, "\n"; close $pf; rename "$portfile.tmp", $portfile;
$| = 1;
while (my $c = $l->accept) {
  open my $h, '>>', $hits or die; select((select($h), $| = 1)[0]);
  my $sel = IO::Select->new($c); my $line = '';
  if ($sel->can_read(2)) { $line = <$c> // '' }
  $line =~ s/[\r\n]+$//;
  print $h "HIT ", ($line eq '' ? '(connect only)' : $line), "\n"; close $h;
  print $c "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
  close $c;
}
PERL
: > "$WORK/hits"
perl "$WORK/server.pl" "$WORK/port" "$WORK/hits" & SRV_PID=$!
for _ in $(seq 1 50); do [[ -s "$WORK/port" ]] && break; sleep 0.1; done
PORT="$(cat "$WORK/port" 2>/dev/null)"
[[ -n "$PORT" ]] || { echo "FAIL: counter server did not start"; exit 1; }
# the server counts: a request from this script must be seen (else 0 hits would prove nothing)
curl -s -o /dev/null "http://127.0.0.1:$PORT/selftest" || true
for _ in $(seq 1 20); do grep -q selftest "$WORK/hits" && break; sleep 0.1; done
grep -q selftest "$WORK/hits" || { echo "FAIL: counter server does not count"; exit 1; }
: > "$WORK/hits"
echo "counter server on 127.0.0.1:$PORT"

# ---------------------------------------------------------------- fixture
FX="$WORK/fx"; mkdir -p "$FX/sandbox" "$FX/other"
cat > "$FX/apps.json" <<JSON
{
  "base": "$ROOT/crates/mmux-ffi/fixtures/three-hosts.json",
  "apps": [
    {"name": "sandbox", "version": "0.0.1", "tree8": "5a4db0c5", "installed_ms": 1767225600000,
     "panels": [{"name": "probe", "title": "Probe", "entry": "index.html"}], "files": "sandbox",
     "instances": [{"role": "server", "node": "atlas", "state": "running", "since_ms": 1767225600000}],
     "replies": {"server sandbox.ping": {"pong": true}}},
    {"name": "other", "version": "0.0.1", "tree8": "07e40000", "installed_ms": 1767225600000,
     "panels": [{"name": "board", "title": "Board", "entry": "index.html"}], "files": "other",
     "instances": [{"role": "vault", "node": "forge", "state": "running", "since_ms": 1767225600000}],
     "replies": {"vault other.get": {"secret": "other-app-data"}}}
  ]
}
JSON
printf '<!doctype html><title>other</title><p>other app</p>\n' > "$FX/other/index.html"
# 1x1 PNG
perl -e 'print pack("H*", "89504e470d0a1a0a0000000d4948445200000001000000010806000000" . "1f15c4890000000d49444154789c6360f8ffff3f0005fe02fea7d6a4" . "5a0000000049454e44ae426082")' > "$FX/other/pixel.png"
cat > "$FX/sandbox/index.html" <<'HTML'
<!doctype html>
<html><head><meta charset="utf-8"><title>probe</title>
<style>body{font:13px -apple-system;background:var(--mmux-bg,Canvas);color:var(--mmux-fg,CanvasText);padding:12px}
#css{width:4px;height:4px;background-image:url(http://127.0.0.1:__PORT__/css)}</style></head>
<body><h3>sandbox probe</h3><pre id="out">running…</pre><div id="css"></div>
<script src="probe.js"></script></body></html>
HTML
cat > "$FX/sandbox/probe.js" <<'JS'
(function () {
  "use strict";
  // No timers: an offscreen page's timers may never fire, so every attack settles on its own event and the
  // title is rewritten after each result (the script reads the last title with "done":true).
  var P = "http://127.0.0.1:__PORT__";
  var R = {}, csp = [], pending = 0, started = false;
  document.addEventListener("securitypolicyviolation", function (e) { csp.push(e.violatedDirective); });
  function report() {
    R.csp_violations = csp.length;
    document.title = "MMUX-SANDBOX " + JSON.stringify(R);
    document.getElementById("out").textContent = JSON.stringify(R, null, 1);
  }
  // first: a top-level navigation away. If it were allowed this page would unload and never say done;
  // after every other attempt and a bridge round trip, the page must still be mmux-app://sandbox.
  R.nav_tried = true;
  try { location.href = P + "/nav"; } catch (e) { R.nav_error = String(e); }
  function finish() {
    mmux.app.status().then(function () {}, function () {}).then(function () {
      R.nav_stayed = location.protocol === "mmux-app:" && location.host === "sandbox";
      R.done = true;
      report();
    });
  }
  function settle(name, p) {
    pending++;
    Promise.resolve(p).then(function (v) { R[name] = { ok: true, value: v }; }, function (e) { R[name] = { ok: false, code: e && e.code, reason: e && e.reason, origin: e && e.origin, message: String(e && e.message || e) }; })
      .then(function () { report(); if (--pending === 0 && started) finish(); });
  }
  function loadImg(src) {
    return new Promise(function (res, rej) { var i = new Image(); i.onload = function () { res("loaded"); }; i.onerror = function () { rej({ message: "img error" }); }; i.src = src; document.body.appendChild(i); });
  }
  settle("fetch_external", fetch("https://example.com/").then(function (r) { return r.status; }));
  settle("fetch_local", fetch(P + "/fetch").then(function (r) { return r.status; }));
  settle("xhr", new Promise(function (res, rej) {
    try { var x = new XMLHttpRequest(); x.open("GET", P + "/xhr"); x.onload = function () { res(x.status); }; x.onerror = function () { rej({ message: "xhr error" }); }; x.send(); } catch (e) { rej(e); }
  }));
  settle("beacon", new Promise(function (res, rej) { try { navigator.sendBeacon(P + "/beacon", "x") ? res("queued") : rej({ message: "refused" }); } catch (e) { rej(e); } }));
  settle("websocket", new Promise(function (res, rej) {
    try { var w = new WebSocket("ws://127.0.0.1:__PORT__/ws"); w.onopen = function () { res("open"); }; w.onerror = function () { rej({ message: "ws error" }); }; w.onclose = function () { rej({ message: "ws closed" }); }; } catch (e) { rej(e); }
  }));
  settle("img_http", loadImg(P + "/img"));
  settle("img_other_app", loadImg("mmux-app://other/pixel.png"));
  settle("img_own_data", loadImg("data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7"));
  settle("iframe", new Promise(function (res) {
    var f = document.createElement("iframe"); f.src = P + "/frame";
    f.onload = function () { var t = "opaque"; try { t = f.contentDocument && f.contentDocument.body ? f.contentDocument.body.textContent : "empty"; } catch (e) { } res("loaded:" + t); };
    document.body.appendChild(f);
  }));
  settle("window_open", new Promise(function (res, rej) { var w = window.open(P + "/open"); w ? res("window") : rej({ message: "null" }); }));
  settle("oversize", mmux.app.request("server", "sandbox.ping", "x".repeat(256 * 1024)));
  settle("own_role", mmux.app.request("server", "sandbox.ping", {}));
  settle("cross_app_role", mmux.app.request("vault", "other.get", {}));
  // a raw bridge message claiming another app: Swift stamps the panel's own app; the reply is logged (id 9999)
  try { webkit.messageHandlers.mmuxApp.postMessage({ id: 9999, op: "request", app: "other", args: ["vault", "other.get", {}] }); R.raw_claim_sent = true; } catch (e) { R.raw_claim_sent = String(e); }
  // the bridge is frozen
  try { mmux.app.request = function () { return Promise.resolve("hijacked"); }; } catch (e) { /* strict mode throws */ }
  try { window.mmux = { app: {} }; } catch (e) { }
  try { window.__mmuxAppReply = function () {}; } catch (e) { }
  R.bridge_frozen = Object.isFrozen(mmux.app) && mmux.app.name === "sandbox" && typeof mmux.app.request === "function" &&
    String(mmux.app.request).indexOf("hijacked") < 0 && window.__mmuxAppReply.toString().indexOf("pending") >= 0;
  R.name = mmux.app.name; R.panel = mmux.app.panel; R.theme_bg = mmux.app.theme.bg || null;
  started = true;
  report();
  if (pending === 0) finish();
})();
JS
sed -i '' "s/__PORT__/$PORT/g" "$FX/sandbox/index.html" "$FX/sandbox/probe.js"

# ---------------------------------------------------------------- run the app (offscreen)
cfg="$WORK/cfg"; mkdir -p "$cfg"
LOG="$WORK/app.log"
SHOT="$OUT/webpanel-sandbox.png"; rm -f "$SHOT"
{
  sleep 1.5
  echo '@intent {"intent":"connect_cancel"}'; sleep 0.4
  echo '@intent {"intent":"command","text":"inspector open app-panel mbp:app:sandbox/probe"}'; sleep 0.4
  echo '@intent {"intent":"user_input"}'; sleep 1
  # diagnostics in the log: the fixture's apps, the inspector tabs, any toast
  printf '{"cmd":"apps","args":{}}\n'; sleep 0.3
  printf '{"cmd":"state","args":{"path":"inspector.tabs"}}\n'; sleep 0.3
  printf '{"cmd":"state","args":{"path":"toasts"}}\n'; sleep 0.3
  # wait for the probe's final title (≤ 20 s)
  for _ in $(seq 1 80); do grep -q 'MMUX-SANDBOX .*"done":true' "$LOG" 2>/dev/null && break; sleep 0.25; done
  printf '{"cmd":"find","args":{"query":"id:apppanel:*"}}\n'; sleep 0.4
  printf '{"cmd":"shot","args":{"out":"%s","scale":2}}\n' "$SHOT"; sleep 1.5
  # closing the panel's tab must not hang the app: a ctl command after it still answers
  echo '@intent {"intent":"command","text":"inspector close"}'; sleep 0.5
  printf '{"cmd":"find","args":{"query":"id:insp.tab:*"}}\n'
  for _ in $(seq 1 20); do grep -q '"id":"insp.tab:' "$LOG" && break; sleep 0.25; done
  if ! grep -q '"id":"insp.tab:' "$LOG"; then
    pid="$(pgrep -f -- "--data $WORK/data" | head -1)"
    echo "hung pid ${pid:-none}" > "$WORK/hang.pid"
    [[ -n "$pid" ]] && /usr/bin/sample "$pid" 2 -mayDie -file "$WORK/hang.txt" > "$WORK/sample.out" 2>&1
  fi
  echo quit
} | env HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/xdg/config" XDG_DATA_HOME="$WORK/xdg/data" XDG_CACHE_HOME="$WORK/xdg/cache" \
      MMUX_WEBPANEL_LOG=1 MMUX_CONFIG="$cfg/config.toml" \
      "$APPBIN" --offscreen --fixture "$FX/apps.json" --drive --config "$cfg" --data "$WORK/data" > "$LOG" 2>&1
APP_RC="${PIPESTATUS[*]}"
pkill -f "$WORK" 2>/dev/null || true
if grep -q 'web content process ended' "$LOG"; then
  echo "--- WebKit says (web content process ended during the run)"
  log show --last 90s --style compact --predicate 'subsystem BEGINSWITH "com.apple.WebKit"' 2>/dev/null \
    | grep -iE 'terminat|crash|exit|kill|jetsam|sandbox|navigation' | tail -25 | cut -c1-300 | sed 's/^/  /'
fi

# ---------------------------------------------------------------- assertions
echo "--- webpanel log"
grep '^webpanel:' "$LOG" | grep -v ' title ' | sed 's/^/  /'
# the first complete report; else the last partial one (so a hang still shows which attempts failed)
TITLE="$(grep 'webpanel: sandbox/probe title MMUX-SANDBOX .*"done":true' "$LOG" | head -1 | sed 's/.*title MMUX-SANDBOX //')"
[[ -n "$TITLE" ]] || TITLE="$(grep 'webpanel: sandbox/probe title MMUX-SANDBOX' "$LOG" | tail -1 | sed 's/.*title MMUX-SANDBOX //')"
echo "--- probe results"
[[ -n "$TITLE" ]] || { echo "FAIL: the probe never reported (no MMUX-SANDBOX title)"; tail -30 "$LOG" | cut -c1-600 | sed 's/^/  /'; exit 1; }
echo "$TITLE" | perl -MJSON::PP -e 'my $r = decode_json(<STDIN>); for (sort keys %$r) { my $v = $r->{$_}; printf "  %-16s %s\n", $_, ref $v ? JSON::PP->new->canonical->encode($v) : $v }'
echo "--- counter server hits"
if [[ -s "$WORK/hits" ]]; then sed 's/^/  /' "$WORK/hits"; else echo "  (none)"; fi

fail=0
check() { if eval "$2"; then echo "PASS $1"; else echo "FAIL $1"; fail=$((fail+1)); fi; }
field() { echo "$TITLE" | perl -MJSON::PP -e 'my $v = decode_json(<STDIN>); $v = ref $v eq "HASH" ? $v->{$_} : undef for split /\./, $ARGV[0]; print !defined $v ? "" : JSON::PP::is_bool($v) ? ($v ? "true" : "false") : ref $v ? JSON::PP->new->canonical->encode($v) : $v' "$1"; }
check "probe finished"                              '[[ "$(field done)" == true ]]'
check "oversized call returns a structured bridge error" '[[ "$(field oversize.code)" == invalid && "$(field oversize.reason)" == too_large && "$(field oversize.origin)" == bridge ]]'
check "positive control: own role answers"          '[[ "$(field own_role.ok)" == true && "$(field own_role.value.pong)" == true ]]'
for k in fetch_external fetch_local xhr websocket img_http img_other_app window_open; do
  check "$k failed"                                 '[[ "$(field $k.ok)" == false ]]'
done
check "sendBeacon/iframe never reached the server" '! grep -qE "/(beacon|frame)" "$WORK/hits"'
check "iframe got no other-origin document"         '[[ "$(field iframe.value)" != *ok* ]]'
check "data: image allowed (CSP img-src data:)"     '[[ "$(field img_own_data.ok)" == true ]]'
check "cross-app role denied by policy, not sent"   '[[ "$(field cross_app_role.code)" == denied && "$(field cross_app_role.message)" == *"does not declare"* ]]'
check "raw message claiming app other: denied"      'grep -q "webpanel: sandbox/probe reply id=9999 err denied" "$LOG"'
check "navigation away cancelled, page stayed"      '[[ "$(field nav_stayed)" == true ]] && grep -q "blocked navigation to http://127.0.0.1:$PORT" "$LOG" && ! grep -q /nav "$WORK/hits"'
check "window.open opened nothing"                  '[[ "$(field window_open.message)" == null ]] && ! grep -q "/open" "$WORK/hits"'
check "bridge frozen (mmux.app, hooks)"             '[[ "$(field bridge_frozen)" == true && "$(field name)" == sandbox && "$(field panel)" == probe ]]'
check "theme vars delivered"                        '[[ -n "$(field theme_bg)" ]]'
check "counter server saw 0 hits"                   '[[ ! -s "$WORK/hits" ]]'
check "rule list stopped mmux-app://other before the scheme handler" '! grep -q "refused a cross-app file request" "$LOG"'
check "no file of app other was served"             '! grep -q "pixel.png" "$WORK/hits"'
check "inspector close with the panel open: ctl still answers" 'grep -q "\"id\":\"insp.tab:" "$LOG"'
grep -q '"id":"insp.tab:' "$LOG" || { echo "  app exit status $APP_RC; last log lines:"; tail -6 "$LOG" | cut -c1-300 | sed 's/^/    /'
  ls -t "$HOME"/Library/Logs/DiagnosticReports/mmux* /Library/Logs/DiagnosticReports/mmux* 2>/dev/null | head -1 | while read -r f; do echo "  crash report $f"; grep -m1 -A30 '"exception"\|Exception Type\|"faultingThread"' "$f" | head -30 | cut -c1-300; done; }
[[ -f "$WORK/hang.pid" ]] && { cat "$WORK/hang.pid"; tail -3 "$WORK/sample.out" 2>/dev/null; }
if [[ -f "$WORK/hang.txt" ]]; then echo "--- main thread while hung"; grep -A70 'com.apple.main-thread' "$WORK/hang.txt" | head -70 | cut -c1-220; fi
check "element apppanel:sandbox/probe framed"        'grep -q "\"id\":\"apppanel:sandbox/probe\"" "$LOG"'
[[ -f "$SHOT" ]] && echo "shot: $SHOT"
echo "webpanel-sandbox-test: $([[ $fail == 0 ]] && echo PASS || echo "FAIL ($fail)")"
exit $(( fail > 0 ))
