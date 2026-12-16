# fleet-health

Every machine reports its health; one board keeps the newest report per machine; the Mac shows a
status item (`4 up · 1 stale`), a web panel with a table of machines, and a notification when a
machine stops reporting. A small reference app for `every` placement, signals with idempotency
keys, fleet KV and the UI contributions (harness/apps/CONTRACTS.md §7.4, §9.5, §12.2).

```text
 reporter (every machine) ──signal health.report, key per (node, interval)──► board (one machine)
                                                                               │ fleet KV node/<name>
 Mac status item ─ app.ui.request health.summary (30 s) ──────────────────────►│ "4 up · 1 stale"
 Mac web panel   ─ mmux.app.request('board', 'health.get') (5 s) ─────────────►│ every row
 Mac            ◄─ signal health.alert, key per (node, minute it went stale) ───┘ re-sent each check for 5 min
 board ─ signal health.tick ─► every reporter (the panel's Refresh: report now)
```

| file | what |
| --- | --- |
| `app.toml` | roles `reporter` (`every = true`) and `board` (`count = 1`, `kv = true`, `failover = "control"`), `[talk]`, `[ui]`, `[config]` |
| `reporter.mjs` | every `report_every`: `os.loadavg()`, memory, `fs.statfs(disk_path)` → `health.report` to `role:fleet-health/board` |
| `board.mjs` | rows in memory + fleet KV `node/<name>`; serves `health.get` / `health.summary`; alerts the Mac |
| `lib.mjs` | the pure parts: keys, staleness, summary text, alerts, row parsing |
| `web/index.html`, `web/board.js` | the panel: a table of machines, every 5 s and on `mmux:theme`; no external assets |
| `vendor/mmux-app-sdk.mjs` | the TypeScript SDK, vendored (below) |
| `test/` | `run.sh`: `node --test` of `lib.mjs` + the app on the fake fleet (not shipped: `.mmuxignore`) |

## Config

| key | default | |
| --- | --- | --- |
| `report_every` | `"15s"` | how often each reporter sends; also the report key's window |
| `check_every` | `"10s"` | how often the board looks for stale machines |
| `stale_after_s` | `60` | no report for this long (board's clock) → stale |
| `disk_path` | `"/"` | the filesystem whose free space is reported |

Keys: a report carries `r:<node>:<interval>`, so any re-send of the same interval's report is
dropped by the board's daemon (CONTRACTS §6.4). The board re-sends a stale machine's alert on every
check for 5 minutes (the Mac may be away; plain signals are not stored), always with
`a:<node>:<minute it went stale>`, so the Mac's daemon delivers one alert per episode.

## Install and develop

```sh
mmux apps install apps/fleet-health          # consent plan, then push to every machine
mmux apps status fleet-health
mmux apps logs fleet-health/board -f
mmux apps dev apps/fleet-health --on atlas   # re-push on change, stream logs
```

Tests:

```sh
apps/fleet-health/test/run.sh                # node --test test/*.test.mjs, then the fake fleet
node --test apps/fleet-health/test/*.test.mjs
```

`run.sh` builds `test/` (a crate outside the workspace, `[workspace]` empty) with the workspace's
`Cargo.lock` and `CARGO_TARGET_DIR=<repo>/target`, then runs it under a temp `HOME`/`XDG_*`: the
design topology (mac, omarchy, atlas, beads-hub, devbox-7), the app installed through the real
controller with `[config]` shrunk (1 s reports, 500 ms checks, stale after 4 s), and checks a
reporter on every machine, 5 rows within 40 s, the summary text, and that stopping devbox-7's
reporter gives `4 up · 1 stale` with exactly one `health.alert` at the Mac.

## Vendored SDK

`vendor/mmux-app-sdk.mjs` is `sdk/app-ts/dist/index.js` copied unchanged (only `node:` imports):

```
sha256 bba4334a288fdc69bfcf43c10fa9f169ee1fcfb234245d8b5fe2d4d2fb77a957
```

To update: `cp sdk/app-ts/dist/index.js apps/fleet-health/vendor/mmux-app-sdk.mjs`, then put the
new `shasum -a 256` here.
