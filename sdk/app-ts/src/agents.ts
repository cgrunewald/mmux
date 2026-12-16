// Agent sessions from an app (CONTRACTS §17; bead f51): start, attach, list, watch and tag coding-agent
// sessions (Claude Code, Codex, a generic program) in daemon panes, read their typed events, steer them
// (send, approve, deny, interrupt, stop, resume), and give the agent MCP tools whose handlers run in this
// process. The same surface as the Rust SDK's `mmux_app_sdk::agents`. Every call works on any machine
// (§18): `app.agents` is this node, `app.machine(node).agents` that node, `app.machines(sel).agents`
// fans out.
//
//   app.agents.start({harness, prompt, tools}) ── agents.start ──► AgentSession (this app controls it)
//     tools: bus.serve("agent.tool.*") first (the role must declare it), handlers kept here by session
//   agent calls mmux__<app>__<name> ── MCP bridge ── bus request agent.tool.<name> {session, args}
//     ──► this process: the handler (its throw → isError; per-tool timeout) ──► the reply
//   session.events({since}) ── agents.events{session, since_seq} ──► one-shot NDJSON socket
//     EOF / lagged / daemon restart ──► reopen with since_seq = the last seq seen (no gap, no dup)
//   app socket reconnect (daemon restart) ──► agents.tools.add again for every session with tools
//   control verb while a human types ──► HumanHasControl (busy, human_has_control).retryAfterRelease()
//
// Payload text (prompts, tool arguments and results) is never logged by the SDK.
import * as net from "node:net";
import * as readline from "node:readline";
import type { AgentDone, AgentInfo, Agents, InboundMsg, Pane } from "./index.js";
import type { Duration } from "./core.js";
import type { App } from "./index.js"; // f51: types only from index (no ESM cycle)
import { ErrorCodes, parseDuration, RpcError } from "./core.js"; // f51

// -------------------------------------------------------------------- types

export type AgentState = "working" | "blocked" | "idle" | "done";
export type AgentMode = "auto" | "paused" | "human";
/** §17.6: what app control does while a human types (default `pause`). */
export type YieldPolicy = "pause" | "continue";

/** The app instance steering a session (§18.4: the node is part of it). */
export interface AgentController {
  app: string;
  role: string;
  node: string;
}

/** One agent session record (§17.1). Tag keys are stored keys: an app's are `<app>/<key>`. */
export interface AgentSessionRecord {
  id: string;
  node: string;
  pane: string;
  address: string;
  harness: string;
  harness_session?: string;
  cwd: string;
  argv_hint: string;
  started_by: { kind: "app" | "human" | "detected"; app?: string; role?: string };
  controller: AgentController | null;
  mode: AgentMode;
  state: AgentState;
  exited?: { code: number | null };
  tags: Record<string, string>;
  created_ms: number;
  updated_ms: number;
  seq: number;
  yield?: YieldPolicy;
}

interface EventBase {
  session: string;
  /** Per session, from 1, no gaps. */
  seq: number;
  /** Daemon epoch ms. */
  at: number;
  source: "hook" | "mcp" | "osc" | "heuristic" | "daemon";
}

/** One `agent.event` (§17.3): lengths, never text. */
export type AgentEvent = EventBase &
  (
    | { kind: "started"; harness_session?: string }
    | { kind: "prompt"; text_len: number }
    | { kind: "tool"; name: string; phase: "pre" | "post"; ok?: boolean; ms?: number }
    | { kind: "permission"; id: string; tool: string; detail: string }
    | { kind: "permission_resolved"; id: string; decision: string; by: "app" | "human" }
    | { kind: "message"; role: string; len: number }
    | { kind: "state"; state: AgentState; detail?: string }
    | { kind: "human_input" }
    | { kind: "mode"; mode: AgentMode }
    | { kind: "tagged"; set: Record<string, string>; removed: string[] }
    | { kind: "exited"; code: number | null }
  );

export type AgentEventKind = AgentEvent["kind"];

/** One `agents.watch` item: a record created, changed, or dropped (`removed`). */
export interface SessionChange {
  session: AgentSessionRecord;
  removed?: boolean;
}

/**
 * `sessions.list` / `watch` filter (§17.2, AND across fields). `tags`: a key without `/` is this app's
 * own (`bead` → `<app>/bead`), a key with `/` is a stored key as is (`other-app/k`); `"*"` = any value.
 * `rawTags`: stored keys as given (a user's bare `team`).
 */
export interface SessionFilter {
  tags?: Record<string, string>;
  rawTags?: Record<string, string>;
  harness?: string;
  state?: AgentState;
  node?: string;
  started_by?: "app" | "human" | "detected";
  controller_app?: string;
}

/** What a tool handler gets besides the arguments. */
export interface ToolCall {
  /** The agent session that called it. */
  session: string;
  /** The tool's name (without the `mmux__<app>__` prefix). */
  tool: string;
  /** The node the call came from (the session's). */
  from: string;
  msg: InboundMsg;
}

/**
 * A tool the agent sees as `mmux__<app>__<name>` (§17.7). The handler runs in this process: its return
 * value is the result (a string → text; an object → text + structuredContent; `{content, isError}` as
 * given); a throw → an `isError` result. `timeout` (default 60 s, ≤ 600 s) bounds it here and in the daemon.
 */
export interface AgentTool<A = any> {
  /** `[a-z0-9_]{1,48}`. */
  name: string;
  description?: string;
  /** JSON Schema of the arguments (default `{type: "object"}`). */
  input?: Record<string, unknown>;
  timeout?: Duration;
  handler: (args: A, call: ToolCall) => unknown;
}

export interface StartOpts {
  /** `claude` | `codex` | `generic` (argv in `args`). */
  harness: string;
  /** The first prompt, typed once the agent runs. */
  prompt?: string;
  cwd?: string;
  env?: Record<string, string>;
  model?: string;
  /** `generic`: the argv; others: extra flags. */
  args?: string[];
  /** The mmux Session to put the pane in (default: the app's own). */
  session?: string;
  /** A session of its own, `app:<app>/<session_name>`, instead of the app's shared one. */
  session_name?: string;
  /** This app's tags (stored as `<app>/<key>`). */
  tags?: Record<string, string>;
  tools?: AgentTool[];
  yield?: YieldPolicy;
}

export interface AttachOpts {
  yield?: YieldPolicy;
  /** Tools to add once attached. */
  tools?: AgentTool[];
}

/** Events of one session: `for await (const ev of stream)`; ends after `exited` or `close()`. */
export interface EventStream extends AsyncIterable<AgentEvent> {
  /** The last seq delivered (resume point). */
  readonly lastSeq: number;
  /** Times the stream reopened (EOF, lagged, daemon restart). */
  readonly reconnects: number;
  /** Times the daemon's ring no longer held the next seq (older events dropped). */
  readonly gaps: number;
  close(): void;
  /** Drop the connection as a daemon restart would (tests): the stream reopens from `lastSeq`. */
  dropConnection(): void;
}

/** A watch: the snapshot, then changes; reopens (snapshot again) after a daemon restart. */
export interface SessionWatch extends AsyncIterable<SessionChange> {
  close(): void;
}

/** `waitDone` on a session: today's `AgentDone` plus the record. */
export interface SessionDone extends AgentDone {
  session: AgentSessionRecord;
}

// ------------------------------------------------------------------ errors

/** `busy` reason `human_has_control`: a human typed into the pane (§17.6). */
export class HumanHasControl extends RpcError {
  constructor(
    readonly session: AgentSession,
    cause: RpcError,
    private readonly retry: () => Promise<unknown>,
  ) {
    super(cause.code, cause.message, cause.data);
    this.name = "HumanHasControl";
  }

  /** Wait until the user releases control (or the human goes idle), then run the same call again. */
  async retryAfterRelease(opts: { timeout?: Duration } = {}): Promise<unknown> {
    await this.session.waitFor((r) => r.mode === "auto" || r.exited !== undefined || (r.mode === "human" && r.yield === "continue"), opts);
    return this.retry();
  }
}

// ------------------------------------------------------------------ helpers

const TOOL_TOPIC = "agent.tool.";
const TOOL_PATTERN = "agent.tool.*";
const TOOL_TIMEOUT_MS = 60_000;
const TOOL_TIMEOUT_MAX_MS = 600_000;
const HUMAN = "human_has_control";

function agMs(d: Duration, what: string): number {
  const v = parseDuration(d);
  if (v === undefined) throw RpcError.of("invalid_params", `${what}: not a duration: ${JSON.stringify(d)}`);
  return v;
}

function agSleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, Math.max(0, ms)));
}

function agRpc(e: unknown): RpcError {
  if (e instanceof RpcError) return e;
  return new RpcError(ErrorCodes.Internal, e instanceof Error ? e.message : String(e));
}

/** The wire filter: own tag keys get the `<app>/` prefix. */
export function wireFilter(app: string, f: SessionFilter = {}): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  const tags: Record<string, string> = {};
  for (const [k, v] of Object.entries(f.tags ?? {})) tags[k.includes("/") ? k : `${app}/${k}`] = v;
  Object.assign(tags, f.rawTags ?? {});
  if (Object.keys(tags).length) out.tags = tags;
  for (const k of ["harness", "state", "node", "started_by", "controller_app"] as const) if (f[k] !== undefined) out[k] = f[k];
  return out;
}

function toolDecl(t: AgentTool): Record<string, unknown> {
  const d: Record<string, unknown> = { name: t.name, description: t.description ?? "", input_schema: t.input ?? { type: "object" } };
  if (t.timeout !== undefined) d.timeout_ms = Math.min(agMs(t.timeout, `tool ${t.name} timeout`), TOOL_TIMEOUT_MAX_MS);
  return d;
}

/** Apply an event to a record copy (state, mode, exit, tags, seq). */
function applyEvent(r: AgentSessionRecord, ev: AgentEvent): void {
  r.seq = Math.max(r.seq, ev.seq);
  switch (ev.kind) {
    case "state":
      r.state = ev.state;
      return;
    case "mode":
      r.mode = ev.mode;
      return;
    case "exited":
      r.exited = { code: ev.code ?? null };
      return;
    case "tagged":
      for (const k of ev.removed ?? []) delete r.tags[k];
      Object.assign(r.tags, ev.set ?? {});
      return;
    case "started":
      if (ev.harness_session) r.harness_session = ev.harness_session;
      return;
    default:
      return;
  }
}

/** Lines of a socket as parsed JSON; `null` at EOF. */
function lineReader(sock: net.Socket): { next(): Promise<any | null>; close(): void } {
  const rl = readline.createInterface({ input: sock, crlfDelay: Infinity });
  const it = rl[Symbol.asyncIterator]();
  return {
    async next() {
      for (;;) {
        const r = await it.next().catch(() => ({ done: true, value: undefined }));
        if (r.done) return null;
        const line = String(r.value).trim();
        if (!line) continue;
        try {
          return JSON.parse(line);
        } catch {
          continue;
        }
      }
    },
    close() {
      rl.close();
      sock.destroy();
    },
  };
}

function agConnect(path: string): Promise<net.Socket> {
  return new Promise((resolve, reject) => {
    const s = net.createConnection(path);
    s.once("connect", () => {
      s.removeAllListeners("error");
      s.on("error", () => {});
      resolve(s);
    });
    s.once("error", (e) => reject(new RpcError(ErrorCodes.RelayDown, `stream socket: ${e.message}`, { code: "relay_down" })));
  });
}

// ------------------------------------------------------------------ the node a call runs on

/** How an `Agents` reaches its node: the app socket (local) or `remote.call` (`app.machine(node)`). */
export interface AgentsPort {
  readonly app: App;
  /** `undefined` = this node. */
  readonly node: string | undefined;
  call<R = any>(method: string, params: unknown, timeoutMs?: number): Promise<R>;
}

// ------------------------------------------------------------------ tool registry (one per App)

interface SessionTools {
  port: AgentsPort;
  tools: Map<string, AgentTool>;
}

class ToolRegistry {
  sessions = new Map<string, SessionTools>();
  /** Tools of `agents.start` calls in flight (the agent may call before the start returns). */
  pending: AgentTool[][] = [];
  private serving: Promise<void> | null = null;

  constructor(private app: App) {
    app.onReconnect(() => void this.reAddAll());
  }

  /** `bus.serve("agent.tool.*")` once; a role without it in `serve` gets a clear error. */
  ensureServing(): Promise<void> {
    if (!this.serving) {
      this.serving = this.app.serve(TOOL_PATTERN, (msg) => this.dispatch(msg)).catch((e) => {
        this.serving = null;
        const err = agRpc(e);
        if (err.kind === "invalid_params") {
          throw RpcError.of(
            "invalid_params",
            `role ${this.app.role} of app ${this.app.app} must declare serve = ["${TOOL_PATTERN}"] in app.toml to give agents tools (CONTRACTS §17.7): ${err.message}`,
            "serve_missing",
          );
        }
        throw err;
      });
    }
    return this.serving;
  }

  add(session: string, port: AgentsPort, tools: AgentTool[]): void {
    const e = this.sessions.get(session) ?? { port, tools: new Map() };
    for (const t of tools) e.tools.set(t.name, t);
    this.sessions.set(session, e);
  }

  remove(session: string, names?: string[]): void {
    const e = this.sessions.get(session);
    if (!e) return;
    if (!names) {
      this.sessions.delete(session);
      return;
    }
    for (const n of names) e.tools.delete(n);
    if (!e.tools.size) this.sessions.delete(session);
  }

  private find(session: string, name: string): AgentTool | undefined {
    const own = this.sessions.get(session)?.tools.get(name);
    if (own) return own;
    for (const p of this.pending) for (const t of p) if (t.name === name) return t;
    for (const e of this.sessions.values()) {
      const t = e.tools.get(name);
      if (t) return t;
    }
    return undefined;
  }

  private async dispatch(msg: InboundMsg): Promise<unknown> {
    const name = msg.topic.startsWith(TOOL_TOPIC) ? msg.topic.slice(TOOL_TOPIC.length) : msg.topic;
    const data = (msg.data ?? {}) as { session?: string; args?: unknown };
    const session = String(data.session ?? "");
    const tool = this.find(session, name);
    if (!tool) throw RpcError.of("not_found", `no handler for agent tool ${name}`);
    const limit = Math.min(tool.timeout === undefined ? TOOL_TIMEOUT_MS : agMs(tool.timeout, "timeout"), TOOL_TIMEOUT_MAX_MS);
    let timer: NodeJS.Timeout | undefined;
    const late = new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(RpcError.of("timeout", `agent tool ${name}: no result within ${limit} ms`)), limit);
    });
    try {
      const r = await Promise.race([Promise.resolve().then(() => tool.handler(data.args ?? {}, { session, tool: name, from: msg.from, msg })), late]);
      return r === undefined ? null : r;
    } finally {
      clearTimeout(timer);
    }
  }

  /** After a daemon restart the daemon's tool tables are empty: add every session's tools again. */
  async reAddAll(): Promise<void> {
    for (const [id] of [...this.sessions]) await this.reAdd(id);
  }

  async reAdd(session: string): Promise<void> {
    const e = this.sessions.get(session);
    if (!e || !e.tools.size) return;
    try {
      await this.ensureServing();
      await e.port.call("agents.tools.add", { session, tools: [...e.tools.values()].map(toolDecl) });
    } catch (err) {
      const r = agRpc(err);
      if (r.kind === "not_found" || r.kind === "permission_denied") this.sessions.delete(session); // exited / gone / no longer ours
    }
  }
}

const registries = new WeakMap<App, ToolRegistry>();

function registry(app: App): ToolRegistry {
  let r = registries.get(app);
  if (!r) {
    r = new ToolRegistry(app);
    registries.set(app, r);
  }
  return r;
}

// ------------------------------------------------------------------ one session

/** A handle on one agent session (from `start`, `attach`, `resume` or `session(id)`). */
export class AgentSession {
  /** The last record seen (updated by calls, `refresh()`, `waitFor`). */
  record: AgentSessionRecord;

  constructor(
    readonly port: AgentsPort,
    record: AgentSessionRecord | string,
  ) {
    this.record = typeof record === "string" ? ({ id: record, tags: {}, seq: 0 } as unknown as AgentSessionRecord) : record;
  }

  get id(): string {
    return this.record.id;
  }

  /** The node the session runs on. */
  get node(): string {
    return this.record.node ?? this.port.node ?? this.port.app.node;
  }

  get pane(): string {
    return this.record.pane;
  }

  /** This app's own tags (the `<app>/` prefix removed). */
  get ownTags(): Record<string, string> {
    const pre = `${this.port.app.app}/`;
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(this.record.tags ?? {})) if (k.startsWith(pre)) out[k.slice(pre.length)] = v;
    return out;
  }

  /** `agents.sessions.get`. */
  async refresh(): Promise<AgentSessionRecord> {
    this.record = await this.port.call<AgentSessionRecord>("agents.sessions.get", { session: this.id });
    return this.record;
  }

  /** A control verb; `busy human_has_control` → `HumanHasControl` (its `retryAfterRelease()` repeats it). */
  private async control<R>(method: string, params: Record<string, unknown>): Promise<R> {
    const run = (): Promise<R> => this.port.call<R>(method, { session: this.id, ...params });
    try {
      return await run();
    } catch (e) {
      const err = agRpc(e);
      if (err.reason === HUMAN) throw new HumanHasControl(this, err, run);
      throw err;
    }
  }

  /** Type `text` into the agent as a prompt. */
  async send(text: string): Promise<void> {
    await this.control("agents.send", { text });
  }

  /** Approve the permission prompt `id` (from a `permission` event). Grant `agents.approve`. */
  async approve(id: string): Promise<void> {
    await this.control("agents.approve", { id });
  }

  async deny(id: string): Promise<void> {
    await this.control("agents.deny", { id });
  }

  /** End the agent's current turn. */
  async interrupt(): Promise<void> {
    await this.control("agents.interrupt", {});
  }

  /** Stop the agent (a pane the session spawned is killed). */
  async stop(): Promise<void> {
    await this.control("agents.stop", {});
  }

  /** Resume an exited session with its harness session id → the new session (tools carried over). */
  async resume(): Promise<AgentSession> {
    const rec = await this.control<AgentSessionRecord>("agents.resume", {});
    const next = new AgentSession(this.port, rec);
    const reg = registries.get(this.port.app);
    const old = reg?.sessions.get(this.id);
    if (reg && old?.tools.size) {
      await next.tools.add([...old.tools.values()]);
      reg.remove(this.id);
    }
    return next;
  }

  /** Set / remove this app's tags (keys are stored as `<app>/<key>`). → the record. */
  async tag(edit: { set?: Record<string, string>; remove?: string[] }): Promise<AgentSessionRecord> {
    this.record = await this.port.call<AgentSessionRecord>("agents.tag", { session: this.id, set: edit.set ?? {}, remove: edit.remove ?? [] });
    return this.record;
  }

  /** Stop controlling the session; its tools from this app go away. */
  async detach(): Promise<void> {
    await this.port.call("agents.detach", { session: this.id });
    registries.get(this.port.app)?.remove(this.id);
  }

  /** Tools the agent can call, handled in this process (grant `agents.tools`, role serves `agent.tool.*`). */
  get tools(): { add(tools: AgentTool[]): Promise<void>; remove(names: string[]): Promise<void> } {
    return {
      add: async (tools) => {
        const reg = registry(this.port.app);
        await reg.ensureServing();
        reg.add(this.id, this.port, tools);
        try {
          await this.port.call("agents.tools.add", { session: this.id, tools: tools.map(toolDecl) });
        } catch (e) {
          reg.remove(
            this.id,
            tools.map((t) => t.name),
          );
          throw e;
        }
      },
      remove: async (names) => {
        await this.port.call("agents.tools.remove", { session: this.id, names });
        registries.get(this.port.app)?.remove(this.id, names);
      },
    };
  }

  /**
   * Events from `since` (default 0: the ring's replay, then live), in order. A dropped stream (EOF,
   * `lagged`, daemon restart) reopens from the last seq seen, so nothing is missed or repeated.
   */
  events(opts: { since?: number } = {}): EventStream {
    return new SessionEvents(this, opts.since ?? 0);
  }

  /** Until `cond` (a state, or a predicate on the record) holds. → the record. */
  async waitFor(cond: AgentState | ((r: AgentSessionRecord, ev?: AgentEvent) => boolean), opts: { timeout?: Duration } = {}): Promise<AgentSessionRecord> {
    const test = typeof cond === "string" ? (r: AgentSessionRecord) => r.state === cond || (cond === "done" && r.exited !== undefined) : cond;
    const rec = await this.refresh();
    if (test(rec)) return rec;
    const local: AgentSessionRecord = { ...rec, tags: { ...(rec.tags ?? {}) } };
    return this.until((ev) => {
      applyEvent(local, ev);
      return test(local, ev) ? local : undefined;
    }, rec.seq, opts.timeout, typeof cond === "string" ? cond : "condition");
  }

  /**
   * Until the agent finishes its turn (a `state: done` after the last prompt) or exits. → today's
   * `AgentDone` (`{agent, summary}`) and the record.
   */
  async waitDone(opts: { timeout?: Duration } = {}): Promise<SessionDone> {
    const rec = await this.refresh();
    const local: AgentSessionRecord = { ...rec, tags: { ...(rec.tags ?? {}) } };
    let done = false;
    let detail = "";
    await this.until(
      (ev) => {
        applyEvent(local, ev);
        if (ev.kind === "prompt") done = false;
        if (ev.kind === "state" && ev.state === "done") {
          done = true;
          detail = ev.detail ?? detail;
        }
        if (ev.kind === "exited") done = true;
        return ev.seq >= rec.seq && done ? local : undefined;
      },
      0,
      opts.timeout,
      "done",
      () => (rec.seq === 0 && (rec.state === "done" || rec.exited !== undefined) ? local : undefined),
    );
    let agent: AgentInfo | undefined;
    try {
      agent = (await this.port.call<{ agents: AgentInfo[] }>("agents.list", { pane: local.pane })).agents?.[0];
    } catch {
      // the pane is gone (exited): the record says enough
    }
    agent ??= { pane: local.pane, address: local.address, app: local.harness, label: local.harness, state: local.state, detail: detail || null, cwd: local.cwd };
    return { agent, summary: agent.detail ?? detail ?? "", session: local };
  }

  /** Read events from `since` until `step` returns a value; bounded by `timeout`. */
  private async until<T>(step: (ev: AgentEvent) => T | undefined, since: number, timeout: Duration | undefined, what: string, first?: () => T | undefined): Promise<T> {
    const f = first?.();
    if (f !== undefined) return f;
    const stream = this.events({ since });
    const it = stream[Symbol.asyncIterator]();
    let timer: NodeJS.Timeout | undefined;
    const late =
      timeout === undefined
        ? null
        : new Promise<"late">((r) => {
            timer = setTimeout(() => r("late"), agMs(timeout, "timeout"));
          });
    try {
      for (;;) {
        const r = late ? await Promise.race([it.next(), late]) : await it.next();
        if (r === "late") throw RpcError.of("timeout", `agent session ${this.id}: not ${what} in time`);
        if (r.done) {
          // the session is gone (exited before `since`, or dropped)
          const rec = await this.refresh().catch(() => this.record);
          throw RpcError.of("not_found", `agent session ${rec.id}: events ended before ${what}`, "exited");
        }
        const v = step(r.value);
        if (v !== undefined) return v;
      }
    } finally {
      clearTimeout(timer);
      stream.close();
    }
  }
}

class SessionEvents implements EventStream {
  lastSeq: number;
  reconnects = 0;
  gaps = 0;
  private closed = false;
  private reader: { next(): Promise<any | null>; close(): void } | null = null;

  constructor(
    private s: AgentSession,
    since: number,
  ) {
    this.lastSeq = since;
  }

  close(): void {
    this.closed = true;
    this.reader?.close();
  }

  dropConnection(): void {
    this.reader?.close();
  }

  async *[Symbol.asyncIterator](): AsyncIterator<AgentEvent> {
    const app = this.s.port.app;
    let backoff = app.backoffMs[0];
    let opened = false;
    try {
      while (!this.closed) {
        let path: string;
        try {
          path = (await this.s.port.call<{ path: string }>("agents.events", { session: this.s.id, since_seq: this.lastSeq })).path;
          this.reader = lineReader(await agConnect(path));
        } catch (e) {
          const err = agRpc(e);
          if (!err.retryable || this.closed) throw err;
          await agSleep(backoff);
          backoff = Math.min(backoff * 2, app.backoffMs[1]);
          continue;
        }
        backoff = app.backoffMs[0];
        if (opened) {
          this.reconnects += 1;
          await registries.get(app)?.reAdd(this.s.id); // the node may have restarted: its tool table is empty
        }
        opened = true;
        let ended = false;
        for (;;) {
          const v = await this.reader.next();
          if (v === null) break; // EOF: reopen (or the session is over: checked below)
          if (v && typeof v === "object" && "error" in v) break; // lagged: reopen from lastSeq
          const ev = v as AgentEvent;
          if (ev.seq > this.lastSeq + 1) this.gaps += 1;
          this.lastSeq = ev.seq;
          yield ev;
          if (ev.kind === "exited") {
            ended = true;
            break;
          }
        }
        this.reader?.close();
        if (ended || this.closed) return;
        // EOF without `exited`: a session that ended earlier (nothing more will come) or a dropped stream
        try {
          const rec = await this.s.refresh();
          if (rec.exited !== undefined && rec.seq <= this.lastSeq) return;
        } catch (e) {
          const err = agRpc(e);
          if (err.kind === "not_found") return;
        }
      }
    } finally {
      this.reader?.close();
    }
  }
}

class Watch implements SessionWatch {
  private closed = false;
  private reader: { next(): Promise<any | null>; close(): void } | null = null;

  constructor(
    private port: AgentsPort,
    private filter: Record<string, unknown>,
  ) {}

  close(): void {
    this.closed = true;
    this.reader?.close();
  }

  async *[Symbol.asyncIterator](): AsyncIterator<SessionChange> {
    let backoff = this.port.app.backoffMs[0];
    try {
      while (!this.closed) {
        try {
          const r = await this.port.call<{ path: string }>("agents.watch", this.filter);
          this.reader = lineReader(await agConnect(r.path));
        } catch (e) {
          const err = agRpc(e);
          if (!err.retryable || this.closed) throw err;
          await agSleep(backoff);
          backoff = Math.min(backoff * 2, this.port.app.backoffMs[1]);
          continue;
        }
        backoff = this.port.app.backoffMs[0];
        for (;;) {
          const v = await this.reader.next();
          if (v === null || (v && typeof v === "object" && "error" in v)) break;
          yield v as SessionChange;
        }
        this.reader?.close();
      }
    } finally {
      this.reader?.close();
    }
  }
}

// ------------------------------------------------------------------ the API

/** `app.agents` / `app.machine(node).agents`: agent sessions on one node, plus the older per-pane calls. */
export class AgentsApi implements Agents {
  constructor(
    readonly port: AgentsPort,
    private legacy: Agents,
  ) {}

  /** Legacy (f16): agents the engine sees on this node (or in `pane`). Prefer `sessions.list`. */
  list(pane?: Pane | string): Promise<AgentInfo[]> {
    return this.legacy.list(pane);
  }

  /** Legacy (f16): until the pane's agent is in one of `states`. Prefer `AgentSession.waitFor`. */
  wait(pane: Pane | string, states: Array<AgentInfo["state"]>, opts?: { timeout?: Duration }): Promise<AgentInfo> {
    return this.legacy.wait(pane, states, opts);
  }

  /** Legacy (f16): until the pane's agent is done. Prefer `AgentSession.waitDone`. */
  waitDone(pane: Pane | string, opts?: { timeout?: Duration }): Promise<AgentDone> {
    return this.legacy.waitDone(pane, opts);
  }

  /**
   * Start an interactive agent session this app controls (grant `agents.spawn`; with `tools` also
   * `agents.tools` and the role's `serve = ["agent.tool.*"]`, checked before anything starts).
   */
  async start(opts: StartOpts): Promise<AgentSession> {
    const tools = opts.tools ?? [];
    const reg = tools.length ? registry(this.port.app) : undefined;
    if (reg) await reg.ensureServing();
    const p: Record<string, unknown> = { harness: opts.harness };
    for (const k of ["prompt", "cwd", "env", "model", "args", "session", "session_name", "tags", "yield"] as const) if (opts[k] !== undefined) p[k] = opts[k];
    if (tools.length) p.tools = tools.map(toolDecl);
    reg?.pending.push(tools);
    try {
      const rec = await this.port.call<AgentSessionRecord>("agents.start", p);
      reg?.add(rec.id, this.port, tools);
      return new AgentSession(this.port, rec);
    } finally {
      if (reg) reg.pending = reg.pending.filter((x) => x !== tools);
    }
  }

  /** Control a running session (by id, or the agent in a pane): grant `agents.control`. */
  async attach(target: AgentSession | AgentSessionRecord | Pane | string, opts: AttachOpts = {}): Promise<AgentSession> {
    const p: Record<string, unknown> = {};
    if (typeof target === "string") p[target.startsWith("as-") ? "session" : "pane"] = target;
    else if (target instanceof AgentSession) p.session = target.id;
    else if ("id" in target && typeof target.id === "string") p.session = target.id;
    else p.pane = (target as Pane).pane;
    if (opts.yield) p.yield = opts.yield;
    const s = new AgentSession(this.port, await this.port.call<AgentSessionRecord>("agents.attach", p));
    if (opts.tools?.length) await s.tools.add(opts.tools);
    return s;
  }

  /** A handle on a session without attaching (read it; control verbs need this app to control it). */
  session(id: string | AgentSessionRecord): AgentSession {
    return new AgentSession(this.port, id);
  }

  get sessions(): {
    list(filter?: SessionFilter): Promise<AgentSessionRecord[]>;
    get(id: string): Promise<AgentSessionRecord>;
    watch(filter?: SessionFilter): SessionWatch;
  } {
    const app = this.port.app;
    return {
      list: (f) => this.port.call<AgentSessionRecord[]>("agents.sessions.list", wireFilter(app.app, f)),
      get: (id) => this.port.call<AgentSessionRecord>("agents.sessions.get", { session: id }),
      watch: (f) => new Watch(this.port, wireFilter(app.app, f)),
    };
  }
}
