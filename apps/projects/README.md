# projects

Projects you run with your agents, human in the loop. A project is a markdown file with some
metadata. You put projects on a machine, as many at once as it has slots, each in its own git
worktree there, and the agents working in a project's dir work on it and write into it: progress
updates, follow-ups, decisions, questions, todos, whatever they find worth keeping. The
**Projects** panel is the overview. The **Project** panel, opened as a pane in a workspace, is the
page of the project the workspace's focused terminal is in.

| ![overview](img/overview.png) | ![project page](img/project.png) |
|---|---|
| The overview: what needs you, every project at a glance, the machines and their slots | A workspace's page: the project its terminal is in, its agents, todos, brief and journal |

(Screenshots from `test/preview` with sample data.)

This maps to "one workspace per project": a workspace's terminals run in a project's dir on a
machine, and the agents there keep that project's page up to date.

```text
 Projects panel (overview)          Project panel (a pane in workspace "payments")
 ├─ needs you: open questions,      └─ the project whose dir the focused terminal is in (else
 │  follow-ups, blockers; agents       the machine's only project, else its projects to pick):
 │  waiting (answer / resolve / todo)  status line, needs you, agents (live; Show / Start agent),
 ├─ every project: state, who's on     journal (threaded answers), todos, brief, details
 │  it, last event, progress, due      (everything edits in place)
 └─ every machine: on/off, slots,
    its projects (add / remove), its agents

 hub (one machine)  <dir>/<id>.md per project · .machines.json (which machine is on what)
   ▲ projects.desk.sync (long poll: "you are on payments, search", "start an agent"; the desk
   │  reports its capacity and each project's dir)
 desk (every machine; idle until enabled)
   ├─ a dir per project: with worktrees `git worktree add <worktree_root>/<id> -b projects/<id>`,
   │  without the project's repo (one project)
   ├─ starts agents for a project in its dir: claude/codex, tagged projects/project=<id>, MCP tools
   ├─ adopts agents you start by hand in a project's dir: same tools, through `mmux tool`
   └─ start context per dir (agents.context.set {text, cwd}): what a new agent there is told
 agent ── project_journal / project_todo / project_status / project_brief ──► desk ──► hub ──► <id>.md
```

## Needs you

An agent's `question`, `followup` or `blocker` entry is open until someone answers it. Open ones
lead the overview ("Needs you") and the project's page, with three actions:

- **Answer / Reply:** your text becomes an `answer` entry in the journal.
- **Resolve:** a `resolved` entry, no text.
- **Make a todo:** the ask becomes a todo, and a `resolved` entry says which.

An answer names the entry it closes on its first line, so it is plain journal text in the file:

```markdown
### 2026-12-17 14:22:10 UTC · answer · you

re: 2026-12-17 14:03:05 UTC

The jobs table. No new infra this quarter.
```

Agents see answers in their brief (`project_brief`, and the start context): "answer (you) to
question "Postgres or SQLite?": SQLite". Asks still open are listed as waiting for a person, so
agents don't ask again. An agent blocked in its pane (a permission prompt, a question) is listed too:
**Show agent** opens its pane beside the page (`agents attach <session> --split right`).

## The rules

1. **A machine works on as many projects as it has slots; slots > 1 need worktrees.** Two projects
   never share one checkout, so without `worktrees` a machine has one slot whatever `slots` says.
   At most Σ slots of the enabled machines are worked on at once: omarchy with 2 slots and atlas
   with 1 means at most three. Adding a project to a full machine is refused, with the command
   that raises its slots. Lowering a machine's slots drops its newest projects beyond them.
2. **Only enabled machines work on projects.** A new machine starts off. Turn it on in the Machines
   table of the overview, or with "Use <machine> for projects" on a workspace's page. Turning it
   off stops the agents the desk started there and lets go of the ones you started.
3. **An agent works on the project whose dir it is in.** The desk starts agents in their project's
   dir. An agent you start by hand is adopted for the project whose dir holds its cwd; on a machine
   with one project, any agent there works on it; on a machine with several, an agent outside all
   their dirs is not adopted (no tools; its start context lists the dirs).
4. **An agent writes only to its own project, one of its machine's.** The desk checks each tool
   call, and the hub checks it again: the machine must be enabled and on that project. When a
   project leaves a machine, the desk stops the agents it started for it. Agents you started
   yourself are matched again by their cwd (on a machine left with one project: that one), else let
   go, and anything still aimed at the old project is refused. Worktrees are never removed.
5. **Agents can write anything.** `kind` is any short word (`update`, `followup`, `decision`,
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

- **Agents the desk starts.** Use **Start agent** on a project page (in a workspace on the machine). The machine's desk
  starts an interactive Claude Code session (or Codex, with `harness`) in the project's dir there
  (its worktree, or its `repo`; with worktrees on but no worktree made, it refuses to start). The
  session has the MCP tools and a first prompt naming them. Your optional ask is added to the
  prompt; with no ask, the agent picks the next todo. The page then opens the session's pane beside
  itself, in the same tab (`agents attach --split right`). You can type into it at any time: the
  desk never sends anything else.
- **Agents you start yourself.** Run `claude` in a project's dir on an enabled machine (`cd` into
  its worktree; the workspace page and the overview show the dirs). The desk adopts the session: it
  gives the session the project's tools and tags it with the project. These sessions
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

  Their SessionStart hook gets the start context the desk keeps in mmuxd (`agents.context.set`),
  picked by the session's cwd: on a machine with one project, one text for the whole machine
  (the project, the brief, the open todos and the `mmux tool` lines below); with several, one per
  project dir ("you are in <dir>", that project's brief and tools) and, outside them, the list of
  projects with their dirs. The desk refreshes them whenever a project changes. The Machines table
  shows, per enabled machine, whether the hooks are installed and the command when they aren't.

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

A machine that should work on several projects at once (its own settings; its desk restarts with
them):

```sh
mmux apps config projects slots=3 worktrees=true --on atlas        # or: Apps tab → projects → Settings, scope atlas
mmux apps config projects worktree_root=~/wt --on atlas            # where the worktrees go (default ~/.mmux/worktrees)
```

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
| `slots` | `1` | per machine: how many projects it works on at once (1–16; > 1 needs `worktrees`) |
| `worktrees` | `false` | per machine: each project gets its own `git worktree` of its repo, branch `projects/<id>` (made once, reused, never removed; a repo that isn't a git repo is an error shown on the project) |
| `worktree_root` | `~/.mmux/worktrees` | per machine: where the worktrees go, `<root>/<id>` |

Settings change live (`mmux apps config`, docs/apps.md §5): the desk on that machine restarts with
the new values and reports its capacity to the hub.

## Tests

```sh
node --test apps/projects/test/*.test.mjs                 # the file format, the hub's rules and slots, the desk's checks, worktrees, cwd matching, contexts
cargo nextest run -p mmux-fakefleet --test projects       # the fleet proof (below)
apps/projects/test/run.sh                                 # both
node apps/projects/test/preview/serve.mjs                 # the panels in a browser, with sample data (?node=atlas: two projects in worktrees)
```

`crates/mmux-fakefleet/tests/projects.rs` runs the whole thing on a fake fleet with real daemons:
omarchy, atlas and anvil, plus the Mac, with fake-claude standing in for Claude Code and real git
repos in a temp dir. It checks the following:

- **Setup:** all four desks check in, nothing is enabled, four projects with real git repos are
  created from the panel. omarchy gets `slots=2 worktrees=true worktree_root=<tmp>` through the
  controller (`mmux apps config … --on omarchy`): its desk restarts and reports 2 slots; atlas
  keeps the defaults (1 slot, no worktrees); anvil stays off.
- **The Σ-slots watch:** a watcher samples the overview every 100 ms for the rest of the test. It
  never sees more than three projects (2 + 1 slots) being worked on, or an agent tagged with a
  project on a machine that isn't enabled.
- **Several projects on one machine:** omarchy works on alpha and beta at once, atlas on gamma.
  omarchy's desk makes two worktrees (distinct dirs, branches `projects/alpha`, `projects/beta`);
  atlas uses gamma's repo. A third project on omarchy is refused as full (the message names
  `mmux apps config projects slots=3 worktrees=true --on omarchy`), so is a second on atlas and
  anything on anvil.
- **Agents journal freely, each into its own project:** the agents started from the panel run in
  their project's dir. alpha's and beta's, both on omarchy, journal kinds of their choosing
  (`update`, `followup`, `haiku`, `decision`, `question`), with markdown, newlines and unicode, add
  and finish todos and set the status. alpha's entries are only in `alpha.md`, beta's only in
  `beta.md`, each credited to the session that wrote it.
- **Hand-started agents, matched by cwd:** agents started by hand in panes on omarchy run the real
  SessionStart hook (`mmux agents report --from claude`) with their cwd. In beta's worktree the
  hook prints beta's start context (its brief and todos, nothing of alpha's); the agent is adopted
  for beta and journals and adds a todo with `mmux tool`. In alpha's worktree: alpha's. Outside
  both: the list of projects and their dirs, and no tools. A Codex SessionStart on atlas (one
  project) gets gamma's context whatever its cwd; its other hooks print nothing.
- **Taking a project off a machine:** removing beta from omarchy stops beta's agent, omarchy can
  no longer write to beta, and the hand-started agent in beta's worktree follows the machine's one
  project (alpha). The per-dir contexts go: omarchy is back to one machine-wide context. The
  worktree stays.
- **Turning a machine off:** turning omarchy off stops the agent the desk started and lets go of
  the hand-started ones; those agents keep running, with no tools.
