// projects: the parts of hub.mjs and desk.mjs that need no live socket, so test/lib.test.mjs
// runs them against a temp dir and a fake app.
//
//   a project = one markdown file `<dir>/<id>.md`: front matter (title, status, priority, dates,
//   repo, tags, summary) + your notes + two sections mmux keeps up to date: `## Todos` and
//   `## Journal` (newest first). Edit the file by hand or in the panels; both read it back.
//
//   machine (one desk each) ── projects.desk.sync (long poll) ──► hub: enabled? which projects?
//        │   (the desk reports its capacity: [config] slots / worktrees / worktree_root, per machine)
//        ├─ a working dir per project: its own git worktree (<root>/<id>), or the repo (one slot)
//        └─ starts agents for a project in its dir (MCP tools project_*), adopts agents you
//           started there (matched to a project by their cwd)
//   agent ── mmux__projects__project_journal ──► desk ── projects.desk.journal ──► hub
//        hub: the asking machine must be enabled and on that project (else refused)
//   panels (mac) ── projects.list / get / create / update / todo / journal / machine.set / agent.start
//
// A machine works on as many projects at once as it has slots, and slots > 1 need worktrees (two
// projects never share one checkout): at most Σ slots of the enabled machines are being worked on.
// Prompts, notes and journal text are never logged.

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

/**
 * Add a journal entry (newest first). Its stamp (whole seconds) is unique in the project: an entry
 * in the same second as the newest goes one second later, so `re: <stamp>` names exactly one.
 */
export function addEntry(p, { kind, text, by, at }) {
  const prev = p.journal[0]?.at;
  if (Number.isFinite(prev) && Math.floor(at / 1000) <= Math.floor(prev / 1000)) at = (Math.floor(prev / 1000) + 1) * 1000;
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

// ------------------------------------------------------------------ asks: what needs a person

/** Entry kinds that ask a person something; open until an entry answers or resolves them. */
export const ASK_KINDS = ["question", "followup", "blocker"];
/** An answer / resolution names the entry it closes on its first line: `re: <stamp of that entry>`. */
const RE_RE = /^re: (\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} UTC)\s*(?:\n|$)/;

/** The stamp an answer entry refers to (`re: <stamp>` first line), else null. */
export function replyTo(e) {
  return typeof e?.text === "string" ? RE_RE.exec(e.text)?.[1] ?? null : null;
}

/** An answer entry's text without its `re:` line. */
export const replyText = (e) => String(e?.text ?? "").replace(RE_RE, "").replace(/^\s+/, "");

/**
 * The journal's open asks (newest first): questions, follow-ups and blockers no later entry
 * answers or resolves. → entries (as in the journal).
 */
export function openAsks(journal) {
  const closed = new Set((journal ?? []).map(replyTo).filter(Boolean));
  return (journal ?? []).filter((e) => ASK_KINDS.includes(e.kind) && !closed.has(stamp(e.at)));
}

/** The entry a session (`by` ends with its id) wrote last, or null. */
export function lastBy(journal, session) {
  if (!session) return null;
  const e = (journal ?? []).find((x) => typeof x.by === "string" && (x.by === session || x.by.endsWith(` · ${session}`)));
  return e ? { at: e.at, kind: e.kind, text: e.text.slice(0, 600) } : null;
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
    asks: openAsks(p.journal).map((e) => ({ at: e.at, ref: stamp(e.at), kind: e.kind, by: e.by, text: e.text.slice(0, 1200) })),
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
  const first = (t) => String(t ?? "").split("\n").find((l) => l.trim())?.trim().slice(0, 200) ?? "";
  const asks = openAsks(p.journal);
  if (asks.length) out.push("", "## Waiting for a person (don't ask again; carry on with something else)", ...asks.slice(0, 8).map((e) => `- ${e.kind} (${e.by}): ${first(e.text)}`));
  const recent = p.journal.slice(0, entries);
  const line = (e) => {
    const ref = replyTo(e);
    if (!ref) return `- ${stamp(e.at)} ${e.kind} (${e.by}): ${first(e.text)}`;
    const q = p.journal.find((x) => stamp(x.at) === ref && !replyTo(x));
    const what = q ? `${q.kind} "${first(q.text)}"` : `the entry at ${ref}`;
    return `- ${stamp(e.at)} ${e.kind} (${e.by}) to ${what}: ${first(replyText(e)) || "(resolved)"}`;
  };
  if (recent.length) out.push("", "## Recent journal (newest first)", ...recent.map(line));
  return out.join("\n");
}

// ------------------------------------------------------------------ the hub

// ------------------------------------------------------------------ capacity (per machine)

/** `[config]` slots: how many projects a machine works on at once. */
export const SLOTS_MAX = 16;
export const DEFAULT_ROOT = "~/.mmux/worktrees";

/**
 * A desk's capacity from its own `[config]` values (per machine): `{slots, worktrees, root}`.
 * `slots` as set (1–16); `root` with `~` expanded.
 */
export function deskCapacity(config = {}, home = homedir()) {
  const n = Math.trunc(Number(config.slots));
  const slots = Number.isFinite(n) ? Math.min(SLOTS_MAX, Math.max(1, n)) : 1;
  const worktrees = config.worktrees === true || config.worktrees === "true";
  return { slots, worktrees, root: expandHome(String(config.worktree_root || DEFAULT_ROOT), home) };
}

/** Projects a machine may work on at once: its slots with worktrees, else 1 (one checkout). Unknown: 1. */
export const effectiveSlots = (cap) => (cap && cap.worktrees ? Math.min(SLOTS_MAX, Math.max(1, Math.trunc(cap.slots) || 1)) : 1);

/** "2 slots · worktrees" / "1 slot" (worktrees off: one slot, whatever `slots` says). */
export function capacityText(cap) {
  const n = effectiveSlots(cap);
  return `${n} slot${n === 1 ? "" : "s"}${cap?.worktrees ? " · worktrees" : ""}`;
}

/** How to give `node` more slots (said when it is full). */
export const raiseHint = (node, n = 2) => `mmux apps config projects slots=${n} worktrees=true --on ${node} (or the Settings form in the Apps tab)`;

/**
 * `.machines.json` → the hub's machines: `{node → {enabled, projects, capacity}}`. A file from
 * before slots (`project: id`) becomes a one-project list.
 */
export function machinesFrom(saved) {
  const out = {};
  for (const [n, m] of Object.entries(saved?.machines ?? {})) {
    const list = Array.isArray(m?.projects) ? m.projects : m?.project ? [m.project] : [];
    const cap = m?.capacity && typeof m.capacity === "object" ? { slots: Number(m.capacity.slots) || 1, worktrees: m.capacity.worktrees === true, root: String(m.capacity.root ?? "") } : null;
    out[n] = { enabled: m?.enabled === true, projects: [...new Set(list.filter((x) => typeof x === "string" && x))], capacity: cap, seen: 0, sessions: [], dirs: {} };
  }
  return out;
}

/** A desk's reported agent sessions, kept to what the pages show; true when they changed. */
function takeSessions(mm, list) {
  const ss = list.slice(0, 64).map((s) => ({ id: String(s.id ?? ""), harness: String(s.harness ?? ""), state: String(s.state ?? ""), detail: typeof s.detail === "string" ? s.detail.slice(0, 80) : null, cwd: typeof s.cwd === "string" ? s.cwd.slice(0, 512) : "", mode: String(s.mode ?? ""), pane: String(s.pane ?? ""), started_by: String(s.started_by ?? ""), project: s.project ?? null }));
  const changed = JSON.stringify(ss) !== JSON.stringify(mm.sessions);
  mm.sessions = ss;
  return changed;
}

/**
 * The hub's handlers over a `Store`: `{topic → (msg) => reply}`.
 *   machines: `{node → {enabled, projects, capacity, dirs, seen, sessions}}`, kept in `state`
 *   (saved by `saveState(state)` after each change of `enabled` / `projects` / `capacity`).
 *   `projects` is ordered (the first added first) and never longer than the machine's effective
 *   slots (`effectiveSlots(capacity)`, the desk reports its capacity at every check-in).
 *   `changed()` after any change (the hub signals the panels). `stale` ms: a desk not heard from
 *   in this long counts as away (its project is not being worked on).
 */
export function makeHub({ store, state = { machines: {} }, saveState = async () => {}, changed = () => {}, stale = 30_000, now = Date.now, maxWait = 25_000 }) {
  const machines = state.machines ?? (state.machines = {});
  const waiters = new Map(); // node → [resolve]
  const actions = new Map(); // node → [{id, kind, ...}]
  const results = new Map(); // action id → {node, session?, pane?, error?, done_ms}
  let seq = 0;
  const machine = (node) => machines[node] ?? (machines[node] = { enabled: false, projects: [], capacity: null, dirs: {}, seen: 0, sessions: [] });
  for (const m of Object.values(machines)) {
    m.projects ??= m.project ? [m.project] : [];
    delete m.project;
    m.dirs ??= {};
    m.sessions ??= [];
    m.seen ??= 0;
  }
  const on = (n, id) => machines[n].projects.includes(id);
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
    for (const n of Object.keys(machines)) if (on(n, id)) wake(n);
  };

  const slotsOf = (m) => effectiveSlots(m.capacity);
  /** A machine's row for the panels. */
  const machineRow = (node) => {
    const m = machine(node);
    const dirs = Object.fromEntries(m.projects.filter((id) => m.dirs[id]).map((id) => [id, m.dirs[id]]));
    return { node, enabled: m.enabled, projects: [...m.projects], capacity: m.capacity, slots: slotsOf(m), free: Math.max(0, slotsOf(m) - m.projects.length), dirs, online: alive(m), seen: m.seen || null, agents: live(m.sessions), hooks: m.hooks ?? null };
  };
  /** Machines working on project `id` now: enabled, on it, online. */
  const workingOn = (id) => Object.keys(machines).filter((n) => machines[n].enabled && on(n, id) && alive(machines[n]));
  /** Every project on an enabled, online machine. */
  const working = () => [...new Set(Object.keys(machines).filter((n) => machines[n].enabled && alive(machines[n])).flatMap((n) => machines[n].projects))].sort();
  /** Σ effective slots of the enabled machines: never fewer than `working().length`. */
  const slots = () => Object.values(machines).filter((m) => m.enabled).reduce((a, m) => a + slotsOf(m), 0);

  const fullRow = (p) => {
    const nodes = workingOn(p.id);
    const agents = nodes.flatMap((n) => live(machines[n].sessions).filter((s) => s.project === p.id).map((s) => ({ ...s, node: n, last: lastBy(p.journal, s.id) })));
    const dirs = nodes.map((n) => ({ node: n, dir: machines[n].dirs[p.id]?.dir ?? null, error: machines[n].dirs[p.id]?.error ?? null }));
    return { ...projectRow(p), working: nodes.length > 0, machines: nodes, dirs, agents };
  };

  const onText = (m) => (m.projects.length === 1 ? `project ${m.projects[0]}` : `projects ${m.projects.join(", ")}`);
  /** The asking machine must be enabled and on `project` (one of its projects). → the machine. */
  const onProject = (from, project) => {
    const m = machine(from);
    if (!m.enabled) throw fail("permission_denied", `${from} is not a project machine (enable it in Projects → Machines)`, "not_enabled");
    if (!project || !m.projects.includes(project)) {
      throw fail("permission_denied", m.projects.length ? `${from} is on ${onText(m)}, not ${project}` : `${from} has no project (point it at one in Projects)`, "not_on_project");
    }
    return m;
  };
  /** Room for one more project on `node`, else refused (`full`) with how to raise it. */
  const room = (node, m) => {
    if (m.projects.length < slotsOf(m)) return;
    const n = slotsOf(m);
    const why = m.capacity?.worktrees ? `${n} slot${n === 1 ? "" : "s"}` : "1 slot: without worktrees a machine works on one project (one checkout)";
    throw fail("permission_denied", `${node} is full: it works on ${onText(m)} (${why}). Remove one, or give it more slots: ${raiseHint(node, Math.min(SLOTS_MAX, Math.max(2, m.projects.length + 1)))}`, "full");
  };
  const needId = (d) => {
    const id = d?.id ?? d?.project;
    if (typeof id !== "string" || !id) throw bad("`id` is required");
    return id;
  };
  const agentBy = (from, d) => [from, d?.harness, d?.session].filter(Boolean).join(" · ");
  const save = async () => {
    await saveState({ machines: Object.fromEntries(Object.entries(machines).map(([n, m]) => [n, { enabled: m.enabled, projects: [...m.projects], capacity: m.capacity ?? null }])) });
  };

  /**
   * What needs you, across projects (the overview's and the page's "Needs you", the status line's count):
   * agents waiting (blocked: a permission prompt, a question in their pane, Claude's "trust this folder?")
   * first, then open asks newest first. Your own asks stay open for the agents but are not waiting on you.
   */
  const inboxOf = (rows) =>
    rows
      .flatMap((r) => [
        ...r.asks.filter((a) => a.by !== "you").map((a) => ({ type: "ask", project: r.id, title: r.title, ...a })),
        ...r.agents.filter((a) => a.state === "blocked" && (a.mode !== "human" || a.detail === "trust folder")).map((a) => ({ type: "agent", project: r.id, title: r.title, at: a.updated_ms ?? r.updated ?? 0, kind: a.detail === "trust folder" ? "trust" : "waiting", detail: a.detail ?? null, cwd: a.cwd ?? "", by: [a.node, a.harness, a.id].filter(Boolean).join(" · "), session: a.id, node: a.node, pane: a.pane ?? null, text: a.detail === "trust folder" ? `${a.harness === "claude" ? "Claude Code" : a.harness} asks to trust this folder before it starts` : a.last?.text ?? "" })),
      ])
      .sort((a, b) => (a.type === b.type ? (b.at ?? 0) - (a.at ?? 0) : a.type === "agent" ? -1 : 1));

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
      const inbox = inboxOf(rows);
      return { projects: rows, inbox, machines: Object.keys(machines).sort().map(machineRow), working: working(), slots: slots(), now: now() };
    },
    async "projects.get"(m) {
      const p = store.get(needId(m.data));
      return { ...p, ...fullRow(p), body: p.body, todos: p.todos, journal: p.journal.slice(0, Number(m.data?.entries) || 200) };
    },
    /**
     * A person answers an open ask (`ref`: its stamp, or `at`): `text` → an `answer` entry; else
     * `resolve` → a `resolved` entry; `todo: true` also adds the ask (or `text`) as a todo. The
     * agents read it in the journal (their brief).
     */
    async "projects.answer"(m) {
      const d = m.data ?? {};
      const id = needId(d);
      const ref = typeof d.ref === "string" ? d.ref : Number.isFinite(d.at) ? stamp(d.at) : null;
      if (!ref) throw bad("`ref` (the entry's stamp) or `at` is required");
      const text = typeof d.text === "string" && d.text.trim() ? cleanText(d.text) : "";
      if (!text && d.resolve !== true && d.todo !== true) throw bad("`text`, `resolve` or `todo` is required");
      let out = null;
      await store.change(id, (p) => {
        const e = p.journal.find((x) => stamp(x.at) === ref && ASK_KINDS.includes(x.kind)) ?? p.journal.find((x) => stamp(x.at) === ref && !replyTo(x));
        if (!e) throw fail("not_found", `no journal entry at ${ref} in ${id}`, "no_entry");
        let note = text;
        if (d.todo === true) {
          const t = editTodos(p, { add: text || e.text.split("\n").find((l) => l.trim()) || e.text }, "you");
          note = `${text ? `${text}\n\n` : ""}→ todo ${t.added.join(", ")}`;
        }
        addEntry(p, { kind: text ? "answer" : "resolved", text: `re: ${ref}${note ? `\n\n${note}` : ""}`, by: "you", at: now() });
        out = { ok: true, ref };
      });
      changedProject(id);
      return out;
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
      for (const n of Object.keys(machines)) if (on(n, p.id)) wake(n); // desks see the new brief
      return projectRow(p);
    },
    async "projects.delete"(m) {
      const id = needId(m.data);
      if (workingOn(id).length) throw fail("busy", `project ${id} is being worked on (${workingOn(id).join(", ")}): point those machines elsewhere first`, "working");
      const r = await store.remove(id);
      for (const n of Object.keys(machines)) machines[n].projects = machines[n].projects.filter((x) => x !== id);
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
    /**
     * Enable / disable a machine; its projects: `project` (exactly that one, or none with null),
     * `add` (one more, while a slot is free), `remove`. Nothing changes when a part is refused.
     */
    async "projects.machine.set"(m) {
      const d = m.data ?? {};
      const node = d.node;
      if (typeof node !== "string" || !node) throw bad("`node` is required");
      if (!machines[node]) throw fail("not_found", `no desk on ${node} has checked in (is the app placed there?)`, "no_desk");
      const mm = machine(node);
      const next = { enabled: d.enabled === undefined ? mm.enabled : d.enabled === true, projects: [...mm.projects] };
      if (!next.enabled) next.projects = [];
      const need = (what) => {
        if (!next.enabled) throw fail("permission_denied", `${node} is not a project machine: enable it first`, "not_enabled");
        if (typeof what !== "string") throw bad("a project id is required");
        store.get(what);
      };
      if (d.project !== undefined) {
        if (d.project === null || d.project === "") next.projects = [];
        else {
          need(d.project);
          next.projects = [d.project];
        }
      }
      if (d.remove !== undefined && d.remove !== null) next.projects = next.projects.filter((x) => x !== d.remove);
      if (d.add !== undefined && d.add !== null && !next.projects.includes(d.add)) {
        need(d.add);
        room(node, { ...mm, projects: next.projects });
        next.projects.push(d.add);
      }
      mm.enabled = next.enabled;
      mm.projects = next.projects;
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
      if (!mm.projects.length) throw fail("permission_denied", `${node} has no project: point it at one first`, "not_on_project");
      let project = d.project ?? null;
      if (project === null || project === "") {
        if (mm.projects.length > 1) throw bad(`\`project\` is required: ${node} works on ${mm.projects.join(", ")}`);
        project = mm.projects[0];
      }
      onProject(node, project);
      const a = { id: `a${++seq}-${now().toString(36)}`, kind: "start", project, prompt: typeof d.prompt === "string" ? d.prompt.slice(0, LIMITS.entry) : "", harness: typeof d.harness === "string" ? d.harness : "" };
      actions.set(node, [...(actions.get(node) ?? []), a]);
      results.set(a.id, { node, project, pending: true });
      while (results.size > 200) results.delete(results.keys().next().value); // the oldest answers go
      wake(node);
      return { request: a.id, node, project };
    },
    /** A person answers what an agent waits for (`{node, session, answer: "trust", allow}`): queued for
     *  that machine's desk like a start → `{request}`; poll `projects.agent.result`. */
    async "projects.agent.answer"(m) {
      const d = m.data ?? {};
      const node = d.node;
      if (typeof node !== "string" || !machines[node]) throw fail("not_found", `no desk on ${node}`, "no_desk");
      if (typeof d.session !== "string" || !d.session) throw bad("`session` is required");
      if (d.answer !== "trust") throw bad("`answer` must be \"trust\" (the only question a page answers)");
      const a = { id: `a${++seq}-${now().toString(36)}`, kind: "answer", session: d.session, answer: d.answer, allow: d.allow !== false };
      actions.set(node, [...(actions.get(node) ?? []), a]);
      results.set(a.id, { node, pending: true });
      while (results.size > 200) results.delete(results.keys().next().value);
      wake(node);
      return { request: a.id, node };
    },
    async "projects.agent.result"(m) {
      const r = results.get(String(m.data?.request ?? ""));
      if (!r) throw fail("not_found", "no such request", "no_request");
      return r;
    },
    async "projects.summary"() {
      // most urgent first (the sidebar cuts it short): who needs you, what's running, then the totals
      const n = (k, one, many = `${one}s`) => `${k} ${k === 1 ? one : many}`;
      const enabled = Object.values(machines).filter((x) => x.enabled).length;
      const agents = Object.values(machines).filter((x) => x.enabled && alive(x)).flatMap((x) => live(x.sessions));
      const need = inboxOf(store.all().map(fullRow)).length;
      const busy = agents.filter((s) => s.state === "working").length;
      const parts = [];
      if (need) parts.push(`${need} need${need === 1 ? "s" : ""} you`);
      if (busy) parts.push(`${n(busy, "agent")} working`);
      parts.push(n(store.all().length, "project"), n(enabled, "machine"));
      const t = parts.join(" · ");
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
        if (takeSessions(mm, d.sessions)) news = true;
      }
      if (d.hooks && typeof d.hooks === "object") {
        const h = { claude: d.hooks.claude === true, codex: d.hooks.codex === true };
        if (JSON.stringify(h) !== JSON.stringify(mm.hooks)) news = true;
        mm.hooks = h;
      }
      for (const r of Array.isArray(d.results) ? d.results : []) {
        if (results.has(r.id)) results.set(r.id, { node, project: results.get(r.id).project ?? null, session: r.session ?? null, pane: r.pane ?? null, error: r.error ?? null, done_ms: now() });
      }
      let save_ = false;
      if (d.capacity && typeof d.capacity === "object") {
        const c = { slots: Math.min(SLOTS_MAX, Math.max(1, Math.trunc(Number(d.capacity.slots)) || 1)), worktrees: d.capacity.worktrees === true, root: String(d.capacity.root ?? "").slice(0, 1024) };
        if (JSON.stringify(c) !== JSON.stringify(mm.capacity)) {
          mm.capacity = c;
          news = save_ = true;
        }
      }
      if (Array.isArray(d.dirs)) {
        const dirs = {};
        for (const x of d.dirs.slice(0, 64)) if (typeof x?.id === "string") dirs[x.id] = { dir: typeof x.dir === "string" && x.dir ? x.dir.slice(0, 1024) : null, error: typeof x.error === "string" && x.error ? x.error.slice(0, 500) : null };
        if (JSON.stringify(dirs) !== JSON.stringify(mm.dirs)) news = true;
        mm.dirs = dirs;
      }
      // projects whose file went away (deleted by hand) and, when the machine's capacity went down,
      // the newest beyond its slots: never more worked on than slots
      const keep = mm.projects.filter((id) => store.all().some((p) => p.id === id)).slice(0, slotsOf(mm));
      if (keep.length !== mm.projects.length) {
        mm.projects = keep;
        news = save_ = true;
      }
      if (save_) await save();
      if (news) touch();
      const version = () => `${mm.enabled ? 1 : 0}:${mm.projects.map((id) => `${id}@${store.get(id).updated ?? 0}`).join(",")}`;
      const reply = () => {
        const out = { enabled: mm.enabled, projects: [], version: version(), actions: actions.get(node) ?? [] };
        actions.delete(node);
        if (mm.enabled) {
          for (const id of mm.projects) {
            try {
              const p = store.get(id);
              out.projects.push({ id: p.id, title: p.title, repo: p.repo ?? "", brief: briefText(p) });
            } catch {
              // deleted meanwhile
            }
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
    /** A desk's agent sessions changed (one blocked, one ended): shown at once, not at its next check-in. */
    async "projects.desk.sessions"(m) {
      const mm = machine(m.from);
      mm.seen = now();
      if (!Array.isArray(m.data?.sessions)) throw bad("`sessions` is required");
      if (takeSessions(mm, m.data.sessions)) touch();
      return { ok: true };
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
  return { handlers: h, machines, working, workingOn, slots };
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
    description: "Write to the project's journal (shown to the people running the project). Use it for anything worth keeping: progress updates, follow-ups, decisions, questions, blockers, findings. `kind` is a short word you choose (update, followup, decision, question, blocker, finding, …); `text` is markdown. Something a person must decide or answer goes in its own `question` (or `blocker`) entry: those reach them as \"needs you\"; inside an update nobody is asked.",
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
    "Keep the project informed through the mmux project tools: project_brief (read it first), project_journal (updates, follow-ups, decisions: anything worth keeping; a question for a person as its own \"question\" entry, so they are asked), project_todo (add / finish todos) and project_status (one-line status).",
  ];
  if (ask && ask.trim()) lines.push("", ask.trim());
  else lines.push("", "Read the brief, pick the most useful next step from the open todos, do it, and journal what you did.");
  return lines.join("\n");
}

const TOOL_LINES = [
  "Write to the project from your shell with `mmux tool` (run `mmux tool` alone to list the tools):",
  "  mmux tool project_brief                                     # the project now: notes, open todos, recent journal",
  `  mmux tool project_journal '{"kind": "update", "text": "…"}'   # kind: update, followup, decision, question, blocker, finding, …`,
  `  mmux tool project_todo '{"add": ["…"], "done": ["t3"]}'`,
  `  mmux tool project_status '{"summary": "one line: where it stands"}'`,
  "Journal what is worth keeping as you go: progress, follow-ups, decisions, questions, blockers.",
];

/**
 * What a new agent on a one-project machine is told at start (the SessionStart hooks of
 * `mmux agents hooks install claude|codex` print it as context): the project, its brief, and how
 * to reach the project tools from the shell. ≤ ~3500 characters (mmuxd takes 4000 per entry).
 */
export function startContext(node, project) {
  const brief = String(project.brief ?? "").slice(0, 2000);
  return [
    `mmux projects: this machine (${node}) is working on the project "${project.title}" (${project.id}). Everything you do here is for that project; keep it informed.`,
    "",
    brief,
    "",
    ...TOOL_LINES,
  ].join("\n").slice(0, 3500);
}

/** The start context of an agent started in project `project`'s dir on a machine with several projects. */
export function dirContext(node, project, dir) {
  const brief = String(project.brief ?? "").slice(0, 2000);
  return [
    `mmux projects: you are in ${dir}, the working dir of the project "${project.title}" (${project.id}) on ${node}. Everything you do here is for that project; keep it informed. Stay in this dir: this machine works on other projects in other dirs.`,
    "",
    brief,
    "",
    ...TOOL_LINES,
  ].join("\n").slice(0, 3500);
}

/** The start context of an agent started outside every project dir on a machine with several projects. */
export function machineContext(node, projects, dirs) {
  const lines = projects.map((p) => {
    const d = dirs.get?.(p.id) ?? dirs[p.id];
    return `- "${p.title}" (${p.id}): ${d?.dir ? `cd ${d.dir}` : `no working dir here${d?.error ? ` (${d.error})` : ""}`}`;
  });
  return [
    `mmux projects: this machine (${node}) works on ${projects.length} projects at once, each in its own dir:`,
    ...lines,
    "",
    "This session is in none of them, so it has no project tools. To work on a project, start the agent inside that project's dir: it then gets the project's brief and its tools (`mmux tool`).",
  ].join("\n").slice(0, 3500);
}

/**
 * The start contexts a desk keeps in mmuxd (`agents.context.set {text, cwd?}`): one project →
 * one machine-wide entry (as before slots); several → a machine-wide one listing them and one per
 * project dir. → `[{cwd: dir | null, text}]`.
 */
export function contextEntries(node, projects, dirs) {
  if (!projects.length) return [];
  if (projects.length === 1) return [{ cwd: null, text: startContext(node, projects[0]) }];
  const out = [{ cwd: null, text: machineContext(node, projects, dirs) }];
  for (const p of projects) {
    const d = dirs.get?.(p.id) ?? dirs[p.id];
    if (d?.dir) out.push({ cwd: d.dir, text: dirContext(node, p, d.dir) });
  }
  return out;
}

// ------------------------------------------------------------------ working dirs (one per project)

/** `dir` is `path` or one of its parents (plain paths, no trailing `/`). */
export const under = (path, dir) => !!path && !!dir && (path === dir || path.startsWith(dir.endsWith("/") ? dir : `${dir}/`));

/**
 * Which of the machine's projects a session in `cwd` belongs to: the project whose dir holds it
 * (real paths; the longest dir wins); else, on a machine with one project, that one (any session
 * there works on it); else none (not adopted: no tools, no tag). `real(p)` → the real path.
 */
export function projectForCwd(cwd, projects, dirs, real = (p) => p) {
  const at = (id) => dirs.get?.(id) ?? dirs[id];
  let best = null;
  if (cwd) {
    const c = real(cwd);
    for (const p of projects) {
      const d = at(p.id)?.dir;
      if (d && under(c, d) && (!best || d.length > at(best.id).dir.length)) best = p;
    }
  }
  if (best) return best;
  return projects.length === 1 ? projects[0] : null;
}

/**
 * Project `p`'s working dir on this machine → `{id, dir, error?}`. With worktrees: `<root>/<id>`,
 * a `git worktree` of the project's repo on branch `projects/<id>` (the existing worktree of that
 * branch, or the existing dir when it is already a worktree of the repo; nothing is ever removed
 * or overwritten). Without: the repo itself. `io`: `{git(args) → stdout (throws), isDir(p),
 * exists(p), mkdir(p), real(p)}`.
 */
export async function workDir(p, cap, io) {
  const repo = expandHome(String(p.repo ?? "").trim());
  if (!repo) return cap.worktrees ? { id: p.id, dir: null, error: "the project has no repo (set it on the project's page)" } : { id: p.id, dir: null };
  if (!io.isDir(repo)) return { id: p.id, dir: null, error: `repo ${p.repo} is not a directory here` };
  if (!cap.worktrees) return { id: p.id, dir: io.real(repo) };
  let top;
  try {
    top = (await io.git(["-C", repo, "rev-parse", "--show-toplevel"])).trim();
  } catch {
    return { id: p.id, dir: null, error: `repo ${p.repo} is not a git repo (worktrees need one)` };
  }
  const branch = `projects/${p.id}`;
  const dir = join(cap.root, p.id);
  const listed = () => io.git(["-C", top, "worktree", "list", "--porcelain"]).then((t) => t.split("\n\n").map((b) => ({ path: /^worktree (.*)$/m.exec(b)?.[1], branch: /^branch refs\/heads\/(.*)$/m.exec(b)?.[1] })).filter((w) => w.path));
  try {
    const wts = await listed();
    // the branch already has a worktree (made here before, or by hand elsewhere): that one
    const has = wts.find((w) => w.branch === branch);
    if (has) return { id: p.id, dir: io.real(has.path) };
    if (io.exists(dir)) {
      const real = io.real(dir);
      if (wts.some((w) => io.real(w.path) === real)) return { id: p.id, dir: real };
      return { id: p.id, dir: null, error: `${dir} exists and is not a worktree of ${p.repo} (left as it is)` };
    }
    io.mkdir(cap.root);
    let known = true;
    try {
      await io.git(["-C", top, "rev-parse", "--verify", "--quiet", `refs/heads/${branch}`]);
    } catch {
      known = false;
    }
    await io.git(known ? ["-C", top, "worktree", "add", dir, branch] : ["-C", top, "worktree", "add", dir, "-b", branch]);
    return { id: p.id, dir: io.real(dir) };
  } catch (e) {
    return { id: p.id, dir: null, error: `git worktree for ${p.id}: ${String(e?.message ?? e).split("\n").filter(Boolean).slice(-1)[0] ?? "failed"}`.slice(0, 300) };
  }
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
  return { id: r.id, harness: r.harness, state: r.state, detail: r.state === "blocked" ? r.detail ?? null : null, cwd: r.cwd ?? "", mode: r.mode, pane: r.pane, started_by: r.started_by?.kind ?? "", project: r.tags?.[`${app}/project`] ?? null, exited: !!r.exited };
}

/**
 * Which live sessions on this node a desk adopts (gives the project tools to): agents someone
 * started by hand (claude / codex), not ended, not controlled by an app.
 */
export function adoptable(r) {
  return !r.exited && r.started_by?.kind !== "app" && !r.controller && ["claude", "codex"].includes(r.harness);
}

/**
 * The desk's tool handlers: each call is checked against the session's project and the desk's.
 * `current()` → the machine's projects now (`[{id, …}]`, empty: none); `session(id)` → `{project,
 * harness}` (its tag).
 */
export function deskTools({ current, session = () => undefined, ask }) {
  // → {project, session, harness} for the call, or a refusal
  const scope = async (call) => {
    const list = current() ?? [];
    if (!list.length) throw fail("permission_denied", "this machine is not working on a project now", "not_on_project");
    const s = await session(call.session);
    let project = s?.project;
    if (!project) {
      if (list.length > 1) throw fail("permission_denied", `this agent session has no project: this machine works on ${list.map((p) => p.id).join(", ")}; start the agent inside one project's dir`, "no_project");
      project = list[0].id;
    }
    if (!list.some((p) => p.id === project)) throw fail("permission_denied", `this session belongs to project ${project}; the machine no longer works on it (it works on ${list.map((p) => p.id).join(", ")})`, "moved");
    return { project, session: call.session, harness: s?.harness ?? "" };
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
