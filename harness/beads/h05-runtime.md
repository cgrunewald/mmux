# runtime: Boa host, module loader, View lifecycle, timers, storage, net
Owns: `crates/mmux-herdr/src/js/`, `crates/mmux-herdr/tests/runtime.rs`
Deps: h01-interfaces

One Boa `Context` for all mods (CONTRACTS decision 1). Module loader resolves `herdr`, `gpui-kit`, `gpui-base` (synthetic
modules whose exports are registered by h06/h09 through a `register_native_module(name, builder)` API this bead provides),
relative `./x.js` (per mod dir, cached per source version), `fs/promises` (readdir, readFile, exists, stat; home-scoped).
- View lifecycle per copy: construct `default export` with props, `init(props, cx)`, `render(cx)`, `close(cx)` (250 ms budget).
  `cx`: `notify()` (throws during render), `timer.every/after`, `spawn(async cx=>…)`, `sleep(ms)`, `focus_handle()`, Task
  `{cancel,is_done}`; Context valid for one host call (stale → throws); AsyncContext invalid after reload.
- Event loop: host-driven `tick(now_ms)` runs due timers + Boa job queue; `next_wake_ms()`.
- Globals: `console` (→ Diag/log), `localStorage`/`sessionStorage` (per mod+props-hash, persisted), `process.env` (HOME etc.),
  `fetch` via `/usr/bin/curl` (Response `.json()/.text()/.ok/.status`), `globalThis` shared, global `window` object coexisting
  with imported `window()`. No setTimeout (undefined, as herdr).
- Hot reload: file watcher on mods/ → rebuild module graph, re-init copies, old tasks die at next cx use. JS errors → Diag with file:line.
Prove: `cargo test -p mmux-herdr --test runtime`: module graph with relative imports; shared globalThis between two mods;
timers order/cancel; stale cx throws; reload kills old timers; localStorage persists across Engine restarts; fetch against a local
`python3 -m http.server`-free TCP fixture (tokio listener); a JS exception reports the right line. Break the job-queue pump once.
