// @mmux/app-sdk: the TypeScript SDK for mmux fleet app services (harness/apps/CONTRACTS.md §7.4).
// A service talks to its daemon over the per-instance app socket ($MMUX_APP_SOCKET): JSON-RPC 2.0
// with LSP `Content-Length` framing (§7.2). Same surface and error codes as crates/mmux-app-sdk.
//
// One source file on purpose: `dist/index.js` is self-contained (only `node:` imports), so an app
// can vendor it as `vendor/mmux-app-sdk.mjs`. MIT. No runtime dependencies.
//
//   service ──App──► Client (unix socket, Content-Length JSON-RPC) ──► mmuxd app socket
//      request: key minted once, retried on relay_down / timeout / busy (200 ms → 5 s) until timeout
//      serve/on: patterns re-sent after every reconnect (the daemon forgets them with the conn)
//      socket closed: reconnect 200 ms → 5 s, app.hello, bus.serve, bus.on, kv.watch again
//      loop(fn): fn forever; error → log + 1 s; SIGTERM → current iteration (≤ 4 s) → exit 0

import * as net from "node:net";
import * as fs from "node:fs";
import type { Readable } from "node:stream";
import { randomBytes } from "node:crypto";
import { ErrorCodes, RpcError, parseDuration } from "./core.js"; // f51: the leaf module (no cycle)
import type { Duration } from "./core.js"; // f51
import { AgentsApi } from "./agents.js"; // f51: one file in dist (scripts/bundle.mjs inlines agents + remote)
import type { AgentsPort } from "./agents.js"; // f51
import { Machine, Machines, DEFAULT_NODE_TIMEOUT_MS } from "./remote.js"; // f51: machine()/machines() are App methods
import type { Selector } from "./remote.js"; // f51
import { CommandsApi, UI_NODE } from "./commands.js"; // f63: ui.commands.run (§19.3)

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

// f51: ErrorCodes, ErrorKind, RpcError (and Duration, parseDuration) live in core.ts, a leaf module that
// remote.ts and agents.ts import without a cycle through this file; re-exported below.

function asRpcError(e: unknown): RpcError {
  if (e instanceof RpcError) return e;
  const err = e as NodeJS.ErrnoException | undefined;
  // a socket that cannot be reached is a daemon that is down
  if (err && typeof err.code === "string" && /^(ENOENT|ECONNREFUSED|ECONNRESET|EPIPE)$/.test(err.code)) {
    return new RpcError(ErrorCodes.RelayDown, `app socket: ${err.message}`);
  }
  return new RpcError(ErrorCodes.Internal, String(err?.message ?? e));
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

/** JSON-RPC 2.0 over a unix socket with Content-Length framing. */
export class Client {
  private nextId = 1;
  private pending = new Map<Id, { resolve: (v: unknown) => void; reject: (e: Error) => void; timer?: NodeJS.Timeout }>();
  private handlers: NotificationHandler[] = [];
  private closeHandlers: Array<() => void> = [];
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

  /** Runs once when the socket closes (either side). */
  onClose(cb: () => void): void {
    if (this.closed) queueMicrotask(cb);
    else this.closeHandlers.push(cb);
  }

  close(): void {
    this.sock.end();
    this.sock.destroy();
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
    const hs = this.closeHandlers;
    this.closeHandlers = [];
    for (const h of hs) h();
  }
}

// -------------------------------------------------------------------- types

function describeTarget(t: unknown): string {
  try {
    return JSON.stringify(t) ?? String(t);
  } catch {
    return String(t);
  }
}

function ms(d: Duration, what: string): number {
  const v = parseDuration(d);
  if (v === undefined) throw new RpcError(ErrorCodes.InvalidParams, `${what}: not a duration: ${JSON.stringify(d)}`);
  return v;
}

/**
 * Where a request or signal goes: a role of this app (`{ role }`, or a bare string as in a panel's
 * `mmux.app.request("hub", …)`), a node (`{ node }`), or the Mac (`"mac"`, which wins over a role
 * named `mac`: write `{ role: "mac" }` for that).
 */
export type Target = { role: string } | { node: string } | "mac" | string;

/** Does `topic` match `pattern`? `*` = one segment, a final `**` = one or more (as the daemon). */
export function topicMatches(pattern: string, topic: string): boolean {
  const p = pattern.split(".");
  const t = topic.split(".");
  for (let i = 0; i < p.length; i++) {
    if (p[i] === "**" && i === p.length - 1) return t.length > i;
    if (i >= t.length) return false;
    if (p[i] !== "*" && p[i] !== t[i]) return false;
  }
  return p.length === t.length;
}

export interface RequestOpts {
  /** Overall deadline including retries (default 30 s). */
  timeout?: Duration;
  /** Idempotency key; one is minted when absent and reused across retries. */
  key?: string;
  /** Passed through (`bus.request` is answered or fails; durability is for signals). */
  durable?: boolean;
}

export interface SignalOpts {
  durable?: boolean;
  ttl?: Duration;
  key?: string;
}

/** An inbound bus message (`bus.request` / `bus.signal` notification `msg`, appsock `msg_json`). */
export interface InboundMsg<D = any> {
  id: string;
  topic: string;
  kind: "request" | "signal";
  /** Sending node (`mac` for the client UI). */
  from: string;
  to?: string | null;
  app: string;
  key: string;
  data: D;
  hops?: number;
  ttl_ms?: number;
  sent_ms?: number;
}

export type RequestHandler<D = any, R = unknown> = (msg: InboundMsg<D>) => R | Promise<R>;
export type SignalHandler<D = any> = (msg: InboundMsg<D>) => void | Promise<void>;

export interface KeepAlive {
  stop(): void;
  /** Requests sent so far. */
  readonly beats: number;
  /** The `lease_lost` reply that stopped it, if one did. */
  readonly lost: RpcError | undefined;
}

/** `kv.get` / `kv.list` entries (§8.1). */
export interface KvEntry<V = any> {
  key: string;
  value: V;
  rev: number;
  updated_ms: number;
}

/** `kv.changed`: a put (`value`), a delete (`value: null`), or missed events (`lagged`). */
export type KvChange<V = any> =
  | { key: string; rev: number; value: V | null; scope: "local" | "fleet" }
  | { lagged: number; prefix: string; scope: "local" | "fleet" };

/** This machine's KV (`app.kv`), the app's fleet KV (`app.fleetKv`, `app.fleetKvAt(role)`), §8.1. */
export interface Kv {
  get<V = any>(key: string): Promise<KvEntry<V> | null>;
  /** → the new rev; `ifRev` mismatch → `invalid_params` reason `conflict`. */
  put(key: string, value: unknown, opts?: { ifRev?: number }): Promise<number>;
  /** → whether the key existed. */
  del(key: string, opts?: { ifRev?: number }): Promise<boolean>;
  list<V = any>(prefix?: string, opts?: { after?: string; limit?: number }): Promise<KvEntry<V>[]>;
  /** Local socket only. Resolves once the daemon watches; the returned function stops the callback. */
  watch<V = any>(prefix: string, cb: (c: KvChange<V>) => void): Promise<() => void>;
}

/** One claimed item (`queue.claim`). */
export interface Lease<D = any> {
  id: string;
  data: D;
  lease: string;
  expires_ms: number;
  attempt: number;
}

/** Durable queue with leases (`app.queue(name)`), §8.2. */
export interface Queue {
  readonly name: string;
  /** → item id (the same `key` → the same id). */
  put(data: unknown, opts?: { key?: string; id?: string; priority?: number; notBeforeMs?: number }): Promise<string>;
  claim<D = any>(opts?: { max?: number; lease?: Duration; worker?: string }): Promise<Lease<D>[]>;
  /** → new expiry (ms); expired / unknown → `not_found` reason `lease_lost`. */
  heartbeat(lease: string, leaseFor?: Duration): Promise<number>;
  ack(lease: string, result?: unknown): Promise<void>;
  nack(lease: string, opts?: { retryIn?: Duration }): Promise<void>;
  list<D = any>(opts?: { state?: "ready" | "leased" | "done" | "dead"; limit?: number }): Promise<Array<Record<string, unknown> & { id: string; data: D }>>;
  stats(): Promise<{ ready: number; leased: number; done: number; dead: number }>;
}

/** `pane.spawn` result. */
export interface Pane {
  /** Pane id: a ULID string (`mmux_proto::ids::PaneId`). */
  pane: string;
  address: string;
  session?: string;
}

export interface Panes {
  spawn(argv: string[], opts?: { cwd?: string; env?: Record<string, string>; session?: string }): Promise<Pane>;
  write(pane: Pane | string, text: string): Promise<void>;
  read(pane: Pane | string): Promise<{ pane: string; text: string; seq: number; cols: number; rows: number; truncated: boolean }>;
}

/** `mmux_proto::agents::AgentInfo` (the fields an app reads). */
export interface AgentInfo {
  pane: string;
  address: string;
  app: string;
  label: string;
  state: "working" | "blocked" | "idle" | "done";
  detail?: string | null;
  cwd?: string | null;
  [k: string]: unknown;
}

/** `waitDone` → the agent, and its last detail line as `summary`. */
export interface AgentDone {
  agent: AgentInfo;
  summary: string;
}

export interface Agents {
  list(pane?: Pane | string): Promise<AgentInfo[]>;
  /** Until the pane's agent is in one of `states`; no `timeout` = wait for ever. */
  wait(pane: Pane | string, states: Array<AgentInfo["state"]>, opts?: { timeout?: Duration }): Promise<AgentInfo>;
  waitDone(pane: Pane | string, opts?: { timeout?: Duration }): Promise<AgentDone>;
}

export interface Secrets {
  get(name: string): Promise<string>;
}

/** A raw byte stream to another instance (§7.5). */
export interface Stream {
  readonly id: string;
  readonly name: string;
  readonly socket: net.Socket;
}

/** An accepted stream: who opened it. */
export interface IncomingStream extends Stream {
  readonly from: string;
  readonly role: string;
}

export interface Streams {
  open(to: Target, name: string): Promise<Stream>;
  /** Call `cb` for every incoming stream named `name` (the role must list it in `streams`). */
  accept(name: string, cb: (s: IncomingStream) => void | Promise<void>): void;
}

/** One blob as this app sees it on a machine (docs/apps.md §16). */
export interface BlobInfo {
  /** `sha256-<64 hex>`. */
  id: string;
  size: number;
  /** MIME type (`application/octet-stream` when none was given). */
  type: string;
  name?: string | null;
  /** Pin labels on this machine. */
  labels?: string[];
  created_ms?: number;
  touched_ms?: number;
  /** The machine that wrote it. */
  origin?: string;
  /** A copy fetched from another machine. */
  cached?: boolean;
  /** `stat`: this machine holds it (else `holder` does). */
  local?: boolean;
  holder?: string;
}

/** What `blobs.put` takes: bytes, a string (UTF-8), a stream / async iterable of chunks, or `{path}` (streamed). */
export type BlobSource = Uint8Array | string | AsyncIterable<Uint8Array | string> | { path: string };

export interface BlobPutOpts {
  /** MIME type, e.g. `image/png`. */
  type?: string;
  name?: string;
}

export interface BlobGetOpts {
  offset?: number;
  /** Bytes from `offset` (default: to the end). */
  len?: number;
  /** A machine known to hold it (asked first). */
  from?: string;
}

/** `blobs.get`: the bytes as a stream, plus what the daemon said about them. */
export interface BlobRead {
  info: BlobInfo;
  offset: number;
  len: number;
  stream: Readable;
}

export interface BlobList {
  blobs: BlobInfo[];
  used: number;
  quota: number;
  ttl_ms: number;
  max_bytes: number;
}

export interface BlobWhere {
  id: string;
  holders: Array<{ node: string; size: number; type: string; pinned?: boolean; cached?: boolean }>;
  unreachable: Array<{ node: string; error: string }>;
}

/** `app.blobs` (needs the `blobs` grant on the role). */
export interface Blobs {
  put(src: BlobSource, opts?: BlobPutOpts): Promise<BlobInfo>;
  get(id: string, opts?: BlobGetOpts): Promise<BlobRead>;
  getBytes(id: string, opts?: BlobGetOpts): Promise<Buffer>;
  stat(id: string): Promise<BlobInfo>;
  pin(id: string, label: string): Promise<BlobInfo>;
  unpin(id: string, label?: string): Promise<BlobInfo>;
  list(opts?: { label?: string }): Promise<BlobList>;
  where(id: string): Promise<BlobWhere>;
  /** `mmux-app://<app>/_blob/<id>`: what a panel of this app puts in `<img src>`. */
  url(id: string): string;
}

/** How long a blob get / pin may take (the daemon may fetch up to 2 GB from another machine first). */
export const BLOB_GET_TIMEOUT_MS = 600_000;

export type LogLevel = "trace" | "debug" | "info" | "warn" | "error";

/** `app.hello` result. */
export interface Hello {
  app: string;
  role: string;
  node: string;
  version: string;
  config: Record<string, any>;
  grants: string[];
}

// ---------------------------------------------------------------------- App

/** SDK name sent in `app.hello`. */
export const SDK_NAME = "ts";
export const SDK_VERSION = "0.1.0";

/** First and last backoff between retries / reconnects (CONTRACTS §7.4). */
export const BACKOFF_MS = [200, 5_000] as const;
/** Default `request` deadline. */
export const DEFAULT_TIMEOUT_MS = 30_000;
/** `loop`: pause after a failed iteration; how long SIGTERM waits for the current one. */
export const LOOP_PAUSE_MS = 1_000;
/** Under mmuxd's own stop grace (5 s, apps/supervisor.rs): a loop caught in a long request still exits by
 *  itself (exit 0), not by SIGKILL. */
export const STOP_GRACE_MS = 4_000;
/** The daemon caps one `agents.wait` at 1 h; `waitDone` re-asks. */
const MAX_WAIT_MS = 3_600_000;

const ULID = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

function delay(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, Math.max(0, ms)));
}

function paneId(p: Pane | string): string {
  return typeof p === "string" ? p : p.pane;
}

/** `MMUX_CONFIG_MAX_AGENTS=3` → `{max_agents: 3}` (JSON when it parses, else the string). */
function configFromEnv(env: NodeJS.ProcessEnv): Record<string, any> {
  const out: Record<string, any> = {};
  for (const [k, v] of Object.entries(env)) {
    if (!k.startsWith("MMUX_CONFIG_") || v === undefined) continue;
    let val: unknown = v;
    try {
      val = JSON.parse(v);
    } catch {
      // a plain string
    }
    out[k.slice("MMUX_CONFIG_".length).toLowerCase()] = val;
  }
  return out;
}

export interface AppOpts {
  /** Called instead of `process.exit` when `loop`/`run` stop (tests). */
  exit?: (code: number) => void;
  /** First and last backoff between retries / reconnects (default `BACKOFF_MS`: 200 ms → 5 s). */ // f47
  backoff?: [Duration, Duration]; // f47
}

/** One service instance (`new App()` reads `MMUX_*` from the environment, §7.1). */
export class App {
  /** App name (env, then `app.hello`). */
  app: string;
  node: string;
  role: string;
  /** Bundle sha8. */
  version: string;
  readonly socketPath: string | undefined;
  /** `[config]` values: from `MMUX_CONFIG_*` at once, replaced by `app.hello`'s. */
  config: Record<string, any>;
  grants: string[] = [];

  private cur: Client | null = null;
  private connecting: Promise<Client> | null = null;
  private shut = false;
  private serves: Array<[string, RequestHandler]> = [];
  private ons: Array<[string, SignalHandler]> = [];
  private watches: Array<{ scope: "local" | "fleet"; prefix: string; cb: (c: KvChange) => void }> = [];
  private acceptors = new Map<string, (s: IncomingStream) => void | Promise<void>>();
  private stopping = false;
  private wakers = new Set<() => void>();
  private looping = false;
  private inIteration = false;
  private signalsInstalled = false;
  private exitFn: (code: number) => void;
  /** First and last backoff between retries / reconnects, ms (`AppOpts.backoff`; may be set before `ready()`). */ // f47
  backoffMs: [number, number] = [BACKOFF_MS[0], BACKOFF_MS[1]]; // f47
  private reconnectHooks: Array<() => void> = []; // f51
  private everConnected = false; // f51

  constructor(env: NodeJS.ProcessEnv = process.env, opts: AppOpts = {}) {
    this.app = env.MMUX_APP ?? "";
    this.node = env.MMUX_NODE ?? "";
    this.role = env.MMUX_ROLE ?? "";
    this.version = env.MMUX_APP_VERSION ?? "";
    this.socketPath = env.MMUX_APP_SOCKET;
    this.config = configFromEnv(env);
    this.exitFn = opts.exit ?? ((c) => process.exit(c));
    if (opts.backoff) this.backoffMs = [ms(opts.backoff[0], "backoff"), ms(opts.backoff[1], "backoff")]; // f47
  }

  // ------------------------------------------------------------ connection

  /** Connect (once) and say `app.hello`; later calls reuse the connection. */
  async ready(): Promise<Hello> {
    await this.client();
    return { app: this.app, role: this.role, node: this.node, version: this.version, config: this.config, grants: this.grants };
  }

  /** Is the app socket connected right now? */
  get connected(): boolean {
    return this.cur !== null && !this.cur.isClosed;
  }

  /** The connected client; (re)connects with backoff, for ever (callers bound it with `deadline`). */
  private client(deadline?: number): Promise<Client> {
    if (this.shut) return Promise.reject(new RpcError(ErrorCodes.RelayDown, "app closed"));
    if (this.cur && !this.cur.isClosed) return Promise.resolve(this.cur);
    if (!this.socketPath) return Promise.reject(new RpcError(ErrorCodes.InvalidParams, "MMUX_APP_SOCKET is not set"));
    if (!this.connecting) {
      this.connecting = this.connectLoop().finally(() => {
        this.connecting = null;
      });
      this.connecting.catch(() => {});
    }
    if (deadline === undefined) return this.connecting;
    const left = deadline - Date.now();
    return new Promise<Client>((resolve, reject) => {
      const t = setTimeout(() => reject(new RpcError(ErrorCodes.RelayDown, "app socket unavailable")), Math.max(0, left));
      this.connecting!.then(
        (c) => {
          clearTimeout(t);
          resolve(c);
        },
        (e) => {
          clearTimeout(t);
          reject(e);
        },
      );
    });
  }

  private async connectLoop(): Promise<Client> {
    let backoff: number = this.backoffMs[0]; // f47
    for (;;) {
      if (this.shut) throw new RpcError(ErrorCodes.RelayDown, "app closed");
      let c: Client | null = null;
      try {
        c = await Client.connect(this.socketPath);
        const conn = c;
        c.onNotification((m, p) => this.onNotification(conn, m, p));
        const h = await c.call<Hello>("app.hello", { sdk: SDK_NAME, version: SDK_VERSION }, { timeoutMs: 10_000 });
        this.app = h.app ?? this.app;
        this.role = h.role ?? this.role;
        this.node = h.node ?? this.node;
        this.version = h.version ?? this.version;
        if (h.config && typeof h.config === "object") this.config = h.config;
        this.grants = Array.isArray(h.grants) ? h.grants : [];
        await this.reRegister(c);
        if (this.shut) {
          c.close();
          throw new RpcError(ErrorCodes.RelayDown, "app closed");
        }
        this.cur = c;
        if (this.everConnected) for (const h of this.reconnectHooks) h(); // f51: e.g. agent tools again after a daemon restart
        this.everConnected = true; // f51
        c.onClose(() => this.lost(conn));
        return c;
      } catch (e) {
        c?.close();
        const err = asRpcError(e);
        if (this.shut || err.kind === "invalid_params") throw err;
        await delay(backoff);
        backoff = Math.min(backoff * 2, this.backoffMs[1]); // f47
      }
    }
  }

  /** The daemon forgets `bus.serve` / `bus.on` / `kv.watch` with the connection: say them again. */
  private async reRegister(c: Client): Promise<void> {
    const once = async (method: string, params: unknown) => {
      try {
        await c.call(method, params, { timeoutMs: 10_000 });
      } catch (e) {
        const err = asRpcError(e);
        if (err.kind === "relay_down") throw err; // the new socket died too: reconnect again
        process.stderr.write(`mmux-app-sdk: ${method}: ${err.message}\n`);
      }
    };
    if (this.serves.length) await once("bus.serve", { patterns: this.patterns(this.serves) });
    if (this.ons.length) await once("bus.on", { patterns: this.patterns(this.ons) });
    const seen = new Set<string>();
    for (const w of this.watches) {
      const k = `${w.scope}\0${w.prefix}`;
      if (seen.has(k)) continue;
      seen.add(k);
      await once("kv.watch", { prefix: w.prefix, scope: w.scope });
    }
  }

  private patterns(hs: Array<[string, unknown]>): string[] {
    return [...new Set(hs.map(([p]) => p))];
  }

  private lost(c: Client): void {
    if (this.cur !== c) return;
    this.cur = null;
    // with something registered, come back without waiting for a call
    if (!this.shut && (this.serves.length || this.ons.length || this.watches.length || this.acceptors.size)) {
      this.client().catch(() => {});
    }
  }

  /** One raw app socket call (waits for a connection up to `timeout`, no retry). */
  async call<R = any>(method: string, params: unknown = {}, opts: { timeout?: Duration } = {}): Promise<R> {
    const t = opts.timeout === undefined ? undefined : ms(opts.timeout, "timeout");
    const deadline = t === undefined ? Date.now() + DEFAULT_TIMEOUT_MS : Date.now() + t;
    const c = await this.client(deadline);
    return c.call<R>(method, params, t === undefined ? {} : { timeoutMs: Math.max(1, deadline - Date.now()) });
  }

  /** Stop: no reconnects, the socket closes, sleeps wake. */
  close(): void {
    this.shut = true;
    this.wake();
    this.cur?.close();
    this.cur = null;
  }

  // ------------------------------------------------------------------ bus

  /**
   * The bus `to`: `role:<app>/<role>`, a node name, or `mac`. A string is a role name (`"mac"` is
   * the Mac); anything else that is not `{role}` / `{node}` with a non-empty string → `invalid_params`.
   */
  wire(target: Target): string {
    if (target === "mac") return "mac";
    const nonEmpty = (v: unknown): v is string => typeof v === "string" && v.length > 0;
    if (nonEmpty(target)) return `role:${this.app}/${target}`;
    if (target !== null && typeof target === "object" && !Array.isArray(target)) {
      const t = target as { role?: unknown; node?: unknown };
      if (nonEmpty(t.role) && t.node === undefined) return `role:${this.app}/${t.role}`;
      if (nonEmpty(t.node) && t.role === undefined) return t.node;
    }
    throw new RpcError(ErrorCodes.InvalidParams, `target must be {role}, {node} or "mac", got ${describeTarget(target)}`, { code: "invalid_params" });
  }

  /**
   * A request: `{reply}`'s value. `relay_down` / `timeout` / `busy` are retried with the **same
   * key** (minted when none is given), backoff 200 ms → 5 s, until `timeout` (default 30 s).
   */
  async request<R = any>(target: Target, topic: string, data?: unknown, opts: RequestOpts = {}): Promise<R> {
    const deadline = Date.now() + (opts.timeout === undefined ? DEFAULT_TIMEOUT_MS : ms(opts.timeout, "timeout"));
    const key = opts.key ?? this.newKey();
    const to = this.wire(target);
    let backoff: number = this.backoffMs[0]; // f47
    let last: RpcError | undefined;
    for (;;) {
      const left = deadline - Date.now();
      if (left <= 0) throw last ?? new RpcError(ErrorCodes.Timeout, `${topic}: timed out`);
      try {
        const c = await this.client(deadline);
        const params: Record<string, unknown> = { to, topic, data: data ?? null, timeout_ms: Math.max(1, deadline - Date.now()), key };
        if (opts.durable) params.durable = true;
        const r = await c.call<{ reply?: R }>("bus.request", params, { timeoutMs: Math.max(1, deadline - Date.now()) + 1_000 });
        return (r?.reply ?? null) as R;
      } catch (e) {
        const err = asRpcError(e);
        if (!err.retryable || this.shut) throw err;
        last = err;
        const wait = Math.min(backoff, deadline - Date.now());
        if (wait <= 0) throw err;
        await delay(wait);
        backoff = Math.min(backoff * 2, this.backoffMs[1]); // f47
      }
    }
  }

  /** A signal to `target` (`null` = every instance that listens). → `{id, queued}`. */
  async signal(target: Target | null, topic: string, data?: unknown, opts: SignalOpts = {}): Promise<{ id: string; queued: boolean }> {
    const params: Record<string, unknown> = { topic, data: data ?? null };
    if (target !== null) params.to = this.wire(target);
    if (opts.durable) params.durable = true;
    if (opts.ttl !== undefined) params.ttl_ms = ms(opts.ttl, "ttl");
    if (opts.key) params.key = opts.key;
    return this.call("bus.signal", params);
  }

  /** Answer requests matching `pattern` (must be within the role's `serve`). A throw → an error reply. */
  async serve<D = any, R = unknown>(pattern: string, handler: RequestHandler<D, R>): Promise<void> {
    await this.register(this.serves, [pattern, handler as RequestHandler], "bus.serve");
  }

  /** Receive signals matching `pattern` (must be within the role's `on`). */
  async on<D = any>(pattern: string, handler: SignalHandler<D>): Promise<void> {
    await this.register(this.ons, [pattern, handler as SignalHandler], "bus.on");
  }

  /**
   * Add a registration and send the whole list (the daemon keeps one list per connection). Added
   * after the connection is up, so a fresh connect does not send it twice; if that connection
   * drops, the reconnect re-sends it.
   */
  private async register<H>(list: Array<[string, H]>, entry: [string, H], method: string): Promise<void> {
    const c = await this.client(Date.now() + DEFAULT_TIMEOUT_MS);
    list.push(entry);
    try {
      await c.call(method, { patterns: this.patterns(list) });
    } catch (e) {
      const err = asRpcError(e);
      if (err.kind === "relay_down" && !this.shut) return; // kept: the reconnect sends it
      const i = list.indexOf(entry);
      if (i >= 0) list.splice(i, 1);
      throw err;
    }
  }

  /**
   * Request `topic` from `target` every `every` (first after one interval, each with `timeout =
   * every`) until `stop()`. Failures are logged, never thrown; a `lease_lost` reply stops it and
   * calls `onLost` once (as the Rust `keep_alive_with`).
   */
  keepAlive(target: Target, topic: string, data: unknown, every: Duration, onLost?: (e: RpcError) => void): KeepAlive {
    this.wire(target); // a bad target throws now, not on every beat
    const period = ms(every, "every");
    if (period <= 0) throw new RpcError(ErrorCodes.InvalidParams, "every: must be > 0");
    let busy = false;
    let stopped = false;
    let beats = 0;
    let lost: RpcError | undefined;
    const stop = () => {
      stopped = true;
      clearInterval(timer);
    };
    const timer = setInterval(() => {
      if (busy || stopped || this.stopping) return;
      busy = true;
      beats += 1;
      this.request(target, topic, data, { timeout: period })
        .catch((e) => {
          const err = asRpcError(e);
          if (err.reason === "lease_lost" && !stopped) {
            lost = err;
            stop();
            onLost?.(err);
            return;
          }
          return this.log("warn", `keepAlive ${topic}: ${err.message}`).catch(() => {});
        })
        .finally(() => {
          busy = false;
        });
    }, period);
    return {
      stop,
      get beats() {
        return beats;
      },
      get lost() {
        return lost;
      },
    };
  }

  /** A fresh idempotency key (ULID: 48-bit ms time + 80 random bits, Crockford base32). */
  newKey(): string {
    let t = Date.now();
    let s = "";
    for (let i = 0; i < 10; i++) {
      s = ULID[t % 32] + s;
      t = Math.floor(t / 32);
    }
    for (const b of randomBytes(16)) s += ULID[b % 32];
    return s;
  }

  private onNotification(c: Client, method: string, params: unknown): void {
    const p = (params ?? {}) as Record<string, any>;
    switch (method) {
      case "bus.request":
        void this.answer(c, String(p.id ?? p.msg?.id ?? ""), p.msg as InboundMsg);
        return;
      case "bus.signal": {
        const msg = p.msg as InboundMsg;
        for (const [pat, h] of this.ons) {
          if (!topicMatches(pat, msg?.topic ?? "")) continue;
          Promise.resolve()
            .then(() => h(msg))
            .catch((e) => this.log("warn", `on ${msg.topic}: ${asRpcError(e).message}`).catch(() => {}));
        }
        return;
      }
      case "kv.changed": {
        const scope = (p.scope ?? "local") as "local" | "fleet";
        for (const w of this.watches) {
          if (w.scope !== scope) continue;
          const key = typeof p.key === "string" ? p.key : undefined;
          if (key !== undefined ? !key.startsWith(w.prefix) : p.prefix !== w.prefix) continue;
          try {
            w.cb(p as KvChange);
          } catch (e) {
            process.stderr.write(`mmux-app-sdk: kv watch callback: ${String(e)}\n`);
          }
        }
        return;
      }
      case "stream.incoming":
        void this.incoming(p);
        return;
      default:
        return;
    }
  }

  private async answer(c: Client, id: string, msg: InboundMsg): Promise<void> {
    const h = this.serves.find(([pat]) => topicMatches(pat, msg?.topic ?? ""))?.[1];
    let params: Record<string, unknown>;
    if (!h) {
      params = { id, err: { code: "not_found", message: `no handler for ${msg?.topic}` } };
    } else {
      try {
        const r = await h(msg);
        params = { id, ok: r === undefined ? null : r };
      } catch (e) {
        const err = asRpcError(e);
        const out: Record<string, unknown> = { code: err.kind, message: err.message };
        if (err.reason) out.reason = err.reason;
        params = { id, err: out };
      }
    }
    try {
      await c.call("bus.respond", params, { timeoutMs: 10_000 });
    } catch (e) {
      // the socket went away: the daemon already failed the request
      process.stderr.write(`mmux-app-sdk: bus.respond ${msg?.topic}: ${asRpcError(e).message}\n`);
    }
  }

  // ---------------------------------------------------------------- state

  /** This machine's KV (scope `local`). */
  get kv(): Kv {
    return new KvImpl(this, "local");
  }

  /** The app's fleet KV, on the role with `kv = true` (this role). Other roles: `fleetKvAt(role)`. */
  get fleetKv(): Kv {
    return new KvImpl(this, "fleet");
  }

  /** The app's fleet KV from another role: requests `mmux.kv.<op>` to `role:<app>/<role>`. */
  fleetKvAt(role: string): Kv {
    return new KvImpl(this, "fleet", role);
  }

  /** @internal */
  addWatch(scope: "local" | "fleet", prefix: string, cb: (c: KvChange) => void): () => void {
    const w = { scope, prefix, cb };
    this.watches.push(w);
    return () => {
      this.watches = this.watches.filter((x) => x !== w);
    };
  }

  /**
   * Queue `name`: on the socket when this role hosts it, else (`opts.role`) requests
   * `mmux.queue.<name>.<op>` to the hosting role.
   */
  queue(name: string, opts: { role?: string } = {}): Queue {
    return new QueueImpl(this, name, opts.role && opts.role !== this.role ? opts.role : undefined);
  }

  /** Queue `name` hosted by `role`, over the bus (`mmux.queue.<name>.<op>`); Rust `queue_at`. */
  queueAt(name: string, role: string): Queue {
    return new QueueImpl(this, name, role);
  }

  /** An app's `[[exposes]]` port on the Mac (f25: request `mmux.expose.open` to `mac`). */
  get exposes(): { open(name: string): Promise<{ port: number; node: string }> } {
    return { open: (name) => this.request("mac", "mmux.expose.open", { name }) };
  }

  // ------------------------------------------------------ panes, agents, secrets, streams

  get panes(): Panes {
    return {
      spawn: (argv, o = {}) => this.call<Pane>("pane.spawn", { argv, ...o }),
      write: async (pane, text) => {
        await this.call("pane.write", { pane: paneId(pane), text });
      },
      read: (pane) => this.call("pane.read", { pane: paneId(pane) }),
    };
  }

  /** @internal The pre-f51 per-pane calls (`agents.list` / `agents.wait`), kept for `app.agents.list/wait/waitDone`. */ // f51
  legacyAgents(): Agents { // f51
    const wait = async (pane: Pane | string, states: Array<AgentInfo["state"]>, o: { timeout?: Duration } = {}): Promise<AgentInfo> => {
      const deadline = o.timeout === undefined ? Infinity : Date.now() + ms(o.timeout, "timeout");
      for (;;) {
        const left = deadline - Date.now();
        if (left <= 0) throw new RpcError(ErrorCodes.Timeout, `pane ${paneId(pane)}: no agent in ${states.join("|")}`, { code: "timeout" });
        const chunk = Math.max(1, Math.min(left, MAX_WAIT_MS));
        try {
          const c = await this.client(Number.isFinite(deadline) ? deadline : undefined);
          const r = await c.call<{ agent: AgentInfo }>("agents.wait", { pane: paneId(pane), states, timeout_ms: chunk }, { timeoutMs: chunk + 5_000 });
          return r.agent;
        } catch (e) {
          const err = asRpcError(e);
          // a wait is a read: ask again after a timeout chunk or a daemon restart
          if (err.kind !== "timeout" && err.kind !== "relay_down") throw err;
          if (deadline - Date.now() <= 0) throw err;
          if (err.kind === "relay_down") await delay(BACKOFF_MS[0]);
        }
      }
    };
    return {
      list: async (pane) => (await this.call<{ agents: AgentInfo[] }>("agents.list", pane === undefined ? {} : { pane: paneId(pane) })).agents,
      wait,
      waitDone: async (pane, o = {}) => {
        const agent = await wait(pane, ["done"], o);
        return { agent, summary: agent.detail ?? "" };
      },
    };
  }

  /** Agent sessions on this node (§17) and the older per-pane calls; `app.machine(node).agents` for another node. */ // f51
  get agents(): AgentsApi { // f51
    const port: AgentsPort = { app: this, node: undefined, call: (m, p, t) => this.call(m, p, t === undefined ? {} : { timeout: t }) }; // f51
    return new AgentsApi(port, this.legacyAgents()); // f51
  } // f51

  /** Commands in the UI node's app (`mac`, §19.3: grant ui.commands there); `app.machine(n).commands` for another. */ // f63
  get commands(): CommandsApi { // f63
    return this.machine(UI_NODE).commands; // f63
  } // f63

  /** The service API on `node` (§18): this node's calls stay local, others go through `remote.call`. */ // f51 (was a prototype patch in remote.ts)
  machine(node: string, opts: { timeout?: Duration } = {}): Machine { // f51
    return new Machine(this, node, opts.timeout === undefined ? DEFAULT_NODE_TIMEOUT_MS : ms(opts.timeout, "timeout")); // f51
  } // f51

  /** Fan out over `selector`'s nodes, each bounded by the per-node timeout (§18). */ // f51
  machines(selector: Selector = "*", opts: { timeout?: Duration } = {}): Machines { // f51
    return new Machines(this, selector, opts); // f51
  } // f51

  /** @internal Run `cb` after every reconnect (not the first connect). */ // f51
  onReconnect(cb: () => void): void { // f51
    this.reconnectHooks.push(cb); // f51
  } // f51

  get secrets(): Secrets {
    return {
      get: async (name) => (await this.call<{ value: string }>("secret.get", { name })).value,
    };
  }

  get streams(): Streams {
    return {
      open: async (to, name) => {
        const r = await this.call<{ stream: string; path: string }>("stream.open", { to: this.wire(to), name }, { timeout: DEFAULT_TIMEOUT_MS });
        return { id: r.stream, name, socket: await connectPath(r.path) };
      },
      accept: (name, cb) => {
        this.acceptors.set(name, cb);
        this.client().catch(() => {});
      },
    };
  }

  /** Content-addressed blobs, fleet-wide (docs/apps.md §16). */
  get blobs(): Blobs {
    return blobsApi(this);
  }

  private async incoming(p: Record<string, any>): Promise<void> {
    const cb = this.acceptors.get(String(p.name));
    if (!cb) return;
    try {
      const r = await this.call<{ stream: string; path: string }>("stream.accept", { stream: p.stream });
      const socket = await connectPath(r.path ?? p.path);
      await cb({ id: String(p.stream), name: String(p.name), from: String(p.from ?? ""), role: String(p.role ?? ""), socket });
    } catch (e) {
      await this.log("warn", `stream ${p.name}: ${asRpcError(e).message}`).catch(() => {});
    }
  }

  // ------------------------------------------------------------- lifecycle

  /**
   * Run `fn` for ever. A throw is logged and the next run starts after 1 s. SIGTERM / SIGINT: the
   * current run may finish (≤ 4 s, sleeps wake early), then the process exits 0.
   */
  async loop(fn: () => Promise<unknown> | unknown): Promise<never> {
    this.installSignals();
    this.looping = true;
    await this.waitReady();
    while (!this.stopping) {
      this.inIteration = true;
      try {
        await fn();
      } catch (e) {
        if (!this.stopping) {
          const err = e instanceof Error ? e.message : String(e);
          await this.log("error", `loop: ${err}`).catch(() => process.stderr.write(`mmux-app-sdk: loop: ${err}\n`));
          await this.sleep(LOOP_PAUSE_MS);
        }
      } finally {
        this.inIteration = false;
      }
    }
    return this.finish();
  }

  /** For serve/on-only services: connect, then wait for SIGTERM / SIGINT and exit 0. */
  async run(): Promise<never> {
    this.installSignals();
    this.looping = true;
    await this.waitReady();
    while (!this.stopping) await this.sleep(MAX_WAIT_MS);
    return this.finish();
  }

  /** Ask `loop` / `run` to stop as SIGTERM does. */
  stop(): void {
    if (this.stopping) return;
    this.stopping = true;
    this.wake();
    if (!this.looping) return; // no loop/run: the caller decides
    if (!this.inIteration) {
      // connecting, pausing or between runs: nothing to finish
      void this.finish();
      return;
    }
    setTimeout(() => void this.finish(), STOP_GRACE_MS).unref();
  }

  /** True once SIGTERM / `stop()` arrived. */
  get isStopping(): boolean {
    return this.stopping;
  }

  /** Sleep `d` (ms or `"10s"`); wakes early when the service is stopping. */
  sleep(d: Duration): Promise<void> {
    let t: number;
    try {
      t = ms(d, "sleep");
    } catch (e) {
      return Promise.reject(e);
    }
    if (this.stopping) return Promise.resolve();
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        this.wakers.delete(done);
        resolve();
      };
      const timer = setTimeout(done, t);
      this.wakers.add(done);
    });
  }

  /** Into the instance log ring (`mmux apps logs`). */
  async log(level: LogLevel, msg: string): Promise<void> {
    await this.call("log", { level, msg }, { timeout: 5_000 });
  }

  /** For `health = "push"`: call at least every 30 s. */
  async healthOk(): Promise<void> {
    await this.call("health.ok", {});
  }

  private async waitReady(): Promise<void> {
    while (!this.stopping) {
      try {
        await this.client();
        return;
      } catch (e) {
        const err = asRpcError(e);
        if (err.kind === "invalid_params" || this.shut) throw err;
      }
    }
  }

  private wake(): void {
    for (const w of [...this.wakers]) w();
  }

  private finished = false;
  private finish(): Promise<never> {
    if (!this.finished) {
      this.finished = true;
      this.close();
      this.exitFn(0);
    }
    // with an `exit` hook (tests) the process keeps running: park
    return new Promise<never>(() => {});
  }

  private installSignals(): void {
    if (this.signalsInstalled) return;
    this.signalsInstalled = true;
    const h = () => this.stop();
    process.on("SIGTERM", h);
    process.on("SIGINT", h);
  }
}

// ------------------------------------------------------------------ blobs (docs/apps.md §16)

function blobsApi(app: App): Blobs {
  const call = <R>(m: string, p: Record<string, unknown>, timeout?: number) => app.call<R>(m, p, timeout === undefined ? {} : { timeout });
  return {
    async put(src, opts = {}) {
      const r = await call<{ upload: string; path: string }>("blob.put", { type: opts.type ?? null, name: opts.name ?? (isPath(src) ? src.path.split("/").pop() : null) });
      const sock = await connectPath(r.path);
      return blobUpload(sock, src);
    },
    async get(id, o = {}) {
      const r = await call<{ path: string; id: string; size: number; type: string; name?: string; offset: number; len: number }>(
        "blob.get",
        { id, offset: o.offset ?? 0, len: o.len ?? null, from: o.from ?? null },
        BLOB_GET_TIMEOUT_MS,
      );
      const stream = await connectPath(r.path);
      return { info: { id: r.id, size: r.size, type: r.type, name: r.name }, offset: r.offset, len: r.len, stream };
    },
    async getBytes(id, o = {}) {
      const r = await this.get(id, o);
      const parts: Buffer[] = [];
      for await (const c of r.stream) parts.push(Buffer.from(c as Uint8Array));
      const b = Buffer.concat(parts);
      if (b.length !== r.len) throw new RpcError(ErrorCodes.Internal, `blob.get ${id}: ${b.length} of ${r.len} bytes`);
      return b;
    },
    stat: (id) => call<BlobInfo>("blob.stat", { id }),
    pin: (id, label) => call<BlobInfo>("blob.pin", { id, label }, BLOB_GET_TIMEOUT_MS),
    unpin: (id, label) => call<BlobInfo>("blob.unpin", { id, label: label ?? null }),
    list: (o = {}) => call<BlobList>("blob.list", { label: o.label ?? null }),
    where: (id) => call<BlobWhere>("blob.where", { id }),
    url: (id) => `mmux-app://${app.app}/_blob/${id}`,
  };
}

function isPath(src: BlobSource): src is { path: string } {
  return typeof src === "object" && src !== null && !(src instanceof Uint8Array) && typeof (src as { path?: unknown }).path === "string";
}

/** Write `src` to the upload socket, half-close, read the daemon's one JSON line (`{ok}` | `{error}`). */
async function blobUpload(sock: net.Socket, src: BlobSource): Promise<BlobInfo> {
  let line = "";
  const answered = new Promise<string>((resolve) => {
    sock.setEncoding("utf8");
    sock.on("data", (d: string) => {
      line += d;
    });
    sock.on("end", () => resolve(line));
    sock.on("close", () => resolve(line));
    sock.on("error", () => resolve(line)); // a refused upload (quota) breaks the pipe: the line says why
  });
  let writeErr: unknown;
  try {
    const body: AsyncIterable<Uint8Array | string> | Uint8Array | string = isPath(src) ? fs.createReadStream(src.path) : src;
    if (typeof body === "string" || body instanceof Uint8Array) {
      await writeChunk(sock, body);
    } else {
      for await (const c of body) await writeChunk(sock, c);
    }
  } catch (e) {
    writeErr = e;
  }
  if (!sock.destroyed) sock.end();
  const text = (await answered).trim();
  let reply: { ok?: BlobInfo; error?: { code: number; message: string; data?: unknown } } | undefined;
  try {
    reply = text ? JSON.parse(text.split("\n")[0]) : undefined;
  } catch {
    reply = undefined;
  }
  if (reply?.error) throw new RpcError(reply.error.code, reply.error.message, reply.error.data);
  if (writeErr) throw asRpcError(writeErr);
  if (!reply?.ok) throw new RpcError(ErrorCodes.Internal, "blob.put: the daemon closed the upload without an answer");
  return reply.ok;
}

function writeChunk(sock: net.Socket, c: Uint8Array | string): Promise<void> {
  return new Promise((resolve, reject) => {
    if (sock.destroyed) return reject(new RpcError(ErrorCodes.Internal, "blob.put: upload socket closed"));
    sock.write(c, (e) => (e ? reject(e) : resolve()));
  });
}

function connectPath(path: string): Promise<net.Socket> {
  return new Promise((resolve, reject) => {
    const s = net.createConnection(path);
    s.once("connect", () => {
      s.removeListener("error", reject);
      resolve(s);
    });
    s.once("error", (e) => reject(asRpcError(e)));
  });
}

class KvImpl implements Kv {
  constructor(
    private app: App,
    private scope: "local" | "fleet",
    private role?: string,
  ) {}

  private op<R>(op: string, params: Record<string, unknown>): Promise<R> {
    if (this.role) return this.app.request<R>({ role: this.role }, `mmux.kv.${op}`, params);
    return this.app.call<R>(`kv.${op}`, { ...params, scope: this.scope });
  }

  get<V = any>(key: string): Promise<KvEntry<V> | null> {
    return this.op("get", { key });
  }

  async put(key: string, value: unknown, opts: { ifRev?: number } = {}): Promise<number> {
    const p: Record<string, unknown> = { key, value };
    if (opts.ifRev !== undefined) p.if_rev = opts.ifRev;
    return (await this.op<{ rev: number }>("put", p)).rev;
  }

  async del(key: string, opts: { ifRev?: number } = {}): Promise<boolean> {
    const p: Record<string, unknown> = { key };
    if (opts.ifRev !== undefined) p.if_rev = opts.ifRev;
    return Boolean((await this.op<{ deleted?: boolean }>("del", p))?.deleted);
  }

  list<V = any>(prefix = "", opts: { after?: string; limit?: number } = {}): Promise<KvEntry<V>[]> {
    const p: Record<string, unknown> = { prefix };
    if (opts.after !== undefined) p.after = opts.after;
    if (opts.limit !== undefined) p.limit = opts.limit;
    return this.op("list", p);
  }

  async watch<V = any>(prefix: string, cb: (c: KvChange<V>) => void): Promise<() => void> {
    if (this.role) throw new RpcError(ErrorCodes.InvalidParams, "watch: only on the hosting role's socket", { code: "invalid_params" });
    await this.app.ready();
    const off = this.app.addWatch(this.scope, prefix, cb as (c: KvChange) => void);
    try {
      await this.app.call("kv.watch", { prefix, scope: this.scope });
    } catch (e) {
      const err = asRpcError(e);
      if (err.kind !== "relay_down") {
        off();
        throw err;
      }
    }
    return off;
  }
}

class QueueImpl implements Queue {
  constructor(
    private app: App,
    readonly name: string,
    private role?: string,
  ) {}

  private op<R>(op: string, params: Record<string, unknown>): Promise<R> {
    if (this.role) return this.app.request<R>({ role: this.role }, `mmux.queue.${this.name}.${op}`, params);
    return this.app.call<R>(`queue.${op}`, { ...params, queue: this.name });
  }

  async put(data: unknown, opts: { key?: string; id?: string; priority?: number; notBeforeMs?: number } = {}): Promise<string> {
    const p: Record<string, unknown> = { data: data ?? null };
    if (opts.key) p.key = opts.key;
    if (opts.id) p.id = opts.id;
    if (opts.priority !== undefined) p.priority = opts.priority;
    if (opts.notBeforeMs !== undefined) p.not_before_ms = opts.notBeforeMs;
    return (await this.op<{ id: string }>("put", p)).id;
  }

  claim<D = any>(opts: { max?: number; lease?: Duration; worker?: string } = {}): Promise<Lease<D>[]> {
    const p: Record<string, unknown> = {};
    if (opts.max !== undefined) p.max = opts.max;
    if (opts.lease !== undefined) p.lease_ms = ms(opts.lease, "lease");
    if (opts.worker) p.worker = opts.worker;
    return this.op("claim", p);
  }

  async heartbeat(lease: string, leaseFor?: Duration): Promise<number> {
    const p: Record<string, unknown> = { lease };
    if (leaseFor !== undefined) p.lease_ms = ms(leaseFor, "lease");
    return (await this.op<{ expires_ms: number }>("heartbeat", p)).expires_ms;
  }

  async ack(lease: string, result?: unknown): Promise<void> {
    const p: Record<string, unknown> = { lease };
    if (result !== undefined) p.result = result;
    await this.op("ack", p);
  }

  async nack(lease: string, opts: { retryIn?: Duration } = {}): Promise<void> {
    const p: Record<string, unknown> = { lease };
    if (opts.retryIn !== undefined) p.retry_in_ms = ms(opts.retryIn, "retryIn");
    await this.op("nack", p);
  }

  list<D = any>(opts: { state?: "ready" | "leased" | "done" | "dead"; limit?: number } = {}): Promise<Array<Record<string, unknown> & { id: string; data: D }>> {
    const p: Record<string, unknown> = {};
    if (opts.state) p.state = opts.state;
    if (opts.limit !== undefined) p.limit = opts.limit;
    return this.op("list", p);
  }

  stats(): Promise<{ ready: number; leased: number; done: number; dead: number }> {
    return this.op("stats", {});
  }
}

export * from "./core.js"; // f51: errors and durations (moved from this file)
export * from "./remote.js"; // f51: the single-file SDK exports remote calls (§18) …
export * from "./agents.js"; // f51: … and agent sessions (§17)
export * from "./commands.js"; // f63: … and UI commands (§19.3)
