# projects

Projects you run with your agents, human in the loop. A project is a markdown file with some
metadata. You point a machine at one project at a time, and every agent on that machine works on it
and writes into it: progress updates, follow-ups, decisions, questions, todos, whatever it finds
worth keeping. The **Projects** panel is the overview. The **Project** panel, opened as a pane in a
workspace, is the page of the project that workspace's machine is on.

| ![overview](img/overview.png) | ![project page](img/project.png) |
|---|---|
| The overview: projects, who is on them, the machines | A workspace's page: the project its machine is on |

(Screenshots from `test/preview` with sample data.)

This maps to "one workspace per project": a workspace's terminals run on a machine, that machine is
on a project, and its agents keep that project's page up to date.

```text
 Projects panel (overview)          Project panel (a pane in workspace "payments")
 ├─ every project: status,          └─ the project of the focused terminal's machine:
 │  who is on it, last journal line,   metadata, "Now:" line, agents (Show / Start agent),
 │  open todos                         todos, notes (markdown), journal (newest first)
 └─ every machine: on/off for projects, which project, its agents

 hub (one machine)  <dir>/<id>.md per project · .machines.json (which machine is on what)
   ▲ projects.desk.sync (long poll: "you are on payments", "start an agent")
 desk (every machine; idle until enabled)
   ├─ starts agents for its project: claude/codex, tagged projects/project=<id>, with MCP tools
   └─ adopts agents you start by hand on that machine: same tools, through `mmux tool`
 agent ── project_journal / project_todo / project_status / project_brief ──► desk ──► hub ──► <id>.md
```

## The rules

1. **A machine works on one project at a time.** So at most as many projects are being worked on as
   machines are enabled. Three machines with two enabled means at most two projects at once.
2. **Only enabled machines work on projects.** A new machine starts off. Turn it on in the Machines
   table of the overview, or with "Use <machine> for projects" on a workspace's page. Turning it
   off stops the agents the desk started there and lets go of the ones you started.
3. **An agent writes only to its machine's project.** The desk checks each tool call, and the hub
   checks it again: the machine must be enabled and on that project. When a machine moves to another
   project, the desk stops the agents it started for the old one. Agents you started yourself follow
   the machine to the new project, and anything still aimed at the old one is refused.
4. **Agents can write anything.** `kind` is any short word (`update`, `followup`, `decision`,
   `question`, `blocker`, `finding`, `haiku`…), and the text is markdown of up to 16 KB.

## The file

```markdown
---
title: Payments revamp
status: active
priority: p0
start: 2026-12-01
due: 2027-01-15
repo: ~/src/payments
tags: billing, q1
summary: migration written; waiting on Sam
created: 2026-12-17 10:00:00 UTC
updated: 2026-12-17 14:03:05 UTC
---

Your notes, any markdown.

## Todos

- [x] Write the migration <!-- t1 · done by omarchy · claude · as-01MA2… -->
- [ ] Ask Sam about retries <!-- t2 · added by omarchy · claude · as-01MA2… -->

## Journal

### 2026-12-17 14:03:05 UTC · followup · omarchy · claude · as-01MA2…

Sam: do webhooks retry on 5xx?
```

- **Status values:** idea, planned, active, paused, blocked, done, dropped.
- **Priority values:** p0 to p3.
- **Editing by hand:** edit the files in any editor. The hub picks up a changed file within
  `rescan` (3 s). A todo without an id gets the next free one.
- **Managed sections:** `## Todos` and `## Journal` are the only sections mmux manages. Everything
  above them is yours.
- **Journal size:** past 2000 entries, the oldest move to `<id>.archive.md`.
- **Deleting:** a deleted project's file goes to `.trash/`.

The files live on the hub machine in `[config] dir`. The default is the app's state directory, under
`projects/`. Set `dir = "~/notes/projects"` to keep them in a folder you sync or version.

## Agents

- **Agents the desk starts.** Use **Start agent on <machine>** on a project page. The machine's desk
  starts an interactive Claude Code session (or Codex, with `harness`) in the project's `repo`. The
  session has the MCP tools and a first prompt naming them. Your optional ask is added to the
  prompt; with no ask, the agent picks the next todo. The page then opens the session's pane in your
  workspace. You can type into it at any time: the desk never sends anything else.
- **Agents you start yourself.** Run `claude` in a terminal on an enabled machine. The desk adopts
  the session: it gives the session the project's tools and tags it with the project. These sessions
  have no MCP bridge, so they call the tools from their shell:

  ```sh
  mmux tool                                   # what this pane's agent can call
  mmux tool project_journal '{"kind": "followup", "text": "ask Sam about retries"}'
  mmux tool project_todo '{"add": ["write the migration"], "done": ["t2"]}'
  ```

  So that such an agent knows, install the agent hooks on each project machine once:

  ```sh
  mmux agents hooks install claude    # and/or: mmux agents hooks install codex (then /hooks in Codex once to trust them)
  ```

  Their SessionStart hook gets the start context the desk keeps in mmuxd (`agents.context.set`):
  which project the machine is on, the brief, the open todos and the `mmux tool` lines below. The
  desk refreshes it whenever the project changes. The Machines table shows, per enabled machine,
  whether the hooks are installed and the command when they aren't.

| tool | args | what it does |
| --- | --- | --- |
| `project_brief` | none | status, notes, open todos, recent journal |
| `project_journal` | `text`, `kind?` | adds an entry (newest first) |
| `project_todo` | `add?`, `done?`, `reopen?`, `remove?` | edits the todo list; returns the open todos |
| `project_status` | `summary?`, `status?` | sets the "Now:" line and/or the status; also journaled |

## Install

```sh
mmux apps install apps/projects            # hub on the machine labelled projects-hub (else any), a desk everywhere
mmux fleet label <machine> projects-hub    # optional: where the files live
```

Then open the overview (the Apps tab, or `apps panel projects/overview`). For a workspace's page,
run `open app:projects/project --split right` in that workspace (palette: "Open Project as a pane").

The consent asks for these grants:

- **The desk's agent grants:** `agents.read`, `agents.spawn`, `agents.control`, `agents.tools`,
  `agents.tag`, `agents.approve`. With `agents.approve`, the four tools are pre-allowed in the
  sessions it controls.
- **`ui.commands:agents`:** lets the panels' **Show** open an agent's pane (`agents attach`) and
  nothing else.

## Config

| key | default | |
| --- | --- | --- |
| `dir` | state dir | where the hub keeps the files (`~` is your home) |
| `harness` | `claude` | what the desk starts: `claude` or `codex` |
| `poll` | `20s` | how long a desk's check-in waits for news (changes reach it at once) |
| `stale` | `30s` | a machine not heard from for this long counts as offline, and its project as not being worked on |
| `rescan` | `3s` | how often the hub looks for files edited by hand |

## Tests

```sh
node --test apps/projects/test/*.test.mjs                 # the file format, the hub's rules, the desk's checks
cargo nextest run -p mmux-fakefleet --test projects       # the fleet proof (below)
apps/projects/test/run.sh                                 # both
node apps/projects/test/preview/serve.mjs                 # the panels in a browser, with sample data
```

`crates/mmux-fakefleet/tests/projects.rs` runs the whole thing on a fake fleet with real daemons:
omarchy, atlas and anvil, plus the Mac, with fake-claude standing in for Claude Code. It checks the
following:

- **Setup:** all four desks check in, nothing is enabled, and three projects are created from the
  panel.
- **The 2-at-a-time watch:** a watcher samples the overview every 100 ms for the rest of the test.
  It never sees more than two projects being worked on, or an agent tagged with a project on a
  machine that isn't enabled.
- **anvil is refused:** omarchy and atlas are enabled and pointed at alpha and beta. Pointing anvil
  at gamma is refused, and so are starting an agent there and journaling from it.
- **Agents journal freely:** the agents on omarchy and atlas, started from the panel, journal kinds
  of their choosing (`update`, `followup`, `haiku`, `decision`, `question`), with markdown,
  newlines and unicode. They add and finish todos and set the status. All of it lands in `alpha.md`
  and `beta.md`, credited to the session that wrote it.
- **Moving a machine:** moving atlas to gamma stops beta's agent. The working set becomes alpha and
  gamma, and atlas can no longer write to beta.
- **A hand-started agent:** an agent started by hand in a pane on omarchy runs the real
  SessionStart hook (`mmux agents report --from claude`), which prints the project's start context
  (Alpha, its current open todos, the `mmux tool` lines). It is adopted, then journals and adds a
  todo with `mmux tool`. A Codex SessionStart on atlas gets atlas's project (gamma); its other
  hooks print nothing.
- **Turning a machine off:** turning omarchy off stops the agent the desk started and lets go of
  the hand-started one; that agent keeps running, with no tools.
