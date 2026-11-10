# Mod review (third-party code gate)

Layouts, themes and mods are third-party code. mmux lists what a bundle's JS can do before it is installed,
and the app runs those calls only for bundles a person approved.

## What is gated

| kind | API | once approved it can |
| --- | --- | --- |
| `exec` | `herdr.exec(cmd, args, {cwd, on})`, `child_process` imports | run any program with your login-shell environment (PATH, tokens in env) |
| `hc` | `herdr.hc(args)` | drive every pane: `hc send <addr> <text>` types into a shell, labels, machine add/rm |
| `fetch` | global `fetch`, `http`/`net` imports | reach any URL (exfiltrate what the mod read) |
| `fs-write` | `herdr.writeTextFile`, `fs/promises` `writeFile`/`mkdir`/`unlink`/`rmdir`, `fs` writes | write any file you can (`~/.zshrc`, its own code) |
| `dynamic` | computed access (`herdr[k]`), a capability passed/stored as a value, `eval`, `Function`, `x.constructor` (the Function constructor), destructuring `herdr` with a computed key / rest, `import(expr)`, `with`, a file that does not parse or nests too deeply | anything: not statically visible, read the code |

The scanner is best-effort static analysis (fuzzed against obfuscation, [docs/fuzzing.md](../../../../docs/fuzzing.md));
the runtime gate is the enforcement: a call of a kind the bundle was not approved for is denied whatever the
scanner saw. All mods share one JS realm: a mod can patch built-ins (`Array.prototype.map`) that other mods use.

Not gated: reading files (`readTextFile`, `fs/promises` reads), herdr commands via `run()` (pane close/kill,
session ops), notifications, overlays. A mod's top-level code and `init()` still run unapproved; only the
calls above are blocked.

## Commands

```text
mmux herdr audit <owner/repo[/folder] | URL | herdr.dev page | folder | installed name> [--path P] [--json] [--no-links]
mmux herdr audit --installed [--json]      bundle | status | capabilities | mods
mmux herdr add <source> [--as N] [--approve|--yes]  audit + ask; no terminal → refuse (exit 3) unless --approve
mmux herdr import [--from DIR] [--approve]  same review for a herdr-app home
mmux herdr approve <name> [--yes]          approve as the files are now (asks; --yes without a terminal)
mmux herdr revoke <name>                   block its calls again
mmux herdr check                           also prints each capability as `info:` (exit code unchanged)
```

Exit codes (`audit`): `0` none found / all approved, `3` capabilities found / something needs review, `1` error,
`2` usage.

Output row: `kind  file:line:col  detail  (note)` then the link. `detail` = the command + argv, hc argv, URL or
path when literal; `${expr}` marks a part computed at run time. Links: GitHub `blob/<commit>/<path>#L<line>`
for a GitHub source (the commit `add`/`audit` cloned; recorded at install), `file://…#L<line>` for local files
and for installed files that changed since.

A `dynamic` row means the audit cannot see every call: approving such a bundle allows **all** kinds, not only
the listed ones (the prompt says so). Blocked calls toast `<kind> blocked for mod "m": … Review: mmux herdr
audit <name> — then allow it: mmux herdr approve <name>`.

## Status values

| status | meaning | calls |
| --- | --- | --- |
| `first-party` | mmux's seeded mod, byte-identical to the embedded copy (or a copy verified earlier) | run |
| `approved` | approved by a person at this hash, for the kinds listed | run (only approved kinds) |
| `grandfathered` | installed before mod review existed; recorded at its hash on first run | run (all kinds) |
| `changed` | a file of one of its mods differs from the approved hash | blocked |
| `pending` | installed, files differ from what was reviewed (kept from before) | blocked |
| `revoked` / `unapproved` | taken back / never reviewed (dropped into the home by hand) | blocked |

Store: `<herdr home>/.state/approvals.json` (per bundle: mod → sha256 of every file in `mods/<mod>/` plus JS it
imports from elsewhere in the home, approved kinds, source URL + commit). A store that does not parse blocks
everything but first-party mods.

## Agent flow (installing for someone)

1. `mmux herdr audit <source>`; give the person the summary (`<name>: N exec, N hc, …`) and every `dynamic` row
   with its link. Mention commands that touch the network, `rm`, `curl | sh`, `hc send`.
2. Only after they say yes: `mmux herdr add <source> --approve`.
3. A blocked toast later = the bundle changed (update, self-updater, edit): `mmux herdr audit <name>`, show the
   diff of concern, `mmux herdr approve <name> --yes` after their yes.
