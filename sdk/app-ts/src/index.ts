// @mmux/app-sdk: the TypeScript SDK for mmux fleet app services (harness/apps/CONTRACTS.md §7.4).
// A service talks to its daemon over the per-instance app socket ($MMUX_APP_SOCKET): JSON-RPC 2.0
// with LSP `Content-Length` framing (§7.2). Mirrors crates/mmux-app-sdk.
//
// f01c: `Client` (socket + framing + calls + notifications) and `parseDuration` are real; every
// `App` method throws `not implemented` until f32 fills it (`// stub: f32`).

import * as net from "node:net";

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

// ------------------------------------------------------------------- errors

/** JSON-RPC codes the daemon uses (mmux_proto::ErrorCode). */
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
  RelayDown: -32005,
} as const;

/** A failed call: `code`, and `data.reason` for fleet failures (CONTRACTS §13). */
export class RpcError extends Error {
  constructor(
    public code: number,
    message: string,
    public data?: unknown,
  ) {
    super(message);
    this.name = "RpcError";
  }

  /** `data.reason` (`no_instance`, `denied`, `grant_missing`, …), if any. */
  get reason(): string | undefined {
    const d = this.data as { reason?: unknown } | undefined;
    return typeof d?.reason === "string" ? d.reason : undefined;
  }

  /** `request` retries these with the same key. */
  get retryable(): boolean {
    return this.code === ErrorCodes.RelayDown || this.code === ErrorCodes.Timeout || this.code === ErrorCodes.Busy;
  }
}

function notImplemented(): never {
  throw new RpcError(ErrorCodes.Internal, "not implemented (f32)");
}

// ------------------------------------------------------------------- client

type Id = number;
interface RpcMessage {
  jsonrpc: "2.0";
  id?: Id | string | null;
  method?: string;
  params?: unknown;
  result?: unknown;
  error?: { code: number; message: string; data?: unknown };
}

export interface CallOpts {
  /** Reject with `Timeout` after this many ms (no limit by default). */
  timeoutMs?: number;
}

export type NotificationHandler = (method: string, params: unknown) => void;

/** JSON-RPC 2.0 over a unix socket with Content-Length framing. Real (f01c). */
export class Client {
  private nextId = 1;
  private pending = new Map<Id, { resolve: (v: unknown) => void; reject: (e: Error) => void; timer?: NodeJS.Timeout }>();
  private handlers: NotificationHandler[] = [];
  private dec = new Decoder();
  private closed = false;

  private constructor(private sock: net.Socket) {
    sock.on("data", (chunk) => {
      let msgs: unknown[];
      try {
        msgs = this.dec.push(chunk);
      } catch (e) {
        this.fail(new RpcError(ErrorCodes.ParseError, `app socket: ${(e as Error).message}`));
        sock.destroy();
        return;
      }
      for (const m of msgs) this.dispatch(m as RpcMessage);
    });
    sock.on("close", () => this.fail(new RpcError(ErrorCodes.RelayDown, "app socket closed")));
    sock.on("error", () => {}); // `close` follows
  }

  /** Connect to `path` (default `$MMUX_APP_SOCKET`). */
  static connect(path: string | undefined = process.env.MMUX_APP_SOCKET): Promise<Client> {
    if (!path) return Promise.reject(new RpcError(ErrorCodes.InvalidParams, "MMUX_APP_SOCKET is not set"));
    return new Promise((resolve, reject) => {
      const s = net.createConnection(path);
      s.once("connect", () => {
        s.removeListener("error", reject);
        resolve(new Client(s));
      });
      s.once("error", reject);
    });
  }

  get isClosed(): boolean {
    return this.closed;
  }

  /** Call `method`; resolves with `result`, rejects with an `RpcError`. */
  call<R = unknown>(method: string, params: unknown = {}, opts: CallOpts = {}): Promise<R> {
    if (this.closed) return Promise.reject(new RpcError(ErrorCodes.RelayDown, "app socket closed"));
    const id = this.nextId++;
    return new Promise<R>((resolve, reject) => {
      const p: { resolve: (v: unknown) => void; reject: (e: Error) => void; timer?: NodeJS.Timeout } = {
        resolve: resolve as (v: unknown) => void,
        reject,
      };
      if (opts.timeoutMs !== undefined) {
        p.timer = setTimeout(() => {
          this.pending.delete(id);
          reject(new RpcError(ErrorCodes.Timeout, `${method}: timed out after ${opts.timeoutMs} ms`));
        }, opts.timeoutMs);
      }
      this.pending.set(id, p);
      this.sock.write(encode({ jsonrpc: "2.0", id, method, params }));
    });
  }

  /** Send a notification (no reply). */
  notify(method: string, params: unknown = {}): void {
    if (this.closed) throw new RpcError(ErrorCodes.RelayDown, "app socket closed");
    this.sock.write(encode({ jsonrpc: "2.0", method, params }));
  }

  /** Daemon → service notifications (`bus.request`, `bus.signal`, `kv.changed`, `stream.incoming`). */
  onNotification(h: NotificationHandler): () => void {
    this.handlers.push(h);
    return () => {
      this.handlers = this.handlers.filter((x) => x !== h);
    };
  }

  close(): void {
    this.sock.end();
  }

  private dispatch(m: RpcMessage): void {
    if (m.method !== undefined && (m.id === undefined || m.id === null)) {
      for (const h of this.handlers) h(m.method, m.params);
      return;
    }
    if (typeof m.id !== "number") return;
    const p = this.pending.get(m.id);
    if (!p) return;
    this.pending.delete(m.id);
    if (p.timer) clearTimeout(p.timer);
    if (m.error) p.reject(new RpcError(m.error.code, m.error.message, m.error.data));
    else p.resolve(m.result ?? null);
  }

  private fail(e: Error): void {
    if (this.closed) return;
    this.closed = true;
    for (const [, p] of this.pending) {
      if (p.timer) clearTimeout(p.timer);
      p.reject(e);
    }
    this.pending.clear();
  }
}

// -------------------------------------------------------------------- types

/** ms, or `"250ms"` / `"30s"` / `"5m"` / `"1h"`. */
export type Duration = number | string;

/** `"250ms"`, `"30s"`, `"5m"`, `"1h"`, a bare number string, or a number → ms; undefined if bad. */
export function parseDuration(d: Duration): number | undefined {
  if (typeof d === "number") return Number.isFinite(d) && d >= 0 ? d : undefined;
  const m = /^\s*(\d+)\s*(ms|s|m|h)?\s*$/.exec(d);
  if (!m) return undefined;
  const n = Number(m[1]);
  return n * ({ ms: 1, s: 1_000, m: 60_000, h: 3_600_000 }[m[2] ?? "ms"] ?? 1);
}

/** Where a request or signal goes: a role of this app, a node, or the Mac. */
export type Target = { role: string } | { node: string } | "mac";

export interface RequestOpts {
  /** Overall deadline including retries (default 30 s). */
  timeout?: Duration;
  /** Idempotency key; one is minted when absent and reused across retries. */
  key?: string;
  durable?: boolean;
}

export interface SignalOpts {
  durable?: boolean;
  ttl?: Duration;
  key?: string;
}

/** An inbound bus message (`bus.request` / `bus.signal` notification `msg`). */
export interface InboundMsg<D = unknown> {
  id: string;
  topic: string;
  from: string;
  app?: string;
  role?: string;
  key?: string;
  data: D;
}

export type RequestHandler<D = unknown, R = unknown> = (msg: InboundMsg<D>) => R | Promise<R>;
export type SignalHandler<D = unknown> = (msg: InboundMsg<D>) => void | Promise<void>;

export interface KeepAlive {
  stop(): void;
}

export interface KvEntry<V = unknown> {
  key: string;
  value: V;
  rev: number;
}

/** Per-app KV (`app.kv`) or the fleet-wide one (`app.fleetKv`), CONTRACTS §8.1. */
export interface Kv {
  get<V = unknown>(key: string): Promise<KvEntry<V> | null>;
  put(key: string, value: unknown, opts?: { ifRev?: number }): Promise<number>;
  del(key: string, opts?: { ifRev?: number }): Promise<void>;
  list<V = unknown>(prefix?: string): Promise<KvEntry<V>[]>;
  watch(prefix: string, cb: (e: KvEntry | { key: string; deleted: true; rev: number }) => void): Promise<() => void>;
}

export interface QueueItem<D = unknown> {
  id: string;
  data: D;
  key?: string;
  attempts: number;
  lease_until_ms?: number;
}

/** Durable queue with leases (`app.queue(name)`), CONTRACTS §8.2. */
export interface Queue {
  readonly name: string;
  put(data: unknown, opts?: { key?: string; ttl?: Duration }): Promise<string>;
  claim<D = unknown>(opts?: { max?: number; lease?: Duration }): Promise<QueueItem<D>[]>;
  heartbeat(id: string, lease?: Duration): Promise<void>;
  ack(id: string): Promise<void>;
  nack(id: string, opts?: { delay?: Duration }): Promise<void>;
  list<D = unknown>(): Promise<QueueItem<D>[]>;
  stats(): Promise<{ ready: number; leased: number; dead: number }>;
}

export interface Panes {
  spawn(argv: string[], opts?: { cwd?: string; env?: Record<string, string>; session?: string }): Promise<{ pane: number; address: string }>;
}

export interface Agents {
  waitDone(pane: number, opts?: { timeout?: Duration }): Promise<unknown>;
}

export interface Secrets {
  get(name: string): Promise<string>;
}

export interface Stream {
  readonly name: string;
  readonly socket: net.Socket;
}

export interface Streams {
  open(to: Target, name: string): Promise<Stream>;
  accept(name: string, cb: (s: Stream & { from: string }) => void): void;
}

// ---------------------------------------------------------------------- App

/** SDK name sent in `app.hello`. */
export const SDK_NAME = "ts";

/** One service instance (`new App()` reads `MMUX_*` from the environment, §7.1). */
export class App {
  readonly app: string;
  readonly node: string;
  readonly role: string;
  readonly version: string;
  readonly socketPath: string | undefined;
  /** `[config]` values from `app.hello` (empty until f32 connects). */
  config: Record<string, unknown> = {};

  constructor(env: NodeJS.ProcessEnv = process.env) {
    this.app = env.MMUX_APP ?? "";
    this.node = env.MMUX_NODE ?? "";
    this.role = env.MMUX_ROLE ?? "";
    this.version = env.MMUX_APP_VERSION ?? "";
    this.socketPath = env.MMUX_APP_SOCKET;
  }

  async request<R = unknown>(target: Target, topic: string, data?: unknown, opts?: RequestOpts): Promise<R> {
    void [target, topic, data, opts];
    return notImplemented(); // stub: f32
  }

  async signal(target: Target | null, topic: string, data?: unknown, opts?: SignalOpts): Promise<{ id: string; queued: boolean }> {
    void [target, topic, data, opts];
    return notImplemented(); // stub: f32
  }

  async serve<D = unknown, R = unknown>(pattern: string, handler: RequestHandler<D, R>): Promise<void> {
    void [pattern, handler];
    return notImplemented(); // stub: f32
  }

  async on<D = unknown>(pattern: string, handler: SignalHandler<D>): Promise<void> {
    void [pattern, handler];
    return notImplemented(); // stub: f32
  }

  keepAlive(target: Target, topic: string, data: unknown, every: Duration): KeepAlive {
    void [target, topic, data, every];
    return notImplemented(); // stub: f32
  }

  newKey(): string {
    return notImplemented(); // stub: f32
  }

  get kv(): Kv {
    return notImplemented(); // stub: f32
  }

  get fleetKv(): Kv {
    return notImplemented(); // stub: f32
  }

  queue(name: string): Queue {
    void name;
    return notImplemented(); // stub: f32
  }

  get panes(): Panes {
    return notImplemented(); // stub: f32
  }

  get agents(): Agents {
    return notImplemented(); // stub: f32
  }

  get secrets(): Secrets {
    return notImplemented(); // stub: f32
  }

  get streams(): Streams {
    return notImplemented(); // stub: f32
  }

  /** Run `fn` forever (errors are logged, then it runs again after a backoff). */
  async loop(fn: () => Promise<void> | void): Promise<never> {
    void fn;
    return notImplemented(); // stub: f32
  }

  async sleep(d: Duration): Promise<void> {
    void d;
    return notImplemented(); // stub: f32
  }

  async log(level: "trace" | "debug" | "info" | "warn" | "error", msg: string): Promise<void> {
    void [level, msg];
    return notImplemented(); // stub: f32
  }
}
