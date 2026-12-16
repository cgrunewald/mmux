//! Z8: `mmux skill install` — a SKILL.md for Claude Code and other agents, generated
//! from the command registry ([`crate::command::registry`]) and the ctl command table,
//! so it always matches the app version.

use crate::command::{registry, Group};

/// `mmux ctl` commands (§14): (name, usage).
pub const CTL_COMMANDS: &[(&str, &str)] = &[
    ("state", "state [--path P]: AppState JSON (workspaces, tabs, layout rects, focus, mode, pending prefix, inspector, hosts)"),
    ("tree", "tree [--window W] [--visible]: element tree {id, role, label, rect, state, children}"),
    ("find", "find <query>: elements matching role:tab label~=x id:pane:* or text → ids + rects"),
    ("panes", "panes: pane list"),
    ("read-pane", "read-pane <ref> [--lines A-B] [--scrollback N]: pane text, cursor, title, cwd, exit status"),
    ("events", "events [--follow] [--topics a,b]: JSON-line event stream (state, focus, mode, pane_exited, git_changed, connector, ...)"),
    ("run", "run \"<command>\": run a command-language string"),
    ("keys", "keys <notation>: through the keymap as if pressed (<C-s>h, <D-k>spl<CR>)"),
    ("type", "type <text>: type text into the focused pane / palette"),
    ("send-keys", "send-keys <pane> <keys>: straight to a pane (skips the keymap)"),
    ("click", "click X Y | --el ID [--right] [--double] [--mods cmd,shift] [--os]"),
    ("hover", "hover X Y | --el ID"),
    ("move", "move X Y | --el ID"),
    ("drag", "drag X Y TO_X TO_Y | --el ID --to-el ID"),
    ("scroll", "scroll X Y DX DY | --el ID --dx --dy"),
    ("shot", "shot <out.png> [--window W | --el ID | --pane REF] [--scale 2] [--marks]"),
    ("wait", "wait --for <expr> [--timeout 10s]"),
    ("call", "call: one raw JSON request from stdin"),
    ("wait-message", "wait-message [--name NAME]: block until the user sends a message (⌃S a); returns {text, pane, pane_text, selection, inspector}"),
    ("say", "say --text T: one line in the status bar"),
    ("notify", "notify --text T: a notification"),
    ("commands", "commands [--source builtin|app:<name>|plugin:<id>|user]: the command registry with typed args"), // f62
    ("hooks", "hooks [--op list|log|run] [--name N]: lifecycle hooks ([[hook]], docs/hooks.md): list with the last result, the run log (no output), run one now (waits for it)"),
    ("help", "help: this list"),
];

/// `[ctl] require_approval` groups for the skill text (see config::APPROVAL_GROUPS).
const APPROVAL: &str = "pointer (click hover move drag scroll), keys, type, send-keys, run (run hooks), shot, notify (say notify message), apps (`apps panel … call`, and app/fleet changes: install, consent, restart, rollback, rm, rollout, stop, start, run, revoke, secret, fleet enroll/label/network), read (state tree find panes read-pane events wait wait-message help), act (all but read). `apps panel <app>/<panel> eval` needs read, pointer, keys, type and run";

/// The SKILL.md text for app `version`.
pub fn skill_md(version: &str) -> String {
    let mut s = String::new();
    s.push_str("---\nname: mmux\n");
    s.push_str("description: Drive the mmux multi-machine terminal app: read panes on any host, run mmux commands (split, focus, workspaces, inspector, git hunks), wait for the user's message (⌃S a), say/notify. Use when the user asks you to operate mmux, look at another pane or machine, or when you were started inside an mmux pane ($MMUX_CTL is set).\n");
    s.push_str(&format!("version: {version}\n---\n\n"));
    s.push_str(&format!("# mmux (generated for mmux {version} by `mmux skill install`)\n\n"));
    s.push_str("mmux is a Mac terminal multiplexer whose panes live on several machines. You control the running app through `mmux ctl` (also `mmux-ctl`), a JSON-lines socket at `$MMUX_CTL` (set in local panes). Every input action is logged and shown to the user (ghost pointer, status line); Esc or any real input stops you.\n\n");
    s.push_str("## Talking with the user\n\n");
    s.push_str("- `mmux ctl wait-message` blocks until the user presses ⌃S a and types a message. The reply has `text`, the focused `pane` and its `pane_text`, the user's `selection` and the active `inspector` resource. Answer with `mmux ctl say --text '…'` (status line) or `mmux ctl notify --text '…'` (notification).\n");
    s.push_str("- Prefer reading (`state`, `panes`, `read-pane`, `find`) before acting.\n\n");
    s.push_str("## ctl commands\n\n");
    for (c, u) in CTL_COMMANDS {
        s.push_str(&format!("- `{c}` — {u}\n"));
    }
    s.push_str(&format!("\nApproval: `[ctl] require_approval` in config.toml can require the user to confirm the first use of a group: {APPROVAL}. A refusal is an error; don't retry it.\n\n"));
    s.push_str("## App commands (`mmux ctl run \"<command>\"`, or `mmux <command>`)\n\n");
    s.push_str("Chain with `;`. Same language as key bindings and the palette.\n\n");
    let groups = [Group::Focus, Group::Layout, Group::Tabs, Group::Panes, Group::Inspector, Group::Git, Group::Modes, Group::Other];
    for g in groups {
        let specs: Vec<_> = registry().iter().filter(|c| c.group == g).collect();
        if specs.is_empty() {
            continue;
        }
        s.push_str(&format!("### {}\n\n", g.title()));
        for c in specs {
            s.push_str(&format!("- `{}` — {}", c.usage, c.description));
            if !c.examples.is_empty() {
                s.push_str(&format!(" (e.g. {})", c.examples.iter().take(3).map(|e| format!("`{e}`")).collect::<Vec<_>>().join(", ")));
            }
            s.push('\n');
        }
        s.push('\n');
    }
    s.push_str("## Element ids\n\n`pane:<host>/<pane>`, `tab:<n>`, `sidebar.ws:<i>`, `sidebar.session:<name>`, `insp.tab:<kind>`, `insp.diff.hunk:<id>` (click = open in nvim), `insp.diff.file:<path>` (double-click = open), `insp.diff.stage:<id>`, `insp.diff.discard:<id>`, `insp.diff.stage_all`, `plugin.act:<n>`, `palette.input`, `palette.item:<n>`, `toast:<id>`. Use `mmux ctl find` / `tree --visible` for the live list.\n");
    s
}
