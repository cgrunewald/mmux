# Fuzzing the extension surface

mmux runs code and config it did not write: JS key bindings and hooks, herdr layouts / mods / themes, fleet
apps and their scheduled jobs, plugins, lifecycle hooks and relay bus hooks. A bad or hostile one must fail
**alone**, visibly, and in bounded time. Two layers check that:

1. **Misbehaving-extension suites** (stable Rust, every `cargo test` / CI run, ~25 s): a curated hostile corpus
   plus proptest properties against the real engines and process runners.
2. **Coverage-guided fuzzing** (`fuzz/`, cargo-fuzz on nightly; nightly GitHub workflow, never on PRs).

```text
 extension input ──► parser / engine / process runner ──► Ok | Diag | Outcome::Error | Killed | Timeout
                        │                                     (toast, log, status: surfaced, not silent)
                        └── invariants: no panic, no abort, bounded CPU/time/output, others keep working,
                                        the next run works
```

## Invariants

1. **No panic, no abort** on any input. `catch_unwind` is not a fix: the input must not panic.
2. **Bounded**: CPU (`[js] budget_ms`, the 10M loop-iteration backstop), wall time (hook / job / plugin
   timeouts), output (capture caps), recursion (Boa's 512-frame limit, the nesting guard, bounded JS→JSON).
3. **Surfaced**: a failure is an error the user sees (toast, diag, `mmux hooks` / `apps` status, log), never
   silence.
4. **Isolated**: other extensions and the session keep working; the next run works (a killed / cancelled JS
   run rebuilds its context).

## Surface map

| # | surface | entry points | suite (stable) | fuzz target |
| - | ------- | ------------ | -------------- | ----------- |
| 1 | JS bindings / `mmux js` / hook `js` | `mmux_js::Engine` (`engine.rs`, `natives.rs`, `prelude.js`) | `crates/mmux-js/tests/misbehaving.rs` | `js_eval` |
| 2 | herdr mods | `js::runtime`, `js::loader`, `js::realms`, `check::load_check` (60 frames) | `crates/mmux-herdr/tests/misbehaving.rs`, `tests/realms.rs` | `herdr_mod` |
| 2 | herdr layouts | `formats::layout`, layout engine | (existing `tests/layout.rs`) | `herdr_layout` |
| 2 | herdr themes / settings / mod.json | `formats::{theme, settings, modjson, json}` | (existing `tests/formats.rs`) | `herdr_theme` |
| 2 | herdr keys.json / programs.json | `formats::{keys, programs}` | (existing) | `herdr_keys`, `herdr_programs` |
| 2 | mod audit scanner | `audit::scan` | obfuscation corpus in `misbehaving.rs` | `audit_scan` (+ bypass property) |
| 3 | plugin manifests | `mmux_plugin_host::manifest`, `policy` | (existing) | `plugin_manifest` |
| 3 | plugin processes | `framing`, `jsonrpc::Message`, `host.rs` | `crates/mmux-plugin-host/tests/hostile.rs` + existing crash / hang / hog tests | `plugin_frames` |
| 4 | app manifests + scheduled jobs | `mmux_fleet::{manifest, schedule, placement, consent}` | (existing `tests/manifest.rs`, `schedule.rs`) | `app_manifest` |
| 4 | app SDK socket | `mmuxd::apps::appsock::read_frame`, `method_meta`, `need_for`, scopes | (existing `apps_appsock.rs`: rate, conns, in-flight caps) | `appsock_frames` |
| 4 | app / job processes | `apps/supervisor.rs`, `jobs.rs`, `jobruns.rs` | existing `apps_supervisor.rs` (crash-loop backoff, SIGTERM ignored, log caps, memory limit) and `jobs.rs` tests (output cap, overlap) | — |
| 5 | lifecycle hooks | `mmux_model::hooks`, `config::parse_config`, `expr` | (existing `tests/hooks.rs`) | `hook_config` |
| 5 | hook processes | `mmux_core::hookproc::run` | `crates/mmux-core/tests/hookproc_hostile.rs` | — |
| 6 | config keys / when-expressions | `keys`, `command::parse_chain`, `expr`, `keymap::compile` | (existing) | `config_keys` |
| 6 | relay bus hooks | `mmuxd::hooks::{HookManifest, parse_reply, safe_rel_path}` | (existing `mmuxd/tests/hooks.rs`) | `relay_hook` |

## Run the fuzzers

```sh
cargo install cargo-fuzz                      # once
fuzz/seed.sh                                  # corpora from fixtures, templates, skins, docs (gitignored)
cargo +nightly fuzz list --fuzz-dir fuzz
cargo +nightly fuzz run --fuzz-dir fuzz js_eval -- -dict=fuzz/dict/js_eval.dict -max_total_time=600 -timeout=60 -rss_limit_mb=4096
```

Every target: `fuzz/fuzz_targets/<target>.rs`; dictionaries `fuzz/dict/<target>.dict`; committed minimized
crash inputs `fuzz/regressions/<target>/` (seed.sh adds them to the corpus). The package has its own
`[workspace]` (and the same `boa_ast` patch as the root) so libFuzzer never enters the workspace build or the
shipped binaries. Fuzz with a temp `HOME` (the targets only write temp dirs).

Nightly CI: `.github/workflows/fuzz.yml` (cron 2:17 AM MST + `workflow_dispatch` with `seconds` / `targets`)
builds once, runs each target 5 min, uploads `fuzz-crash-<target>` artifacts on failure.

## Triage a crash

1. Reproduce: `cargo +nightly fuzz run --fuzz-dir fuzz <target> fuzz/artifacts/<target>/crash-…`
   (`fmt` prints a structured input: `cargo +nightly fuzz fmt --fuzz-dir fuzz <target> <file>`).
2. Minimize: `cargo +nightly fuzz tmin --fuzz-dir fuzz <target> <file>`.
3. Fix the real code (no `catch_unwind`, no special-casing the input). If the fix is large or risky, write it
   up instead (see Known limits).
4. Regression: copy the minimized input to `fuzz/regressions/<target>/<short-name>` and add a deterministic
   test with the same input to the crate's `tests/misbehaving.rs` (or the closest test file).

## Add a target

1. `fuzz/fuzz_targets/<name>.rs` (`#![no_main]`, `fuzz_target!`); structured input via `arbitrary` when raw
   bytes rarely reach the interesting code (`js_eval`, `herdr_mod`, `audit_scan`).
2. A `[[bin]]` in `fuzz/Cargo.toml`; seeds in `fuzz/seed.sh`; a dictionary symlink in `fuzz/dict/`.
3. The workflow picks it up from `cargo fuzz list`.

## Findings (Dec 2026)

| # | input | symptom | fix | regression |
| - | ----- | ------- | --- | ---------- |
| F1 | JS source nested ~60 deep (`((((…1))))`, `!!!!…`, `a=>a=>…`, `f()()()…`, `if…else if…`) in a key binding, `mmux js`, a hook or a herdr mod | Boa's parser / compiler recurses natively (~29 KiB per `(`): stack overflow **aborts the app** | `mmux_js::nesting` guard before every Boa parse (mmux-js, herdr loader, audit scanner); JS thread stack 64 MiB | `misbehaving.rs` (both crates), `nesting` unit tests |
| F2 | a snippet returning / passing a deep object (`{a:{a:…}}` ×10⁵) or a huge sparse array (`a.length = 2**32-1`) | Boa `JsValue::to_json` recursion overflow (abort) / 128 GiB pre-allocation | `mmux_js::json::to_json`: depth ≤ 128, ≤ 1M values, cycles → catchable errors (mmux-js + every herdr `to_json`) | `misbehaving.rs` corpus |
| F3 | `arr.sort(() => Math.random() - 0.5)` (the shuffle idiom), typed-array sort, `toSorted`, a random `toString` | Boa sorts with `slice::sort_by`, which **panics** on a non-total order: JS thread dead, every later run hangs; herdr engine dead | `builtins.js`: a stable JS merge sort with spec SortCompare installed in both engines | `sort_semantics`, corpus |
| F4 | many key presses while a snippet spins at top level | `MAX_QUEUED` only enforced after the spin: unbounded queue of budget-long runs | count waiting runs at submit; refuse `busy` past 16 | `queue_overflow_is_refused_not_dropped` |
| F5 | a herdr mod with `while (true) {}` (top level, `render`, a handler) | no loop limit in the herdr realm: the engine thread spins forever | loop-iteration backstop (10M per frame) like mmux-js | `bad_renders_fail_alone`, `spinning_top_level_fails_the_load` |
| F6 | `config_keys`: a key spec of one multi-byte char (`ō`) in config.toml | byte slice mid-char: **panic** while loading the config | char-wise `+` check in `keys::split_chord` | `tests/keys.rs::multibyte_keys_do_not_panic`, `fuzz/regressions/config_keys/` |
| F7 | `js_eval`: `a.length = 2**32-1; mmux.sleep(a)` (any API that stringifies an argument, or `String(a)`) | Boa's native `join` reserves 64 GiB up front: **abort** (OOM); a deep `[[[…]]]` recursed natively | JS `Array.prototype.join` in `builtins.js` (chunked; 1 GiB separator cap; cycles → `""`): loop / recursion limits apply | `misbehaving.rs` corpus + `sort_semantics`, `fuzz/regressions/js_eval/` |
| F8 | `plugin_manifest`: `activation = ["command:*a*a*a…b"]` | exponential backtracking in `policy::glob` on every trigger: host CPU hang (>70 s per match) | linear wildcard matcher (same fix in `mmux-fleetctl` stage ignore globs) | `policy::globs`, `stage::globs_are_linear`, `fuzz/regressions/plugin_manifest/` |
| F9 | `js_eval`: `a.length = 2**32-1; JSON.stringify(a)` (or `console.log(a)`, which stringifies) | Boa's native `JSON.stringify` reserves 96 GiB up front: **abort**; a 10⁵-deep object recursed natively | `json.js`: `JSON.stringify` in JS (spec SerializeJSONProperty; strings / numbers to the native one), mmux-js contexts only (~7x slower on MB-sized values: not installed for herdr mods) | `misbehaving.rs` corpus + `sort_semantics`, `fuzz/regressions/js_eval/sparse-stringify` |
| F10 | `js_eval`: `" ".repeat(2**28)` (`padStart(1e9)` the same) | Boa builds it through ~24 bytes per char: 6 GiB, **abort** | `repeat` / `padStart` / `padEnd` wrappers in `builtins.js` refuse results over 2^25 chars (`RangeError`) | corpus + `sort_semantics`, `fuzz/regressions/js_eval/repeat-2-28` |
| S1 | `const { ["ex" + "ec"]: e } = herdr; e(…)`, `const { ...r } = herdr` | **audit scanner bypass**: no finding | opaque destructuring of a namespace is not an alias → reported `dynamic` | `scanner_flags_obfuscated_exec` |
| S2 | `(() => {}).constructor("…")()`, `[].constructor.constructor(…)` | **audit scanner bypass**: the Function constructor (which can `import("herdr")`) with no finding | `x.constructor` reads are `dynamic` (except `.constructor.name` / `.prototype`) | `scanner_flags_obfuscated_exec` |

| F11 | a mod patches `Array.prototype.map`, `JSON.stringify`, `Object.defineProperty`, `Function.prototype.apply`, `herdr.exec` or the Context prototype, or sets `globalThis.x` | one realm for all mods: the patch runs inside every other mod's (and the host prelude's) calls, attributed to that mod by the gate (confused deputy); globals leak between mods | a realm per bundle (`js/realms.rs`: mmux's seeded mods share one, each approvals-store bundle one, any other mod its own; built-ins and host globals re-installed per realm, cross-realm `instanceof` bridged) + host-realm lockdown before the first mod runs (`js/lockdown.js`: intrinsics, global object, prelude / kit / `herdr` exports deep-frozen; SES-style override enablements) | `tests/realms.rs` |
| S3 | `f["constr" + "uctor"]`, `` f[`con${"structor"}`] ``, `f[["con","structor"].join("")]`, `const k = …; f[k]`, `{ constructor: C } = f` | **audit scanner bypass**: the Function constructor with no finding | constant folder for keys (`+`, templates, `const`, `.join` / `.split` / `.reverse` / `.concat` / case, `String.fromCharCode`); a key folding to `constructor` / `__proto__` / `prototype`, any unfoldable key on a function or class, and a `constructor` destructuring key are `dynamic` | `scanner_flags_computed_constructor_keys`, `scanner_keeps_ordinary_computed_keys_quiet`, `audit_scan` `Ctor` recipes |

S1 / S2 / S3 are review bypasses, not capability escalations: approvals record the kinds the scan found, and the
runtime gate denies any other kind (`exec` from an unapproved-for-exec mod is refused at the call).

## Known limits (not fixed here)

- **Boa memory is unbounded**: `s += s` ×31 allocates 4 GiB in < 0.5 s (`repeat` / `padStart` / `padEnd` are
  capped at 2^25 chars, F10; concatenation, `Array(n).fill`, typed arrays are not). The CPU
  budget is checked between VM steps, so one long builtin call is not interrupted (`new Array(1e8).fill(0)`
  9 s, uninterruptible). herdr mods keep Boa's native `JSON.stringify` (F9 is fixed for mmux-js only). Needs Boa support (heap limit,
  interruptible builtins) or JS out of process.
- **JS called from a builtin escapes the budget and Esc (open, high)**: Boa checks the budget only in the
  top-level run loop; a callback a builtin calls (`map` / `forEach` / `reduce` / `.call` / a getter /
  `toString` / `replace(re, fn)` …) runs in a nested VM loop that is bounded only by the 10M loop-iteration
  limit *per call*. `[...Array(1e4)].map(() => { for (let i = 0; i < 9e6; i++); })` runs ~15 min with Esc
  ignored (`cancel_run` returns true, nothing stops), and larger arrays effectively forever: the JS thread is
  wedged and every later binding gets `busy`. Same in the herdr engine. Needs an interrupt hook in Boa
  (budget / cancel in nested runs) or JS out of process; replacing every callback-taking builtin with JS is
  not a complete fix. Until then `js_eval` can stop on `js run did not end after cancel`: check whether the
  input is this class (a long loop inside a callback) before treating it as new.
- **Native recursion at run time**: `flat(Infinity)` of a 10⁴-deep value (and `JSON.stringify` in herdr mods),
  a 10⁵-long prototype or Proxy chain, `eval` / `new Function` of deeply nested source: Boa recurses natively
  (no limit) and overflows the stack (abort). The 64 MiB JS stack raises the bar; a real fix is in Boa.
- **Realms are per bundle, not per mod** (F11): mods of one bundle share built-ins and globals (mmux's own
  `files` / `changes` share a `globalThis` cache this way). Host objects a mod gets (herdr data, elements, the
  Context) are frozen-prototype objects of the host realm: assigning a read-only inherited name on one (other
  than the `toString` / `constructor` / `message` / `name` enablements) throws in strict code, and
  `x.constructor === Object` is false for them (`instanceof` works: bridged).
- **Warm JS context** (by design): a binding that patches built-ins changes later bindings until the context
  is rebuilt (config reload, a killed / cancelled run).
- Plugins: no in-flight / rate cap on plugin → host requests (each spawns a task); the app socket has both.
- `hookproc`: background children a hook leaves running after a *normal* exit keep running (intended: hooks may
  start daemons); a child that leaves the process group escapes a timeout kill.
- The audit scanner is static analysis of JS: a key it cannot fold on a value it does not know is a function
  (`obj[await fetchKey()]`) is not flagged (S3 covers literals, folds and function / class targets). The
  runtime gate is the enforcement.
