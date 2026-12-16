# gh-prs

Pull requests from the `gh` CLI, listed in a Mac panel and a status item (`4 open · 1 failing`).
The reference app for wrapping a command-line tool: the role runs on the machine where the tool
is logged in, runs it itself, and serves the result on the bus. The Mac, its panels and other
machines ask that role; none of them needs `gh` or the credentials.

```text
 prs (one machine: prefer label:gh) ── execFile("gh", ["pr","list","-R",repo,"--json",…]) ── per-repo cache
   ▲ app.ui.request prs.summary (60 s)    Mac status item   "4 open · 1 failing"
   ▲ mmux.app.request('prs','prs.list')   Mac web panel     rows grouped by repo, filters, Refresh
   ▲ bus request role:gh-prs/prs          any other role of the app, on any machine
```

| file | what |
| --- | --- |
| `app.toml` | role `prs` (`count = 1`, `prefer = ["label:gh"]`), `[talk] "mac -> prs"`, `[ui]` status + panel, `[config]` |
| `prs.mjs` | the service: serves `prs.list`, `prs.summary` and `prs.refresh` (f63) |
| `lib.mjs` | repo validation, the gh argv, execFile runner, parsing, check rollup, typed errors, cache, status text |
| `web/index.html`, `web/panel.js` | the panel: table grouped by repo, state/author/draft filters, check dots, relative times, Refresh |
| `vendor/mmux-app-sdk.mjs` | the TypeScript SDK, vendored (below) |
| `test/` | `run.sh`: node unit tests + the fake fleet, both with a fake `gh` (not shipped: `.mmuxignore`) |

## Setup

```sh
mmux fleet label <machine> gh               # the machine whose `gh auth status` is logged in
# set [config] repos = "owner/a, owner/b" in app.toml
mmux apps install apps/gh-prs                # asks ui.commands:open-url on the Mac (the panel's links)
```

Without a `gh` label the role goes to any machine (`prefer` is a preference); if that machine
has no logged-in gh, every repo answers `gh_auth` with the machine to fix.

## Requests

`prs.list {repos?, state?, author?, limit?, refresh?}` (defaults: `[config] repos`, `open`,
anyone, 30, cached) →

```json
{ "node": "ghbox", "now": 1765300000000, "state": "open", "repos": ["acme/web", "acme/locked"], "cached": 0,
  "rows":   [{ "repo": "acme/web", "number": 409, "title": "Fix the flaky login test", "author": "hubot",
               "isDraft": false, "reviewDecision": "CHANGES_REQUESTED", "checks": "fail",
               "updatedAt": "2026-12-07T09:30:00Z", "url": "https://github.com/acme/web/pull/409" }],
  "errors": [{ "repo": "acme/locked", "code": "gh_auth", "message": "gh is not logged in on ghbox: run `gh auth login` on ghbox." }] }
```

`checks` is `statusCheckRollup` rolled up: any failure → `fail`, else anything queued/running →
`pending`, else `pass`; no checks → `none`. `prs.summary` → `"4 open · 1 failing"`,
`"4 open · 1 repo error"`, `"gh not logged in on ghbox"`, `"no repos configured"`.

Bad `state`/`author`/`limit` → `invalid_params`. One failing repo never fails the others: it is
an `errors` row.

| code | when | what it says to do |
| --- | --- | --- |
| `gh_missing` | gh is not on the service's PATH | install GitHub CLI on that machine, `gh auth login` |
| `gh_auth` | exit 4, `Bad credentials`, `gh auth login` | run `gh auth login` on that machine |
| `rate_limited` | `rate limit` in gh's stderr; `reset_ms` from `gh api rate_limit` | wait until the reset (cached until then) |
| `repo_not_found` | `Could not resolve to a Repository`, 404 | check the name in `[config] repos` |
| `timeout` | gh ran longer than `timeout_s` (killed) | raise `timeout_s` |
| `too_large` | stdout over 4 MiB | ask for fewer (`limit`) |
| `invalid_repo` | not `owner/name` (`^[\w.-]+/[\w.-]+$`, no leading `-`) | gh is never run for it |
| `gh_failed` | anything else | gh's first stderr line, token-shaped text redacted |

## How gh runs

- `execFile("gh", argv)`: an argv array, never a shell string. Repo names are validated before
  they reach argv, so `a/b;rm -rf x` or `--help` is an `invalid_repo` row, not an argument.
- `timeout_s` (default 15), killed with SIGKILL; stdout capped at 4 MiB; at most 4 gh at once.
- The child's env: the service's, minus the app socket, plus `GH_PROMPT_DISABLED=1`,
  `NO_COLOR=1`, no update check.
- Cache per (repo, state, author, limit) for `cache_s` (default 30): rows and errors alike, one
  run in flight per key, so the status item, the panel and other machines share one gh run.
  A rate limit stays cached until its reset. `refresh: true` (the panel's Refresh) runs gh again.
- Token: the machine's own `gh auth` (no grants). Or a fleet secret: add
  `grants = ["secrets:GH_TOKEN"]` to `[roles.prs]` and `[[secrets]] name = "GH_TOKEN", roles =
  ["prs"]`, set `token_secret = "GH_TOKEN"`, then `mmux apps secret set gh-prs GH_TOKEN` (stdin).
  The value goes to gh as `GH_TOKEN` only: never logged, never in a reply or on the bus.
- f63: a row (click or Enter) opens its PR in the Mac's browser:
  `mmux.app.commands.run("open-url <url>")` (plain `https://` URLs only, checked again by the Mac).
  This needs the `ui.commands:open-url` grant (in `[roles.prs]`): consent asks for it on the Mac
  only, marked powerful; the allowlist means the panel can run `open-url` and nothing else.

## Commands

`[[commands]] refresh` registers `gh-prs.refresh` (palette "Refresh pull requests", which-key,
`mmux commands`): a request to `prs` on `prs.refresh`, which runs gh again for every configured
repo and answers `{text: "4 open · 1 failing"}` (shown as a toast). Bind it like any command:

```toml
[[keys.command]]
key = "prefix+g"
command = "gh-prs.refresh"
```

Until gh-prs is installed the binding toasts `gh-prs.refresh: not installed`; the config stays valid.

## Config

| key | default | |
| --- | --- | --- |
| `repos` | `""` | `owner/name`, comma or space separated |
| `cache_s` | `30` | seconds a repo's list is reused |
| `timeout_s` | `15` | seconds one gh run may take |
| `token_secret` | `""` | a fleet secret passed to gh as `GH_TOKEN` |

## Tests

```sh
apps/gh-prs/test/run.sh                       # both of the below + a leftover-process check
node --test apps/gh-prs/test/*.test.mjs       # lib.mjs against test/fake-gh.sh (13 tests) + the panel's row links (2, f63)
cargo nextest run --manifest-path apps/gh-prs/test/Cargo.toml --retries 0
```

The fleet test (`test/gh_prs.rs`): mac, ghbox (label `gh`), devbox on the Mac relay; a fake gh
first on PATH (`/tmp/ghf…/bin/gh`, logging node, pid, token yes/no and argv). It checks prs
lands on ghbox; the panel's request gets the rows; the status item says `4 open · 1 failing`
from the cache (one gh run per repo, two after Refresh); `acme/locked` → `gh_auth` naming
ghbox while the other repos answer; a hanging gh → `timeout` after `timeout_s`; injected repo
names never reach gh; devbox asks `role:gh-prs/prs` through a test-only `probe` role and gets the
rows; `gh-prs.refresh`'s request (`prs.refresh`) runs gh again and consent put
`ui.commands:open-url` on the Mac only (f63); every gh run was on ghbox with `GH_TOKEN` from the fleet secret, which is in no log or
reply; no process is left. The real `gh` never runs.

## Vendored SDK

`vendor/mmux-app-sdk.mjs` is `sdk/app-ts/dist/index.js` copied unchanged (only `node:` imports):

```
sha256 3d7e31e6bbd871ba858f92611cbc1fc69f3876790799b1075e72d4bcc2fd5d79
```

To update: `cp sdk/app-ts/dist/index.js apps/gh-prs/vendor/mmux-app-sdk.mjs`, then put the new
`shasum -a 256` here.
