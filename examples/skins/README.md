# Three ways to work

Run from the repository root. Replace `atlas` with `proof` or `orbit` throughout. The review step lists capabilities. None of these mods invokes a shell, reads remote URLs or writes files.

```fish
mmux herdr audit ./examples/skins/atlas
mmux herdr add ./examples/skins/atlas
mmux herdr check --strict atlas
mmux herdr use atlas
```

**For the matching terminal and inspector colors**, merge the skin’s `terminal.toml` into your existing [theme settings](../../README.md) in `~/.config/mmux/config.toml` after installation. For example, set `name = "atlas"` under the existing `[theme]` header. Herdr renders the chrome while native panes retain the user’s terminal preferences. Keep your current theme if you prefer.

- **Atlas** · A contour map, machine availability and a scrollable list of sessions with branches. Click a session to switch, or use the footer to split or zoom.
- **Proof** · A paper workspace with a scrolling session index and a native inspector for reviewing changes. Open the diff from the inspector, stage a hunk or focus the pane.
- **Orbit** · A sunset over the agent queue. Blocked agents sort first. Click a card to focus its pane or cycle through agents with the footer. Uses mmux agent state. Without reporting agents, the session list remains available.

**Ctrl+Shift+B** toggles the rail (the inspector in Proof) unless an existing binding took precedence during install. **Cmd+K** opens the palette. To return to the built-in chrome, run `mmux herdr use off` and restore your previous native theme. Remove a skin with `mmux herdr rm atlas`.

The landscape illustrations are original to these examples. Each layout uses the built-in pane header and ships its own named mods, theme and scoped keys.
