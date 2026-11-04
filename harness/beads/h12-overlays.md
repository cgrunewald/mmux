# overlays, toasts, host prompt/confirm
Owns: `crates/mmux-herdr/src/overlay.rs`, `crates/mmux-herdr/tests/overlay.rs`
Deps: h09-herdr-api, h08-events

`openOverlay(spec)`/`closeOverlay(id)`: kinds dialog (centered, dim backdrop, modal), popup (at pointer / `{x,y}` / mod.json
`at:"top"`+`offset`, closes on outside click), window (separate NSWindow request → `Effect` later; render as dialog for now);
`frame:"none"`, sizes ≤ 1 = share of window, `key`/`keep` (reuse/persist). mod.json `overlay` defaults. Toasts: `notify()` →
the layout's toast mod (or vendored `toast`) as a stacked overlay; host closes after `timeout` (default 5000 ms, our decision),
action runs its command. Host prompt/confirm: commands returning `NeedsInput` open the vendored `prompt`/`confirm` mods with
INVENTORY §2.3 props. Esc closes the top overlay.
Prove: `cargo test -p mmux-herdr --test overlay`: each kind's geometry, modal blocks clicks below, popup outside-click close, key reuse,
toast timeout + stacking + action, prompt fills a missing name then runs the command. Break modal blocking once.
