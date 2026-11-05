# paste model: [paste] config, path quoting, agent-aware decision, progress toasts
Owns: `crates/mmux-model/src/paste.rs`, `crates/mmux-model/tests/paste.rs`
Deps: p01-paste-interfaces, a08-model

Contract: §11 items 1–4, §8 (`toast.paste:<n>`), §6 (`AgentsModel` app lookup).

Goal: pure decisions.
1. `PasteConfig` parse with diagnostics (`enabled`, `max_edge`, `clipboard_bridge`, `agent_ctrl_v`, `keep_days` warn "set in daemon.toml").
2. `quote_path(p)`: unchanged when `[A-Za-z0-9._/~+-]` only, else single-quoted with `'\''` escaping; `paste_text(paths)` joins with spaces, no trailing newline.
3. `decide(target{agent_app, foreground, host_is_local, host_has_files, host_os}) -> PasteMode{Path | CtrlV | Refuse(msg)}` + `warn: Option<String>` (ssh/mosh/et foreground → "path is on <host>, the pane runs ssh").
4. Progress: `Intent::PasteProgress` → one toast per paste id, text `Uploading 2 images to atlas · 63%`, replaced in place, error level on failure, gone 2 s after done; shown only for ≥ 512 KiB total or > 400 ms.

Prove: `cargo test -p mmux-model --test paste`: quoting table (spaces, quotes, unicode, `$`), decide table (claude/codex/vim/ssh/no-files cap/local), toast lifecycle with `Intent::Tick`, config diagnostics. Break: let `quote_path` skip escaping `'`; the quoting table must fail. Restore.

Done: green, clippy clean.
