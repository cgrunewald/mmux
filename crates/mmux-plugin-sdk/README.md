# mmux-plugin-sdk

Rust SDK for mmux plugins (design §10). The TypeScript twin is `sdk/ts` (same wire
format, same view types). Examples: `plugins/examples/hello-world` (Rust),
`plugins/examples/pr-status` (TypeScript).

## Wire

JSON-RPC 2.0 over the plugin's stdin/stdout, LSP framing:

```
Content-Length: <bytes>\r\n
\r\n
<utf-8 JSON>
```

Other headers are ignored. Max body 64 MiB. stderr is free-form logging (the host
logs it and quotes the last line in crash notifications).

| direction | method | params | result |
|---|---|---|---|
| host → plugin | `initialize` | `{host:{name,version}, api_version:1, plugin, permissions:[granted]}` | `{subscriptions:[topic patterns]}` |
| host → plugin | `event` (notification) | `{topic, data}` | – |
| host → plugin | `command` | `{id, args, context}` | any JSON |
| host → plugin | `view.render` | `{id, context}` | a [View](#view-schema) |
| host → plugin | `shutdown` | – | `null`, then exit |
| plugin → host | `view.update` (req or notification) | `{id}` | `null` |
| plugin → host | `notify` | `{level: info\|warn\|error, text}` | `null` |
| plugin → host | `pane.decorate` | `{pane, badge \| null}` | forwarded to daemon |
| plugin → host | `subscribe` | `{topics}` | `null` (replaces subscriptions) |
| plugin → host | `fs.read` (`fs.read`) | `{path}` | `{content, size, truncated}` (1 MiB cap, worktree roots only) |
| plugin → host | §6 daemon methods | as in mmux-proto | as in mmux-proto |

`context` keys (all optional): `worktree` (WorktreeId), `worktree_path`, `branch`,
`session`, `pane`, plus anything else the app adds.

Topic patterns: exact (`git.changed`), trailing glob (`pane.*`), or `*`. An empty
`subscriptions` list means "the topics implied by my activation entries".

### Error codes

`-32700/-32600/-32601/-32602/-32603` standard; `-32001` permission denied,
`-32002` timeout, `-32003` not found, `-32004` busy. They map 1:1 onto
`mmux_proto::ErrorCode` (`JsonRpcError::proto_code`).

### Permissions → methods

| permission | daemon methods |
|---|---|
| (none) | `view.update`, `notify`, `subscribe`, `pane.decorate`, `host.info` |
| `git.read` | `git.status/diff/log`, `repo.list`, `worktree.list`; events `git.*`, `worktree.*` |
| `git.write` | `git.stage/unstage/commit/checkout/fetch`, `worktree.create/remove`, `repo.add/remove` |
| `pane.read` | `pane.snapshot`, `session.list`, `layout.get`, `nvim.list`; events `pane.*` |
| `pane.write` | `pane.kill/resize/focus`, `layout.put`, `session.rename`, `nvim.open/exec` |
| `pane.spawn` | `pane.spawn`, `session.create/kill/respawn` |
| `fs.read` | `fs.read` (inside worktree roots) |
| `net` | advisory only (no sandbox in v1) |

Everything else (`plugin.*`, `host.subscribe`, `pane.attach`, `resource.*`, unknown) is denied.

## Manifest (`plugin.toml`)

```toml
name = "pr-status"                       # [a-z0-9][a-z0-9._-]*, = install dir name
version = "0.1.0"
exec = ["node", "dist/main.mjs"]         # cwd = plugin dir; "./x" or "a/b" is plugin-relative
activation = ["worktree:*", "command:pr-status.*"]
permissions = ["git.read", "net"]

[[contributes.commands]]                 # ids must start with "<name>."
id = "pr-status.open"
title = "Open PR in browser"

[[contributes.views]]
id = "pr-status.panel"
title = "Pull request"
location = "sidebar.worktree"
kind = "tree"                            # tree | list | table | markdown | form

[limits]                                 # optional overrides of host defaults
memory_mb = 256
cpu_secs = 600
```

Activation entries: `*`/`startup` (start on load/enable), `event:<topic-pattern>`,
`worktree:<glob>` (any `worktree.*`/`git.*` event whose `data.worktree` matches),
`command:<glob>`, `view:<glob>`. Invoking a declared command or view always starts
the plugin.

## View schema

A view is one JSON object: shared header fields plus a body tagged by `kind`.
Rust: `mmux_plugin_sdk::view::View`; TS: `View` in `sdk/ts`.

```jsonc
{
  "kind": "tree",                 // must equal the declared view kind
  "title": "PR #42",              // optional, overrides the declared title
  "actions": [Action, ...],       // optional toolbar
  ...body fields
}
```

**Action** `{command, args?, title?}`: `command` must be one of the plugin's declared
command ids. Clicking it runs `command{id: command, args, context}`.

| kind | body fields |
|---|---|
| `tree` | `items: [TreeItem]`; TreeItem = `{id, label, description?, icon?, badge?, expanded=false, action?, children=[]}` |
| `list` | `items: [ListItem]`; ListItem = `{id, label, description?, icon?, badge?, action?}` |
| `table` | `columns: [{id, title, align: left\|center\|right = left}]`, `rows: [{id, cells: [string], action?}]` |
| `markdown` | `text` (CommonMark) |
| `form` | `fields: [Field]`, `submit: Action`; on submit the app merges `{values: {field_id: value}}` into `submit.args` |

**Field** `{id, label, required=false, type, ...}` by `type`:
`text {value="", placeholder?, multiline=false}`, `number {value?, min?, max?}`,
`checkbox {value=false}`, `select {options: [{value, label}], value?}`.

`icon` is a symbolic name (`check`, `x`, `dot`, `branch`, `pr`, `bubble`, ...); the
app maps it to a native symbol and falls back to none.

### Validation (host, before the app sees it)

1. `kind` equals the declared kind; unknown `kind`/`type` or missing required fields → reject.
2. ids non-empty and unique: whole tree; per list / table columns / table rows / form fields.
3. Table rows have exactly `columns.len()` cells; ≥1 and ≤32 columns.
4. Every action (toolbar, items, rows, submit) names a declared command.
5. Select `value` is one of its options; number `min ≤ value ≤ max`.
6. Limits: tree depth ≤ 16, ≤ 10 000 nodes, markdown/text ≤ 256 KiB.

A rejected view fails `plugin.view` with `invalid_params` and a JSON-pointer-ish path,
e.g. `invalid view at /items/1/id: duplicate id \`dup\``.

## Rust runtime

```rust
use mmux_plugin_sdk::{Plugin, View, NotifyLevel};
Plugin::new()
    .command("hello-world.greet", |ctx, p| {
        ctx.notify(NotifyLevel::Info, "hi")?;
        Ok(serde_json::json!({"ok": true}))
    })
    .view("hello-world.panel", |_ctx, _p| Ok(View::markdown("# Hello")))
    .on_event("git.*", |ctx, ev| { let _ = ctx.view_update("hello-world.panel"); })
    .run()?;
```

`Ctx::call(method, params)` calls the host and blocks until its response; requests
arriving meanwhile are queued. Feature `tokio` adds async framing
(`framing::nonblocking`), used by `mmux-plugin-host`.

## Host containment (for plugin authors)

Own process group; RSS watchdog (default 512 MiB) and `RLIMIT_CPU` (default 3600 s
CPU); 5 s timeout per host→plugin request; 3 crashes in 60 s disables the plugin
and raises a notification. Not sandboxed: the UI says so.
