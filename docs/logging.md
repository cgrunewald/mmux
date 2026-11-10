# Logging

Every mmux process logs through one module (`crates/mmux-log`): JSON lines in one directory
per machine, a human stderr where there always was one, redaction before anything is written,
a level you can change while it runs, and `mmux logs` to read it all.

```text
 tracing event ─► filter ($MMUX_LOG; `mmux logs level` changes it live)
                   ├─► stderr: human text, ANSI only on a terminal   (mmuxd; others only with $MMUX_LOG)
                   └─► ~/.local/state/mmux/logs/<component>.jsonl      (redacted, rotated 10 MB × 5)
 panic ──────────► an `error` record with the backtrace, written before the process dies
 Swift ──────────► mmux_log() ─► app.jsonl (target `swift`, field `category`)
```

## 1. Where logs live

| Component | Process | File | Default level | stderr |
| --- | --- | --- | --- | --- |
| `mmuxd` | `mmuxd serve` / `mmux daemon serve` | `mmuxd.jsonl` | info | human (as before) |
| `app` | the Mac app: Rust core + Swift | `app.jsonl` | info | only with `MMUX_LOG` |
| `cli` | every `mmux …` command (and `mmuxd bridge`, `open`, `signal`) | `cli.jsonl` | warn (`-v`: debug) | only with `MMUX_LOG` |
| `relay` | `mmux relay [run]`, `mmux hub run` | `relay.jsonl` | info | only with `MMUX_LOG` |

- Directory: `$MMUX_LOG_DIR`, else `$XDG_STATE_HOME/mmux/logs`, else `~/.local/state/mmux/logs`.
  `mmux logs path` prints it with each component's files and sizes.
- Directory `0700`, files `0600`. Nothing is created until the first record.
- `~/.local/state/mmux/mmuxd.log` stays: it is the daemonized daemon's stderr (plain text, no
  ANSI codes now). Past 10 MB it moves to `mmuxd.log.1` at the next daemon start.
- The CLI's user-facing messages (`mmux apps: …`) are unchanged; `cli.jsonl` only gets the
  `tracing` warnings and errors of the libraries underneath.

## 2. Records

One JSON object per line:

```json
{"ts":"2026-12-09T16:44:01.123Z","level":"warn","component":"mmuxd","target":"mmuxd::apps::jobs",
 "msg":"job late","pid":4242,"node":"forge","version":"0.2.0",
 "app":"backup","role":"nightly","session":"s1","spans":"job:run"}
```

| Field | Meaning |
| --- | --- |
| `ts` | RFC 3339 UTC, milliseconds, fixed width (string order = time order) |
| `level` | `trace` `debug` `info` `warn` `error` |
| `component` | `mmuxd` `app` `cli` `relay` |
| `target` | the Rust module (`mmuxd::apps::jobs`), `swift` for Swift records, `panic` for panics |
| `msg` | the message, redacted |
| `pid`, `node`, `version` | process id; fleet node name (mmuxd), else the short host name; mmux version |
| span + event fields | flattened, outer span first, inner wins: `session`, `pane`, `host`, `node`, `app`, `role`, `hook`, `req`, … |
| `spans` | the span names, root first (`hook:req`) |
| `field.<k>` | an event field whose name clashes with a key above |
| `category` | Swift records: `launch`, `ui`, `sheet`, `keychain`, `herdr`, … |
| `location`, `thread`, `backtrace` | panic records |

## 3. Levels

- At start: `MMUX_LOG` (EnvFilter syntax), e.g. `MMUX_LOG=debug`, `MMUX_LOG=info,mmuxd::apps=trace,mmux_relay=debug`.
  Unset: the component default above.
- While running, no restart:

  ```sh
  mmux logs level                      # show: "mmuxd: info", "app: info"
  mmux logs level debug                # the daemon and the app (if it runs): "mmuxd: info -> debug"
  mmux logs level 'info,mmuxd::net=trace' --daemon
  mmux logs level warn --app
  ```

  The daemon serves `logs.level{filter?}` on its control socket (the user only; plugins and app
  sinks are refused); the app serves ctl `log-level{filter?}` and the FFI `mmux_log_set_filter`.
  A bad filter is refused and the old one stays. A change is logged (`log filter changed`,
  target `mmux_log`) when the new filter lets info through.
- The filter applies to stderr and the file alike.

## 4. Rotation

Per component: `<c>.jsonl` (live), `<c>.jsonl.1` (newest rotated) … `<c>.jsonl.4`. A file rotates
before a line would take it past 10 MB; the oldest is dropped. Several processes may share a file
(two CLI runs): each line is one `O_APPEND` write and rotation is serialised with `flock` and
re-checked against the path's inode, so one rotation happens and every writer follows it.
`MMUX_LOG_MAX_BYTES` and `MMUX_LOG_FILES` override the size and count; `MMUX_LOG_FILE=0` turns the
file off.

## 5. Redaction

Applied to every message and string field before any sink sees it (stderr included):

1. Secret values handed to apps on this machine (`mmuxd` `Secrets`, the same values scheduled
   jobs redact from their output) are replaced by `***` wherever they appear (values ≥ 4 bytes).
2. Patterns: `Authorization:` / `Cookie:` header values, `Bearer …` / `Basic …`, `token=…`,
   `password=…`, `secret: …`, `api_key=…`, `"password": "…"` in JSON, OTP codes
   (`otp 123456`), and well-known token shapes (`ghp_…`, `github_pat_…`, `sk-…`, `xox?-…`, `AKIA…`).
3. A field named like a secret (`password`, `token`, `secret`, `authorization`, `otp`, `cookie`,
   `*_token`, `*_key`, …) is always `***`.

Never log an environment wholesale; log the variable names you need.

## 6. Panics

`mmuxd`, the app core and the CLI install a panic hook: the panic's message, location, thread
and a forced backtrace go to the file synchronously, then the previous hook runs (stderr as
before). Find them with `mmux logs --target panic` or `mmux logs --grep 'panic:'`.

## 7. `mmux logs`

```text
mmux logs [mmuxd|app|cli|relay …] [-f] [--since 10m|2h|1d|ISO] [--until …] [--level L]
          [--grep REGEX] [--target T] [-n N] [--json] [--color|--no-color]
mmux logs path
mmux logs level [FILTER] [--daemon|--app]
mmux logs bundle [-o FILE]
mmux logs … --node N | --all-nodes              other machines (§8)
```

- Reads every component (or the ones named), live and rotated files, merged by time.
- Default: the last 200 records; `-n 0` = all; `--since` / `--until` = everything in range.
- `--since` / `--until`: `30s`, `10m`, `2h`, `1d`, `1w` back from now, an RFC 3339 time
  (`2026-12-09T09:44:00-07:00`), or a local date/time (`2026-12-09 09:44`).
- `--level warn` = warn and error. `--target mmuxd::apps` matches that module and its children.
  `--grep` is a regex over the message and string field values.
- `-f` follows: new records as they are written, across rotations, nothing twice.
- Output: `12-09 09:44:01.123  WARN mmuxd mmuxd::apps: job late  app=backup role=nightly`
  (local time; colours on a terminal), or the records as JSON lines with `--json`.
- `bundle`: a `.tar.gz` (`0600`) for a bug report: `logs/` (every `*.jsonl*`), `state/mmuxd.log*`,
  `version.txt`, `net-status.json` (from the local daemon), `daemon-filter.txt`, `hosts.txt`,
  `config.toml` and `daemon.toml` with secret-named values masked, `os.txt`. Default name
  `mmux-logs-<node>-<time>.tar.gz` in the current directory.

## 8. Other machines (`--node`, `--all-nodes`)

```text
mmux logs [component…] --node forge[,atlas…] [-f] [filters…]   one or more machines, merged by time
mmux logs [component…] --all-nodes [-f] [filters…]             every config.toml host + the fleet roster + this machine
mmux logs level [FILTER] --node forge                           read / change forge's daemon filter
mmux logs bundle --node forge [-o FILE]                         forge's bundle, built there, fetched here
```

- Lines from several machines start with `[node] ` (`[local]` = this machine's own files);
  `--json` adds nothing: every record already carries its `node`.
- A machine that does not answer is reported on stderr and the others still print (exit != 0).
- Each machine's daemon serves three methods, the same ones the CLI uses locally:

| Method (bus topic) | Params → reply |
| --- | --- |
| `logs.read` (`mmux.logs.read`) | `{filter, n}` → newest `n` (`truncated` if they would not fit) · `{filter, from_start}` / `{filter, cursor}` → the next page (`more`) · `{filter, cursor, wait_ms ≤ 5000}` → long poll. Every reply: `{records, cursor, more, node, host_id, hostname}`, at most 500 records and half a bus message |
| `logs.level` (`mmux.logs.level`) | `{filter?}` → `{filter, previous?, node}` (the daemon's filter only; the app's goes over its ctl socket) |
| `logs.bundle` (`mmux.logs.bundle`) | `{op: create}` → `{id, size, sha256}` · `{op: chunk, id, offset}` → `{data (base64, ≤ 96 KiB), len, eof, size}` · `{op: delete, id}`. Bundles live in `<state>/bundles/` and expire after 15 min |

- Follow = one long poll per machine: no stream to leak, nothing buffered on the remote side
  (backpressure is the poll itself), and a disconnect cancels nothing because nothing was
  open. A machine that drops out is retried with back-off and reports `back` when it returns.
- Ranges (`--since` / `--until`, `-n 0`) are paged by cursor, so any range fits the bus limit.

### Trust model

```text
 mmux logs --node forge
   ├─ config.toml host forge ── ssh / connector ── `mmux daemon bridge` ── forge's socket
   │     same user on forge (whoever can ssh in could read the files anyway)
   └─ else the bus: local daemon ── relay / hubs ── forge's daemon ── ControlSink
         a signed fleet message from the roster's control node only; app messages refused
```

1. Direct (config.toml hosts): the daemon socket is the user's own (`0600`); reaching it needs the
   same ssh access that already reads `~/.local/state/mmux/logs` on that machine.
2. Bus: `mmux.logs.*` go through the control sink, like `mmux.app.logs` (`apps logs --node`):
   the sender must be the fleet's control node (`mmux fleet docs`), signed with its roster key.
   Other roster machines and strangers get `PermissionDenied` (`denied`); app messages
   (`msg.app` set) never reach it, whoever sends them.
3. What leaves the machine is what the files hold: redacted on write (§5). A bundle's
   `config.toml` / `daemon.toml` are masked again when built.

## 9. Swift

`CoreLog.bootstrap()` (MmuxCore wrapper of `mmux_log_init`) runs first in
`applicationDidFinishLaunching`; `Log.info/warn/error(category, message)` (MmuxUI `Log`) sends
records through `mmux_log`. `warn` and `error` are also echoed to stderr as `mmux: <message>`,
as the app printed before. Fixture runs log into their temp data dir, never the user's.

## 10. Debugging recipes

| Question | Command |
| --- | --- |
| What went wrong in the last 10 minutes? | `mmux logs --since 10m --level warn` |
| Watch the daemon while reproducing | `mmux logs level debug --daemon; mmux logs mmuxd -f` (then `mmux logs level info`) |
| One module, verbose | `mmux logs level 'info,mmuxd::apps::jobs=trace' --daemon` |
| One session / pane / app | `mmux logs --grep <session-id>` or `--json \| jq 'select(.app=="backup")'` |
| Did anything panic? | `mmux logs --target panic -n 0` |
| App UI errors | `mmux logs app --level warn` |
| Connect problems from the CLI | `mmux -v ls forge; mmux logs cli -n 50` |
| Send a bug report | `mmux logs bundle` and attach the file |
| What is forge doing? | `mmux logs --node forge --since 10m --level warn` |
| Watch the whole fleet | `mmux logs --all-nodes -f --level warn` |
| Debug forge's daemon | `mmux logs level debug --node forge; mmux logs mmuxd --node forge -f` |
| Bug report from forge | `mmux logs bundle --node forge` |
