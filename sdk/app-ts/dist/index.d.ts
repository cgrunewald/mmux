import * as net from "node:net";
/** Frame one JSON message: `Content-Length: N\r\n\r\n<utf-8 body>`. */
export declare function encode(msg: unknown): Buffer;
/** Incremental decoder: feed chunks, get whole parsed messages back. */
export declare class Decoder {
    private buf;
    push(chunk: Buffer | string): unknown[];
}
/** JSON-RPC codes the app socket uses (mmux_proto::fleet::appsock; f16). */
export declare const ErrorCodes: {
    readonly ParseError: -32700;
    readonly InvalidRequest: -32600;
    readonly MethodNotFound: -32601;
    readonly InvalidParams: -32602;
    readonly Internal: -32603;
    readonly PermissionDenied: -32001;
    readonly Timeout: -32002;
    readonly NotFound: -32003;
    readonly Busy: -32004;
    readonly RelayDown: -32005;
};
/** `mmux_proto::ErrorCode` in snake_case: what `data.code` carries and `bus.respond` `err.code` takes. */
export type ErrorKind = "not_found" | "invalid_params" | "permission_denied" | "internal" | "busy" | "unknown_method" | "relay_down" | "timeout";
/** A failed call: `code` (JSON-RPC number), `kind` (snake name; `data.code` wins), `reason` (§13). */
export declare class RpcError extends Error {
    code: number;
    data?: unknown;
    constructor(code: number, message: string, data?: unknown);
    /** An error to throw from a `serve` handler: `RpcError.of("not_found", "no such bead", "no_instance")`. */
    static of(kind: ErrorKind, message: string, reason?: string): RpcError;
    /** The `ErrorCode` name: `data.code` first (f16 mapping), else from the number. */
    get kind(): ErrorKind;
    /** `data.reason` (`no_instance`, `denied`, `grant_missing`, …), if any. */
    get reason(): string | undefined;
    /** `request` retries these with the same key (CONTRACTS §7.4). */
    get retryable(): boolean;
}
export interface CallOpts {
    /** Reject with `Timeout` after this many ms (no limit by default). */
    timeoutMs?: number;
}
export type NotificationHandler = (method: string, params: unknown) => void;
/** JSON-RPC 2.0 over a unix socket with Content-Length framing. */
export declare class Client {
    private sock;
    private nextId;
    private pending;
    private handlers;
    private closeHandlers;
    private dec;
    private closed;
    private constructor();
    /** Connect to `path` (default `$MMUX_APP_SOCKET`). */
    static connect(path?: string | undefined): Promise<Client>;
    get isClosed(): boolean;
    /** Call `method`; resolves with `result`, rejects with an `RpcError`. */
    call<R = unknown>(method: string, params?: unknown, opts?: CallOpts): Promise<R>;
    /** Send a notification (no reply). */
    notify(method: string, params?: unknown): void;
    /** Daemon → service notifications (`bus.request`, `bus.signal`, `kv.changed`, `stream.incoming`). */
    onNotification(h: NotificationHandler): () => void;
    /** Runs once when the socket closes (either side). */
    onClose(cb: () => void): void;
    close(): void;
    private dispatch;
    private fail;
}
/** ms, or `"250ms"` / `"30s"` / `"5m"` / `"1h"`. */
export type Duration = number | string;
/** `"250ms"`, `"30s"`, `"5m"`, `"1h"`, a bare number string, or a number → ms; undefined if bad. */
export declare function parseDuration(d: Duration): number | undefined;
/** Where a request or signal goes: a role of this app, a node, or the Mac. */
export type Target = {
    role: string;
} | {
    node: string;
} | "mac";
/** Does `topic` match `pattern`? `*` = one segment, a final `**` = one or more (as the daemon). */
export declare function topicMatches(pattern: string, topic: string): boolean;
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
export type KvChange<V = any> = {
    key: string;
    rev: number;
    value: V | null;
    scope: "local" | "fleet";
} | {
    lagged: number;
    prefix: string;
    scope: "local" | "fleet";
};
/** This machine's KV (`app.kv`), the app's fleet KV (`app.fleetKv`, `app.fleetKvAt(role)`), §8.1. */
export interface Kv {
    get<V = any>(key: string): Promise<KvEntry<V> | null>;
    /** → the new rev; `ifRev` mismatch → `invalid_params` reason `conflict`. */
    put(key: string, value: unknown, opts?: {
        ifRev?: number;
    }): Promise<number>;
    /** → whether the key existed. */
    del(key: string, opts?: {
        ifRev?: number;
    }): Promise<boolean>;
    list<V = any>(prefix?: string, opts?: {
        after?: string;
        limit?: number;
    }): Promise<KvEntry<V>[]>;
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
    put(data: unknown, opts?: {
        key?: string;
        id?: string;
        priority?: number;
        notBeforeMs?: number;
    }): Promise<string>;
    claim<D = any>(opts?: {
        max?: number;
        lease?: Duration;
        worker?: string;
    }): Promise<Lease<D>[]>;
    /** → new expiry (ms); expired / unknown → `not_found` reason `lease_lost`. */
    heartbeat(lease: string, leaseFor?: Duration): Promise<number>;
    ack(lease: string, result?: unknown): Promise<void>;
    nack(lease: string, opts?: {
        retryIn?: Duration;
    }): Promise<void>;
    list<D = any>(opts?: {
        state?: "ready" | "leased" | "done" | "dead";
        limit?: number;
    }): Promise<Array<Record<string, unknown> & {
        id: string;
        data: D;
    }>>;
    stats(): Promise<{
        ready: number;
        leased: number;
        done: number;
        dead: number;
    }>;
}
/** `pane.spawn` result. */
export interface Pane {
    /** Pane id: a ULID string (`mmux_proto::ids::PaneId`). */
    pane: string;
    address: string;
    session?: string;
}
export interface Panes {
    spawn(argv: string[], opts?: {
        cwd?: string;
        env?: Record<string, string>;
        session?: string;
    }): Promise<Pane>;
    write(pane: Pane | string, text: string): Promise<void>;
    read(pane: Pane | string): Promise<{
        pane: string;
        text: string;
        seq: number;
        cols: number;
        rows: number;
        truncated: boolean;
    }>;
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
    wait(pane: Pane | string, states: Array<AgentInfo["state"]>, opts?: {
        timeout?: Duration;
    }): Promise<AgentInfo>;
    waitDone(pane: Pane | string, opts?: {
        timeout?: Duration;
    }): Promise<AgentDone>;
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
/** SDK name sent in `app.hello`. */
export declare const SDK_NAME = "ts";
export declare const SDK_VERSION = "0.1.0";
/** First and last backoff between retries / reconnects (CONTRACTS §7.4). */
export declare const BACKOFF_MS: readonly [200, 5000];
/** Default `request` deadline. */
export declare const DEFAULT_TIMEOUT_MS = 30000;
/** `loop`: pause after a failed iteration; how long SIGTERM waits for the current one. */
export declare const LOOP_PAUSE_MS = 1000;
export declare const STOP_GRACE_MS = 5000;
export interface AppOpts {
    /** Called instead of `process.exit` when `loop`/`run` stop (tests). */
    exit?: (code: number) => void;
    /** First and last backoff between retries / reconnects (default `BACKOFF_MS`: 200 ms → 5 s). */ backoff?: [Duration, Duration];
}
/** One service instance (`new App()` reads `MMUX_*` from the environment, §7.1). */
export declare class App {
    /** App name (env, then `app.hello`). */
    app: string;
    node: string;
    role: string;
    /** Bundle sha8. */
    version: string;
    readonly socketPath: string | undefined;
    /** `[config]` values: from `MMUX_CONFIG_*` at once, replaced by `app.hello`'s. */
    config: Record<string, any>;
    grants: string[];
    private cur;
    private connecting;
    private shut;
    private serves;
    private ons;
    private watches;
    private acceptors;
    private stopping;
    private wakers;
    private looping;
    private inIteration;
    private signalsInstalled;
    private exitFn;
    /** First and last backoff between retries / reconnects, ms (`AppOpts.backoff`; may be set before `ready()`). */ backoffMs: [number, number];
    constructor(env?: NodeJS.ProcessEnv, opts?: AppOpts);
    /** Connect (once) and say `app.hello`; later calls reuse the connection. */
    ready(): Promise<Hello>;
    /** Is the app socket connected right now? */
    get connected(): boolean;
    /** The connected client; (re)connects with backoff, for ever (callers bound it with `deadline`). */
    private client;
    private connectLoop;
    /** The daemon forgets `bus.serve` / `bus.on` / `kv.watch` with the connection: say them again. */
    private reRegister;
    private patterns;
    private lost;
    /** One raw app socket call (waits for a connection up to `timeout`, no retry). */
    call<R = any>(method: string, params?: unknown, opts?: {
        timeout?: Duration;
    }): Promise<R>;
    /** Stop: no reconnects, the socket closes, sleeps wake. */
    close(): void;
    /** The bus `to`: `role:<app>/<role>`, a node name, or `mac`. */
    wire(target: Target): string;
    /**
     * A request: `{reply}`'s value. `relay_down` / `timeout` / `busy` are retried with the **same
     * key** (minted when none is given), backoff 200 ms → 5 s, until `timeout` (default 30 s).
     */
    request<R = any>(target: Target, topic: string, data?: unknown, opts?: RequestOpts): Promise<R>;
    /** A signal to `target` (`null` = every instance that listens). → `{id, queued}`. */
    signal(target: Target | null, topic: string, data?: unknown, opts?: SignalOpts): Promise<{
        id: string;
        queued: boolean;
    }>;
    /** Answer requests matching `pattern` (must be within the role's `serve`). A throw → an error reply. */
    serve<D = any, R = unknown>(pattern: string, handler: RequestHandler<D, R>): Promise<void>;
    /** Receive signals matching `pattern` (must be within the role's `on`). */
    on<D = any>(pattern: string, handler: SignalHandler<D>): Promise<void>;
    /**
     * Add a registration and send the whole list (the daemon keeps one list per connection). Added
     * after the connection is up, so a fresh connect does not send it twice; if that connection
     * drops, the reconnect re-sends it.
     */
    private register;
    /**
     * Request `topic` from `target` every `every` (first after one interval, each with `timeout =
     * every`) until `stop()`. Failures are logged, never thrown; a `lease_lost` reply stops it and
     * calls `onLost` once (as the Rust `keep_alive_with`).
     */
    keepAlive(target: Target, topic: string, data: unknown, every: Duration, onLost?: (e: RpcError) => void): KeepAlive;
    /** A fresh idempotency key (ULID: 48-bit ms time + 80 random bits, Crockford base32). */
    newKey(): string;
    private onNotification;
    private answer;
    /** This machine's KV (scope `local`). */
    get kv(): Kv;
    /** The app's fleet KV, on the role with `kv = true` (this role). Other roles: `fleetKvAt(role)`. */
    get fleetKv(): Kv;
    /** The app's fleet KV from another role: requests `mmux.kv.<op>` to `role:<app>/<role>`. */
    fleetKvAt(role: string): Kv;
    /** @internal */
    addWatch(scope: "local" | "fleet", prefix: string, cb: (c: KvChange) => void): () => void;
    /**
     * Queue `name`: on the socket when this role hosts it, else (`opts.role`) requests
     * `mmux.queue.<name>.<op>` to the hosting role.
     */
    queue(name: string, opts?: {
        role?: string;
    }): Queue;
    /** Queue `name` hosted by `role`, over the bus (`mmux.queue.<name>.<op>`); Rust `queue_at`. */
    queueAt(name: string, role: string): Queue;
    /** An app's `[[exposes]]` port on the Mac (f25: request `mmux.expose.open` to `mac`). */
    get exposes(): {
        open(name: string): Promise<{
            port: number;
            node: string;
        }>;
    };
    get panes(): Panes;
    get agents(): Agents;
    get secrets(): Secrets;
    get streams(): Streams;
    private incoming;
    /**
     * Run `fn` for ever. A throw is logged and the next run starts after 1 s. SIGTERM / SIGINT: the
     * current run may finish (≤ 5 s, sleeps wake early), then the process exits 0.
     */
    loop(fn: () => Promise<unknown> | unknown): Promise<never>;
    /** For serve/on-only services: connect, then wait for SIGTERM / SIGINT and exit 0. */
    run(): Promise<never>;
    /** Ask `loop` / `run` to stop as SIGTERM does. */
    stop(): void;
    /** True once SIGTERM / `stop()` arrived. */
    get isStopping(): boolean;
    /** Sleep `d` (ms or `"10s"`); wakes early when the service is stopping. */
    sleep(d: Duration): Promise<void>;
    /** Into the instance log ring (`mmux apps logs`). */
    log(level: LogLevel, msg: string): Promise<void>;
    /** For `health = "push"`: call at least every 30 s. */
    healthOk(): Promise<void>;
    private waitReady;
    private wake;
    private finished;
    private finish;
    private installSignals;
}
