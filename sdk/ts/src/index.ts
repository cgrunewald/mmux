// mmux plugin SDK (TypeScript). A thin typed wrapper over JSON-RPC 2.0 on stdio
// with LSP `Content-Length` framing (design §10). Mirrors crates/mmux-plugin-sdk.

import { AsyncLocalStorage } from "node:async_hooks";
import type { Readable, Writable } from "node:stream";

// ------------------------------------------------------------------ framing

const MAX_BODY = 64 * 1024 * 1024;

/** Frame one JSON message: `Content-Length: N\r\n\r\n<utf-8 body>`. */
export function encode(msg: unknown): Buffer {
  const body = Buffer.from(JSON.stringify(msg), "utf8");
  return Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, "ascii"), body]);
}

/** Incremental decoder: feed chunks, get whole parsed messages back. */
export class Decoder {
  private buf: Buffer = Buffer.alloc(0);

  push(chunk: Buffer | string): unknown[] {
    this.buf = Buffer.concat([this.buf, typeof chunk === "string" ? Buffer.from(chunk, "utf8") : chunk]);
    const out: unknown[] = [];
    for (;;) {
      const end = this.buf.indexOf("\r\n\r\n");
      if (end < 0) {
        if (this.buf.length > 8192) throw new Error("header too long");
        return out;
      }
      let len = -1;
      for (const line of this.buf.subarray(0, end).toString("ascii").split("\r\n")) {
        const i = line.indexOf(":");
        if (i < 0) throw new Error(`bad header: ${line}`);
        if (line.slice(0, i).trim().toLowerCase() === "content-length") {
          const v = line.slice(i + 1).trim();
          if (!/^\d+$/.test(v)) throw new Error(`bad Content-Length: ${v}`);
          len = Number(v);
        }
      }
      if (len < 0) throw new Error("missing Content-Length header");
      if (len > MAX_BODY) throw new Error(`body too large: ${len}`);
      const start = end + 4;
      if (this.buf.length < start + len) return out;
      out.push(JSON.parse(this.buf.subarray(start, start + len).toString("utf8")));
      this.buf = this.buf.subarray(start + len);
    }
  }
}

// ----------------------------------------------------------------- JSON-RPC

export const ErrorCodes = {
  ParseError: -32700,
  InvalidRequest: -32600,
  MethodNotFound: -32601,
  InvalidParams: -32602,
  Internal: -32603,
  PermissionDenied: -32001,
  Timeout: -32002,
  NotFound: -32003,
  Busy: -32004,
} as const;

export class RpcError extends Error {
  constructor(
    public code: number,
    message: string,
    public data?: unknown,
  ) {
    super(message);
    this.name = "RpcError";
  }
}

type Id = number | string;
interface RpcMessage {
  jsonrpc: "2.0";
  id?: Id | null;
  method?: string;
  params?: unknown;
  result?: unknown;
  error?: { code: number; message: string; data?: unknown };
}

// ----------------------------------------------------------------- protocol

export const API_VERSION = 1;

export type Permission =
  | "git.read"
  | "git.write"
  | "pane.read"
  | "pane.write"
  | "pane.spawn"
  | "fs.read"
  | "net"
  | "bus.publish";
export type NotifyLevel = "info" | "warn" | "error";
export type ViewKind = "tree" | "list" | "table" | "markdown" | "form";

export interface InitializeParams {
  host: { name: string; version: string };
  api_version: number;
  plugin: string;
  permissions: Permission[];
}

/** Context passed with commands and view renders. All fields optional. */
export interface Context {
  worktree?: string;
  worktree_path?: string;
  branch?: string;
  session?: string;
  pane?: string;
  [key: string]: unknown;
}

export interface CommandParams<A = unknown> {
  id: string;
  args: A;
  context: Context;
}
export interface ViewRenderParams {
  id: string;
  context: Context;
}
export interface EventParams<D = unknown> {
  topic: string;
  data: D;
}
// ---------------------------------------------------------------------- bus
// docs/relay.html "Plugin bus". Signals arrive as `event{topic:"bus.message", data: BusMsg}`
// (manifest `activation = ["signal:<pattern>"]`); requests as `bus.request{msg}`
// (manifest `[bus] serve = ["<pattern>"]`); `publish` needs the `bus.publish` permission.

/** `event` topic that carries a bus signal. */
export const BUS_MESSAGE_TOPIC = "bus.message";

export type BusKind = "signal" | "request";

export interface BusMsg<D = unknown> {
  id: string;
  topic: string;
  kind: BusKind;
  /** The node it came from (set by the relay). */
  from: string;
  to: string | null;
  data: D;
  durable: boolean;
  ttl_ms: number;
  sent_ms: number;
  hops: number;
}

export interface PublishOpts {
  /** "request" waits for one reply (needs `to`). Default "signal". */
  kind?: BusKind;
  /** Target node; omitted = broadcast (signals only). */
  to?: string;
  /** Signals only: kept in the daemon's queue until the relay acks it. */
  durable?: boolean;
  ttl_ms?: number;
  /** Requests: 0 / omitted = default (30 s). */
  timeout_ms?: number;
  /**
   * Causality hop count. Inside an `onSignal` / `serve` handler `publish`
   * passes on the incoming message's `hops` (the larger of the two), so a
   * republish loop dies at the relay's MAX_HOPS (4).
   */
  hops?: number;
}

/** `hops` of the bus message whose handler is running (follows its awaits). */
const busHops = new AsyncLocalStorage<number>();

export interface PublishResult<R = unknown> {
  id: string;
  /** Queued durably because no relay was attached. */
  queued: boolean;
  /** Requests: the reply. */
  reply?: R | null;
}

/**
 * Bus pattern match (same grammar as the daemon): segments are literal, `*`
 * (exactly one segment) or a final `**` (one or more remaining segments).
 */
export function busTopicMatches(pattern: string, topic: string): boolean {
  const p = pattern.split(".");
  const t = topic.split(".");
  for (let i = 0; i < p.length; i++) {
    if (p[i] === "**" && i === p.length - 1) return t.length > i;
    if (i >= t.length) return false;
    if (p[i] !== "*" && p[i] !== t[i]) return false;
  }
  return p.length === t.length;
}

/** [literal segments, total segments]: higher wins when several serve patterns match. */
export function patternSpecificity(pattern: string): [number, number] {
  const segs = pattern.split(".");
  return [segs.filter((s) => s !== "*" && s !== "**").length, segs.length];
}

export interface FsReadResult {
  content: string;
  size: number;
  truncated: boolean;
}

// -------------------------------------------------------------- view schema
// Same shapes as crates/mmux-plugin-sdk/src/view.rs (see its README "View schema").

export interface Action {
  /** A declared command id. */
  command: string;
  args?: unknown;
  title?: string;
}
export interface TreeItem {
  id: string;
  label: string;
  description?: string;
  icon?: string;
  badge?: string;
  expanded?: boolean;
  action?: Action;
  children?: TreeItem[];
}
export interface ListItem {
  id: string;
  label: string;
  description?: string;
  icon?: string;
  badge?: string;
  action?: Action;
}
export interface Column {
  id: string;
  title: string;
  align?: "left" | "center" | "right";
}
export interface Row {
  id: string;
  cells: string[];
  action?: Action;
}
export type FieldInput =
  | { type: "text"; value?: string; placeholder?: string; multiline?: boolean }
  | { type: "number"; value?: number; min?: number; max?: number }
  | { type: "checkbox"; value?: boolean }
  | { type: "select"; options: { value: string; label: string }[]; value?: string };
export type Field = { id: string; label: string; required?: boolean } & FieldInput;

interface ViewHeader {
  title?: string;
  actions?: Action[];
}
export type View = ViewHeader &
  (
    | { kind: "tree"; items: TreeItem[] }
    | { kind: "list"; items: ListItem[] }
    | { kind: "table"; columns: Column[]; rows: Row[] }
    | { kind: "markdown"; text: string }
    | { kind: "form"; fields: Field[]; submit: Action }
  );

// ------------------------------------------------------------------ runtime

type Awaitable<T> = T | Promise<T>;
export type CommandHandler = (p: CommandParams, plugin: Plugin) => Awaitable<unknown>;
export type ViewHandler = (p: ViewRenderParams, plugin: Plugin) => Awaitable<View>;
export type EventHandler = (e: EventParams, plugin: Plugin) => Awaitable<void>;
export type SignalHandler = (m: BusMsg, plugin: Plugin) => Awaitable<void>;
export type ServeHandler = (m: BusMsg, plugin: Plugin) => Awaitable<unknown>;

/** Topic pattern: exact, `prefix.*`, or `*` (same rule as the host). */
export function topicMatches(pattern: string, topic: string): boolean {
  return pattern.endsWith("*") ? topic.startsWith(pattern.slice(0, -1)) : pattern === topic;
}

export class Plugin {
  private commands = new Map<string, CommandHandler>();
  private views = new Map<string, ViewHandler>();
  private events: Array<[string, EventHandler]> = [];
  private signals: Array<[string, SignalHandler]> = [];
  private serves: Array<[string, ServeHandler]> = [];
  private initHook?: (init: InitializeParams, plugin: Plugin) => Awaitable<void>;
  private pending = new Map<Id, { resolve: (v: unknown) => void; reject: (e: RpcError) => void }>();
  private nextId = 0;
  private out?: Writable;
  /** Set once `initialize` arrives. */
  init?: InitializeParams;

  command(id: string, h: CommandHandler): this {
    this.commands.set(id, h);
    return this;
  }
  view(id: string, h: ViewHandler): this {
    this.views.set(id, h);
    return this;
  }
  /** Subscribe to topics matching `pattern` and handle them. */
  onEvent(pattern: string, h: EventHandler): this {
    this.events.push([pattern, h]);
    return this;
  }
  /** Handle bus signals whose topic matches `pattern` (bus grammar). */
  onSignal(pattern: string, h: SignalHandler): this {
    this.signals.push([pattern, h]);
    return this;
  }
  /**
   * Answer bus requests whose topic matches `pattern` (bus grammar; the most
   * specific match wins). The return value is the reply; a throw is the error.
   */
  serve(pattern: string, h: ServeHandler): this {
    this.serves.push([pattern, h]);
    return this;
  }
  /** Runs during `initialize`; throwing fails the handshake. */
  onInitialize(h: (init: InitializeParams, plugin: Plugin) => Awaitable<void>): this {
    this.initHook = h;
    return this;
  }

  // ---- plugin -> host

  /** Call a host method (any daemon method your permissions allow). */
  call<T = unknown>(method: string, params: unknown = {}): Promise<T> {
    const id = ++this.nextId;
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject });
      this.send({ jsonrpc: "2.0", id, method, params });
    });
  }
  notify(level: NotifyLevel, text: string): void {
    this.send({ jsonrpc: "2.0", method: "notify", params: { level, text } });
  }
  viewUpdate(id: string): void {
    this.send({ jsonrpc: "2.0", method: "view.update", params: { id } });
  }
  async decorate(pane: string, badge: string | null): Promise<void> {
    await this.call("pane.decorate", { pane, badge });
  }
  async subscribe(topics: string[]): Promise<void> {
    await this.call("subscribe", { topics });
  }
  /** Publish on the bus (needs `bus.publish`). `{kind: "request", to}` resolves with the reply in `reply`. */
  publish<R = unknown>(topic: string, data: unknown = null, opts: PublishOpts = {}): Promise<PublishResult<R>> {
    const hops = Math.max(opts.hops ?? 0, busHops.getStore() ?? 0);
    return this.call<PublishResult<R>>("bus.publish", hops > 0 ? { topic, data, ...opts, hops } : { topic, data, ...opts });
  }
  readFile(path: string): Promise<FsReadResult> {
    return this.call<FsReadResult>("fs.read", { path });
  }

  // ---- serving

  private send(m: RpcMessage): void {
    if (!this.out) throw new Error("plugin is not running");
    this.out.write(encode(m));
  }

  private async dispatch(method: string, params: any): Promise<unknown> {
    switch (method) {
      case "initialize": {
        this.init = params as InitializeParams;
        if (this.initHook) await this.initHook(this.init, this);
        return { subscriptions: this.events.map(([p]) => p) };
      }
      case "command": {
        const p: CommandParams = { id: params?.id, args: params?.args ?? null, context: params?.context ?? {} };
        const h = this.commands.get(p.id);
        if (!h) throw new RpcError(ErrorCodes.NotFound, `unknown command \`${p.id}\``);
        const r = await h(p, this);
        return r === undefined ? null : r;
      }
      case "view.render": {
        const p: ViewRenderParams = { id: params?.id, context: params?.context ?? {} };
        const h = this.views.get(p.id);
        if (!h) throw new RpcError(ErrorCodes.NotFound, `unknown view \`${p.id}\``);
        return await h(p, this);
      }
      case "bus.request": {
        const m = params?.msg as BusMsg;
        let best: [string, ServeHandler] | undefined;
        for (const s of this.serves) {
          if (!busTopicMatches(s[0], m?.topic ?? "")) continue;
          if (!best) best = s;
          else {
            const [a, b] = [patternSpecificity(s[0]), patternSpecificity(best[0])];
            if (a[0] > b[0] || (a[0] === b[0] && a[1] > b[1])) best = s;
          }
        }
        if (!best) throw new RpcError(ErrorCodes.NotFound, `no handler for ${m?.topic}`);
        const serve = best[1];
        const r = await busHops.run(m?.hops ?? 0, () => serve(m, this));
        return r === undefined ? null : r;
      }
      case "shutdown":
        return null;
      default:
        throw new RpcError(ErrorCodes.MethodNotFound, `unknown method: ${method}`);
    }
  }

  private async onRequest(id: Id, method: string, params: unknown): Promise<boolean> {
    try {
      const result = await this.dispatch(method, params);
      this.send({ jsonrpc: "2.0", id, result });
    } catch (e) {
      const err = e instanceof RpcError ? e : new RpcError(ErrorCodes.Internal, String((e as Error)?.message ?? e));
      this.send({ jsonrpc: "2.0", id, error: { code: err.code, message: err.message, data: err.data } });
    }
    return method === "shutdown";
  }

  private async onEventMsg(params: EventParams): Promise<void> {
    if (params?.topic === BUS_MESSAGE_TOPIC) {
      const m = params.data as BusMsg;
      for (const [pat, h] of this.signals) {
        if (!busTopicMatches(pat, m?.topic ?? "")) continue;
        try {
          await busHops.run(m?.hops ?? 0, () => h(m, this));
        } catch (e) {
          process.stderr.write(`signal handler for ${m.topic} failed: ${e}\n`);
        }
      }
    }
    for (const [pat, h] of this.events) {
      if (topicMatches(pat, params.topic)) {
        try {
          await h(params, this);
        } catch (e) {
          process.stderr.write(`event handler for ${params.topic} failed: ${e}\n`);
        }
      }
    }
  }

  /** Serve until `shutdown` or EOF. Resolves when done. */
  run(input: Readable = process.stdin, output: Writable = process.stdout): Promise<void> {
    this.out = output;
    const dec = new Decoder();
    return new Promise<void>((resolve) => {
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        input.removeListener("data", onData);
        for (const p of this.pending.values()) p.reject(new RpcError(ErrorCodes.Internal, "host closed the connection"));
        this.pending.clear();
        resolve();
      };
      const onData = (chunk: Buffer) => {
        let msgs: unknown[];
        try {
          msgs = dec.push(chunk);
        } catch (e) {
          process.stderr.write(`framing error: ${e}\n`);
          finish();
          return;
        }
        for (const raw of msgs) {
          const m = raw as RpcMessage;
          if (m?.jsonrpc !== "2.0") continue;
          if (typeof m.method === "string" && m.id !== undefined && m.id !== null) {
            void this.onRequest(m.id, m.method, m.params).then((stop) => stop && finish());
          } else if (typeof m.method === "string") {
            if (m.method === "event") void this.onEventMsg(m.params as EventParams);
            else if (m.method === "exit") finish();
          } else if (m.id !== undefined && m.id !== null) {
            const p = this.pending.get(m.id);
            if (!p) continue;
            this.pending.delete(m.id);
            if (m.error) p.reject(new RpcError(m.error.code, m.error.message, m.error.data));
            else p.resolve(m.result ?? null);
          }
        }
      };
      input.on("data", onData);
      input.once("end", finish);
      input.once("close", finish);
    });
  }
}
