# mmux skills (customizing mmux)

Claude Code skills for "make mmux do X". Each `SKILL.md` gives exact commands/config, a verify step and common errors;
longer tables live in its `references/`.

| skill | use it for |
| --- | --- |
| [mmux-skins](mmux-skins/SKILL.md) | look: herdr layouts/themes/mods (Pixel HQ), keys.json, OSC 7501 + `hc label`, mmux's own `[theme]`; `mmux install/update/publish` of skins |
| [mmux-network](mmux-network/SKILL.md) | machines: `[hosts.*]`, connectors (password, OTP, VPN, QUIC), bootstrap + hashes, fleet labels, hubs, relay |
| [mmux-apps](mmux-apps/SKILL.md) | fleet apps + plugins: scaffold, app.toml, SDK, consent, install/rollback, scheduled jobs (cron), fake fleet; `mmux install owner/repo`, `sources`, `update`, `publish`, `search` |
| [mmux-keys-and-commands](mmux-keys-and-commands/SKILL.md) | command registry, key bindings, modes, when-rules, JS bindings, `mmux js` |
| [mmux-agents](mmux-agents/SKILL.md) | Claude Code/Codex in mmux: detection, hooks, sessions, takeover, MCP tools, `~/.claude` |

Sources of truth: `docs/*.md`, `harness/apps/CONTRACTS.md`, `harness/INVENTORY.md`, `crates/mmux-model/src/config.rs`,
`crates/mmux-cli/src`. Verify a command with `mmux <cmd> --help` (or `mmux keys`, `mmux commands`).
