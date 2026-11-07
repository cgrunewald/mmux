# Contracts: mmux agents (tracking) + paste (images to any machine)

Read all of this before you start a bead. It defines the seams between beads. A seam that is
wrong: `bd note <id> "..."` and say so in your report; do not work around it. Human-readable spec
and bead board: `docs/agents.html`. This file wins on conflicts.

Two tracks in one graph:

- **Agents (`a*`)**: every coding agent in every pane on every connected machine, its state
  (working / needs you / done / idle), shown natively (sidebar badges, Agents tab, status item,
  macOS notifications + dock badge), exposed as `mmux agents`, bus `agent.state`, and herdr's agent API.
- **Paste (`p*`)**: ⌘V / drop of an image or file onto any pane uploads it to that pane's machine and
  pastes the remote path; an opt-in clipboard bridge serves `xclip`/`wl-paste` image reads to the Mac.

## 0. Decisions (settled with the user)

1. Detection = all four sources: (a) foreground program table, (b) OSC 7501 (wins), (c) opt-in
   hook installers for Claude Code + Codex, (d) screen/activity heuristics (lowest confidence).
2. Each `mmuxd` tracks its own panes (it has the pty, the process table, the screen). The Mac
   aggregates per host; nothing is computed only on the Mac except "seen" and alerts.
3. UI is native mmux (not a herdr layout). herdr's agent API **reads the same model** (single source).
4. Paste: path paste is the main path (works for every agent and program). The clipboard bridge is a
   secondary, opt-in, Linux-only shim. Local panes write the file locally (no upload).

| Production | Local stand-in for tests |
| --- | --- |
| mmuxd on each host | in-process mmuxd on a temp socket (`crates/mmuxd/tests/common`), temp `HOME`/`XDG_*` |
| real claude / codex | `crates/mmuxd/tests/fixtures/agents/fake-agent.py` copied as `claude`/`codex` into a temp `bin/` (`#!/bin/sh` + `''''exec python3 -I "$0" "$@"` line, not `env -S` which BusyBox lacks; runs as `python3 -I <script>`, so `name_of` resolves the script name like node CLIs) |
| macOS notifications | `MMUX_ALERTS=log` + `MMUX_ALERT_LOG=<file>`: Swift appends one JSON line per alert instead of posting |
| clipboard | `PasteboardSource` trait in mmux-ffi (fake in tests); `NSPasteboard` only in Swift |
| app UI | fixture JSON + `scripts/vm-run.sh 'scripts/ui-test.sh'` (VM only) |
| wall clock | `Engine` (daemon) takes `now_ms` args; model uses store `now_ms` (`Intent::Tick`) |

## 1. Hard rules (every worker)

1. `cd /Users/calvin/projects/multimachinemux-agents && source harness/env.sh` first in every shell.
2. **No GUI on the host.** App/ctl/screenshot runs only via `scripts/vm-run.sh '<cmd>'`. Build on the host with `scripts/build-app.sh`.
3. **Never touch** real `~/.config/mmux`, `~/.claude`, `~/.codex`, `~/Library/Caches/mmux`. Tests set `HOME`, `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME` to temp dirs.
4. **Claude Code / Codex formats from their public docs only** (docs.anthropic.com / code.claude.com, developers.openai.com/codex, github.com/openai/codex docs). Cite the URL(s) in the close reason. No reading their implementation source. No copyleft code (THIRD_PARTY.md, deny.toml).
5. Commits only by the orchestrator via `harness/agents/commit-bead <name>`; no push. PRs (if ever): ready for review, never draft, never converted to draft. Trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
6. No new dependencies (ask in a bead note). Pre-resolved by the orchestrator before wave 2: `sha2` in mmux-ffi, `toml_edit` in mmux-cli (codex config edit). Swift links `UserNotifications` (system framework).
7. Tests prove behavior (precedence, debounce, rate limits, sha mismatch, limits, old daemons), not getters. Hand-written fakes. Every bead breaks its code once and shows a test fails.
8. Never log pane output, clipboard bytes or file contents above `trace`.

## 2. Layout and ownership

```
Cargo.toml, */Cargo.toml, Cargo.lock, harness/, docs/design.html      orchestrator
crates/mmux-proto/src/agents.rs, files.rs (+ lib/handshake lines)       a01 / p01 (frozen after)
crates/mmux-proto/src/agents_match.rs                                   a05
crates/mmuxd/src/agents/mod.rs        registry + glue + agent.* dispatch a02
crates/mmuxd/src/agents/engine.rs     pure state machine + precedence    a03
crates/mmuxd/src/agents/procscan.rs   pane → foreground argv (OS)        a04
crates/mmuxd/src/agents/screen.rs     activity + screen-tail features    a06 (+ wiring lines in pane.rs)
crates/mmuxd/src/agents/bus.rs        agent.state on the bus             a15
crates/mmuxd/src/files.rs             file.put.*                         p02
crates/mmuxd/src/clip.rs              clip.get / clip.request / reply    p05
crates/mmux-model/src/agents.rs       AgentsModel, views, alerts         a08
crates/mmux-model/src/agents_config.rs  [agents] parse                   a07
crates/mmux-model/src/paste.rs        [paste] parse, quoting, decisions  p03
crates/mmux-ffi/src/agents.rs         per-host feed, legacy, ctl, fixture a09
crates/mmux-ffi/src/paste.rs          upload engine, ctl paste-image     p04
crates/mmux-ffi/src/clip.rs           answer clip.request (gated)        p07
crates/mmux-ffi/src/herdr.rs          herdr agent feed → then paste-image a16 → p09
crates/mmux-cli/src/agents/mod.rs     ls / watch / report                a13
crates/mmux-cli/src/agents/hooks.rs   hooks install|uninstall|status     a14
crates/mmux-cli/src/clipshim.rs       xclip / wl-paste multi-call        p06
app/Sources/MmuxUI/AgentBadges.swift + SidebarView/StatusBarView/PaneFrame edits   a10
app/Sources/MmuxUI/AgentsView.swift                                      a11
app/Sources/mmux/AgentAlerts.swift (+ AppDelegate lines)                 a12
app/Sources/MmuxUI/PasteBridge.swift (+ RootView/PaneView lines)         p08
```

Shared files (`daemon.rs`, `labels.rs`, `lib.rs`s, `store.rs`, `view.rs`, `element.rs`, `config.rs`,
`fixture.rs`, `core.rs`, `capi.rs`, `ctl.rs`, mmux-cli `main.rs`, `CoreBridge.swift`, `CoreAdapter.swift`,
`InspectorBodies.swift`, `Model.swift`, `scripts/ui-test.sh`): **a01 (agents) and p01 (paste) add mod
lines, enum variants, dispatch arms, struct fields and stub calls only**; afterwards orchestrator. A
later bead needing one more line: bead note + name it in the report (one-line exceptions allowed).

## 3. Agents wire protocol — `crates/mmux-proto/src/agents.rs`

Typed but decoded as `Call::Unknown` / `EventData::Unknown` (same pattern as `labels.rs`: `m::*`
markers, `decode()`, `t::*` topics), so old peers never break. `caps::AGENTS = "agents"`.

```rust
pub use crate::labels::AgentState;           // working | blocked | idle | done (frozen; "needs you" = blocked)
#[serde(rename_all = "snake_case")]
pub enum AgentSource { Osc, Hook, Screen, Process }   // state precedence: Osc > Hook > Screen; Process = presence only

pub struct AgentInfo {                       // #[serde(default)] on every struct
    pub pane: PaneId, pub address: String,   // "t7"
    pub session: SessionId,
    pub app: String,                         // table key: "claude", "codex", …
    pub label: String,                       // "Claude Code"
    pub state: AgentState, pub source: AgentSource,
    pub at: u64,                             // daemon epoch ms of the last state change
    pub age_ms: u64,                         // now - at, computed at send time (clients ignore skew)
    pub pid: Option<u32>, pub cwd: Option<String>,
    pub detail: Option<String>,              // ≤ 256 B: "permission: Bash", "turn complete"
    pub seq: u64,                            // per-daemon monotonic, bumps on every emitted change
}
pub struct AgentListResult { pub agents: Vec<AgentInfo>, pub rev: u64 }        // agent.list {} (Empty)
pub struct AgentStateEvent { pub agent: AgentInfo, pub prev: Option<AgentState>, pub gone: bool }  // topic "agent.state"
pub struct AgentReportParams {               // agent.report → AgentInfo (hooks, `mmux agents report`)
    pub pane: PaneId, pub address: Option<String>,
    pub state: Option<AgentState>,           // None + ended=true: the agent session ended
    pub ended: bool, pub app: Option<String>,
    pub event: Option<String>,               // hook event name, kept in detail
    pub detail: Option<String>,
}
pub struct AgentConfigureParams { pub table: AgentTable }   // agent.configure → AgentConfigureResult{apps}
pub struct AgentTable { pub enabled: bool, pub heuristics: bool,
    pub programs: BTreeMap<String, ProgramRule>, pub timing: AgentTiming }
pub struct ProgramRule { pub enabled: bool /*default true*/, pub r#match: Vec<String>, pub argv: Vec<String>,
    pub label: Option<String>, pub blocked: Vec<String>, pub idle: Vec<String>, pub working: Vec<String> }
pub struct AgentTiming { appear_ms: 500, gone_ms: 1000, scan_ms: 1000, active_window_ms: 2000,
    quiet_ms: 4000, min_work_ms: 3000, coalesce_ms: 250 }   // Default impl = these values
```

Limits (consts): `MAX_PROGRAMS = 64`, `MAX_PATTERNS = 16` per list, `MAX_PATTERN = 128` B,
`MAX_DETAIL = 256` B, `REPORT_RATE = 20/s` per pane (excess → `Busy`), `SCREEN_LINES = 8`.

Methods: `agent.list`, `agent.report`, `agent.configure`. Topic: `agent.state`. Errors: bad pane →
`NotFound`; `agent.report` from a process of another pane / a plugin / a pid that exited → `PermissionDenied` (§12 item 6); bad table/limits → `InvalidParams`; `agent.report` from a pane with no detected agent
**creates** the agent (app from params, else `"agent"`) — hooks can arrive before the scan.

### Versioning (old daemons)

| Daemon has | App does | Agents tab shows |
| --- | --- | --- |
| `agents` cap | `agent.configure` then `agent.list` on (re)connect, subscribe `agent.state` | full |
| `labels` methods only (h10 daemons) | legacy: `pane.label.list` agent_status (source Osc) + `pane.program` events matched with `agents_match` on the program name (source Process, state idle) | rows + `insp.agents.legacy:<host>` "atlas: limited detection · update mmuxd" |
| neither | program names only | same legacy row |

A newer daemon's unknown fields are ignored (serde default). `AgentState` is frozen: a new state = new cap.

## 4. Detection and the state machine

### Detection table (`agents_match.rs`, a05)

1. Built-ins (`default_table()`): `claude`, `codex`, `gemini`, `aider`, `opencode`, `cursor-agent`, `amp`,
   `goose`, `hermes`. `match` = names compared to `name_of(unwrap_argv(argv))` (port of
   `crates/mmux-cli/src/hc/proc.rs`; interpreter scripts → script name). `argv` = substrings that must
   all occur in the joined argv (e.g. `aider` run as `python -m aider` → match `python*` + argv `-m aider`).
2. Built-in screen patterns: generic only (`(?i)(y/n)`, `(?i)[Y/n]`, `(?i)Do you want to`, `(?i)^Allow `,
   `(?i)Press Enter`: any case, `Allow ` only at a line's start) plus app-specific strings **only** if
   verified from public docs/screenshots (cite in close reason).
3. Patterns: literal substrings, case-sensitive, matched against the last `SCREEN_LINES` non-blank
   screen lines; a leading `(?i)` ignores ASCII case, then a leading `^` / trailing `$` anchors to line
   start / end. Empty after those markers = invalid (`validate`, config.toml). No regex dependency.
4. Merge: `builtin < daemon.toml [agents] < agent.configure (from the app's config.toml)`, per app key,
   field by field; `enabled = false` removes an app; `screen` (Option) is set by any layer either way,
   unset inherits. `merge(base, over) -> AgentTable` is pure.
5. `ProgramRule.screen = Some(false)`: no screen heuristic for that app (presence from the process scan,
   states only from Osc/Hook). Built-in for `pi`, `omp`, `crush` (`NO_SCREEN`): generic names that
   personal scripts also have, which "(y/n)" would otherwise turn into false needs-you alerts.

### Config (`config.toml` on the Mac; `daemon.toml` `[agents]` on headless hosts has the same table part)

```toml
[agents]
enabled = true
heuristics = true                 # source (d); false = only process/OSC/hooks

[agents.alerts]
enabled = true
on = ["blocked", "done"]          # transitions that alert
sound = "blocked"                 # none | blocked | all
dock_badge = "needs"              # needs | needs+done | off
per_pane_ms = 1000                # back in an alerted state within this long of leaving it: flapping, no new alert
burst = 3                         # global: 3 per minute, rest coalesced into one summary
when_focused = false              # alert even if the pane is focused in the key window
heuristic_confirm_ms = 5000       # Screen-sourced states alert only after this long unchanged

[agents.timing]                   # AgentTiming (pushed to daemons)
quiet_ms = 4000

[agents.programs.claude]          # override / extend the built-in table
blocked = ["Do you want to proceed?"]
[agents.programs.my-agent]
match = ["my-agent"]
label = "My Agent"
[agents.programs.goose]
enabled = false
```

Diagnostics like the rest of config.toml (`Diagnostic` with line/col; unknown key = warning).

### State machine (pure `engine.rs`, a03)

```text
            appear_ms seen                    explicit report (Osc|Hook) any time
 (none) ──────────────────► idle ◄──────────────────────────────────────┐
   ▲   process gone gone_ms   │ output active        quiet ≥ quiet_ms   │
   └──────────────────────────┤ (Screen) ─► working ─► screen tail ─────┤
         ended report         │                      ├ blocked pattern → blocked
                              │                      ├ idle pattern & worked ≥ min_work_ms → done
                              │                      ├ idle pattern → idle
                              │                      └ no match: blocked → idle; working → idle (short draw
                              │                        at once, else after 3 × quiet_ms)
 done ──► idle on pane input (user typed) — daemon side; "seen" (focus) is app side
```

Inputs: `Engine::observe(pane, Obs, now_ms) -> Option<Change>`, `Engine::tick(now_ms) -> Vec<Change>`.
`Obs = Process{app: Option<String>, pid} | Osc{state, app} | Report{state, ended, app, detail} |
Screen{output_bytes, last_output_ms, last_input_ms, tail: Vec<String>} | Input`.

Precedence:
1. **Presence** comes from Process (table match, stable `appear_ms`), or from any Osc/Report (creates it).
   An agent created only by Osc/Report stays until `ended`, the pane dies, or the foreground program
   changes away from a matching program after having matched one.
2. **State** comes from the highest tier that has spoken during this agent's life:
   Osc (3) > Hook (2) > Screen (1). A lower tier never overrides a higher one. Within a tier, latest wins.
   Exceptions: `Input` turns `done → idle` whatever the tier; a new process (pid change) resets tiers.
3. Heuristics only when `heuristics = true` and no Osc/Hook has spoken. Output within 300 ms after
   input is echo and ignored. ≥ 16 bytes in `active_window_ms` = active.
4. Emission: one change per pane per `coalesce_ms` (latest wins), **except** transitions into
   `blocked`/`done` and `gone`, which emit immediately. Every emitted change bumps `seq`.

## 5. Bus (a15)

Every emitted change is published as a bus **signal** `agent.state` (data = `AgentStateEvent` as JSON):
delivered locally to this node's hooks/plugins/`mmux listen` always (direct local dispatch, no relay
needed), and with `to: "mac"` when a relay is attached (needs a user rule `* -> mac topic:agent.*`;
deny-by-default stays). a01 makes `Bus::publish` `pub(crate)` and adds `Bus::dispatch_local(msg)`;
the daemon publishes as conn id `AGENT_CONN = u64::MAX - 1`. ≤ 10 signals/s per daemon (coalesce).

## 6. Model / FFI surface (a08, a09)

```rust
// mmux-model/src/agents.rs
pub struct AgentRow { key /*"<host>/<pane>"*/, host, host_id, pane: PaneRef, session: Option<SessionId>,
  session_name, app, label, state: AgentState, source: AgentSource, since_ms /*app clock*/, cwd, branch,
  title, detail, seen: bool, legacy: bool }
pub struct AgentsModel { .. }   // in AppState.agents
impl AgentsModel {
  fn apply_list(&mut self, host: HostId, l: AgentListResult, now: u64);
  fn apply_event(&mut self, host: HostId, e: AgentStateEvent, now: u64) -> Vec<Effect>;   // alerts
  fn set_support(&mut self, host: HostId, s: Support /*Full|Legacy|None*/);
  fn host_gone(&mut self, host: HostId);
  fn focused(&mut self, pane: PaneRef, key_window: bool, now: u64);   // marks seen
  fn tick(&mut self, now: u64) -> Vec<Effect>;                         // heuristic confirm, coalesced summary
  fn rows(&self) -> Vec<&AgentRow>;                                    // THE source for herdr + ctl + CLI
  fn view(&self, app: &AppState, filter: AgentFilter) -> AgentsView;   // inspector tab
  fn session_badge(&self, s: (HostId, SessionId)) -> Option<AgentBadge>;
  fn pane_badge(&self, p: PaneRef) -> Option<AgentBadge>;
  fn status(&self) -> Option<String>;        // "◆ 1 needs you · ● 3 working"
  fn dock_badge(&self) -> Option<String>;
}
pub struct AgentBadge { working: u16, blocked: u16, done: u16, idle: u16, top: AgentState, text: String /*"◆1 ●2"*/ }
Intent::{AgentsList{host_id, list}, AgentEvent{host_id, ev}, AgentsSupport{host_id, support}, AgentAlertClicked{key}, AppActive(bool)}
Effect::{AgentAlert{id, key, pane: PaneRef, title, body, state, sound: bool}, DockBadge{text: Option<String>}, AgentConfigure{host_id}}
InspectorContentView::Agents(AgentsView)          // tab kind "agents", uri "agents:"
SessionRow.agents: Option<AgentBadge>, PaneHeader.agent: Option<AgentBadge>, StatusView.agents: Option<String>
PaneInfo.agent / PaneInfo.status are DERIVED from AgentsModel (fixes `focus agent next` + sidebar Waiting live)
```

FFI (a09): on host connect → caps check → `agent.configure` (table from config.toml) → `agent.list`
→ `Intent::AgentsList`; `agent.state` events → `Intent::AgentEvent`; legacy path per §3. Effects:
`AgentAlert` → `Out::AgentAlert(json)` (new Out variant, C callback kind `"agent_alert"`) + ctl event
`{"type":"agent_alert",…}`; `DockBadge` → `Out::DockBadge`. ctl `agents [--json]` → `{agents:[rows], badge, status, alerts:[last 20]}`.
Fixture mode: `crates/mmux-ffi/fixtures/agents.json` (schema below) feeds the same intents.

```json
{ "base": "three-hosts.json",
  "agents": [{"pane": "<fixture pane key>", "app": "claude", "state": "blocked", "source": "hook",
              "age_ms": 95000, "detail": "permission: Bash"}],
  "script": [{"after_ms": 800, "pane": "<key>", "state": "done", "source": "osc"}],
  "legacy_hosts": ["prod-box"] }
```

## 7. Notification rules (a08 decides, a12 posts)

1. Alert on a transition into a state in `alerts.on` (default `blocked`, and `done` only from `working`).
2. Suppressed when: alerts disabled; pane is focused **and** the app is the active app with the pane's window key (unless `when_focused`); same `(pane, state)` already alerted and not left since, or left and back within `per_pane_ms` (flapping; a new prompt after leaving alerts again); source Screen and the state has not held `heuristic_confirm_ms` (alert fires from `tick` once it has).
3. Global burst: ≤ `burst` per 60 s; extras within the window coalesce into one summary alert at window end ("3 agents need you").
4. Content: title `<label> needs you` / `<label> finished`; body `<session> · <machine> · <detail or cwd>`; thread id = pane key; sound per `alerts.sound`.
5. Click → `Intent::AgentAlertClicked{key}` → focus workspace/session/pane, app activates; row becomes seen.
6. Dock badge: count of `blocked` (+ unseen `done` when `needs+done`); cleared at 0; recomputed on every change.
7. `done` stays "unseen" until the pane is focused; seen `done` renders as idle.

## 8. Element ids (ctl + ui-test)

| Id | Role | State/label |
| --- | --- | --- |
| `sidebar.agents:<host>/<session>` | badge (child of `sidebar.session:<id>`) | label `◆1 ●2`; states `agents-blocked`/`agents-working`/`agents-done` |
| `pane.agent:<host>/<pane>` | badge in pane header | label `claude · needs you · 1m` |
| `status.agents` | status item (click = `agents open`) | label = `StatusView.agents` |
| `insp.agents.filter:<all\|needs\|working\|done\|idle>` | button | `active` |
| `insp.agents.row:<host>/<pane>` | row (enter/click = focus pane) | `blocked`/`working`/`done`/`idle`, `seen`, `heuristic` |
| `insp.agents.legacy:<host>` / `insp.agents.empty` | banner / empty view | |
| `toast.paste:<n>` | paste progress toast | label `Uploading 2 images to atlas · 63%` |

Palette commands: `agents open`, `agents next` (focus next blocked, then done), `agents alerts on|off|toggle`,
`paste image` (= ⌘V image path), `paste clipboard-bridge on|off`.

## 9. UI tests (a01/p01 add the states to `scripts/ui-test.sh`; beads own their approved PNGs)

States on `MMUX_FIXTURE=crates/mmux-ffi/fixtures/agents.json`: `agents-badges` (sidebar + pane chips + status item),
`agents-view` (Agents tab, all), `agents-view-needs` (filter), `agents-alert` (script flips a pane to blocked;
check_for asserts one `agent_alert` line in `$MMUX_ALERT_LOG`, then `ctl click insp.agents.row:…` focuses it and
the dock badge drops), `agents-legacy`, `paper-agents-view`, `dracula-agents-badges`. Paste: `paste-progress`
(fixture fake daemon accepts `file.put`, slowed by `MMUX_FAKE_PUT_DELAY_MS`), `paste-old-daemon` (toast).
Run: `scripts/vm-run.sh 'ONLY="agents-view" scripts/ui-test.sh'`.

## 10. Paste — wire (`crates/mmux-proto/src/files.rs`, p01)

`caps::FILES = "files"`, `caps::CLIP = "clip"`. Decoded like labels (Unknown-safe).

```rust
pub enum Purpose { Paste, Clip }
pub struct FilePutBeginParams { pub name: String, pub size: u64, pub sha256: String /*hex*/, pub mime: String, pub purpose: Purpose }
pub struct FilePutBeginResult { pub upload: String, pub have: Option<String> /*path: same sha already there → skip bytes*/, pub chunk: u32 }
pub struct FilePutChunkParams { pub upload: String, pub offset: u64, #[serde(with = "serde_bytes")] pub data: Vec<u8> }
pub struct FilePutCommitParams { pub upload: String }        // → FilePutResult
pub struct FilePutResult { pub path: String, pub size: u64, pub sha256: String }
pub struct FilePutAbortParams { pub upload: String }
pub struct ClipGetParams { pub pane: PaneId, pub mime: Option<String>, pub list: bool }  // shim → daemon
pub struct ClipGetResult { pub types: Vec<String>, pub path: Option<String> }
pub struct ClipRequest { pub id: u64, pub pane: PaneId, pub mime: Option<String>, pub list: bool }   // event "clip.request" daemon → app
pub struct ClipReplyParams { pub id: u64, pub ok: bool, pub types: Vec<String>, pub path: Option<String>, pub error: Option<String> }
```

Limits: `MAX_FILE = 64 MiB`, `CHUNK = 256 KiB`, client ≤ 4 chunks in flight, `UPLOAD_IDLE_MS = 60_000`
(then aborted, partial deleted), ≤ 8 open uploads per connection (`Busy`), `CLIP_TIMEOUT_MS = 5000`.

Daemon file rules (p02):
1. Dir: macOS `~/Library/Caches/mmux/paste`, else `$XDG_CACHE_HOME/mmux/paste` or `~/.cache/mmux/paste`; `0700`.
2. Name: `<sha8>-<safe>` where safe = name reduced to `[A-Za-z0-9._-]`, ≤ 64 B, default `paste`, extension forced from mime (`image/png` → `.png`).
3. Write to `.<upload>.part` (`0600`, `O_EXCL`), chunks must be in order (`offset` = bytes so far, else `InvalidParams`), commit verifies size + sha256 → rename; mismatch → `InvalidParams "sha256 mismatch"` and the part is deleted.
4. Cleanup at start + hourly: delete files older than `keep_days` (default 7, daemon.toml `[paste] keep_days`), then oldest-first until the dir ≤ 512 MiB. Partials older than `UPLOAD_IDLE_MS` go too.
5. Upload dies with its connection.

## 11. Paste — app flow (p03 pure decisions, p04 engine, p08 Swift)

```text
⌘V / drop / ctl paste-image ─► Swift collects items: PNG data, TIFF→PNG, image file URLs, any file URLs
   (downscale if [paste] max_edge > 0) ─► temp files ─► mmux_paste(json{pane?, files:[{path,name,mime}]})
 p04: target = pane's host ─ local? copy into local paste dir (same naming) : caps has "files"?
        no → toast "atlas: mmuxd can't receive files · update with `mmux host test atlas`" (error)
        yes → per file sha256 → file.put.begin (have → skip) → chunks (progress toast ≥ 512 KiB) → commit
   ─► text = paths joined by " " + one trailing " ", each shell-quoted only if needed (p03 `path_input`) ─► Inner::paste(pane, text)
       (bracketed when the pane has mode 2004: existing encode_paste)
```

1. ⌘V with only text on the pasteboard = today's behavior, unchanged.
2. Foreground is `ssh`/`mosh`/`et` (nested remote, not an mmuxd host) → warn toast "path is on <host>, the pane runs ssh" and still paste (p03 decision fn).
3. Agent-aware (p03): if the pane's agent app is `claude`/`codex` → paste paths (default). `[paste] agent_ctrl_v = true` (claude, Linux host with the bridge on): stage the image for the bridge and send `\x16` instead.
4. Config `[paste]`: `enabled = true`, `max_edge = 0` (px, 0 = keep), `clipboard_bridge = false`, `agent_ctrl_v = false`, `keep_days = 7` (pushed? no: daemon.toml).

## 12. Clipboard bridge (p05 daemon, p06 shim, p07 app gate)

1. Shim = the `mmux` binary under the names `xclip` and `wl-paste` (multi-call), linked in `$XDG_DATA_HOME/mmux/shim/bin` by the daemon at start (Linux only) and put **first** on `PATH` of mmux panes (p01 env line); shell integration re-prepends it after rc files (p06).
2. Handled: `xclip -selection clipboard -t TARGETS -o`, `xclip -selection clipboard -t image/png -o`, `wl-paste --list-types`, `wl-paste --type image/png` (and `-t`). Anything else → exec the next real `xclip`/`wl-paste` on PATH (skipping the shim dir), or exit 1 "no clipboard".
3. Shim → `clip.get{pane: $MMUX_PANE}` → daemon emits `clip.request` to clients that subscribed (the app) → first `clip.reply` wins → daemon streams the file (uploaded via `file.put` purpose Clip) to the shim's stdout; timeout 5 s → exit 1.
4. **Gate (p07, app):** serve only if `clipboard_bridge = true` **and** the user sent Ctrl+V (or ⌘V with agent_ctrl_v) to that pane within the last 3 s; ≤ 1 image per pane per 2 s; otherwise reply `ok:false` (the shim then runs the real `xclip`/`wl-paste` if there is one, else exits 1 with nothing on stdout). `TARGETS`/list follow the same gate.
6. **Caller check (daemon, `crates/mmuxd/src/peer.rs`):** at accept the unix socket peer's pid and its
   kernel identity are kept (`ConnCtx::peer: Peer{pid, id: Ident}`, `Peer::of_socket`): macOS
   `LOCAL_PEERTOKEN` (audit token taken at `connect()`: pid = val[5], pidversion = val[7] →
   `Ident::Version`, re-read with `proc_pidinfo(PROC_PIDUNIQIDENTIFIERINFO).p_idversion`); Linux
   `SO_PEERPIDFD` (≥ 6.5, a pidfd taken at `connect()` → `Ident::PidFd`, alive = `pidfd_send_signal(fd, 0)`
   succeeds); elsewhere / older kernels the start time read at accept (`Ident::Start`; `SO_PEERCRED` /
   `LOCAL_PEEREPID` pid). A request naming a pane first re-checks it (`Peer::current`: exited / pid
   reused → `PermissionDenied "… exited …"`), then `peer::of_pane(pid, pane shell pid)`: same session, **or**
   same controlling tty, **or** the pane shell among its ppid ancestors (≤ 64 steps), then `current()` again.
   - `clip.get{pane}`: only a process of that pane. Otherwise `PermissionDenied "… is not a process of
     pane <id> …"` before any `clip.request` (no peer pid: QUIC, plugins → refused). The shim treats it as
     any refusal.
   - `agent.report{pane|address}`: a process of that pane, **or** the app's connection
     (`peer::Others::App`): a local process that is a process of no pane of this daemon (the app, its
     `mmuxd bridge`, ctl tooling), or a non-plugin connection with no local process (QUIC). A process of
     another pane → `PermissionDenied "… but of another pane …"`; plugins → refused. See §14.
7. Coverage (state it in docs/paste.md): **covered** — Claude Code on Linux hosts where it shells out to `xclip`/`wl-paste` (verify from public docs). **Not covered** — Codex (native clipboard library talking to X11/Wayland directly), anything on macOS remote hosts (`osascript`/NSPasteboard), programs that require `DISPLAY`/`WAYLAND_DISPLAY` before trying. Path paste covers all of these.

## 13. Proof style

`cargo test -p <crate> --test <file>`, `cargo clippy -p <crate> --all-targets -- -D warnings`. Swift: `scripts/build-app.sh`
on the host, then `scripts/vm-run.sh 'ONLY="<states>" scripts/ui-test.sh'`; look at every new PNG before `APPROVE=1`.
Gate: `harness/agents/check` (a17/p10).

## 14. Changes since the plan

(Orchestrator appends deviations from closed beads here.)

- Tester hardening: §12 item 6 (clip.get caller check); §4 items 2–5 (`(?i)`, `^Allow `, `screen = false`
  for `pi`/`omp`/`crush`); a connection lost mid-upload toasts `paste failed · lost connection to <host>`.
- Caller checks (§12 item 6, supersedes "agent.report keeps trusting `$MMUX_PANE`"): `agent.report` is
  checked too. Rule: a process of the pane (session / tty / descendant of the pane shell), or the app's
  connection = not a process of any pane of this daemon (local) or no local process (QUIC); never a
  process of another pane, never a plugin. Peer start time re-checked on use (pid reuse). Limit: a
  same-user process outside every pane (cron, an escaped double-forked `setsid` child) still counts as
  the app for reports (it could write OSC 7501 to the pty anyway); `clip.get` has no such exception.
- `agent.configure` to a daemon without `caps::AGENTS_ICASE` (`agents-icase`): the app sends
  `agents_match::for_old_daemon(table)`: every `(?i)` pattern as its case variants (as written, lower,
  UPPER, Capitalized), as-written first, ≤ 16 per list; lists that lost variants → one warn toast + log.
- Paste: a stalled host (call timeout) toasts `paste failed · <host> isn't responding` (transport words at debug).
- Wayland proof: `paste_hard::linux_clipboard_bridge_real_wayland` (`MMUX_PASTE_WL`, run by
  `scripts/paste-wayland.sh`); no shim change needed.
- `scripts/ux-sweep.sh` kills its offscreen app on any exit (EXIT trap); `scripts/ux-sweep-trap-test.sh` proves it.

- Real CLIs (scripts/agents-real.sh, mock model API, no network): §4 screen rules gain "no match →
  idle" (blocked whose prompt went, `quiet_ms` after the last keys; working after a short draw at once, after 3 × `quiet_ms` of quiet
  otherwise), a trickle (< 256 B/s) with a blocked pattern on screen = blocked (any output under an unanswered
  screen prompt too; activity notes now carry the tail), Esc / Ctrl-C alone
  (`Obs::Interrupt`) + a quiet screen without a prompt → idle for any tier; `^` / `$` skip a dialog
  frame. §7 `per_pane_ms` is now the flap window (default 1000): back in the alerted state within it
  of leaving it = no new alert; a new prompt after leaving alerts again. `agent.report` from a process
  that doesn't descend from the named pane's program, for a pane not running the app, goes to the one
  pane that runs it (Codex's shared app-server keeps the first pane's `$MMUX_PANE`).

- Peer identity (§12 item 6): kernel identity instead of pid + start time where there is one
  (macOS audit-token pidversion, Linux ≥ 6.5 `SO_PEERPIDFD`; start time elsewhere). A pid reused
  between `connect()` and accept no longer passes for the peer. `peer.rs` is the only place that
  reads peer identity.
- Wire / behaviour since the plan, exactly as built:
  1. `AgentInfo.via: Option<String>` (additive, `skip_serializing_if = None`): the machine the agent
     runs on when it isn't this daemon's — the pane runs `ssh` / `mosh` / `et` to it; the destination
     as typed (`box`, not `dev@box:22`). Absent for local agents and from older daemons; clients treat
     absent as local. A remote agent's `cwd` is `None` (the pane's local cwd would mislead).
  2. OSC 7501 `ended=1` (`7501;state=<s>:app=<a>:ended=1`; `:` or `;` separate pairs): the agent's
     session ended → `Mark::AgentEnded` → the agent leaves the pane at once (like an `ended` report),
     only if the pane is live and has an agent. `state` must still be a valid state (no state → the
     sequence is dropped); older daemons read the same sequence as that `state`. `ended=0` or any other
     value = a plain status. tmux DCS passthrough (`ESC P tmux; …`, ESCs doubled) and screen DCS
     (`ESC P … ESC \`) wrappers are unwrapped.
  3. Tty hook fallback (`mmux agents report`): no `$MMUX_PANE`, or no daemon answered within the
     200 ms budget → OSC 7501 (with `:ended=1` for an `ended` report; app limited to
     `[A-Za-z0-9._-]`, else `agent`) written to `/dev/tty`, else to the tty of the nearest ancestor
     that has one (≤ 16 steps; `/proc/<pid>/fd/{0,1,2}` + `/proc/<pid>/stat`, else `ps -o tty=/ppid=`),
     DCS-wrapped for tmux (`$TMUX`) or screen (`$STY`). Through ssh it reaches the local pane, whose
     mmuxd reads it. `MMUX_AGENTS_TTY=0` turns it off. Still silent, exit 0.
  4. `mmux agents hooks install|uninstall|status [claude|codex] [--dry-run] [--tty] [--ssh HOST [--yes]]`:
     `--tty` installs dependency-free hook commands (POSIX `sh` `printf` of OSC 7501 to the agent's
     terminal, one command per event with the state in it, ending in `#mmux-agents` so status /
     uninstall find them; Claude Code `Notification` gets two groups by `notification_type` matcher);
     `--ssh HOST` = `--tty` on HOST over plain `ssh -T HOST sh -s` (`$MMUX_HOOKS_SSH` overrides
     `ssh`): reads the remote `$CLAUDE_CONFIG_DIR` / `$CODEX_HOME` files once, shows the diff, asks
     when stdin is a terminal (`--yes`: don't), writes back with the same merge / backup / symlink rules.
  5. `caps::AGENTS_ICASE = "agents-icase"`: the daemon understands a `(?i)` prefix on screen patterns.
     Without the cap the app sends `agents_match::for_old_daemon(table)` (see above).
  6. `Obs::Interrupt`: input that is exactly Esc (`0x1b`) or Ctrl-C (`0x03`) to a pane whose agent is
     working or blocked marks it interrupted (any tier). The next quiet screen (≥ `quiet_ms` since the
     last output, input no older than the interrupt − 500 ms) without a blocked pattern → idle, detail
     `interrupted`; any OSC / hook state clears the mark; it expires after 30 s.
  7. `[alerts] per_pane_ms` (default 1000) is the flap window, not a rate: a pane back in the state it
     last alerted for within `per_pane_ms` of leaving it doesn't alert again; after that (or a
     different state) it alerts.
  8. Report reroute (`Daemon::agent_report_pane`; only for a report with `app` and no `address`, after
     the caller check): if the app runs in other panes, the report goes to (1) the pane its hook
     `session` / thread id went to before, if that pane still runs the app; (2) with one app pane: the
     named pane if the reporter descends from its program or it runs the app, else that one pane
     (Codex's shared app-server keeps the first pane's `$MMUX_PANE`); the session is bound only when the
     report's `cwd` matches that pane's agent cwd and the pane has no session yet; (3) with several: the
     only one with no session bound yet, for a `SessionStart` with a session id; (4) the only one whose
     agent's cwd is the report's `cwd`; (5) else the most recently active of those (or of all), not
     remembered. Steps 3–4 bind the session. An app running nowhere → the named pane.
- Tests: in-process mmuxd tests give each daemon's panes their own `HOME` (`Config::pane_env`;
  empty for a real daemon): pane shells don't read the user's rc files or read / write (and wait
  ≤ 10 s on the lock of) the user's `~/.zsh_history`.

## 13. Decisions (orchestrator, settling the open questions)

1. Program table: the Mac pushes `[agents]` from config.toml; a host's `daemon.toml [agents]` overrides it key by key (the host owner has the last word).
2. Agent state does not depend on the bus ACL. It reaches the Mac as a control-protocol event (`agent.state`) on the existing connection. The bus copy (`agent.*` topics) is for hooks/plugins; the router gets a built-in, documented, user-deniable rule `* -> mac topic:agent.*`. The hooks installer doesn't touch relay.toml.
3. Codex: rely only on documented hooks (`notify`); everything else comes from OSC or the screen. Re-check the docs when a13 runs.
4. Screen patterns: generic built-ins only, plus app strings confirmed from public docs.
5. `mmux agents ls`: the app's aggregate when it answers, else each host directly.
6. Clipboard shim: never invents DISPLAY/WAYLAND_DISPLAY. Document the gap.
7. Codex path paste: confirm in p08/p10 from public docs. If it isn't supported, the toast says so.
8. Retention: 7 days or 512 MiB, as planned.
9. Nested ssh: toast only, as planned.
