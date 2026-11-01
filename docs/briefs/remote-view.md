# Brief: remote bootstrap on connect + view remote artifacts in a tab

Read first: docs/briefs/common.md (HOST SAFETY: app/GUI/input only in the macOS VM via scripts/vm-run.sh;
never run herdr/tmux/zellij on the host; never kill processes you didn't start; disk: no repo clones).
Spec: docs/design.html "Inspector / resources" (resource kinds page + url, FETCH, PORTFWD) and §16 bootstrap.
Do NOT commit, push or open PRs; the orchestrator does that.

User ask (verbatim): "we need a way of bootstrapping the daemon on initial connect to the remote machine - we also
need to make sure that we can view artifacts on the remote machine through a tunnel (presumably running over ssh).
IE, remote machine makes an html file - i want to view that in a tab on mmux"

## What exists (verified by the orchestrator)
- Bootstrap: crates/mmux-core/src/conn/host.rs runs probe + install on first connect (BootstrapOpts::default,
  compiled-in sha256 table). Proven only via `mmux host test` (crates/mmux-cli/tests/e2e.rs
  e2e_1_bootstrap_atlas_forge_from_scratch). The app bundle now ships target/dist at Contents/Resources/dist
  (bootstrap::dist_dir / bundle_resource) — scripts/package-dmg.sh.
- page tabs: daemon FetchServer (mmux-git resource.rs) over a FETCH channel; app WKWebView scheme handler
  mmux://<host>/<path> (app/Sources/MmuxUI/InspectorView.swift ~447). Opened from the picker (resource.list).
- PORTFWD: frame kind 7 + daemon side (crates/mmuxd/src/streams.rs, daemon.rs). NOT used by the app:
  crates/mmux-ffi/src/services.rs `"url"` loads the http URL directly → hits the Mac's own localhost. BUG.
- Panes get MMUX_PANE in their env (mmuxd daemon.rs:933).

## Build
1. Bootstrap from the app, visible:
   - Connecting to a host without mmuxd (or an old one) installs from the bundle/dist with progress in the
     connect sheet / host row ("Installing mmuxd 0.1.0 on atlas… 4.1 MB", then "Starting…"). Errors are
     actionable (unsupported arch/OS, no ~/.local/bin write, sha mismatch). Version mismatch → upgrade path
     already exists (F3 rebootstrap); make sure it shows the same progress.
   - Proof: from the APP (ctl/drive, offscreen or VM) connect to a docker host with mmuxd removed → installed,
     sha matches the embedded table, pane opens. Add a matrix case (e2e/matrix) or e2e test.
2. Remote dev-server URLs through the existing connection (spec: PORTFWD to 127.0.0.1:<port> on the host):
   - Core opens a loopback listener on the Mac (127.0.0.1:0) per (host, remote port); each accepted TCP
     connection = one PORTFWD channel, credit-controlled both ways; closed when the tab closes / host drops.
     WKWebView loads http://127.0.0.1:<local>/<path>; websockets (HMR) must work since it's raw TCP.
   - `url` resources with host localhost/127.0.0.1/0.0.0.0/[::1] on a REMOTE host go through this; real
     internet URLs load directly; local-host urls load directly.
   - Sub-header shows the remote origin (`atlas · localhost:5173`), not the loopback port.
   - Reconnect: after a net cut the listener stays; new connections wait/retry on the resumed connection.
3. "Open this in mmux" from the remote side:
   - `mmux open <path|url>` runnable INSIDE a remote pane (bootstrap installs `~/.local/bin/mmux` as a link to
     mmuxd, dispatching on argv[0]; or a subcommand `mmuxd open`). It resolves the path against cwd, talks to
     the local daemon socket, and the daemon emits an event carrying {pane, kind, uri}; attached clients open
     the tab (page for .html/.htm, file for text, url for http(s)://localhost:N → PORTFWD) on THAT host and
     focus it. Works for agents (claude etc.) in a remote pane: `mmux open out/report.html`.
   - Works through nested ssh/tmux too: also accept an OSC sequence (e.g. OSC 8 hyperlink ⌘-click, and a
     private OSC `ESC ] 1337;MmuxOpen=<uri> BEL`-style request, gated: only from panes, path resolved on the
     pane's host, user-visible toast, rate-limited). Pick a minimal, safe design and document it in the spec.
   - ⌘-click on a file path or localhost URL in pane text opens it the same way (hit-test in core).
   - Page tabs live-reload when the file changes (resource.changed already exists; wire it to reload).
4. Spec: update docs/design.html (resources section + a decision row) and docs/proof.js with new task ids
   (e.g. R-BOOT, R-PORTFWD, R-OPEN) + docs/proof/<id>.txt with commands and real output.

## Proof bar
- Rust unit/integration tests for each piece (forwarder: bytes both ways, many conns, close, websocket echo;
  open: path resolution, unknown pane rejected, event reaches client).
- Docker e2e (atlas): python http.server + a websocket echo on atlas:5173 viewed through the forwarder;
  `mmux open report.html` in an atlas pane → client receives open event → page fetch returns the bytes.
- VM: app renders a remote html page and a remote dev server in an inspector tab (screenshot in docs/img/remote/),
  via scripts/vm-run.sh only. The VM can reach the docker hosts if you route via the host; if not, document and
  prove the GUI half with a local-loopback fixture plus the docker half separately.
- cargo test --workspace green; existing ui-test 44/44 in VM still green.
Reply ≤15 lines: what's built, proof paths, anything not done and why.
