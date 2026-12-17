// projects: the parts of hub.mjs and desk.mjs that need no live socket, so test/lib.test.mjs
// runs them against a temp dir and a fake app.
//
//   a project = one markdown file `<dir>/<id>.md`: front matter (title, status, priority, dates,
//   repo, tags, summary) + your notes + two sections mmux keeps up to date: `## Todos` and
//   `## Journal` (newest first). Edit the file by hand or in the panels; both read it back.
//
//   machine (one desk each) ── projects.desk.sync (long poll) ──► hub: enabled? which project?
//        └─ starts agents for that project (MCP tools project_*), adopts agents you started there
//   agent ── mmux__projects__project_journal ──► desk ── projects.desk.journal ──► hub
//        hub: the asking machine must be enabled and on that project (else refused)
//   panels (mac) ── projects.list / get / create / update / todo / journal / machine.set / agent.start
//
// One machine works on one project at a time, so at most as many projects are being worked on as
// machines are enabled. Prompts, notes and journal text are never logged.

import { mkdir, readdir, readFile, rename, stat, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { RpcError } from "./vendor/mmux-app-sdk.mjs";

export const STATUSES = ["idea", "planned", "active", "paused", "blocked", "done", "dropped"];
export const PRIORITIES = ["p0", "p1", "p2", "p3"];
/** Front matter keys, in file order. */
export const META_KEYS = ["title", "status", "priority", "start", "due", "owner", "repo", "tags", "summary", "created", "updated"];
/** Fields a person or an agent may set (created / updated are the hub's). */
export const EDITABLE = ["title", "status", "priority", "start", "due", "owner", "repo", "tags", "summary"];
export const ID_RE = /^[a-z0-9][a-z0-9-]{0,47}$/;
export const KIND_RE = /^[a-z][a-z0-9_-]{0,23}$/;
const DATE_RE = /^\d{4}-\d{2}-\d{2}$/;
export const LIMITS = { title: 120, summary: 300, field: 200, tags: 12, tag: 32, body: 256 * 1024, entry: 16 * 1024, todo: 500, todos: 500, journal: 2000 };
/** The managed sections' headings (a body line equal to one is written escaped). */
const TODOS_H = "## Todos";
const JOURNAL_H = "## Journal";

/** A bus error reply (`code`, `reason` reach the caller). */
export const fail = (kind, message, reason) => RpcError.of(kind, message, reason);
const bad = (m) => fail("invalid_params", m, "invalid");

// ------------------------------------------------------------------ the markdown file

const oneLine = (v) => String(v ?? "").replace(/[\r\n]+/g, " ").trim();

/** `2026-12-17 14:03:05 UTC` for ms. */
export function stamp(ms) {
  return new Date(ms).toISOString().replace("T", " ").replace(/\.\d+Z$/, " UTC");
}

/** `2026-12-17 14:03:05 UTC` (or any Date.parse-able text) → ms; NaN → null. */
export function unstamp(s) {
  const t = Date.parse(String(s).replace(" UTC", "Z").replace(" ", "T"));
  return Number.isNaN(t) ? null : t;
}

/** Lines of free text that would read as our structure get a backslash (undone on parse). */
function escapeText(text, heads) {
  return text
    .split("\n")
    .map((l) => (heads.some((h) => h.test(l)) ? `\\${l}` : l))
    .join("\n");
}
const unescapeText = (text) => text.replace(/^\\(?=#)/gm, "");
const BODY_HEADS = [/^## Todos\s*$/, /^## Journal\s*$/];
const ENTRY_HEADS = [/^#{1,3} /, /^#{1,3}$/];

/** A project (object) → its markdown file. */
export function toMarkdown(p) {
  const out = ["---"];
  for (const k of META_KEYS) {
    let v = p[k];
    if (k === "tags") v = (v ?? []).join(", ");
    if (k === "created" || k === "updated") v = v ? stamp(v) : "";
    v = oneLine(v);
    if (v) out.push(`${k}: ${v}`);
  }
  out.push("---", "");
  const body = (p.body ?? "").replace(/\s+$/, "");
  if (body) out.push(escapeText(body, BODY_HEADS), "");
  out.push(TODOS_H, "");
  for (const t of p.todos ?? []) {
    const note = [t.id, t.by ? `${t.done ? "done" : "added"} by ${oneLine(t.by)}` : ""].filter(Boolean).join(" · ");
    out.push(`- [${t.done ? "x" : " "}] ${oneLine(t.text)} <!-- ${note} -->`);
  }
  if (!(p.todos ?? []).length) out.push("_(none)_");
  out.push("", JOURNAL_H, "");
  for (const e of p.journal ?? []) {
    out.push(`### ${stamp(e.at)} · ${e.kind} · ${oneLine(e.by) || "?"}`, "");
    out.push(escapeText(String(e.text ?? "").replace(/\s+$/, ""), ENTRY_HEADS), "");
  }
  if (!(p.journal ?? []).length) out.push("_(nothing yet)_", "");
  return out.join("\n");
}

const TODO_RE = /^- \[( |x|X)\] (.*?)(?: <!-- (.*?) -->)?\s*$/;
const ENTRY_RE = /^### (.+?) · ([a-z][a-z0-9_-]{0,23}) · (.*)$/;

/** A markdown file → a project (`id` from the file name). Unknown front matter keys are kept in `extra`. */
export function fromMarkdown(id, text) {
  const p = { id, title: id, status: "idea", priority: "p2", tags: [], body: "", todos: [], journal: [], extra: {} };
  let lines = String(text ?? "").replace(/\r\n/g, "\n").split("\n");
  if (lines[0] === "---") {
    const end = lines.indexOf("---", 1);
    if (end > 0) {
      for (const l of lines.slice(1, end)) {
        const m = /^([A-Za-z_][\w-]*):\s?(.*)$/.exec(l);
        if (!m) continue;
        const [, k, v] = m;
        if (k === "tags") p.tags = v.split(",").map((s) => s.trim()).filter(Boolean);
        else if (k === "created" || k === "updated") p[k] = unstamp(v);
        else if (META_KEYS.includes(k)) p[k] = v.trim();
        else p.extra[k] = v.trim();
      }
      lines = lines.slice(end + 1);
    }
  }
  let section = "body";
  const body = [];
  let entry = null;
  let nextTodo = 1;
  const flush = () => {
    if (entry) {
      entry.text = unescapeText(entry.lines.join("\n").trim());
      delete entry.lines;
      p.journal.push(entry);
      entry = null;
    }
  };
  for (const l of lines) {
    if (/^## Todos\s*$/.test(l)) { flush(); section = "todos"; continue; }
    if (/^## Journal\s*$/.test(l)) { flush(); section = "journal"; continue; }
    if (section === "body") body.push(l);
    else if (section === "todos") {
      const m = TODO_RE.exec(l);
      if (!m) continue;
      const note = (m[3] ?? "").split(" · ");
      const tid = /^t\d+$/.test(note[0] ?? "") ? note.shift() : null;
      const by = /^(?:added|done) by (.+)$/.exec(note.join(" · "))?.[1];
      const t = { id: tid, text: m[2].trim(), done: m[1] !== " " };
      if (by) t.by = by;
      p.todos.push(t);
    } else {
      const m = ENTRY_RE.exec(l);
      if (m && unstamp(m[1]) !== null) {
        flush();
        entry = { at: unstamp(m[1]), kind: m[2], by: m[3].trim(), lines: [] };
      } else if (entry) entry.lines.push(l);
    }
  }
  flush();
  p.body = unescapeText(body.join("\n").trim());
  // todos without an id (written by hand) get the next free one
  for (const t of p.todos) {
    const n = Number(t.id?.slice(1));
    if (n >= nextTodo) nextTodo = n + 1;
  }
  for (const t of p.todos) if (!t.id) t.id = `t${nextTodo++}`;
  if (!STATUSES.includes(p.status)) p.status = "idea";
  if (!PRIORITIES.includes(p.priority)) p.priority = "p2";
  if (!Object.keys(p.extra).length) delete p.extra;
  return p;
}

// ------------------------------------------------------------------ validation

/** A title → an id that is not in `taken`. */
export function slug(title, taken = new Set()) {
  const base = String(title ?? "").toLowerCase().normalize("NFKD").replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40) || "project";
  let id = base;
  for (let n = 2; taken.has(id); n++) id = `${base}-${n}`;
  return id;
}

/** Checked editable fields from `d` (only those present). Throws invalid_params. */
export function cleanMeta(d) {
  const out = {};
  for (const k of EDITABLE) {
    if (d[k] === undefined) continue;
    let v = d[k];
    if (k === "tags") {
      const list = Array.isArray(v) ? v : String(v ?? "").split(",");
      v = [...new Set(list.map((s) => oneLine(s).replace(/,/g, "")).filter(Boolean))];
      if (v.length > LIMITS.tags || v.some((s) => s.length > LIMITS.tag)) throw bad(`tags: at most ${LIMITS.tags}, each ≤ ${LIMITS.tag} characters`);
    } else {
      v = oneLine(v);
      if (k === "title" && !v) throw bad("`title` is required");
      const max = k === "title" ? LIMITS.title : k === "summary" ? LIMITS.summary : LIMITS.field;
      if (v.length > max) throw bad(`${k}: at most ${max} characters`);
      if (k === "status" && !STATUSES.includes(v)) throw bad(`status: one of ${STATUSES.join(", ")}`);
      if (k === "priority" && !PRIORITIES.includes(v)) throw bad(`priority: one of ${PRIORITIES.join(", ")}`);
      if ((k === "start" || k === "due") && v && !DATE_RE.test(v)) throw bad(`${k}: YYYY-MM-DD`);
    }
    out[k] = v;
  }
  return out;
}

const checkBody = (b) => {
  if (typeof b !== "string") throw bad("`body` must be text");
  if (b.length > LIMITS.body) throw bad(`body: at most ${LIMITS.body} characters`);
  return b;
};

/** `kind`: any short word the writer likes (`update`, `followup`, `decision`, `haiku`…). */
export function cleanKind(k, dflt = "update") {
  const v = k === undefined || k === null || k === "" ? dflt : String(k).trim().toLowerCase();
  if (!KIND_RE.test(v)) throw bad("kind: a short word ([a-z][a-z0-9_-], ≤ 24), e.g. update, followup, todo, decision, question, blocker");
  return v;
}

export function cleanText(t, what = "text", max = LIMITS.entry) {
  const v = typeof t === "string" ? t.trim() : "";
  if (!v) throw bad(`\`${what}\` is required`);
  if (v.length > max) throw bad(`${what}: at most ${max} characters`);
  return v;
}

// ------------------------------------------------------------------ the store (one dir of .md files)

/** `~/x` → `$HOME/x`. */
export const expandHome = (p, home = homedir()) => (typeof p === "string" && (p === "~" || p.startsWith("~/")) ? join(home, p.slice(1)) : p);

/**
 * The projects in `dir`, one `<id>.md` each, cached in memory and written through (atomic
 * rename). Every change runs one at a time. `now()` is the clock (tests).
 */
export class Store {
  constructor(dir, { now = Date.now } = {}) {
    this.dir = dir;
    this.now = now;
    this.cache = new Map();
    this.mtimes = new Map(); // id → the file's mtime as we last read or wrote it
    this.chain = Promise.resolve();
    this.loaded = false;
  }

  async load() {
    await mkdir(this.dir, { recursive: true, mode: 0o700 });
    this.cache.clear();
    for (const f of (await readdir(this.dir)).sort()) {
      const id = f.endsWith(".md") ? f.slice(0, -3) : null;
      if (!id || !ID_RE.test(id)) continue;
      await this.reread(id);
    }
    this.loaded = true;
    return this.cache.size;
  }

  /** Read one file again (edited by hand); missing or unreadable → dropped (never overwritten). */
  async reread(id) {
    const f = join(this.dir, `${id}.md`);
    try {
      const t = (await stat(f)).mtimeMs;
      this.cache.set(id, fromMarkdown(id, await readFile(f, "utf8")));
      this.mtimes.set(id, t);
    } catch {
      this.cache.delete(id);
      this.mtimes.delete(id);
    }
  }

  /**
   * Pick up files edited, added or removed by hand since we last read or wrote them. Runs in the
   * change queue (a write never races a re-read). → how many projects changed.
   */
  rescan() {
    const run = this.chain.then(async () => {
      let n = 0;
      const seen = new Set();
      for (const f of await readdir(this.dir).catch(() => [])) {
        const id = f.endsWith(".md") ? f.slice(0, -3) : null;
        if (!id || !ID_RE.test(id)) continue;
        seen.add(id);
        const t = (await stat(join(this.dir, f)).catch(() => null))?.mtimeMs;
        if (t !== undefined && this.mtimes.get(id) !== t) {
          await this.reread(id);
          n++;
        }
      }
      for (const id of [...this.cache.keys()]) {
        if (!seen.has(id)) {
          this.cache.delete(id);
          this.mtimes.delete(id);
          n++;
        }
      }
      return n;
    });
    this.chain = run.catch(() => {});
    return run;
  }

  all() { return [...this.cache.values()]; }

  get(id) {
    const p = this.cache.get(id);
    if (!p) throw fail("not_found", `no project ${id}`, "no_project");
    return p;
  }

  /** Run `fn(project)` on a copy, one change at a time; write the file; → the new project. */
  change(id, fn) {
    const run = this.chain.then(async () => {
      const p = structuredClone(this.get(id));
      await fn(p);
      p.updated = this.now();
      await this.write(p);
      return p;
    });
    this.chain = run.catch(() => {});
    return run;
  }

  create(meta, body = "") {
    const run = this.chain.then(async () => {
      const m = cleanMeta(meta);
      if (!m.title) throw bad("`title` is required");
      const id = meta.id !== undefined ? String(meta.id) : slug(m.title, new Set(this.cache.keys()));
      if (!ID_RE.test(id)) throw bad("id: [a-z0-9][a-z0-9-], ≤ 48");
      if (this.cache.has(id)) throw fail("conflict", `project ${id} exists`, "exists");
      const t = this.now();
      const p = { id, status: "planned", priority: "p2", tags: [], ...m, body: checkBody(body ?? ""), todos: [], journal: [], created: t, updated: t };
      await this.write(p);
      return p;
    });
    this.chain = run.catch(() => {});
    return run;
  }

  /** Move `<id>.md` to `.trash/` (never deleted). */
  remove(id) {
    const run = this.chain.then(async () => {
      this.get(id);
      await mkdir(join(this.dir, ".trash"), { recursive: true, mode: 0o700 });
      await rename(join(this.dir, `${id}.md`), join(this.dir, ".trash", `${id}.${this.now()}.md`));
      this.cache.delete(id);
      this.mtimes.delete(id);
      return { id };
    });
    this.chain = run.catch(() => {});
    return run;
  }

  async write(p) {
    if (p.journal.length > LIMITS.journal) {
      // the oldest entries go to <id>.archive.md (appended), the file stays readable
      const old = p.journal.splice(LIMITS.journal);
      const text = old.map((e) => `### ${stamp(e.at)} · ${e.kind} · ${oneLine(e.by)}\n\n${escapeText(e.text, ENTRY_HEADS)}\n`).join("\n");
      await writeFile(join(this.dir, `${p.id}.archive.md`), `${text}\n`, { flag: "a", mode: 0o600 });
    }
    const f = join(this.dir, `${p.id}.md`);
    const tmp = `${f}.tmp-${process.pid}`;
    await writeFile(tmp, toMarkdown(p), { mode: 0o600 });
    await rename(tmp, f);
    this.cache.set(p.id, p);
    this.mtimes.set(p.id, (await stat(f)).mtimeMs);
  }
}

// ------------------------------------------------------------------ edits shared by people and agents

/** Add a journal entry (newest first). */
export function addEntry(p, { kind, text, by, at }) {
  p.journal.unshift({ at, kind, by, text });
}

/**
 * Todo edits: `add` (text or list), `done` / `reopen` / `remove` (ids or list). → what changed:
 * `{added: [ids], done: [ids], reopened, removed, unknown: [ids]}`.
 */
export function editTodos(p, d, by) {
  const list = (v) => (v === undefined || v === null ? [] : Array.isArray(v) ? v : [v]);
  const out = { added: [], done: [], reopened: [], removed: [], unknown: [] };
  let next = 1 + Math.max(0, ...p.todos.map((t) => Number(t.id.slice(1)) || 0));
  for (const text of list(d.add)) {
    const v = cleanText(text, "todo", LIMITS.todo).replace(/\s+/g, " ");
    if (p.todos.length >= LIMITS.todos) throw bad(`at most ${LIMITS.todos} todos`);
    const t = { id: `t${next++}`, text: v, done: false };
    if (by) t.by = by;
    p.todos.push(t);
    out.added.push(t.id);
  }
  const find = (id) => p.todos.find((t) => t.id === String(id));
  for (const [key, done] of [["done", true], ["reopen", false]]) {
    for (const id of list(d[key])) {
      const t = find(id);
      if (!t) { out.unknown.push(String(id)); continue; }
      t.done = done;
      if (by) t.by = by;
      out[done ? "done" : "reopened"].push(t.id);
    }
  }
  for (const id of list(d.remove)) {
    const i = p.todos.findIndex((t) => t.id === String(id));
    if (i < 0) { out.unknown.push(String(id)); continue; }
    p.todos.splice(i, 1);
    out.removed.push(String(id));
  }
  return out;
}

/** The short row the overview lists. */
export function projectRow(p) {
  const open = p.todos.filter((t) => !t.done).length;
  const last = p.journal[0];
  return {
    id: p.id, title: p.title, status: p.status, priority: p.priority, start: p.start ?? "", due: p.due ?? "",
    owner: p.owner ?? "", repo: p.repo ?? "", tags: p.tags ?? [], summary: p.summary ?? "",
    todos: { open, done: p.todos.length - open }, entries: p.journal.length,
    last: last ? { at: last.at, kind: last.kind, by: last.by, text: last.text.slice(0, 280) } : null,
    updated: p.updated ?? null,
  };
}

/** What an agent reads first: the brief (metadata, notes, open todos, recent journal). */
export function briefText(p, { entries = 8 } = {}) {
  const meta = [`status ${p.status}`, `priority ${p.priority}`, p.start && `start ${p.start}`, p.due && `due ${p.due}`, p.owner && `owner ${p.owner}`, p.repo && `repo ${p.repo}`, p.tags?.length && `tags ${p.tags.join(", ")}`].filter(Boolean).join(" · ");
  const out = [`# ${p.title} (${p.id})`, meta];
  if (p.summary) out.push(`Current status: ${p.summary}`);
  if (p.body) out.push("", p.body);
  const open = p.todos.filter((t) => !t.done);
  out.push("", "## Open todos", ...(open.length ? open.map((t) => `- [${t.id}] ${t.text}`) : ["(none)"]));
  const recent = p.journal.slice(0, entries);
  if (recent.length) out.push("", "## Recent journal (newest first)", ...recent.map((e) => `- ${stamp(e.at)} ${e.kind} (${e.by}): ${e.text.split("\n")[0].slice(0, 200)}`));
  return out.join("\n");
}

// ------------------------------------------------------------------ the hub

/**
 * The hub's handlers over a `Store`: `{topic → (msg) => reply}`.
 *   machines: `{node → {enabled, project, seen, sessions, waiting}}`, kept in `state` (saved by
 *   `saveState(state)` after each change of `enabled` / `project`).
 *   `changed()` after any change (the hub signals the panels). `stale` ms: a desk not heard from
 *   in this long counts as away (its project is not being worked on).
 */
export function makeHub({ store, state = { machines: {} }, saveState = async () => {}, changed = () => {}, stale = 30_000, now = Date.now, maxWait = 25_000 }) {
  const machines = state.machines ?? (state.machines = {});
  const waiters = new Map(); // node → [resolve]
  const actions = new Map(); // node → [{id, kind, ...}]
  const results = new Map(); // action id → {node, session?, pane?, error?, done_ms}
  let seq = 0;
  const machine = (node) => machines[node] ?? (machines[node] = { enabled: false, project: null, seen: 0, sessions: [] });
  const wake = (node) => {
    for (const r of waiters.get(node) ?? []) r();
    waiters.delete(node);
  };
  const alive = (m) => m.seen > 0 && now() - m.seen < stale;
  const live = (ss) => (ss ?? []).filter((s) => !s.exited);
  const touch = () => changed();
  // a project changed (an agent journaled, a todo, its status): the machines on it hear at once, so
  // their desks refresh the brief new agents get at start
  const changedProject = (id) => {
    touch();
    for (const n of Object.keys(machines)) if (machines[n].project === id) wake(n);
  };

  /** A machine's row for the panels. */
  const machineRow = (node) => {
    const m = machine(node);
    return { node, enabled: m.enabled, project: m.project, online: alive(m), seen: m.seen || null, agents: live(m.sessions), hooks: m.hooks ?? null };
  };
  /** Machines working on project `id` now: enabled, on it, online. */
  const workingOn = (id) => Object.keys(machines).filter((n) => machines[n].enabled && machines[n].project === id && alive(machines[n]));
  const working = () => [...new Set(Object.keys(machines).filter((n) => machines[n].enabled && machines[n].project && alive(machines[n])).map((n) => machines[n].project))].sort();

  const fullRow = (p) => {
    const nodes = workingOn(p.id);
    const agents = nodes.flatMap((n) => live(machines[n].sessions).map((s) => ({ ...s, node: n })));
    return { ...projectRow(p), working: nodes.length > 0, machines: nodes, agents };
  };

  /** The asking machine must be enabled and on `project`. → the machine. */
  const onProject = (from, project) => {
    const m = machine(from);
    if (!m.enabled) throw fail("permission_denied", `${from} is not a project machine (enable it in Projects → Machines)`, "not_enabled");
    if (!project || m.project !== project) {
      throw fail("permission_denied", m.project ? `${from} is on project ${m.project}, not ${project}` : `${from} has no project (point it at one in Projects)`, "not_on_project");
    }
    return m;
  };
  const needId = (d) => {
    const id = d?.id ?? d?.project;
    if (typeof id !== "string" || !id) throw bad("`id` is required");
    return id;
  };
  const agentBy = (from, d) => [from, d?.harness, d?.session].filter(Boolean).join(" · ");
  const save = async () => {
    await saveState({ machines: Object.fromEntries(Object.entries(machines).map(([n, m]) => [n, { enabled: m.enabled, project: m.project }])) });
  };

  const h = {
    // ---------------------------------------------------------------- panels (from mac)
    async "projects.list"() {
      const rows = store.all().map(fullRow);
      const order = (r) => [r.working ? 0 : 1, STATUSES.indexOf(r.status), r.priority, r.title.toLowerCase()];
      rows.sort((a, b) => {
        const x = order(a);
        const y = order(b);
        for (let i = 0; i < x.length; i++) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
        return 0;
      });
      return { projects: rows, machines: Object.keys(machines).sort().map(machineRow), working: working(), now: now() };
    },
    async "projects.get"(m) {
      const p = store.get(needId(m.data));
      return { ...p, ...fullRow(p), body: p.body, todos: p.todos, journal: p.journal.slice(0, Number(m.data?.entries) || 200) };
    },
    async "projects.markdown"(m) {
      return { id: needId(m.data), markdown: toMarkdown(store.get(needId(m.data))) };
    },
    async "projects.create"(m) {
      const d = m.data?.args ? { ...m.data.args } : m.data ?? {}; // a palette command sends {args, argv, context}
      const p = await store.create(d, d.body ?? "");
      touch();
      return projectRow(p);
    },
    async "projects.update"(m) {
      const d = m.data ?? {};
      const meta = cleanMeta(d);
      const p = await store.change(needId(d), (p) => {
        Object.assign(p, meta);
        if (d.body !== undefined) p.body = checkBody(d.body);
      });
      touch();
      for (const n of Object.keys(machines)) if (machines[n].project === p.id) wake(n); // desks see the new brief
      return projectRow(p);
    },
    async "projects.delete"(m) {
      const id = needId(m.data);
      if (workingOn(id).length) throw fail("busy", `project ${id} is being worked on (${workingOn(id).join(", ")}): point those machines elsewhere first`, "working");
      const r = await store.remove(id);
      for (const n of Object.keys(machines)) if (machines[n].project === id) machines[n].project = null;
      await save();
      touch();
      return r;
    },
    async "projects.todo"(m) {
      const d = m.data ?? {};
      let out;
      const p = await store.change(needId(d), (p) => { out = editTodos(p, d, "you"); });
      changedProject(needId(d));
      return { ...out, todos: p.todos };
    },
    async "projects.journal"(m) {
      const d = m.data ?? {};
      const kind = cleanKind(d.kind, "note");
      const text = cleanText(d.text);
      await store.change(needId(d), (p) => addEntry(p, { kind, text, by: "you", at: now() }));
      changedProject(needId(d));
      return { ok: true };
    },
    /** Enable / disable a machine, point it at a project (or none). */
    async "projects.machine.set"(m) {
      const d = m.data ?? {};
      const node = d.node;
      if (typeof node !== "string" || !node) throw bad("`node` is required");
      if (!machines[node]) throw fail("not_found", `no desk on ${node} has checked in (is the app placed there?)`, "no_desk");
      const mm = machine(node);
      if (d.enabled !== undefined) {
        mm.enabled = d.enabled === true;
        if (!mm.enabled) mm.project = null;
      }
      if (d.project !== undefined) {
        if (d.project === null || d.project === "") mm.project = null;
        else {
          if (!mm.enabled) throw fail("permission_denied", `${node} is not a project machine: enable it first`, "not_enabled");
          store.get(d.project);
          mm.project = d.project;
        }
      }
      await save();
      wake(node);
      touch();
      return machineRow(node);
    },
    /** Ask `node`'s desk to start an agent on its project → `{request}`; poll `projects.agent.result`. */
    async "projects.agent.start"(m) {
      const d = m.data ?? {};
      const node = d.node;
      if (typeof node !== "string" || !machines[node]) throw fail("not_found", `no desk on ${node}`, "no_desk");
      const mm = machine(node);
      if (!mm.enabled) throw fail("permission_denied", `${node} is not a project machine: enable it first`, "not_enabled");
      if (!mm.project) throw fail("permission_denied", `${node} has no project: point it at one first`, "not_on_project");
      if (d.project !== undefined && d.project !== mm.project) throw fail("permission_denied", `${node} is on project ${mm.project}, not ${d.project}`, "not_on_project");
      const a = { id: `a${++seq}-${now().toString(36)}`, kind: "start", project: mm.project, prompt: typeof d.prompt === "string" ? d.prompt.slice(0, LIMITS.entry) : "", harness: typeof d.harness === "string" ? d.harness : "" };
      actions.set(node, [...(actions.get(node) ?? []), a]);
      results.set(a.id, { node, pending: true });
      while (results.size > 200) results.delete(results.keys().next().value); // the oldest answers go
      wake(node);
      return { request: a.id, node, project: mm.project };
    },
    async "projects.agent.result"(m) {
      const r = results.get(String(m.data?.request ?? ""));
      if (!r) throw fail("not_found", "no such request", "no_request");
      return r;
    },
    async "projects.summary"() {
      const w = working();
      const enabled = Object.values(machines).filter((x) => x.enabled).length;
      const agents = Object.values(machines).filter((x) => x.enabled && alive(x)).flatMap((x) => live(x.sessions));
      const need = agents.filter((s) => s.state === "blocked").length;
      let t = `${w.length} working · ${store.all().length} projects · ${enabled} machines`;
      if (agents.length) t += ` · ${agents.length} agents`;
      if (need) t += ` · ${need} need${need === 1 ? "s" : ""} you`;
      return need ? { text: t, attention: true } : t;
    },

    // ---------------------------------------------------------------- desks
    /**
     * A desk checks in: reports its agent sessions and finished actions; gets its assignment and
     * queued actions. Waits (≤ wait_ms) while nothing changed since `version`.
     */
    async "projects.desk.sync"(m) {
      const d = m.data ?? {};
      const node = m.from;
      const mm = machine(node);
      let news = mm.seen === 0 || !alive(mm);
      mm.seen = now();
      if (Array.isArray(d.sessions)) {
        const ss = d.sessions.slice(0, 64).map((s) => ({ id: String(s.id ?? ""), harness: String(s.harness ?? ""), state: String(s.state ?? ""), mode: String(s.mode ?? ""), pane: String(s.pane ?? ""), started_by: String(s.started_by ?? ""), project: s.project ?? null }));
        if (JSON.stringify(ss) !== JSON.stringify(mm.sessions)) news = true;
        mm.sessions = ss;
      }
      if (d.hooks && typeof d.hooks === "object") {
        const h = { claude: d.hooks.claude === true, codex: d.hooks.codex === true };
        if (JSON.stringify(h) !== JSON.stringify(mm.hooks)) news = true;
        mm.hooks = h;
      }
      for (const r of Array.isArray(d.results) ? d.results : []) {
        if (results.has(r.id)) results.set(r.id, { node, session: r.session ?? null, pane: r.pane ?? null, error: r.error ?? null, done_ms: now() });
      }
      if (news) touch();
      // a project whose file went away (deleted by hand): the machine is on nothing
      if (mm.project && !store.all().some((p) => p.id === mm.project)) mm.project = null;
      const version = () => `${mm.enabled ? 1 : 0}:${mm.project ?? ""}:${mm.project ? store.get(mm.project).updated ?? 0 : 0}`;
      const reply = () => {
        const out = { enabled: mm.enabled, project: null, version: version(), actions: actions.get(node) ?? [] };
        actions.delete(node);
        if (mm.enabled && mm.project) {
          try {
            const p = store.get(mm.project);
            out.project = { id: p.id, title: p.title, repo: p.repo ?? "", brief: briefText(p) };
          } catch {
            out.project = null;
          }
        }
        return out;
      };
      const wait = Math.min(Math.max(0, Number(d.wait_ms) || 0), maxWait);
      if (wait && d.version === version() && !(actions.get(node) ?? []).length) {
        await new Promise((resolve) => {
          const t = setTimeout(resolve, wait);
          t.unref?.();
          waiters.set(node, [...(waiters.get(node) ?? []), () => { clearTimeout(t); resolve(); }]);
        });
        mm.seen = now();
      }
      return reply();
    },
    async "projects.desk.brief"(m) {
      const d = m.data ?? {};
      onProject(m.from, d.project);
      return { brief: briefText(store.get(d.project), { entries: 20 }) };
    },
    async "projects.desk.journal"(m) {
      const d = m.data ?? {};
      onProject(m.from, d.project);
      const kind = cleanKind(d.kind);
      const text = cleanText(d.text);
      const at = now();
      await store.change(d.project, (p) => addEntry(p, { kind, text, by: agentBy(m.from, d), at }));
      changedProject(d.project);
      return { project: d.project, kind, at: stamp(at) };
    },
    async "projects.desk.todo"(m) {
      const d = m.data ?? {};
      onProject(m.from, d.project);
      let out;
      const p = await store.change(d.project, (p) => { out = editTodos(p, d, agentBy(m.from, d)); });
      changedProject(d.project);
      return { ...out, open: p.todos.filter((t) => !t.done).map((t) => ({ id: t.id, text: t.text })) };
    },
    async "projects.desk.status"(m) {
      const d = m.data ?? {};
      onProject(m.from, d.project);
      const meta = cleanMeta({ summary: d.summary, status: d.status });
      if (!Object.keys(meta).length) throw bad("give `summary` and/or `status`");
      await store.change(d.project, (p) => {
        Object.assign(p, meta);
        addEntry(p, { kind: "status", text: [meta.status && `status → ${meta.status}`, meta.summary].filter(Boolean).join(": "), by: agentBy(m.from, d), at: now() });
      });
      changedProject(d.project);
      return { project: d.project, ...meta };
    },
  };
  return { handlers: h, machines, working, workingOn };
}

// ------------------------------------------------------------------ the desk (one per machine)

/** The MCP tools every project agent gets (app.toml declares the same names). */
export const TOOL_DECLS = [
  {
    name: "project_brief",
    description: "Read the project this machine is working on: status, notes, open todos and the recent journal. Call it first.",
    input: { type: "object", properties: {} },
  },
  {
    name: "project_journal",
    description: "Write to the project's journal (shown to the people running the project). Use it for anything worth keeping: progress updates, follow-ups, decisions, questions, blockers, findings. `kind` is a short word you choose (update, followup, decision, question, blocker, finding, …); `text` is markdown.",
    input: { type: "object", properties: { text: { type: "string" }, kind: { type: "string" } }, required: ["text"] },
  },
  {
    name: "project_todo",
    description: "Change the project's todo list: `add` new todos (text or list), mark ids `done`, `reopen` or `remove` them. Returns the open todos.",
    input: { type: "object", properties: { add: { type: ["string", "array"], items: { type: "string" } }, done: { type: ["string", "array"], items: { type: "string" } }, reopen: { type: ["string", "array"], items: { type: "string" } }, remove: { type: ["string", "array"], items: { type: "string" } } } },
  },
  {
    name: "project_status",
    description: "Set the project's one-line current status (`summary`) and/or its `status` (idea, planned, active, paused, blocked, done, dropped). Also journaled.",
    input: { type: "object", properties: { summary: { type: "string" }, status: { type: "string" } } },
  },
];

/** The first prompt of an agent the desk starts. */
export function startPrompt(project, ask) {
  const lines = [
    `You are working on the project "${project.title}" (${project.id}) on this machine.`,
    "Keep the project informed through the mmux project tools: project_brief (read it first), project_journal (updates, follow-ups, decisions, questions: anything worth keeping), project_todo (add / finish todos) and project_status (one-line status).",
  ];
  if (ask && ask.trim()) lines.push("", ask.trim());
  else lines.push("", "Read the brief, pick the most useful next step from the open todos, do it, and journal what you did.");
  return lines.join("\n");
}

/**
 * What a new agent on a project machine is told at start (the SessionStart hooks of
 * `mmux agents hooks install claude|codex` print it as context): the project, its brief, and how
 * to reach the project tools from the shell. ≤ ~3500 characters (mmuxd takes 4000 per app).
 */
export function startContext(node, project) {
  const brief = String(project.brief ?? "").slice(0, 2000);
  return [
    `mmux projects: this machine (${node}) is working on the project "${project.title}" (${project.id}). Everything you do here is for that project; keep it informed.`,
    "",
    brief,
    "",
    "Write to the project from your shell with `mmux tool` (run `mmux tool` alone to list the tools):",
    "  mmux tool project_brief                                     # the project now: notes, open todos, recent journal",
    `  mmux tool project_journal '{"kind": "update", "text": "…"}'   # kind: update, followup, decision, question, blocker, finding, …`,
    `  mmux tool project_todo '{"add": ["…"], "done": ["t3"]}'`,
    `  mmux tool project_status '{"summary": "one line: where it stands"}'`,
    "Journal what is worth keeping as you go: progress, follow-ups, decisions, questions, blockers.",
  ].join("\n").slice(0, 3500);
}

/**
 * Are the agent hooks (`mmux agents hooks install claude|codex`) in place on this machine, with a
 * SessionStart hook (the one that hands an agent its start context)? `read(path)` → text or throws.
 */
export function hookStatus(env, read, home) {
  const has = (paths, who) => paths.some((p) => {
    try {
      const t = read(p);
      return t.includes("SessionStart") && t.includes(`agents report --from ${who}`);
    } catch {
      return false;
    }
  });
  const claude = env.CLAUDE_CONFIG_DIR || `${home}/.claude`;
  const codex = env.CODEX_HOME || `${home}/.codex`;
  return { claude: has([`${claude}/settings.json`], "claude"), codex: has([`${codex}/hooks.json`, `${codex}/config.toml`], "codex") };
}

/** A session record → the row a desk reports. `project` is our tag (`projects/project`). */
export function sessionReport(r, app = "projects") {
  return { id: r.id, harness: r.harness, state: r.state, mode: r.mode, pane: r.pane, started_by: r.started_by?.kind ?? "", project: r.tags?.[`${app}/project`] ?? null, exited: !!r.exited };
}

/**
 * Which live sessions on this node a desk adopts (gives the project tools to): agents someone
 * started by hand (claude / codex), not ended, not controlled by an app.
 */
export function adoptable(r) {
  return !r.exited && r.started_by?.kind !== "app" && !r.controller && ["claude", "codex"].includes(r.harness);
}

/** The desk's tool handlers: each call is checked against the session's project and the desk's. */
export function deskTools({ current, session = () => undefined, ask }) {
  // → {project, session, harness} for the call, or a refusal
  const scope = async (call) => {
    const cur = current();
    if (!cur) throw fail("permission_denied", "this machine is not working on a project now", "not_on_project");
    const s = await session(call.session);
    if (s?.project && s.project !== cur.id) throw fail("permission_denied", `this session belongs to project ${s.project}; the machine moved to ${cur.id}`, "moved");
    return { project: cur.id, session: call.session, harness: s?.harness ?? "" };
  };
  const h = {
    project_brief: async (_a, call) => (await ask("projects.desk.brief", { project: (await scope(call)).project })).brief,
    project_journal: async (a, call) => {
      const r = await ask("projects.desk.journal", { ...(await scope(call)), text: a.text, kind: a.kind });
      return `journaled (${r.kind}) on ${r.project} at ${r.at}`;
    },
    project_todo: async (a, call) => {
      const r = await ask("projects.desk.todo", { ...(await scope(call)), add: a.add, done: a.done, reopen: a.reopen, remove: a.remove });
      const said = [r.added.length && `added ${r.added.join(", ")}`, r.done.length && `done ${r.done.join(", ")}`, r.reopened.length && `reopened ${r.reopened.join(", ")}`, r.removed.length && `removed ${r.removed.join(", ")}`, r.unknown.length && `unknown ${r.unknown.join(", ")}`].filter(Boolean).join("; ");
      return `${said || "no change"}\nopen todos:\n${r.open.map((t) => `- [${t.id}] ${t.text}`).join("\n") || "(none)"}`;
    },
    project_status: async (a, call) => {
      const r = await ask("projects.desk.status", { ...(await scope(call)), summary: a.summary, status: a.status });
      return `status of ${r.project} set${r.status ? ` to ${r.status}` : ""}${r.summary ? `: ${r.summary}` : ""}`;
    },
  };
  return TOOL_DECLS.map((t) => ({ ...t, timeout: "30s", handler: h[t.name] }));
}
