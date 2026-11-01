# Wave 4a — mmux-model: pure app logic (tasks Q2 Q3 Q4 K1 K2 K4 K5(logic) T1 and the pure parts of Q1, I3, G8, Z2)
Own: crates/mmux-model (new, NO I/O, no tokio; pure deterministic logic + serde types). mmux-core will depend on it
and re-export it; mmux-core's I/O side is being built by another agent — don't touch crates/mmux-core.
Spec: §4 Data model (app-side Workspace/Tab/LayoutNode), §11 Mac app (split table, FFI surface, key event flow,
Layout card, Inspector model), §12 UX (rules — e.g. what view models must expose), §13 Keybindings & config (ALL of it:
herdr form + aerospace form, modes, prefix + timeout + double-prefix literal, sequences, ranges, `when` expressions,
passthrough incl "all-but-cmd", conflict detection with file:line, last-good config on reload, which-key model,
palette w/ bindings + key-sequence lookup + recents/frequency, ⌃S . repeat, nested-mux rule for herdr/tmux/zellij/
screen, ⌘ alternates; command language table; herdr alias table; Color & themes: graphite/dracula/nightfall/paper,
named color sets incl 16 ANSI + machine palette, Ghostty theme file import, [hosts.X] color, auto light/dark),
§14 (element ids/roles/labels; hit-testing from frames; `find` query syntax; `wait --for` expression evaluation
reuses the `when` language).
Look at the user's real herdr keybinding config for the defaults: ~/.config/herdr/config.toml ([keys] section) and
aerospace ~/.aerospace.toml (mode/binding style). Those are config files, fine to read. Default keymap = herdr config
semantics (prefix ctrl+s; ctrl+alt+hjkl focus; ctrl+alt+1..9 workspaces; ctrl+alt+t new tab etc.) + spec defaults.
Build:
1. Store: `AppState` + `Intent` enum + `reduce(&mut AppState, Intent) -> Vec<Effect>` (effects = requests for the
   I/O layer: SpawnPane{host,..}, SendInput{pane,bytes}, Resize{pane,cols,rows}, OpenResource, RunShell, Notify…).
   `StateDiff` / view-model snapshot generation for Swift (serde): windows → workspaces → tabs → layout rects (from
   viewport + cell size), focus, mode, pending prefix + which-key entries, status bar model, sidebar rows (status
   glyph, name, branch, host dots w/ colors, latency), inspector tabs model (follow-focus/pinned), palette results,
   toasts, ghost-pointer/"driving" state, connect-sheet model (steps, prompt), theme tokens.
2. Layout: split tree with ratios; rects (cells + points); directional focus/move/swap/join-with; zoom; balance; resize
   (smart & directional); close collapses; drag-split intent; serialization.
3. Commands: parser (clap or hand-written) for the full command table + herdr aliases; executor = Intent producer;
   chains; `mmux keys --list` style registry export (name, args, default bindings, description).
4. Config: TOML schema for everything above (+ [ui], [hooks], [ctl], [restore] (parse only), [hosts], [connectors]
   pass-through as raw tables for the conn layer), diagnostics with file:line:col, `check` API, merge defaults.
5. Keymap engine exactly per §13 rules; input = KeyEvent{keycode, chars, mods, repeat}; output = Consumed(commands) |
   Passthrough | Pending(which-key) ; timeout handled via explicit `tick(now)`.
6. Themes: 4 built-ins matching docs/mocks.html CSS variables (read docs/mocks.html theme blocks for exact hex),
   Ghostty theme parser (key = value; palette = N=#hex; background/foreground/cursor-color/selection-*), per-host color
   assignment stable by host_id from machine palette, auto light/dark.
7. Element tree: ids/roles/labels from the view model; `frames` ingestion; hit-test; find query (`role:tab label~=x`,
   `id:pane:*`, text); marks labels.
8. `when`/`wait` expression language: parser + evaluator over a context trait.
TESTS (lots; this crate is the app's brain and must be bulletproof): keymap scenarios (each spec rule), config
diagnostics goldens, geometry (directional focus on tricky layouts), command parsing for every command, theme parsing,
element hit-testing, expression eval, property tests for layout invariants (rects tile the viewport, no overlap, min size).
Proof files: docs/proof/{Q1,Q2,Q3,Q4,K1,K2,K4,K5,T1}.txt (Q1/I3/G8/Z2 partial: note what remains for I/O layer).
